//! A small triangle rasterizer for thumbnails: parallel projection, so every attribute is a
//! plane over the screen and a span is a few additions a pixel; twice the size in each
//! direction and averaged down for smooth edges.

/// A texture's decoded mips, largest first, as RGBA8.
#[derive(Debug, Default)]
pub struct Tex {
    pub mips: Vec<(u32, u32, Vec<u8>)>,
}

impl Tex {
    /// A bilinear sample with wrapping, 0 to 1.
    #[inline(always)]
    fn sample(&self, mip: usize, u: f32, v: f32) -> [f32; 4] {
        let (w, h, px) = &self.mips[mip];
        let (w, h) = (*w as usize, *h as usize);
        let x = (u - u.floor()) * w as f32 - 0.5;
        let y = (v - v.floor()) * h as f32 - 0.5;
        let (fx, fy) = (x.floor(), y.floor());
        let (tx, ty) = (x - fx, y - fy);
        let wrap = |i: i32, n: usize| {
            let n = n as i32;
            (if i < 0 {
                i + n
            } else if i >= n {
                i - n
            } else {
                i
            })
            .clamp(0, n - 1) as usize
        };
        let (x0, y0) = (wrap(fx as i32, w), wrap(fy as i32, h));
        let (x1, y1) = (wrap(fx as i32 + 1, w), wrap(fy as i32 + 1, h));
        let at = |x: usize, y: usize| -> [f32; 4] {
            let o = (y * w + x) * 4;
            let p: &[u8; 4] = px[o..o + 4].try_into().unwrap();
            std::array::from_fn(|i| p[i] as f32)
        };
        let (a, b, c, d) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
        std::array::from_fn(|i| {
            let t = a[i] + (b[i] - a[i]) * tx;
            let l = c[i] + (d[i] - c[i]) * tx;
            (t + (l - t) * ty) * (1. / 255.)
        })
    }
}

/// A projected vertex: pixels right and down, depth away from the eye, texture coordinates, and
/// the light and alpha its texture is multiplied by.
#[derive(Debug, Clone, Copy, Default)]
pub struct Vert {
    pub x: f32,
    pub y: f32,
    /// z, u, v, red, green, blue, alpha.
    pub a: [f32; 7],
}

/// How a triangle's pixels go onto the canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    /// Solid where the texture's alpha is over a third, with depth.
    Solid,
    /// Solid everywhere.
    Opaque,
    /// Blended over what is there, against the depth but not into it.
    Blend,
    /// Black, as strong as the texture's channels weighted by these.
    Dirt([f32; 4]),
}

/// The canvas: premultiplied colour and depth.
#[derive(Debug)]
pub struct Canvas {
    n: usize,
    colour: Vec<[f32; 4]>,
    depth: Vec<f32>,
}

impl Canvas {
    pub fn new(n: usize) -> Self {
        Self { n, colour: vec![[0.; 4]; n * n], depth: vec![f32::MAX; n * n] }
    }

    /// Draws a triangle, either way round. `bias` draws it that much nearer.
    pub fn triangle(&mut self, v: [Vert; 3], tex: Option<&Tex>, mode: Mode, bias: f32) {
        let [a, mut b, mut c] = v;
        let mut area = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
        if area < 0. {
            std::mem::swap(&mut b, &mut c);
            area = -area;
        }
        // Also leaves out triangles with a NaN corner.
        if area.is_nan() || area < 1e-6 {
            return;
        }
        let top = self.n as f32 - 1.;
        let lo = |p: f32, q: f32, r: f32| (p.min(q).min(r) - 0.5).ceil().max(0.);
        let hi = |p: f32, q: f32, r: f32| (p.max(q).max(r) - 0.5).floor().min(top);
        let (x0, x1) = (lo(a.x, b.x, c.x), hi(a.x, b.x, c.x));
        let (y0, y1) = (lo(a.y, b.y, c.y), hi(a.y, b.y, c.y));
        if x0 > x1 || y0 > y1 {
            return;
        }
        let inv = 1. / area;
        let (e1, e2) = ((b.x - a.x, b.y - a.y), (c.x - a.x, c.y - a.y));
        let mut dx = [0f32; 7];
        let mut dy = [0f32; 7];
        for i in 0..7 {
            let (p, q) = (b.a[i] - a.a[i], c.a[i] - a.a[i]);
            dx[i] = (p * e2.1 - q * e1.1) * inv;
            dy[i] = (q * e1.0 - p * e2.0) * inv;
        }
        // The mip whose texels are about a pixel wide.
        let mip = tex.map_or(0, |t| {
            let (w, h) = t.mips.first().map_or((1., 1.), |m| (m.0 as f32, m.1 as f32));
            let r = |d: &[f32; 7]| (d[1] * w).hypot(d[2] * h);
            let l = r(&dx).max(r(&dy)).max(1.).log2();
            ((l + 0.25) as usize).min(t.mips.len().saturating_sub(1))
        });
        let tex = tex.filter(|t| !t.mips.is_empty());
        // Each edge as the x it is crossed at: inside is right of the left edges and left of
        // the right ones.
        let edges = [(a, b), (b, c), (c, a)];
        for yi in y0 as usize..=y1 as usize {
            let y = yi as f32 + 0.5;
            let (mut l, mut r) = (x0, x1);
            let mut empty = false;
            for (p, q) in edges {
                let (ex, ey) = (q.x - p.x, q.y - p.y);
                if ey == 0. {
                    empty |= ex * (y - p.y) < 0.;
                    continue;
                }
                let at = p.x + ex * (y - p.y) / ey - 0.5;
                if ey < 0. {
                    l = l.max(at.ceil());
                } else {
                    // A pixel centre on a right edge belongs to the next triangle.
                    r = r.min(at.ceil() - 1.);
                }
            }
            if empty || l > r {
                continue;
            }
            let (l, r) = (l as usize, r as usize);
            let (px, py) = (l as f32 + 0.5 - a.x, y - a.y);
            let mut at: [f32; 7] = std::array::from_fn(|i| a.a[i] + dx[i] * px + dy[i] * py);
            let row = yi * self.n;
            let colour = &mut self.colour[row + l..=row + r];
            let depth = &mut self.depth[row + l..=row + r];
            for (out, z) in colour.iter_mut().zip(depth) {
                let [d, u, v, cr, cg, cb, ca] = at;
                for i in 0..7 {
                    at[i] += dx[i];
                }
                let d = d - bias;
                if d >= *z {
                    continue;
                }
                let t = tex.map_or([1.; 4], |t| t.sample(mip, u, v));
                let lit = [(t[0] * cr).min(1.), (t[1] * cg).min(1.), (t[2] * cb).min(1.)];
                let (c, al) = match mode {
                    Mode::Solid | Mode::Opaque => {
                        if mode == Mode::Solid && t[3] < 0.33 {
                            continue;
                        }
                        *z = d;
                        *out = [lit[0], lit[1], lit[2], 1.];
                        continue;
                    }
                    Mode::Blend => (lit, (t[3] * ca).clamp(0., 1.)),
                    Mode::Dirt(m) => {
                        let s: f32 = (0..4).map(|i| t[i] * m[i]).sum();
                        ([0.; 3], (s.clamp(0., 1.) * ca).clamp(0., 1.))
                    }
                };
                let k = 1. - al;
                *out = [
                    c[0] * al + out[0] * k,
                    c[1] * al + out[1] * k,
                    c[2] * al + out[2] * k,
                    al + out[3] * k,
                ];
            }
        }
    }

