//! Audio placements: the ambient zones, ambient rules and static emitters of the game's
//! `.dat151.rel` files, placed as CodeWalker places them.

use athanor_formats::rel::RelFile;
use athanor_game::{FileKind, GameFs};

use crate::math::Vec3;

const STATIC_EMITTER: u8 = 6;
const AMBIENT_ZONE: u8 = 37;
const AMBIENT_RULE: u8 = 38;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioKind {
    AmbientZone,
    AmbientRule,
    StaticEmitter,
}

impl AudioKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::AmbientZone => "Ambient Zone",
            Self::AmbientRule => "Ambient Rule",
            Self::StaticEmitter => "Static Emitter",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Box,
    Sphere,
    Line,
}

/// One placed volume: a box `min..max` turned by `rotation` about `position`, or a sphere.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Volume {
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub radius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioPlacement {
    pub kind: AudioKind,
    pub name: u32,
    pub shape: Shape,
    pub inner: Volume,
    pub outer: Volume,
    pub flags: u32,
    /// Zones: the rule count. Rules and emitters: the child sound.
    pub sound: u32,
    pub rules: u8,
    /// Emitters: the radio station. Rules: the category.
    pub extra: u32,
    /// Start and end, in minutes of the day; both 0 for always.
    pub minutes: (u16, u16),
}

impl AudioPlacement {
    /// The volume picked and moved: the inner one, unless it is flat (CodeWalker then uses the
    /// outer box).
    pub fn hit_volume(&self) -> Volume {
        let i = self.inner;
        let flat = i.max[0] == 0. || i.max[1] == 0. || i.max[2] == 0.;
        if self.shape != Shape::Sphere && flat { self.outer } else { i }
    }
}

fn f(d: &[u8], at: usize) -> f32 {
    d.get(at..at + 4).map_or(0., |b| f32::from_le_bytes(b.try_into().unwrap()))
}
fn u(d: &[u8], at: usize) -> u32 {
    d.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}
fn u16_(d: &[u8], at: usize) -> u16 {
    d.get(at..at + 2).map_or(0, |b| u16::from_le_bytes(b.try_into().unwrap()))
}
fn v3(d: &[u8], at: usize) -> [f32; 3] {
    [f(d, at), f(d, at + 4), f(d, at + 8)]
}

fn rot_z(deg: f32) -> [f32; 4] {
    let (s, c) = (deg.to_radians() * 0.5).sin_cos();
    [0., 0., s, c]
}

/// The rotation taking +Z onto `d`.
fn z_to(d: Vec3) -> [f32; 4] {
    let d = d.normalize();
    let z = Vec3::new(0., 0., 1.);
    let c = z.cross(d);
    let w = 1. + z.dot(d);
    if w < 1e-6 {
        return [1., 0., 0., 0.];
    }
    let l = (c.x * c.x + c.y * c.y + c.z * c.z + w * w).sqrt();
    [c.x / l, c.y / l, c.z / l, w / l]
}

fn sphere(position: [f32; 3], radius: f32) -> Volume {
    let r = radius;
    Volume { position, rotation: [0., 0., 0., 1.], min: [-r; 3], max: [r; 3], radius }
}

/// The placement an item describes, if it is one of the three placed kinds.
pub fn placement(name: u32, kind: u8, d: &[u8]) -> Option<AudioPlacement> {
    Some(match kind {
        AMBIENT_ZONE => {
            let shape = match d.get(8) {
                Some(1) => Shape::Sphere,
                Some(2) => Shape::Line,
                _ => Shape::Box,
            };
            let (oc, os) = (v3(d, 16), v3(d, 32));
            let half = os.map(|v| v * 0.5);
            let outer = Volume {
                position: oc,
                rotation: rot_z(u16_(d, 80) as f32),
                min: half.map(|v| -v),
                max: half,
                radius: os[0],
            };
            let (ic, is) = (v3(d, 96), v3(d, 112));
            let inner = match shape {
                Shape::Box => {
                    let h = is.map(|v| v * 0.5);
                    Volume {
                        position: ic,
                        rotation: rot_z(u16_(d, 160) as f32),
                        min: h.map(|v| -v),
                        max: h,
                        radius: 0.,
                    }
                }
                Shape::Sphere => sphere(ic, is[0]),
                Shape::Line => {
                    let dir = Vec3::from_array(is) - Vec3::from_array(ic);
                    Volume {
                        position: ic,
                        rotation: z_to(dir),
                        min: [-1., -1., 0.],
                        max: [1., 1., dir.length()],
                        radius: 0.,
                    }
                }
            };
            let outer = if shape == Shape::Sphere { sphere(ic, os[0]) } else { outer };
            AudioPlacement {
                kind: AudioKind::AmbientZone,
                name,
                shape,
                inner,
                outer,
                flags: u(d, 4),
                sound: 0,
                rules: d.get(230).copied().unwrap_or(0),
                extra: u(d, 208),
                minutes: (0, 0),
            }
        }
        AMBIENT_RULE | STATIC_EMITTER => {
            let rule = kind == AMBIENT_RULE;
            let p = v3(d, 16);
            let (min, max) = if rule { (f(d, 56), f(d, 60)) } else { (f(d, 28), f(d, 32)) };
            let min = if min == 0. { 1. } else { min };
            AudioPlacement {
                kind: if rule { AudioKind::AmbientRule } else { AudioKind::StaticEmitter },
                name,
                shape: Shape::Sphere,
                inner: sphere(p, min),
                outer: sphere(p, max),
                flags: u(d, 4),
                sound: if rule { u(d, 32) } else { u(d, 8) },
                rules: 0,
                extra: if rule { u(d, 36) } else { u(d, 12) },
                minutes: if rule { (u16_(d, 64), u16_(d, 66)) } else { (u16_(d, 80), u16_(d, 82)) },
            }
        }
        _ => return None,
    })
}

/// Every game-data file's placements, by file name.
pub fn load(fs: &GameFs) -> Vec<(String, Vec<AudioPlacement>)> {
    use rayon::prelude::*;
    let files: Vec<_> = fs.files_of(FileKind::Rel).map(|(_, f)| f).collect();
    let mut out: Vec<(String, Vec<AudioPlacement>)> = files
        .par_iter()
        .filter_map(|&f| {
            let rel = RelFile::parse(&fs.read(f)?)?;
            if rel.kind != 151 {
                return None;
            }
            let p: Vec<_> = rel.items().filter_map(|(h, k, d)| placement(h, k, d)).collect();
            (!p.is_empty()).then(|| (fs.name(f).into_owned(), p))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emitter_and_box_zone() {
        let mut d = vec![0u8; 96];
        d[0] = STATIC_EMITTER;
        for (i, v) in [10f32, 20., 30., 0., 50.].iter().enumerate() {
            d[16 + i * 4..20 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        let e = placement(7, STATIC_EMITTER, &d).unwrap();
        assert_eq!(e.inner.radius, 1.);
        assert_eq!(e.outer.radius, 50.);
        assert_eq!(e.inner.position, [10., 20., 30.]);

        let mut z = vec![0u8; 240];
        z[0] = AMBIENT_ZONE;
        for (i, v) in [4f32, 6., 8.].iter().enumerate() {
            z[112 + i * 4..116 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        z[160..162].copy_from_slice(&90u16.to_le_bytes());
        let p = placement(8, AMBIENT_ZONE, &z).unwrap();
        assert_eq!(p.shape, Shape::Box);
        assert_eq!(p.inner.max, [2., 3., 4.]);
        assert!((p.inner.rotation[2] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert_eq!(p.hit_volume(), p.inner);
    }
}
