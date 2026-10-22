//! xs-rs: a Linux client and server that speak the C++ xs version 4 stream.
//! The MVP carries regular files, directories, symlinks and FIFOs with modes
//! and nanosecond mtimes; unchanged files are compared on size and whole seconds.

mod acls;
mod cli;
mod compression;
mod config;
mod delta;
mod ffi;
mod filter;
mod idmap;
mod output;
mod parallel;
mod protocol;
mod resume;
mod scan;
mod transfer;
mod xattr;

use std::ffi::{OsStr, OsString};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use xs_wire::config::Config;
use xs_wire::io_control::{ActivityReader, IoControl, Watchdog};
use xs_wire::{Decoder, Encoder, Frame};

use crate::config::read_configuration;
use crate::protocol::{feature, frame_type, msg_kind, Options};
use crate::transfer::{run_receiver, run_sender};

/// Data streams (`feature::DATA_STREAMS`) beside the protocol stream, for a transport that carries
/// several (xs-helper over iroh). A server gets them from the transport that started it:
/// XS_DATA_OUT_FDS lists descriptors to send DATA on, XS_DATA_IN_FDS ones to receive it from. A client
/// asks for N of each with XS_DATA_STREAMS=N; it makes the pipes and hands its remote shell the far
/// ends as XS_HELPER_SEND_FDS (what the shell reads and sends) and XS_HELPER_RECV_FDS (what it fills).
#[derive(Default)]
struct DataStreams {
    out: Vec<std::fs::File>,
    input: Vec<std::fs::File>,
    /// A client's far ends, for its remote shell; closed here once the shell has them.
    peer_send: Vec<std::fs::File>,
    peer_recv: Vec<std::fs::File>,
}

static DATA_STREAMS: std::sync::Mutex<Option<DataStreams>> = std::sync::Mutex::new(None);

impl DataStreams {
    fn available() -> bool {
        DATA_STREAMS.lock().unwrap().as_ref().is_some_and(|d| !d.out.is_empty() && d.out.len() == d.input.len())
    }

    /// What this end uses, taken once: the sender's data outputs and the receiver's data inputs.
    fn take() -> DataStreams {
        DATA_STREAMS.lock().unwrap().take().unwrap_or_default()
    }

    fn inherited() {
        use std::os::unix::io::FromRawFd;
        let list = |name: &str| -> Vec<std::fs::File> {
            std::env::var(name)
                .ok()
                .map(|value| {
                    value
                        .split(',')
                        .filter_map(|fd| fd.trim().parse::<i32>().ok())
                        // SAFETY: the transport that started this process opened these for it alone.
                        .map(|fd| unsafe { std::fs::File::from_raw_fd(fd) })
                        .collect()
                })
                .unwrap_or_default()
        };
        let streams = DataStreams { out: list("XS_DATA_OUT_FDS"), input: list("XS_DATA_IN_FDS"), ..Default::default() };
        if !streams.out.is_empty() || !streams.input.is_empty() {
            *DATA_STREAMS.lock().unwrap() = Some(streams);
        }
    }

    /// A client's pipes for XS_DATA_STREAMS=N, made before its hello advertises them.
    fn for_client() -> io::Result<()> {
        let Some(count) = std::env::var("XS_DATA_STREAMS").ok().and_then(|n| n.parse::<usize>().ok()).filter(|&n| n > 0) else {
            return Ok(());
        };
        let mut streams = DataStreams::default();
        for _ in 0..count.min(64) {
            let (read, write) = ffi::make_pipe()?;
            streams.out.push(write);
            streams.peer_send.push(read);
            let (read, write) = ffi::make_pipe()?;
            streams.input.push(read);
            streams.peer_recv.push(write);
        }
        *DATA_STREAMS.lock().unwrap() = Some(streams);
        Ok(())
    }

    /// The remote shell's environment and inherited descriptors, set on its command before spawn.
    fn hand_to(command: &mut Command) -> io::Result<()> {
        use std::os::unix::io::AsRawFd;
        let guard = DATA_STREAMS.lock().unwrap();
        let Some(streams) = guard.as_ref() else {
            return Ok(());
        };
        let join = |files: &[std::fs::File]| -> io::Result<String> {
            let mut fds = Vec::new();
            for file in files {
                ffi::inheritable(file.as_raw_fd(), true)?;
                fds.push(file.as_raw_fd().to_string());
            }
            Ok(fds.join(","))
        };
        command.env("XS_HELPER_SEND_FDS", join(&streams.peer_send)?);
        command.env("XS_HELPER_RECV_FDS", join(&streams.peer_recv)?);
        Ok(())
    }

