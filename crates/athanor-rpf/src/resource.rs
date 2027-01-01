//! Resource (`RSC7`) page flags.

pub const RSC7_MAGIC: u32 = 0x3743_5352;

/// A resource's system or graphics page flags: a base page size and the count of pages at each
/// of nine power-of-two multiples of it, plus a 4-bit version in the top nibble.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PageFlags(pub u32);

impl PageFlags {
    #[inline]
    pub const fn version(self) -> u32 {
        self.0 >> 28
    }

    /// Bytes the pages add up to.
    #[inline]
    pub const fn size(self) -> u32 {
        let f = self.0;
        let units = ((f >> 27) & 0x1)
            + (((f >> 26) & 0x1) << 1)
            + (((f >> 25) & 0x1) << 2)
            + (((f >> 24) & 0x1) << 3)
            + (((f >> 17) & 0x7F) << 4)
            + (((f >> 11) & 0x3F) << 5)
            + (((f >> 7) & 0xF) << 6)
            + (((f >> 5) & 0x3) << 7)
            + (((f >> 4) & 0x1) << 8);
        (0x200u32 << (f & 0xF)).wrapping_mul(units)
    }

    #[inline]
    pub const fn page_count(self) -> u32 {
        let f = self.0;
        ((f >> 4) & 0x1)
            + ((f >> 5) & 0x3)
            + ((f >> 7) & 0xF)
            + ((f >> 11) & 0x3F)
            + ((f >> 17) & 0x7F)
            + ((f >> 24) & 0x1)
            + ((f >> 25) & 0x1)
            + ((f >> 26) & 0x1)
            + ((f >> 27) & 0x1)
    }
}

/// The 16-byte header a resource file starts with outside an archive.
#[inline]
pub fn resource_header(system: PageFlags, graphics: PageFlags) -> [u8; 16] {
    let version = (system.version() << 4) | graphics.version();
    let mut h = [0u8; 16];
    h[0..4].copy_from_slice(&RSC7_MAGIC.to_le_bytes());
    h[4..8].copy_from_slice(&version.to_le_bytes());
    h[8..12].copy_from_slice(&system.0.to_le_bytes());
    h[12..16].copy_from_slice(&graphics.0.to_le_bytes());
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_from_flags() {
        // One page of 16 x 512 (s4 = 1, shift 0) is 8 KiB, as in a small texture dictionary.
        assert_eq!(PageFlags(1 << 17).size(), 8192);
        // Shift 1 with one top-multiple page: 1024 << 8 = 256 KiB.
        assert_eq!(PageFlags(1 | (1 << 4)).size(), 262_144);
        assert_eq!(PageFlags(0x9000_0000).version(), 9);
    }
}
