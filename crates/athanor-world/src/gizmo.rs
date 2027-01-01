//! The selection widget: move arrows, rotation rings and scale handles, hit tested and dragged
//! as CodeWalker's transform widget does, and drawn as lines.

use crate::{Camera, Projection, Vec3};

/// What the widget does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GizmoMode {
    #[default]
    None,
    Move,
    Rotate,
    Scale,
}

/// Axis bits: X 1, Y 2, Z 4.
pub mod axis {
    pub const NONE: u8 = 0;
    pub const X: u8 = 1;
    pub const Y: u8 = 2;
    pub const Z: u8 = 4;
    pub const XY: u8 = X | Y;
    pub const XZ: u8 = X | Z;
    pub const YZ: u8 = Y | Z;
    pub const XYZ: u8 = X | Y | Z;
}

/// A placement in the world: rotation is a world-space quaternion `x, y, z, w`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub position: Vec3,
    pub rotation: [f32; 4],
    pub scale: Vec3,
}

/// A coloured line end, as the line pipeline reads it: position and RGBA8 colour.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LineVertex {
    pub position: [f32; 3],
    pub colour: u32,
}

pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16 | (a as u32) << 24
}

const RED: u32 = rgba(255, 40, 40, 255);
const GREEN: u32 = rgba(40, 255, 40, 255);
const BLUE: u32 = rgba(60, 90, 255, 255);
const YELLOW: u32 = rgba(255, 255, 0, 255);
const GREY: u32 = rgba(200, 200, 200, 255);

pub fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

pub fn qconj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

pub fn qnormalize(q: [f32; 4]) -> [f32; 4] {
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if l < 1e-12 { [0., 0., 0., 1.] } else { [q[0] / l, q[1] / l, q[2] / l, q[3] / l] }
}

pub fn qaxis_angle(a: Vec3, angle: f32) -> [f32; 4] {
    let a = a.normalize();
    let (s, c) = (angle * 0.5).sin_cos();
    [a.x * s, a.y * s, a.z * s, c]
}

/// Rotates a vector by a unit quaternion.
pub fn qrotate(q: [f32; 4], v: Vec3) -> Vec3 {
    let u = Vec3::new(q[0], q[1], q[2]);
    let t = u.cross(v) * 2.;
    v + t * q[3] + u.cross(t)
}

pub(crate) fn ray_box(o: Vec3, d: Vec3, mn: Vec3, mx: Vec3) -> Option<f32> {
    let (mut t0, mut t1) = (f32::MIN, f32::MAX);
    for i in 0..3 {
        let (o, d, a, b) = match i {
            0 => (o.x, d.x, mn.x.min(mx.x), mn.x.max(mx.x)),
            1 => (o.y, d.y, mn.y.min(mx.y), mn.y.max(mx.y)),
            _ => (o.z, d.z, mn.z.min(mx.z), mn.z.max(mx.z)),
        };
        if d.abs() < 1e-12 {
            if o < a || o > b {
                return None;
            }
            continue;
        }
        let (mut n, mut f) = ((a - o) / d, (b - o) / d);
        if n > f {
            std::mem::swap(&mut n, &mut f);
        }
        t0 = t0.max(n);
        t1 = t1.min(f);
        if t0 > t1 {
            return None;
        }
    }
    (t1 >= 0.).then_some(t0.max(0.))
}

/// Where a ray meets the plane through `p` spanned by `a1` and `a2`, from either side.
fn ray_plane(o: Vec3, d: Vec3, p: Vec3, a1: Vec3, a2: Vec3) -> Option<Vec3> {
    let n = a1.cross(a2);
    let den = d.dot(n);
    if den.abs() < 1e-9 {
        return None;
    }
    let t = (p - o).dot(n) / den;
    (t >= 0.).then(|| o + d * t)
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    axis: u8,
    start: Transform,
    /// The plane the mouse is followed on, and for rotation the turning axis.
    dir: Vec3,
    side: Vec3,
    turn: Vec3,
    start_vec: Vec3,
    /// The handle is the one on the axis' far side.
    neg: bool,
    extent: Option<(Vec3, Vec3)>,
    /// The mouse has left where the drag began.
    moved: bool,
}

/// The widget's state between frames.
#[derive(Debug, Clone, Default)]
pub struct Gizmo {
    pub mode: GizmoMode,
    pub world_space: bool,
    /// Multiplies the widget's on-screen size.
    pub scale: f32,
    /// Grid in metres and angle in degrees; 0 turns each off.
    pub snap: (f32, f32),
    /// Scale handles move X and Y together, as CodeWalker locks them.
    pub lock_xy: bool,
    pub hovered: u8,
    /// How far the selection reaches from the widget along each of its axes, backwards and
    /// forwards. With it a scale handle sits on both ends of every axis and moves that side
    /// alone, the opposite side staying where it is, and X and Y are not tied.
    pub extent: Option<(Vec3, Vec3)>,
    /// The hovered scale handle is the one on the axis' far side.
    pub hovered_neg: bool,
    drag: Option<Drag>,
}

