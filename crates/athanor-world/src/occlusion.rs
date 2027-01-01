//! Occlusion culling against the map files' own occluders, as the game culls: the box
//! occluders and occlusion meshes of the loaded `.ymap` files are drawn into a small depth
//! buffer on the CPU, across all cores in bands of rows, and an entity whose bounds lie
//! behind them everywhere on screen is left out of the frame.
//!
//! The buffer is drawn for the frame being gathered, from the same camera, so it is never
//! frames behind the view as a GPU depth pyramid read back would be. A max-depth pyramid
//! over it lets a test of any size read at most 4 x 4 texels.
//!
//! Every step errs towards drawing: occluders cut by the near plane are clipped, not
//! dropped; occluders holding the camera are skipped; bounds crossing the edge of the view
//! count as seen, since the camera may turn a little before the frame is drawn; and the
//! bounds are grown by the distance the camera may move in that time, and the area tested
//! by the most that move can slide an occluder's edge across the view (parallax: a metre's
//! move shifts the edge of an occluder 10 m away by a tenth of a radian).

use rayon::prelude::*;

use crate::camera::{Camera, Projection};
use crate::math::Vec3;

/// The buffer's size: about a 6 x 6 pixel block of a 1080p view a texel.
pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 180;
/// Rows a thread draws at a time.
const BAND: usize = 12;
/// Where occluders are clipped, in metres ahead of the camera.
const NEAR: f32 = 0.25;

/// A triangle in the buffer's pixels, with the reciprocal of its corners' view depth, which
/// is linear across the screen.
#[derive(Clone, Copy)]
struct ScreenTri {
    x: [f32; 3],
    y: [f32; 3],
    iz: [f32; 3],
}

/// The view an occlusion buffer is drawn for.
#[derive(Clone, Copy)]
struct View {
    eye: Vec3,
    right: Vec3,
    up: Vec3,
    fwd: Vec3,
    /// Normalized device units per unit of `x / z` and `y / z`.
    sx: f32,
    sy: f32,
}

impl View {
    #[inline]
    fn view_space(self, p: Vec3) -> Vec3 {
        let v = p - self.eye;
        Vec3::new(v.dot(self.right), v.dot(self.up), v.dot(self.fwd))
    }

    /// A view space point (z ahead) in buffer pixels.
    #[inline]
    fn pixels(self, v: Vec3) -> (f32, f32) {
        let nx = v.x / v.z * self.sx;
        let ny = v.y / v.z * self.sy;
        ((nx * 0.5 + 0.5) * WIDTH as f32, (0.5 - ny * 0.5) * HEIGHT as f32)
    }
}

pub struct Occlusion {
    view: View,
    /// Level 0 is the buffer, the nearest occluder's view depth a texel (infinity where
    /// there is none); each level after holds the farthest of the four texels under it.
    levels: Vec<(usize, usize, Vec<f32>)>,
    /// The same pyramid of the nearest of each four: how near the occluders over an area
    /// come, which bounds how far a move of the camera slides their edges.
    nearest: Vec<Vec<f32>>,
    pub triangles: usize,
}

