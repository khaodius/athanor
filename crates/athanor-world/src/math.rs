//! Row-major 4x4 matrices for column vectors (`out = M * v`), as the shaders read them.

#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C, align(16))]
pub struct Mat4(pub [[f32; 4]; 4]);

impl Mat4 {
    pub const IDENTITY: Self =
        Self([[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.], [0., 0., 0., 1.]]);

    #[inline]
    pub fn mul(&self, o: &Self) -> Self {
        let (a, b) = (&self.0, &o.0);
        let mut r = [[0f32; 4]; 4];
        for i in 0..4 {
            for j in 0..4 {
                r[i][j] =
                    a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j] + a[i][3] * b[3][j];
            }
        }
        Self(r)
    }

    /// Right-handed perspective looking down -Z, depth 0 (near) to 1 (far).
    pub fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> Self {
        let f = 1.0 / (fov_y * 0.5).tan();
        let q = far / (near - far);
        Self([[f / aspect, 0., 0., 0.], [0., f, 0., 0.], [0., 0., q, near * q], [0., 0., -1., 0.]])
    }

    /// An orthographic projection `width` × `height` metres across, depth `near..far` to 0..1.
    pub fn orthographic(width: f32, height: f32, near: f32, far: f32) -> Self {
        let q = 1. / (near - far);
        Self([
            [2. / width, 0., 0., 0.],
            [0., 2. / height, 0., 0.],
            [0., 0., q, near * q],
            [0., 0., 0., 1.],
        ])
    }

    pub fn translation(x: f32, y: f32, z: f32) -> Self {
        Self([[1., 0., 0., x], [0., 1., 0., y], [0., 0., 1., z], [0., 0., 0., 1.]])
    }

    pub fn rotation_x(a: f32) -> Self {
        let (s, c) = a.sin_cos();
        Self([[1., 0., 0., 0.], [0., c, -s, 0.], [0., s, c, 0.], [0., 0., 0., 1.]])
    }

    pub fn rotation_y(a: f32) -> Self {
        let (s, c) = a.sin_cos();
        Self([[c, 0., s, 0.], [0., 1., 0., 0.], [-s, 0., c, 0.], [0., 0., 0., 1.]])
    }

    pub fn rotation_z(a: f32) -> Self {
        let (s, c) = a.sin_cos();
        Self([[c, -s, 0., 0.], [s, c, 0., 0.], [0., 0., 1., 0.], [0., 0., 0., 1.]])
    }
}

impl Mat4 {
    /// A right-handed view matrix looking from `eye` along `forward`, with `up` (Z for the game).
    pub fn look_to(eye: Vec3, forward: Vec3, up: Vec3) -> Self {
        let f = forward.normalize();
        let s = f.cross(up).normalize();
        let u = s.cross(f);
        Self([
            [s.x, s.y, s.z, -s.dot(eye)],
            [u.x, u.y, u.z, -u.dot(eye)],
            [-f.x, -f.y, -f.z, f.dot(eye)],
            [0., 0., 0., 1.],
        ])
    }

    /// Translation, rotation (quaternion `x, y, z, w`) and scale, for column vectors.
    pub fn from_trs(t: Vec3, q: [f32; 4], s: Vec3) -> Self {
        let [x, y, z, w] = q;
        let (xx, yy, zz) = (x * x, y * y, z * z);
        let (xy, xz, yz, wx, wy, wz) = (x * y, x * z, y * z, w * x, w * y, w * z);
        Self([
            [(1. - 2. * (yy + zz)) * s.x, 2. * (xy - wz) * s.y, 2. * (xz + wy) * s.z, t.x],
            [2. * (xy + wz) * s.x, (1. - 2. * (xx + zz)) * s.y, 2. * (yz - wx) * s.z, t.y],
            [2. * (xz - wy) * s.x, 2. * (yz + wx) * s.y, (1. - 2. * (xx + yy)) * s.z, t.z],
            [0., 0., 0., 1.],
        ])
    }

    #[inline]
    pub fn transform_point(&self, p: Vec3) -> Vec3 {
        let m = &self.0;
        Vec3::new(
            m[0][0] * p.x + m[0][1] * p.y + m[0][2] * p.z + m[0][3],
            m[1][0] * p.x + m[1][1] * p.y + m[1][2] * p.z + m[1][3],
            m[2][0] * p.x + m[2][1] * p.y + m[2][2] * p.z + m[2][3],
        )
    }

