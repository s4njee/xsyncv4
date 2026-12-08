# ADR 0001: one crypto library, aws-lc-rs

**Status:** accepted, 2026-12-08 (backlog-crypto K8).

## Context

Until now xs-rs did no cryptography of its own: ssh did it all. Several features have since
brought cryptography into the project:

- iroh (F8), through rustls;
- `XS_HELPER_TCP=aes` and xs-blast;
- `--direct` (F9);
- S3 signing and HTTPS (F12).

Later features will need it too: encryption at rest (F7), signed releases (K20), and a
cryptographic checksum (K6). Without a decision, each feature would pull in a library of its
own. By 2026-12-08, the branch already had two:

- **ring:** xs-rs's `--direct` and S3, plus ureq's default TLS provider;
- **aws-lc-rs:** xs-helper, xs-blast, and iroh's rustls since K12.

## Options

| Option | For | Against |
|---|---|---|
| **rustls with `aws-lc-rs`** | TLS 1.3 with X25519MLKEM768, plus ML-KEM and ML-DSA. FIPS-validated core. It is rustls's default provider, and iroh's post-quantum build uses it. API close to ring's | A large C and assembly build: cmake or cc, and NASM on Windows MSVC |
| `ring` | Small, fast, easy to cross-compile | No ML-KEM, so no post-quantum TLS. The user prefers a larger, more widely reviewed library |
| RustCrypto crates | Pure Rust, small | Less audited. The ML-KEM crate is young. Many separate crates to track |
| OpenSSL 3.5+ over FFI | Has every PQ algorithm. Fast everywhere | A large C attack surface. macOS has no system OpenSSL. Heavier static builds |
| libsodium | Small, hard to misuse | No PQ KEM |

## Decision

Use **aws-lc-rs** for every cryptographic primitive in the Rust workspace, and **rustls on
aws-lc-rs** for TLS. `ring` is removed:

- xs-rs's `--direct` AEADs and randomness, and S3's SHA-256 and HMAC, use aws-lc-rs.
- ureq is built with `rustls-no-provider` and given the aws-lc-rs provider. That provider
  offers X25519MLKEM768 first (`crypto::tls_provider`), as xs-helper's does.

`cargo tree --workspace --target all -i ring` prints nothing.

All algorithms are named in one table, `rs/xs-rs/src/crypto.rs` (K32). A new one is a row
there. If it changes the wire, it also gets a new HELLO feature bit.

XXH3 is not cryptography. It stays the C xxHash library, linked the same way as zstd.

## Consequences

- **Builds.** aws-lc-sys builds with cc, without cmake, on every target checked 2026-12-08:
  - x86_64 Linux (glibc);
  - aarch64 Linux, and x86_64 Linux musl, both with `cargo zigbuild`;
  - Windows x86_64-gnu with zig: `rs/scripts/build-release.sh x86_64-pc-windows-gnu`. It links
    only system DLLs; randomness comes from `bcryptprimitives.dll`.

  Windows MSVC needs NASM. The Windows CI job installs it.

  Not yet checked: the release workflow's `musl-gcc` builds (Ubuntu's musl-tools), and
  macOS.
- **Post-quantum.** The same library offers ML-KEM for F7's key wrapping (K16), and ML-DSA for
  release signatures (K20).
- **FIPS.** aws-lc has a FIPS-validated build (`fips` feature). It is not enabled; nothing
  asks for it yet.
