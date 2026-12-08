//! What differs between Unix and Windows, outside the system calls in `ffi`.
//!
//! On Unix this is the standard library's Unix extensions, re-exported. On Windows the same
//! names stand for small equivalents, so the engine reads one way on both:
//!
//! - metadata answers in Unix terms: a mode with the type bits, read-only as `0o444`,
//!   times in seconds and nanoseconds; owners, devices and link counts have no Windows
//!   meaning here and read as 0 and 1;
//! - names cross the wire as bytes. A Windows name becomes UTF-8, and a name from the wire
//!   that Windows cannot hold is mapped as Cygwin and WSL map it (see `windows_name`), and
//!   mapped back when it is sent again.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;

#[cfg(unix)]
pub use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
pub use std::os::unix::fs::{DirBuilderExt, FileExt, FileTypeExt, MetadataExt, OpenOptionsExt};
#[cfg(unix)]
pub use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};

#[cfg(windows)]
pub use windows::*;

/// A name from the wire as a local name (one path component).
#[cfg(unix)]
pub fn name(bytes: &[u8]) -> Cow<'_, OsStr> {
    use std::os::unix::ffi::OsStrExt;
    Cow::Borrowed(OsStr::from_bytes(bytes))
}

/// A relative path from the wire, components separated by `/`, as a local path.
#[cfg(unix)]
pub fn rel(bytes: &[u8]) -> Cow<'_, Path> {
    use std::os::unix::ffi::OsStrExt;
    Cow::Borrowed(Path::new(OsStr::from_bytes(bytes)))
}

/// Text that is a path or argument (from the command line, a config file or a peer's
/// hello), unmapped: on Windows only decoded, never mapped.
#[cfg(unix)]
pub fn text(bytes: &[u8]) -> Cow<'_, OsStr> {
    name(bytes)
}

#[cfg(unix)]
pub fn os_string(bytes: Vec<u8>) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(bytes)
}

#[cfg(unix)]
pub fn into_bytes(text: OsString) -> Vec<u8> {
    use std::os::unix::ffi::OsStringExt;
    text.into_vec()
}

/// A local name (one component) as the wire carries it.
#[cfg(unix)]
pub fn name_bytes(name: &OsStr) -> Cow<'_, [u8]> {
    Cow::Borrowed(name.as_bytes())
}

/// Set a path's permission bits. On Windows only the read-only attribute follows them.
#[cfg(unix)]
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    std::fs::set_permissions(path, <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(mode))
}

#[cfg(unix)]
pub fn set_file_mode(file: &std::fs::File, mode: u32) -> io::Result<()> {
    file.set_permissions(<std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(mode))
}

/// Make a symbolic link at `link` pointing at `target` (bytes from the wire).
#[cfg(unix)]
pub fn symlink(target: &[u8], link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(name(target), link)
}

/// The bytes a local symlink's target is sent as.
#[cfg(unix)]
pub fn link_bytes(target: &Path) -> Vec<u8> {
    target.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
pub fn link_matches(target: &Path, wire: &[u8]) -> bool {
    target.as_os_str().as_bytes() == wire
}

/// Rename, replacing what is at `to`. On Windows a read-only file there is made writable
/// first, as Unix never asks.
#[cfg(unix)]
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)
}

/// Remove a file; on Windows a read-only one too, as `unlink` would.
#[cfg(unix)]
pub fn remove_file(path: &Path) -> io::Result<()> {
    std::fs::remove_file(path)
}

#[cfg(unix)]
pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    std::fs::remove_dir_all(path)
}

/// Whether two nanosecond parts of a time are the same as this system stores them:
/// Windows keeps times to 100 ns, so a time set from the wire reads back rounded down.
pub fn same_nsec(local: i64, wire: i64) -> bool {
    if cfg!(windows) {
        local / 100 == wire / 100
    } else {
        local == wire
    }
}