    /// Averaged two by two, as straight-alpha RGBA8.
    pub fn resolve(&self) -> (u32, Vec<u8>) {
        let m = self.n / 2;
        let mut out = vec![0u8; m * m * 4];
        for (y, row) in out.chunks_exact_mut(m * 4).enumerate() {
            let r0 = &self.colour[y * 2 * self.n..][..m * 2];
            let r1 = &self.colour[(y * 2 + 1) * self.n..][..m * 2];
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let s: [f32; 4] = std::array::from_fn(|i| {
                    r0[x * 2][i] + r0[x * 2 + 1][i] + r1[x * 2][i] + r1[x * 2 + 1][i]
                });
                if s[3] > 0. {
                    let k = 255. / s[3];
                    *px = [
                        (s[0] * k + 0.5) as u8,
                        (s[1] * k + 0.5) as u8,
                        (s[2] * k + 0.5) as u8,
                        (s[3] * 63.75 + 0.5) as u8,
                    ];
                }
            }
        }
        (m as u32, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vert(x: f32, y: f32, z: f32, c: [f32; 4]) -> Vert {
        Vert { x, y, a: [z, 0., 0., c[0], c[1], c[2], c[3]] }
    }

    fn quad(c: &mut Canvas, z: f32, rgba: [f32; 4], mode: Mode) {
        let p = [(0., 0.), (8., 0.), (8., 8.), (0., 8.)].map(|(x, y)| vert(x, y, z, rgba));
        c.triangle([p[0], p[1], p[2]], None, mode, 0.);
        // The other way round, which draws too.
        c.triangle([p[0], p[3], p[2]], None, mode, 0.);
    }

    #[test]
    fn two_triangles_cover_a_square_once() {
        let mut c = Canvas::new(8);
        quad(&mut c, 1., [1., 0., 0., 0.5], Mode::Blend);
        // Every pixel once: one blended twice along the diagonal would be more than half.
        let (n, px) = c.resolve();
        assert_eq!(n, 4);
        assert!(px.chunks(4).all(|p| p == [255, 0, 0, 128]), "{px:?}");
    }

    #[test]
    fn nearer_wins_whatever_the_order() {
        let mut c = Canvas::new(8);
        quad(&mut c, 1., [0., 1., 0., 1.], Mode::Solid);
        quad(&mut c, 2., [1., 0., 0., 1.], Mode::Solid);
        quad(&mut c, 3., [1., 0., 0., 1.], Mode::Blend);
        assert!(c.resolve().1.chunks(4).all(|p| p == [0, 255, 0, 255]));
    }

    #[test]
    fn cut_out_texels_leave_the_background() {
        let t = Tex { mips: vec![(1, 1, vec![255, 255, 255, 10])] };
        let mut c = Canvas::new(8);
        let p = [(0., 0.), (8., 0.), (8., 8.)].map(|(x, y)| vert(x, y, 1., [1.; 4]));
        c.triangle(p, Some(&t), Mode::Solid, 0.);
        assert!(c.resolve().1.iter().all(|&b| b == 0));
    }

    #[test]
    fn off_canvas_and_broken_triangles_are_left_out() {
        let mut c = Canvas::new(8);
        let w = [1.; 4];
        let far = [vert(-90., -90., 0., w), vert(-80., -90., 0., w), vert(-80., -80., 0., w)];
        c.triangle(far, None, Mode::Solid, 0.);
        let nan = [vert(f32::NAN, 0., 0., w), vert(8., 0., 0., w), vert(8., 8., 0., w)];
        c.triangle(nan, None, Mode::Solid, 0.);
        assert!(c.resolve().1.iter().all(|&b| b == 0));
        // Larger than the canvas on every side: clipped, and all covered.
        let big = [vert(-50., -50., 0., w), vert(90., -50., 0., w), vert(-50., 90., 0., w)];
        c.triangle(big, None, Mode::Solid, 0.);
        assert!(c.resolve().1.iter().all(|&b| b == 255));
    }
}
