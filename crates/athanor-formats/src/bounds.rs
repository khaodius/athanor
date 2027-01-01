//! Collision bounds (`.ybn`, and the bounds embedded in drawables and fragments).
//!
//! Every bound starts with the same 0x70-byte header:
//!
//! ```text
//! 0x10 u8 type   0x14 sphere radius   0x20 box max  0x2C margin
//! 0x30 box min   0x40 box centre      0x4C material index
//! 0x50 sphere centre                  0x6C volume
//! ```
//!
//! Geometry and BVH bounds add quantized vertices (three `i16` scaled by a quantum, relative to a
//! centre) and 16-byte polygons whose low three bits name the primitive. Composites hold child
//! bounds, each with its own transform and AABB.

use crate::drawable::Aabb;
use crate::res::{Block, Resource};

pub const YBN_VERSION: u32 = 43;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundType {
    Sphere,
    Capsule,
    Box,
    Geometry,
    Bvh,
    Composite,
    Disc,
    Cylinder,
    Cloth,
    Unknown(u8),
}

impl BoundType {
    pub const fn from_code(c: u8) -> Self {
        match c {
            0 => Self::Sphere,
            1 => Self::Capsule,
            3 => Self::Box,
            4 => Self::Geometry,
            8 => Self::Bvh,
            10 => Self::Composite,
            12 => Self::Disc,
            13 => Self::Cylinder,
            15 => Self::Cloth,
            c => Self::Unknown(c),
        }
    }
}

/// A bound of any type.
#[derive(Clone, Copy, Debug)]
pub struct Bound<'r>(Block<'r>);

impl<'r> Bound<'r> {
    pub fn new(b: Block<'r>) -> Self {
        Self(b)
    }

    /// The bound at the root of a `.ybn`.
    pub fn from_ybn(res: &'r Resource<'r>) -> Self {
        Self(res.root())
    }

    pub fn ty(&self) -> BoundType {
        BoundType::from_code(self.0.u8(0x10))
    }

    pub fn aabb(&self) -> Aabb {
        Aabb { min: self.0.vec3(0x30), max: self.0.vec3(0x20) }
    }

    pub fn sphere(&self) -> ([f32; 3], f32) {
        (self.0.vec3(0x50), self.0.f32(0x14))
    }

    pub fn box_centre(&self) -> [f32; 3] {
        self.0.vec3(0x40)
    }

    pub fn margin(&self) -> f32 {
        self.0.f32(0x2C)
    }

    pub fn material_index(&self) -> u8 {
        self.0.u8(0x4C)
    }

    pub fn volume(&self) -> f32 {
        self.0.f32(0x6C)
    }

    pub fn geometry(&self) -> Option<BoundGeometry<'r>> {
        matches!(self.ty(), BoundType::Geometry | BoundType::Bvh).then_some(BoundGeometry(self.0))
    }

    pub fn composite(&self) -> Option<BoundComposite<'r>> {
        (self.ty() == BoundType::Composite).then_some(BoundComposite(self.0))
    }

    pub fn block(&self) -> Block<'r> {
        self.0
    }

    /// Visits every leaf bound with its transform to the root (row-major 4x4, translation in the
    /// last row). Composites nest at most a level or two, so this recurses.
    pub fn for_each_leaf(&self, mut f: impl FnMut(Bound<'r>, &[f32; 16])) {
        fn go<'r>(
            b: Bound<'r>,
            m: &[f32; 16],
            f: &mut dyn FnMut(Bound<'r>, &[f32; 16]),
            depth: u32,
        ) {
            match b.composite() {
                Some(c) if depth < 8 => {
                    for (child, t) in c.children() {
                        go(child, &mul(&t, m), f, depth + 1);
                    }
                }
                _ => f(b, m),
            }
        }
        go(*self, &IDENTITY, &mut f, 0);
    }
}

pub const IDENTITY: [f32; 16] = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];

/// Row-vector product `a * b`: `a` applied first.
pub fn mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    std::array::from_fn(|i| {
        let (r, c) = (i / 4, i % 4);
        (0..4).map(|k| a[r * 4 + k] * b[k * 4 + c]).sum()
    })
}