    /// After the shell started: its ends are its own now.
    fn close_peer_ends() {
        if let Some(streams) = DATA_STREAMS.lock().unwrap().as_mut() {
            streams.peer_send.clear();
            streams.peer_recv.clear();
        }
    }
}

const VERSION: u64 = 4;
const MAGIC: &[u8; 6] = b"XSYNC\x01";
const SUPPORTED: u64 = feature::CORE
    | feature::ZSTD
    | feature::IDMAP
    | feature::IO_CONTROL
    | feature::DIR_CHILDREN
    | feature::COMPRESS_POLICY
    | feature::CHOWN
    | feature::OUTPUT
    | feature::DIR_OUTPUT
    | feature::HLINK
    | feature::RESUME
    | feature::DELTA
    | feature::FILTERS
    | feature::MERGE_FILTERS
    | feature::CVS_FILTERS
    | feature::RELATIVE
    | feature::FILES_FROM
    | feature::XATTRS
    | feature::XATTR_STREAM
    | feature::ACL_POSIX
    | feature::PROGRESS_ACK;

/// What a client advertises: the compression policy frame exists only with `-z`,
/// the ownership override only with `--chown`, output only when the caller asked
/// for file events, and progress acknowledgments only for a pushing `--progress`.
fn client_advertised(options: &Options, verbose: i64, role: u8) -> u64 {
    let mut features = SUPPORTED;
    if DataStreams::available() {
        features |= feature::DATA_STREAMS;
    }
    if !options.compress {
        features &= !feature::COMPRESS_POLICY;
    }
    if !options.ownership.requested() {
        features &= !feature::CHOWN;
    }
    if !options.output_enabled(verbose) {
        features &= !(feature::OUTPUT | feature::DIR_OUTPUT);
    }
    if !options.hard_links {
        features &= !feature::HLINK;
    }
    if options.whole_file {
        features &= !(feature::RESUME | feature::DELTA);
    }
    if !options.filters.needs_extended() {
        features &= !feature::FILTERS;
    }
    if !options.filters.has_merges() {
        features &= !feature::MERGE_FILTERS;
    }
    if !options.filters.has_merges() && !options.filters.has_cvs() {
        features &= !feature::CVS_FILTERS;
    }
    if !options.relative {
        features &= !feature::RELATIVE;
    }
    if !options.files_from_set {
        features &= !feature::FILES_FROM;
    }
    if options.xattrs == 0 {
        features &= !(feature::XATTRS | feature::XATTR_STREAM);
    }
    if !options.acls {
        features &= !(feature::ACL_POSIX | feature::ACL_DARWIN | feature::ACL_UUID);
    }
    if role != b'R' || !options.progress {
        features &= !feature::PROGRESS_ACK;
    }
    features
}

struct Hello {
    role: u8,
    features: u64,
    options: Options,
    paths: Vec<Vec<u8>>,
}

fn options_from_flags(flags: &[bool; 32], ints: &[i64; 7]) -> Options {
    Options {
        recursive: flags[0],
        links: flags[2],
        copy_links: flags[3],
        perms: flags[4],
        times: flags[5],
        group: flags[6],
        owner: flags[7],
        devices: flags[8],
        specials: flags[9],
        compress: flags[10],
        ignore_times: flags[18],
        numeric_ids: flags[25],
        itemize_level: u32::from(flags[26]),
        partial: flags[27],
        jobs: ints[5],
        compress_level: ints[1],
        ..Options::default()
    }
}

fn read_hello(payload: &[u8]) -> io::Result<(u64, Hello)> {
    let mut d = Decoder::new(payload);
    if d.raw(MAGIC.len()).map_err(protocol::decode_err)? != MAGIC {
        return protocol::bad("protocol error: bad hello from client");
    }
    let version = d.var().map_err(protocol::decode_err)?;
    let role = d.byte().map_err(protocol::decode_err)?;
    if version != VERSION {
        return Ok((version, Hello { role, features: 0, options: Options::default(), paths: Vec::new() }));
    }
    let features = d.var().map_err(protocol::decode_err)?;
    let mut flags = [false; 32];
    for flag in flags.iter_mut() {
        *flag = d.byte().map_err(protocol::decode_err)? != 0;
    }
    let mut ints = [0i64; 7];
    for value in ints.iter_mut() {
        *value = d.svar().map_err(protocol::decode_err)?;
    }
    let rules = d.var().map_err(protocol::decode_err)?;
    if rules > 100_000 {
        return protocol::bad("protocol error: too many filter rules");
    }
    let mut filters = crate::filter::FilterList::default();
    for _ in 0..rules {
        let rule = d.str().map_err(protocol::decode_err)?.to_vec();
        filters.add_filter(&rule).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("protocol error: bad filter rule from client: {error}")))?;
    }
    let count = d.var().map_err(protocol::decode_err)?;
    if count > 1024 {
        return protocol::bad("protocol error: too many paths");
    }
    let mut paths = Vec::with_capacity(count as usize);
    for _ in 0..count {
        paths.push(d.str().map_err(protocol::decode_err)?.to_vec());
    }
    if !d.is_empty() {
        return protocol::bad("protocol error: trailing hello");
    }
    let mut options = options_from_flags(&flags, &ints);
    options.filters = filters;
    Ok((version, Hello { role, features, options, paths }))
}

