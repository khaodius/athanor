//! The "NG" cipher: a 17-round table cipher on 16-byte blocks, keyed per file by name and size.
//!
//! Each round maps the 16 state bytes through 16 lookup tables of 256 words and folds in a round
//! key. Rounds 0, 1 and 16 read the bytes in order ("A" rounds); rounds 2 to 15 read them in a
//! diagonal order that also shuffles the words ("B" rounds). A round's tables are 16 KiB, so the
//! whole schedule (272 KiB) stays in L2 while a file decrypts.
//!
//! The state lives in four little-endian `u32`s for the whole block; bytes are pulled out with
//! shifts, so there is no per-round byte array, no bounds check (every index is a `u8`) and no
//! allocation.

use rayon::prelude::*;

pub const NG_ROUNDS: usize = 17;
pub const NG_KEY_COUNT: usize = 101;
/// Four round-key words per round.
pub const NG_KEY_WORDS: usize = NG_ROUNDS * 4;

/// The decryption tables: `[round][byte position][byte value]`.
pub type NgTables = [[[u32; 256]; 16]; NG_ROUNDS];
/// One expanded key: four words per round.
pub type NgKey = [u32; NG_KEY_WORDS];

const PARALLEL_MIN: usize = 512 << 10;
const CHUNK: usize = 64 << 10;

#[inline(always)]
fn lk(t: &[[u32; 256]; 16], i: usize, w: u32, byte: u32) -> u32 {
    // `(w >> 8*byte) as u8` is always < 256 and `i` is a literal < 16 at every call site, so the
    // compiler drops both bounds checks.
    t[i][((w >> (byte * 8)) & 0xff) as usize]
}

#[inline(always)]
fn round_a(t: &[[u32; 256]; 16], k: &[u32], s: [u32; 4]) -> [u32; 4] {
    [
        lk(t, 0, s[0], 0) ^ lk(t, 1, s[0], 1) ^ lk(t, 2, s[0], 2) ^ lk(t, 3, s[0], 3) ^ k[0],
        lk(t, 4, s[1], 0) ^ lk(t, 5, s[1], 1) ^ lk(t, 6, s[1], 2) ^ lk(t, 7, s[1], 3) ^ k[1],
        lk(t, 8, s[2], 0) ^ lk(t, 9, s[2], 1) ^ lk(t, 10, s[2], 2) ^ lk(t, 11, s[2], 3) ^ k[2],
        lk(t, 12, s[3], 0) ^ lk(t, 13, s[3], 1) ^ lk(t, 14, s[3], 2) ^ lk(t, 15, s[3], 3) ^ k[3],
    ]
}

#[inline(always)]
fn round_b(t: &[[u32; 256]; 16], k: &[u32], s: [u32; 4]) -> [u32; 4] {
    // Byte n of the block is byte n%4 of word n/4.
    [
        lk(t, 0, s[0], 0) ^ lk(t, 7, s[1], 3) ^ lk(t, 10, s[2], 2) ^ lk(t, 13, s[3], 1) ^ k[0],
        lk(t, 1, s[0], 1) ^ lk(t, 4, s[1], 0) ^ lk(t, 11, s[2], 3) ^ lk(t, 14, s[3], 2) ^ k[1],
        lk(t, 2, s[0], 2) ^ lk(t, 5, s[1], 1) ^ lk(t, 8, s[2], 0) ^ lk(t, 15, s[3], 3) ^ k[2],
        lk(t, 3, s[0], 3) ^ lk(t, 6, s[1], 2) ^ lk(t, 9, s[2], 1) ^ lk(t, 12, s[3], 0) ^ k[3],
    ]
}

/// Decrypts one block held as four little-endian words.
#[inline(always)]
pub fn decrypt_ng_block(tables: &NgTables, key: &NgKey, mut s: [u32; 4]) -> [u32; 4] {
    s = round_a(&tables[0], &key[0..4], s);
    s = round_a(&tables[1], &key[4..8], s);
    s = round_b(&tables[2], &key[8..12], s);
    s = round_b(&tables[3], &key[12..16], s);
    s = round_b(&tables[4], &key[16..20], s);
    s = round_b(&tables[5], &key[20..24], s);
    s = round_b(&tables[6], &key[24..28], s);
    s = round_b(&tables[7], &key[28..32], s);
    s = round_b(&tables[8], &key[32..36], s);
    s = round_b(&tables[9], &key[36..40], s);
    s = round_b(&tables[10], &key[40..44], s);
    s = round_b(&tables[11], &key[44..48], s);
    s = round_b(&tables[12], &key[48..52], s);
    s = round_b(&tables[13], &key[52..56], s);
    s = round_b(&tables[14], &key[56..60], s);
    s = round_b(&tables[15], &key[60..64], s);
    round_a(&tables[16], &key[64..68], s)
}