const UNIT: [Vec3; 3] =
    [Vec3 { x: 1., y: 0., z: 0. }, Vec3 { x: 0., y: 1., z: 0. }, Vec3 { x: 0., y: 0., z: 1. }];

impl Gizmo {
    pub fn new() -> Self {
        Self { scale: 1., lock_xy: true, ..Default::default() }
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    fn base_px(&self) -> f32 {
        let px = match self.mode {
            GizmoMode::None => 70.,
            GizmoMode::Move | GizmoMode::Scale => 90.,
            GizmoMode::Rotate => 100.,
        };
        px * if self.scale > 0. { self.scale } else { 1. }
    }

    /// The widget's size in metres at `p`, for a view `height` pixels tall.
    pub fn world_size(&self, cam: &Camera, height: f32, p: Vec3) -> f32 {
        let ss = self.base_px() / height.max(1.);
        match cam.projection {
            Projection::Perspective => ss * (p - cam.position).length(),
            _ => ss * cam.ortho_height,
        }
    }

    /// The orientation the handles follow.
    fn orientation(&self, t: &Transform) -> [f32; 4] {
        match self.mode {
            GizmoMode::Scale => t.rotation,
            _ if self.world_space => [0., 0., 0., 1.],
            _ => t.rotation,
        }
    }

    /// Tests the mouse ray against the handles, setting [`hovered`](Self::hovered).
    pub fn hover(&mut self, cam: &Camera, height: f32, ray: (Vec3, Vec3), t: &Transform) -> u8 {
        if self.drag.is_some() {
            return self.hovered;
        }
        self.hovered = match self.mode {
            GizmoMode::None => axis::NONE,
            GizmoMode::Move => self.hit_move(cam, height, ray, t).0,
            GizmoMode::Rotate => self.hit_rotate(cam, height, ray, t).0,
            GizmoMode::Scale => {
                let (hit, neg) = self.hit_scale(cam, height, ray, t);
                self.hovered_neg = neg;
                hit
            }
        };
        self.hovered
    }

    /// Ray and widget centre in the handles' own space, relative to the camera.
    fn local(&self, cam: &Camera, ray: (Vec3, Vec3), t: &Transform) -> (Vec3, Vec3, Vec3) {
        let iori = qconj(self.orientation(t));
        let camrel = qrotate(iori, t.position - cam.position);
        let o = qrotate(iori, ray.0 - cam.position);
        let d = qrotate(iori, ray.1);
        (camrel, o, d)
    }

    fn hit_move(&self, cam: &Camera, h: f32, ray: (Vec3, Vec3), t: &Transform) -> (u8, f32) {
        let (c, o, d) = self.local(cam, ray, t);
        let size = self.world_size(cam, h, t.position);
        let (hitrad, start, end) = (0.07 * size, 0.2 * size, 1.33 * size);
        let (side_end, side_start, all) = (0.5 * size, 0.25 * size, 0.07 * size);
        let mut best = (axis::NONE, f32::MAX);
        for i in 0..3 {
            let a = UNIT[i];
            let s = UNIT[(i + 1) % 3] * hitrad + UNIT[(i + 2) % 3] * hitrad;
            if let Some(dist) = ray_box(o, d, c - s + a * start, c + s + a * end)
                && dist < best.1
            {
                best = (1 << i, dist);
            }
            for n in i + 1..3 {
                let b = UNIT[n];
                let outer = ray_box(o, d, c, c + a * side_end + b * side_end);
                let inner = ray_box(o, d, c, c + a * side_start + b * side_start);
                if let (Some(dist), None) = (outer, inner)
                    && dist < best.1
                {
                    best = ((1 << i) | (1 << n), dist);
                }
            }
        }
        let s = Vec3::new(all, all, all);
        if let Some(dist) = ray_box(o, d, c - s, c + s)
            && dist < best.1
        {
            best = (axis::XYZ, dist);
        }
        best
    }

    /// The hit ring, its turning axis and its plane.
    fn hit_rotate(
        &self,
        cam: &Camera,
        h: f32,
        ray: (Vec3, Vec3),
        t: &Transform,
    ) -> (u8, Vec3, Vec3, Vec3) {
        let ori = self.orientation(t);
        let axes = UNIT.map(|a| qrotate(ori, a));
        let (o, d) = (ray.0 - cam.position, ray.1);
        let c = t.position - cam.position;
        let size = self.world_size(cam, h, t.position);
        let (ir, it, or, ot) = (0.75 * size, 0.2 * size, size, 0.13 * size);
        let mut best = (axis::NONE, UNIT[0], UNIT[1], UNIT[2]);
        let mut hitd = f32::MAX;
        for i in 0..3 {
            let (s1, s2) = (axes[(i + 1) % 3], axes[(i + 2) % 3]);
            let Some(p) = ray_plane(o, d, c, s1, s2) else { continue };
            let pd = (p - o).length();
            if (c.length() - pd) / size < -0.18 {
                continue;
            }
            let r = (p - c).length();
            if r > ir - it && r < ir + it && pd < hitd {
                hitd = pd;
                best = (1 << i, axes[i], s1, s2);
            }
        }
        if best.0 == axis::NONE {
            let sdir = c.normalize();
            let up =
                if sdir.dot(UNIT[1]).abs() > sdir.dot(UNIT[2]).abs() { UNIT[1] } else { UNIT[2] };
            let a1 = sdir.cross(up).normalize();
            let a2 = sdir.cross(a1).normalize();
            if let Some(p) = ray_plane(o, d, c, a1, a2) {
                let r = (p - c).length();
                if r > or - ot && r < or + ot {
                    best = (axis::XYZ, sdir, a1, a2);
                }
            }
        }
        best
    }

    fn hit_scale(&self, cam: &Camera, h: f32, ray: (Vec3, Vec3), t: &Transform) -> (u8, bool) {
        let (c, o, d) = self.local(cam, ray, t);
        let size = self.world_size(cam, h, t.position);
        let (hitrad, start, end, inner, outer) =
            (0.09 * size, 0.4 * size, 1.33 * size, 0.7 * size, size);
        let mut hit = axis::NONE;
        let mut neg = false;
        let mut hitd = f32::MAX;
        for i in 0..3 {
            let a = UNIT[i];
            let s = UNIT[(i + 1) % 3] * hitrad + UNIT[(i + 2) % 3] * hitrad;
            if let Some(dist) = ray_box(o, d, c - s + a * start, c + s + a * end)
                && dist < hitd
            {
                hitd = dist;
                hit = 1 << i;
                neg = false;
            }
            if self.extent.is_some()
                && let Some(dist) = ray_box(o, d, c - s - a * end, c + s - a * start)
                && dist < hitd
            {
                hitd = dist;
                hit = 1 << i;
                neg = true;
            }
            let s2 = UNIT[(i + 1) % 3];
            if let Some(p) = ray_plane(o, d, c, a, s2) {
                let pl = (p - o).length();
                if pl > hitd {
                    continue;
                }
                let r = p - c;
                let (d1, d2) = (r.dot(a), r.dot(s2));
                if d1 > 0. && d2 > 0. {
                    if d1 + d2 < inner {
                        hitd = pl;
                        hit = axis::XYZ;
                        neg = false;
                    } else if d1 + d2 < outer {
                        hitd = pl;
                        hit = (1 << i) | (1 << ((i + 1) % 3));
                        neg = false;
                    }
                }
            }
        }
        if self.lock_xy && self.extent.is_none() {
            hit = match hit {
                axis::X | axis::Y => axis::XY,
                axis::XZ | axis::YZ => axis::XYZ,
                h => h,
            };
        }
        (hit, neg)
    }

    /// Starts a drag on the hovered handle; false when the mouse is on none.
    pub fn begin(&mut self, cam: &Camera, height: f32, ray: (Vec3, Vec3), t: &Transform) -> bool {
        self.drag = None;
        let ax = self.hover(cam, height, ray, t);
        if ax == axis::NONE {
            return false;
        }
        let (dir, side, turn, start_vec) = match self.mode {
            GizmoMode::None => return false,
            GizmoMode::Rotate => {
                let (_, turn, s1, s2) = self.hit_rotate(cam, height, ray, t);
                let c = t.position - cam.position;
                let Some(v) = ray_plane(ray.0 - cam.position, ray.1, c, s1, s2) else {
                    return false;
                };
                (s1, s2, turn, v)
            }
            GizmoMode::Move | GizmoMode::Scale => {
                let (c, o, d) = self.local(cam, ray, t);
                let (dir, side) = plane_for(ax, c.normalize());
                let Some(v) = ray_plane(o, d, c, dir, side) else { return false };
                (dir, side, Vec3::default(), v)
            }
        };
        let scaling = self.mode == GizmoMode::Scale;
        self.drag = Some(Drag {
            axis: ax,
            start: *t,
            dir,
            side,
            turn,
            start_vec,
            neg: scaling && self.hovered_neg,
            extent: self.extent.filter(|_| scaling),
            moved: false,
        });
        true
    }

    /// Whether the drag under way takes the selection up or down by its handle. The middle
    /// handle does not count: it follows the screen, whose plane is rarely level.
    pub fn drags_height(&self) -> bool {
        self.drag.is_some_and(|g| {
            let ori = self.orientation(&g.start);
            g.axis != axis::XYZ
                && (0..3).any(|i| g.axis & 1 << i != 0 && qrotate(ori, UNIT[i]).z.abs() > 0.5)
        })
    }

    /// A moved position on the grid of `s` metres. Along the world's axes the dragged ones land
    /// on the grid and the others stay as they are; along turned axes, which the grid does not
    /// follow, the selection moves in steps of `s` from where it was.
    fn on_grid(&self, g: &Drag, diff: Vec3, s: f32) -> Vec3 {
        let ori = self.orientation(&g.start);
        let round = |v: f32| (v / s).round() * s;
        let level = UNIT.iter().all(|&a| (qrotate(ori, a) - a).length() < 1e-3);
        if level || g.axis == axis::XYZ {
            let mut p = (g.start.position + qrotate(ori, diff)).to_array();
            for (i, v) in p.iter_mut().enumerate() {
                if g.axis & 1 << i != 0 {
                    *v = round(*v);
                }
            }
            return Vec3::from_array(p);
        }
        g.start.position + qrotate(ori, Vec3::new(round(diff.x), round(diff.y), round(diff.z)))
    }

    /// Follows the mouse during a drag: the new placement, or `None` until it has moved. Back
    /// where it began, the placement is the first one again.
    pub fn drag(&mut self, cam: &Camera, ray: (Vec3, Vec3)) -> Option<Transform> {
        let mut g = self.drag?;
        let t = g.start;
        // Less than the mouse can show: a click on a handle is not a move onto the grid.
        let still = (t.position - cam.position).length() * 1e-4;
        let mut follow = |v: Vec3| {
            g.moved |= (v - g.start_vec).length() > still;
            g.moved
        };
        let mut out = t;
        match self.mode {
            GizmoMode::None => return None,
            GizmoMode::Move => {
                let (c, o, d) = self.local(cam, ray, &t);
                let v = ray_plane(o, d, c, g.dir, g.side)?;
                if !follow(v) {
                    return None;
                }
                let mut diff = v - g.start_vec;
                mask(&mut diff, g.axis);
                if diff.length() >= 10_000. {
                    return None;
                }
                out.position = if self.snap.0 > 0. {
                    self.on_grid(&g, diff, self.snap.0)
                } else {
                    t.position + qrotate(self.orientation(&t), diff)
                };
            }
            GizmoMode::Rotate => {
                let c = t.position - cam.position;
                let v = ray_plane(ray.0 - cam.position, ray.1, c, g.dir, g.side)?;
                if !follow(v) {
                    return None;
                }
                if (v - g.start_vec).length() >= 10_000. {
                    return None;
                }
                let angle_on = |p: Vec3| {
                    let p = (p - c).normalize();
                    p.dot(g.side).atan2(p.dot(g.dir))
                };
                let mut a = angle_on(v) - angle_on(g.start_vec);
                if self.snap.1 > 0. {
                    let s = self.snap.1.to_radians();
                    a = ((a + s * 0.5) / s).floor() * s;
                }
                if a != 0. {
                    out.rotation = qnormalize(qmul(qaxis_angle(g.turn, a), t.rotation));
                }
            }
            GizmoMode::Scale => {
                let (c, o, d) = self.local(cam, ray, &t);
                let v = ray_plane(o, d, c, g.dir, g.side)?;
                if !follow(v) {
                    return None;
                }
                let mut diff = v - g.start_vec;
                mask(&mut diff, g.axis);
                if diff.length() >= 10_000. {
                    return None;
                }
                if let Some((lo, hi)) = g.extent
                    && matches!(g.axis, axis::X | axis::Y | axis::Z)
                {
                    // One side follows the mouse; the other end of the axis is the anchor.
                    let i = g.axis.trailing_zeros() as usize;
                    let (lo, hi, by) = (lo.to_array()[i], hi.to_array()[i], diff.to_array()[i]);
                    let full = lo + hi;
                    if full < 1e-4 {
                        return None;
                    }
                    let grow = if g.neg { -by } else { by };
                    let k = ((full + grow) / full).max(0.01);
                    let slide = if g.neg { -hi * (k - 1.) } else { lo * (k - 1.) };
                    let mut sc = t.scale.to_array();
                    sc[i] *= k;
                    out.scale = Vec3::from_array(sc);
                    out.position = t.position + qrotate(self.orientation(&t), UNIT[i] * slide);
                    self.drag = Some(g);
                    return Some(out);
                }
                let ods = g.start_vec - c;
                let k = (ods + diff).length().max(0.001) / ods.length().max(0.0001);
                let f = |bit: u8| if g.axis & bit != 0 { k } else { 1. };
                out.scale = Vec3::new(
                    t.scale.x * f(axis::X),
                    t.scale.y * f(axis::Y),
                    t.scale.z * f(axis::Z),
                );
            }
        }
        self.drag = Some(g);
        Some(out)
    }

    pub fn end(&mut self) {
        self.drag = None;
    }

    /// Appends the widget's lines for a placement.
    pub fn lines(&self, cam: &Camera, height: f32, t: &Transform, out: &mut Vec<LineVertex>) {
        let size = self.world_size(cam, height, t.position);
        let ori = self.orientation(t);
        let ax = self.drag.map_or(self.hovered, |d| d.axis);
        let ax_neg = self.drag.map_or(self.hovered_neg, |d| d.neg);
        let axes = UNIT.map(|a| qrotate(ori, a));
        let cols = [RED, GREEN, BLUE];
        let p = t.position;
        let mut line = |a: Vec3, b: Vec3, c: u32| {
            out.push(LineVertex { position: a.to_array(), colour: c });
            out.push(LineVertex { position: b.to_array(), colour: c });
        };
        let lit = |bits: u8, c: u32| if ax == bits { YELLOW } else { c };
        match self.mode {
            GizmoMode::None => {
                for i in 0..3 {
                    line(p, p + axes[i] * size, cols[i]);
                }
            }
            GizmoMode::Move => {
                for i in 0..3 {
                    let a = axes[i];
                    let (s1, s2) = (axes[(i + 1) % 3], axes[(i + 2) % 3]);
                    let c = if ax & (1 << i) != 0 && ax != axis::XYZ { YELLOW } else { cols[i] };
                    line(p + a * (0.2 * size), p + a * size, c);
                    // The arrow head.
                    let tip = p + a * (1.33 * size);
                    let r = 0.06 * size;
                    let base = p + a * size;
                    for s in [s1 * r, s1 * -r, s2 * r, s2 * -r] {
                        line(base + s, tip, c);
                    }
                    line(base + s1 * r, base + s2 * r, c);
                    line(base + s2 * r, base - s1 * r, c);
                    line(base - s1 * r, base - s2 * r, c);
                    line(base - s2 * r, base + s1 * r, c);
                    // The plane handle with the next axis.
                    let b = axes[(i + 1) % 3];
                    let bits = (1 << i) | (1 << ((i + 1) % 3));
                    let sv = 0.4 * size;
                    line(p + a * sv, p + a * sv + b * sv, lit(bits, cols[i]));
                    line(p + b * sv, p + a * sv + b * sv, lit(bits, cols[(i + 1) % 3]));
                }
            }
            GizmoMode::Rotate => {
                let cdir = (p - cam.position).normalize();
                const N: usize = 64;
                for i in 0..3 {
                    let (s1, s2) = (axes[(i + 1) % 3], axes[(i + 2) % 3]);
                    let c = lit(1 << i, cols[i]);
                    let r = 0.75 * size;
                    let pt = |k: usize| {
                        let (s, co) = (k as f32 / N as f32 * std::f32::consts::TAU).sin_cos();
                        s1 * (co * r) + s2 * (s * r)
                    };
                    for k in 0..N {
                        let (a, b) = (pt(k), pt(k + 1));
                        // The far half is hidden, as CodeWalker culls it.
                        if (a + b).dot(cdir) * 0.5 / size > 0.18 {
                            continue;
                        }
                        line(p + a, p + b, c);
                    }
                }
                let up = if cdir.dot(UNIT[1]).abs() > cdir.dot(UNIT[2]).abs() {
                    UNIT[1]
                } else {
                    UNIT[2]
                };
                let a1 = cdir.cross(up).normalize();
                let a2 = cdir.cross(a1).normalize();
                let c = lit(axis::XYZ, GREY);
                for k in 0..N {
                    let ang = |k: usize| k as f32 / N as f32 * std::f32::consts::TAU;
                    let (s0, c0) = ang(k).sin_cos();
                    let (s1, c1) = ang(k + 1).sin_cos();
                    line(p + (a1 * c0 + a2 * s0) * size, p + (a1 * c1 + a2 * s1) * size, c);
                }
            }
            GizmoMode::Scale => {
                for i in 0..3 {
                    let a = axes[i];
                    let b = axes[(i + 1) % 3];
                    let on = ax & (1 << i) != 0;
                    let r = 0.08 * size;
                    let s1 = axes[(i + 1) % 3] * r;
                    let s2 = axes[(i + 2) % 3] * r;
                    let ar = a * r;
                    // A handle on each end where one side is scaled alone.
                    let two = self.extent.is_some();
                    for neg in [false, true] {
                        if neg && !two {
                            break;
                        }
                        let lit = on && (!two || ax != (1 << i) || ax_neg == neg);
                        let c = if lit { YELLOW } else { cols[i] };
                        let a = if neg { a * -1. } else { a };
                        line(p, p + a * size, c);
                        let e = p + a * (1.15 * size);
                        for (u, v) in [(s1, s2), (s2, ar), (ar, s1)] {
                            line(e + u + v, e + u - v, c);
                            line(e - u + v, e - u - v, c);
                        }
                    }
                    let tri = |k: f32| (p + a * (k * size), p + b * (k * size));
                    let (i0, i1) = tri(0.7);
                    line(i0, i1, lit(axis::XYZ, cols[i]));
                    let (o0, o1) = tri(1.0);
                    let bits = (1 << i) | (1 << ((i + 1) % 3));
                    line(o0, o1, if ax == bits { YELLOW } else { cols[i] });
                }
            }
        }
    }
}

/// How high above a model's lowest point it stands on the ground: at its origin where that is
/// near the bottom, as most props are made and as CodeWalker puts them (a tree's roots go into
/// the ground), else at its lowest point, so one centred on its origin does not sink in halfway.
/// `low` and `high` are the box's reach from the origin along z, as it is turned.
pub fn ground_offset(low: f32, high: f32) -> f32 {
    let tall = high - low;
    if !(tall > 0. && tall.is_finite()) || low.abs() <= tall * 0.25 { 0. } else { -low }
}

/// The ground for something at height `z`, as CodeWalker's snapping looks for it: what is just
/// below or a step up first, and only from higher up when there is nothing, so a roof or bridge
/// overhead is not taken for the ground. `probe` gives the height of the first surface below a
/// height, within a distance.
pub fn find_ground(z: f32, mut probe: impl FnMut(f32, f32) -> Option<f32>) -> Option<f32> {
    const STEP: f32 = 3.1;
    let near = probe(z + 1., 200.);
    if near.is_some_and(|g| z - g <= STEP) {
        return near;
    }
    probe(z + STEP, 200.).or_else(|| [10., 60.].into_iter().find_map(|up| probe(z + up, up)))
}

/// Zeroes the components a single-axis drag does not move.
fn mask(v: &mut Vec3, ax: u8) {
    match ax {
        axis::X => (v.y, v.z) = (0., 0.),
        axis::Y => (v.x, v.z) = (0., 0.),
        axis::Z => (v.x, v.y) = (0., 0.),
        _ => {}
    }
}

/// The plane a move or scale drag follows: the handle's axes, or for one axis the side axis most
/// across the view, or the screen plane for all three.
fn plane_for(ax: u8, cdir: Vec3) -> (Vec3, Vec3) {
    match ax {
        axis::XY => (UNIT[0], UNIT[1]),
        axis::XZ => (UNIT[0], UNIT[2]),
        axis::YZ => (UNIT[1], UNIT[2]),
        axis::X | axis::Y | axis::Z => {
            let cur = ax.trailing_zeros() as usize;
            let side = (0..3)
                .filter(|&i| i != cur)
                .min_by(|&a, &b| cdir.dot(UNIT[a]).abs().total_cmp(&cdir.dot(UNIT[b]).abs()))
                .unwrap_or(0);
            (UNIT[cur], UNIT[side])
        }
        _ => {
            let up =
                if cdir.dot(UNIT[1]).abs() > cdir.dot(UNIT[2]).abs() { UNIT[1] } else { UNIT[2] };
            let d = cdir.cross(up).normalize();
            (d, cdir.cross(d).normalize())
        }
    }
}

/// Three circles around a point, one per axis plane, as a sphere's outline.
pub fn sphere_lines(c: [f32; 3], r: f32, col: u32, out: &mut Vec<LineVertex>) {
    const N: usize = 32;
    for axis in 0..3 {
        let at = |k: usize| {
            let (s, co) = (k as f32 / N as f32 * std::f32::consts::TAU).sin_cos();
            let (a, b) = (co * r, s * r);
            let o = match axis {
                0 => [a, b, 0.],
                1 => [a, 0., b],
                _ => [0., a, b],
            };
            LineVertex { position: [c[0] + o[0], c[1] + o[1], c[2] + o[2]], colour: col }
        };
        for k in 0..N {
            out.push(at(k));
            out.push(at(k + 1));
        }
    }
}

/// Appends a box's twelve edges, transformed by a world matrix.
pub fn box_lines(m: &crate::Mat4, mn: Vec3, mx: Vec3, colour: u32, out: &mut Vec<LineVertex>) {
    let c = |i: u32| {
        m.transform_point(Vec3::new(
            if i & 1 != 0 { mx.x } else { mn.x },
            if i & 2 != 0 { mx.y } else { mn.y },
            if i & 4 != 0 { mx.z } else { mn.z },
        ))
    };
    for (a, b) in [
        (0, 1),
        (2, 3),
        (4, 5),
        (6, 7),
        (0, 2),
        (1, 3),
        (4, 6),
        (5, 7),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ] {
        out.push(LineVertex { position: c(a).to_array(), colour });
        out.push(LineVertex { position: c(b).to_array(), colour });
    }
}

/// An entity's placement as the widget moves it.
pub fn entity_transform(f: &crate::EntityFields, is_mlo: bool) -> Transform {
    let [x, y, z, w] = f.rotation;
    let s = if f.scale_xy == 0. || f.scale_z == 0. {
        Vec3::new(1., 1., 1.)
    } else {
        Vec3::new(f.scale_xy, f.scale_xy, f.scale_z)
    };
    Transform {
        position: Vec3::from_array(f.position),
        // Map entities store the inverse rotation; interior instances store it as is.
        rotation: if is_mlo { [x, y, z, w] } else { [x, y, z, -w] },
        scale: s,
    }
}

/// Writes a placement back into an entity's stored fields.
pub fn apply_transform(f: &mut crate::EntityFields, t: &Transform, is_mlo: bool) {
    let [x, y, z, w] = t.rotation;
    f.position = t.position.to_array();
    f.rotation = if is_mlo { [x, y, z, w] } else { [x, y, z, -w] };
    // The game keeps one scale for X and Y.
    f.scale_xy = if (t.scale.x - f.scale_xy).abs() > 1e-6 { t.scale.x } else { t.scale.y };
    f.scale_z = t.scale.z;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Camera, Transform) {
        let cam =
            Camera { position: Vec3::new(0., -10., 0.), pitch: 0., yaw: 0., ..Default::default() };
        let t = Transform {
            position: Vec3::new(0., 0., 0.),
            rotation: [0., 0., 0., 1.],
            scale: Vec3::new(1., 1., 1.),
        };
        (cam, t)
    }