impl Occlusion {
    /// Draws `tris` (world space) for a perspective camera. `None` for other projections.
    pub fn build(cam: &Camera, aspect: f32, tris: &[[Vec3; 3]]) -> Option<Self> {
        if cam.projection != Projection::Perspective || !aspect.is_finite() || aspect <= 0. {
            return None;
        }
        let t = (cam.fov_y * 0.5).tan();
        let view = View {
            eye: cam.position,
            right: cam.right(),
            up: cam.up(),
            fwd: cam.forward(),
            sx: 1. / (t * aspect),
            sy: 1. / t,
        };
        // Into view space, clipped at the near plane, then into pixels.
        let screen: Vec<ScreenTri> = tris
            .par_iter()
            .fold(Vec::new, |mut out, tri| {
                let v = tri.map(|p| view.view_space(p));
                clip_near(v, |a, b, c| {
                    let pa = view.pixels(a);
                    let pb = view.pixels(b);
                    let pc = view.pixels(c);
                    let (xs, ys) = ([pa.0, pb.0, pc.0], [pa.1, pb.1, pc.1]);
                    let (x0, x1) = (xs[0].min(xs[1]).min(xs[2]), xs[0].max(xs[1]).max(xs[2]));
                    let (y0, y1) = (ys[0].min(ys[1]).min(ys[2]), ys[0].max(ys[1]).max(ys[2]));
                    if x1 < 0. || y1 < 0. || x0 > WIDTH as f32 || y0 > HEIGHT as f32 {
                        return;
                    }
                    out.push(ScreenTri { x: xs, y: ys, iz: [1. / a.z, 1. / b.z, 1. / c.z] });
                });
                out
            })
            .reduce(Vec::new, |mut a, mut b| {
                a.append(&mut b);
                a
            });
        let mut depth = vec![f32::INFINITY; WIDTH * HEIGHT];
        depth.par_chunks_mut(WIDTH * BAND).enumerate().for_each(|(band, rows)| {
            let y0 = band * BAND;
            let y1 = y0 + rows.len() / WIDTH;
            for t in &screen {
                raster(t, y0, y1, rows);
            }
        });
        // The pyramids: the farthest and the nearest of each 2 x 2, the edge texels of odd
        // sizes alone.
        let mut nearest = vec![depth.clone()];
        let mut levels = vec![(WIDTH, HEIGHT, depth)];
        loop {
            let (w, h, ref d) = *levels.last().unwrap();
            if w <= 1 && h <= 1 {
                break;
            }
            let dn = nearest.last().unwrap();
            let (nw, nh) = (w.div_ceil(2), h.div_ceil(2));
            let mut far = vec![0f32; nw * nh];
            let mut near = vec![0f32; nw * nh];
            for y in 0..nh {
                for x in 0..nw {
                    let (mut m, mut n) = (0f32, f32::INFINITY);
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let (sx, sy) = (x * 2 + dx, y * 2 + dy);
                        if sx < w && sy < h {
                            m = m.max(d[sy * w + sx]);
                            n = n.min(dn[sy * w + sx]);
                        }
                    }
                    far[y * nw + x] = m;
                    near[y * nw + x] = n;
                }
            }
            levels.push((nw, nh, far));
            nearest.push(near);
        }
        Some(Self { view, levels, nearest, triangles: screen.len() })
    }

    /// A normalized device rectangle in texels, and the pyramid level at which it spans at
    /// most 4 x 4; `None` when it crosses the edge of the view.
    fn rect(&self, x0: f32, x1: f32, y0: f32, y1: f32) -> Option<(usize, [usize; 4])> {
        if !(x0 >= -1. && x1 <= 1. && y0 >= -1. && y1 <= 1.) {
            return None;
        }
        let px = |n: f32| ((n * 0.5 + 0.5) * WIDTH as f32) as usize;
        let py = |n: f32| ((0.5 - n * 0.5) * HEIGHT as f32) as usize;
        let (tx0, tx1) = (px(x0).min(WIDTH - 1), px(x1).min(WIDTH - 1));
        let (ty0, ty1) = (py(y1).min(HEIGHT - 1), py(y0).min(HEIGHT - 1));
        let mut l = 0;
        while l + 1 < self.levels.len()
            && ((tx1 >> l) - (tx0 >> l) > 3 || (ty1 >> l) - (ty0 >> l) > 3)
        {
            l += 1;
        }
        Some((l, [tx0 >> l, tx1 >> l, ty0 >> l, ty1 >> l]))
    }

    /// Whether a sphere is behind the occluders wherever it shows from anywhere within
    /// `margin` metres of the camera.
    pub fn hidden(&self, c: Vec3, r: f32, margin: f32) -> bool {
        let r = r + margin;
        let v = self.view.view_space(c);
        let near = v.z - r;
        if !near.is_finite() || near <= NEAR * 4. {
            return false;
        }
        let far = v.z + r;
        // The sphere's extent on screen, bounded through both its nearest and farthest depth.
        let ext = |a: f32, s: f32| {
            let (lo, hi) = (a - r, a + r);
            ((lo / near).min(lo / far) * s, (hi / near).max(hi / far) * s)
        };
        let (bx0, bx1) = ext(v.x, self.view.sx);
        let (by0, by1) = ext(v.y, self.view.sy);
        let grown = |t: f32| {
            let (gx, gy) = (t * self.view.sx, t * self.view.sy);
            (bx0 - gx, bx1 + gx, by0 - gy, by1 + gy)
        };
        let (mut nx0, mut nx1, mut ny0, mut ny1) = grown(0.);
        // Grown by how far a move of `margin` can slide the edges of the occluders over it:
        // `margin / d` radians for the nearest of them at `d`, read over the grown area again
        // since growing it may take in nearer ones. Crossing the edge of the view, at any
        // step, counts as seen: a slight turn may show what no occluder here covers.
        if margin > 0. {
            for _ in 0..2 {
                let Some((l, [x0, x1, y0, y1])) = self.rect(nx0, nx1, ny0, ny1) else {
                    return false;
                };
                let (w, _, _) = self.levels[l];
                let d = &self.nearest[l];
                let mut dmin = f32::INFINITY;
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        dmin = dmin.min(d[y * w + x]);
                    }
                }
                if !dmin.is_finite() {
                    return false;
                }
                (nx0, nx1, ny0, ny1) = grown(margin / dmin.max(NEAR));
            }
        }
        let Some((l, [x0, x1, y0, y1])) = self.rect(nx0, nx1, ny0, ny1) else { return false };
        let (w, _, d) = &self.levels[l];
        for y in y0..=y1 {
            for x in x0..=x1 {
                if d[y * w + x] >= near {
                    return false;
                }
            }
        }
        true
    }
}

