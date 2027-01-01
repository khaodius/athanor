//! Texture pixels to RGBA8 for the texture viewer: the block formats BC1 to BC5 and the plain
//! formats the legacy game stores. BC7 is not decoded here, as in CodeWalker; such textures can
//! still be saved as DDS.

use athanor_formats::texture::Format;

/// Whether [`decode`] can turn this format into pixels.
pub fn can_decode(f: Format) -> bool {
    !matches!(f, Format::Bc7 | Format::Unknown(_))
}

/// One mip of `w` x `h` in format `f` as RGBA8, row by row. `None` for a format that is not
/// decoded or data shorter than the mip.
pub fn decode(f: Format, w: u32, h: u32, data: &[u8]) -> Option<Vec<u8>> {
    let (w, h) = (w.max(1) as usize, h.max(1) as usize);
    let (pitch, len) = f.mip_size(w as u32, h as u32);
    if data.len() < len || !can_decode(f) {
        return None;
    }
    let mut out = vec![0u8; w * h * 4];
    if let Some(block) = f.block_bytes() {
        let bw = w.div_ceil(4);
        let mut px = [[0u8; 4]; 16];
        for by in 0..h.div_ceil(4) {
            for bx in 0..bw {
                let at = (by * bw + bx) * block;
                let b = &data[at..at + block];
                match f {
                    Format::Dxt1 => bc1(b, &mut px, true),
                    Format::Dxt3 => {
                        bc1(&b[8..], &mut px, false);
                        for (i, p) in px.iter_mut().enumerate() {
                            let nib = (b[i / 2] >> ((i % 2) * 4)) & 15;
                            p[3] = nib * 17;
                        }
                    }
                    Format::Dxt5 => {
                        bc1(&b[8..], &mut px, false);
                        let a = alpha_block(&b[..8]);
                        for (p, a) in px.iter_mut().zip(a) {
                            p[3] = a;
                        }
                    }
                    Format::Ati1 => {
                        for (p, r) in px.iter_mut().zip(alpha_block(b)) {
                            *p = [r, r, r, 255];
                        }
                    }
                    Format::Ati2 => {
                        let (r, g) = (alpha_block(&b[..8]), alpha_block(&b[8..]));
                        for i in 0..16 {
                            px[i] = [r[i], g[i], 0, 255];
                        }
                    }
                    _ => return None,
                }
                for (i, p) in px.iter().enumerate() {
                    let (x, y) = (bx * 4 + i % 4, by * 4 + i / 4);
                    if x < w && y < h {
                        let o = (y * w + x) * 4;
                        out[o..o + 4].copy_from_slice(p);
                    }
                }
            }
        }
        return Some(out);
    }
    for y in 0..h {
        let row = &data[y * pitch..];
        let dst = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let p: [u8; 4] = match f {
                Format::A8R8G8B8 => {
                    let s = &row[x * 4..x * 4 + 4];
                    [s[2], s[1], s[0], s[3]]
                }
                Format::X8R8G8B8 => {
                    let s = &row[x * 4..x * 4 + 4];
                    [s[2], s[1], s[0], 255]
                }
                Format::A8B8G8R8 => {
                    let s = &row[x * 4..x * 4 + 4];
                    [s[0], s[1], s[2], s[3]]
                }
                Format::A1R5G5B5 => {
                    let v = u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]);
                    let c = |s: u16| (((v >> s) & 31) as u8) << 3 | (((v >> s) & 31) as u8) >> 2;
                    [c(10), c(5), c(0), if v & 0x8000 != 0 { 255 } else { 0 }]
                }
                Format::A8 => [255, 255, 255, row[x]],
                Format::L8 => [row[x], row[x], row[x], 255],
                _ => return None,
            };
            dst[x * 4..x * 4 + 4].copy_from_slice(&p);
        }
    }
    Some(out)
}

/// Expands RGB565 to 8 bits a channel.
fn rgb565(c: u16) -> [u8; 3] {
    let (r, g, b) = ((c >> 11) & 31, (c >> 5) & 63, c & 31);
    [((r << 3) | (r >> 2)) as u8, ((g << 2) | (g >> 4)) as u8, ((b << 3) | (b >> 2)) as u8]
}

/// A BC1 colour block. `punch` allows the three-colour mode with transparent black, which only
/// BC1 itself has; BC2 and BC3 always interpolate four colours.
fn bc1(b: &[u8], px: &mut [[u8; 4]; 16], punch: bool) {
    let (c0, c1) = (u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]]));
    let (e0, e1) = (rgb565(c0), rgb565(c1));
    let mix = |a: u8, b: u8, wa: u16, wb: u16| ((a as u16 * wa + b as u16 * wb) / (wa + wb)) as u8;
    let mut pal = [[0u8; 4]; 4];
    pal[0] = [e0[0], e0[1], e0[2], 255];
    pal[1] = [e1[0], e1[1], e1[2], 255];
    if c0 > c1 || !punch {
        for i in 0..3 {
            pal[2][i] = mix(e0[i], e1[i], 2, 1);
            pal[3][i] = mix(e0[i], e1[i], 1, 2);
        }
        pal[2][3] = 255;
        pal[3][3] = 255;
    } else {
        for i in 0..3 {
            pal[2][i] = mix(e0[i], e1[i], 1, 1);
        }
        pal[2][3] = 255;
        pal[3] = [0, 0, 0, 0];
    }
    let idx = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    for (i, p) in px.iter_mut().enumerate() {
        *p = pal[((idx >> (i * 2)) & 3) as usize];
    }
}