    /// Inverse of any invertible matrix; the identity for one that is not.
    pub fn inverse(&self) -> Self {
        // Gauss-Jordan with partial pivoting, in doubles: a projection spans many magnitudes.
        let mut a: [[f64; 8]; 4] = std::array::from_fn(|i| {
            std::array::from_fn(
                |j| if j < 4 { self.0[i][j] as f64 } else { (j - 4 == i) as u8 as f64 },
            )
        });
        for c in 0..4 {
            let p = (c..4).max_by(|&x, &y| a[x][c].abs().total_cmp(&a[y][c].abs())).unwrap();
            if a[p][c].abs() < 1e-300 {
                return Self::IDENTITY;
            }
            a.swap(c, p);
            let d = a[c][c];
            a[c].iter_mut().for_each(|v| *v /= d);
            let row = a[c];
            for (r, line) in a.iter_mut().enumerate() {
                if r != c {
                    let k = line[c];
                    line.iter_mut().zip(row).for_each(|(v, o)| *v -= k * o);
                }
            }
        }
        Self(std::array::from_fn(|i| std::array::from_fn(|j| a[i][j + 4] as f32)))
    }

    /// The largest axis scale, for transforming sphere radii.
    pub fn max_scale(&self) -> f32 {
        let m = &self.0;
        let c = |j: usize| (m[0][j] * m[0][j] + m[1][j] * m[1][j] + m[2][j] * m[2][j]).sqrt();
        c(0).max(c(1)).max(c(2))
    }

    /// Inverse of an affine transform (rotation, scale, translation).
    pub fn inverse_affine(&self) -> Self {
        let m = &self.0;
        let (a, b, c) = (m[0][0], m[0][1], m[0][2]);
        let (d, e, f) = (m[1][0], m[1][1], m[1][2]);
        let (g, h, i) = (m[2][0], m[2][1], m[2][2]);
        let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
        let inv = if det.abs() > 1e-20 { 1. / det } else { 0. };
        let r = [
            [(e * i - f * h) * inv, (c * h - b * i) * inv, (b * f - c * e) * inv],
            [(f * g - d * i) * inv, (a * i - c * g) * inv, (c * d - a * f) * inv],
            [(d * h - e * g) * inv, (b * g - a * h) * inv, (a * e - b * d) * inv],
        ];
        let t = [m[0][3], m[1][3], m[2][3]];
        let it: [f32; 3] =
            std::array::from_fn(|k| -(r[k][0] * t[0] + r[k][1] * t[1] + r[k][2] * t[2]));
        Self([
            [r[0][0], r[0][1], r[0][2], it[0]],
            [r[1][0], r[1][1], r[1][2], it[1]],
            [r[2][0], r[2][1], r[2][2], it[2]],
            [0., 0., 0., 1.],
        ])
    }

    /// Transforms a direction (no translation).
    #[inline]
    pub fn transform_dir(&self, v: Vec3) -> Vec3 {
        let m = &self.0;
        Vec3::new(
            m[0][0] * v.x + m[0][1] * v.y + m[0][2] * v.z,
            m[1][0] * v.x + m[1][1] * v.y + m[1][2] * v.z,
            m[2][0] * v.x + m[2][1] * v.y + m[2][2] * v.z,
        )
    }

    pub fn transpose(&self) -> Self {
        Self(std::array::from_fn(|i| std::array::from_fn(|j| self.0[j][i])))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3 { x: 0., y: 0., z: 0. };
    pub const Z: Vec3 = Vec3 { x: 0., y: 0., z: 1. };

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub const fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }

    pub const fn from_array(a: [f32; 3]) -> Self {
        Self { x: a[0], y: a[1], z: a[2] }
    }

    #[inline]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[inline]
    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    #[inline]
    pub fn length(self) -> f32 {
        self.dot(self).sqrt()
    }

    #[inline]
    pub fn normalize(self) -> Self {
        let l = self.length();
        if l > 0. { self * (1. / l) } else { self }
    }

    #[inline]
    pub const fn splat(v: f32) -> Self {
        Self { x: v, y: v, z: v }
    }

    #[inline]
    pub fn min(self, o: Self) -> Self {
        Self::new(self.x.min(o.x), self.y.min(o.y), self.z.min(o.z))
    }

    #[inline]
    pub fn max(self, o: Self) -> Self {
        Self::new(self.x.max(o.x), self.y.max(o.y), self.z.max(o.z))
    }

    #[inline]
    pub fn abs(self) -> Self {
        Self::new(self.x.abs(), self.y.abs(), self.z.abs())
    }

    #[inline]
    pub fn max_element(self) -> f32 {
        self.x.max(self.y).max(self.z)
    }

    /// Each component clamped between `lo`'s and `hi`'s.
    #[inline]
    pub fn clamp(self, lo: Self, hi: Self) -> Self {
        self.max(lo).min(hi)
    }

