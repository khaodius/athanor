//! An archetype's picture: its model and textures read as the world reads them, seen from the
//! front, a little above and to the side.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use athanor_world::Assets;
use athanor_world::assets::ModelData;
use athanor_world::mesh::{Blend, Mesh, Part, TexRef, Vertex, Water};
use athanor_world::texture::TextureData;

use crate::raster::{Canvas, Mode, Tex, Vert};

/// The largest texture side read; a picture shows no more.
const MAX_TEXTURE: u32 = 256;
/// Texture dictionaries kept between pictures: neighbours by name mostly share theirs.
const TXD_BYTES: usize = 96 << 20;

/// A square picture as straight-alpha RGBA8, clear where the model is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumb {
    pub size: u32,
    pub rgba: Vec<u8>,
}

type Txd = Arc<Vec<(u32, TextureData)>>;

/// Draws pictures. Shared by any number of threads.
pub struct Thumbnailer {
    assets: Assets,
    txds: Mutex<(usize, HashMap<u32, Txd>)>,
}

impl Thumbnailer {
    pub fn new(assets: &Assets) -> Self {
        let mut assets = assets.clone();
        assets.options.max_texture = MAX_TEXTURE;
        Self { assets, txds: Mutex::default() }
    }

    fn txd(&self, name: u32) -> Txd {
        let lock = || self.txds.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = lock().1.get(&name) {
            return t.clone();
        }
        let t: Txd = Arc::new(self.assets.load_txd(name));
        let bytes = t.iter().map(|(_, t)| t.byte_size()).sum::<usize>();
        let mut c = lock();
        if c.0 + bytes > TXD_BYTES {
            *c = Default::default();
        }
        if c.1.insert(name, t.clone()).is_none() {
            c.0 += bytes;
        }
        t
    }

    fn texture(&self, m: &ModelData, t: TexRef) -> Option<Tex> {
        if let Some((_, d)) = m.embedded.iter().find(|(h, _)| *h == t.hash) {
            return decode(d);
        }
        m.sd_chain.iter().chain(&m.hd_chain).find_map(|&n| {
            let d = self.txd(n);
            d.iter().find(|(h, _)| *h == t.hash).and_then(|(_, d)| decode(d))
        })
    }

    /// The picture of an archetype, `size` pixels a side. `None` when it has no model to show.
    pub fn draw(&self, archetype: u32, size: u32) -> Option<Thumb> {
        let m = self.assets.load_model(archetype, false)?;
        let mesh = m.lods.iter().flatten().next()?;
        let mut seen: HashMap<u32, Option<Tex>> = HashMap::new();
        for p in &mesh.parts {
            for t in [p.diffuse, p.tint].into_iter().flatten() {
                seen.entry(t.hash).or_insert_with(|| self.texture(&m, t));
            }
        }
        draw_mesh(mesh, &|h| seen.get(&h).and_then(Option::as_ref), size)
    }
}

