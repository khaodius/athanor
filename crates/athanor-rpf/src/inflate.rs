//! Raw-deflate decompression into an exactly sized buffer.

use std::cell::RefCell;

use libdeflater::{DecompressionError, Decompressor};

thread_local! {
    // A decompressor carries ~40 KiB of tables; one per thread, reused for every file.
    static INFLATER: RefCell<Decompressor> = RefCell::new(Decompressor::new());
}

/// Inflates `src` into a buffer of `expected` bytes. When `expected` is wrong (modded archives
/// lie about sizes) it falls back to a growing decoder. `None` means `src` is not deflate data.
pub fn inflate(src: &[u8], expected: usize) -> Option<Vec<u8>> {
    if expected > 0 {
        // Zeroing costs a memset at memory bandwidth, a few percent of inflate time, and keeps the
        // buffer initialized for libdeflate's `&mut [u8]` API.
        let mut out = vec![0u8; expected];
        let r = INFLATER.with(|d| d.borrow_mut().deflate_decompress(src, &mut out));
        match r {
            Ok(n) => {
                out.truncate(n);
                return Some(out);
            }
            Err(DecompressionError::InsufficientSpace) => {}
            Err(DecompressionError::BadData) => return None,
        }
    }
    miniz_oxide::inflate::decompress_to_vec(src).ok()
}

/// Raw-deflates `src` at a level from 1 (fastest) to 12 (smallest), as archives and resource
/// files store data.
pub fn deflate(src: &[u8], level: i32) -> Vec<u8> {
    use libdeflater::{CompressionLvl, Compressor};
    let lvl = CompressionLvl::new(level.clamp(1, 12)).unwrap_or_default();
    let mut c = Compressor::new(lvl);
    let mut out = vec![0u8; c.deflate_compress_bound(src.len())];
    let n = c.deflate_compress(src, &mut out).expect("the bound is large enough");
    out.truncate(n);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let src: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let z = deflate(&src, 6);
        assert!(z.len() < src.len());
        assert_eq!(inflate(&z, src.len()).unwrap(), src);
    }
}
