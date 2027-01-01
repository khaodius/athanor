//! A free-flying camera in the game's Z-up world.

use crate::math::{Frustum, Mat4, Vec3};

/// How the camera projects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Projection {
    #[default]
    Perspective,
    /// Parallel rays along the view direction.
    Orthographic,
    /// Straight down, parallel, north up: CodeWalker's 2D map.
    Map,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub position: Vec3,
    /// Radians about Z, 0 looking along +Y.
    pub yaw: f32,
    /// Radians up from the horizon.
    pub pitch: f32,
    pub fov_y: f32,
    pub near: f32,
    pub far: f32,
    pub projection: Projection,
    /// Metres the view spans vertically in the orthographic and map projections.
    pub ortho_height: f32,
}

impl Default for Camera {
    fn default() -> Self {
        // Legion Square, looking north.
        Self {
            position: Vec3::new(195.0, -933.0, 45.0),
            yaw: 0.0,
            pitch: -0.15,
            fov_y: 1.0,
            near: 0.5,
            far: 12_000.0,
            projection: Projection::Perspective,
            ortho_height: 200.0,
        }
    }
}

impl Camera {
    pub fn forward(&self) -> Vec3 {
        if self.projection == Projection::Map {
            return Vec3::new(0., 0., -1.);
        }
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        Vec3::new(-sy * cp, cy * cp, sp)
    }

    pub fn right(&self) -> Vec3 {
        if self.projection == Projection::Map {
            return Vec3::new(1., 0., 0.);
        }
        let (sy, cy) = self.yaw.sin_cos();
        Vec3::new(cy, sy, 0.)
    }

    pub fn look(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw = (self.yaw + dyaw).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + dpitch).clamp(-1.55, 1.55);
    }

    /// The view's up direction.
    pub fn up(&self) -> Vec3 {
        self.right().cross(self.forward())
    }

    /// Moves by `(right, forward, up)` in metres, relative to the view. On the map, forward is
    /// north and up zooms out.
    pub fn fly(&mut self, d: Vec3) {
        if self.projection == Projection::Map {
            self.position = self.position + Vec3::new(d.x, d.y, 0.);
            self.ortho_height = (self.ortho_height * (1. + d.z * 0.01)).clamp(10., 20_000.);
            return;
        }
        self.position = self.position + self.right() * d.x + self.forward() * d.y + Vec3::Z * d.z;
    }

    pub fn view(&self) -> Mat4 {
        match self.projection {
            // From high above so the whole height of the world is in range.
            Projection::Map => Mat4::look_to(
                Vec3::new(self.position.x, self.position.y, 5000.),
                self.forward(),
                Vec3::new(0., 1., 0.),
            ),
            _ => Mat4::look_to(self.position, self.forward(), Vec3::Z),
        }
    }

    /// The projection, with reversed depth: near is 1 and far is 0, which with a float depth
    /// buffer keeps precision even across distance and stops distant coplanar surfaces from
    /// fighting.
    pub fn projection(&self, aspect: f32) -> Mat4 {
        let mut m = self.projection_forward(aspect);
        // z' = w - z.
        for c in 0..4 {
            m.0[2][c] = m.0[3][c] - m.0[2][c];
        }
        m
    }

    fn projection_forward(&self, aspect: f32) -> Mat4 {
        match self.projection {
            Projection::Perspective => Mat4::perspective(self.fov_y, aspect, self.near, self.far),
            Projection::Orthographic => Mat4::orthographic(
                self.ortho_height * aspect,
                self.ortho_height,
                -self.far,
                self.far,
            ),
            Projection::Map => {
                Mat4::orthographic(self.ortho_height * aspect, self.ortho_height, 1., 10_000.)
            }
        }
    }

    /// The ray through a point of the view in normalized coordinates (-1..1, y up): its origin
    /// and unit direction.
    pub fn ray(&self, aspect: f32, nx: f32, ny: f32) -> (Vec3, Vec3) {
        let (f, r, u) = (self.forward(), self.right(), self.up());
        match self.projection {
            Projection::Perspective => {
                let h = (self.fov_y * 0.5).tan();
                (self.position, (f + r * (nx * h * aspect) + u * (ny * h)).normalize())
            }
            Projection::Orthographic => {
                let half = self.ortho_height * 0.5;
                let o = self.position + r * (nx * half * aspect) + u * (ny * half) - f * self.far;
                (o, f)
            }
            Projection::Map => {
                let half = self.ortho_height * 0.5;
                let o = Vec3::new(
                    self.position.x + nx * half * aspect,
                    self.position.y + ny * half,
                    5000.,
                );
                (o, f)
            }
        }
    }

    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        self.projection(aspect).mul(&self.view())
    }

    pub fn frustum(&self, aspect: f32) -> Frustum {
        Frustum::from_matrix(&self.view_projection(aspect))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversed_depth_and_culling() {
        let c = Camera { position: Vec3::ZERO, yaw: 0., pitch: 0., ..Default::default() };
        let vp = c.view_projection(1.5);
        let depth = |p: Vec3| {
            let m = &vp.0;
            let z = m[2][0] * p.x + m[2][1] * p.y + m[2][2] * p.z + m[2][3];
            let w = m[3][0] * p.x + m[3][1] * p.y + m[3][2] * p.z + m[3][3];
            z / w
        };
        assert!((depth(Vec3::new(0., c.near, 0.)) - 1.).abs() < 1e-4);
        assert!(depth(Vec3::new(0., c.far, 0.)).abs() < 1e-4);
        let f = c.frustum(1.5);
        assert!(f.sphere(Vec3::new(0., 100., 0.), 1.));
        assert!(!f.sphere(Vec3::new(0., -100., 0.), 1.));
        assert!(!f.sphere(Vec3::new(0., c.far + 100., 0.), 1.));
    }
}
