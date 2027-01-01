//! The packed 16-byte table-of-contents records.

use crate::resource::PageFlags;

const DIR_TAG: u32 = 0x7FFF_FF00;
/// A resource's 24-bit size field holds this when the real size lives in its data header.
pub(crate) const SIZE_IN_HEADER: u32 = 0xFF_FFFF;

/// One decoded record. Decoding is a handful of shifts, so entries are decoded on every access
/// rather than stored twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub index: u32,
    pub name_offset: u32,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Directory {
        first: u32,
        count: u32,
    },
    /// A plain file, optionally deflated and/or encrypted.
    Binary {
        /// In 512-byte blocks from the archive start.
        offset: u32,
        /// Stored (compressed) size, or 0 when stored uncompressed.
        size: u32,
        uncompressed: u32,
        encrypted: bool,
    },
    /// A paged resource (`.ydr`, `.ytd`, `.ymap`, ...): a 16-byte header, then deflated pages.
    Resource {
        offset: u32,
        /// Stored size including the header; [`SIZE_IN_HEADER`] when it does not fit 24 bits.
        size: u32,
        system: PageFlags,
        graphics: PageFlags,
    },
}

impl Entry {
    #[inline(always)]
    pub(crate) fn decode(index: u32, r: &[u8; 16]) -> Self {
        let w1 = u32::from_le_bytes([r[4], r[5], r[6], r[7]]);
        let w2 = u32::from_le_bytes([r[8], r[9], r[10], r[11]]);
        let w3 = u32::from_le_bytes([r[12], r[13], r[14], r[15]]);
        if w1 == DIR_TAG {
            let name_offset = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
            return Self {
                index,
                name_offset,
                kind: EntryKind::Directory { first: w2, count: w3 },
            };
        }
        let name_offset = u16::from_le_bytes([r[0], r[1]]) as u32;
        let size = u32::from_le_bytes([r[2], r[3], r[4], 0]);
        let off = u32::from_le_bytes([r[5], r[6], r[7], 0]);
        let kind = if w1 & 0x8000_0000 == 0 {
            EntryKind::Binary { offset: off, size, uncompressed: w2, encrypted: w3 != 0 }
        } else {
            EntryKind::Resource {
                offset: off & 0x7F_FFFF,
                size,
                system: PageFlags(w2),
                graphics: PageFlags(w3),
            }
        };
        Self { index, name_offset, kind }
    }

    #[inline]
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, EntryKind::Directory { .. })
    }

    #[inline]
    pub fn is_resource(&self) -> bool {
        matches!(self.kind, EntryKind::Resource { .. })
    }

    /// Where a file's stored data starts, in bytes from the archive start; 0 for a directory.
    #[inline]
    pub fn offset_bytes(&self) -> usize {
        match self.kind {
            EntryKind::Directory { .. } => 0,
            EntryKind::Binary { offset, .. } | EntryKind::Resource { offset, .. } => {
                offset as usize * crate::BLOCK as usize
            }
        }
    }

    /// The decoded size: uncompressed bytes for a binary file, page total for a resource.
    #[inline]
    pub fn data_size(&self) -> u64 {
        match self.kind {
            EntryKind::Directory { .. } => 0,
            EntryKind::Binary { uncompressed, .. } => uncompressed as u64,
            EntryKind::Resource { system, graphics, .. } => {
                system.size() as u64 + graphics.size() as u64
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_three_kinds() {
        let mut d = [0u8; 16];
        d[0..4].copy_from_slice(&5u32.to_le_bytes());
        d[4..8].copy_from_slice(&DIR_TAG.to_le_bytes());
        d[8..12].copy_from_slice(&1u32.to_le_bytes());
        d[12..16].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(Entry::decode(0, &d).kind, EntryKind::Directory { first: 1, count: 3 });

        let mut b = [0u8; 16];
        b[0..2].copy_from_slice(&9u16.to_le_bytes());
        b[2..5].copy_from_slice(&[0x34, 0x12, 0x00]);
        b[5..8].copy_from_slice(&[0x07, 0x00, 0x00]);
        b[8..12].copy_from_slice(&0x5000u32.to_le_bytes());
        b[12..16].copy_from_slice(&1u32.to_le_bytes());
        let e = Entry::decode(1, &b);
        assert_eq!(e.name_offset, 9);
        assert_eq!(
            e.kind,
            EntryKind::Binary { offset: 7, size: 0x1234, uncompressed: 0x5000, encrypted: true }
        );

        let mut r = [0u8; 16];
        r[2..5].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
        r[5..8].copy_from_slice(&[0x02, 0x00, 0x80]);
        r[8..12].copy_from_slice(&(1u32 << 17).to_le_bytes());
        let e = Entry::decode(2, &r);
        assert!(matches!(e.kind, EntryKind::Resource { offset: 2, size: SIZE_IN_HEADER, .. }));
        assert_eq!(e.data_size(), 8192);
    }
}
