//! Pixels to and from every legacy texture format, as tightly packed RGBA8.
//!
//! Block formats decode one row of 4x4 blocks per task across all cores. Encoding goes through
//! Intel's ISPC texture compressor (SSE2 to AVX-512 kernels picked at run time), which compresses
//! BC1, BC3, BC4, BC5 and BC7 at well above the speed of a scalar encoder. Its kernels work on
//! whole blocks, so an image whose sides are not multiples of four is padded by repeating its
//! last row and column, which keeps the edge blocks' endpoints from being dragged toward black.

use athanor_formats::texture::Format;
use rayon::prelude::*;

use crate::Error;

/// How hard the encoder tries. Fast is several times quicker on BC7 with a small loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    Fast,
    #[default]
    Normal,
    Best,
}

/// Formats this crate reads and writes.
pub const FORMATS: [Format; 12] = [
    Format::Dxt1,
    Format::Dxt3,
    Format::Dxt5,
    Format::Ati1,
    Format::Ati2,
    Format::Bc7,
    Format::A8R8G8B8,
    Format::X8R8G8B8,
    Format::A8B8G8R8,
    Format::A1R5G5B5,
    Format::A8,
    Format::L8,
];

/// A format by its CodeWalker name (`D3DFMT_DXT5`) or short name (`DXT5`, `BC3`, `BC7`, ...).
pub fn format_by_name(s: &str) -> Option<Format> {
    let u = s.trim().to_ascii_uppercase();
    let u = u.strip_prefix("D3DFMT_").unwrap_or(&u);
    Some(match u {
        "DXT1" | "BC1" => Format::Dxt1,
        "DXT3" | "BC2" => Format::Dxt3,
        "DXT5" | "BC3" => Format::Dxt5,
        "ATI1" | "BC4" => Format::Ati1,
        "ATI2" | "BC5" => Format::Ati2,
        "BC7" => Format::Bc7,
        "A8R8G8B8" | "BGRA" | "BGRA8" => Format::A8R8G8B8,
        "X8R8G8B8" => Format::X8R8G8B8,
        "A8B8G8R8" | "RGBA" | "RGBA8" => Format::A8B8G8R8,
        "A1R5G5B5" => Format::A1R5G5B5,
        "A8" => Format::A8,
        "L8" => Format::L8,
        _ => return None,
    })
}

/// The name CodeWalker's XML uses for a format.
pub fn cw_format_name(f: Format) -> String {
    match f {
        Format::Unknown(c) => format!("{c}"),
        f => format!("D3DFMT_{}", f.name()),
    }
}