/// Normalise a local path argument: on Windows, `\` becomes `/`, so a trailing separator
/// means what it means on Unix. Elsewhere it is returned as it is.
#[cfg(unix)]
pub fn local_argument(argument: OsString) -> OsString {
    argument
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
    use std::os::windows::fs::MetadataExt as _;

    pub type RawFd = std::os::windows::io::RawHandle;

    /// The handle of a file or stream, under the Unix name the engine uses.
    pub trait AsRawFd {
        fn as_raw_fd(&self) -> RawFd;
    }

    impl<T: std::os::windows::io::AsRawHandle> AsRawFd for T {
        fn as_raw_fd(&self) -> RawFd {
            self.as_raw_handle()
        }
    }

    /// Names as bytes: WTF-8, which is UTF-8 for every valid Windows name.
    pub trait OsStrExt {
        fn as_bytes(&self) -> &[u8];
    }

    impl OsStrExt for OsStr {
        fn as_bytes(&self) -> &[u8] {
            self.as_encoded_bytes()
        }
    }

    const UNIX_EPOCH_100NS: i64 = 116_444_736_000_000_000;

    fn split_filetime(time: u64) -> (i64, i64) {
        let since = time as i64 - UNIX_EPOCH_100NS;
        (since.div_euclid(10_000_000), since.rem_euclid(10_000_000) * 100)
    }

    /// Metadata in Unix terms.
    pub trait MetadataExt {
        fn mode(&self) -> u32;
        fn uid(&self) -> u32 {
            0
        }
        fn gid(&self) -> u32 {
            0
        }
        fn dev(&self) -> u64 {
            0
        }
        fn ino(&self) -> u64 {
            0
        }
        fn nlink(&self) -> u64 {
            1
        }
        fn rdev(&self) -> u64 {
            0
        }
        fn size(&self) -> u64;
        fn mtime(&self) -> i64;
        fn mtime_nsec(&self) -> i64;
        fn atime(&self) -> i64;
        fn ctime(&self) -> i64;
        fn ctime_nsec(&self) -> i64;
    }

    impl MetadataExt for std::fs::Metadata {
        fn mode(&self) -> u32 {
            let kind = self.file_type();
            if kind.is_symlink() {
                0o120777
            } else if kind.is_dir() {
                0o040755
            } else if self.permissions().readonly() {
                0o100444
            } else {
                0o100644
            }
        }
        fn size(&self) -> u64 {
            self.len()
        }
        fn mtime(&self) -> i64 {
            split_filetime(self.last_write_time()).0
        }
        fn mtime_nsec(&self) -> i64 {
            split_filetime(self.last_write_time()).1
        }
        fn atime(&self) -> i64 {
            split_filetime(self.last_access_time()).0
        }
        // Windows has no change time in std; the write time stands in, so a check that
        // compares it sees a change whenever the contents changed.
        fn ctime(&self) -> i64 {
            self.mtime()
        }
        fn ctime_nsec(&self) -> i64 {
            self.mtime_nsec()
        }
    }

    pub trait FileTypeExt {
        fn is_fifo(&self) -> bool {
            false
        }
        fn is_socket(&self) -> bool {
            false
        }
        fn is_char_device(&self) -> bool {
            false
        }
        fn is_block_device(&self) -> bool {
            false
        }
    }

    impl FileTypeExt for std::fs::FileType {}

    /// Unix open flags and creation modes have no Windows meaning: both are ignored.
    pub trait OpenOptionsExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
        fn custom_flags(&mut self, flags: i32) -> &mut Self;
    }

    impl OpenOptionsExt for std::fs::OpenOptions {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
        fn custom_flags(&mut self, _flags: i32) -> &mut Self {
            self
        }
    }

    pub trait DirBuilderExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl DirBuilderExt for std::fs::DirBuilder {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }

    /// Positioned reads and writes. Windows moves the file pointer as it does them, so the
    /// engine never mixes them with reads or writes at the current position on one handle.
    pub trait FileExt {
        fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize>;
        fn write_at(&self, buffer: &[u8], offset: u64) -> io::Result<usize>;
        fn write_all_at(&self, mut buffer: &[u8], mut offset: u64) -> io::Result<()> {
            while !buffer.is_empty() {
                match self.write_at(buffer, offset) {
                    Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                    Ok(n) => {
                        buffer = &buffer[n..];
                        offset += n as u64;
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        }
    }

    impl FileExt for std::fs::File {
        fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
            match std::os::windows::fs::FileExt::seek_read(self, buffer, offset) {
                // Reading at or past the end is an end of file, not an error.
                Err(error) if error.raw_os_error() == Some(38) => Ok(0),
                other => other,
            }
        }
        fn write_at(&self, buffer: &[u8], offset: u64) -> io::Result<usize> {
            std::os::windows::fs::FileExt::seek_write(self, buffer, offset)
        }
    }

    fn wide_string(units: Vec<u16>) -> OsString {
        OsString::from_wide(&units)
    }

    /// A name from the wire as a Windows name, mapped as `windows_name` says.
    pub fn name(bytes: &[u8]) -> Cow<'_, OsStr> {
        Cow::Owned(wide_string(windows_name(bytes)))
    }

    /// A relative path from the wire: each component mapped, joined with `\`.
    pub fn rel(bytes: &[u8]) -> Cow<'_, Path> {
        let mut units = Vec::with_capacity(bytes.len());
        for (index, component) in bytes.split(|&byte| byte == b'/').enumerate() {
            if index > 0 {
                units.push(u16::from(b'\\'));
            }
            units.extend(windows_name(component));
        }
        Cow::Owned(wide_string(units).into())
    }

    pub fn text(bytes: &[u8]) -> Cow<'_, OsStr> {
        Cow::Owned(wide_string(decode(bytes)))
    }

    pub fn os_string(bytes: Vec<u8>) -> OsString {
        wide_string(decode(&bytes))
    }

    pub fn into_bytes(text: OsString) -> Vec<u8> {
        text.as_encoded_bytes().to_vec()
    }

    pub fn name_bytes(name: &OsStr) -> Cow<'_, [u8]> {
        Cow::Owned(unix_name(&name.encode_wide().collect::<Vec<u16>>()))
    }

    /// A directory keeps its attributes: read-only on a Windows folder does not stop writes
    /// into it, and Explorer reads it as "this folder is customised".
    pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
        let metadata = std::fs::metadata(path)?;
        if metadata.is_dir() {
            return Ok(());
        }
        let mut permissions = metadata.permissions();
        if permissions.readonly() != (mode & 0o222 == 0) {
            permissions.set_readonly(mode & 0o222 == 0);
            std::fs::set_permissions(path, permissions)?;
        }
        Ok(())
    }

    pub fn set_file_mode(file: &std::fs::File, mode: u32) -> io::Result<()> {
        let mut permissions = file.metadata()?.permissions();
        if permissions.readonly() != (mode & 0o222 == 0) {
            permissions.set_readonly(mode & 0o222 == 0);
            file.set_permissions(permissions)?;
        }
        Ok(())
    }

    /// A symlink from the wire: `/` in its target becomes `\`, and it is a directory link
    /// when the target is a directory now. Windows lets only administrators, or anyone in
    /// Developer Mode, make one.
    pub fn symlink(target: &[u8], link: &Path) -> io::Result<()> {
        let target = std::path::PathBuf::from(wide_string(
            decode(target).into_iter().map(|unit| if unit == u16::from(b'/') { u16::from(b'\\') } else { unit }).collect(),
        ));
        let resolved = link.parent().map(|parent| parent.join(&target)).unwrap_or_else(|| target.clone());
        if resolved.is_dir() {
            std::os::windows::fs::symlink_dir(&target, link)
        } else {
            std::os::windows::fs::symlink_file(&target, link)
        }
    }

    pub fn link_bytes(target: &Path) -> Vec<u8> {
        target.as_os_str().as_encoded_bytes().iter().map(|&byte| if byte == b'\\' { b'/' } else { byte }).collect()
    }

    pub fn link_matches(target: &Path, wire: &[u8]) -> bool {
        link_bytes(target) == wire
    }

    // Windows code: clearing read-only there clears one attribute and nothing more.
    #[allow(clippy::permissions_set_readonly_false)]
    fn writable(path: &Path) -> bool {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.permissions().readonly() => {
                let mut permissions = metadata.permissions();
                permissions.set_readonly(false);
                std::fs::set_permissions(path, permissions).is_ok()
            }
            _ => false,
        }
    }

    fn denied(error: &io::Error) -> bool {
        error.kind() == io::ErrorKind::PermissionDenied
    }

    pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
        match std::fs::rename(from, to) {
            Err(error) if denied(&error) && writable(to) => std::fs::rename(from, to),
            other => other,
        }
    }

    pub fn remove_file(path: &Path) -> io::Result<()> {
        match std::fs::remove_file(path) {
            Err(error) if denied(&error) && writable(path) => std::fs::remove_file(path),
            other => other,
        }
    }

    pub fn remove_dir_all(path: &Path) -> io::Result<()> {
        match std::fs::remove_dir_all(path) {
            Err(error) if denied(&error) => {
                let mut stack = vec![path.to_path_buf()];
                while let Some(dir) = stack.pop() {
                    for entry in std::fs::read_dir(&dir)?.flatten() {
                        let child = entry.path();
                        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                            stack.push(child);
                        } else {
                            writable(&child);
                        }
                    }
                }
                std::fs::remove_dir_all(path)
            }
            other => other,
        }
    }

    pub fn local_argument(argument: OsString) -> OsString {
        let units: Vec<u16> = argument.encode_wide().collect();
        // A verbatim path (\\?\C:\...) takes no `/`: leave it whole.
        if units.starts_with(&[0x5C, 0x5C, 0x3F, 0x5C]) {
            return argument;
        }
        wide_string(units.into_iter().map(|unit| if unit == u16::from(b'\\') { u16::from(b'/') } else { unit }).collect())
    }
}

