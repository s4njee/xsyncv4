//! xs-helper: carries an xs transfer over iroh in place of ssh.
//!
//! iroh dials peers by public key: it finds a path through NATs by UDP hole punching, falls back to a
//! relay when it cannot, and runs QUIC (TLS 1.3) over whichever it gets. To xs this is just another
//! remote shell, so neither xs-rs nor the C++ xs changes:
//!
//!     xs-helper id                                 print this machine's ID (its public key)
//!     xs-helper listen --allow ID [--allow ID ...] [--program PATH]
//!                                                  accept transfers from those IDs, running
//!                                                  `PROGRAM --server` (default `xs`) for each
//!     xs -a -e 'xs-helper connect' SRC/ ID:DST/    push to the machine whose ID that is
//!     xs -a -e 'xs-helper connect' ID:SRC/ DST/    pull from it
//!
//! xs runs the remote shell as `RSH HOST PROGRAM --server`, so `connect` gets the peer's ID as HOST.
//! The listener never runs what the client names: it runs its own `--program`, and only with the
//! arguments in ALLOWED_ARGUMENTS. The key lives in $XS_HELPER_KEY or ~/.config/xs-helper/secret.key.
//!
//! On the wire (ALPN `xs-helper/1`): the client opens one bidirectional stream and writes the command
//! (a u32 count, then each word as a u32 length and its bytes, little-endian), then the protocol bytes
//! of its stdin; the stream's other half carries the server's stdout. The listener opens one
//! unidirectional stream of messages for the server's stderr and, last, its exit status. The client
//! closes the connection once it has both, so nothing in flight is lost to the close.
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;

use anyhow::{anyhow, bail, Context, Result};
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

const ALPN: &[u8] = b"xs-helper/1";
/// Copy buffers: large, so a gigabit stream is a few thousand reads a second, not a hundred thousand.
const BUFFER: usize = 1 << 20;
/// What `xs --server` may be given besides the program: xs passes `--server` and, with --chown, that.
const ALLOWED_ARGUMENTS: &[&str] = &["--server", "--chown="];
const STDERR: u8 = 1;
const EXIT: u8 = 2;

fn key_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("XS_HELPER_KEY") {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".config/xs-helper/secret.key"))
}

/// This machine's key: made once and kept, so its ID stays the same from run to run.
fn secret_key() -> Result<SecretKey> {
    let path = key_path()?;
    if let Ok(bytes) = std::fs::read(&path) {
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| anyhow!("{} is not a 32-byte key", path.display()))?;
        return Ok(SecretKey::from_bytes(&bytes));
    }
    let key = SecretKey::generate();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("creating {}", path.display()))?;
    file.write_all(&key.to_bytes())?;
    Ok(key)
}

async fn endpoint(alpns: Vec<Vec<u8>>) -> Result<Endpoint> {
    Endpoint::builder(presets::N0)
        .secret_key(secret_key()?)
        .alpns(alpns)
        .bind()
        .await
        .map_err(|e| anyhow!("binding the endpoint: {e}"))
}

async fn write_command(send: &mut SendStream, words: &[String]) -> Result<()> {
    let mut header = (words.len() as u32).to_le_bytes().to_vec();
    for word in words {
        header.extend_from_slice(&(word.len() as u32).to_le_bytes());
        header.extend_from_slice(word.as_bytes());
    }
    send.write_all(&header).await?;
    Ok(())
}

async fn read_command(recv: &mut RecvStream) -> Result<Vec<String>> {
    let count = recv.read_u32_le().await? as usize;
    if count > 64 {
        bail!("command of {count} words");
    }
    let mut words = Vec::with_capacity(count);
    for _ in 0..count {
        let length = recv.read_u32_le().await? as usize;
        if length > 4096 {
            bail!("command word of {length} bytes");
        }
        let mut word = vec![0; length];
        recv.read_exact(&mut word).await?;
        words.push(String::from_utf8(word).context("command word is not UTF-8")?);
    }
    Ok(words)
}

async fn message(send: &mut SendStream, kind: u8, data: &[u8]) -> Result<()> {
    let mut frame = vec![kind];
    frame.extend_from_slice(&(data.len() as u32).to_le_bytes());
    frame.extend_from_slice(data);
    send.write_all(&frame).await?;
    Ok(())
}

fn allowed(argument: &str) -> bool {
    ALLOWED_ARGUMENTS.iter().any(|ok| argument == *ok || (ok.ends_with('=') && argument.starts_with(ok)))
}