    #[inline]
    pub fn distance(self, o: Self) -> f32 {
        (self - o).length()
    }
}

impl std::ops::Add for Vec3 {
    type Output = Vec3;
    #[inline]
    fn add(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl std::ops::Sub for Vec3 {
    type Output = Vec3;
    #[inline]
    fn sub(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

impl std::ops::Mul<f32> for Vec3 {
    type Output = Vec3;
    #[inline]
    fn mul(self, s: f32) -> Vec3 {
        Vec3::new(self.x * s, self.y * s, self.z * s)
    }
}

/// The product `a b` of two quaternions `(x, y, z, w)`: `b`'s rotation, then `a`'s.
pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

/// A quaternion's conjugate: the inverse rotation of a unit quaternion.
pub fn quat_conj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// Six planes `(n, d)` with `n . p + d >= 0` inside, from a view-projection matrix.
#[derive(Debug, Clone, Copy)]
pub struct Frustum {
    planes: [[f32; 4]; 6],
    /// What lies within this of the point is in too; see [`Self::with_reach`].
    reach: Option<(Vec3, f32)>,
}

impl Frustum {
    pub fn from_matrix(m: &Mat4) -> Self {
        let r = &m.0;
        let row = |i: usize| r[i];
        let add = |a: [f32; 4], b: [f32; 4], s: f32| std::array::from_fn(|k| a[k] + s * b[k]);
        let mut planes = [
            add(row(3), row(0), 1.),
            add(row(3), row(0), -1.),
            add(row(3), row(1), 1.),
            add(row(3), row(1), -1.),
            row(2), // depth 0..1: near is z >= 0
            add(row(3), row(2), -1.),
        ];
        for p in &mut planes {
            let l = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
            if l > 0. {
                for v in p.iter_mut() {
                    *v /= l;
                }
            }
        }
        Self { planes, reach: None }
    }

    /// The same view, with everything within `range` of `p` in it whichever way it lies: what
    /// is out of sight still casts shadows and shows in reflections.
    pub fn with_reach(self, p: Vec3, range: f32) -> Self {
        Self { reach: (range > 0.).then_some((p, range)), ..self }
    }

    #[inline]
    pub fn sphere(&self, c: Vec3, r: f32) -> bool {
        self.planes.iter().all(|p| p[0] * c.x + p[1] * c.y + p[2] * c.z + p[3] >= -r)
            || self.reaches(c, r)
    }

    /// Whether a sphere is in only or also for lying within reach of the point.
    #[inline]
    pub fn reaches(&self, c: Vec3, r: f32) -> bool {
        self.reach.is_some_and(|(p, range)| {
            let d = c - p;
            d.dot(d) <= (range + r) * (range + r)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(m: &Mat4, v: [f32; 4]) -> [f32; 4] {
        std::array::from_fn(|i| (0..4).map(|j| m.0[i][j] * v[j]).sum())
    }

    #[test]
    fn perspective_maps_near_and_far_to_zero_and_one() {
        let p = Mat4::perspective(1.0, 1.5, 0.1, 100.0);
        let n = apply(&p, [0., 0., -0.1, 1.]);
        let f = apply(&p, [0., 0., -100., 1.]);
        assert!((n[2] / n[3]).abs() < 1e-5);
        assert!((f[2] / f[3] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn view_and_frustum() {
        let eye = Vec3::new(0., -10., 0.);
        let v = Mat4::look_to(eye, Vec3::new(0., 1., 0.), Vec3::Z);
        let p = Mat4::perspective(1.0, 1.0, 0.1, 1000.);
        let f = Frustum::from_matrix(&p.mul(&v));
        assert!(f.sphere(Vec3::ZERO, 1.0));
        assert!(!f.sphere(Vec3::new(0., -20., 0.), 1.0), "behind the camera");
        let t = Mat4::from_trs(Vec3::new(1., 2., 3.), [0., 0., 0., 1.], Vec3::new(2., 2., 2.));
        assert_eq!(t.transform_point(Vec3::new(1., 0., 0.)), Vec3::new(3., 2., 3.));
        let q = [0., 0., (0.5f32).sin(), (0.5f32).cos()];
        let m = Mat4::from_trs(Vec3::new(5., -3., 2.), q, Vec3::new(1.5, 1.5, 2.));
        let p = Vec3::new(0.3, -0.7, 1.1);
        let back = m.inverse_affine().transform_point(m.transform_point(p));
        assert!((back - p).length() < 1e-4);
    }

    #[test]
    fn identity_is_neutral() {
        let r = Mat4::rotation_y(0.7).mul(&Mat4::rotation_x(0.3));
        assert_eq!(r.mul(&Mat4::IDENTITY), r);
    }
}