/// One mip as RGBA8, `w * h * 4` bytes. ATI1 decodes to grey, ATI2 to red and green.
pub fn decode(f: Format, w: u32, h: u32, data: &[u8]) -> Result<Vec<u8>, Error> {
    let (w, h) = (w.max(1) as usize, h.max(1) as usize);
    let (_, need) = f.mip_size(w as u32, h as u32);
    if data.len() < need {
        return Err(Error::Truncated);
    }
    let mut out = vec![0u8; w * h * 4];
    if let Some(bb) = f.block_bytes() {
        let bw = w.div_ceil(4);
        let row_bytes = bw * bb;
        out.par_chunks_mut(w * 4 * 4).enumerate().for_each(|(by, dst)| {
            let src = &data[by * row_bytes..(by + 1) * row_bytes];
            let rows = dst.len() / (w * 4);
            let mut px = [0u8; 64];
            for bx in 0..bw {
                let blk = &src[bx * bb..bx * bb + bb];
                block(f, blk, &mut px);
                let cols = (w - bx * 4).min(4);
                for y in 0..rows {
                    let d = &mut dst[y * w * 4 + bx * 16..y * w * 4 + bx * 16 + cols * 4];
                    d.copy_from_slice(&px[y * 16..y * 16 + cols * 4]);
                }
            }
        });
        return Ok(out);
    }
    let n = w * h;
    match f {
        Format::A8R8G8B8 | Format::X8R8G8B8 => {
            out.par_chunks_mut(4).zip(data[..n * 4].par_chunks(4)).for_each(|(d, s)| {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = if f == Format::X8R8G8B8 { 255 } else { s[3] };
            });
        }
        Format::A8B8G8R8 => out.copy_from_slice(&data[..n * 4]),
        Format::A1R5G5B5 => {
            for (d, s) in
                out.as_chunks_mut::<4>().0.iter_mut().zip(data[..n * 2].as_chunks::<2>().0.iter())
            {
                let c = u16::from_le_bytes([s[0], s[1]]);
                let x5 = |v: u16| ((v & 31) as u32 * 255 / 31) as u8;
                d.copy_from_slice(&[
                    x5(c >> 10),
                    x5(c >> 5),
                    x5(c),
                    if c >> 15 != 0 { 255 } else { 0 },
                ]);
            }
        }
        Format::A8 => {
            for (d, &a) in out.as_chunks_mut::<4>().0.iter_mut().zip(&data[..n]) {
                d.copy_from_slice(&[255, 255, 255, a]);
            }
        }
        Format::L8 => {
            for (d, &l) in out.as_chunks_mut::<4>().0.iter_mut().zip(&data[..n]) {
                d.copy_from_slice(&[l, l, l, 255]);
            }
        }
        _ => return Err(Error::Format(f)),
    }
    Ok(out)
}

/// One 4x4 block to 16 RGBA pixels.
fn block(f: Format, b: &[u8], px: &mut [u8; 64]) {
    match f {
        Format::Dxt1 => bcdec_rs::bc1(b, px, 16),
        Format::Dxt3 => bcdec_rs::bc2(b, px, 16),
        Format::Dxt5 => bcdec_rs::bc3(b, px, 16),
        Format::Bc7 => bcdec_rs::bc7(b, px, 16),
        Format::Ati1 => {
            let mut r = [0u8; 16];
            bcdec_rs::bc4(b, &mut r, 4, false);
            for i in 0..16 {
                px[i * 4..i * 4 + 4].copy_from_slice(&[r[i], r[i], r[i], 255]);
            }
        }
        Format::Ati2 => {
            let mut rg = [0u8; 32];
            bcdec_rs::bc5(b, &mut rg, 8, false);
            for i in 0..16 {
                px[i * 4..i * 4 + 4].copy_from_slice(&[rg[i * 2], rg[i * 2 + 1], 0, 255]);
            }
        }
        _ => px.fill(0),
    }
}

/// Copies an image into one whose sides are multiples of four, repeating the edges.
fn pad4(rgba: &[u8], w: usize, h: usize) -> (std::borrow::Cow<'_, [u8]>, usize, usize) {
    let (pw, ph) = (w.div_ceil(4) * 4, h.div_ceil(4) * 4);
    if pw == w && ph == h {
        return (std::borrow::Cow::Borrowed(rgba), w, h);
    }
    let mut v = vec![0u8; pw * ph * 4];
    for y in 0..ph {
        let sy = y.min(h - 1);
        let row = &rgba[sy * w * 4..sy * w * 4 + w * 4];
        let d = &mut v[y * pw * 4..(y + 1) * pw * 4];
        d[..w * 4].copy_from_slice(row);
        let last = [row[w * 4 - 4], row[w * 4 - 3], row[w * 4 - 2], row[w * 4 - 1]];
        for x in w..pw {
            d[x * 4..x * 4 + 4].copy_from_slice(&last);
        }
    }
    (std::borrow::Cow::Owned(v), pw, ph)
}

/// Whether any pixel is not fully opaque.
pub fn has_alpha(rgba: &[u8]) -> bool {
    rgba.par_chunks(4096).any(|c| c.as_chunks::<4>().0.iter().any(|p| p[3] != 255))
}

