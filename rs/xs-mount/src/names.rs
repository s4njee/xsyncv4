//! Server names, which are bytes, as Windows names, which are UTF-16.
//!
//! Linux allows names Windows refuses. The mapping is the one Cygwin and WSL use, so the
//! names look the same as they would there:
//!
//! - `"` `*` `:` `<` `>` `?` `\` `|` and control characters become the private-use
//!   characters U+F000 plus their code (`:` is U+F03A);
//! - a trailing dot or space becomes U+F02E or U+F020, since Windows strips them;
//! - bytes that are not UTF-8 become lone surrogates U+DC80 to U+DCFF (Python's
//!   "surrogateescape"), which Windows names may hold, so nothing is lost.
//!
//! The mapping is only ever applied from server to Windows. Lookups go through the tree
//! built from the server's listing, never back through the mapping, so a server name that
//! already contains a private-use character cannot be confused with a mapped one.

/// A Windows name or path: UTF-16, possibly with lone surrogates.
pub type WinName = Vec<u16>;

const PRIVATE: u16 = 0xF000;

fn forbidden(c: char) -> bool {
    (c as u32) < 0x20 || matches!(c, '"' | '*' | ':' | '<' | '>' | '?' | '\\' | '|')
}

fn push_str(out: &mut WinName, text: &str) {
    for c in text.chars() {
        if forbidden(c) {
            out.push(PRIVATE | c as u16);
        } else {
            let mut units = [0u16; 2];
            out.extend_from_slice(c.encode_utf16(&mut units));
        }
    }
}

/// How a server name appears on Windows.
pub fn to_windows(name: &[u8]) -> WinName {
    let mut out = Vec::with_capacity(name.len());
    let mut rest = name;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                push_str(&mut out, text);
                break;
            }
            Err(error) => {
                let (valid, after) = rest.split_at(error.valid_up_to());
                push_str(&mut out, std::str::from_utf8(valid).expect("checked by valid_up_to"));
                let bad = error.error_len().unwrap_or(after.len());
                out.extend(after[..bad].iter().map(|&byte| 0xDC00 | u16::from(byte)));
                rest = &after[bad..];
            }
        }
    }
    if let Some(last) = out.last_mut() {
        if *last == u16::from(b'.') || *last == u16::from(b' ') {
            *last |= PRIVATE;
        }
    }
    out
}

/// Whether the Windows name differs from the server's (beyond the encoding).
pub fn was_mapped(name: &[u8], windows: &[u16]) -> bool {
    match std::str::from_utf8(name) {
        Ok(text) => !text.encode_utf16().eq(windows.iter().copied()),
        Err(_) => true,
    }
}

/// The key Windows compares names by: each UTF-16 unit outside the surrogate range in
/// upper case, as NTFS's upcase table does; surrogates unchanged.
pub fn fold(name: &[u16]) -> WinName {
    name.iter()
        .map(|&unit| match char::from_u32(u32::from(unit)) {
            Some(c) => {
                let mut upper = c.to_uppercase();
                match (upper.next(), upper.next()) {
                    (Some(u), None) if (u as u32) <= 0xFFFF => u as u16,
                    _ => unit,
                }
            }
            None => unit,
        })
        .collect()
}

/// `name` with `~n` before its extension (`game.iso` becomes `game~2.iso`), for the second
/// and later names that differ from an earlier one only by case.
pub fn with_suffix(name: &[u16], n: u32) -> WinName {
    let suffix: WinName = format!("~{n}").encode_utf16().collect();
    let dot = name.iter().rposition(|&unit| unit == u16::from(b'.')).filter(|&at| at > 0);
    match dot {
        Some(at) => [&name[..at], &suffix[..], &name[at..]].concat(),
        None => [name, &suffix[..]].concat(),
    }
}

/// For display: lone surrogates become U+FFFD.
pub fn display(name: &[u16]) -> String {
    String::from_utf16_lossy(name)
}

/// A Rust string as a Windows name.
pub fn wide(text: &str) -> WinName {
    text.encode_utf16().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_names_pass_through() {
        for name in ["Game (USA).iso", "Pokémon", "日本語.rom", ".hidden", "a.b.c", "x"] {
            assert_eq!(to_windows(name.as_bytes()), wide(name));
            assert!(!was_mapped(name.as_bytes(), &to_windows(name.as_bytes())));
        }
    }

    #[test]
    fn forbidden_characters_go_to_the_private_use_area() {
        assert_eq!(to_windows(b"Zelda: Link's Awakening?"), wide("Zelda\u{F03A} Link's Awakening\u{F03F}"));
        assert_eq!(to_windows(b"a\\b|c\"d<e>f*g"), wide("a\u{F05C}b\u{F07C}c\u{F022}d\u{F03C}e\u{F03E}f\u{F02A}g"));
        assert_eq!(to_windows(b"tab\there"), wide("tab\u{F009}here"));
        assert!(was_mapped(b"a:b", &to_windows(b"a:b")));
    }

    #[test]
    fn trailing_dots_and_spaces_are_kept() {
        assert_eq!(to_windows(b"name."), wide("name\u{F02E}"));
        assert_eq!(to_windows(b"name "), wide("name\u{F020}"));
        assert_eq!(to_windows(b"..."), wide("..\u{F02E}"));
        assert_eq!(to_windows(b"a. b"), wide("a. b"), "only the last character");
    }

    #[test]
    fn bytes_that_are_not_utf8_become_lone_surrogates() {
        assert_eq!(to_windows(b"caf\xe9.bin"), [&wide("caf")[..], &[0xDCE9], &wide(".bin")[..]].concat());
        assert_eq!(to_windows(b"\xff\xfe"), [0xDCFF, 0xDCFE]);
        // A truncated sequence at the end, and valid text after a bad byte.
        assert_eq!(to_windows(b"ok\xe2\x82"), [&wide("ok")[..], &[0xDCE2, 0xDC82]].concat());
        assert_eq!(to_windows(b"\x80\xc3\xa9"), [0xDC80, 0xE9]);
        assert_eq!(display(&to_windows(b"caf\xe9")), "caf\u{FFFD}");
    }

    #[test]
    fn folding_ignores_case_like_windows() {
        assert_eq!(fold(&wide("Game.ISO")), fold(&wide("game.iso")));
        assert_eq!(fold(&wide("Pokémon")), fold(&wide("POKÉMON")));
        assert_ne!(fold(&wide("a")), fold(&wide("b")));
        // ß has no one-character upper case: unchanged, as in NTFS's table.
        assert_eq!(fold(&wide("ß")), wide("ß"));
        assert_eq!(fold(&[0xDCE9]), [0xDCE9]);
    }

    #[test]
    fn suffixes_go_before_the_extension() {
        assert_eq!(display(&with_suffix(&wide("game.iso"), 2)), "game~2.iso");
        assert_eq!(display(&with_suffix(&wide("README"), 3)), "README~3");
        assert_eq!(display(&with_suffix(&wide(".hidden"), 2)), ".hidden~2");
        assert_eq!(display(&with_suffix(&wide("a.tar.gz"), 2)), "a.tar~2.gz");
    }
}