/// Clips a view space triangle to `z >= NEAR` and hands on the one or two triangles left.
#[inline]
fn clip_near(v: [Vec3; 3], mut emit: impl FnMut(Vec3, Vec3, Vec3)) {
    let inside = v.map(|p| p.z >= NEAR);
    match inside.iter().filter(|&&i| i).count() {
        3 => emit(v[0], v[1], v[2]),
        0 => {}
        n => {
            let cut = |a: Vec3, b: Vec3| a + (b - a) * ((NEAR - a.z) / (b.z - a.z));
            let mut poly = [Vec3::ZERO; 4];
            let mut k = 0;
            for i in 0..3 {
                let (a, b) = (v[i], v[(i + 1) % 3]);
                if inside[i] {
                    poly[k] = a;
                    k += 1;
                }
                if inside[i] != inside[(i + 1) % 3] {
                    poly[k] = cut(a, b);
                    k += 1;
                }
            }
            debug_assert_eq!(k, if n == 1 { 3 } else { 4 });
            emit(poly[0], poly[1], poly[2]);
            if k == 4 {
                emit(poly[0], poly[2], poly[3]);
            }
        }
    }
}

/// Draws a triangle's rows `y0..y1` into `rows` (those rows of the buffer), keeping the
/// nearest depth, sampled at texel centres.
#[inline]
fn raster(t: &ScreenTri, y0: usize, y1: usize, rows: &mut [f32]) {
    let [ax, bx, cx] = t.x;
    let [ay, by, cy] = t.y;
    let area = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    if area.abs() < 1e-6 {
        return;
    }
    let inv = 1. / area;
    let ty0 = (ay.min(by).min(cy) - 0.5).ceil().max(y0 as f32) as usize;
    let ty1 = ((ay.max(by).max(cy) - 0.5).floor() + 1.).clamp(0., y1 as f32) as usize;
    let tx0 = (ax.min(bx).min(cx) - 0.5).ceil().max(0.) as usize;
    let tx1 = ((ax.max(bx).max(cx) - 0.5).floor() + 1.).clamp(0., WIDTH as f32) as usize;
    if ty0 >= ty1 || tx0 >= tx1 {
        return;
    }
    // Barycentric weights as edge functions, stepped along each row.
    let edge = |x0: f32, y0: f32, x1: f32, y1: f32, px: f32, py: f32| {
        (x1 - x0) * (py - y0) - (y1 - y0) * (px - x0)
    };
    let [iza, izb, izc] = t.iz;
    for y in ty0..ty1 {
        let py = y as f32 + 0.5;
        let px0 = tx0 as f32 + 0.5;
        // Weights of a, b and c at the row's first texel, and their steps along x.
        let mut wa = edge(bx, by, cx, cy, px0, py) * inv;
        let mut wb = edge(cx, cy, ax, ay, px0, py) * inv;
        let mut wc = edge(ax, ay, bx, by, px0, py) * inv;
        let (da, db, dc) = (-(cy - by) * inv, -(ay - cy) * inv, -(by - ay) * inv);
        let row = &mut rows[(y - y0) * WIDTH..][..WIDTH];
        for d in &mut row[tx0..tx1] {
            if wa >= 0. && wb >= 0. && wc >= 0. {
                let z = 1. / (wa * iza + wb * izb + wc * izc);
                if z < *d {
                    *d = z;
                }
            }
            wa += da;
            wb += db;
            wc += dc;
        }
    }
}