/// A collision polygon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Polygon {
    Triangle { v: [u16; 3], area: f32, edges: [i16; 3] },
    Sphere { v: u16, radius: f32 },
    Capsule { v: [u16; 2], radius: f32 },
    Box { v: [i16; 4] },
    Cylinder { v: [u16; 2], radius: f32 },
    Unknown,
}

/// A mesh bound: quantized vertices and polygons, with per-polygon materials.
#[derive(Clone, Copy, Debug)]
pub struct BoundGeometry<'r>(Block<'r>);

impl<'r> BoundGeometry<'r> {
    pub fn quantum(&self) -> [f32; 3] {
        self.0.vec3(0x90)
    }

    pub fn centre(&self) -> [f32; 3] {
        self.0.vec3(0xA0)
    }

    pub fn vertex_count(&self) -> usize {
        self.0.u32(0xD0) as usize
    }

    pub fn polygon_count(&self) -> usize {
        self.0.u32(0xD4) as usize
    }

    /// Vertex `i` in the bound's space.
    pub fn vertex(&self, i: usize) -> [f32; 3] {
        let Some(v) = self.0.deref(0xB0) else { return [0.; 3] };
        let (q, c) = (self.quantum(), self.centre());
        let s = |k: usize| v.i16(i * 6 + k * 2) as f32;
        [s(0) * q[0] + c[0], s(1) * q[1] + c[1], s(2) * q[2] + c[2]]
    }

    pub fn vertices(&self) -> impl ExactSizeIterator<Item = [f32; 3]> + use<'r> {
        let g = *self;
        (0..self.vertex_count()).map(move |i| g.vertex(i))
    }

    pub fn polygon(&self, i: usize) -> Polygon {
        let Some(p) = self.0.deref(0x88).map(|p| p.offset(i * 16)) else {
            return Polygon::Unknown;
        };
        let b0 = p.u8(0);
        match b0 & 7 {
            0 => Polygon::Triangle {
                area: f32::from_bits(p.u32(0) & !7),
                v: [p.u16(4) & 0x7FFF, p.u16(6) & 0x7FFF, p.u16(8) & 0x7FFF],
                edges: [p.i16(10), p.i16(12), p.i16(14)],
            },
            1 => Polygon::Sphere { v: p.u16(2), radius: p.f32(4) },
            2 => Polygon::Capsule { v: [p.u16(2), p.u16(8)], radius: p.f32(4) },
            3 => Polygon::Box { v: [p.i16(4), p.i16(6), p.i16(8), p.i16(10)] },
            4 => Polygon::Cylinder { v: [p.u16(2), p.u16(8)], radius: p.f32(4) },
            _ => Polygon::Unknown,
        }
    }

    pub fn polygons(&self) -> impl ExactSizeIterator<Item = Polygon> + use<'r> {
        let g = *self;
        (0..self.polygon_count()).map(move |i| g.polygon(i))
    }

    /// The material of polygon `i`: `(type, procedural id, room id, ped density, flags)` packed
    /// as two words.
    pub fn material(&self, polygon: usize) -> Material {
        let idx = self.0.deref(0x118).map_or(0, |m| m.u8(polygon)) as usize;
        let m = self.0.deref(0xF0).map(|m| m.offset(idx * 8));
        Material { data1: m.map_or(0, |m| m.u32(0)), data2: m.map_or(0, |m| m.u32(4)) }
    }

    pub fn material_count(&self) -> usize {
        self.0.u8(0x120) as usize
    }
}

/// A collision material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Material {
    pub data1: u32,
    pub data2: u32,
}

impl Material {
    /// Index into `materials.dat`.
    pub fn ty(&self) -> u8 {
        self.data1 as u8
    }

    pub fn procedural_id(&self) -> u8 {
        (self.data1 >> 8) as u8
    }

    pub fn room_id(&self) -> u8 {
        ((self.data1 >> 16) & 0x1F) as u8
    }

    pub fn ped_density(&self) -> u8 {
        ((self.data1 >> 21) & 7) as u8
    }

    pub fn flags(&self) -> u16 {
        ((self.data1 >> 24) as u16) | (((self.data2 & 0xFF) as u16) << 8)
    }

