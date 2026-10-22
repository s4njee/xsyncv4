//! xs-helper: carries an xs transfer over iroh in place of ssh.
//!
//! iroh dials peers by public key: it finds a path through NATs by UDP hole punching, falls back to a
//! relay when it cannot, and runs QUIC (TLS 1.3) over whichever it gets. To xs this is just another
//! remote shell, so xs-rs and the C++ xs work with it unchanged:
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
//! Data streams: an xs-rs client run with XS_DATA_STREAMS=N hands the helper N pipes it writes DATA
//! to (XS_HELPER_SEND_FDS) and N it reads DATA from (XS_HELPER_RECV_FDS). The helper carries each on a
//! QUIC stream of its own, and gives the server on the far side the same through XS_DATA_OUT_FDS and
//! XS_DATA_IN_FDS. xs-rs then sends each worker's file data on its own stream (`DATA_STREAMS`), so the
//! streams' reading, encryption and writing run in parallel over one connection.
//!
//! On the wire (ALPN `xs-helper/2`): the client opens one bidirectional stream and writes a u32 count of
//! data streams, then the command (a u32 count, then each word as a u32 length and its bytes, all
//! little-endian), then the protocol bytes of its stdin; the other half carries the server's stdout.
//! Every unidirectional stream starts with a tag byte: SIDE (the listener's stream of stderr messages
//! and, last, the exit status) or DATA followed by a stream index. The client closes the connection
//! once it has the server's stdout to its end and the exit status, so nothing in flight is lost.
use std::collections::HashSet;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::process::Stdio;

use anyhow::{anyhow, bail, Context, Result};
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::unix::pipe;
use tokio::process::Command;

const ALPN: &[u8] = b"xs-helper/3";
/// Copy buffers: large, so a gigabit stream is a few thousand reads a second, not a hundred thousand.
const BUFFER: usize = 1 << 20;
/// What `xs --server` may be given besides the program: xs passes `--server` and, with --chown, that.
const ALLOWED_ARGUMENTS: &[&str] = &["--server", "--chown="];
const MAX_STREAMS: u32 = 64;
// Unidirectional stream tags, and the side stream's messages.
const SIDE: u8 = 0;
const DATA: u8 = 1;
// What a connection's first bidirectional stream opens with: the transfer's control connection, or one
// of its extra data connections (XS_HELPER_CONNECTIONS), each with the transfer's token.
const CONTROL_CONN: u8 = 0;
const DATA_CONN: u8 = 1;
const MAX_CONNECTIONS: u32 = 16;

/// A transfer's extra data connections, by token, as they arrive at the listener before or after its
/// control connection.
type Sessions = std::sync::Arc<std::sync::Mutex<std::collections::HashMap<[u8; 16], Vec<Connection>>>>;
/// The local pipes that receive data streams, by index, shared by every connection's stream acceptor.
type Sinks = std::sync::Arc<std::sync::Mutex<Vec<Option<OwnedFd>>>>;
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

/// The endpoint; with `port`, its IPv4 socket on that port, so a peer can be told where to find it
/// (XS_HELPER_PEER_ADDR) and reach it directly from the first packet, not after hole punching.
async fn make_endpoint(alpns: Vec<Vec<u8>>, port: Option<u16>) -> Result<Endpoint> {
    let mut builder = Endpoint::builder(presets::N0).secret_key(secret_key()?).alpns(alpns);
    if let Some(port) = port {
        builder = builder.bind_addr(format!("0.0.0.0:{port}").as_str()).map_err(|e| anyhow!("binding port {port}: {e}"))?;
    }
    builder.bind().await.map_err(|e| anyhow!("binding the endpoint: {e}"))
}

async fn write_command(send: &mut SendStream, token: &[u8; 16], streams: u32, connections: u32, words: &[String]) -> Result<()> {
    let mut header = vec![CONTROL_CONN];
    header.extend_from_slice(token);
    header.extend_from_slice(&streams.to_le_bytes());
    header.extend_from_slice(&connections.to_le_bytes());
    header.extend_from_slice(&(words.len() as u32).to_le_bytes());
    for word in words {
        header.extend_from_slice(&(word.len() as u32).to_le_bytes());
        header.extend_from_slice(word.as_bytes());
    }
    send.write_all(&header).await?;
    Ok(())
}