/// A BC3 alpha / BC4 block: two endpoints and sixteen 3-bit indices.
fn alpha_block(b: &[u8]) -> [u8; 16] {
    let (a0, a1) = (b[0] as u32, b[1] as u32);
    let mut pal = [0u8; 8];
    pal[0] = a0 as u8;
    pal[1] = a1 as u8;
    if a0 > a1 {
        for i in 1..7 {
            pal[i + 1] = (((7 - i) as u32 * a0 + i as u32 * a1) / 7) as u8;
        }
    } else {
        for i in 1..5 {
            pal[i + 1] = (((5 - i) as u32 * a0 + i as u32 * a1) / 5) as u8;
        }
        pal[6] = 0;
        pal[7] = 255;
    }
    let mut bits = 0u64;
    for (i, &v) in b[2..8].iter().enumerate() {
        bits |= (v as u64) << (i * 8);
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = pal[((bits >> (i * 3)) & 7) as usize];
    }
    out
}

/// A 32-bit top-down BMP of RGBA pixels, with an alpha mask, for handing pixels to the UI's
/// image loader.
pub fn bmp(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    const HEAD: usize = 14 + 108;
    let size = HEAD + rgba.len();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(HEAD as u32).to_le_bytes());
    // BITMAPV4HEADER
    out.extend_from_slice(&108u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(-(h as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
    out.extend_from_slice(&(rgba.len() as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for m in [0x0000_00FFu32, 0x0000_FF00, 0x00FF_0000, 0xFF00_0000] {
        out.extend_from_slice(&m.to_le_bytes());
    }
    out.extend_from_slice(b"BGRs"); // LCS_sRGB, stored little-endian
    out.extend_from_slice(&[0u8; 36 + 12]);
    out.extend_from_slice(rgba);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bc1_solid_and_punch_through() {
        // c0 = pure red, c1 = pure blue, all indices 0 -> red.
        let red = [0x00, 0xF8, 0x1F, 0x00, 0, 0, 0, 0];
        let px = decode(Format::Dxt1, 4, 4, &red).unwrap();
        assert_eq!(&px[..4], &[255, 0, 0, 255]);
        // c0 < c1 and index 3: transparent black.
        let clear = [0x1F, 0x00, 0x00, 0xF8, 0xFF, 0xFF, 0xFF, 0xFF];
        let px = decode(Format::Dxt1, 4, 4, &clear).unwrap();
        assert_eq!(&px[..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn bc3_alpha_and_partial_blocks() {
        let mut b = [0u8; 16];
        b[0] = 200;
        b[1] = 100; // index 0 everywhere -> 200
        b[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let px = decode(Format::Dxt5, 2, 2, &b).unwrap();
        assert_eq!(px.len(), 2 * 2 * 4);
        assert_eq!(&px[..4], &[255, 255, 255, 200]);
    }

    #[test]
    fn alpha_six_value_mode() {
        let mut b = [0u8; 8];
        b[0] = 10;
        b[1] = 20;
        // pixel 0 index 6 -> 0, pixel 1 index 7 -> 255.
        b[2] = 0b0011_1110;
        let a = alpha_block(&b);
        assert_eq!((a[0], a[1]), (0, 255));
    }

    #[test]
    fn plain_formats() {
        let bgra = [1u8, 2, 3, 4];
        assert_eq!(decode(Format::A8R8G8B8, 1, 1, &bgra).unwrap(), vec![3, 2, 1, 4]);
        assert_eq!(decode(Format::L8, 1, 1, &[9]).unwrap(), vec![9, 9, 9, 255]);
        assert_eq!(decode(Format::A1R5G5B5, 1, 1, &[0x00, 0xFC]).unwrap(), vec![255, 0, 0, 255]);
        assert!(decode(Format::Bc7, 4, 4, &[0; 16]).is_none());
        assert!(decode(Format::Dxt1, 8, 8, &[0; 8]).is_none());
    }

    #[test]
    fn bmp_header() {
        let b = bmp(2, 1, &[0; 8]);
        assert_eq!(&b[..2], b"BM");
        assert_eq!(b.len(), 122 + 8);
        assert_eq!(u32::from_le_bytes(b[10..14].try_into().unwrap()), 122);
    }
}