#[cfg_attr(unix, allow(dead_code))]
const PRIVATE: u16 = 0xF000;

#[cfg_attr(unix, allow(dead_code))]
fn forbidden(c: char) -> bool {
    (c as u32) < 0x20 || matches!(c, '"' | '*' | ':' | '<' | '>' | '?' | '\\' | '|')
}

/// Bytes as UTF-16: UTF-8 as itself, a surrogate encoded as WTF-8 as that surrogate (how a
/// Windows name with one comes out of `as_encoded_bytes`), and any other byte that is not
/// UTF-8 as a lone surrogate U+DC80 to U+DCFF, so nothing is lost.
#[cfg_attr(unix, allow(dead_code))]
pub fn decode(bytes: &[u8]) -> Vec<u16> {
    let mut out = Vec::with_capacity(bytes.len());
    decode_into(bytes, &mut out, false);
    out
}

#[cfg_attr(unix, allow(dead_code))]
fn decode_into(bytes: &[u8], out: &mut Vec<u16>, map: bool) {
    let mut rest = bytes;
    while !rest.is_empty() {
        let (valid, bad) = match std::str::from_utf8(rest) {
            Ok(text) => (text, 0),
            Err(error) => {
                let valid = std::str::from_utf8(&rest[..error.valid_up_to()]).expect("checked by valid_up_to");
                (valid, error.error_len().unwrap_or(rest.len() - error.valid_up_to()))
            }
        };
        for c in valid.chars() {
            if map && forbidden(c) {
                out.push(PRIVATE | c as u16);
            } else {
                let mut units = [0u16; 2];
                out.extend_from_slice(c.encode_utf16(&mut units));
            }
        }
        let after = &rest[valid.len()..];
        if bad == 0 {
            break;
        }
        // A surrogate in WTF-8: ED A0..BF xx.
        if after.len() >= 3 && after[0] == 0xED && (0xA0..=0xBF).contains(&after[1]) && (0x80..=0xBF).contains(&after[2]) {
            out.push(0xD000 | (u16::from(after[1] & 0x3F) << 6) | u16::from(after[2] & 0x3F));
            rest = &after[3..];
            continue;
        }
        out.extend(after[..bad].iter().map(|&byte| 0xDC00 | u16::from(byte)));
        rest = &after[bad..];
    }
}

