//! Grass batch editing, as CodeWalker's grass brush does it: instances painted onto the ground
//! around the mouse, erased within a sphere, and big batches split into smaller ones. Instance
//! positions are quantized into the batch's box, so every change to the box requantizes them.

use athanor_formats::map_write::GrassBatchFields;

use crate::math::Vec3;

/// Half the size of the box each instance blocks, so painting does not stack instances.
const BLOCK: f32 = 0.3;

/// The brush's settings: CodeWalker's grass panel and its defaults.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GrassBrush {
    pub radius: f32,
    /// Rays cast per stroke; each that lands on open ground makes an instance.
    pub density: u32,
    pub colour: [u8; 3],
    pub ao: u8,
    pub scale: u8,
    pub pad: [u8; 3],
    /// Each instance's scale picked between half the brush's and the brush's.
    pub random_scale: bool,
}

impl Default for GrassBrush {
    fn default() -> Self {
        Self {
            radius: 5.,
            density: 28,
            colour: [255; 3],
            ao: 255,
            scale: 255,
            pad: [0; 3],
            random_scale: false,
        }
    }
}

/// A new, empty batch with CodeWalker's defaults.
pub fn new_batch(archetype: u32) -> GrassBatchFields {
    GrassBatchFields {
        archetype,
        lod_dist: 120,
        lod_fade_start_dist: 15.,
        lod_inst_fade_range: 0.75,
        orient_to_terrain: 1.,
        scale_range: [0.3, 0.2, 0.7],
        ..Default::default()
    }
}

/// A small, fast random source for brush scatter.
#[derive(Debug, Clone)]
pub struct Scatter(u64);

impl Scatter {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        // xorshift64*.
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in `[lo, hi)`.
    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        let u = (self.next() >> 40) as f32 / (1u64 << 24) as f32;
        lo + (hi - lo) * u
    }
}

/// The points a stroke casts its rays down from: CodeWalker's scatter over the brush square,
/// pulled in where both offsets are set, 2 m above the point under the mouse.
pub fn stroke_origins(centre: Vec3, brush: &GrassBrush, rng: &mut Scatter) -> Vec<Vec3> {
    let r = brush.radius;
    (0..brush.density)
        .map(|_| {
            let (mut x, mut y) = (rng.range(-r, r), rng.range(-r, r));
            if x != 0. && y != 0. {
                x *= std::f32::consts::FRAC_1_SQRT_2;
                y *= std::f32::consts::FRAC_1_SQRT_2;
            }
            centre + Vec3::new(x, y, 2.)
        })
        .collect()
}

fn extent(b: &GrassBatchFields) -> (Vec3, Vec3) {
    (Vec3::from_array(b.min), Vec3::from_array(b.max))
}

/// An instance's place in the world, from its batch's box.
pub fn instance_position(i: &[u32; 4], min: Vec3, max: Vec3) -> Vec3 {
    let q = |v: u32| v as f32 / 65535.;
    let s = max - min;
    Vec3::new(
        min.x + q(i[0] & 0xFFFF) * s.x,
        min.y + q(i[0] >> 16) * s.y,
        min.z + q(i[1] & 0xFFFF) * s.z,
    )
}

fn quantize(p: Vec3, min: Vec3, max: Vec3) -> [u16; 3] {
    let s = max - min;
    let q = |v: f32, lo: f32, size: f32| {
        if size <= 0. { 0 } else { (((v - lo) / size) * 65535.).round().clamp(0., 65535.) as u16 }
    };
    [q(p.x, min.x, s.x), q(p.y, min.y, s.y), q(p.z, min.z, s.z)]
}

fn set_position(i: &mut [u32; 4], q: [u16; 3]) {
    i[0] = q[0] as u32 | (q[1] as u32) << 16;
    i[1] = (i[1] & 0xFFFF_0000) | q[2] as u32;
}

/// Moves every instance from the old box into the new one, keeping where it is in the world.
fn requantize(b: &mut GrassBatchFields, min: Vec3, max: Vec3) {
    let (omin, omax) = extent(b);
    for i in &mut b.instances {
        let p = instance_position(i, omin, omax);
        set_position(i, quantize(p, min, max));
    }
    b.min = min.to_array();
    b.max = max.to_array();
}

/// The box around the instances, grown by a metre, as CodeWalker bounds a batch.
fn bounds_of(b: &GrassBatchFields) -> Option<(Vec3, Vec3)> {
    let (min, max) = extent(b);
    let mut it = b.instances.iter().map(|i| instance_position(i, min, max));
    let first = it.next()?;
    let (mut lo, mut hi) = (first, first);
    for p in it {
        lo = lo.min(p);
        hi = hi.max(p);
    }
    Some((lo - Vec3::splat(1.), hi + Vec3::splat(1.)))
}

/// Removes the instances whose blocking box touches the sphere. True when any went.
pub fn erase(b: &mut GrassBatchFields, centre: Vec3, radius: f32) -> bool {
    let (min, max) = extent(b);
    // Nothing to do unless the sphere reaches the batch's box.
    if centre.clamp(min, max).distance(centre) > radius + BLOCK {
        return false;
    }
    let before = b.instances.len();
    b.instances.retain(|i| {
        let p = instance_position(i, min, max);
        let near = centre.clamp(p - Vec3::splat(BLOCK), p + Vec3::splat(BLOCK));
        near.distance(centre) > radius
    });
    if b.instances.len() == before {
        return false;
    }
    if let Some((lo, hi)) = bounds_of(b) {
        requantize(b, lo, hi);
    }
    true
}

