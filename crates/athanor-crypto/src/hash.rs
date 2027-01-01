//! The game's string hashes.

/// Jenkins one-at-a-time, the hash behind every `joaat` name in the game's data. Bytes are hashed
/// as given; callers lowercase first where the game does.
#[inline]
pub const fn joaat(data: &[u8]) -> u32 {
    let mut h: u32 = 0;
    let mut i = 0;
    while i < data.len() {
        h = h.wrapping_add(data[i] as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// [`joaat`] over the ASCII-lowercased bytes, without allocating.
#[inline]
pub const fn joaat_lower(data: &[u8]) -> u32 {
    let mut h: u32 = 0;
    let mut i = 0;
    while i < data.len() {
        h = h.wrapping_add(data[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// The archive-name hash that picks an NG key: each byte goes through the executable's 256-byte
/// lookup table (which folds case) before mixing.
#[inline]
pub fn ng_name_hash(lut: &[u8; 256], name: &[u8]) -> u32 {
    let mut r: u32 = 0;
    for &c in name {
        let t = 1025u32.wrapping_mul((lut[c as usize] as u32).wrapping_add(r));
        r = (t >> 6) ^ t;
    }
    let n = r.wrapping_mul(9);
    32769u32.wrapping_mul((n >> 11) ^ n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joaat_known_values() {
        assert_eq!(joaat(b""), 0);
        // Widely published game hashes.
        assert_eq!(joaat(b"adder"), 0xB779A091);
        assert_eq!(joaat(b"prop_bench_01a"), joaat_lower(b"PROP_BENCH_01A"));
    }

    #[test]
    fn ng_hash_identity_lut_matches_formula() {
        let lut: [u8; 256] = std::array::from_fn(|i| i as u8);
        // Reference: the formula written out longhand.
        let mut r: u32 = 0;
        for &c in b"x64a.rpf" {
            let t = 1025u32.wrapping_mul(c as u32 + r);
            r = (t >> 6) ^ t;
        }
        let expect = 32769u32.wrapping_mul(((9u32.wrapping_mul(r)) >> 11) ^ 9u32.wrapping_mul(r));
        assert_eq!(ng_name_hash(&lut, b"x64a.rpf"), expect);
    }
}