/// A texture's mips as RGBA8. `None` for a format there is no decoder for.
fn decode(t: &TextureData) -> Option<Tex> {
    let mut mips = Vec::with_capacity(t.mips.len());
    for m in &t.mips {
        let (w, h) = (m.width.max(1) as usize, m.height.max(1) as usize);
        let end = m.offset + (m.row_pitch * m.rows) as usize;
        let Some(src) = t.data.get(m.offset..end) else { break };
        let mut out = vec![0u8; w * h * 4];
        let pitch = m.row_pitch as usize;
        let block = match t.dxgi {
            71 | 80 => 8,
            74 | 77 | 83 | 98 => 16,
            _ => 0,
        };
        if block > 0 {
            let mut px = [0u8; 64];
            for (by, row) in src.chunks_exact(pitch).enumerate() {
                for (bx, b) in row.chunks_exact(block).enumerate() {
                    match t.dxgi {
                        71 => bcdec_rs::bc1(b, &mut px, 16),
                        74 => bcdec_rs::bc2(b, &mut px, 16),
                        77 => bcdec_rs::bc3(b, &mut px, 16),
                        98 => bcdec_rs::bc7(b, &mut px, 16),
                        80 => {
                            let mut r = [0u8; 16];
                            bcdec_rs::bc4(b, &mut r, 4, false);
                            for (p, r) in px.as_chunks_mut::<4>().0.iter_mut().zip(r) {
                                *p = [r, r, r, 255];
                            }
                        }
                        _ => {
                            let mut rg = [0u8; 32];
                            bcdec_rs::bc5(b, &mut rg, 8, false);
                            for (p, r) in
                                px.as_chunks_mut::<4>().0.iter_mut().zip(rg.as_chunks::<2>().0)
                            {
                                *p = [r[0], r[1], 0, 255];
                            }
                        }
                    }
                    let n = 4.min(w.saturating_sub(bx * 4));
                    for y in 0..4.min(h.saturating_sub(by * 4)) {
                        let o = ((by * 4 + y) * w + bx * 4) * 4;
                        out[o..o + n * 4].copy_from_slice(&px[y * 16..y * 16 + n * 4]);
                    }
                }
            }
        } else {
            for (row, dst) in src.chunks_exact(pitch).zip(out.chunks_exact_mut(w * 4)) {
                for (x, p) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    *p = match t.dxgi {
                        87 | 88 | 28 => {
                            let s: [u8; 4] = row.get(x * 4..x * 4 + 4)?.try_into().ok()?;
                            match t.dxgi {
                                87 => [s[2], s[1], s[0], s[3]],
                                88 => [s[2], s[1], s[0], 255],
                                _ => s,
                            }
                        }
                        86 => {
                            let v = u16::from_le_bytes([*row.get(x * 2)?, *row.get(x * 2 + 1)?]);
                            let c = |s: u16| ((((v >> s) & 31) * 255 + 15) / 31) as u8;
                            [c(10), c(5), c(0), if v & 0x8000 != 0 { 255 } else { 0 }]
                        }
                        65 => [255, 255, 255, *row.get(x)?],
                        61 => {
                            let l = *row.get(x)?;
                            [l, l, l, 255]
                        }
                        _ => return None,
                    };
                }
            }
        }
        mips.push((w as u32, h as u32, out));
    }
    (!mips.is_empty()).then_some(Tex { mips })
}

fn snorm(v: u32) -> [f32; 3] {
    std::array::from_fn(|i| ((v >> (i * 8)) as u8 as i8) as f32 / 127.)
}

fn unorm(v: u32, i: u32) -> f32 {
    ((v >> (i * 8)) & 255) as f32 / 255.
}

