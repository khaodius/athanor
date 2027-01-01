//! DirectDraw Surface files, for exporting textures and importing replacements.
//!
//! Export writes the classic header with a FourCC or bit masks where one exists, so old tools
//! open the files, and the DX10 extension only for BC7. Import reads both.

use crate::texture::{Format, Texture};

const MAGIC: u32 = 0x2053_4444; // "DDS "
const DDSD_CAPS: u32 = 0x1;
const DDSD_HEIGHT: u32 = 0x2;
const DDSD_WIDTH: u32 = 0x4;
const DDSD_PITCH: u32 = 0x8;
const DDSD_PIXELFORMAT: u32 = 0x1000;
const DDSD_MIPMAPCOUNT: u32 = 0x2_0000;
const DDSD_LINEARSIZE: u32 = 0x8_0000;
const DDSD_DEPTH: u32 = 0x80_0000;
const DDPF_ALPHAPIXELS: u32 = 0x1;
const DDPF_ALPHA: u32 = 0x2;
const DDPF_FOURCC: u32 = 0x4;
const DDPF_RGB: u32 = 0x40;
const DDPF_LUMINANCE: u32 = 0x2_0000;
const DDSCAPS_COMPLEX: u32 = 0x8;
const DDSCAPS_TEXTURE: u32 = 0x1000;
const DDSCAPS_MIPMAP: u32 = 0x40_0000;
const DX10: u32 = 0x3031_5844;

/// Pixel format block: flags, FourCC, bit count and RGBA masks.
fn pixel_format(f: Format) -> [u32; 7] {
    match f {
        Format::A8R8G8B8 => {
            [DDPF_RGB | DDPF_ALPHAPIXELS, 0, 32, 0xFF0000, 0xFF00, 0xFF, 0xFF000000]
        }
        Format::X8R8G8B8 => [DDPF_RGB, 0, 32, 0xFF0000, 0xFF00, 0xFF, 0],
        Format::A8B8G8R8 => {
            [DDPF_RGB | DDPF_ALPHAPIXELS, 0, 32, 0xFF, 0xFF00, 0xFF0000, 0xFF000000]
        }
        Format::A1R5G5B5 => [DDPF_RGB | DDPF_ALPHAPIXELS, 0, 16, 0x7C00, 0x3E0, 0x1F, 0x8000],
        Format::A8 => [DDPF_ALPHA, 0, 8, 0, 0, 0, 0xFF],
        Format::L8 => [DDPF_LUMINANCE, 0, 8, 0xFF, 0, 0, 0],
        Format::Bc7 => [DDPF_FOURCC, DX10, 0, 0, 0, 0, 0],
        f => [DDPF_FOURCC, f.code(), 0, 0, 0, 0, 0],
    }
}

/// A complete `.dds` file for a texture with its pixels in the resource.
pub fn write(t: &Texture<'_>) -> Vec<u8> {
    let data = t.data();
    let f = t.format();
    let mut out = Vec::with_capacity(148 + data.len());
    let put = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    let (pitch, len0) = f.mip_size(t.width(), t.height());
    let levels = t.levels();
    let depth = t.depth();
    let mut flags = DDSD_CAPS | DDSD_HEIGHT | DDSD_WIDTH | DDSD_PIXELFORMAT;
    flags |= if f.block_bytes().is_some() { DDSD_LINEARSIZE } else { DDSD_PITCH };
    if levels > 1 {
        flags |= DDSD_MIPMAPCOUNT;
    }
    if depth > 1 {
        flags |= DDSD_DEPTH;
    }
    put(&mut out, MAGIC);
    put(&mut out, 124);
    put(&mut out, flags);
    put(&mut out, t.height());
    put(&mut out, t.width());
    put(&mut out, if f.block_bytes().is_some() { len0 } else { pitch } as u32);
    put(&mut out, if depth > 1 { depth } else { 0 });
    put(&mut out, levels);
    out.extend_from_slice(&[0u8; 44]);
    put(&mut out, 32);
    for v in pixel_format(f) {
        put(&mut out, v);
    }
    let mut caps = DDSCAPS_TEXTURE;
    if levels > 1 {
        caps |= DDSCAPS_COMPLEX | DDSCAPS_MIPMAP;
    }
    put(&mut out, caps);
    out.extend_from_slice(&[0u8; 16]);
    if f == Format::Bc7 {
        put(&mut out, f.dxgi());
        put(&mut out, 3); // TEXTURE2D
        put(&mut out, 0);
        put(&mut out, 1);
        put(&mut out, 0);
    }
    out.extend_from_slice(data);
    out
}

/// What a `.dds` file holds, for building a replacement texture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image<'a> {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub levels: u32,
    pub format: Format,
    pub data: &'a [u8],
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ReadError {
    #[error("not a DDS file")]
    NotDds,
    #[error("unsupported DDS pixel format")]
    Unsupported,
}

pub fn read(file: &[u8]) -> Result<Image<'_>, ReadError> {
    let u = |at: usize| -> u32 {
        file.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    if file.len() < 128 || u(0) != MAGIC || u(4) != 124 {
        return Err(ReadError::NotDds);
    }
    let (height, width, depth, levels) = (u(12), u(16), u(24).max(1), u(28).max(1));
    let (pf_flags, fourcc, bits) = (u(80), u(84), u(88));
    let masks = [u(92), u(96), u(100), u(104)];
    let mut start = 128;
    let format = if pf_flags & DDPF_FOURCC != 0 {
        if fourcc == DX10 {
            start = 148;
            match u(128) {
                87 => Format::A8R8G8B8,
                88 => Format::X8R8G8B8,
                86 => Format::A1R5G5B5,
                65 => Format::A8,
                28 => Format::A8B8G8R8,
                61 => Format::L8,
                70..=72 => Format::Dxt1,
                73..=75 => Format::Dxt3,
                76..=78 => Format::Dxt5,
                79 | 80 => Format::Ati1,
                82 | 83 => Format::Ati2,
                97..=99 => Format::Bc7,
                _ => return Err(ReadError::Unsupported),
            }
        } else {
            match Format::from_code(fourcc) {
                Format::Unknown(0x3255_5342) => Format::Ati1, // "BC4U"
                Format::Unknown(0x3555_4342) => Format::Ati2, // "BC5U"
                Format::Unknown(_) => return Err(ReadError::Unsupported),
                f => f,
            }
        }
    } else {
        match (bits, masks) {
            (32, [0xFF0000, 0xFF00, 0xFF, 0xFF000000]) => Format::A8R8G8B8,
            (32, [0xFF0000, 0xFF00, 0xFF, 0]) => Format::X8R8G8B8,
            (32, [0xFF, 0xFF00, 0xFF0000, _]) => Format::A8B8G8R8,
            (16, [0x7C00, 0x3E0, 0x1F, _]) => Format::A1R5G5B5,
            (8, _) if pf_flags & DDPF_ALPHA != 0 => Format::A8,
            (8, _) if pf_flags & DDPF_LUMINANCE != 0 => Format::L8,
            _ => return Err(ReadError::Unsupported),
        }
    };
    Ok(Image { width, height, depth, levels, format, data: &file[start.min(file.len())..] })
}