    #[test]
    fn a_scale_handle_moves_its_own_side_and_leaves_the_other() {
        let (cam, t) = setup();
        let h = 900.;
        for neg in [false, true] {
            let mut g = Gizmo::new();
            g.mode = GizmoMode::Scale;
            // A box 2 m to the back of the widget and 4 m to the front, along x.
            g.extent = Some((Vec3::new(2., 1., 1.), Vec3::new(4., 1., 1.)));
            let size = g.world_size(&cam, h, t.position);
            let sign = if neg { -1. } else { 1. };
            let at = |x: f32| (Vec3::new(x, 0., 0.) - cam.position).normalize();
            assert!(g.begin(&cam, h, (cam.position, at(sign * 0.8 * size)), &t));
            assert_eq!((g.hovered, g.hovered_neg), (axis::X, neg));
            // Pull that side 3 m outwards: 6 m long becomes 9.
            let out = g.drag(&cam, (cam.position, at(sign * (0.8 * size + 3.)))).expect("scaled");
            assert!((out.scale.x - 1.5).abs() < 1e-3, "{:?}", out.scale);
            assert_eq!((out.scale.y, out.scale.z), (1., 1.));
            let (lo, hi) = (out.position.x - 2. * out.scale.x, out.position.x + 4. * out.scale.x);
            let want = if neg { (-5., 4.) } else { (-2., 7.) };
            assert!((lo - want.0).abs() < 1e-3 && (hi - want.1).abs() < 1e-3, "{lo} {hi}");
        }
    }

