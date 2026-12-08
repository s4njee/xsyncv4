//! The last walk, kept beside the disk cache, so the drive can be mounted with the server
//! away: listings from the copy, reads from cached and pinned blocks.
//!
//! The file is `DIR/tree`: a magic, the label, the root's attributes and the entries in
//! the protocol's encoding, then an 8-byte checksum. It is written to `DIR/tmp` and renamed
//! into place, so it is the last complete walk or nothing.

use std::fs;
use std::io;
use std::path::Path;

use xs_fs::proto::{decode_entries, encode_entries};
use xs_fs::{Attrs, Entry};
use xs_wire::{Decoder, Encoder};

const MAGIC: &[u8; 6] = b"XSMT\x01\n";
const NAME: &str = "tree";

/// What one walk returned.
#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    pub label: String,
    pub root: Attrs,
    pub entries: Vec<Entry>,
}

fn checksum(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3))
}

pub fn save(dir: &Path, listing: &Listing) -> io::Result<()> {
    let mut e = Encoder::new();
    e.raw(MAGIC).str(&listing.label);
    listing.root.encode(&mut e);
    encode_entries(&mut e, &listing.entries);
    let mut bytes = e.into_bytes();
    bytes.extend_from_slice(&checksum(&bytes).to_le_bytes());
    let temp = dir.join("tmp").join(format!("{NAME}-{}", std::process::id()));
    fs::create_dir_all(dir.join("tmp"))?;
    fs::write(&temp, &bytes)?;
    fs::rename(&temp, dir.join(NAME)).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// The saved listing, if there is an intact one.
pub fn load(dir: &Path) -> Option<Listing> {
    let bytes = fs::read(dir.join(NAME)).ok()?;
    let (body, sum) = bytes.split_at_checked(bytes.len().checked_sub(8)?)?;
    if checksum(body).to_le_bytes() != sum {
        return None;
    }
    let mut d = Decoder::new(body);
    if d.raw(MAGIC.len()).ok()? != MAGIC {
        return None;
    }
    let label = d.text().ok()?;
    let root = Attrs::decode(&mut d).ok()?;
    let entries = decode_entries(&mut d).ok()?;
    d.is_empty().then_some(Listing { label, root, entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use xs_fs::Time;

    #[test]
    fn a_listing_comes_back_as_saved_and_damage_is_refused() {
        let dir = std::env::temp_dir().join(format!("xs-mount-snapshot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let attrs = |size| Attrs {
            kind: if size == 0 { xs_fs::Kind::Dir } else { xs_fs::Kind::File },
            size,
            mode: 0o644,
            dev: 1,
            ino: size + 1,
            mtime: Time { secs: 1_700_000_000, nanos: 5 },
            atime: Time::default(),
            ctime: Time { secs: -3, nanos: 0 },
            btime: Some(Time { secs: 2, nanos: 9 }),
        };
        let listing = Listing {
            label: "roms".into(),
            root: attrs(0),
            entries: vec![Entry { name: b"a".to_vec(), attrs: attrs(1) }, Entry { name: b"b/c".to_vec(), attrs: attrs(2) }],
        };
        assert_eq!(load(&dir), None);
        save(&dir, &listing).unwrap();
        assert_eq!(load(&dir), Some(listing));
        let mut bytes = fs::read(dir.join(NAME)).unwrap();
        bytes[10] ^= 1;
        fs::write(dir.join(NAME), &bytes).unwrap();
        assert_eq!(load(&dir), None);
        fs::remove_dir_all(&dir).unwrap();
    }
}
