//! Audio game data (`.rel`): a data block of typed items, a name table and an index.
//!
//! ```text
//! u32 type (151 for game data)  u32 data length  data
//! u32 name table length  u32 names  u32 offsets[names]  NUL-terminated names
//! u32 items  { u32 name hash, u32 offset, u32 length }[items]   (hashes; audioconfig differs)
//! ```
//! Each item starts with a byte naming its type; the next three bytes are its name table entry.

pub struct RelFile {
    pub kind: u32,
    pub data: Vec<u8>,
    /// Name hash, offset and length of each item in `data`.
    pub index: Vec<(u32, u32, u32)>,
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

impl RelFile {
    /// Reads a file indexed by hashes; `None` for the string-indexed audio config.
    pub fn parse(d: &[u8]) -> Option<Self> {
        let kind = u32_at(d, 0)?;
        let len = u32_at(d, 4)? as usize;
        let data = d.get(8..8 + len)?.to_vec();
        let mut p = 8 + len;
        let names_len = u32_at(d, p)? as usize;
        let names = u32_at(d, p + 4)? as usize;
        p += 8 + names * 4;
        if names > 0 {
            // The strings follow the offsets; skip them.
            for _ in 0..names {
                let n = d.get(p..)?.iter().position(|&c| c == 0)?;
                p += n + 1;
            }
        }
        let count = u32_at(d, p)? as usize;
        p += 4;
        if kind == 4 && names_len == 4 {
            return None;
        }
        let index = (0..count)
            .map(|i| {
                let at = p + i * 12;
                Some((u32_at(d, at)?, u32_at(d, at + 4)?, u32_at(d, at + 8)?))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { kind, data, index })
    }

    /// Each item's name hash, type byte and bytes.
    pub fn items(&self) -> impl Iterator<Item = (u32, u8, &[u8])> {
        self.index.iter().filter_map(|&(h, o, l)| {
            let b = self.data.get(o as usize..(o + l) as usize)?;
            Some((h, *b.first()?, b))
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn items_by_hash() {
        let mut f = Vec::new();
        f.extend(151u32.to_le_bytes());
        let data = [0u8, 0, 0, 0, 38, 0, 0, 0, 1, 2, 3, 4];
        f.extend((data.len() as u32).to_le_bytes());
        f.extend(data);
        f.extend(4u32.to_le_bytes());
        f.extend(1u32.to_le_bytes());
        f.extend(0u32.to_le_bytes());
        f.extend(b"ar_x\0");
        f.extend(1u32.to_le_bytes());
        f.extend([0xAAu8, 0xBB, 0xCC, 0xDD]);
        f.extend(4u32.to_le_bytes());
        f.extend(8u32.to_le_bytes());
        let r = super::RelFile::parse(&f).unwrap();
        let items: Vec<_> = r.items().collect();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, 0xDDCC_BBAA);
        assert_eq!(items[0].1, 38);
        assert_eq!(items[0].2.len(), 8);
    }
}
