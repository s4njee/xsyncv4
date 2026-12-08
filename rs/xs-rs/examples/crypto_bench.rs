//! Hash, cipher and public-key speed on this host, with the libraries xs-rs uses (backlog-crypto
//! K37, K40): XXH3 from xxHash, everything else from aws-lc-rs, plus BLAKE3 for K6.
//!
//! cargo run --release --example crypto_bench [-- SECONDS]
//!
//! Throughputs are one core unless named otherwise, over the buffer sizes xs-rs uses: 256 KiB
//! (file reads, `--direct` records) and 1 MiB (DATA blocks). GB/s are 10^9 bytes a second.

use std::ffi::c_void;
use std::hint::black_box;
use std::time::{Duration, Instant};

use aws_lc_rs::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM, AES_256_GCM, CHACHA20_POLY1305};
use aws_lc_rs::{agreement, digest, kem, rand, signature};
use signature::KeyPair;

#[repr(C)]
struct Xxh128 {
    low: u64,
    high: u64,
}

extern "C" {
    fn XXH3_64bits(data: *const c_void, len: usize) -> u64;
    fn XXH3_128bits(data: *const c_void, len: usize) -> Xxh128;
}

/// Runs `step` for about `seconds`, at least 3 times: calls a second.
fn rate(seconds: f64, mut step: impl FnMut()) -> f64 {
    step();
    let start = Instant::now();
    let mut calls = 0u64;
    while calls < 3 || start.elapsed() < Duration::from_secs_f64(seconds) {
        step();
        calls += 1;
    }
    calls as f64 / start.elapsed().as_secs_f64()
}

fn main() {
    let seconds: f64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    println!("host\t{}", host.trim());
    println!("threads\t{}", std::thread::available_parallelism().map_or(1, |n| n.get()));

    for size in [256usize << 10, 1 << 20] {
        let data: Vec<u8> = (0..size).map(|i| (i * 31 + 7) as u8).collect();
        let gb = |calls: f64| calls * size as f64 / 1e9;
        let label = if size == 256 << 10 { "256KiB" } else { "1MiB" };
        let row = |name: &str, value: f64| println!("{name}\t{label}\t{value:.2} GB/s");
        row("XXH3-64", gb(rate(seconds, || {
            black_box(unsafe { XXH3_64bits(data.as_ptr().cast(), data.len()) });
        })));
        row("XXH3-128", gb(rate(seconds, || {
            black_box(unsafe { XXH3_128bits(data.as_ptr().cast(), data.len()) }.low);
        })));
        row("BLAKE3", gb(rate(seconds, || {
            black_box(blake3::hash(&data));
        })));
        row("SHA-256", gb(rate(seconds, || {
            black_box(digest::digest(&digest::SHA256, &data));
        })));
        for (name, algorithm) in [("AES-128-GCM", &AES_128_GCM), ("AES-256-GCM", &AES_256_GCM), ("ChaCha20-Poly1305", &CHACHA20_POLY1305)] {
            let key = LessSafeKey::new(UnboundKey::new(algorithm, &vec![7u8; algorithm.key_len()]).unwrap());
            let mut buffer = data.clone();
            let mut counter = 0u64;
            row(name, gb(rate(seconds, || {
                counter += 1;
                let mut nonce = [0u8; 12];
                nonce[4..].copy_from_slice(&counter.to_be_bytes());
                let tag = key.seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buffer).unwrap();
                let _ = black_box(tag);
            })));
        }
    }
    {
        let size = 64usize << 20;
        let data: Vec<u8> = (0..size).map(|i| (i * 31 + 7) as u8).collect();
        let calls = rate(seconds, || {
            let mut hasher = blake3::Hasher::new();
            hasher.update_rayon(&data);
            black_box(hasher.finalize());
        });
        println!("BLAKE3 all threads\t64MiB\t{:.2} GB/s", calls * size as f64 / 1e9);
    }

    let rng = rand::SystemRandom::new();
    let ops = |name: &str, value: f64| println!("{name}\top\t{value:.0} /s\t{:.1} µs", 1e6 / value);
    ops("X25519 key + agreement", rate(seconds, || {
        let mine = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng).unwrap();
        let theirs = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng).unwrap();
        let public = theirs.compute_public_key().unwrap();
        let peer = agreement::UnparsedPublicKey::new(&agreement::X25519, public.as_ref().to_vec());
        agreement::agree_ephemeral(mine, peer, (), |secret| {
            black_box(secret.len());
            Ok(())
        })
        .unwrap();
    }));
    ops("ML-KEM-768 keygen", rate(seconds, || {
        black_box(kem::DecapsulationKey::generate(&kem::ML_KEM_768).unwrap());
    }));
    let decaps = kem::DecapsulationKey::generate(&kem::ML_KEM_768).unwrap();
    let encaps = decaps.encapsulation_key().unwrap();
    ops("ML-KEM-768 encapsulate", rate(seconds, || {
        black_box(encaps.encapsulate().unwrap());
    }));
    let (ciphertext, _) = encaps.encapsulate().unwrap();
    let ciphertext = ciphertext.as_ref().to_vec();
    ops("ML-KEM-768 decapsulate", rate(seconds, || {
        black_box(decaps.decapsulate(kem::Ciphertext::from(ciphertext.as_slice())).unwrap());
    }));
    println!(
        "ML-KEM-768 sizes\tbytes\tpublic key {}, ciphertext {}",
        encaps.key_bytes().unwrap().as_ref().len(),
        ciphertext.len()
    );

    let message = [42u8; 64];
    let ed = signature::Ed25519KeyPair::generate().unwrap();
    let ed_sig = ed.sign(&message);
    let ed_public = ed.public_key().as_ref().to_vec();
    ops("Ed25519 sign", rate(seconds, || {
        black_box(ed.sign(&message));
    }));
    ops("Ed25519 verify", rate(seconds, || {
        signature::UnparsedPublicKey::new(&signature::ED25519, &ed_public).verify(&message, ed_sig.as_ref()).unwrap();
    }));
    for (name, signing, verifying) in [
        ("ML-DSA-44", &signature::ML_DSA_44_SIGNING, &signature::ML_DSA_44),
        ("ML-DSA-65", &signature::ML_DSA_65_SIGNING, &signature::ML_DSA_65),
    ] {
        let pair = signature::PqdsaKeyPair::generate(signing).unwrap();
        let mut sig = vec![0u8; signing.signature_len()];
        let len = pair.sign(&message, &mut sig).unwrap();
        sig.truncate(len);
        let public = pair.public_key().as_ref().to_vec();
        ops(&format!("{name} sign"), rate(seconds, || {
            let mut out = vec![0u8; signing.signature_len()];
            black_box(pair.sign(&message, &mut out).unwrap());
        }));
        ops(&format!("{name} verify"), rate(seconds, || {
            signature::UnparsedPublicKey::new(verifying, &public).verify(&message, &sig).unwrap();
        }));
        println!("{name} sizes\tbytes\tpublic key {}, signature {}", public.len(), sig.len());
    }
}
