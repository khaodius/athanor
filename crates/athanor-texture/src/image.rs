//! DDS and PNG files to and from [`Tex`], for importing replacements and exporting textures.
//! DDS keeps the encoded pixels as they are; PNG is decoded and encoded to the format asked for.

use std::io::Cursor;

use athanor_formats::dds;
use athanor_formats::texture::Format;

use crate::{Error, Quality, Tex};

const DDSD_CAPS: u32 = 0x1;
const DDSD_HEIGHT: u32 = 0x2;
const DDSD_WIDTH: u32 = 0x4;
const DDSD_PITCH: u32 = 0x8;
const DDSD_PIXELFORMAT: u32 = 0x1000;
const DDSD_MIPMAPCOUNT: u32 = 0x2_0000;
const DDSD_LINEARSIZE: u32 = 0x8_0000;
const DDPF_ALPHAPIXELS: u32 = 0x1;
const DDPF_ALPHA: u32 = 0x2;
const DDPF_FOURCC: u32 = 0x4;
const DDPF_RGB: u32 = 0x40;
const DDPF_LUMINANCE: u32 = 0x2_0000;
const DX10: u32 = 0x3031_5844;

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

/// A `.dds` file of the texture with its mip chain, as CodeWalker's `DDSIO.GetDDSFile` writes.
pub fn to_dds(t: &Tex) -> Vec<u8> {
    let f = t.format;
    let len = t.data_len().min(t.data.len());
    let mut out = Vec::with_capacity(148 + len);
    let put = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    let (pitch, len0) = f.mip_size(t.width, t.height);
    let mut flags = DDSD_CAPS | DDSD_HEIGHT | DDSD_WIDTH | DDSD_PIXELFORMAT;
    flags |= if f.block_bytes().is_some() { DDSD_LINEARSIZE } else { DDSD_PITCH };
    if t.levels > 1 {
        flags |= DDSD_MIPMAPCOUNT;
    }
    put(&mut out, 0x2053_4444);
    put(&mut out, 124);
    put(&mut out, flags);
    put(&mut out, t.height);
    put(&mut out, t.width);
    put(&mut out, if f.block_bytes().is_some() { len0 } else { pitch } as u32);
    put(&mut out, 0);
    put(&mut out, t.levels);
    out.extend_from_slice(&[0u8; 44]);
    put(&mut out, 32);
    for v in pixel_format(f) {
        put(&mut out, v);
    }
    put(&mut out, if t.levels > 1 { 0x40_1008 } else { 0x1000 });
    out.extend_from_slice(&[0u8; 16]);
    if f == Format::Bc7 {
        for v in [f.dxgi(), 3, 0, 1, 0] {
            put(&mut out, v);
        }
    }
    out.extend_from_slice(&t.data[..len]);
    out
}

/// A texture from a `.dds` file, its encoded pixels kept as they are.
pub fn from_dds(name: &str, file: &[u8]) -> Result<Tex, Error> {
    let img = dds::read(file).map_err(|e| Error::Image(e.to_string()))?;
    let mut t = Tex {
        name: name.to_string(),
        raw_name: None,
        hash: None,
        width: img.width,
        height: img.height,
        depth: 1,
        levels: img.levels.max(1),
        format: img.format,
        usage: 0,
        flags: 0,
        unk32: 0,
        vft: 0,
        src_stride: None,
        data: Vec::new(),
    };
    if img.depth > 1 {
        return Err(Error::Unsupported("volume DDS files are not supported".into()));
    }
    // Some tools write fewer bytes for the 1x1 and 2x2 tails; keep the levels that are whole.
    while t.levels > 1 && t.data_len() > img.data.len() {
        t.levels -= 1;
    }
    let len = t.data_len();
    if img.data.len() < len {
        return Err(Error::Truncated);
    }
    t.data = img.data[..len].to_vec();
    Ok(t)
}

/// An image file's pixels as RGBA8: PNG, or a DDS decoded from its top mip.
pub fn read_rgba(file: &[u8]) -> Result<(u32, u32, Vec<u8>), Error> {
    if file.starts_with(b"DDS ") {
        return from_dds("", file)?.rgba(0);
    }
    let mut d = png::Decoder::new(Cursor::new(file));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info().map_err(|e| Error::Image(e.to_string()))?;
    let mut buf = vec![0u8; r.output_buffer_size().ok_or(Error::Image("image too large".into()))?];
    let info = r.next_frame(&mut buf).map_err(|e| Error::Image(e.to_string()))?;
    let (w, h) = (info.width, info.height);
    let n = (w * h) as usize;
    let px = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => px.to_vec(),
        png::ColorType::Rgb => {
            px.as_chunks::<3>().0.iter().take(n).flat_map(|p| [p[0], p[1], p[2], 255]).collect()
        }
        png::ColorType::GrayscaleAlpha => {
            px.as_chunks::<2>().0.iter().take(n).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
        }
        png::ColorType::Grayscale => px.iter().take(n).flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err(Error::Image("palette PNG was not expanded".into())),
    };
    Ok((w, h, rgba))
}

/// A PNG file of RGBA8 pixels.
pub fn png_bytes(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.set_compression(png::Compression::Fast);
        let mut wr = e.write_header().map_err(|e| Error::Image(e.to_string()))?;
        wr.write_image_data(&rgba[..(w * h * 4) as usize])
            .map_err(|e| Error::Image(e.to_string()))?;
    }
    Ok(out)
}

/// A mip of a texture as a PNG file.
pub fn to_png(t: &Tex, level: u32) -> Result<Vec<u8>, Error> {
    let (w, h, px) = t.rgba(level)?;
    png_bytes(w, h, &px)
}

/// A texture from an image file: a DDS is taken as it is unless `format` asks for another;
/// anything else is decoded and encoded to `format` (or the best compressed format for it) with a
/// full mip chain.
pub fn import(name: &str, file: &[u8], format: Option<Format>, q: Quality) -> Result<Tex, Error> {
    if file.starts_with(b"DDS ") {
        let mut t = from_dds(name, file)?;
        if let Some(f) = format {
            t.convert_q(f, q)?;
        }
        return Ok(t);
    }
    let (w, h, px) = read_rgba(file)?;
    let f = format.unwrap_or(if crate::codec::has_soft_alpha(&px) {
        Format::Dxt5
    } else {
        Format::Dxt1
    });
    Tex::from_rgba(name, w, h, &px, f, true, q)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::sample;

    #[test]
    fn dds_and_png_round_trip() {
        for f in [Format::Dxt5, Format::Bc7, Format::A8R8G8B8] {
            let t = sample("x", 64, 16, f);
            let back = from_dds("x", &to_dds(&t)).unwrap();
            assert_eq!(back, t);
        }
        let t = sample("x", 20, 12, Format::A8B8G8R8);
        let png = to_png(&t, 0).unwrap();
        let (w, h, px) = read_rgba(&png).unwrap();
        assert_eq!((w, h), (20, 12));
        assert_eq!(px, t.rgba(0).unwrap().2);
        let imported = import("y", &png, None, Quality::Fast).unwrap();
        assert_eq!(imported.format, Format::Dxt1);
    }
}
