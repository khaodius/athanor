//! AES-256 in ECB mode with no padding, as the game uses it: the trailing `len % 16` bytes are
//! stored in the clear.

use aes::Aes256;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use rayon::prelude::*;

type Block = GenericArray<u8, aes::cipher::consts::U16>;

/// Inputs at least this long are split across threads; below it the thread hand-off costs more
/// than it saves (AES-NI decrypts roughly 4 GB/s per core).
const PARALLEL_MIN: usize = 1 << 20;
const CHUNK: usize = 256 << 10;

#[inline]
fn blocks(data: &mut [u8]) -> &mut [Block] {
    let n = data.len() / 16;
    // SAFETY: `GenericArray<u8, U16>` is `repr(transparent)` over `[u8; 16]`, alignment 1, and
    // the slice covers exactly `n * 16` initialized bytes of `data`.
    unsafe { std::slice::from_raw_parts_mut(data.as_mut_ptr().cast::<Block>(), n) }
}

/// Decrypts every whole 16-byte block of `data` in place.
pub fn decrypt_aes(key: &[u8; 32], data: &mut [u8]) {
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let whole = data.len() & !15;
    let data = &mut data[..whole];
    if whole >= PARALLEL_MIN {
        data.par_chunks_mut(CHUNK).for_each(|c| cipher.decrypt_blocks(blocks(c)));
    } else {
        cipher.decrypt_blocks(blocks(data));
    }
}

/// Encrypts every whole 16-byte block of `data` in place.
pub fn encrypt_aes(key: &[u8; 32], data: &mut [u8]) {
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let whole = data.len() & !15;
    let data = &mut data[..whole];
    if whole >= PARALLEL_MIN {
        data.par_chunks_mut(CHUNK).for_each(|c| cipher.encrypt_blocks(blocks(c)));
    } else {
        cipher.encrypt_blocks(blocks(data));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // FIPS-197 appendix C.3.
    #[test]
    fn fips_197_vector() {
        let key: [u8; 32] = std::array::from_fn(|i| i as u8);
        let mut block: [u8; 16] = std::array::from_fn(|i| (i as u8) * 0x11);
        encrypt_aes(&key, &mut block);
        assert_eq!(
            block,
            [
                0x8e, 0xa2, 0xb7, 0xca, 0x51, 0x67, 0x45, 0xbf, 0xea, 0xfc, 0x49, 0x90, 0x4b, 0x49,
                0x60, 0x89
            ]
        );
        decrypt_aes(&key, &mut block);
        assert_eq!(block, std::array::from_fn(|i| (i as u8) * 0x11));
    }

    #[test]
    fn tail_stays_clear_and_parallel_matches_serial() {
        let key = [7u8; 32];
        let len = PARALLEL_MIN * 2 + 13;
        let plain: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
        let mut big = plain.clone();
        encrypt_aes(&key, &mut big);
        assert_eq!(&big[len - 13..], &plain[len - 13..]);
        // Serial reference on a small slice of the same data.
        let mut head = plain[..4096].to_vec();
        encrypt_aes(&key, &mut head);
        assert_eq!(&big[..4096], &head[..]);
        decrypt_aes(&key, &mut big);
        assert_eq!(big, plain);
    }
}