/// The rest of a control connection's header, after its kind byte: token, data streams, extra
/// connections, and the command.
async fn read_command(recv: &mut RecvStream) -> Result<([u8; 16], u32, u32, Vec<String>)> {
    let mut token = [0u8; 16];
    recv.read_exact(&mut token).await?;
    let streams = recv.read_u32_le().await?;
    if streams > MAX_STREAMS {
        bail!("{streams} data streams");
    }
    let connections = recv.read_u32_le().await?;
    if connections > MAX_CONNECTIONS {
        bail!("{connections} data connections");
    }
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
    Ok((token, streams, connections, words))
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

/// Copy until the end of `from`, then finish `to`. Large buffers: one read per megabyte.
async fn pump(from: impl AsyncRead + Unpin, to: &mut (impl AsyncWrite + Unpin)) -> std::io::Result<u64> {
    let mut reader = BufReader::with_capacity(BUFFER, from);
    let copied = tokio::io::copy_buf(&mut reader, to).await?;
    to.flush().await?;
    Ok(copied)
}

/// Send one local pipe's bytes on a new unidirectional stream tagged DATA and `index`.
async fn send_data(conn: Connection, index: u32, fd: OwnedFd) -> Result<()> {
    let from = pipe::Receiver::from_owned_fd(fd)?;
    let mut send = conn.open_uni().await?;
    send.write_all(&[DATA, index as u8]).await?;
    let copied = pump(from, &mut send).await?;
    send.finish()?;
    if std::env::var_os("XS_HELPER_VERBOSE").is_some() {
        eprintln!("xs-helper: data stream {index} sent {copied} bytes");
    }
    Ok(())
}

/// Route the peer's unidirectional streams: DATA to the local pipe of its index, the SIDE stream to
/// `side` (the client only). A data stream's pipe closes at the stream's end, which xs-rs reads as
/// that stream ending.
async fn accept_streams(conn: Connection, sinks: Sinks, side: Option<tokio::sync::oneshot::Sender<RecvStream>>) {
    let mut side = side;
    while let Ok(mut recv) = conn.accept_uni().await {
        let Ok(tag) = recv.read_u8().await else { continue };
        match tag {
            SIDE => {
                if let Some(side) = side.take() {
                    let _ = side.send(recv);
                }
            }
            DATA => {
                let Ok(index) = recv.read_u8().await else { continue };
                let Some(fd) = sinks.lock().unwrap().get_mut(index as usize).and_then(Option::take) else { continue };
                tokio::spawn(async move {
                    // A peer that never reads its inputs (the receiving end's own data outputs) is no error.
                    if let Ok(mut to) = pipe::Sender::from_owned_fd(fd) {
                        let _ = pump(recv, &mut to).await;
                    }
                });
            }
            _ => {}
        }
    }
}

/// Descriptors from a comma-separated list in the environment, owned by this process from now on.
fn inherited_fds(name: &str) -> Vec<OwnedFd> {
    std::env::var(name)
        .ok()
        .map(|value| {
            value
                .split(',')
                .filter_map(|fd| fd.trim().parse::<RawFd>().ok())
                // SAFETY: the xs-rs that started this helper opened these for it alone.
                .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
                .collect()
        })
        .unwrap_or_default()
}

/// One accepted connection: check the command, run our own program with it and its data streams,
/// pump its stdio.
async fn serve(conn: Connection, program: PathBuf, mut send: SendStream, mut recv: RecvStream, sessions: Sessions) -> Result<()> {
    let (token, streams, connections, words) = read_command(&mut recv).await?;
    // words[0] is the program the client named; we run ours.
    let arguments = words.get(1..).unwrap_or_default();
    if !arguments.iter().any(|a| a == "--server") || !arguments.iter().all(|a| allowed(a)) {
        bail!("refused command {words:?}");
    }
    // The server's data streams: it writes to `out` and reads from `input`; we hold the other ends.
    let (mut out_child, mut out_ours, mut in_child, mut in_ours) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for _ in 0..streams {
        let (read, write) = std::io::pipe()?;
        out_child.push(OwnedFd::from(write));
        out_ours.push(OwnedFd::from(read));
        let (read, write) = std::io::pipe()?;
        in_child.push(OwnedFd::from(read));
        in_ours.push(OwnedFd::from(write));
    }
    let list = |fds: &[OwnedFd]| fds.iter().map(|fd| fd.as_raw_fd().to_string()).collect::<Vec<_>>().join(",");
    let mut command = Command::new(&program);
    command.args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    if streams > 0 {
        command.env("XS_DATA_OUT_FDS", list(&out_child)).env("XS_DATA_IN_FDS", list(&in_child));
        let keep: Vec<RawFd> = out_child.iter().chain(&in_child).map(AsRawFd::as_raw_fd).collect();
        // SAFETY: between fork and exec only fcntl runs, on descriptors this process owns.
        unsafe {
            command.pre_exec(move || {
                for &fd in &keep {
                    if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn().with_context(|| format!("starting {}", program.display()))?;
    drop(out_child);
    drop(in_child);
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut side = conn.open_uni().await?;
    side.write_all(&[SIDE]).await?;
    // The data connections the client opened for this transfer, once they have all arrived; without
    // any, the data streams share this connection.
    let mut data_conns = vec![conn.clone()];
    if connections > 0 {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if sessions.lock().unwrap().get(&token).is_some_and(|c| c.len() >= connections as usize) {
                data_conns = sessions.lock().unwrap().remove(&token).unwrap();
                break;
            }
            if tokio::time::Instant::now() > deadline {
                bail!("only some of the {connections} data connections arrived");
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
    let sinks: Sinks = std::sync::Arc::new(std::sync::Mutex::new(in_ours.into_iter().map(Some).collect()));
    for data_conn in &data_conns {
        tokio::spawn(accept_streams(data_conn.clone(), sinks.clone(), None));
    }
    for (index, fd) in out_ours.into_iter().enumerate() {
        tokio::spawn(send_data(data_conns[index % data_conns.len()].clone(), index as u32, fd));
    }

    let input = tokio::spawn(async move {
        let _ = pump(recv, &mut stdin).await;
        let _ = stdin.shutdown().await;
    });
    let output = tokio::spawn(async move {
        let copied = pump(stdout, &mut send).await;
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

async fn listen(allowed: HashSet<EndpointId>, any: bool, program: PathBuf, port: Option<u16>) -> Result<()> {
    let endpoint = make_endpoint(vec![ALPN.to_vec()], port).await?;
    let sessions: Sessions = Default::default();
    endpoint.online().await;
    eprintln!("xs-helper listening as {}", endpoint.id());
    while let Some(incoming) = endpoint.accept().await {
        let allowed = allowed.clone();
        let program = program.clone();
        let sessions = sessions.clone();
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
            let opened = async {
                let (send, mut recv) = conn.accept_bi().await?;
                let kind = recv.read_u8().await?;
                anyhow::Ok((send, recv, kind))
            };
            let (send, mut recv, kind) = match opened.await {
                Ok(opened) => opened,
                Err(error) => return eprintln!("connection from {} failed: {error:#}", peer.fmt_short()),
            };
            if kind == DATA_CONN {
                let mut token = [0u8; 16];
                if recv.read_exact(&mut token).await.is_ok() {
                    sessions.lock().unwrap().entry(token).or_default().push(conn);
                }
                return;
            }
            eprintln!("transfer from {}", peer.fmt_short());
            if let Err(error) = serve(conn, program, send, recv, sessions).await {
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

/// With XS_HELPER_VERBOSE, at the end: each connection's selected path as QUIC saw it, to tell a CPU
/// limit (few packets per system call, full-sized packets, no losses) from a congestion one.
fn report_stats(label: &str, conn: &Connection) {
    for path in conn.paths().iter().filter(|p| p.is_selected()) {
        let s = path.stats();
        let per_packet = if s.sent_packets > 0 { s.sent_bytes / s.sent_packets } else { 0 };
        let tx_batch = if s.udp_tx.ios > 0 { s.udp_tx.datagrams as f64 / s.udp_tx.ios as f64 } else { 0.0 };
        let rx_batch = if s.udp_rx.ios > 0 { s.udp_rx.datagrams as f64 / s.udp_rx.ios as f64 } else { 0.0 };
        eprintln!(
            "xs-helper: {label}: rtt {:?} cwnd {} congestion events {} lost {}/{} packets, {} B a packet, \
             tx {} datagrams in {} calls ({tx_batch:.1} each), rx {} in {} ({rx_batch:.1} each)",
            s.rtt, s.cwnd, s.congestion_events, s.lost_packets, s.sent_packets, per_packet,
            s.udp_tx.datagrams, s.udp_tx.ios, s.udp_rx.datagrams, s.udp_rx.ios
        );
    }
}

/// The remote-shell side: dial the peer, send xs's command, be its stdin and stdout, and carry its
/// data streams if it handed us any.
async fn connect(peer: EndpointId, command: Vec<String>) -> Result<i32> {
    let send_fds = inherited_fds("XS_HELPER_SEND_FDS");
    let recv_fds = inherited_fds("XS_HELPER_RECV_FDS");
    let streams = if !send_fds.is_empty() && send_fds.len() == recv_fds.len() { send_fds.len() as u32 } else { 0 };
    let endpoint = make_endpoint(vec![], None).await?;
    // XS_HELPER_PEER_ADDR: addresses the peer is known to listen on (its `listen --port`), tried at once.
    let mut addr = EndpointAddr::from(peer);
    for known in std::env::var("XS_HELPER_PEER_ADDR").unwrap_or_default().split(',').filter(|a| !a.is_empty()) {
        addr = addr.with_ip_addr(known.trim().parse().context("XS_HELPER_PEER_ADDR takes IP:PORT")?);
    }
    let conn = endpoint.connect(addr.clone(), ALPN).await.map_err(|e| anyhow!("connecting to {peer}: {e}"))?;
    if std::env::var_os("XS_HELPER_VERBOSE").is_some() {
        tokio::spawn(report_paths(conn.clone()));
    }
    // XS_HELPER_CONNECTIONS=K: the data streams spread over K more connections, each from an endpoint
    // (a UDP socket) of its own, so their packets are handled on several threads, not one.
    let connections = if streams > 0 {
        std::env::var("XS_HELPER_CONNECTIONS").ok().and_then(|k| k.parse::<u32>().ok()).unwrap_or(0).min(MAX_CONNECTIONS)
    } else {
        0
    };
    let mut token = [0u8; 16];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut token)?;
    let mut extra = Vec::new();
    for _ in 0..connections {
        let data_endpoint = make_endpoint(vec![], None).await?;
        let data_conn = data_endpoint.connect(addr.clone(), ALPN).await.map_err(|e| anyhow!("connecting to {peer}: {e}"))?;
        let (mut hello, _) = data_conn.open_bi().await?;
        hello.write_all(&[DATA_CONN]).await?;
        hello.write_all(&token).await?;
        extra.push((data_endpoint, data_conn));
    }
    let data_conns: Vec<Connection> =
        if extra.is_empty() { vec![conn.clone()] } else { extra.iter().map(|(_, c)| c.clone()).collect() };
    let (mut send, recv) = conn.open_bi().await?;
    write_command(&mut send, &token, streams, connections, &command).await?;
    let (side_tx, side_rx) = tokio::sync::oneshot::channel();
    let sinks: Sinks =
        std::sync::Arc::new(std::sync::Mutex::new(if streams > 0 { recv_fds.into_iter().map(Some).collect() } else { Vec::new() }));
    tokio::spawn(accept_streams(conn.clone(), sinks.clone(), Some(side_tx)));
    for (_, data_conn) in &extra {
        tokio::spawn(accept_streams(data_conn.clone(), sinks.clone(), None));
    }
    if streams > 0 {
        for (index, fd) in send_fds.into_iter().enumerate() {
            tokio::spawn(send_data(data_conns[index % data_conns.len()].clone(), index as u32, fd));
        }
    }
    let input = tokio::spawn(async move {
        let _ = pump(tokio::io::stdin(), &mut send).await;
        let _ = send.finish();
    });
    let output = tokio::spawn(async move { pump(recv, &mut tokio::io::stdout()).await });
    let mut side = side_rx.await.map_err(|_| anyhow!("the connection ended before the server's status"))?;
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
    if std::env::var_os("XS_HELPER_VERBOSE").is_some() {
        report_stats("control", &conn);
        for (index, (_, data_conn)) in extra.iter().enumerate() {
            report_stats(&format!("data connection {index}"), data_conn);
        }
    }
    conn.close(0u32.into(), b"done");
    for (data_endpoint, data_conn) in extra {
        data_conn.close(0u32.into(), b"done");
        data_endpoint.close().await;
    }
    endpoint.close().await;
    Ok(code)
}

fn usage() -> ! {
    eprintln!(
        "usage: xs-helper id\n       xs-helper listen (--allow ID ... | --allow-any) [--program PATH] [--port N]\n       \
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
            let (mut allowed, mut any, mut program, mut port) = (HashSet::new(), false, PathBuf::from("xs"), None);
            let mut rest = args[1..].iter();
            while let Some(arg) = rest.next() {
                match arg.as_str() {
                    "--allow" => {
                        let id = rest.next().unwrap_or_else(|| usage());
                        allowed.insert(id.parse::<EndpointId>().context("--allow takes an ID")?);
                    }
                    "--allow-any" => any = true,
                    "--program" => program = PathBuf::from(rest.next().unwrap_or_else(|| usage())),
                    "--port" => port = Some(rest.next().unwrap_or_else(|| usage()).parse().context("--port takes a number")?),
                    _ => usage(),
                }
            }
            if allowed.is_empty() && !any {
                usage();
            }
            listen(allowed, any, program, port).await?;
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
