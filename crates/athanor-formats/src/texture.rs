//! Textures and texture dictionaries (`.ytd`, and the dictionaries embedded in drawables).
//!
//! Legacy layout of `rage::grcTexturePC` (0x90 bytes):
//!
//! ```text
//! 0x28 u64 name pointer      0x50 u16 width   0x52 u16 height   0x54 u16 depth
//! 0x56 u16 row pitch         0x58 u32 format (D3D9 code or FourCC)
//! 0x5D u8  mip levels        0x70 u64 pixel data pointer (graphics pages)
//! ```
//!
//! A dictionary (0x40 bytes) holds a sorted list of name hashes at 0x20 and the matching list of
//! texture pointers at 0x30, so a lookup by hash is a binary search.

use crate::res::{Block, Resource};

/// Resource version of `.ytd` files.
pub const YTD_VERSION: u32 = 13;

/// A texture's pixel format, as the legacy game stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    A8R8G8B8,
    X8R8G8B8,
    A1R5G5B5,
    A8,
    A8B8G8R8,
    L8,
    Dxt1,
    Dxt3,
    Dxt5,
    Ati1,
    Ati2,
    Bc7,
    Unknown(u32),
}

impl Format {
    pub const fn from_code(c: u32) -> Self {
        match c {
            21 => Self::A8R8G8B8,
            22 => Self::X8R8G8B8,
            25 => Self::A1R5G5B5,
            28 => Self::A8,
            32 => Self::A8B8G8R8,
            50 => Self::L8,
            0x3154_5844 => Self::Dxt1,
            0x3354_5844 => Self::Dxt3,
            0x3554_5844 => Self::Dxt5,
            0x3149_5441 => Self::Ati1,
            0x3249_5441 => Self::Ati2,
            0x2037_4342 => Self::Bc7,
            c => Self::Unknown(c),
        }
    }

    pub const fn code(self) -> u32 {
        match self {
            Self::A8R8G8B8 => 21,
            Self::X8R8G8B8 => 22,
            Self::A1R5G5B5 => 25,
            Self::A8 => 28,
            Self::A8B8G8R8 => 32,
            Self::L8 => 50,
            Self::Dxt1 => 0x3154_5844,
            Self::Dxt3 => 0x3354_5844,
            Self::Dxt5 => 0x3554_5844,
            Self::Ati1 => 0x3149_5441,
            Self::Ati2 => 0x3249_5441,
            Self::Bc7 => 0x2037_4342,
            Self::Unknown(c) => c,
        }
    }

    /// The matching `DXGI_FORMAT` value, for creating a GPU texture or writing a DX10 DDS.
    pub const fn dxgi(self) -> u32 {
        match self {
            Self::A8R8G8B8 => 87, // B8G8R8A8_UNORM
            Self::X8R8G8B8 => 88, // B8G8R8X8_UNORM
            Self::A1R5G5B5 => 86, // B5G5R5A1_UNORM
            Self::A8 => 65,       // A8_UNORM
            Self::A8B8G8R8 => 28, // R8G8B8A8_UNORM
            Self::L8 => 61,       // R8_UNORM
            Self::Dxt1 => 71,     // BC1_UNORM
            Self::Dxt3 => 74,     // BC2_UNORM
            Self::Dxt5 => 77,     // BC3_UNORM
            Self::Ati1 => 80,     // BC4_UNORM
            Self::Ati2 => 83,     // BC5_UNORM
            Self::Bc7 => 98,      // BC7_UNORM
            Self::Unknown(_) => 0,
        }
    }

    /// Bytes per 4x4 block for block-compressed formats.
    pub const fn block_bytes(self) -> Option<usize> {
        match self {
            Self::Dxt1 | Self::Ati1 => Some(8),
            Self::Dxt3 | Self::Dxt5 | Self::Ati2 | Self::Bc7 => Some(16),
            _ => None,
        }
    }

    /// Bits per pixel for uncompressed formats.
    pub const fn bits_per_pixel(self) -> usize {
        match self {
            Self::A8R8G8B8 | Self::X8R8G8B8 | Self::A8B8G8R8 => 32,
            Self::A1R5G5B5 => 16,
            Self::A8 | Self::L8 => 8,
            Self::Dxt1 | Self::Ati1 => 4,
            Self::Dxt3 | Self::Dxt5 | Self::Ati2 | Self::Bc7 => 8,
            Self::Unknown(_) => 0,
        }
    }

    /// Row pitch and byte size of one mip of `w` x `h`.
    pub const fn mip_size(self, w: u32, h: u32) -> (usize, usize) {
        let (w, h) = (if w == 0 { 1 } else { w } as usize, if h == 0 { 1 } else { h } as usize);
        match self.block_bytes() {
            Some(b) => {
                let pitch = w.div_ceil(4) * b;
                (pitch, pitch * h.div_ceil(4))
            }
            None => {
                let pitch = (w * self.bits_per_pixel()).div_ceil(8);
                (pitch, pitch * h)
            }
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::A8R8G8B8 => "A8R8G8B8",
            Self::X8R8G8B8 => "X8R8G8B8",
            Self::A1R5G5B5 => "A1R5G5B5",
            Self::A8 => "A8",
            Self::A8B8G8R8 => "A8B8G8R8",
            Self::L8 => "L8",
            Self::Dxt1 => "DXT1",
            Self::Dxt3 => "DXT3",
            Self::Dxt5 => "DXT5",
            Self::Ati1 => "ATI1",
            Self::Ati2 => "ATI2",
            Self::Bc7 => "BC7",
            Self::Unknown(_) => "unknown",
        }
    }
}

