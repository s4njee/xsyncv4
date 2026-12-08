//! The algorithms xs-rs uses, in one table, and the choices between them (backlog-crypto K8,
//! K32, K1, K38).
//!
//! Every algorithm comes from one library, aws-lc-rs (docs/adr/0001-crypto-library.md), except
//! XXH3, which is the C xxHash library linked through ffi.rs. A new algorithm is a new row here
//! and, if it changes the wire, a new HELLO feature bit; the old one stays the fallback.
//!
//! | Use | Algorithm | Chosen by | Code |
//! |---|---|---|---|
//! | DATA frame check | XXH3-64, seed 0 | fixed (protocol v4) | transfer/sender.rs, transfer/receiver/data.rs |
//! | Delta block hashes | rolling sum, then XXH3-64 (seeded with `HASH_SEED`) | feature bit `HASH_SEED` | delta.rs |
//! | Whole-file digest (DELTA_END, `-c`, resume) | XXH3-128 (seeded with `HASH_SEED`) | feature bit `HASH_SEED` | delta.rs, scan.rs, resume.rs |
//! | `--direct` records | AES-256-GCM, or ChaCha20-Poly1305 | `DIRECT_SUITES`, by both ends' hardware (`Aead::choose`) | direct.rs |
//! | `--direct` key | 256 random bits, sent inside ssh | | direct.rs |
//! | S3 requests | SigV4: SHA-256, HMAC-SHA-256 | AWS | s3.rs |
//! | S3 HTTPS | TLS 1.3 or 1.2 (rustls), X25519MLKEM768 first | the server | s3.rs, `tls_provider` |
//! | ssh cipher order | AES-GCM first only where both ends have AES (`--ssh-cipher=auto`) | K1 | remote.rs |
//!
//! The transports' own cryptography (ssh's key exchange, iroh's TLS) belongs to ssh and
//! xs-helper; docs/crypto.md has the full inventory.

use std::io;
use std::sync::Arc;

/// Whether this CPU has AES instructions, with the carry-less multiply GCM needs: x86's AES-NI
/// and PCLMULQDQ, ARMv8's AES and PMULL. Without them AES-GCM is several times slower than
/// ChaCha20-Poly1305 (a Pi 4: 58 MB/s against 268 MB/s a core, docs/crypto.md §3).
/// XS_AES_HARDWARE=0 or 1 overrides it, for tests and for measuring.
pub fn aes_hardware() -> bool {
    match std::env::var("XS_AES_HARDWARE").as_deref() {
        Ok("0") => return false,
        Ok("1") => return true,
        _ => {}
    }
    detected_aes()
}

#[cfg(target_arch = "x86_64")]
fn detected_aes() -> bool {
    std::arch::is_x86_feature_detected!("aes") && std::arch::is_x86_feature_detected!("pclmulqdq")
}

#[cfg(target_arch = "aarch64")]
fn detected_aes() -> bool {
    std::arch::is_aarch64_feature_detected!("aes") && std::arch::is_aarch64_feature_detected!("pmull")
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn detected_aes() -> bool {
    false
}

/// The AEADs that seal `--direct` records. The number is what DIRECT_OFFER carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aead {
    Aes256Gcm = 0,
    ChaCha20Poly1305 = 1,
}

impl Aead {
    pub fn from_id(id: u64) -> Option<Aead> {
        match id {
            0 => Some(Aead::Aes256Gcm),
            1 => Some(Aead::ChaCha20Poly1305),
            _ => None,
        }
    }

    pub fn algorithm(self) -> &'static aws_lc_rs::aead::Algorithm {
        match self {
            Aead::Aes256Gcm => &aws_lc_rs::aead::AES_256_GCM,
            Aead::ChaCha20Poly1305 => &aws_lc_rs::aead::CHACHA20_POLY1305,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Aead::Aes256Gcm => "AES-256-GCM",
            Aead::ChaCha20Poly1305 => "ChaCha20-Poly1305",
        }
    }

    /// AES-GCM only when both ends have AES instructions: the end without them would pay
    /// several times ChaCha20's cost, while ChaCha20 costs an end with them about 3× AES-GCM,
    /// which is still cheap (5.6 GB/s a core on freya).
    pub fn choose(here_aes: bool, there_aes: bool) -> Aead {
        if here_aes && there_aes {
            Aead::Aes256Gcm
        } else {
            Aead::ChaCha20Poly1305
        }
    }
}

/// `bytes` filled from the system's random source.
pub fn random(bytes: &mut [u8]) -> io::Result<()> {
    use aws_lc_rs::rand::SecureRandom;
    aws_lc_rs::rand::SystemRandom::new().fill(bytes).map_err(|_| io::Error::other("no system randomness"))
}

/// rustls on aws-lc-rs with the post-quantum hybrids first, as xs-helper orders them: a server
/// that offers X25519MLKEM768 gets it, and one that does not gets X25519.
pub fn tls_provider() -> Arc<rustls::crypto::CryptoProvider> {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups.sort_by_key(|group| !matches!(group.name(), rustls::NamedGroup::X25519MLKEM768));
    Arc::new(provider)
}

/// Overwrites `bytes` in a way the compiler keeps, for keys that are done with (K25).
pub fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_gcm_only_when_both_ends_have_aes() {
        assert_eq!(Aead::choose(true, true), Aead::Aes256Gcm);
        assert_eq!(Aead::choose(true, false), Aead::ChaCha20Poly1305);
        assert_eq!(Aead::choose(false, true), Aead::ChaCha20Poly1305);
        assert_eq!(Aead::choose(false, false), Aead::ChaCha20Poly1305);
        for aead in [Aead::Aes256Gcm, Aead::ChaCha20Poly1305] {
            assert_eq!(Aead::from_id(aead as u64), Some(aead));
        }
        assert_eq!(Aead::from_id(2), None);
    }

    #[test]
    fn the_tls_provider_offers_the_hybrid_first() {
        let provider = tls_provider();
        assert_eq!(provider.kx_groups[0].name(), rustls::NamedGroup::X25519MLKEM768);
        assert!(provider.kx_groups.iter().any(|group| group.name() == rustls::NamedGroup::X25519));
    }

    #[test]
    fn wiping_zeroes() {
        let mut key = [7u8; 32];
        wipe(&mut key);
        assert_eq!(key, [0; 32]);
    }
}