    #[test]
    fn move_along_x() {
        let (cam, t) = setup();
        let mut g = Gizmo::new();
        g.mode = GizmoMode::Move;
        let h = 900.;
        let size = g.world_size(&cam, h, t.position);
        // Aim at the middle of the X arrow.
        let target = Vec3::new(0.7 * size, 0., 0.);
        let dir = (target - cam.position).normalize();
        assert!(g.begin(&cam, h, (cam.position, dir), &t));
        assert_eq!(g.hovered, axis::X);
        let target2 = Vec3::new(0.7 * size + 2., 0., 0.5);
        let dir2 = (target2 - cam.position).normalize();
        let out = g.drag(&cam, (cam.position, dir2)).expect("moved");
        assert!((out.position.x - 2.).abs() < 1e-3, "{:?}", out.position);
        assert_eq!(out.position.z, 0.);
    }

    /// A move along the X arrow by each of `by` metres in turn, in one drag.
    fn drag_x(g: &mut Gizmo, cam: &Camera, t: &Transform, by: &[f32]) -> Vec<Option<Transform>> {
        let h = 900.;
        g.mode = GizmoMode::Move;
        let a = qrotate(g.orientation(t), UNIT[0]);
        let from = t.position + a * (0.7 * g.world_size(cam, h, t.position));
        let ray = |b: f32| (cam.position, (from + a * b - cam.position).normalize());
        assert!(g.begin(cam, h, ray(0.), t));
        assert_eq!(g.hovered, axis::X);
        by.iter().map(|&b| g.drag(cam, ray(b))).collect()
    }