#[inline]
fn decrypt_run(tables: &NgTables, key: &NgKey, data: &mut [u8]) {
    for b in data.chunks_exact_mut(16) {
        let s = [
            u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        ];
        let o = decrypt_ng_block(tables, key, s);
        b[0..4].copy_from_slice(&o[0].to_le_bytes());
        b[4..8].copy_from_slice(&o[1].to_le_bytes());
        b[8..12].copy_from_slice(&o[2].to_le_bytes());
        b[12..16].copy_from_slice(&o[3].to_le_bytes());
    }
}

/// Decrypts every whole 16-byte block of `data` in place; the `len % 16` tail is stored in the
/// clear and left alone.
pub fn decrypt_ng(tables: &NgTables, key: &NgKey, data: &mut [u8]) {
    let whole = data.len() & !15;
    let data = &mut data[..whole];
    if whole >= PARALLEL_MIN {
        data.par_chunks_mut(CHUNK).for_each(|c| decrypt_run(tables, key, c));
    } else {
        decrypt_run(tables, key, data);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::util::zeroed_box;

    /// xorshift, so the tests need no extra crate.
    pub(crate) struct Rng(pub u64);
    impl Rng {
        pub(crate) fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as u32
        }
    }

    pub(crate) fn random_tables(rng: &mut Rng) -> Box<NgTables> {
        // SAFETY: integer arrays are valid when zeroed.
        let mut t = unsafe { zeroed_box::<NgTables>() };
        for r in t.iter_mut() {
            for p in r.iter_mut() {
                for v in p.iter_mut() {
                    *v = rng.next();
                }
            }
        }
        t
    }

    /// The cipher exactly as it is usually written: byte arrays per round.
    fn reference_block(t: &NgTables, k: &NgKey, data: [u8; 16]) -> [u8; 16] {
        fn ra(d: [u8; 16], k: &[u32], t: &[[u32; 256]; 16]) -> [u8; 16] {
            let mut out = [0u8; 16];
            for w in 0..4 {
                let x = t[4 * w][d[4 * w] as usize]
                    ^ t[4 * w + 1][d[4 * w + 1] as usize]
                    ^ t[4 * w + 2][d[4 * w + 2] as usize]
                    ^ t[4 * w + 3][d[4 * w + 3] as usize]
                    ^ k[w];
                out[4 * w..4 * w + 4].copy_from_slice(&x.to_le_bytes());
            }
            out
        }
        fn rb(d: [u8; 16], k: &[u32], t: &[[u32; 256]; 16]) -> [u8; 16] {
            let i = |n: usize| d[n] as usize;
            let x = [
                t[0][i(0)] ^ t[7][i(7)] ^ t[10][i(10)] ^ t[13][i(13)] ^ k[0],
                t[1][i(1)] ^ t[4][i(4)] ^ t[11][i(11)] ^ t[14][i(14)] ^ k[1],
                t[2][i(2)] ^ t[5][i(5)] ^ t[8][i(8)] ^ t[15][i(15)] ^ k[2],
                t[3][i(3)] ^ t[6][i(6)] ^ t[9][i(9)] ^ t[12][i(12)] ^ k[3],
            ];
            let mut out = [0u8; 16];
            for w in 0..4 {
                out[4 * w..4 * w + 4].copy_from_slice(&x[w].to_le_bytes());
            }
            out
        }
        let mut b = ra(data, &k[0..4], &t[0]);
        b = ra(b, &k[4..8], &t[1]);
        for r in 2..=15 {
            b = rb(b, &k[4 * r..4 * r + 4], &t[r]);
        }
        ra(b, &k[64..68], &t[16])
    }

    #[test]
    fn matches_reference_on_random_schedule() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let t = random_tables(&mut rng);
        let k: NgKey = std::array::from_fn(|_| rng.next());
        let len = PARALLEL_MIN + 16 * 37 + 9;
        let plain: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        let mut fast = plain.clone();
        decrypt_ng(&t, &k, &mut fast);
        for (i, block) in plain.chunks_exact(16).enumerate().step_by(97) {
            let want = reference_block(&t, &k, block.try_into().unwrap());
            assert_eq!(&fast[i * 16..i * 16 + 16], &want, "block {i}");
        }
        assert_eq!(&fast[len - 9..], &plain[len - 9..], "tail must stay clear");
    }
}