fn write_message(output: &mut impl Write, kind: u8, code: u64, text: &str) -> io::Result<()> {
    let message = xs_wire::Message { kind, code, text: text.to_string() };
    xs_wire::write_frame(output, frame_type::MSG, &message.encode())
}

/// The server's protocol streams: stdin, and a duplicate of stdout, with fd 1 itself
/// pointed at /dev/null so nothing else can write protocol bytes (`remote.cpp:3218-3221`).
/// Both are plain files: `io::stdout()` is line buffered, and binary frames are full of newlines.
fn protocol_stdio() -> io::Result<(std::fs::File, std::fs::File)> {
    use std::os::unix::io::{AsFd, AsRawFd, FromRawFd};
    let output = std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let null = std::fs::OpenOptions::new().write(true).open("/dev/null")?;
    ffi::redirect(null.as_raw_fd(), 1)?;
    // SAFETY: fd 0 is this process's stdin, which nothing else reads once the server runs.
    let input = unsafe { std::fs::File::from_raw_fd(0) };
    Ok((input, output))
}

/// The protocol input: it waits for data in polls of 100 ms, so the reader sees a worker's
/// stop request even when the peer goes quiet without closing its end.
struct StoppableInput<F> {
    inner: F,
    control: Arc<IoControl>,
}

impl<F: Read + std::os::unix::io::AsRawFd> Read for StoppableInput<F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.control.stop_requested() {
                return Err(io::Error::other("stopped after a failure"));
            }
            if ffi::readable_within(self.inner.as_raw_fd(), 100)? {
                return self.inner.read(buffer);
            }
        }
    }
}