/// A name from the wire as Windows holds it, as Cygwin and WSL map one:
///
/// - `"` `*` `:` `<` `>` `?` `\` `|` and control characters become the private-use
///   characters U+F000 plus their code (`:` is U+F03A);
/// - a trailing dot or space becomes U+F02E or U+F020, since Windows strips them;
/// - bytes that are not UTF-8 become lone surrogates U+DC80 to U+DCFF.
///
/// `unix_name` undoes it, so a name that goes to Windows and back is unchanged.
#[cfg_attr(unix, allow(dead_code))]
pub fn windows_name(name: &[u8]) -> Vec<u16> {
    let mut out = Vec::with_capacity(name.len());
    decode_into(name, &mut out, true);
    if let Some(last) = out.last_mut() {
        if *last == u16::from(b'.') || *last == u16::from(b' ') {
            // `.` and `..` themselves stay as they are.
            if !(name == b"." || name == b"..") {
                *last |= PRIVATE;
            }
        }
    }
    out
}

/// A Windows name as the wire carries it: `windows_name` reversed. A private-use character
/// that `windows_name` would not have made stays as it is.
#[cfg_attr(unix, allow(dead_code))]
pub fn unix_name(name: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len());
    let last = name.len().wrapping_sub(1);
    for (index, unit) in char::decode_utf16(name.iter().copied()).enumerate() {
        match unit {
            Ok(c) => {
                let code = c as u32;
                let low = char::from_u32(code & 0xFF).filter(|_| code & 0xFF00 == u32::from(PRIVATE) && code <= 0xF07F);
                match low {
                    Some(original) if forbidden(original) => out.push(original as u8),
                    Some(original) if (original == '.' || original == ' ') && index == last => out.push(original as u8),
                    _ => {
                        let mut buffer = [0u8; 4];
                        out.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
                    }
                }
            }
            Err(error) => {
                let unit = error.unpaired_surrogate();
                if (0xDC80..=0xDCFF).contains(&unit) {
                    out.push(unit as u8);
                } else {
                    // WTF-8, as `as_encoded_bytes` writes it.
                    out.extend_from_slice(&[0xED, 0xA0 | ((unit >> 6) & 0x1F) as u8, 0x80 | (unit & 0x3F) as u8]);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn round_trip(name: &[u8]) {
        assert_eq!(unix_name(&windows_name(name)), name, "{:?}", String::from_utf8_lossy(name));
    }

    #[test]
    fn plain_names_pass_through() {
        for name in ["Game (USA).iso", "Pokémon", "日本語.rom", ".hidden", "a.b.c", "x", ".", ".."] {
            assert_eq!(windows_name(name.as_bytes()), wide(name));
            round_trip(name.as_bytes());
        }
    }

    #[test]
    fn forbidden_characters_go_to_the_private_use_area_and_back() {
        assert_eq!(windows_name(b"Zelda: Link's Awakening?"), wide("Zelda\u{F03A} Link's Awakening\u{F03F}"));
        assert_eq!(windows_name(b"a\\b|c\"d<e>f*g"), wide("a\u{F05C}b\u{F07C}c\u{F022}d\u{F03C}e\u{F03E}f\u{F02A}g"));
        assert_eq!(windows_name(b"tab\there"), wide("tab\u{F009}here"));
        for name in [&b"Zelda: Link's Awakening?"[..], b"a\\b|c\"d<e>f*g", b"tab\there", b"\x01\x1f"] {
            round_trip(name);
        }
    }

    #[test]
    fn trailing_dots_and_spaces_are_kept() {
        assert_eq!(windows_name(b"name."), wide("name\u{F02E}"));
        assert_eq!(windows_name(b"name "), wide("name\u{F020}"));
        assert_eq!(windows_name(b"..."), wide("..\u{F02E}"));
        assert_eq!(windows_name(b"a. b"), wide("a. b"), "only the last character");
        for name in [&b"name."[..], b"name ", b"...", b"a. b"] {
            round_trip(name);
        }
    }

    #[test]
    fn bytes_that_are_not_utf8_become_lone_surrogates_and_back() {
        assert_eq!(windows_name(b"caf\xe9.bin"), [&wide("caf")[..], &[0xDCE9], &wide(".bin")[..]].concat());
        assert_eq!(windows_name(b"\xff\xfe"), [0xDCFF, 0xDCFE]);
        assert_eq!(windows_name(b"ok\xe2\x82"), [&wide("ok")[..], &[0xDCE2, 0xDC82]].concat());
        for name in [&b"caf\xe9.bin"[..], b"\xff\xfe", b"ok\xe2\x82", b"\x80\xc3\xa9"] {
            round_trip(name);
        }
    }

    #[test]
    fn windows_names_with_private_use_characters_of_their_own() {
        // U+F02E in the middle was not made by the mapping (only a last character is), so
        // it stays; U+F041 (`A` + U+F000) is not a forbidden character, so it stays too.
        for text in ["a\u{F02E}b", "x\u{F041}"] {
            assert_eq!(unix_name(&wide(text)), text.as_bytes());
        }
        // A lone surrogate outside U+DC80..U+DCFF goes as WTF-8 and comes back.
        assert_eq!(decode(&unix_name(&[0x61, 0xD800])), [0x61, 0xD800]);
    }

    #[test]
    fn text_is_decoded_without_mapping() {
        assert_eq!(decode(b"C:/games/a?b"), wide("C:/games/a?b"));
        assert_eq!(decode(b"caf\xe9"), [&wide("caf")[..], &[0xDCE9]].concat());
    }
}
