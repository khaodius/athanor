//! Finds key material in an executable image by SHA-1 digest.
//!
//! Every 8-byte-aligned window of each wanted length is hashed and compared against the known
//! digests. Two things keep this from costing a full brute-force pass:
//!
//! - **Runs.** The 101 NG keys and the 272 decryption tables sit back to back in the image. The
//!   first hit in a group anchors the rest: each sibling is checked once at its expected offset,
//!   and a group found whole stops being hashed anywhere else.
//! - **Early exit.** Workers sweep 512 KiB slices in parallel and stop as soon as every group is
//!   complete.
//!
//! SHA-1 itself runs on SHA-NI where the CPU has it (picked at run time by the `sha1` crate).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rayon::prelude::*;
use sha1::{Digest, Sha1};

use crate::hashes;

const ALIGN: usize = 8;
const SLICE: usize = 512 << 10;

/// What a scan found. Missing entries are `None`.
#[derive(Default)]
pub struct Found {
    pub aes: Option<[u8; 32]>,
    pub lut: Option<[u8; 256]>,
    /// 101 expanded NG keys, 272 bytes each.
    pub ng_keys: Vec<Option<Vec<u8>>>,
    /// 272 decryption tables (17 rounds x 16 byte positions), 1024 bytes each.
    pub ng_tables: Vec<Option<Vec<u8>>>,
}

impl Found {
    pub fn ng_keys_found(&self) -> usize {
        self.ng_keys.iter().filter(|k| k.is_some()).count()
    }
    pub fn ng_tables_found(&self) -> usize {
        self.ng_tables.iter().filter(|k| k.is_some()).count()
    }
}

struct Group<'h> {
    len: usize,
    digests: &'h [[u8; 20]],
    /// `(first 8 digest bytes, index)`, sorted, for a binary search per window.
    index: Vec<(u64, u16)>,
    hits: Mutex<Vec<Option<usize>>>,
    remaining: AtomicUsize,
    done: AtomicBool,
}

impl<'h> Group<'h> {
    fn new(len: usize, digests: &'h [[u8; 20]], wanted: bool) -> Self {
        let mut index: Vec<(u64, u16)> =
            digests.iter().enumerate().map(|(i, d)| (prefix(d), i as u16)).collect();
        index.sort_unstable();
        Self {
            len,
            digests,
            index,
            hits: Mutex::new(vec![None; digests.len()]),
            remaining: AtomicUsize::new(digests.len()),
            done: AtomicBool::new(!wanted),
        }
    }

    #[inline]
    fn lookup(&self, d: &[u8; 20]) -> Option<usize> {
        let p = prefix(d);
        let mut i = self.index.partition_point(|e| e.0 < p);
        while i < self.index.len() && self.index[i].0 == p {
            let k = self.index[i].1 as usize;
            if &self.digests[k] == d {
                return Some(k);
            }
            i += 1;
        }
        None
    }

    /// Records a hit and checks every sibling at the offset a contiguous run would put it.
    fn record(&self, image: &[u8], at: usize, idx: usize) {
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        let set = |hits: &mut Vec<Option<usize>>, k: usize, off: usize| {
            if hits[k].is_none() {
                hits[k] = Some(off);
                if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                    self.done.store(true, Ordering::Release);
                }
            }
        };
        set(&mut hits, idx, at);
        let base = at as isize - (idx * self.len) as isize;
        for k in 0..self.digests.len() {
            if hits[k].is_some() {
                continue;
            }
            let off = base + (k * self.len) as isize;
            if off < 0 || off as usize + self.len > image.len() {
                continue;
            }
            let off = off as usize;
            let d: [u8; 20] = Sha1::digest(&image[off..off + self.len]).into();
            if d == self.digests[k] {
                set(&mut hits, k, off);
            }
        }
    }

    #[inline]
    fn active(&self) -> bool {
        !self.done.load(Ordering::Relaxed)
    }
}

#[inline]
fn prefix(d: &[u8; 20]) -> u64 {
    u64::from_be_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]])
}

/// Scans `image` for the AES key and, when `want_ng` is set, the NG keys, decryption tables and
/// name lookup table.
pub fn scan_exe(image: &[u8], want_ng: bool) -> Found {
    let aes_digest = [hashes::AES_KEY];
    let lut_digest = [hashes::LUT];
    let groups = [
        Group::new(32, &aes_digest, true),
        Group::new(256, &lut_digest, want_ng),
        Group::new(272, &hashes::NG_KEYS, want_ng),
        Group::new(1024, &hashes::NG_TABLES, want_ng),
    ];

    let slices = image.len().div_ceil(SLICE);
    (0..slices).into_par_iter().for_each(|s| {
        let start = s * SLICE;
        let end = (start + SLICE).min(image.len());
        let mut pos = start;
        while pos < end {
            let mut any = false;
            for g in &groups {
                if !g.active() || pos + g.len > image.len() {
                    continue;
                }
                any = true;
                let d: [u8; 20] = Sha1::digest(&image[pos..pos + g.len]).into();
                if let Some(k) = g.lookup(&d) {
                    g.record(image, pos, k);
                }
            }
            if !any {
                return;
            }
            pos += ALIGN;
        }
    });

    let take = |g: &Group| g.hits.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let bytes = |off: Option<usize>, len: usize| off.map(|o| image[o..o + len].to_vec());

    let aes = take(&groups[0])[0].map(|o| image[o..o + 32].try_into().unwrap());
    let lut = take(&groups[1])[0].map(|o| image[o..o + 256].try_into().unwrap());
    let ng_keys = if want_ng {
        take(&groups[2]).into_iter().map(|o| bytes(o, 272)).collect()
    } else {
        Vec::new()
    };
    let ng_tables = if want_ng {
        take(&groups[3]).into_iter().map(|o| bytes(o, 1024)).collect()
    } else {
        Vec::new()
    };
    Found { aes, lut, ng_keys, ng_tables }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_nothing_in_noise() {
        let image: Vec<u8> =
            (0..200_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let f = scan_exe(&image, true);
        assert!(f.aes.is_none() && f.lut.is_none());
        assert_eq!(f.ng_keys_found(), 0);
        assert_eq!(f.ng_tables_found(), 0);
    }

    #[test]
    fn contiguous_run_is_followed_from_one_anchor() {
        // A synthetic group: three 272-byte "keys" back to back, digests computed here.
        let keys: Vec<Vec<u8>> =
            (0..3u8).map(|k| vec![k.wrapping_mul(37).wrapping_add(1); 272]).collect();
        let digests: Vec<[u8; 20]> = keys.iter().map(|k| Sha1::digest(k).into()).collect();
        let mut image = vec![0xAAu8; 8192];
        let base = 1024;
        for (i, k) in keys.iter().enumerate() {
            image[base + i * 272..base + (i + 1) * 272].copy_from_slice(k);
        }
        let g = Group::new(272, &digests, true);
        g.record(&image, base + 272, 1);
        let hits = g.hits.lock().unwrap().clone();
        assert_eq!(hits, vec![Some(base), Some(base + 272), Some(base + 544)]);
        assert!(!g.active());
    }
}