/// One accepted connection: check the command, run our own program with it, pump its stdio.
async fn serve(conn: Connection, program: PathBuf) -> Result<()> {
    let (mut send, mut recv) = conn.accept_bi().await?;
    let words = read_command(&mut recv).await?;
    // words[0] is the program the client named; we run ours.
    let arguments = words.get(1..).unwrap_or_default();
    if !arguments.iter().any(|a| a == "--server") || !arguments.iter().all(|a| allowed(a)) {
        bail!("refused command {words:?}");
    }
    let mut child = Command::new(&program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {}", program.display()))?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut side = conn.open_uni().await?;

    let input = tokio::spawn(async move {
        let mut reader = BufReader::with_capacity(BUFFER, recv);
        let _ = tokio::io::copy_buf(&mut reader, &mut stdin).await;
        let _ = stdin.shutdown().await;
    });
    let output = tokio::spawn(async move {
        let mut reader = BufReader::with_capacity(BUFFER, stdout);
        let copied = tokio::io::copy_buf(&mut reader, &mut send).await;
        let _ = send.finish();
        copied
    });
    let mut buffer = vec![0; 64 << 10];
    loop {
        let n = stderr.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        message(&mut side, STDERR, &buffer[..n]).await?;
    }
    let status = child.wait().await?;
    output.await??;
    input.abort();
    let code = status.code().unwrap_or(1) as u32;
    message(&mut side, EXIT, &code.to_le_bytes()).await?;
    side.finish()?;
    // The client closes once it has read everything; wait for that rather than cutting it off.
    conn.closed().await;
    Ok(())
}

async fn listen(allowed: HashSet<EndpointId>, any: bool, program: PathBuf) -> Result<()> {
    let endpoint = endpoint(vec![ALPN.to_vec()]).await?;
    endpoint.online().await;
    eprintln!("xs-helper listening as {}", endpoint.id());
    while let Some(incoming) = endpoint.accept().await {
        let allowed = allowed.clone();
        let program = program.clone();
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(conn) => conn,
                Err(error) => return eprintln!("incoming connection failed: {error:#}"),
            };
            let peer = conn.remote_id();
            if !any && !allowed.contains(&peer) {
                eprintln!("refused {peer}: not in --allow");
                conn.close(1u32.into(), b"not allowed");
                return;
            }
            eprintln!("transfer from {}", peer.fmt_short());
            if let Err(error) = serve(conn, program).await {
                eprintln!("transfer from {} failed: {error:#}", peer.fmt_short());
            }
        });
    }
    Ok(())
}

/// With XS_HELPER_VERBOSE: the path the connection uses (direct, or through a relay) whenever it changes,
/// so a slow transfer can be told apart from one that never got past the relay.
async fn report_paths(conn: Connection) {
    let mut last = String::new();
    while conn.close_reason().is_none() {
        let now = conn
            .paths()
            .iter()
            .find(|p| p.is_selected())
            .map(|p| format!("{} {:?} rtt {:?}", if p.is_relay() { "relay" } else { "direct" }, p.remote_addr(), p.rtt()))
            .unwrap_or_default();
        if !now.is_empty() && now.split(" rtt").next() != last.split(" rtt").next() {
            eprintln!("xs-helper: path {now}");
            last = now;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// The remote-shell side: dial the peer, send xs's command, and be its stdin and stdout.
async fn connect(peer: EndpointId, command: Vec<String>) -> Result<i32> {
    let endpoint = endpoint(vec![]).await?;
    let conn = endpoint.connect(EndpointAddr::from(peer), ALPN).await.map_err(|e| anyhow!("connecting to {peer}: {e}"))?;
    if std::env::var_os("XS_HELPER_VERBOSE").is_some() {
        tokio::spawn(report_paths(conn.clone()));
    }
    let (mut send, recv) = conn.open_bi().await?;
    write_command(&mut send, &command).await?;
    let input = tokio::spawn(async move {
        let mut reader = BufReader::with_capacity(BUFFER, tokio::io::stdin());
        let _ = tokio::io::copy_buf(&mut reader, &mut send).await;
        let _ = send.finish();
    });
    let output = tokio::spawn(async move {
        let mut reader = BufReader::with_capacity(BUFFER, recv);
        let mut stdout = tokio::io::stdout();
        let copied = tokio::io::copy_buf(&mut reader, &mut stdout).await;
        let _ = stdout.flush().await;
        copied
    });
    let mut side = conn.accept_uni().await?;
    let mut code = 255;
    let mut stderr = tokio::io::stderr();
    while let Ok(kind) = side.read_u8().await {
        let length = side.read_u32_le().await? as usize;
        let mut data = vec![0; length];
        side.read_exact(&mut data).await?;
        match kind {
            STDERR => stderr.write_all(&data).await?,
            EXIT if data.len() == 4 => code = u32::from_le_bytes(data.try_into().unwrap()) as i32,
            _ => bail!("unknown message {kind}"),
        }
    }
    output.await??;
    input.abort();
    conn.close(0u32.into(), b"done");
    endpoint.close().await;
    Ok(code)
}

fn usage() -> ! {
    eprintln!(
        "usage: xs-helper id\n       xs-helper listen (--allow ID ... | --allow-any) [--program PATH]\n       \
         xs-helper connect ID PROGRAM --server   (as xs's -e 'xs-helper connect')"
    );
    std::process::exit(2);
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("id") => println!("{}", secret_key()?.public()),
        Some("listen") => {
            let (mut allowed, mut any, mut program) = (HashSet::new(), false, PathBuf::from("xs"));
            let mut rest = args[1..].iter();
            while let Some(arg) = rest.next() {
                match arg.as_str() {
                    "--allow" => {
                        let id = rest.next().unwrap_or_else(|| usage());
                        allowed.insert(id.parse::<EndpointId>().context("--allow takes an ID")?);
                    }
                    "--allow-any" => any = true,
                    "--program" => program = PathBuf::from(rest.next().unwrap_or_else(|| usage())),
                    _ => usage(),
                }
            }
            if allowed.is_empty() && !any {
                usage();
            }
            listen(allowed, any, program).await?;
        }
        Some("connect") if args.len() >= 3 => {
            let peer: EndpointId = args[1].parse().context("the host must be the peer's xs-helper ID")?;
            let code = connect(peer, args[2..].to_vec()).await?;
            std::process::exit(code);
        }
        _ => usage(),
    }
    Ok(())
}
