//! Reduced versions of a mesh for when it is small on screen, made at load.
//!
//! The game's drawables carry few levels of their own, and custom maps' often none: a prop
//! of ten thousand triangles drew them all for the dozen pixels it covered, and a city view
//! holds tens of thousands of props. Each level here snaps the mesh to a grid twice as coarse
//! as the one before and drops the triangles that collapse. Its vertices are the mesh's own,
//! so a level costs only indices, and no corner moves farther than its grid cell, which bounds
//! the error on screen by the distance.
//!
//! Grids nest, so errors do not add up from level to level, and the vertex that stands for a
//! cell is picked by position alone, so parts that share an edge keep sharing it.

use crate::mesh::{Blend, Mesh, Part, TerrainBlend, Vertex};

/// One reduced version of a mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct Level {
    /// How far a surface may lie from the original's, in metres of the mesh's own space.
    pub error: f32,
    /// Each part's first index and index count, in the order of the mesh's parts. A part
    /// smaller than the error may have none.
    pub ranges: Box<[(u32, u32)]>,
}

/// Grid cells along the mesh's longest side at the finest and the coarsest level.
const FINEST: u32 = 512;
const COARSEST: u32 = 8;
/// Meshes with fewer triangles than this are drawn as they are.
const MIN_TRIANGLES: usize = 96;
/// A level is kept when it has at most this share of the indices of the one before.
const WORTH: f32 = 0.7;
/// A part keeps its finer version when a level would leave less than this share of its
/// surface: foliage and railings are made of pieces a coarse grid drops altogether.
const KEEP_AREA: f32 = 0.75;

#[inline]
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// Twice a triangle's area, along its normal.
#[inline]
fn cross(p: [[f32; 3]; 3]) -> [f32; 3] {
    let (u, v) = (sub(p[1], p[0]), sub(p[2], p[0]));
    [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]]
}

#[inline]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// The axis and sign a packed normal points along most, 0 to 5: the two faces of a thin wall
/// stay apart.
#[inline]
fn facing(normal: u32) -> u64 {
    let n = [0, 8, 16].map(|s| (normal >> s) as u8 as i8 as i32);
    let a = n.map(i32::abs);
    let k = if a[0] >= a[1] && a[0] >= a[2] {
        0
    } else if a[1] >= a[2] {
        1
    } else {
        2
    };
    (k * 2 + (n[k] < 0) as usize) as u64
}

/// The colour bits a vertex may only share a cell under: the palette column of a tinted part
/// and the layer weights of terrain, which would blend into neither when mixed.
#[inline]
fn paint(p: &Part, v: &Vertex) -> u64 {
    if p.terrain != TerrainBlend::None {
        // The top two bits of green and blue, and of the first colour's alpha.
        let c = v.colour1;
        return (((c >> 14) & 3) | ((c >> 20) & 0xC) | ((v.colour >> 26) & 0x30)) as u64;
    }
    match p.tint_mode {
        0 => 0,
        2 => ((v.colour1 >> 18) & 0x3F) as u64,
        _ => ((v.colour >> 18) & 0x3F) as u64,
    }
}

/// A hash table from a cell's key to its slot, cleared by stamp rather than by writing it all.
struct Table {
    keys: Vec<(u64, u32, u32)>,
    stamp: u32,
}

impl Table {
    fn begin(&mut self, n: usize) {
        let want = (n * 2).next_power_of_two().max(64);
        if self.keys.len() < want {
            self.keys = vec![(0, 0, 0); want];
            self.stamp = 0;
        }
        self.stamp += 1;
    }

    /// The slot under `key`, `next` when it is new.
    #[inline]
    fn slot(&mut self, key: u64, next: u32) -> u32 {
        let mask = self.keys.len() - 1;
        let mut i = (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize & mask;
        loop {
            let e = &mut self.keys[i];
            if e.1 != self.stamp {
                *e = (key, self.stamp, next);
                return next;
            }
            if e.0 == key {
                return e.2;
            }
            i = (i + 1) & mask;
        }
    }
}

#[inline]
fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0xD6E8_FEB8_6659_FD93).rotate_left(29)
}