fn server<R: Read, W: Write + Send + 'static>(
    reader: &mut R,
    mut writer: W,
    server_options: &Options,
    control: Arc<IoControl>,
) -> io::Result<i32> {
    let _watchdog = Watchdog::spawn(control.clone());
    let mut input = ActivityReader::new(reader, control.clone());
    let Some(frame) =
        xs_wire::read_frame(&mut input).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?
    else {
        return Ok(2);
    };
    if frame.kind != frame_type::HELLO {
        write_message(&mut writer, msg_kind::FATAL, 2, "protocol error: expected HELLO")?;
        writer.flush()?;
        return Ok(2);
    }
    let (version, mut hello) = read_hello(&frame.payload)?;
    hello.options.ownership = server_options.ownership.clone();
    // Automatic compression is a pushing client's choice: a server compresses only when the
    // client asks with -z, since an explicit "no compression" on its side never reaches the wire.
    hello.options.auto_compress = false;
    if version != VERSION {
        let text = format!("protocol version mismatch: client {version}, server {VERSION} (supports 4 and 3)");
        write_message(&mut writer, msg_kind::FATAL, 2, &text)?;
        writer.flush()?;
        return Ok(2);
    }
    if hello.role != b'R' && hello.role != b'S' {
        write_message(&mut writer, msg_kind::FATAL, 2, "protocol error: malformed hello options or role")?;
        writer.flush()?;
        return Ok(2);
    }
    let supported = if DataStreams::available() { SUPPORTED | feature::DATA_STREAMS } else { SUPPORTED };
    let features = hello.features & supported;
    if features & feature::XATTR_STREAM != 0 && features & feature::XATTRS == 0 {
        write_message(&mut writer, msg_kind::FATAL, 2, "protocol error: xattr streaming requires xattr metadata")?;
        writer.flush()?;
        return Ok(2);
    }
    if features & feature::XATTRS != 0 && features & feature::XATTR_STREAM == 0 {
        write_message(&mut writer, msg_kind::FATAL, 4, "peer does not support streamed --xattrs")?;
        writer.flush()?;
        return Ok(4);
    }
    if hello.features & feature::ACL_UUID != 0 && hello.features & feature::ACL_DARWIN == 0 {
        write_message(&mut writer, msg_kind::FATAL, 2, "protocol error: ACL UUID principals require Darwin ACL metadata")?;
        writer.flush()?;
        return Ok(2);
    }
    if hello.features & (feature::ACL_POSIX | feature::ACL_DARWIN) == (feature::ACL_POSIX | feature::ACL_DARWIN) {
        write_message(&mut writer, msg_kind::FATAL, 2, "protocol error: ambiguous ACL style")?;
        writer.flush()?;
        return Ok(2);
    }
    if (server_options.acls || hello.features & (feature::ACL_POSIX | feature::ACL_DARWIN) != 0)
        && features & acls::NATIVE_ACL == 0
    {
        write_message(&mut writer, msg_kind::FATAL, 4, "peer does not support the required ACL style")?;
        writer.flush()?;
        return Ok(4);
    }
    hello.options.acls = features & acls::NATIVE_ACL != 0;
    hello.options.hard_links = features & feature::HLINK != 0;
    hello.options.am_server = true;
    hello.options.pushing = hello.role == b'R' && !server_options.local_peer;
    if hello.options.ownership.requested() && features & feature::CHOWN == 0 {
        write_message(&mut writer, msg_kind::FATAL, 4, "peer does not support --chown")?;
        writer.flush()?;
        return Ok(4);
    }
    if !hello.options.numeric_ids
        && (hello.options.owner || hello.options.group || hello.options.ownership.requested())
        && features & feature::IDMAP == 0
    {
        write_message(&mut writer, msg_kind::FATAL, 4, "peer does not support user/group name mapping (use --numeric-ids)")?;
        writer.flush()?;
        return Ok(4);
    }
    let mut answer = Encoder::new();
    answer.raw(MAGIC).var(VERSION).var(features);
    xs_wire::write_frame(&mut writer, frame_type::HELLO, &answer.bytes)?;
    writer.flush()?;
    control.note_write(true);
    if let Err((code, text)) = read_configuration(&mut input, &mut writer, &mut hello.options, features, hello.role, &control) {
        write_message(&mut writer, msg_kind::FATAL, code as u64, &text)?;
        writer.flush()?;
        return Ok(code);
    }
    if hello.role == b'R' {
        if hello.options.ownership.user_set {
            hello.options.owner = true;
        }
        if hello.options.ownership.group_set {
            hello.options.group = true;
        }
        if let Err(text) = hello.options.ownership.init() {
            write_message(&mut writer, msg_kind::FATAL, 1, &text)?;
            writer.flush()?;
            return Ok(1);
        }
    }

    if hello.role == b'R' {
        let dest = hello.paths.first().cloned().unwrap_or_else(|| b".".to_vec());
        let dest = cli::expand_home(&dest);
        run_receiver(&mut input, writer, &hello.options, features, &dest, control, None, DataStreams::take().input)
    } else {
        let sources: Vec<OsString> = hello.paths.iter().map(|path| OsString::from_vec(cli::expand_home(path))).collect();
        run_sender(&mut input, writer, &hello.options, features, &sources, control, None, DataStreams::take().out)
    }
}

fn client_hello(cli: &cli::Cli, role: u8, paths: &[OsString]) -> Vec<u8> {
    let o = &cli.options;
    let mut e = Encoder::new();
    e.raw(MAGIC).var(VERSION).byte(role).var(client_advertised(o, cli.verbose, role));
    let flags = [
        o.recursive,
        false,
        o.links,
        o.copy_links,
        o.perms,
        o.times,
        o.group,
        o.owner,
        o.devices,
        o.specials,
        o.compress,
        false,
        false,
        false,
        false,
        false,
        false,
        false,
        o.ignore_times,
        false,
        false,
        false,
        false,
        false,
        false,
        o.numeric_ids,
        o.itemize_level > 0 || o.out_format_set,
        o.partial,
        false,
        false,
        false,
        false,
    ];
    for flag in flags {
        e.byte(flag as u8);
    }
    for value in [cli.verbose, o.compress_level, 0, 0, 0, o.jobs, 0] {
        e.svar(value);
    }
    let rules = if o.filters.needs_extended() { Vec::new() } else { o.filters.to_strings() };
    e.var(rules.len() as u64);
    for rule in &rules {
        e.str(rule);
    }
    e.var(paths.len() as u64);
    for path in paths {
        e.str(path.as_bytes());
    }
    e.into_bytes()
}

