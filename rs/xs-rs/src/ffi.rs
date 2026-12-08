//! The C libraries the engine links (XXH3 and one-shot zstd), and the system calls the
//! standard library does not expose, in `unix` and `windows`.

use std::ffi::{c_int, c_void};
use std::io;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[repr(C)]
#[derive(Clone, Copy)]
struct Xxh128 {
    low64: u64,
    high64: u64,
}

extern "C" {
    fn XXH3_64bits(input: *const c_void, length: usize) -> u64;
    fn XXH3_createState() -> *mut c_void;
    fn XXH3_freeState(state: *mut c_void) -> c_int;
    fn XXH3_128bits_reset(state: *mut c_void) -> c_int;
    fn XXH3_128bits_update(state: *mut c_void, input: *const c_void, length: usize) -> c_int;
    fn XXH3_128bits_digest(state: *const c_void) -> Xxh128;
    fn ZSTD_compressBound(src_size: usize) -> usize;
    fn ZSTD_compress(dst: *mut c_void, dst_capacity: usize, src: *const c_void, src_size: usize, level: c_int) -> usize;
    fn ZSTD_decompress(dst: *mut c_void, dst_capacity: usize, src: *const c_void, compressed_size: usize) -> usize;
    fn ZSTD_isError(code: usize) -> u32;
    fn ZSTD_minCLevel() -> c_int;
    fn ZSTD_maxCLevel() -> c_int;
}

pub fn xxh3_64(bytes: &[u8]) -> u64 {
    // SAFETY: the pointer and length describe a live slice for the call.
    unsafe { XXH3_64bits(bytes.as_ptr().cast(), bytes.len()) }
}

/// Incremental XXH3-128, the hash `hash_prefix_fd` computes over a resume prefix.
pub struct Xxh3_128 {
    state: *mut c_void,
}

impl Xxh3_128 {
    pub fn new() -> io::Result<Self> {
        // SAFETY: createState allocates the opaque state; we free it on drop.
        let state = unsafe { XXH3_createState() };
        if state.is_null() {
            return Err(io::Error::other("cannot allocate an XXH3-128 state"));
        }
        let hash = Self { state };
        // SAFETY: the state came from createState and is live.
        if unsafe { XXH3_128bits_reset(hash.state) } != 0 {
            return Err(io::Error::other("cannot reset an XXH3-128 state"));
        }
        Ok(hash)
    }

    pub fn update(&mut self, bytes: &[u8]) -> io::Result<()> {
        // SAFETY: the state is live and the slice describes readable bytes.
        let code = unsafe { XXH3_128bits_update(self.state, bytes.as_ptr().cast(), bytes.len()) };
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::other("XXH3-128 update failed"))
        }
    }

    pub fn digest(&self) -> [u64; 2] {
        // SAFETY: digest only reads the live state.
        let hash = unsafe { XXH3_128bits_digest(self.state) };
        [hash.low64, hash.high64]
    }
}

impl Drop for Xxh3_128 {
    fn drop(&mut self) {
        // SAFETY: the state was allocated by createState and has not been freed.
        unsafe { XXH3_freeState(self.state) };
    }
}

/// The levels this libzstd accepts, `ZSTD_minCLevel` to `ZSTD_maxCLevel`.
pub fn zstd_level_bounds() -> (i32, i32) {
    // SAFETY: both are constant queries with no arguments.
    unsafe { (ZSTD_minCLevel(), ZSTD_maxCLevel()) }
}

/// One zstd frame, whatever its size, as `ZSTD_compressCCtx` writes it for `level`.
pub fn zstd_compress_exact(raw: &[u8], level: i32) -> io::Result<Vec<u8>> {
    // SAFETY: the capacity is the library's own bound and both buffers are live.
    unsafe {
        let bound = ZSTD_compressBound(raw.len());
        let mut out = vec![0u8; bound];
        let n = ZSTD_compress(out.as_mut_ptr().cast(), bound, raw.as_ptr().cast(), raw.len(), level);
        if ZSTD_isError(n) != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "zstd compression failed"));
        }
        out.truncate(n);
        Ok(out)
    }
}

pub fn zstd_decompress(src: &[u8], raw_len: usize) -> io::Result<Vec<u8>> {
    let mut out = vec![0u8; raw_len];
    // SAFETY: `out` has exactly `raw_len` bytes, which is the advertised size.
    let n = unsafe { ZSTD_decompress(out.as_mut_ptr().cast(), raw_len, src.as_ptr().cast(), src.len()) };
    if n == raw_len && unsafe { ZSTD_isError(n) } == 0 {
        Ok(out)
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidData, "zstd frame did not decompress to its advertised size"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_zstd_frame_is_the_one_the_cpp_reference_writes() {
        // Hex from ZSTD_compressCCtx on the parent's libzstd, level 3, for this input.
        let raw = b"xs zstd compressor test\n".repeat(20);
        let expected = [
            0x28, 0xb5, 0x2f, 0xfd, 0x60, 0xe0, 0x00, 0xfd, 0x00, 0x00, 0xc0, 0x78, 0x73, 0x20, 0x7a, 0x73, 0x74, 0x64,
            0x20, 0x63, 0x6f, 0x6d, 0x70, 0x72, 0x65, 0x73, 0x73, 0x6f, 0x72, 0x20, 0x74, 0x65, 0x73, 0x74, 0x0a, 0x01,
            0x00, 0x14, 0xaf, 0x3a, 0xc7,
        ];
        assert_eq!(zstd_compress_exact(&raw, 3).unwrap(), expected);
        assert_eq!(zstd_decompress(&expected, raw.len()).unwrap(), raw);
    }

    #[test]
    fn the_resume_hash_is_xxh3_128_as_the_cpp_computes_it() {
        let mut hash = Xxh3_128::new().unwrap();
        assert_eq!(hash.digest(), [0x6001_c324_468d_497f, 0x99aa_06d3_0147_98d8]);
        hash.update(b"a").unwrap();
        hash.update(b"bc").unwrap();
        assert_eq!(hash.digest(), [0x78af_5f94_892f_3950, 0x06b0_5ab6_733a_6185]);
    }

    #[test]
    fn the_level_bounds_come_from_the_library() {
        let (minimum, maximum) = zstd_level_bounds();
        assert!(minimum <= -5 && maximum >= 22);
    }
}