/// The mesh's reduced versions, finest first, and their indices, which follow the mesh's own:
/// ranges count from the start of the mesh's.
pub fn reduce(mesh: &Mesh) -> (Vec<u16>, Vec<Level>) {
    let mut extra: Vec<u16> = Vec::new();
    let mut levels: Vec<Level> = Vec::new();
    let base = mesh.indices.len() as u32;
    if mesh.indices.len() / 3 < MIN_TRIANGLES {
        return (extra, levels);
    }
    let fixed = |p: &Part| p.billboard || p.cable;
    let sound = |p: &Part| {
        let (a, n) = (p.first_index as usize, p.index_count as usize);
        mesh.indices.get(a..a + n).is_some_and(|ix| {
            ix.iter().all(|&i| {
                mesh.vertices
                    .get(p.base_vertex as usize + i as usize)
                    .is_some_and(|v| v.position.iter().chain(&v.uv).all(|c| c.is_finite()))
            })
        })
    };
    if !mesh.parts.iter().all(sound) {
        return (extra, levels);
    }
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for v in &mesh.vertices {
        for k in 0..3 {
            if v.position[k].is_finite() {
                lo[k] = lo[k].min(v.position[k]);
                hi[k] = hi[k].max(v.position[k]);
            }
        }
    }
    let size = (0..3).map(|k| hi[k] - lo[k]).fold(0f32, f32::max);
    if !(size > 1e-3 && size.is_finite()) {
        return (extra, levels);
    }

    // Each part's surface, extent, and texture coordinates per metre.
    struct Shape {
        area: f32,
        extent: f32,
        density: f32,
    }
    let vert = |p: &Part, i: u16| &mesh.vertices[p.base_vertex as usize + i as usize];
    let shapes: Vec<Shape> = mesh
        .parts
        .iter()
        .map(|p| {
            let ix = &mesh.indices[p.first_index as usize..][..p.index_count as usize];
            let (mut area, mut uv_area) = (0f32, 0f32);
            let (mut a, mut b) = ([f32::MAX; 3], [f32::MIN; 3]);
            for t in ix.as_chunks::<3>().0 {
                let v = t.map(|i| vert(p, i));
                let c = cross(v.map(|v| v.position));
                area += dot(c, c).sqrt();
                let q = v.map(|v| v.uv);
                uv_area += ((q[1][0] - q[0][0]) * (q[2][1] - q[0][1])
                    - (q[1][1] - q[0][1]) * (q[2][0] - q[0][0]))
                    .abs();
                for v in v {
                    for k in 0..3 {
                        a[k] = a[k].min(v.position[k]);
                        b[k] = b[k].max(v.position[k]);
                    }
                }
            }
            Shape {
                area,
                extent: (0..3).map(|k| b[k] - a[k]).fold(0f32, f32::max),
                density: if area > 0. { (uv_area / area).sqrt() } else { 0. },
            }
        })
        .collect();

    let mut table = Table { keys: Vec::new(), stamp: 0 };
    // The current version of each part, and how many indices the last level kept has.
    let mut now: Vec<Vec<u16>> = mesh
        .parts
        .iter()
        .map(|p| mesh.indices[p.first_index as usize..][..p.index_count as usize].to_vec())
        .collect();
    // Where each part's current version lies, once it is written out.
    let mut at: Vec<Option<(u32, u32)>> =
        mesh.parts.iter().map(|p| Some((p.first_index, p.index_count))).collect();
    let mut last = mesh.indices.len();
    let mut slot_of: Vec<u32> = Vec::new();
    let mut best: Vec<(f32, [u32; 3], u16)> = Vec::new();
    let mut n = FINEST;
    while n >= COARSEST {
        let cell = size / n as f32;
        let inv = 1. / cell;
        for (((p, s), ix), at) in mesh.parts.iter().zip(&shapes).zip(&mut now).zip(&mut at) {
            if fixed(p) || ix.is_empty() {
                continue;
            }
            // Texture coordinates far apart in one cell are a seam, whose sides stay apart.
            let uv_inv = 1. / (cell * s.density * 4.).max(1. / 64.);
            table.begin(ix.len());
            best.clear();
            slot_of.clear();
            for &i in ix.iter() {
                let v = vert(p, i);
                let q: [f32; 3] = std::array::from_fn(|k| (v.position[k] - lo[k]) * inv);
                let c = q.map(|x| x as u32);
                let pos = c[0] as u64 | (c[1] as u64) << 10 | (c[2] as u64) << 20;
                let uv = v.uv.map(|u| (u * uv_inv).round() as i64 as u64);
                let key = mix(mix(pos | facing(v.normal) << 30 | paint(p, v) << 33, uv[0]), uv[1]);
                let k = table.slot(key, best.len() as u32);
                // The vertex nearest the cell's middle stands for it; equals by position.
                let m: [f32; 3] = std::array::from_fn(|a| q[a] - c[a] as f32 - 0.5);
                let rank = (dot(m, m), v.position.map(f32::to_bits), i);
                match best.get_mut(k as usize) {
                    None => best.push(rank),
                    Some(b) => {
                        if (rank.0, rank.1) < (b.0, b.1) {
                            *b = rank;
                        }
                    }
                }
                slot_of.push(k);
            }
            let mut out: Vec<u16> = Vec::with_capacity(ix.len() / 2);
            let mut area = 0f32;
            table.begin(ix.len());
            for (t, k) in ix.as_chunks::<3>().0.iter().zip(slot_of.as_chunks::<3>().0) {
                if k[0] == k[1] || k[1] == k[2] || k[0] == k[2] {
                    continue;
                }
                let mut r = k.map(|k| best[k as usize].2);
                let was = cross(t.map(|i| vert(p, i).position));
                let is = cross(r.map(|i| vert(p, i).position));
                let a = dot(is, is).sqrt();
                if a <= 0. {
                    continue;
                }
                // One that turned over is turned back: the shader lights by the side it sees.
                if dot(was, is) < 0. {
                    r.swap(1, 2);
                }
                // The same triangle again, from another that fell onto it.
                let first = (0..3).min_by_key(|&j| r[j]).unwrap_or(0);
                let id = [r[first], r[(first + 1) % 3], r[(first + 2) % 3]];
                let id = id[0] as u64 | (id[1] as u64) << 16 | (id[2] as u64) << 32;
                let next = out.len() as u32;
                if table.slot(id, next) != next {
                    continue;
                }
                area += a;
                out.extend(r);
            }
            let thinned = area < s.area * KEEP_AREA && s.extent > cell * 4.;
            // Glass and decals lie on the surface under them; an outline changed more than
            // the surface under it shows.
            if !thinned && (p.blend != Blend::Alpha || area > s.area * 0.9) {
                if out.len() < ix.len() {
                    *at = None;
                }
                *ix = out;
            }
        }
        let total: usize = now.iter().map(Vec::len).sum();
        if (total as f32) <= last as f32 * WORTH {
            last = total;
            let ranges = now
                .iter()
                .zip(&mut at)
                .map(|(ix, at)| {
                    *at.get_or_insert_with(|| {
                        let first = base + extra.len() as u32;
                        extra.extend_from_slice(ix);
                        (first, ix.len() as u32)
                    })
                })
                .collect();
            levels.push(Level { error: cell, ranges });
        }
        n /= 2;
    }
    (extra, levels)
}