    #[test]
    fn the_grid_takes_the_dragged_axis_only() {
        let (cam, mut t) = setup();
        t.position = Vec3::new(0.3, 0.2, 0.4);
        let mut g = Gizmo::new();
        g.world_space = true;
        g.snap.0 = 1.;
        let out = drag_x(&mut g, &cam, &t, &[0., 1.9])[1].expect("moved").position;
        assert!((out.x - 2.).abs() < 1e-3, "{out:?}");
        assert!((out.y - 0.2).abs() < 1e-3 && (out.z - 0.4).abs() < 1e-3, "{out:?}");
    }

    #[test]
    fn turned_axes_move_in_grid_steps() {
        let (cam, mut t) = setup();
        t.rotation = qaxis_angle(UNIT[2], 0.5);
        let mut g = Gizmo::new();
        g.snap.0 = 0.5;
        let out = drag_x(&mut g, &cam, &t, &[1.1])[0].expect("moved").position;
        assert!((out - qrotate(t.rotation, UNIT[0])).length() < 1e-3, "{out:?}");
    }

    #[test]
    fn a_click_does_not_move_and_a_drag_can_go_back() {
        let (cam, mut t) = setup();
        t.position.x = 0.3;
        let mut g = Gizmo::new();
        g.world_space = true;
        g.snap.0 = 1.;
        assert_eq!(drag_x(&mut g, &cam, &t, &[0.]), [None]);
        // From on the grid, one square over and back.
        t.position.x = 0.;
        let out = drag_x(&mut g, &cam, &t, &[1.1, 0.1]);
        assert!((out[0].expect("moved").position.x - 1.).abs() < 1e-3);
        assert!(out[1].expect("back").position.x.abs() < 1e-3);
    }