/// Whether any pixel is neither fully opaque nor fully clear, which BC1's one-bit alpha loses.
pub fn has_soft_alpha(rgba: &[u8]) -> bool {
    rgba.par_chunks(4096).any(|c| c.as_chunks::<4>().0.iter().any(|p| p[3] != 255 && p[3] != 0))
}

/// One mip from RGBA8 to `f`.
pub fn encode(rgba: &[u8], w: u32, h: u32, f: Format, q: Quality) -> Result<Vec<u8>, Error> {
    let (w, h) = (w.max(1) as usize, h.max(1) as usize);
    if rgba.len() < w * h * 4 {
        return Err(Error::Truncated);
    }
    let rgba = &rgba[..w * h * 4];
    if f.block_bytes().is_some() {
        let (src, pw, ph) = pad4(rgba, w, h);
        return encode_blocks(&src, pw, ph, f, q);
    }
    let n = w * h;
    Ok(match f {
        Format::A8R8G8B8 | Format::X8R8G8B8 => {
            let mut out = vec![0u8; n * 4];
            out.par_chunks_mut(4).zip(rgba.par_chunks(4)).for_each(|(d, s)| {
                d.copy_from_slice(&[
                    s[2],
                    s[1],
                    s[0],
                    if f == Format::X8R8G8B8 { 255 } else { s[3] },
                ]);
            });
            out
        }
        Format::A8B8G8R8 => rgba.to_vec(),
        Format::A1R5G5B5 => {
            let mut out = Vec::with_capacity(n * 2);
            for p in rgba.as_chunks::<4>().0 {
                let t = |v: u8| (v as u16 * 31 + 127) / 255;
                let c = (t(p[0]) << 10) | (t(p[1]) << 5) | t(p[2]) | (((p[3] >= 128) as u16) << 15);
                out.extend_from_slice(&c.to_le_bytes());
            }
            out
        }
        Format::A8 => rgba.as_chunks::<4>().0.iter().map(|p| p[3]).collect(),
        Format::L8 => rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29 + 128) >> 8) as u8)
            .collect(),
        f => return Err(Error::Format(f)),
    })
}

/// Rows of blocks this many deep make one encoding task, enough to keep every core busy on a
/// 1024 texture while each task stays big enough to amortise the kernel call.
const BAND: usize = 16;

fn encode_blocks(rgba: &[u8], w: usize, h: usize, f: Format, q: Quality) -> Result<Vec<u8>, Error> {
    use intel_tex_2 as it;
    let bb = f.block_bytes().ok_or(Error::Format(f))?;
    let (bw, bh) = (w / 4, h / 4);
    let mut out = vec![0u8; bw * bh * bb];
    let band_px = BAND * 4;
    let alpha = matches!(f, Format::Bc7) && has_alpha(rgba);
    let bc7 = match (q, alpha) {
        (Quality::Fast, false) => it::bc7::opaque_very_fast_settings(),
        (Quality::Fast, true) => it::bc7::alpha_very_fast_settings(),
        (Quality::Normal, false) => it::bc7::opaque_fast_settings(),
        (Quality::Normal, true) => it::bc7::alpha_fast_settings(),
        (Quality::Best, false) => it::bc7::opaque_slow_settings(),
        (Quality::Best, true) => it::bc7::alpha_slow_settings(),
    };
    out.par_chunks_mut(bw * bb * BAND).enumerate().try_for_each(|(i, dst)| {
        let y0 = i * band_px;
        let rows = (h - y0).min(band_px);
        let src = &rgba[y0 * w * 4..(y0 + rows) * w * 4];
        let s = it::RgbaSurface {
            data: src,
            width: w as u32,
            height: rows as u32,
            stride: w as u32 * 4,
        };
        match f {
            Format::Dxt1 => it::bc1::compress_blocks_into(&s, dst),
            Format::Dxt5 => it::bc3::compress_blocks_into(&s, dst),
            Format::Bc7 => it::bc7::compress_blocks_into(&bc7, &s, dst),
            Format::Dxt3 => dxt3_band(src, w, rows, dst),
            Format::Ati1 => {
                let r: Vec<u8> = src.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
                let s = it::RSurface {
                    data: &r,
                    width: w as u32,
                    height: rows as u32,
                    stride: w as u32,
                };
                it::bc4::compress_blocks_into(&s, dst);
            }
            Format::Ati2 => {
                let rg: Vec<u8> =
                    src.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1]]).collect();
                let s = it::RgSurface {
                    data: &rg,
                    width: w as u32,
                    height: rows as u32,
                    stride: w as u32 * 2,
                };
                it::bc5::compress_blocks_into(&s, dst);
            }
            f => return Err(Error::Format(f)),
        }
        Ok(())
    })?;
    Ok(out)
}