fn spawn_peer(cli: &cli::Cli, host: &[u8], local: bool) -> io::Result<Child> {
    if local {
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("--server").arg("--local-peer");
        if cli.options.ownership.requested() {
            let mut value = cli.options.ownership.user.clone();
            if cli.options.ownership.group_set {
                value.push(b':');
                value.extend_from_slice(&cli.options.ownership.group);
            }
            let mut argument = b"--chown=".to_vec();
            argument.extend_from_slice(&value);
            command.arg(OsString::from_vec(argument));
        }
        return command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn();
    }
    let rsh = cli
        .rsh
        .clone()
        .or_else(|| std::env::var_os("XSYNC_RSH"))
        .or_else(|| std::env::var_os("RSYNC_RSH"))
        .unwrap_or_else(|| OsString::from("ssh"));
    let words = cli::split_words(&rsh);
    if words.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty remote shell command"));
    }
    let mut command = Command::new(&words[0]);
    command.args(&words[1..]);
    command.arg(OsStr::from_bytes(host));
    match &cli.rsync_path {
        Some(program) => {
            command.arg(program);
        }
        None => {
            command.arg("xs");
        }
    }
    command.arg("--server");
    DataStreams::hand_to(&mut command)?;
    let child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn();
    DataStreams::close_peer_ends();
    child
}

fn load_files_from(cli: &mut cli::Cli) -> io::Result<Vec<u8>> {
    let Some(path) = cli.files_from.clone() else {
        return Ok(Vec::new());
    };
    use std::os::unix::ffi::OsStrExt;
    if path.as_bytes() == b"-" {
        let mut content = Vec::new();
        io::stdin().read_to_end(&mut content)?;
        Ok(content)
    } else {
        std::fs::read(path)
    }
}

