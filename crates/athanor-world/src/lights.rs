//! A drawable's own lights (`LightAttributes`), placed in the drawable's space, as CodeWalker
//! reads them for its deferred lighting.

use athanor_formats::drawable::Drawable;
use athanor_formats::res::Block;

use crate::mesh::Rows;

/// Point, spot or capsule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LightKind {
    Point = 1,
    Spot = 2,
    Capsule = 4,
}

/// One light, in its drawable's space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightDef {
    pub position: [f32; 3],
    /// Where a spot points, or a capsule's axis.
    pub direction: [f32; 3],
    /// RGB × 2 × intensity / 255, as CodeWalker scales it.
    pub colour: [f32; 3],
    pub falloff: f32,
    pub falloff_exponent: f32,
    /// Radians.
    pub cone_inner: f32,
    pub cone_outer: f32,
    /// A capsule's length.
    pub extent: f32,
    pub kind: LightKind,
    /// Hours the light is on, one bit per hour; 0 means always.
    pub time_flags: u32,
    /// The light's flags: see [`LightDef::INTERIOR_ONLY`] and the rest.
    pub flags: u32,
    /// The culling plane's normal, in the drawable's space, and its offset: what lies past it
    /// is not lit, so a lamp does not shine through the wall behind it into the next room.
    pub cull_normal: [f32; 3],
    pub cull_offset: f32,
}

impl LightDef {
    /// Lights surfaces inside interiors only.
    pub const INTERIOR_ONLY: u32 = 1 << 0;
    /// Lights surfaces outside interiors only.
    pub const EXTERIOR_ONLY: u32 = 1 << 1;
    /// Gives no highlights.
    pub const NO_SPECULAR: u32 = 1 << 13;
    /// Only a corona: lights nothing.
    pub const CORONA_ONLY: u32 = 1 << 15;
    /// Its culling plane is used.
    pub const USE_CULL_PLANE: u32 = 1 << 18;

    /// On at `hour` (0 to 24)?
    pub fn on_at(&self, hour: f32) -> bool {
        let h = (hour as u32).min(23);
        self.time_flags & 0x00FF_FFFF == 0 || self.time_flags & (1 << h) != 0
    }
}

fn read(b: Block<'_>) -> Option<LightDef> {
    let kind = match b.u8(0x26) {
        1 => LightKind::Point,
        2 => LightKind::Spot,
        4 => LightKind::Capsule,
        _ => return None,
    };
    let intensity = b.f32(0x1C);
    let k = 2. * intensity / 255.;
    let (a, o) = (b.f32(0x8C), b.f32(0x90));
    let falloff = b.f32(0x2C);
    if falloff <= 0. {
        return None;
    }
    Some(LightDef {
        position: b.vec3(0x08),
        direction: b.vec3(0x74),
        colour: [b.u8(0x18) as f32 * k, b.u8(0x19) as f32 * k, b.u8(0x1A) as f32 * k],
        falloff,
        falloff_exponent: b.f32(0x30),
        cone_inner: a.min(o).to_radians(),
        cone_outer: a.max(o).to_radians(),
        extent: b.f32(0x94),
        kind,
        time_flags: b.u32(0x28),
        flags: b.u32(0x20),
        cull_normal: b.vec3(0x34),
        cull_offset: b.f32(0x40),
    })
}

fn apply(t: &Rows, p: [f32; 3], w: f32) -> [f32; 3] {
    std::array::from_fn(|r| t[r][0] * p[0] + t[r][1] * p[1] + t[r][2] * p[2] + t[r][3] * w)
}

/// The lights of a drawable (or, when it has none, its fragment's), each moved by the bone it
/// is attached to.
pub fn drawable_lights<'r>(
    d: &Drawable<'r>,
    fragment: impl Iterator<Item = Block<'r>>,
    pose: Option<&[Rows]>,
) -> Vec<LightDef> {
    let own: Vec<Block<'r>> = d.lights().collect();
    let blocks: Vec<Block<'r>> = if own.is_empty() { fragment.collect() } else { own };
    if blocks.is_empty() {
        return Vec::new();
    }
    let bones = crate::mesh::bone_transforms(d, pose);
    let tags: Vec<u16> =
        d.skeleton().map(|s| s.bones().map(|b| b.tag()).collect()).unwrap_or_default();
    blocks
        .into_iter()
        .filter_map(|b| {
            let mut l = read(b)?;
            let tag = b.u16(0x24);
            if let Some(t) =
                tags.iter().position(|&x| x == tag).and_then(|i| bones.as_ref()?.get(i))
            {
                l.position = apply(t, l.position, 1.);
                l.direction = apply(t, l.direction, 0.);
                l.cull_normal = apply(t, l.cull_normal, 0.);
            }
            Some(l)
        })
        .collect()
}
