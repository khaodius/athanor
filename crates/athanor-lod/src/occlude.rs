//! Occluders from geometry. The triangles of a model are rasterized into a voxel grid turned
//! to the model's heading; each horizontal slice is flood filled from its edges, so whatever
//! walls enclose counts as solid even when the model has no floor or roof; the solid is then
//! eroded by one voxel, so every voxel left lies wholly inside the model, and split into boxes
//! greedily. The largest boxes become the occluders: inside the model, so they never hide
//! anything the model itself would not.

use athanor_formats::map::BoxOccluder;
use athanor_formats::map_write::OccludeModelFields;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OccluderOptions {
    /// Voxel size in metres; raised for large models so no axis takes more than `max_cells`.
    pub voxel: f32,
    pub max_cells: usize,
    /// Smallest size a box may have on each axis, in metres.
    pub min_size: [f32; 3],
    /// Smallest volume a box may have, in cubic metres.
    pub min_volume: f32,
    /// Most boxes one model gives.
    pub max_boxes: usize,
}

impl Default for OccluderOptions {
    fn default() -> Self {
        Self { voxel: 0.5, max_cells: 192, min_size: [2., 2., 2.], min_volume: 40., max_boxes: 6 }
    }
}

/// A box turned about Z: centre, full size and heading in radians.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrientedBox {
    pub centre: [f32; 3],
    pub size: [f32; 3],
    pub yaw: f32,
}

impl OrientedBox {
    pub fn volume(&self) -> f32 {
        self.size[0] * self.size[1] * self.size[2]
    }

    /// As a box occluder, shrunk to whole quarter metres around a centre on the quarter metre
    /// grid, so the stored box stays inside this one.
    pub fn to_box_occluder(&self) -> BoxOccluder {
        let centre = self.centre.map(|c| (c * 4.).round() / 4.);
        let size = self.size.map(|s| ((s * 4.).floor() - 1.).max(0.) / 4.);
        BoxOccluder { centre, size, rotation: [self.yaw.cos(), self.yaw.sin()] }
    }

    /// The eight corners.
    pub fn corners(&self) -> [[f32; 3]; 8] {
        let (c, s) = (self.yaw.cos(), self.yaw.sin());
        let h = self.size.map(|v| v * 0.5);
        std::array::from_fn(|i| {
            let lx = if i & 1 != 0 { h[0] } else { -h[0] };
            let ly = if i & 2 != 0 { h[1] } else { -h[1] };
            let lz = if i & 4 != 0 { h[2] } else { -h[2] };
            [
                self.centre[0] + lx * c - ly * s,
                self.centre[1] + lx * s + ly * c,
                self.centre[2] + lz,
            ]
        })
    }