fn run_client(cli: &mut cli::Cli) -> io::Result<i32> {
    if cli.paths.len() < 2 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "usage: xs-rs [options] SRC... DEST"));
    }
    let files_content = load_files_from(cli)?;
    if cli.options.files_from_set {
        let mut record = Vec::new();
        let mut names = Vec::new();
        crate::config::parse_names(&files_content, cli.options.from0, &mut names, &mut record);
        cli.options.file_names = names;
    }
    let specs: Vec<cli::RemoteSpec> = cli.paths.iter().map(|path| cli::parse_remote(path)).collect();
    let remote_indices: Vec<usize> = specs.iter().enumerate().filter(|(_, spec)| spec.remote).map(|(i, _)| i).collect();
    let local = remote_indices.is_empty();
    let push = local || remote_indices.iter().all(|&i| i + 1 == cli.paths.len());
    let (host, remote_paths, local_sources, local_dest): (Vec<u8>, Vec<Vec<u8>>, Vec<OsString>, Vec<u8>) = if local {
        let dest = cli.paths.last().unwrap().as_bytes().to_vec();
        (Vec::new(), vec![dest.clone()], cli.paths[..cli.paths.len() - 1].to_vec(), dest)
    } else if push {
        let dest_spec = &specs[*remote_indices.last().unwrap()];
        (dest_spec.host.clone(), vec![dest_spec.path.clone()], cli.paths[..cli.paths.len() - 1].to_vec(), Vec::new())
    } else {
        let dest = cli.paths.last().unwrap().as_bytes().to_vec();
        let sources: Vec<OsString> = cli.paths[..cli.paths.len() - 1].to_vec();
        let mut remote = Vec::new();
        for &index in &remote_indices {
            remote.push(specs[index].path.clone());
        }
        (specs[remote_indices[0]].host.clone(), remote, sources, dest)
    };
    let role = if push { b'R' } else { b'S' };
    cli.options.pushing = push;
    if !local {
        DataStreams::for_client()?;
    }
    let hello_paths: Vec<OsString> = remote_paths.iter().map(|p| OsString::from_vec(p.clone())).collect();
    let hello = client_hello(cli, role, &hello_paths);

    let mut child = spawn_peer(cli, &host, local)?;
    let control = Arc::new(IoControl::new());
    control.configure(0, cli.options.timeout, false);
    let _watchdog = Watchdog::spawn(control.clone());
    let stdout = StoppableInput { inner: child.stdout.take().unwrap(), control: control.clone() };
    let mut input = ActivityReader::new(BufReader::with_capacity(256 << 10, stdout), control.clone());
    let mut output = BufWriter::new(child.stdin.take().unwrap());
    xs_wire::write_frame(&mut output, frame_type::HELLO, &hello)?;
    output.flush()?;
    control.note_write(true);

    let reply: Frame = loop {
        let Some(frame) = protocol::read_checked(&mut input, false, 0)? else {
            let status = child.wait()?;
            return Ok(status.code().unwrap_or(12));
        };
        match frame.kind {
            frame_type::HELLO => break frame,
            frame_type::MSG => {
                let message = xs_wire::Message::decode(&frame.payload).map_err(protocol::decode_err)?;
                if message.kind == msg_kind::FATAL {
                    if !message.text.is_empty() {
                        eprintln!("xs-rs: {}", message.text);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(message.code as i32);
                }
                if !message.text.is_empty() {
                    eprintln!("xs-rs: {}", message.text);
                }
            }
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return protocol::bad(format!("protocol error: unexpected frame {other} from server"));
            }
        }
    };
    let mut d = Decoder::new(&reply.payload);
    if d.raw(MAGIC.len()).map_err(protocol::decode_err)? != MAGIC {
        return protocol::bad("protocol error: the remote side did not answer as xs");
    }
    let version = d.var().map_err(protocol::decode_err)?;
    if version != VERSION {
        eprintln!("xs-rs: protocol version mismatch: client {VERSION}, server {version}");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(2);
    }
    let features = d.var().map_err(protocol::decode_err)? & client_advertised(&cli.options, cli.verbose, role);
    if !d.is_empty() {
        return protocol::bad("protocol error: malformed server hello");
    }
    if cli.options.hard_links && features & feature::HLINK == 0 {
        eprintln!("xs-rs: peer does not support hard-link preservation");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if cli.options.ownership.requested() && features & feature::CHOWN == 0 {
        eprintln!("xs-rs: peer does not support --chown");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if !cli.options.numeric_ids
        && (cli.options.owner || cli.options.group || cli.options.ownership.requested())
        && features & feature::IDMAP == 0
    {
        eprintln!("xs-rs: peer does not support user/group name mapping (use --numeric-ids)");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if (cli.options.bwlimit != 0 || cli.options.timeout != 0) && features & feature::IO_CONTROL == 0 {
        eprintln!("xs-rs: peer does not support bandwidth limits and idle timeouts");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if cli.options.compress
        && cli.options.skip_compress_set
        && role == b'S'
        && features & feature::COMPRESS_POLICY == 0
    {
        eprintln!("xs-rs: peer does not support --skip-compress");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if cli.options.files_from_set && features & feature::FILES_FROM == 0 {
        eprintln!("xs-rs: peer does not support --files-from");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if cli.options.relative && features & feature::RELATIVE == 0 {
        eprintln!("xs-rs: peer does not support --relative");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if cli.options.filters.needs_extended() && features & feature::FILTERS == 0 {
        eprintln!("xs-rs: peer does not support extended filters");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if features & feature::XATTR_STREAM != 0 && features & feature::XATTRS == 0 {
        eprintln!("xs-rs: protocol error: xattr streaming requires xattr metadata");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(2);
    }
    if cli.options.xattrs != 0 && features & feature::XATTRS == 0 {
        eprintln!("xs-rs: peer does not support --xattrs");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if features & feature::XATTRS != 0 && features & feature::XATTR_STREAM == 0 {
        eprintln!("xs-rs: peer does not support streamed --xattrs");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if cli.options.acls && features & acls::NATIVE_ACL == 0 {
        eprintln!("xs-rs: peer does not support the required ACL style");
        let _ = child.kill();
        let _ = child.wait();
        return Ok(4);
    }
    if features & feature::IO_CONTROL != 0 {
        let config = Config::Io { bwlimit: cli.options.bwlimit, timeout: u64::from(cli.options.timeout) }.encode();
        control.configure(cli.options.bwlimit, cli.options.timeout, true);
        xs_wire::write_frame(&mut output, config.kind, &config.payload)?;
        output.flush()?;
        control.note_write(true);
    }
    if features & feature::COMPRESS_POLICY != 0 {
        let config = Config::Compress {
            explicit_level: cli.options.compress_level_explicit,
            skip_compress: cli.options.skip_compress.clone(),
        }
        .encode();
        xs_wire::write_frame(&mut output, config.kind, &config.payload)?;
        output.flush()?;
        control.note_write(true);
    }
    if features & feature::XATTRS != 0 {
        let config = Config::Xattr(cli.options.xattrs).encode();
        xs_wire::write_frame(&mut output, config.kind, &config.payload)?;
        output.flush()?;
        control.note_write(true);
    }
    if features & acls::NATIVE_ACL != 0 {
        let config = Config::Acl.encode();
        xs_wire::write_frame(&mut output, config.kind, &config.payload)?;
        output.flush()?;
        control.note_write(true);
    }
    if features & feature::CHOWN != 0 {
        let (user, group) = if push {
            (cli.options.ownership.user.clone(), cli.options.ownership.group.clone())
        } else {
            (Vec::new(), Vec::new())
        };
        let config = Config::Chown { user, group }.encode();
        xs_wire::write_frame(&mut output, config.kind, &config.payload)?;
        output.flush()?;
        control.note_write(true);
    }
    if features & feature::RELATIVE != 0 {
        let config = Config::Relative.encode();
        xs_wire::write_frame(&mut output, config.kind, &config.payload)?;
        output.flush()?;
        control.note_write(true);
    }
    if features & feature::FILES_FROM != 0 {
        let config = Config::Files { mode: 1, from0: cli.options.from0, path: Vec::new() }.encode();
        xs_wire::write_frame(&mut output, config.kind, &config.payload)?;
        output.flush()?;
        let mut written = 0;
        while written < files_content.len() {
            let end = (written + 65536).min(files_content.len());
            let frame = xs_wire::config::files_data(&files_content[written..end]).map_err(protocol::decode_err)?;
            xs_wire::write_frame(&mut output, frame.kind, &frame.payload)?;
            written = end;
        }
        let end = xs_wire::config::files_end(files_content.len() as u64);
        xs_wire::write_frame(&mut output, end.kind, &end.payload)?;
        output.flush()?;
        let Some(frame) = protocol::read_checked(&mut input, true, features)? else {
            return Ok(12);
        };
        if frame.kind == frame_type::MSG {
            let message = xs_wire::Message::decode(&frame.payload).map_err(protocol::decode_err)?;
            if !message.text.is_empty() {
                eprintln!("xs-rs: {}", message.text);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Ok(message.code as i32);
        }
        if frame.kind != frame_type::FILES_CONFIG || frame.payload.len() != 1 || frame.payload[0] > 1 {
            return protocol::bad("protocol error: malformed files-from acknowledgement");
        }
        control.note_write(true);
    }
    if features & feature::FILTERS != 0 {
        let cvs = if features & feature::CVS_FILTERS != 0 { Some(cli.options.filters.has_cvs()) } else { None };
        let config = Config::Filter { cvs, rules: cli.options.filters.to_strings() }.encode();
        if config.payload.len() > 1024 * 1024 {
            eprintln!("xs-rs: filter configuration exceeds 1 MiB");
            let _ = child.kill();
            let _ = child.wait();
            return Ok(4);
        }
        xs_wire::write_frame(&mut output, config.kind, &config.payload)?;
        output.flush()?;
        control.note_write(true);
    }
    if features & feature::DIR_OUTPUT != 0 {
        let config = Config::Output {
            attrs: cli.options.output_attrs,
            unchanged: cli.options.output_unchanged,
            mkpath: cli.options.mkpath,
            delete_before: cli.options.delete_before,
        }
        .encode();
        xs_wire::write_frame(&mut output, config.kind, &config.payload)?;
        output.flush()?;
        control.note_write(true);
    }
    if !push {
        if let Err(text) = cli.options.ownership.init() {
            eprintln!("xs-rs: {text}");
            let _ = child.kill();
            let _ = child.wait();
            return Ok(1);
        }
    }

    if cli.verbose > 0 {
        let line: &[u8] = if push { b"sending incremental file list\n" } else { b"receiving incremental file list\n" };
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(line);
        let _ = stdout.flush();
    }
    let mut events = output::Output::new(&cli.options, cli.verbose);
    let result = if push {
        run_sender(&mut input, output, &cli.options, features, &local_sources, control, Some(&mut events), DataStreams::take().out)
    } else {
        run_receiver(&mut input, output, &cli.options, features, &local_dest, control, Some(&mut events), DataStreams::take().input)
    };
    events.flush();
    drop(input);
    if matches!(result, Ok(0)) {
        // DONE settled it: the receiver has published everything, and its code carries the
        // sender's. ssh delivers what is left and closes its channel on its own; waiting for
        // that costs a round trip. A failure still waits for the remote's status below.
        return Ok(0);
    }
    let status = child.wait()?;
    let code = result?;
    if code == 12 && status.code() == Some(30) {
        eprintln!("xs-rs: remote peer timed out in data send/receive");
        return Ok(30);
    }
    if code != 0 {
        Ok(code)
    } else {
        Ok(status.code().unwrap_or(0))
    }
}

fn main() {
    let mut cli = match cli::parse(std::env::args_os().skip(1).collect()) {
        Ok(cli) => cli,
        Err(message) => {
            eprintln!("xs-rs: {message}");
            std::process::exit(1);
        }
    };
    if cli.help {
        println!(
            "xs-rs: a Rust xs speaking the version 4 stream\n\n\
             usage: xs-rs [options] SRC... DEST\n       xs-rs --server\n\n\
             -a, --archive         archive mode\n\
             -j, --jobs=N          worker threads (default 4; -jN splits one large file)\n\
             -z, --compress        zstd frames\n\
                 --no-auto-compress  pushing without -z, never compress (by default a pushing\n\
                                   client compresses while the link is slower than compression)\n\
             -e COMMAND            remote shell (or $XSYNC_RSH, $RSYNC_RSH)\n\
                 --rsync-path=P    remote program\n\
                 --server          speak the server side on stdin/stdout"
        );
        return;
    }
    if cli.version {
        println!("xs-rs 0.1.0 (protocol 4)");
        return;
    }
    let result = if cli.server {
        DataStreams::inherited();
        match protocol_stdio() {
            Ok((input, output)) => {
                let control = Arc::new(IoControl::new());
                let input = StoppableInput { inner: input, control: control.clone() };
                let mut reader = BufReader::with_capacity(256 << 10, input);
                server(&mut reader, BufWriter::new(output), &cli.options, control)
            }
            Err(error) => Err(error),
        }
    } else {
        run_client(&mut cli)
    };
    match result {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("xs-rs: {error}");
            let code = if error.kind() == io::ErrorKind::InvalidData { 2 } else { 12 };
            std::process::exit(code);
        }
    }
}

#[cfg(test)]
mod worker_tests {
    use super::*;

    #[test]
    fn the_client_hello_carries_jobs_in_the_cpp_int_slot() {
        let cli = cli::parse(
            ["-a", "--jobs=3", "src", "dst"].iter().map(OsString::from).collect(),
        )
        .unwrap();
        let bytes = client_hello(&cli, b'R', &[OsString::from("dst")]);
        let mut d = Decoder::new(&bytes);
        assert_eq!(d.raw(MAGIC.len()).unwrap(), MAGIC);
        assert_eq!(d.var().unwrap(), VERSION);
        assert_eq!(d.byte().unwrap(), b'R');
        let _features = d.var().unwrap();
        for _ in 0..32 {
            d.byte().unwrap();
        }
        let ints: Vec<i64> = (0..7).map(|_| d.svar().unwrap()).collect();
        assert_eq!(ints, vec![cli.verbose, cli.options.compress_level, 0, 0, 0, 3, 0]);
    }

    #[test]
    fn partial_sets_the_wire_option_and_whole_file_withdraws_resume() {
        let cli = cli::parse(["-a", "-P", "src", "dst"].iter().map(OsString::from).collect()).unwrap();
        assert!(cli.options.partial && cli.options.progress);
        let advertised = client_advertised(&cli.options, cli.verbose, b'R');
        assert_ne!(advertised & feature::RESUME, 0);
        let bytes = client_hello(&cli, b'R', &[OsString::from("dst")]);
        let mut d = Decoder::new(&bytes);
        d.raw(MAGIC.len()).unwrap();
        d.var().unwrap();
        d.byte().unwrap();
        d.var().unwrap();
        let flags: Vec<u8> = (0..32).map(|_| d.byte().unwrap()).collect();
        assert_eq!(flags[27], 1, "the partial option is the 28th HELLO byte");
        let cli = cli::parse(["-a", "--whole-file", "src", "dst"].iter().map(OsString::from).collect()).unwrap();
        assert_eq!(client_advertised(&cli.options, cli.verbose, b'R') & feature::RESUME, 0);
    }

    #[test]
    fn a_zero_jobs_hello_matches_the_default_the_cpp_sends() {
        let cli = cli::parse(["-a", "src", "dst"].iter().map(OsString::from).collect()).unwrap();
        let bytes = client_hello(&cli, b'R', &[OsString::from("dst")]);
        let mut d = Decoder::new(&bytes);
        d.raw(MAGIC.len()).unwrap();
        d.var().unwrap();
        d.byte().unwrap();
        d.var().unwrap();
        for _ in 0..32 {
            d.byte().unwrap();
        }
        let ints: Vec<i64> = (0..7).map(|_| d.svar().unwrap()).collect();
        assert_eq!(ints[5], 0);
    }
}