    pub fn colour_index(&self) -> u8 {
        (self.data2 >> 8) as u8
    }
}

/// A bound made of child bounds.
#[derive(Clone, Copy, Debug)]
pub struct BoundComposite<'r>(Block<'r>);

impl<'r> BoundComposite<'r> {
    pub fn len(&self) -> usize {
        self.0.u16(0xA0) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Children with their transforms. A child's transform is a 4x4 with the translation in the
    /// last row; missing ones are identity.
    pub fn children(&self) -> impl Iterator<Item = (Bound<'r>, [f32; 16])> + use<'r> {
        let n = self.len();
        let arr = self.0.deref(0x70);
        let tr = self.0.deref(0x78).or_else(|| self.0.deref(0x80));
        let res = self.0.resource();
        (0..if arr.is_some() { n } else { 0 }).filter_map(move |i| {
            let b = res.at(arr.unwrap().u64(i * 8))?;
            let mut m: [f32; 16] =
                tr.map_or(IDENTITY, |t| std::array::from_fn(|k| t.f32(i * 64 + k * 4)));
            // The stored matrices leave the fourth column unset.
            m[3] = 0.;
            m[7] = 0.;
            m[11] = 0.;
            m[15] = 1.;
            Some((Bound(b), m))
        })
    }

    pub fn child_aabb(&self, i: usize) -> Option<Aabb> {
        let b = self.0.deref(0x88)?.offset(i * 32);
        Some(Aabb { min: b.vec3(0), max: b.vec3(16) })
    }

    /// Type and include flags of child `i`, which decide what collides with it.
    pub fn child_flags(&self, i: usize) -> (u32, u32) {
        self.0.deref(0x90).map_or((0, 0), |f| (f.u32(i * 8), f.u32(i * 8 + 4)))
    }
}

/// A `.ybn` file with its whole collision moved by `t`, rewritten in place: every position in
/// the root bound's space shifts, while the children keep their own spaces. A composite's
/// child placements, child boxes and tree (whose nodes are quantized against its centre) move;
/// a single mesh moves its vertex centre, which its quantized vertices are relative to. `None`
/// when the file is not a resource or its root is no bound.
pub fn translate_ybn(file: &[u8], t: [f32; 3]) -> Option<Vec<u8>> {
    let mut res = Resource::from_file(file).ok()?;
    // Offsets of vec3s to shift, and of 4x4 matrices whose translation row shifts.
    let mut vecs: Vec<usize> = Vec::new();
    let mut mats: Vec<usize> = Vec::new();
    {
        let root = res.root();
        let off = |b: Block<'_>| res.offset_of(b.tail());
        let at = off(root)?;
        let ty = BoundType::from_code(root.u8(0x10));
        if matches!(ty, BoundType::Unknown(_)) {
            return None;
        }
        // Box max, box min, box centre, sphere centre.
        vecs.extend([0x20, 0x30, 0x40, 0x50].map(|o| at + o));
        // A tree's box and centre; its nodes are relative to the centre.
        let tree = |vecs: &mut Vec<usize>, b: Option<Block<'_>>| {
            if let Some(o) = b.and_then(off) {
                vecs.extend([0x20, 0x30, 0x40].map(|k| o + k));
            }
        };
        match ty {
            BoundType::Composite => {
                let n = root.u16(0xA0) as usize;
                let m1 = root.deref(0x78).and_then(off);
                let m2 = root.deref(0x80).and_then(off);
                for m in [m1, m2.filter(|&m| Some(m) != m1)].into_iter().flatten() {
                    mats.extend((0..n).map(|i| m + i * 64));
                }
                if let Some(b) = root.deref(0x88).and_then(off) {
                    for i in 0..n {
                        vecs.extend([b + i * 32, b + i * 32 + 16]);
                    }
                }
                tree(&mut vecs, root.deref(0xA8));
            }
            BoundType::Geometry | BoundType::Bvh => {
                vecs.push(at + 0xA0);
                if ty == BoundType::Bvh {
                    tree(&mut vecs, root.deref(0x130));
                }
            }
            _ => {}
        }
    }
    let d = res.pages_mut();
    let mut add = |at: usize| -> Option<()> {
        for (k, tk) in t.iter().enumerate() {
            let b = d.get_mut(at + k * 4..at + k * 4 + 4)?;
            let v = f32::from_le_bytes(b.try_into().ok()?) + tk;
            b.copy_from_slice(&v.to_le_bytes());
        }
        Some(())
    };
    vecs.sort_unstable();
    vecs.dedup();
    for v in vecs {
        add(v)?;
    }
    for m in mats {
        add(m + 48)?;
    }
    Some(res.to_file(9))
}

/// A `.ybn` can also be a bounds dictionary.
#[derive(Clone, Copy, Debug)]
pub struct BoundsDictionary<'r>(Block<'r>);