    /// The twelve triangles, wound outward.
    pub fn triangles(&self) -> [[[f32; 3]; 3]; 12] {
        let p = self.corners();
        const FACES: [[usize; 4]; 6] =
            [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
        let mut out = [[[0.; 3]; 3]; 12];
        for (k, f) in FACES.iter().enumerate() {
            out[k * 2] = [p[f[0]], p[f[1]], p[f[2]]];
            out[k * 2 + 1] = [p[f[0]], p[f[2]], p[f[3]]];
        }
        out
    }
}

/// Occlusion meshes from boxes: up to 32 boxes (256 corners) per mesh.
pub fn boxes_to_models(boxes: &[OrientedBox], flags: u32) -> Vec<OccludeModelFields> {
    boxes
        .chunks(32)
        .map(|c| {
            let tris: Vec<[[f32; 3]; 3]> = c.iter().flat_map(OrientedBox::triangles).collect();
            OccludeModelFields::from_triangles(&tris, flags)
        })
        .collect()
}

/// The heading of a stored map entity rotation (the inverse rotation, `x y z w`).
pub fn yaw_of_stored(q: [f32; 4]) -> f32 {
    let [x, y, z, w] = [q[0], q[1], q[2], -q[3]];
    (2. * (w * z + x * y)).atan2(1. - 2. * (y * y + z * z))
}

const EMPTY: u8 = 0;
const SURFACE: u8 = 1;
const OUTSIDE: u8 = 2;

struct Grid {
    n: [usize; 3],
    cells: Vec<u8>,
}

impl Grid {
    #[inline]
    fn at(&self, x: usize, y: usize, z: usize) -> usize {
        (z * self.n[1] + y) * self.n[0] + x
    }
}

/// The solid boxes of a model's triangles (world space), on a grid turned to `yaw`, largest
/// first, at most [`OccluderOptions::max_boxes`].
pub fn solid_boxes(tris: &[[[f32; 3]; 3]], yaw: f32, opt: &OccluderOptions) -> Vec<OrientedBox> {
    if tris.is_empty() {
        return Vec::new();
    }
    let (c, s) = (yaw.cos(), yaw.sin());
    // Into the grid's frame: turned by -yaw.
    let to_local = |p: [f32; 3]| [p[0] * c + p[1] * s, -p[0] * s + p[1] * c, p[2]];
    let local: Vec<[[f32; 3]; 3]> = tris.iter().map(|t| t.map(to_local)).collect();
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for t in &local {
        for p in t {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
    }
    let ext = (0..3).map(|k| hi[k] - lo[k]).fold(0f32, f32::max);
    if !ext.is_finite() || ext <= 0. {
        return Vec::new();
    }
    let max_cells = opt.max_cells.max(8);
    let v = opt.voxel.max(0.05).max(ext / (max_cells - 2) as f32);
    // One empty voxel all round, so the outside is connected.
    let origin = lo.map(|x| x - v);
    let n: [usize; 3] = std::array::from_fn(|k| (((hi[k] - lo[k]) / v).ceil() as usize + 3).max(3));
    let mut g = Grid { n, cells: vec![EMPTY; n[0] * n[1] * n[2]] };

    for t in &local {
        rasterize(&mut g, t, origin, v);
    }

    // Each slice: whatever the outside cannot reach is inside.
    let mut stack = Vec::new();
    for z in 0..n[2] {
        stack.clear();
        for x in 0..n[0] {
            stack.push((x, 0));
            stack.push((x, n[1] - 1));
        }
        for y in 0..n[1] {
            stack.push((0, y));
            stack.push((n[0] - 1, y));
        }
        while let Some((x, y)) = stack.pop() {
            let i = g.at(x, y, z);
            if g.cells[i] != EMPTY {
                continue;
            }
            g.cells[i] = OUTSIDE;
            if x > 0 {
                stack.push((x - 1, y));
            }
            if x + 1 < n[0] {
                stack.push((x + 1, y));
            }
            if y > 0 {
                stack.push((x, y - 1));
            }
            if y + 1 < n[1] {
                stack.push((x, y + 1));
            }
        }
    }
    let solid: Vec<bool> = g.cells.iter().map(|&c| c != OUTSIDE).collect();

    // Erode by one voxel: a voxel stays when it and its six neighbours are solid.
    let mut core = vec![false; solid.len()];
    for z in 1..n[2] - 1 {
        for y in 1..n[1] - 1 {
            for x in 1..n[0] - 1 {
                let i = g.at(x, y, z);
                core[i] = solid[i]
                    && solid[i - 1]
                    && solid[i + 1]
                    && solid[i - n[0]]
                    && solid[i + n[0]]
                    && solid[i - n[0] * n[1]]
                    && solid[i + n[0] * n[1]];
            }
        }
    }

    // Greedy boxes: from each free voxel, as far along x as it goes, then y, then z.
    let mut used = vec![false; core.len()];
    let free = |used: &[bool], i: usize| core[i] && !used[i];
    let mut boxes = Vec::new();
    for z in 0..n[2] {
        for y in 0..n[1] {
            for x in 0..n[0] {
                if !free(&used, g.at(x, y, z)) {
                    continue;
                }
                let mut x1 = x + 1;
                while x1 < n[0] && free(&used, g.at(x1, y, z)) {
                    x1 += 1;
                }
                let mut y1 = y + 1;
                while y1 < n[1] && (x..x1).all(|xx| free(&used, g.at(xx, y1, z))) {
                    y1 += 1;
                }
                let mut z1 = z + 1;
                while z1 < n[2] && (y..y1).all(|yy| (x..x1).all(|xx| free(&used, g.at(xx, yy, z1))))
                {
                    z1 += 1;
                }
                for zz in z..z1 {
                    for yy in y..y1 {
                        for xx in x..x1 {
                            let i = g.at(xx, yy, zz);
                            used[i] = true;
                        }
                    }
                }
                let a = [x, y, z].map(|q| q as f32);
                let b = [x1, y1, z1].map(|q| q as f32);
                let size: [f32; 3] = std::array::from_fn(|k| (b[k] - a[k]) * v);
                let mid: [f32; 3] = std::array::from_fn(|k| origin[k] + (a[k] + b[k]) * 0.5 * v);
                // Back to world: turned by yaw.
                let centre = [mid[0] * c - mid[1] * s, mid[0] * s + mid[1] * c, mid[2]];
                boxes.push(OrientedBox { centre, size, yaw });
            }
        }
    }
    boxes.retain(|b| (0..3).all(|k| b.size[k] >= opt.min_size[k]) && b.volume() >= opt.min_volume);
    boxes.sort_by(|a, b| b.volume().total_cmp(&a.volume()));
    boxes.truncate(opt.max_boxes);
    boxes
}

/// Marks the voxels a triangle touches.
fn rasterize(g: &mut Grid, t: &[[f32; 3]; 3], origin: [f32; 3], v: f32) {
    let (mut lo, mut hi) = ([usize::MAX; 3], [0usize; 3]);
    for k in 0..3 {
        let a = t.iter().map(|p| p[k]).fold(f32::MAX, f32::min);
        let b = t.iter().map(|p| p[k]).fold(f32::MIN, f32::max);
        lo[k] = (((a - origin[k]) / v).floor().max(0.) as usize).min(g.n[k] - 1);
        hi[k] = (((b - origin[k]) / v).floor().max(0.) as usize).min(g.n[k] - 1);
    }
    let h = v * 0.5;
    for z in lo[2]..=hi[2] {
        for y in lo[1]..=hi[1] {
            for x in lo[0]..=hi[0] {
                let i = g.at(x, y, z);
                if g.cells[i] == SURFACE {
                    continue;
                }
                let c = [
                    origin[0] + (x as f32 + 0.5) * v,
                    origin[1] + (y as f32 + 0.5) * v,
                    origin[2] + (z as f32 + 0.5) * v,
                ];
                if tri_box_overlap(c, h, t) {
                    g.cells[i] = SURFACE;
                }
            }
        }
    }
}

/// Whether a triangle touches a cube (centre, half size): the separating axis test of
/// Akenine-Möller.
fn tri_box_overlap(c: [f32; 3], h: f32, t: &[[f32; 3]; 3]) -> bool {
    let v: [[f32; 3]; 3] = t.map(|p| [p[0] - c[0], p[1] - c[1], p[2] - c[2]]);
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let e = [sub(v[1], v[0]), sub(v[2], v[1]), sub(v[0], v[2])];
    // The nine cross products of the edges with the box axes.
    for ed in &e {
        for axis in 0..3 {
            let a = match axis {
                0 => [0., -ed[2], ed[1]],
                1 => [ed[2], 0., -ed[0]],
                _ => [-ed[1], ed[0], 0.],
            };
            let p = v.map(|q| a[0] * q[0] + a[1] * q[1] + a[2] * q[2]);
            let r = h * (a[0].abs() + a[1].abs() + a[2].abs());
            let (mn, mx) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
            if mn > r || mx < -r {
                return false;
            }
        }
    }
    // The box's own axes.
    for k in 0..3 {
        let (mn, mx) = (v[0][k].min(v[1][k]).min(v[2][k]), v[0][k].max(v[1][k]).max(v[2][k]));
        if mn > h || mx < -h {
            return false;
        }
    }
    // The triangle's plane.
    let n = [
        e[0][1] * e[1][2] - e[0][2] * e[1][1],
        e[0][2] * e[1][0] - e[0][0] * e[1][2],
        e[0][0] * e[1][1] - e[0][1] * e[1][0],
    ];
    let d = n[0] * v[0][0] + n[1] * v[0][1] + n[2] * v[0][2];
    let r = h * (n[0].abs() + n[1].abs() + n[2].abs());
    d.abs() <= r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube_tris(b: OrientedBox) -> Vec<[[f32; 3]; 3]> {
        b.triangles().to_vec()
    }

    #[test]
    fn a_closed_block_gives_one_box_inside_it() {
        let block = OrientedBox { centre: [100., 50., 10.], size: [20., 12., 20.], yaw: 0.6 };
        let boxes = solid_boxes(&cube_tris(block), 0.6, &OccluderOptions::default());
        assert_eq!(boxes.len(), 1);
        let b = boxes[0];
        for k in 0..3 {
            assert!(b.size[k] <= block.size[k] && b.size[k] >= block.size[k] - 2.5, "{b:?}");
        }
        // Every corner of the occluder lies inside the block.
        let (c, s) = (0.6f32.cos(), 0.6f32.sin());
        for p in b.corners() {
            let d = [p[0] - 100., p[1] - 50., p[2] - 10.];
            let l = [d[0] * c + d[1] * s, -d[0] * s + d[1] * c, d[2]];
            for k in 0..3 {
                assert!(l[k].abs() <= block.size[k] * 0.5 + 1e-3, "{p:?} outside");
            }
        }
        let q = b.to_box_occluder();
        assert!((0..3).all(|k| q.size[k] <= b.size[k]));
    }

    #[test]
    fn walls_without_floor_or_roof_still_fill() {
        // Four walls of a 16 m square tower, 30 m tall, open top and bottom.
        let mut tris = Vec::new();
        let quad = |a: [f32; 3], b: [f32; 3], h: f32| {
            let (a2, b2) = ([a[0], a[1], a[2] + h], [b[0], b[1], b[2] + h]);
            [[a, b, b2], [a, b2, a2]]
        };
        let c = [[0., 0., 0.], [16., 0., 0.], [16., 16., 0.], [0., 16., 0.]];
        for k in 0..4 {
            tris.extend(quad(c[k], c[(k + 1) % 4], 30.));
        }
        let boxes = solid_boxes(&tris, 0., &OccluderOptions::default());
        assert!(!boxes.is_empty());
        assert!(boxes[0].volume() > 14. * 14. * 25.);
    }

    #[test]
    fn a_thin_wall_or_a_bridge_gives_nothing_wrongly_solid() {
        // A single plane: no inside.
        let tris = vec![
            [[0., 0., 0.], [20., 0., 0.], [20., 0., 20.]],
            [[0., 0., 0.], [20., 0., 20.], [0., 0., 20.]],
        ];
        assert!(solid_boxes(&tris, 0., &OccluderOptions::default()).is_empty());
        // A deck on two piers: the gap under the deck stays empty.
        let deck = OrientedBox { centre: [0., 0., 12.], size: [40., 10., 2.], yaw: 0. };
        let p1 = OrientedBox { centre: [-15., 0., 5.5], size: [4., 4., 11.], yaw: 0. };
        let p2 = OrientedBox { centre: [15., 0., 5.5], size: [4., 4., 11.], yaw: 0. };
        let mut tris = cube_tris(deck);
        tris.extend(cube_tris(p1));
        tris.extend(cube_tris(p2));
        let opt = OccluderOptions {
            min_size: [0.5; 3],
            min_volume: 0.,
            max_boxes: 64,
            ..Default::default()
        };
        for b in solid_boxes(&tris, 0., &opt) {
            let gap = b.centre[0].abs() < 10. && b.centre[2] < 10.;
            assert!(!gap, "box in the gap: {b:?}");
        }
    }

    #[test]
    fn yaw_of_identity_and_quarter_turn() {
        assert!(yaw_of_stored([0., 0., 0., 1.]).abs() < 1e-6);
        // A quarter turn about z, stored inverted (w negated).
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert!((yaw_of_stored([0., 0., h, -h]) - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
    }

    #[test]
    fn meshes_from_boxes_hold_32_each() {
        let b = OrientedBox { centre: [0.; 3], size: [4.; 3], yaw: 0. };
        let m = boxes_to_models(&vec![b; 40], 0);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].indices.len(), 32 * 36);
        assert!(m[0].vertices.len() <= 256);
    }
}
