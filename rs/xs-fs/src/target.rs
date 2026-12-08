//! Where a server runs: `HOST:ROOT` through a remote shell, or a local `ROOT`.

use std::process::Command;

/// The server command used when none is given.
pub const DEFAULT_SERVER: &str = "xs-rs --serve-fs";

/// `HOST:ROOT` splits at the first colon, unless a slash comes before it (a local path
/// with a colon in it) or, on Windows, the host would be one letter (a drive).
pub fn split_target(target: &str) -> (Option<&str>, &str) {
    match target.split_once(':') {
        Some((host, root)) if !host.is_empty() && !host.contains('/') && !(cfg!(windows) && host.len() == 1) => {
            (Some(host), root)
        }
        _ => (None, target),
    }
}

/// Quote for a POSIX shell: the remote command passes through the login shell.
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Options for an ssh that runs unattended: never prompt (a prompt nobody sees would hang
/// the mount), and probe the server every 15 s, giving up after three silent probes.
pub const UNATTENDED_SSH: &[&str] = &["-o", "BatchMode=yes", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3"];

/// The command that starts a server for `target`. `rsh` is the remote shell (default:
/// `$XSYNC_RSH`, `$RSYNC_RSH`, then `ssh`); `server` is the server program and its first
/// arguments, to which the root is appended.
pub fn server_command(rsh: Option<&str>, server: &str, target: &str) -> Result<Command, String> {
    server_command_with(rsh, server, target, &[])
}

/// As `server_command`, adding `ssh_options` when the remote shell is ssh. They follow the
/// options given with the shell, so those win: ssh keeps the first value of each.
pub fn server_command_with(rsh: Option<&str>, server: &str, target: &str, ssh_options: &[&str]) -> Result<Command, String> {
    let words: Vec<&str> = server.split_whitespace().collect();
    if words.is_empty() {
        return Err("the server command is empty".into());
    }
    let (host, root) = split_target(target);
    let root = if root.is_empty() { "." } else { root };
    match host {
        Some(host) => {
            let rsh = rsh
                .map(str::to_owned)
                .or_else(|| std::env::var("XSYNC_RSH").ok())
                .or_else(|| std::env::var("RSYNC_RSH").ok())
                .unwrap_or_else(|| "ssh".into());
            let rsh: Vec<&str> = rsh.split_whitespace().collect();
            if rsh.is_empty() {
                return Err("the remote shell command is empty".into());
            }
            let mut command = Command::new(rsh[0]);
            let remote = words.iter().map(|word| shell_quote(word)).chain([shell_quote(root)]).collect::<Vec<_>>().join(" ");
            command.args(&rsh[1..]);
            if crate::client::is_ssh(rsh[0]) {
                command.args(ssh_options);
            }
            command.arg(host).arg(remote);
            Ok(command)
        }
        None => {
            let mut command = Command::new(words[0]);
            command.args(&words[1..]).arg(root);
            Ok(command)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_split_at_the_host() {
        assert_eq!(split_target("raid:/mnt/raid6/roms"), (Some("raid"), "/mnt/raid6/roms"));
        assert_eq!(split_target("user@raid:roms"), (Some("user@raid"), "roms"));
        assert_eq!(split_target("/srv/a:b"), (None, "/srv/a:b"));
        assert_eq!(split_target("roms"), (None, "roms"));
        assert_eq!(split_target(":x"), (None, ":x"));
    }

    #[test]
    fn remote_words_are_quoted_for_the_shell() {
        assert_eq!(shell_quote("it's here"), r"'it'\''s here'");
        let command = server_command(Some("ssh -p 2222"), DEFAULT_SERVER, "raid:/a b").unwrap();
        let args: Vec<_> = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(command.get_program(), "ssh");
        assert_eq!(args, ["-p", "2222", "raid", "'xs-rs' '--serve-fs' '/a b'"]);
        let quiet = server_command_with(Some("ssh -o BatchMode=no"), DEFAULT_SERVER, "raid:/r", UNATTENDED_SSH).unwrap();
        let args: Vec<_> = quiet.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(args[..4], ["-o", "BatchMode=no", "-o", "BatchMode=yes"], "the user's options come first");
        assert_eq!(args.len(), 2 + UNATTENDED_SSH.len() + 2);
        let other = server_command_with(Some("rsh-wrapper"), DEFAULT_SERVER, "raid:/r", UNATTENDED_SSH).unwrap();
        assert_eq!(other.get_args().count(), 2, "only ssh gets ssh options");
        let local = server_command(None, "xs-fs serve", "/srv/roms").unwrap();
        assert_eq!(local.get_program(), "xs-fs");
        assert!(server_command(None, " ", "x").is_err());
    }
}