/// DXT3: BC1's colour block with four bits of explicit alpha per pixel. The kernels have no
/// BC2, so the colour comes from BC1 forced into its four-colour mode by making alpha opaque.
fn dxt3_band(src: &[u8], w: usize, rows: usize, dst: &mut [u8]) {
    use intel_tex_2 as it;
    let opaque: Vec<u8> =
        src.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
    let bw = w / 4;
    let mut colour = vec![0u8; bw * (rows / 4) * 8];
    let s = it::RgbaSurface {
        data: &opaque,
        width: w as u32,
        height: rows as u32,
        stride: w as u32 * 4,
    };
    it::bc1::compress_blocks_into(&s, &mut colour);
    for by in 0..rows / 4 {
        for bx in 0..bw {
            let o = (by * bw + bx) * 16;
            let mut a = [0u8; 8];
            for y in 0..4 {
                for x in 0..4 {
                    let v = src[((by * 4 + y) * w + bx * 4 + x) * 4 + 3];
                    let n = ((v as u16 * 15 + 127) / 255) as u8;
                    let i = y * 4 + x;
                    a[i / 2] |= n << ((i & 1) * 4);
                }
            }
            dst[o..o + 8].copy_from_slice(&a);
            let c = &colour[(by * bw + bx) * 8..(by * bw + bx) * 8 + 8];
            dst[o + 8..o + 16].copy_from_slice(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: usize, h: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                v.extend_from_slice(&[
                    (x * 255 / w.max(2)) as u8,
                    (y * 255 / h.max(2)) as u8,
                    128,
                    255,
                ]);
            }
        }
        v
    }

    fn err(a: &[u8], b: &[u8]) -> f64 {
        let s: u64 = a.iter().zip(b).map(|(&x, &y)| (x as i64 - y as i64).unsigned_abs()).sum();
        s as f64 / a.len() as f64
    }

    #[test]
    fn round_trips_every_format() {
        let (w, h) = (37, 19);
        let img = gradient(w, h);
        for f in FORMATS {
            let enc = encode(&img, w as u32, h as u32, f, Quality::Fast).unwrap();
            assert_eq!(enc.len(), f.mip_size(w as u32, h as u32).1, "{f:?}");
            let dec = decode(f, w as u32, h as u32, &enc).unwrap();
            assert_eq!(dec.len(), w * h * 4);
            let e = match f {
                Format::Ati1 | Format::A8 | Format::L8 => continue,
                Format::Ati2 => {
                    let a: Vec<u8> = img.chunks(4).flat_map(|p| [p[0], p[1]]).collect();
                    let b: Vec<u8> = dec.chunks(4).flat_map(|p| [p[0], p[1]]).collect();
                    err(&a, &b)
                }
                _ => err(&img, &dec),
            };
            assert!(e < 6.0, "{f:?} error {e}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(format_by_name("D3DFMT_DXT5"), Some(Format::Dxt5));
        assert_eq!(format_by_name("bc7"), Some(Format::Bc7));
        assert_eq!(cw_format_name(Format::Ati2), "D3DFMT_ATI2");
    }
}