/// Adds an instance at each ground hit not already blocked by one, with the brush's colour,
/// scale and occlusion and the ground's normal. The batch's box grows to take them. Returns how
/// many were added.
pub fn paint(
    b: &mut GrassBatchFields,
    hits: &[(Vec3, Vec3)],
    brush: &GrassBrush,
    rng: &mut Scatter,
) -> usize {
    let (min, max) = extent(b);
    let blocked = |p: Vec3, placed: &[Vec3]| {
        let inside = |q: Vec3| (p - q).abs().max_element() < BLOCK;
        b.instances.iter().any(|i| inside(instance_position(i, min, max)))
            || placed.iter().any(|&q| inside(q))
    };
    let mut placed: Vec<Vec3> = Vec::new();
    let mut normals = Vec::new();
    for &(p, n) in hits {
        if !blocked(p, &placed) {
            placed.push(p);
            normals.push(n);
        }
    }
    if placed.is_empty() {
        return 0;
    }
    let grow = Vec3::splat(BLOCK + 0.1);
    let (mut lo, mut hi) = (placed[0] - grow, placed[0] + grow);
    for &p in &placed {
        lo = lo.min(p - grow);
        hi = hi.max(p + grow);
    }
    if !b.instances.is_empty() {
        lo = lo.min(min);
        hi = hi.max(max);
    }
    requantize(b, lo, hi);
    let byte = |v: f32| ((v + 1.) * 0.5 * 255.).clamp(0., 255.) as u32;
    for (p, n) in placed.iter().zip(&normals) {
        let scale = if brush.random_scale {
            let s = brush.scale as f32;
            rng.range(s * 0.5, s) as u32
        } else {
            brush.scale as u32
        };
        let [r, g, bl] = brush.colour.map(u32::from);
        let [p0, p1, p2] = brush.pad.map(u32::from);
        let mut i = [0, byte(n.x) << 16 | byte(n.y) << 24, r | g << 8 | bl << 16 | scale << 24, 0];
        i[3] = brush.ao as u32 | p0 << 8 | p1 << 16 | p2 << 24;
        set_position(&mut i, quantize(*p, lo, hi));
        b.instances.push(i);
    }
    placed.len()
}

/// Splits a batch into batches no wider than `min_radius`, halving along the longest side,
/// as CodeWalker's instance optimizer does. A small batch comes back as it is.
pub fn split(b: &GrassBatchFields, min_radius: f32) -> Vec<GrassBatchFields> {
    let (min, max) = extent(b);
    let radius = |lo: Vec3, hi: Vec3| (hi - lo).length() * 0.5;
    if radius(min, max) < min_radius || b.instances.is_empty() {
        return vec![b.clone()];
    }
    let mut out = Vec::new();
    let mut todo: Vec<Vec<[u32; 4]>> = vec![b.instances.clone()];
    while let Some(group) = todo.pop() {
        let pts: Vec<Vec3> = group.iter().map(|i| instance_position(i, min, max)).collect();
        let (mut lo, mut hi) = (pts[0], pts[0]);
        for &p in &pts {
            lo = lo.min(p);
            hi = hi.max(p);
        }
        let (glo, ghi) = (lo - Vec3::splat(1.), hi + Vec3::splat(1.));
        if radius(glo, ghi) <= min_radius || group.len() < 2 {
            let mut nb = GrassBatchFields { instances: group, ..b.clone() };
            requantize(&mut nb, glo, ghi);
            // The instances were quantized in the source box; requantize read them from the
            // copied box, which is the source's, so they keep their places.
            out.push(nb);
            continue;
        }
        let size = hi - lo;
        let axis = if size.x >= size.y && size.x >= size.z {
            0
        } else if size.y >= size.z {
            1
        } else {
            2
        };
        let mid = (lo.to_array()[axis] + hi.to_array()[axis]) * 0.5;
        let (mut a, mut c) = (Vec::new(), Vec::new());
        for (i, p) in group.into_iter().zip(pts) {
            if p.to_array()[axis] < mid { a.push(i) } else { c.push(i) }
        }
        for g in [a, c] {
            if !g.is_empty() {
                todo.push(g);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_hits(n: usize) -> Vec<(Vec3, Vec3)> {
        (0..n).map(|k| (Vec3::new(k as f32 * 2., 0., 1.), Vec3::new(0., 0., 1.))).collect()
    }

    #[test]
    fn paints_erases_and_splits() {
        let mut b = new_batch(7);
        let brush = GrassBrush::default();
        let mut rng = Scatter::new(1);
        assert_eq!(paint(&mut b, &flat_hits(10), &brush, &mut rng), 10);
        // The same spots again are all blocked.
        assert_eq!(paint(&mut b, &flat_hits(10), &brush, &mut rng), 0);
        let (min, max) = extent(&b);
        let p = instance_position(&b.instances[3], min, max);
        assert!(p.distance(Vec3::new(6., 0., 1.)) < 0.01, "{p:?}");
        assert!(erase(&mut b, Vec3::new(0., 0., 1.), 1.));
        assert_eq!(b.instances.len(), 9);
        let (min, max) = extent(&b);
        let p = instance_position(&b.instances[2], min, max);
        assert!(p.distance(Vec3::new(6., 0., 1.)) < 0.01, "{p:?}");
        let parts = split(&b, 3.);
        assert!(parts.len() > 1);
        assert_eq!(parts.iter().map(|p| p.instances.len()).sum::<usize>(), 9);
        for part in &parts {
            let (min, max) = extent(part);
            for i in &part.instances {
                let p = instance_position(i, min, max);
                assert!((p.x / 2. - (p.x / 2.).round()).abs() < 0.01 && p.y.abs() < 0.01, "{p:?}");
            }
        }
    }
}