/// The coarsest level whose error is at most `error` metres: its place, or none for the mesh
/// as it is.
#[inline]
pub fn pick(levels: &[Level], error: f32) -> Option<usize> {
    levels.iter().rposition(|l| l.error <= error)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sphere of `n` by `2n` quads of radius 1.
    fn ball(n: usize) -> Mesh {
        let mut m = Mesh::default();
        for y in 0..=n {
            for x in 0..=2 * n {
                let (v, u) = (y as f32 / n as f32, x as f32 / (2 * n) as f32);
                let (st, ct) = (v * std::f32::consts::PI).sin_cos();
                let (sp, cp) = (u * std::f32::consts::TAU).sin_cos();
                let p = [st * cp, st * sp, ct];
                let q = p.map(|c| (c * 127.) as i8 as u8 as u32);
                m.vertices.push(Vertex {
                    position: p,
                    normal: q[0] | q[1] << 8 | q[2] << 16,
                    uv: [u, v],
                    ..Default::default()
                });
            }
        }
        let w = 2 * n + 1;
        for y in 0..n {
            for x in 0..2 * n {
                let a = (y * w + x) as u16;
                let (b, c, d) = (a + 1, a + w as u16, a + w as u16 + 1);
                m.indices.extend([a, b, c, b, d, c]);
            }
        }
        m.parts.push(Part { index_count: m.indices.len() as u32, ..Default::default() });
        m
    }

    #[test]
    fn levels_shrink_and_stay_on_the_surface() {
        let m = ball(100);
        let (extra, levels) = reduce(&m);
        assert!(levels.len() >= 3, "{} levels", levels.len());
        let all: Vec<u16> = m.indices.iter().chain(&extra).copied().collect();
        let mut before = m.indices.len() as u32;
        for l in &levels {
            let (first, count) = l.ranges[0];
            assert!(count as f32 <= before as f32 * WORTH && count > 0 && count % 3 == 0);
            before = count;
            let mut area = 0.;
            for t in all[first as usize..(first + count) as usize].as_chunks::<3>().0 {
                let p = t.map(|i| m.vertices[i as usize].position);
                let c = cross(p);
                area += dot(c, c).sqrt() * 0.5;
                // Still wound inwards or outwards as the ball's own triangles are.
                let mid: [f32; 3] = std::array::from_fn(|k| (p[0][k] + p[1][k] + p[2][k]) / 3.);
                assert!(dot(mid, mid).sqrt() > 1. - 3. * l.error);
            }
            let full = 4. * std::f32::consts::PI;
            assert!((area / full - 1.).abs() < 0.3, "area {area} at {}", l.error);
        }
        assert!(levels.last().unwrap().ranges[0].1 < m.indices.len() as u32 / 20);
        assert_eq!(pick(&levels, 0.), None);
        assert_eq!(pick(&levels, 10.), Some(levels.len() - 1));
    }

    /// Leaves smaller than the grid would all collapse; the part keeps them.
    #[test]
    fn foliage_keeps_its_surface() {
        let mut m = Mesh::default();
        for k in 0..400u16 {
            let f = |s: u32| ((k as u32).wrapping_mul(s) % 97) as f32 / 97. * 10.;
            let o = [f(31), f(57), f(83)];
            for c in [[0., 0., 0.], [0.05, 0., 0.], [0., 0., 0.05]] {
                m.vertices.push(Vertex {
                    position: std::array::from_fn(|a| o[a] + c[a]),
                    uv: [c[0] * 20., c[2] * 20.],
                    ..Default::default()
                });
            }
            m.indices.extend([k * 3, k * 3 + 1, k * 3 + 2]);
        }
        m.parts.push(Part {
            index_count: m.indices.len() as u32,
            blend: Blend::Cutout,
            ..Default::default()
        });
        assert!(reduce(&m).1.is_empty());
    }

    #[test]
    fn cards_and_cables_stay_whole() {
        let mut m = ball(60);
        m.parts[0].billboard = true;
        assert!(reduce(&m).1.is_empty());
    }
}