/// A map file's occluders as world space triangles, made once: each box occluder and each
/// occlusion mesh a group, with its bounds.
#[derive(Debug, Clone, Default)]
pub struct Occluders {
    pub tris: Vec<[Vec3; 3]>,
    pub groups: Vec<OccluderGroup>,
}

#[derive(Debug, Clone)]
pub struct OccluderGroup {
    pub min: Vec3,
    pub max: Vec3,
    pub centre: Vec3,
    pub radius: f32,
    pub tris: std::ops::Range<u32>,
}

impl Occluders {
    /// Water only occlusion meshes (flag 1) are left out: the game places them at the
    /// water's height over land to stop the sea drawing under it, and they hide nothing
    /// else. Used for everything, they hid the ground of every canal, dock and basin lower
    /// than the sea around them.
    pub fn from_items(items: &[crate::items::MapItem], mesh_flags: &[u32]) -> Self {
        use crate::items::ItemData;
        let mut o = Self::default();
        let close = |o: &mut Self, from: usize| {
            if o.tris.len() == from {
                return;
            }
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for t in &o.tris[from..] {
                for p in t {
                    lo = lo.min(*p);
                    hi = hi.max(*p);
                }
            }
            let centre = (lo + hi) * 0.5;
            o.groups.push(OccluderGroup {
                min: lo,
                max: hi,
                centre,
                radius: (hi - centre).length(),
                tris: from as u32..o.tris.len() as u32,
            });
        };
        for it in items {
            if let ItemData::Occlusion(b) = &it.data {
                let from = o.tris.len();
                box_triangles(b.centre, b.size, b.rotation, &mut o.tris);
                close(&mut o, from);
            }
        }
        // Occlusion meshes, by their index in the file.
        let mut meshes: Vec<Vec<[Vec3; 3]>> = Vec::new();
        for it in items {
            if let ItemData::OccludeTriangle { model, corners } = &it.data {
                let m = *model as usize;
                if mesh_flags.get(m).is_some_and(|f| f & WATER_ONLY != 0) {
                    continue;
                }
                if meshes.len() <= m {
                    meshes.resize_with(m + 1, Vec::new);
                }
                meshes[m].push(corners.map(Vec3::from_array));
            }
        }
        for m in meshes {
            let from = o.tris.len();
            o.tris.extend(m);
            close(&mut o, from);
        }
        o
    }
}