    #[test]
    fn a_snapped_turn_can_go_back() {
        let (cam, t) = setup();
        let mut g = Gizmo::new();
        g.mode = GizmoMode::Rotate;
        g.snap.1 = 10.;
        let h = 900.;
        let r = 0.75 * g.world_size(&cam, h, t.position);
        let ray = |deg: f32| {
            let (s, c) = deg.to_radians().sin_cos();
            (cam.position, (Vec3::new(r * c, 0., r * s) - cam.position).normalize())
        };
        assert!(g.begin(&cam, h, ray(0.), &t));
        let x = qrotate(g.drag(&cam, ray(12.)).expect("turned").rotation, UNIT[0]);
        assert!((x.z.abs().asin().to_degrees() - 10.).abs() < 0.1, "{x:?}");
        assert_eq!(g.drag(&cam, ray(2.)), Some(t));
    }

    #[test]
    fn ground_is_the_floor_not_the_roof() {
        // A floor at 0, a roof at 8 and a basement at -4.
        let floors = |list: &'static [f32]| {
            move |from: f32, max: f32| {
                list.iter().copied().filter(|&f| f <= from && from - f <= max).reduce(f32::max)
            }
        };
        let house = floors(&[-4., 0., 8.]);
        assert_eq!(find_ground(0.5, house), Some(0.));
        // Under a slope the drag ran into, with the basement below it.
        assert_eq!(find_ground(-0.5, house), Some(0.));
        assert_eq!(find_ground(-2.5, house), Some(-4.));
        assert_eq!(find_ground(6., house), Some(8.));
        assert_eq!(find_ground(-30., floors(&[0.])), Some(0.));
        assert_eq!(find_ground(0., floors(&[])), None);
    }

    #[test]
    fn stands_on_its_origin_or_its_lowest_point() {
        assert_eq!(ground_offset(0., 2.), 0.);
        // A tree's roots, a crate centred on its origin, a box without a size.
        assert_eq!(ground_offset(-1., 12.), 0.);
        assert_eq!(ground_offset(-0.5, 0.5), 0.5);
        assert_eq!(ground_offset(0., 0.), 0.);
    }

    #[test]
    fn rotate_about_y_ring() {
        let (cam, t) = setup();
        let mut g = Gizmo::new();
        g.mode = GizmoMode::Rotate;
        let h = 900.;
        let size = g.world_size(&cam, h, t.position);
        // The Y ring lies in the XZ plane, facing the camera.
        let r = 0.75 * size;
        let dir = (Vec3::new(r, 0., 0.) - cam.position).normalize();
        assert!(g.begin(&cam, h, (cam.position, dir), &t));
        assert_eq!(g.hovered, axis::Y);
        let dir2 = (Vec3::new(0., 0., r) - cam.position).normalize();
        let out = g.drag(&cam, (cam.position, dir2)).expect("turned");
        let x = qrotate(out.rotation, UNIT[0]);
        assert!(x.z.abs() > 0.99, "{x:?}");
    }
}