/// One mip level inside a texture's pixel data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mip {
    pub width: u32,
    pub height: u32,
    pub pitch: usize,
    pub offset: usize,
    pub len: usize,
}

/// A texture, read in place.
#[derive(Clone, Copy, Debug)]
pub struct Texture<'r> {
    b: Block<'r>,
}

impl<'r> Texture<'r> {
    pub const SIZE: usize = 0x90;

    #[inline]
    pub fn new(b: Block<'r>) -> Self {
        Self { b }
    }

    /// The name, when it is UTF-8; `""` otherwise (see [`name_bytes`](Self::name_bytes)).
    pub fn name(&self) -> &'r str {
        self.b.str(0x28).unwrap_or("")
    }

    /// The name's bytes as stored, whatever their encoding.
    pub fn name_bytes(&self) -> &'r [u8] {
        self.b.cstr(0x28).unwrap_or(b"")
    }

    /// The name for display: invalid bytes shown as replacement characters.
    pub fn name_lossy(&self) -> std::borrow::Cow<'r, str> {
        String::from_utf8_lossy(self.name_bytes())
    }

    /// The JOAAT hash of the lowercased name, which is how materials refer to textures.
    pub fn name_hash(&self) -> u32 {
        athanor_crypto::hash::joaat_lower(self.name_bytes())
    }

    pub fn width(&self) -> u32 {
        self.b.u16(0x50) as u32
    }

    pub fn height(&self) -> u32 {
        self.b.u16(0x52) as u32
    }

    pub fn depth(&self) -> u32 {
        self.b.u16(0x54).max(1) as u32
    }

    pub fn stride(&self) -> u32 {
        self.b.u16(0x56) as u32
    }

    pub fn format(&self) -> Format {
        Format::from_code(self.b.u32(0x58))
    }

    pub fn levels(&self) -> u32 {
        self.b.u8(0x5D).max(1) as u32
    }

    pub fn usage(&self) -> u32 {
        self.b.u32(0x40)
    }

    /// The mip chain as it lies in the pixel data. Block formats are sized by whole blocks, so
    /// the 2x2 and 1x1 tail mips get their real 8- or 16-byte size (CodeWalker divides by four
    /// per level, which cuts those mips short).
    pub fn mips(&self) -> impl Iterator<Item = Mip> + use<> {
        let (f, w, h) = (self.format(), self.width(), self.height());
        let mut offset = 0;
        (0..self.levels()).map(move |i| {
            let (mw, mh) = ((w >> i).max(1), (h >> i).max(1));
            let (pitch, len) = f.mip_size(mw, mh);
            let m = Mip { width: mw, height: mh, pitch, offset, len };
            offset += len;
            m
        })
    }

    /// Byte size of the whole mip chain.
    pub fn data_len(&self) -> usize {
        self.mips().map(|m| m.len).sum::<usize>() * self.depth() as usize
    }

    /// The pixel data, borrowed from the graphics pages. Shorter than [`data_len`] only for a
    /// truncated file.
    pub fn data(&self) -> &'r [u8] {
        self.b.resource().bytes(self.b.u64(0x70), self.data_len()).unwrap_or(&[])
    }

    /// Whether the texture's pixels are stored in this resource. Textures in a drawable's
    /// material list are often references to a `.ytd`, with a name and no data.
    pub fn has_data(&self) -> bool {
        self.b.u64(0x70) != 0 && self.width() > 0
    }

    pub fn block(&self) -> Block<'r> {
        self.b
    }
}

/// A texture dictionary.
#[derive(Clone, Copy, Debug)]
pub struct TextureDictionary<'r> {
    b: Block<'r>,
}

impl<'r> TextureDictionary<'r> {
    #[inline]
    pub fn new(b: Block<'r>) -> Self {
        Self { b }
    }

    /// The dictionary at the root of a `.ytd`.
    pub fn from_ytd(res: &'r Resource<'r>) -> Self {
        Self::new(res.root())
    }

    pub fn block(&self) -> Block<'r> {
        self.b
    }

    pub fn len(&self) -> usize {
        self.b.u16(0x38) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn hashes(&self) -> impl ExactSizeIterator<Item = u32> + use<'r> {
        self.b.u32_list(0x20)
    }

    pub fn textures(&self) -> impl Iterator<Item = Texture<'r>> + use<'r> {
        self.b.ptr_list(0x30).map(Texture::new)
    }

    /// The texture with this name hash: a binary search over the sorted hash list.
    pub fn get(&self, hash: u32) -> Option<Texture<'r>> {
        let (arr, n) = self.b.list(0x20);
        let arr = arr?;
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let h = arr.u32(mid * 4);
            match h.cmp(&hash) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let (tex, _) = self.b.list(0x30);
                    return self.b.resource().at(tex?.u64(mid * 8)).map(Texture::new);
                }
            }
        }
        // Hand-built dictionaries are not always sorted.
        self.textures().find(|t| t.name_hash() == hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mip_sizes() {
        assert_eq!(Format::Dxt1.mip_size(256, 256), (512, 32768));
        assert_eq!(Format::Dxt5.mip_size(2, 1), (16, 16));
        assert_eq!(Format::A8R8G8B8.mip_size(3, 2), (12, 24));
        assert_eq!(Format::from_code(0x3554_5844), Format::Dxt5);
        assert_eq!(Format::Bc7.code(), 0x2037_4342);
    }
}