fn half(h: u32) -> f32 {
    let (s, e, m) = ((h >> 15) & 1, (h >> 10) & 31, (h & 0x3FF) as f32);
    let v = match e {
        0 => m * (-24f32).exp2(),
        31 => 0.,
        _ => (1. + m / 1024.) * (e as f32 - 15.).exp2(),
    };
    if s != 0 { -v } else { v }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn unit(v: [f32; 3]) -> [f32; 3] {
    let l = dot(v, v).sqrt();
    if l > 1e-6 { v.map(|x| x / l) } else { [0., 0., 1.] }
}

/// From the model toward the eye: most props face south.
const EYE: [f32; 3] = [0.5, -0.85, 0.45];
const KEY: [f32; 3] = [-0.35, -0.75, 0.85];
const FILL: [f32; 3] = [0.9, 0.1, 0.25];
/// The share of the picture the model fills.
const FILLED: f32 = 0.92;

/// Draws a mesh; `tex` gives a texture by name hash.
pub fn draw_mesh<'t>(
    mesh: &Mesh,
    tex: &dyn Fn(u32) -> Option<&'t Tex>,
    size: u32,
) -> Option<Thumb> {
    let eye = unit(EYE);
    let right = unit([-eye[1], eye[0], 0.]);
    let up = [
        eye[1] * right[2] - eye[2] * right[1],
        eye[2] * right[0] - eye[0] * right[2],
        eye[0] * right[1] - eye[1] * right[0],
    ];
    let (key, fill) = (unit(KEY), unit(FILL));
    // Cables are lines, and decals of light and bumps alone have no colour of their own.
    let shown: Vec<&Part> = mesh.parts.iter().filter(|p| !p.cable && p.decal != 5).collect();
    let indices = |p: &Part| {
        let a = p.first_index as usize;
        mesh.indices.get(a..a + p.index_count as usize).unwrap_or(&[])
    };
    // A camera-facing card's corners are offsets from its base point.
    let place = |p: &Part, v: &Vertex| {
        let mut q = v.position;
        if p.billboard {
            let (x, y) = (half(v.uv1 & 0xFFFF), half(v.uv1 >> 16));
            for i in 0..3 {
                q[i] += right[i] * x + up[i] * y;
            }
        }
        [dot(q, right), -dot(q, up), -dot(q, eye)]
    };
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in &shown {
        for &i in indices(p) {
            let Some(v) = mesh.vertices.get(p.base_vertex as usize + i as usize) else { continue };
            let q = place(p, v);
            for k in 0..3 {
                lo[k] = lo[k].min(q[k]);
                hi[k] = hi[k].max(q[k]);
            }
        }
    }
    let extent = (hi[0] - lo[0]).max(hi[1] - lo[1]);
    if !(extent.is_finite() && extent > 0.) {
        return None;
    }
    let n = size.max(1) as usize * 2;
    let scale = n as f32 * FILLED / extent;
    let mid = [(lo[0] + hi[0]) / 2., (lo[1] + hi[1]) / 2.];
    let bias = (hi[2] - lo[2]).max(extent) * 0.002;
    let mut canvas = Canvas::new(n);
    // Solid surfaces first, then what is blended over them.
    for blended in [false, true] {
        for p in shown.iter().filter(|p| (p.blend == Blend::Alpha) == blended) {
            let t = p.diffuse.and_then(|t| tex(t.hash));
            // A texture that is in no dictionary: a plain grey.
            let base = if p.water == Water::Surface {
                [0.12, 0.32, 0.42]
            } else if p.diffuse.is_some() && t.is_none() {
                [0.6; 3]
            } else {
                [1.; 3]
            };
            let palette = (p.tint_mode != 0).then(|| p.tint.and_then(|t| tex(t.hash))).flatten();
            let mode = match (blended, p.decal) {
                (true, 2) => Mode::Dirt(p.detail_settings),
                (true, _) => Mode::Blend,
                (false, _) if p.terrain != Default::default() => Mode::Opaque,
                (false, _) => Mode::Solid,
            };
            let vert = |i: u16| -> Option<Vert> {
                let v = mesh.vertices.get(p.base_vertex as usize + i as usize)?;
                let q = place(p, v);
                let mut nrm = unit(snorm(v.normal));
                if dot(nrm, eye) < 0. {
                    nrm = nrm.map(|x| -x);
                }
                let light = if p.emissive || p.billboard {
                    1.1
                } else {
                    // The baked occlusion, of the sky's light or an interior's.
                    let ao = 0.6 + 0.4 * unorm(v.colour, 0).max(unorm(v.colour, 1));
                    (0.5 + 0.1 * nrm[2]) * ao
                        + 0.6 * dot(nrm, key).max(0.)
                        + 0.2 * dot(nrm, fill).max(0.)
                };
                let mut c = base.map(|b: f32| b * light);
                if let Some((w, _, px)) = palette.and_then(|t| t.mips.first()) {
                    let b = unorm(if p.tint_mode == 2 { v.colour1 } else { v.colour }, 2);
                    let x = ((b * *w as f32) as usize).min(*w as usize - 1) * 4;
                    for (c, t) in c.iter_mut().zip(&px[x..x + 3]) {
                        *c *= *t as f32 / 255.;
                    }
                }
                let alpha = if p.water == Water::Surface { 0.8 } else { unorm(v.colour, 3) };
                Some(Vert {
                    x: (q[0] - mid[0]) * scale + n as f32 / 2.,
                    y: (q[1] - mid[1]) * scale + n as f32 / 2.,
                    a: [q[2], v.uv[0], v.uv[1], c[0], c[1], c[2], alpha],
                })
            };
            for tri in indices(p).as_chunks::<3>().0 {
                if let (Some(a), Some(b), Some(c)) = (vert(tri[0]), vert(tri[1]), vert(tri[2])) {
                    canvas.triangle([a, b, c], t, mode, if blended { bias } else { 0. });
                }
            }
        }
    }
    let (size, rgba) = canvas.resolve();
    rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0).then_some(Thumb { size, rgba })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A box from the ground up, each face with its own normal.
    pub(crate) fn cube(blend: Blend) -> Mesh {
        let mut m = Mesh::default();
        for axis in 0..3 {
            for side in [0u32, 1] {
                let base = m.vertices.len() as u16;
                for (a, b) in [(0., 0.), (1., 0.), (1., 1.), (0., 1.)] {
                    let mut p = [0f32; 3];
                    p[axis] = side as f32;
                    p[(axis + 1) % 3] = a;
                    p[(axis + 2) % 3] = b;
                    let n = if side == 1 { 127u32 } else { 129 };
                    m.vertices.push(Vertex {
                        position: p,
                        normal: n << (axis * 8),
                        colour: u32::MAX,
                        uv: [a, b],
                        ..Default::default()
                    });
                }
                m.indices.extend([0, 1, 2, 0, 2, 3].map(|i| base + i));
            }
        }
        m.parts.push(Part {
            index_count: m.indices.len() as u32,
            diffuse: Some(TexRef { hash: 1, embedded: true }),
            blend,
            ..Default::default()
        });
        m
    }

    #[test]
    fn a_box_shows_three_faces_lit_apart() {
        let red = Tex { mips: vec![(1, 1, vec![200, 0, 0, 255])] };
        let t = draw_mesh(&cube(Blend::Opaque), &|_| Some(&red), 64).unwrap();
        let at = |x: usize, y: usize| &t.rgba[(y * 64 + x) * 4..][..4];
        // The corners are clear; the top, the front and the side differ in light, not colour.
        assert_eq!(at(1, 1)[3], 0);
        let (top, front, side) = (at(32, 14), at(22, 42), at(50, 40));
        for f in [top, front, side] {
            assert!(f[3] == 255 && f[0] > 60 && f[1] == 0, "{f:?}");
        }
        assert!(front[0] != side[0] && top[0] != side[0]);
    }

    #[test]
    fn glass_lets_the_background_through() {
        let glass = Tex { mips: vec![(1, 1, vec![255, 255, 255, 60])] };
        let t = draw_mesh(&cube(Blend::Alpha), &|_| Some(&glass), 64).unwrap();
        let a = t.rgba[(32 * 64 + 32) * 4 + 3];
        assert!(a > 40 && a < 200, "{a}");
    }

    #[test]
    fn nothing_to_draw_is_no_picture() {
        assert!(draw_mesh(&Mesh::default(), &|_| None, 64).is_none());
        let mut m = cube(Blend::Opaque);
        m.parts[0].decal = 5;
        assert!(draw_mesh(&m, &|_| None, 64).is_none());
        // Indices past the vertices are left out.
        let mut m = cube(Blend::Opaque);
        m.vertices.truncate(8);
        assert!(draw_mesh(&m, &|_| None, 64).is_some());
    }

    #[test]
    fn halves() {
        for (h, f) in [(0x3C00, 1.), (0xC000, -2.), (0x3800, 0.5), (0, 0.)] {
            assert_eq!(half(h), f);
        }
    }

    #[test]
    fn decodes_blocks_and_plain_rows() {
        // One BC1 block, all its first endpoint (565 red).
        let bc1 = TextureData {
            dxgi: 71,
            width: 4,
            height: 4,
            mips: vec![athanor_world::texture::MipLayout {
                width: 4,
                height: 4,
                row_pitch: 8,
                rows: 1,
                offset: 0,
            }],
            data: vec![0x00, 0xF8, 0, 0, 0, 0, 0, 0],
        };
        let t = decode(&bc1).unwrap();
        assert!(t.mips[0].2.chunks(4).all(|p| p == [255, 0, 0, 255]));
        let bgra = TextureData { dxgi: 87, data: (0..64).collect(), ..bc1.clone() };
        let bgra = TextureData {
            mips: vec![athanor_world::texture::MipLayout { row_pitch: 16, rows: 4, ..bc1.mips[0] }],
            ..bgra
        };
        assert_eq!(decode(&bgra).unwrap().mips[0].2[..4], [2, 1, 0, 3]);
        assert!(decode(&TextureData { dxgi: 2, ..bgra }).is_none());
    }
}