impl<'r> BoundsDictionary<'r> {
    pub fn new(b: Block<'r>) -> Self {
        Self(b)
    }

    pub fn entries(&self) -> impl Iterator<Item = (u32, Bound<'r>)> + use<'r> {
        let hashes = self.0.deref(0x20);
        let (arr, n) = self.0.list(0x30);
        let res = self.0.resource();
        (0..if arr.is_some() { n } else { 0 }).filter_map(move |i| {
            let b = res.at(arr.unwrap().u64(i * 8))?;
            Some((hashes.map_or(0, |h| h.u32(i * 4)), Bound(b)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_product() {
        let mut t = IDENTITY;
        t[12] = 5.;
        let r = mul(&t, &t);
        assert_eq!(r[12], 10.);
        assert_eq!(mul(&IDENTITY, &t), t);
    }

    #[test]
    fn whole_file_moves() {
        use crate::res_write::{SYSTEM_BASE, lay_out, rsc7};
        let paged = lay_out(&[0x280]);
        let mut m = paged.memory();
        let put = |m: &mut [u8], at: usize, b: &[u8]| m[at..at + b.len()].copy_from_slice(b);
        let v3 = |m: &mut [u8], at: usize, v: [f32; 3]| {
            for (k, x) in v.iter().enumerate() {
                m[at + k * 4..at + k * 4 + 4].copy_from_slice(&x.to_le_bytes());
            }
        };
        // A composite with one box child placed at (10, 0, 0).
        m[0x10] = 10;
        v3(&mut m, 0x20, [11., 1., 1.]);
        v3(&mut m, 0x30, [9., -1., -1.]);
        put(&mut m, 0x70, &(SYSTEM_BASE + 0x180).to_le_bytes());
        put(&mut m, 0x78, &(SYSTEM_BASE + 0x100).to_le_bytes());
        put(&mut m, 0x80, &(SYSTEM_BASE + 0x100).to_le_bytes());
        put(&mut m, 0x88, &(SYSTEM_BASE + 0x140).to_le_bytes());
        put(&mut m, 0xA0, &1u16.to_le_bytes());
        for k in 0..4 {
            put(&mut m, 0x100 + k * 20, &1f32.to_le_bytes());
        }
        v3(&mut m, 0x130, [10., 0., 0.]);
        v3(&mut m, 0x140, [9., -1., -1.]);
        v3(&mut m, 0x150, [11., 1., 1.]);
        put(&mut m, 0x180, &(SYSTEM_BASE + 0x200).to_le_bytes());
        m[0x210] = 3;
        v3(&mut m, 0x220, [1., 1., 1.]);
        v3(&mut m, 0x230, [-1., -1., -1.]);
        let file = rsc7(&m, &paged, YBN_VERSION);
        let moved = translate_ybn(&file, [5., -2., 0.5]).unwrap();
        let res = Resource::from_file(&moved).unwrap();
        let b = Bound::from_ybn(&res);
        assert_eq!(b.aabb().min, [14., -3., -0.5]);
        let c = b.composite().unwrap();
        let (child, t) = c.children().next().unwrap();
        assert_eq!([t[12], t[13], t[14]], [15., -2., 0.5]);
        // The child keeps its own space.
        assert_eq!(child.aabb().min, [-1., -1., -1.]);
        assert_eq!(c.child_aabb(0).unwrap().max, [16., -1., 1.5]);
    }
}