/// An occlusion mesh's flag: it hides only water.
pub const WATER_ONLY: u32 = 1;

/// The twelve triangles of a box occluder: its centre, size and turn about z as
/// `(cos, sin)`.
pub fn box_triangles(centre: [f32; 3], size: [f32; 3], rot: [f32; 2], out: &mut Vec<[Vec3; 3]>) {
    let (c, s) = (rot[0], rot[1]);
    let h = [size[0] * 0.5, size[1] * 0.5, size[2] * 0.5];
    let corner = |i: usize| {
        let lx = if i & 1 != 0 { h[0] } else { -h[0] };
        let ly = if i & 2 != 0 { h[1] } else { -h[1] };
        let lz = if i & 4 != 0 { h[2] } else { -h[2] };
        Vec3::new(centre[0] + lx * c - ly * s, centre[1] + lx * s + ly * c, centre[2] + lz)
    };
    let p: [Vec3; 8] = std::array::from_fn(corner);
    const FACES: [[usize; 4]; 6] =
        [[0, 1, 3, 2], [4, 5, 7, 6], [0, 1, 5, 4], [2, 3, 7, 6], [0, 2, 6, 4], [1, 3, 7, 5]];
    for f in FACES {
        out.push([p[f[0]], p[f[1]], p[f[2]]]);
        out.push([p[f[0]], p[f[2]], p[f[3]]]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cam() -> Camera {
        // At the origin looking along +Y.
        Camera { position: Vec3::ZERO, yaw: 0., pitch: 0., ..Camera::default() }
    }

    #[test]
    fn a_wall_hides_what_is_behind_it_only() {
        let mut tris = Vec::new();
        // A wall 20 m ahead, 20 m wide and 20 m tall, 1 m thick.
        box_triangles([0., 20., 0.], [20., 1., 20.], [1., 0.], &mut tris);
        let o = Occlusion::build(&cam(), 16. / 9., &tris).unwrap();
        assert!(o.hidden(Vec3::new(0., 40., 0.), 2., 1.5));
        assert!(!o.hidden(Vec3::new(0., 10., 0.), 2., 1.5));
        // Taller than the wall: its top shows.
        assert!(!o.hidden(Vec3::new(0., 40., 0.), 15., 0.));
        // Off to the side, past the wall's end.
        assert!(!o.hidden(Vec3::new(30., 40., 0.), 2., 0.));
    }

    #[test]
    fn a_move_of_the_camera_can_show_what_is_just_past_a_near_edge() {
        let mut tris = Vec::new();
        // A wide wall 10 m ahead: its right edge at 45 degrees.
        box_triangles([0., 10.5, 0.], [20., 1., 40.], [1., 0.], &mut tris);
        let o = Occlusion::build(&cam(), 2., &tris).unwrap();
        // Just inside the edge's shadow, 100 m out: hidden from here, but a step right
        // shows it.
        let c = Vec3::new(80., 100., 0.);
        assert!(o.hidden(c, 1., 0.));
        assert!(!o.hidden(c, 1., 1.5));
        // Deep in the shadow it stays hidden.
        assert!(o.hidden(Vec3::new(0., 100., 0.), 1., 1.5));
    }

    #[test]
    fn an_occluder_cut_by_the_near_plane_still_hides() {
        let mut tris = Vec::new();
        // A floor a metre below the camera, from far behind it to far ahead.
        box_triangles([0., 0., -2.], [200., 200., 2.], [1., 0.], &mut tris);
        let o = Occlusion::build(&cam(), 16. / 9., &tris).unwrap();
        assert!(o.hidden(Vec3::new(0., 30., -10.), 1., 0.));
        assert!(!o.hidden(Vec3::new(0., 30., 2.), 1., 0.));
    }
}
