//! Collision files as owned, editable data, written back whole as CodeWalker writes them.
//!
//! A [`Ybn`] keeps every block's own bytes, so fields nobody edits travel through unchanged,
//! and holds the arrays (vertices, polygons, materials, children) as plain vectors. Writing
//! rebuilds what edits invalidate, as CodeWalker does on save: a mesh's material table, edge
//! links, triangle areas, quantization, bounding volume tree, and for plain meshes the shrunk
//! vertices and octants; a composite's child boxes, matrices, flags and tree. Parts nobody
//! touched keep what was read, trees included.
//!
//! Leaf bounds (everything but composites) are numbered in file order, depth first: a
//! "part". Polygons and vertices are addressed by part and index.

use crate::bounds::{BoundType, IDENTITY, Material, Polygon, mul};
use crate::res::{Block, Resource};
use crate::res_write::{PAGES_INFO, SYSTEM_BASE, file_base, lay_out, rsc7};

pub type V3 = [f32; 3];
pub type M4 = [f32; 16];

/// Table words CodeWalker writes for new bounds of each type.
pub const fn vft(ty: BoundType) -> u32 {
    match ty {
        BoundType::Sphere => 1080221960,
        BoundType::Capsule => 1080213112,
        BoundType::Box => 1080221016,
        BoundType::Disc => 1080229960,
        BoundType::Cylinder => 1080202872,
        BoundType::Geometry => 1080226408,
        BoundType::Bvh => 1080228536,
        BoundType::Composite => 1080212136,
        _ => 0,
    }
}

pub const fn type_code(ty: BoundType) -> u8 {
    match ty {
        BoundType::Sphere => 0,
        BoundType::Capsule => 1,
        BoundType::Box => 3,
        BoundType::Geometry => 4,
        BoundType::Bvh => 8,
        BoundType::Composite => 10,
        BoundType::Disc => 12,
        BoundType::Cylinder => 13,
        BoundType::Cloth => 15,
        BoundType::Unknown(c) => c,
    }
}

/// Bytes a bound's own block takes, for the types that can be edited.
const fn block_len(ty: BoundType) -> Option<usize> {
    Some(match ty {
        BoundType::Sphere | BoundType::Box => 0x70,
        BoundType::Capsule | BoundType::Disc | BoundType::Cylinder => 0x80,
        BoundType::Geometry => 0x130,
        BoundType::Bvh => 0x150,
        BoundType::Composite => 0xB0,
        _ => return None,
    })
}

/// Polygon type codes.
pub mod poly {
    pub const TRIANGLE: u8 = 0;
    pub const SPHERE: u8 = 1;
    pub const CAPSULE: u8 = 2;
    pub const BOX: u8 = 3;
    pub const CYLINDER: u8 = 4;
}

/// A whole collision file.
#[derive(Clone, Debug)]
pub struct Ybn {
    pub root: Node,
    /// Placement of the whole file, baked into it when written: into a composite's child
    /// matrices, a mesh's vertices, or a primitive's centre.
    pub root_matrix: M4,
    /// Where the world places the whole file, never written: an interior's collision is in the
    /// interior's own space and its instance puts it in the world. Parts are read and set in
    /// the world through it, so an edit made in the world lands in the file's own space.
    pub place: M4,
}

/// One bound: its block's bytes and what it points to.
#[derive(Clone, Debug)]
pub struct Node {
    pub head: Vec<u8>,
    pub body: Body,
}

#[derive(Clone, Debug)]
pub enum Body {
    /// Sphere, box, capsule, disc, cylinder: all in the header.
    Simple,
    Geometry(Box<Geom>),
    Composite(Box<Comp>),
}

/// A mesh: vertices in the bound's space and 16-byte polygons, each with its material.
#[derive(Clone, Debug, Default)]
pub struct Geom {
    pub verts: Vec<V3>,
    /// Vertices pulled in by the margin, for plain (non-tree) meshes.
    pub shrunk: Option<Vec<V3>>,
    pub colours: Option<Vec<u32>>,
    pub polys: Vec<[u8; 16]>,
    pub mats: Vec<Material>,
    pub mat_colours: Vec<u32>,
    pub octants: Option<Box<[Vec<u32>; 8]>>,
    /// The tree as read; dropped by an edit and built again when written.
    pub bvh: Option<Bvh>,
    pub dirty: bool,
}

/// A bounding volume tree block, its nodes and trees, as raw 16-byte records.
#[derive(Clone, Debug)]
pub struct Bvh {
    pub head: Vec<u8>,
    pub nodes: Vec<[u8; 16]>,
    pub node_count: u32,
    pub trees: Vec<[u8; 16]>,
}

#[derive(Clone, Debug, Default)]
pub struct Comp {
    pub children: Vec<Child>,
    pub bvh: Option<Bvh>,
    pub dirty: bool,
}

#[derive(Clone, Debug)]
pub struct Child {
    pub node: Node,
    /// Row-major, translation in the last row.
    pub matrix: M4,
    /// Type and include flags, for what collides with the child.
    pub flags: [u32; 2],
    pub flags2: [u32; 2],
    /// The child's box in the composite as read, kept while nothing changes.
    pub bbox: Option<[u8; 32]>,
}

// ---------------------------------------------------------------------------------------------
// Small maths.

#[inline]
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
#[inline]
fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
#[inline]
fn scale(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
#[inline]
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[inline]
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
#[inline]
fn len(a: V3) -> f32 {
    dot(a, a).sqrt()
}
#[inline]
fn norm(a: V3) -> V3 {
    let l = len(a);
    if l > 0. { scale(a, 1. / l) } else { a }
}
#[inline]
fn vmin(a: V3, b: V3) -> V3 {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])]
}
#[inline]
fn vmax(a: V3, b: V3) -> V3 {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])]
}

/// A point through a row-major matrix with the translation in the last row.
#[inline]
pub fn apply(m: &M4, v: V3) -> V3 {
    [
        v[0] * m[0] + v[1] * m[4] + v[2] * m[8] + m[12],
        v[0] * m[1] + v[1] * m[5] + v[2] * m[9] + m[13],
        v[0] * m[2] + v[1] * m[6] + v[2] * m[10] + m[14],
    ]
}

/// The inverse of an affine matrix.
pub fn inverse(m: &M4) -> M4 {
    let a = [m[0], m[1], m[2], m[4], m[5], m[6], m[8], m[9], m[10]];
    let c00 = a[4] * a[8] - a[5] * a[7];
    let c01 = a[5] * a[6] - a[3] * a[8];
    let c02 = a[3] * a[7] - a[4] * a[6];
    let det = a[0] * c00 + a[1] * c01 + a[2] * c02;
    if det.abs() < 1e-20 {
        return IDENTITY;
    }
    let id = 1. / det;
    let i = [
        c00 * id,
        (a[2] * a[7] - a[1] * a[8]) * id,
        (a[1] * a[5] - a[2] * a[4]) * id,
        c01 * id,
        (a[0] * a[8] - a[2] * a[6]) * id,
        (a[2] * a[3] - a[0] * a[5]) * id,
        c02 * id,
        (a[1] * a[6] - a[0] * a[7]) * id,
        (a[0] * a[4] - a[1] * a[3]) * id,
    ];
    let t = [m[12], m[13], m[14]];
    let it = [
        -(t[0] * i[0] + t[1] * i[3] + t[2] * i[6]),
        -(t[0] * i[1] + t[1] * i[4] + t[2] * i[7]),
        -(t[0] * i[2] + t[1] * i[5] + t[2] * i[8]),
    ];
    [i[0], i[1], i[2], 0., i[3], i[4], i[5], 0., i[6], i[7], i[8], 0., it[0], it[1], it[2], 1.]
}

/// A box through a matrix: the box around its eight corners.
pub fn transform_box(m: &M4, min: V3, max: V3) -> (V3, V3) {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for k in 0..8 {
        let p = [
            if k & 1 == 0 { min[0] } else { max[0] },
            if k & 2 == 0 { min[1] } else { max[1] },
            if k & 4 == 0 { min[2] } else { max[2] },
        ];
        let q = apply(m, p);
        lo = vmin(lo, q);
        hi = vmax(hi, q);
    }
    (lo, hi)
}

// ---------------------------------------------------------------------------------------------
// Header fields.

macro_rules! rw {
    ($get:ident, $set:ident, $t:ty) => {
        #[inline]
        #[allow(dead_code)]
        fn $get(d: &[u8], at: usize) -> $t {
            const N: usize = std::mem::size_of::<$t>();
            d.get(at..at + N)
                .map_or(<$t>::default(), |b| <$t>::from_le_bytes(b.try_into().unwrap()))
        }
        #[inline]
        fn $set(d: &mut [u8], at: usize, v: $t) {
            const N: usize = std::mem::size_of::<$t>();
            if let Some(b) = d.get_mut(at..at + N) {
                b.copy_from_slice(&v.to_le_bytes());
            }
        }
    };
}
rw!(get_u16, put_u16, u16);
rw!(get_u32, put_u32, u32);
rw!(get_u64, put_u64, u64);
rw!(get_f32, put_f32, f32);

fn get_v3(d: &[u8], at: usize) -> V3 {
    [get_f32(d, at), get_f32(d, at + 4), get_f32(d, at + 8)]
}
fn put_v3(d: &mut [u8], at: usize, v: V3) {
    for (k, x) in v.iter().enumerate() {
        put_f32(d, at + k * 4, *x);
    }
}

impl Node {
    pub fn ty(&self) -> BoundType {
        BoundType::from_code(self.head[0x10])
    }
    pub fn box_min(&self) -> V3 {
        get_v3(&self.head, 0x30)
    }
    pub fn box_max(&self) -> V3 {
        get_v3(&self.head, 0x20)
    }
    pub fn set_box(&mut self, min: V3, max: V3) {
        put_v3(&mut self.head, 0x30, min);
        put_v3(&mut self.head, 0x20, max);
    }
    pub fn box_centre(&self) -> V3 {
        get_v3(&self.head, 0x40)
    }
    pub fn sphere_centre(&self) -> V3 {
        get_v3(&self.head, 0x50)
    }
    pub fn sphere_radius(&self) -> f32 {
        get_f32(&self.head, 0x14)
    }
    pub fn margin(&self) -> f32 {
        get_f32(&self.head, 0x2C)
    }
    pub fn set_margin(&mut self, m: f32) {
        put_f32(&mut self.head, 0x2C, m);
    }
    pub fn set_sphere(&mut self, centre: V3, radius: f32) {
        put_v3(&mut self.head, 0x50, centre);
        put_f32(&mut self.head, 0x14, radius);
    }
    pub fn set_box_centre(&mut self, c: V3) {
        put_v3(&mut self.head, 0x40, c);
    }
    /// `MaterialIndex, ProceduralId, RoomId|PedDensity<<5, UnkFlags` at 0x4C and
    /// `PolyFlags, MaterialColorIndex` at 0x5C.
    pub fn material_bytes(&self) -> [u8; 6] {
        let h = &self.head;
        [h[0x4C], h[0x4D], h[0x4E], h[0x4F], h[0x5C], h[0x5D]]
    }
    pub fn set_material_bytes(&mut self, b: [u8; 6]) {
        let h = &mut self.head;
        h[0x4C..0x50].copy_from_slice(&b[..4]);
        h[0x5C] = b[4];
        h[0x5D] = b[5];
    }
    pub fn geometry(&self) -> Option<&Geom> {
        match &self.body {
            Body::Geometry(g) => Some(g),
            _ => None,
        }
    }
    pub fn geometry_mut(&mut self) -> Option<&mut Geom> {
        match &mut self.body {
            Body::Geometry(g) => Some(g),
            _ => None,
        }
    }

    /// Whether anything below changed since it was read.
    pub fn is_dirty(&self) -> bool {
        match &self.body {
            Body::Simple => false,
            Body::Geometry(g) => g.dirty,
            Body::Composite(c) => c.dirty || c.children.iter().any(|c| c.node.is_dirty()),
        }
    }

    /// A new bound of `ty` as CodeWalker makes one, sized about a metre, around its origin.
    pub fn new(ty: BoundType) -> Option<Node> {
        let n = block_len(ty)?;
        let mut head = vec![0u8; n];
        put_u32(&mut head, 0, vft(ty));
        put_u32(&mut head, 4, 1);
        head[0x10] = type_code(ty);
        put_u32(&mut head, 0x3C, 1);
        put_v3(&mut head, 0x60, [1.; 3]);
        put_f32(&mut head, 0x6C, 1.);
        let mut node = Node { head, body: Body::Simple };
        let (margin, min, max, radius) = match ty {
            BoundType::Capsule => (0.5, [-0.5, -1., -0.5], [0.5, 1., 0.5], 1.),
            BoundType::Cylinder => (0.04, [-0.5, -1., -0.5], [0.5, 1., 0.5], 1.2),
            BoundType::Disc => (0.1, [-0.1, -1., -1.], [0.1, 1., 1.], 1.),
            BoundType::Geometry | BoundType::Bvh | BoundType::Composite => {
                (0.005, [-1.; 3], [1.; 3], 1.)
            }
            _ => (0.04, [-1.; 3], [1.; 3], 1.),
        };
        node.set_margin(margin);
        node.set_box(min, max);
        node.set_sphere([0.; 3], radius);
        match ty {
            BoundType::Geometry | BoundType::Bvh => {
                put_f32(&mut node.head, 0x9C, 7.629627e-8);
                put_f32(&mut node.head, 0xAC, 0.0025);
                if ty == BoundType::Bvh {
                    put_u16(&mut node.head, 0x140, 0xFFFF);
                }
                node.body = Body::Geometry(Box::new(Geom { dirty: true, ..Default::default() }));
            }
            BoundType::Composite => {
                node.body = Body::Composite(Box::new(Comp { dirty: true, ..Default::default() }));
            }
            _ => {}
        }
        Some(node)
    }
}

// ---------------------------------------------------------------------------------------------
// Reading.

impl Ybn {
    pub fn read(file: &[u8]) -> Option<Ybn> {
        let res = Resource::from_file(file).ok()?;
        Self::from_resource(&res)
    }

    pub fn from_resource(res: &Resource<'_>) -> Option<Ybn> {
        Some(Ybn { root: Node::read(res.root(), 0)?, root_matrix: IDENTITY, place: IDENTITY })
    }
}

fn bytes(b: Option<Block<'_>>, len: usize) -> Option<&[u8]> {
    let s = b?.slice(0, len);
    (s.len() == len).then_some(s)
}

fn read_verts(b: Option<Block<'_>>, n: usize, q: V3, c: V3) -> Option<Vec<V3>> {
    let d = bytes(b, n * 6)?;
    Some(
        d.chunks_exact(6)
            .map(|v| {
                let s = |k: usize| i16::from_le_bytes([v[k * 2], v[k * 2 + 1]]) as f32;
                [s(0) * q[0] + c[0], s(1) * q[1] + c[1], s(2) * q[2] + c[2]]
            })
            .collect(),
    )
}

impl Bvh {
    fn read(b: Block<'_>) -> Option<Bvh> {
        let head = bytes(Some(b), 128)?.to_vec();
        let cap = b.u32(0x0C) as usize;
        let nodes = bytes(b.deref(0), cap * 16)
            .map(|d| d.chunks_exact(16).map(|c| c.try_into().unwrap()).collect())
            .unwrap_or_default();
        let tn = b.u16(0x78) as usize;
        let trees = bytes(b.deref(0x70), tn * 16)
            .map(|d| d.chunks_exact(16).map(|c| c.try_into().unwrap()).collect())
            .unwrap_or_default();
        Some(Bvh { head, nodes, node_count: b.u32(8), trees })
    }
}

impl Node {
    fn read(b: Block<'_>, depth: u32) -> Option<Node> {
        let ty = BoundType::from_code(b.u8(0x10));
        let n = block_len(ty)?;
        let head = bytes(Some(b), n)?.to_vec();
        let body = match ty {
            BoundType::Geometry | BoundType::Bvh => {
                let q = b.vec3(0x90);
                let c = b.vec3(0xA0);
                let vn = b.u32(0xD0) as usize;
                let pn = b.u32(0xD4) as usize;
                let verts = if vn == 0 { Vec::new() } else { read_verts(b.deref(0xB0), vn, q, c)? };
                let sn = b.u32(0x84) as usize;
                let shrunk = if sn > 0 { read_verts(b.deref(0x78), sn, q, c) } else { None };
                let colours = bytes(b.deref(0xB8), vn * 4).filter(|_| vn > 0).map(|d| {
                    d.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
                });
                let polys: Vec<[u8; 16]> = if pn == 0 {
                    Vec::new()
                } else {
                    bytes(b.deref(0x88), pn * 16)?
                        .chunks_exact(16)
                        .map(|c| c.try_into().unwrap())
                        .collect()
                };
                let mc = b.u8(0x120) as usize;
                let table: Vec<Material> = bytes(b.deref(0xF0), mc * 8)
                    .map(|d| {
                        d.chunks_exact(8)
                            .map(|m| Material {
                                data1: u32::from_le_bytes(m[0..4].try_into().unwrap()),
                                data2: u32::from_le_bytes(m[4..8].try_into().unwrap()),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let idx = bytes(b.deref(0x118), pn);
                let mats = (0..pn)
                    .map(|i| {
                        let k = idx.map_or(0, |d| d[i]) as usize;
                        table.get(k).copied().unwrap_or_default()
                    })
                    .collect();
                let cc = b.u8(0x121) as usize;
                let mat_colours = bytes(b.deref(0xF8), cc * 4)
                    .map(|d| {
                        d.chunks_exact(4)
                            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
                            .collect()
                    })
                    .unwrap_or_default();
                let octants = b.deref(0xC0).and_then(|o| {
                    let list = b.deref(0xC8)?;
                    let mut out: [Vec<u32>; 8] = Default::default();
                    for (i, items) in out.iter_mut().enumerate() {
                        let count = o.u32(i * 4) as usize;
                        let at = b.resource().at(list.u64(i * 8))?;
                        *items = (0..count).map(|k| at.u32(k * 4)).collect();
                    }
                    Some(Box::new(out))
                });
                let bvh =
                    if ty == BoundType::Bvh { b.deref(0x130).and_then(Bvh::read) } else { None };
                Body::Geometry(Box::new(Geom {
                    verts,
                    shrunk,
                    colours,
                    polys,
                    mats,
                    mat_colours,
                    octants,
                    bvh,
                    dirty: false,
                }))
            }
            BoundType::Composite => {
                let count = b.u16(0xA0) as usize;
                let arr = b.deref(0x70);
                let tr = b.deref(0x78).or_else(|| b.deref(0x80));
                let boxes = b.deref(0x88);
                let f1 = b.deref(0x90);
                let f2 = b.deref(0x98);
                let mut children = Vec::with_capacity(count);
                if depth < 8 {
                    for i in 0..count {
                        let c = arr.and_then(|a| b.resource().at(a.u64(i * 8)))?;
                        let node = Node::read(c, depth + 1)?;
                        let mut m: M4 =
                            tr.map_or(IDENTITY, |t| std::array::from_fn(|k| t.f32(i * 64 + k * 4)));
                        m[3] = 0.;
                        m[7] = 0.;
                        m[11] = 0.;
                        m[15] = 1.;
                        let fl = |f: Option<Block<'_>>| {
                            f.map_or([0; 2], |f| [f.u32(i * 8), f.u32(i * 8 + 4)])
                        };
                        let bbox =
                            boxes.and_then(|bx| bx.offset(i * 32).slice(0, 32).try_into().ok());
                        children.push(Child {
                            node,
                            matrix: m,
                            flags: fl(f1),
                            flags2: fl(f2),
                            bbox,
                        });
                    }
                }
                let bvh = b.deref(0xA8).and_then(Bvh::read);
                Body::Composite(Box::new(Comp { children, bvh, dirty: false }))
            }
            _ => Body::Simple,
        };
        Some(Node { head, body })
    }
}

// ---------------------------------------------------------------------------------------------
// Polygons.

/// The vertex indices a raw polygon uses.
pub fn poly_vertices(p: &[u8; 16]) -> ([usize; 4], usize) {
    let u = |at: usize| (u16::from_le_bytes([p[at], p[at + 1]]) & 0x7FFF) as usize;
    match p[0] & 7 {
        poly::TRIANGLE => ([u(4), u(6), u(8), 0], 3),
        poly::SPHERE => ([u(2), 0, 0, 0], 1),
        poly::CAPSULE | poly::CYLINDER => ([u(2), u(8), 0, 0], 2),
        poly::BOX => ([u(4), u(6), u(8), u(10)], 4),
        _ => ([0; 4], 0),
    }
}

fn set_poly_vertex(p: &mut [u8; 16], k: usize, v: usize) {
    let at = match (p[0] & 7, k) {
        (poly::TRIANGLE, k) => 4 + k * 2,
        (poly::SPHERE, _) => 2,
        (poly::CAPSULE | poly::CYLINDER, 0) => 2,
        (poly::CAPSULE | poly::CYLINDER, _) => 8,
        (poly::BOX, k) => 4 + k * 2,
        _ => return,
    };
    let flag = if p[0] & 7 == poly::TRIANGLE {
        u16::from_le_bytes([p[at], p[at + 1]]) & 0x8000
    } else {
        0
    };
    p[at..at + 2].copy_from_slice(&((v as u16 & 0x7FFF) | flag).to_le_bytes());
}

/// A polygon's radius, for spheres, capsules and cylinders.
pub fn poly_radius(p: &[u8; 16]) -> Option<f32> {
    matches!(p[0] & 7, poly::SPHERE | poly::CAPSULE | poly::CYLINDER).then(|| get_f32(p, 4))
}

/// A new raw polygon of `ty` over these vertices.
pub fn new_poly(ty: u8, verts: &[usize], radius: f32) -> [u8; 16] {
    let mut p = [0u8; 16];
    p[0] = ty & 7;
    match ty {
        poly::TRIANGLE => {
            for k in 0..3 {
                set_poly_vertex(&mut p, k, verts.get(k).copied().unwrap_or(0));
            }
            for k in 0..3 {
                put_u16(&mut p, 10 + k * 2, 0xFFFF);
            }
        }
        poly::BOX => {
            for k in 0..4 {
                set_poly_vertex(&mut p, k, verts.get(k).copied().unwrap_or(0));
            }
        }
        _ => {
            for k in 0..2 {
                set_poly_vertex(&mut p, k, verts.get(k).copied().unwrap_or(0));
            }
            put_f32(&mut p, 4, radius);
        }
    }
    p
}

impl Geom {
    pub fn poly(&self, i: usize) -> Polygon {
        self.polys.get(i).map_or(Polygon::Unknown, Polygon::parse)
    }

    /// A polygon's box in the bound's space.
    pub fn poly_box(&self, i: usize) -> (V3, V3) {
        let p = &self.polys[i];
        let (vi, n) = poly_vertices(p);
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for &v in &vi[..n] {
            let v = self.verts.get(v).copied().unwrap_or_default();
            lo = vmin(lo, v);
            hi = vmax(hi, v);
        }
        if let Some(r) = poly_radius(p) {
            lo = sub(lo, [r; 3]);
            hi = add(hi, [r; 3]);
        }
        if n == 0 {
            return ([0.; 3], [0.; 3]);
        }
        (lo, hi)
    }

    fn touch(&mut self) {
        self.dirty = true;
        self.bvh = None;
    }

    pub fn set_radius(&mut self, i: usize, r: f32) {
        if let Some(p) = self.polys.get_mut(i)
            && poly_radius(p).is_some()
        {
            put_f32(p, 4, r);
            self.touch();
        }
    }

    pub fn add_vertex(&mut self, v: V3) -> usize {
        self.verts.push(v);
        if let Some(s) = &mut self.shrunk {
            s.push(v);
        }
        if let Some(c) = &mut self.colours {
            c.push(0);
        }
        self.touch();
        self.verts.len() - 1
    }

    /// Gives polygon `i` vertices of its own: each one another polygon also uses is copied
    /// and the polygon pointed at the copy, so moving it leaves its neighbours as they are.
    /// True when any vertex was shared.
    pub fn detach_poly(&mut self, i: usize) -> bool {
        let Some(raw) = self.polys.get(i).copied() else { return false };
        let (vi, c) = poly_vertices(&raw);
        let mut used = [false; 4];
        for (k, p) in self.polys.iter().enumerate() {
            if k == i {
                continue;
            }
            let (o, n) = poly_vertices(p);
            for (u, v) in used.iter_mut().zip(&vi[..c]) {
                *u |= o[..n].contains(v);
            }
        }
        let mut any = false;
        for k in 0..c {
            // A vertex the polygon itself names twice is split once, by its first use.
            if !used[k] || vi[..k].contains(&vi[k]) {
                continue;
            }
            let Some(&at) = self.verts.get(vi[k]) else { continue };
            let shrunk = self.shrunk.as_ref().and_then(|s| s.get(vi[k]).copied());
            let colour = self.colours.as_ref().and_then(|s| s.get(vi[k]).copied());
            let new = self.add_vertex(at);
            if let (Some(s), Some(v)) = (&mut self.shrunk, shrunk) {
                s[new] = v;
            }
            if let (Some(s), Some(v)) = (&mut self.colours, colour) {
                s[new] = v;
            }
            for j in k..c {
                if vi[j] == vi[k] {
                    set_poly_vertex(&mut self.polys[i], j, new);
                }
            }
            any = true;
        }
        any
    }

    /// Adds a polygon over new vertices; its index.
    pub fn add_poly(&mut self, ty: u8, at: &[V3], radius: f32, mat: Material) -> usize {
        let vi: Vec<usize> = at.iter().map(|&v| self.add_vertex(v)).collect();
        self.polys.push(new_poly(ty, &vi, radius));
        self.mats.push(mat);
        self.touch();
        self.polys.len() - 1
    }

    /// Removes a vertex and every polygon on it.
    pub fn delete_vertex(&mut self, v: usize) -> bool {
        if v >= self.verts.len() {
            return false;
        }
        let mut i = self.polys.len();
        while i > 0 {
            i -= 1;
            let (vi, n) = poly_vertices(&self.polys[i]);
            if vi[..n].contains(&v) {
                self.polys.remove(i);
                self.mats.remove(i);
            }
        }
        self.remove_vertex(v);
        self.touch();
        true
    }

    fn remove_vertex(&mut self, v: usize) {
        self.verts.remove(v);
        if let Some(s) = &mut self.shrunk
            && v < s.len()
        {
            s.remove(v);
        }
        if let Some(c) = &mut self.colours
            && v < c.len()
        {
            c.remove(v);
        }
        for p in &mut self.polys {
            let (vi, n) = poly_vertices(p);
            for (k, &x) in vi[..n].iter().enumerate() {
                if x > v {
                    set_poly_vertex(p, k, x - 1);
                }
            }
        }
    }

    /// Removes a polygon, and its vertices that nothing else uses.
    pub fn delete_poly(&mut self, i: usize) -> bool {
        if i >= self.polys.len() {
            return false;
        }
        let (vi, n) = poly_vertices(&self.polys[i]);
        self.polys.remove(i);
        self.mats.remove(i);
        let mut gone: Vec<usize> = vi[..n].to_vec();
        gone.sort_unstable();
        gone.dedup();
        for &v in gone.iter().rev() {
            let used = self.polys.iter().any(|p| {
                let (vj, m) = poly_vertices(p);
                vj[..m].contains(&v)
            });
            if !used && v < self.verts.len() {
                self.remove_vertex(v);
            }
        }
        self.touch();
        true
    }

    /// Removes several polygons and vertices at once, as [`Self::delete_poly`] and
    /// [`Self::delete_vertex`] would each, all named by their numbers before any went. False
    /// when there are none of them here.
    pub fn delete_many(&mut self, polys: &[usize], verts: &[usize]) -> bool {
        const NONE: usize = usize::MAX;
        let mut dead_v = vec![false; self.verts.len()];
        let mut any = false;
        for &v in verts {
            if let Some(d) = dead_v.get_mut(v) {
                *d = true;
                any = true;
            }
        }
        let mut dead_p: Vec<bool> = self
            .polys
            .iter()
            .map(|p| {
                let (vi, n) = poly_vertices(p);
                vi[..n].iter().any(|&v| dead_v.get(v) == Some(&true))
            })
            .collect();
        for &i in polys {
            if let Some(d) = dead_p.get_mut(i) {
                *d = true;
                any = true;
            }
        }
        if !any {
            return false;
        }
        // The vertices of the named polygons go too, where no polygon left uses them.
        let mut used = vec![false; self.verts.len()];
        for (p, _) in self.polys.iter().zip(&dead_p).filter(|(_, d)| !**d) {
            let (vi, n) = poly_vertices(p);
            for &v in &vi[..n] {
                if let Some(u) = used.get_mut(v) {
                    *u = true;
                }
            }
        }
        for p in polys.iter().filter_map(|&i| self.polys.get(i)) {
            let (vi, n) = poly_vertices(p);
            for &v in &vi[..n] {
                if used.get(v) == Some(&false) {
                    dead_v[v] = true;
                }
            }
        }
        fn keep<T>(list: &mut Vec<T>, dead: &[bool]) {
            let mut i = 0;
            list.retain(|_| {
                i += 1;
                dead.get(i - 1) != Some(&true)
            });
        }
        keep(&mut self.polys, &dead_p);
        keep(&mut self.mats, &dead_p);
        keep(&mut self.verts, &dead_v);
        if let Some(s) = &mut self.shrunk {
            keep(s, &dead_v);
        }
        if let Some(c) = &mut self.colours {
            keep(c, &dead_v);
        }
        let mut next = 0;
        let map: Vec<usize> = dead_v
            .iter()
            .map(|&d| {
                if d {
                    return NONE;
                }
                next += 1;
                next - 1
            })
            .collect();
        for p in &mut self.polys {
            let (vi, n) = poly_vertices(p);
            for (k, &v) in vi[..n].iter().enumerate() {
                if let Some(&to) = map.get(v).filter(|&&to| to != v && to != NONE) {
                    set_poly_vertex(p, k, to);
                }
            }
        }
        self.touch();
        true
    }
}

impl Polygon {
    /// A polygon from its 16 bytes.
    pub fn parse(p: &[u8; 16]) -> Polygon {
        let u = |at: usize| u16::from_le_bytes([p[at], p[at + 1]]);
        let i = |at: usize| i16::from_le_bytes([p[at], p[at + 1]]);
        match p[0] & 7 {
            0 => Polygon::Triangle {
                area: f32::from_bits(get_u32(p, 0) & !7),
                v: [u(4) & 0x7FFF, u(6) & 0x7FFF, u(8) & 0x7FFF],
                edges: [i(10), i(12), i(14)],
            },
            1 => Polygon::Sphere { v: u(2), radius: get_f32(p, 4) },
            2 => Polygon::Capsule { v: [u(2), u(8)], radius: get_f32(p, 4) },
            3 => Polygon::Box { v: [i(4), i(6), i(8), i(10)] },
            4 => Polygon::Cylinder { v: [u(2), u(8)], radius: get_f32(p, 4) },
            _ => Polygon::Unknown,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Parts.

/// Where a part sits: the child indices down to it, and its matrix in the file.
#[derive(Clone, Debug)]
pub struct PartPath {
    pub path: Vec<usize>,
    pub world: M4,
}

impl Ybn {
    /// Every leaf bound, depth first, with its placement in the world.
    pub fn for_each_part<'a>(&'a self, mut f: impl FnMut(u16, &'a Node, &M4)) {
        fn go<'a>(
            n: &'a Node,
            m: &M4,
            id: &mut u32,
            f: &mut dyn FnMut(u16, &'a Node, &M4),
            d: u32,
        ) {
            match &n.body {
                Body::Composite(c) if d < 8 => {
                    for ch in &c.children {
                        go(&ch.node, &mul(&ch.matrix, m), id, f, d + 1);
                    }
                }
                Body::Composite(_) => {}
                _ => {
                    if *id <= u16::MAX as u32 {
                        f(*id as u16, n, m);
                    }
                    *id += 1;
                }
            }
        }
        let mut id = 0;
        go(&self.root, &self.placed_root(), &mut id, &mut f, 0);
    }

    pub fn part_count(&self) -> usize {
        let mut n = 0;
        self.for_each_part(|_, _, _| n += 1);
        n
    }

    /// The child indices down to part `id` and its placement.
    pub fn part_path(&self, id: u16) -> Option<PartPath> {
        fn go(n: &Node, m: &M4, id: &mut u32, want: u32, path: &mut Vec<usize>) -> Option<M4> {
            match &n.body {
                Body::Composite(c) => {
                    if path.len() >= 8 {
                        return None;
                    }
                    for (i, ch) in c.children.iter().enumerate() {
                        path.push(i);
                        if let Some(w) = go(&ch.node, &mul(&ch.matrix, m), id, want, path) {
                            return Some(w);
                        }
                        path.pop();
                    }
                    None
                }
                _ => {
                    let hit = *id == want;
                    *id += 1;
                    hit.then_some(*m)
                }
            }
        }
        let mut path = Vec::new();
        let mut i = 0;
        let world = go(&self.root, &self.placed_root(), &mut i, id as u32, &mut path)?;
        Some(PartPath { path, world })
    }

    pub fn part(&self, id: u16) -> Option<(&Node, M4)> {
        let p = self.part_path(id)?;
        let mut n = &self.root;
        for &i in &p.path {
            let Body::Composite(c) = &n.body else { return None };
            n = &c.children.get(i)?.node;
        }
        Some((n, p.world))
    }

    /// Part `id` for changing, with every composite above it marked changed.
    pub fn part_mut(&mut self, id: u16) -> Option<(&mut Node, M4)> {
        let p = self.part_path(id)?;
        let mut n = &mut self.root;
        for &i in &p.path {
            let Body::Composite(c) = &mut n.body else { return None };
            c.dirty = true;
            n = &mut c.children.get_mut(i)?.node;
        }
        Some((n, p.world))
    }

    /// The composite holding part `id` and its index there; `None` for a root leaf.
    fn parent_of(&mut self, id: u16) -> Option<(&mut Comp, usize, M4)> {
        let p = self.part_path(id)?;
        let (&last, up) = p.path.split_last()?;
        let mut m = self.placed_root();
        let mut n = &mut self.root;
        for &i in up {
            let Body::Composite(c) = &mut n.body else { return None };
            c.dirty = true;
            let ch = c.children.get_mut(i)?;
            m = mul(&ch.matrix, &m);
            n = &mut ch.node;
        }
        let Body::Composite(c) = &mut n.body else { return None };
        c.dirty = true;
        Some((c, last, m))
    }

    /// A part's composite flags, when it is a composite's child.
    pub fn part_flags(&self, id: u16) -> Option<([u32; 2], [u32; 2])> {
        let p = self.part_path(id)?;
        let (&last, up) = p.path.split_last()?;
        let mut n = &self.root;
        for &i in up {
            let Body::Composite(c) = &n.body else { return None };
            n = &c.children.get(i)?.node;
        }
        let Body::Composite(c) = &n.body else { return None };
        let ch = c.children.get(last)?;
        Some((ch.flags, ch.flags2))
    }

    pub fn set_part_flags(&mut self, id: u16, flags: [u32; 2], flags2: [u32; 2]) {
        if let Some((c, i, _)) = self.parent_of(id)
            && let Some(ch) = c.children.get_mut(i)
        {
            ch.flags = flags;
            ch.flags2 = flags2;
        }
    }

    /// Places part `id` in the world: a child's matrix, or the whole file's for a root leaf.
    pub fn set_part_world(&mut self, id: u16, world: M4) {
        if let Some((c, i, parent)) = self.parent_of(id) {
            if let Some(ch) = c.children.get_mut(i) {
                ch.matrix = mul(&world, &inverse(&parent));
                ch.bbox = None;
            }
        } else if self.part_path(id).is_some() {
            self.root_matrix = self.unplaced(&world);
        }
    }

    /// Moves the whole file.
    pub fn translate(&mut self, d: V3) {
        let mut m = self.placed_root();
        for k in 0..3 {
            m[12 + k] += d[k];
        }
        self.root_matrix = self.unplaced(&m);
    }

    /// The file's own placement as the world sees it.
    #[inline]
    fn placed_root(&self) -> M4 {
        if self.place == IDENTITY { self.root_matrix } else { mul(&self.root_matrix, &self.place) }
    }

    /// A world placement of the whole file, as the file's own.
    #[inline]
    fn unplaced(&self, world: &M4) -> M4 {
        if self.place == IDENTITY { *world } else { mul(world, &inverse(&self.place)) }
    }

    /// A vertex of part `id` in the world.
    pub fn vertex_world(&self, id: u16, v: usize) -> Option<V3> {
        let (n, m) = self.part(id)?;
        Some(apply(&m, *n.geometry()?.verts.get(v)?))
    }

    /// Moves vertices of part `id` to world positions.
    pub fn set_vertices_world(&mut self, id: u16, at: &[(usize, V3)]) {
        let Some((n, m)) = self.part_mut(id) else { return };
        let inv = inverse(&m);
        let Some(g) = n.geometry_mut() else { return };
        for &(v, p) in at {
            if let Some(x) = g.verts.get_mut(v) {
                *x = apply(&inv, p);
            }
        }
        g.touch();
    }

    /// Adds a leaf bound beside part `near` (in its composite), or into the root composite,
    /// placed at `world`. A file whose root is a single bound gets a composite around it.
    /// Returns the new part's id.
    pub fn add_part(&mut self, node: Node, near: Option<u16>, world: M4) -> Option<u16> {
        if !matches!(self.root.body, Body::Composite(_)) {
            let old = std::mem::replace(&mut self.root, Node::new(BoundType::Composite)?);
            let m = std::mem::replace(&mut self.root_matrix, IDENTITY);
            if let Body::Composite(c) = &mut self.root.body {
                c.children.push(Child {
                    node: old,
                    matrix: m,
                    flags: [0; 2],
                    flags2: [0; 2],
                    bbox: None,
                });
            }
        }
        let flags = near.and_then(|p| self.part_flags(p));
        let (path, parent) = match near.and_then(|p| self.part_path(p)) {
            Some(p) if !p.path.is_empty() => {
                let up = &p.path[..p.path.len() - 1];
                let mut m = self.placed_root();
                let mut n = &self.root;
                for &i in up {
                    let Body::Composite(c) = &n.body else { return None };
                    m = mul(&c.children[i].matrix, &m);
                    n = &c.children[i].node;
                }
                (up.to_vec(), m)
            }
            _ => (Vec::new(), self.placed_root()),
        };
        let mut n = &mut self.root;
        for &i in &path {
            let Body::Composite(c) = &mut n.body else { return None };
            c.dirty = true;
            n = &mut c.children.get_mut(i)?.node;
        }
        let Body::Composite(c) = &mut n.body else { return None };
        c.dirty = true;
        let (f1, f2) = flags.unwrap_or(([0; 2], [0; 2]));
        c.children.push(Child {
            node,
            matrix: mul(&world, &inverse(&parent)),
            flags: f1,
            flags2: f2,
            bbox: None,
        });
        // Its id: count the parts before it in depth-first order.
        let target: Vec<usize> = path.iter().copied().chain([c.children.len() - 1]).collect();
        (0..self.part_count() as u16).find(|&p| self.part_path(p).is_some_and(|q| q.path == target))
    }

    /// Removes part `id` from its composite; a file's only bound stays.
    pub fn delete_part(&mut self, id: u16) -> bool {
        if self.part_count() <= 1 {
            return false;
        }
        let Some((c, i, _)) = self.parent_of(id) else { return false };
        if i >= c.children.len() {
            return false;
        }
        c.children.remove(i);
        true
    }

    /// A copy of part `id`'s bound, for duplicating.
    pub fn part_node(&self, id: u16) -> Option<Node> {
        self.part(id).map(|(n, _)| n.clone())
    }

    /// The file's box in the world.
    pub fn world_box(&self) -> (V3, V3) {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        self.for_each_part(|_, n, m| {
            let (a, b) = node_box(n);
            let (a, b) = transform_box(m, a, b);
            lo = vmin(lo, a);
            hi = vmax(hi, b);
        });
        if lo[0] > hi[0] {
            return ([0.; 3], [0.; 3]);
        }
        (lo, hi)
    }
}

/// A leaf's box in its own space: from its vertices for a changed mesh, else its header's.
pub fn node_box(n: &Node) -> (V3, V3) {
    if let Some(g) = n.geometry()
        && g.dirty
    {
        return geom_box(g, n.margin());
    }
    (n.box_min(), n.box_max())
}

fn geom_box(g: &Geom, margin: f32) -> (V3, V3) {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for i in 0..g.polys.len() {
        let (a, b) = g.poly_box(i);
        lo = vmin(lo, a);
        hi = vmax(hi, b);
    }
    if lo[0] > hi[0] {
        for v in &g.verts {
            lo = vmin(lo, *v);
            hi = vmax(hi, *v);
        }
    }
    if lo[0] > hi[0] {
        return ([0.; 3], [0.; 3]);
    }
    (sub(lo, [margin; 3]), add(hi, [margin; 3]))
}

// ---------------------------------------------------------------------------------------------
// Rebuilding what edits invalidate.

impl Geom {
    /// Links each triangle edge to the triangle across it, as CodeWalker's
    /// `UpdateEdgeIndices`: an edge shared by more than two keeps the first's link.
    fn update_edges(&mut self) {
        use std::collections::HashMap;
        // Edge -> (first triangle, its edge slot, second triangle and slot).
        let mut edges: HashMap<(usize, usize), (usize, usize, Option<(usize, usize)>)> =
            HashMap::with_capacity(self.polys.len() * 2);
        let mut extra: Vec<(usize, usize, usize)> = Vec::new();
        for (ti, p) in self.polys.iter().enumerate() {
            if p[0] & 7 != poly::TRIANGLE {
                continue;
            }
            let (v, _) = poly_vertices(p);
            for k in 0..3 {
                let (a, b) = (v[k], v[(k + 1) % 3]);
                let key = (a.min(b), a.max(b));
                match edges.get_mut(&key) {
                    Some(e) if e.2.is_some() => extra.push((ti, k, e.0)),
                    Some(e) => e.2 = Some((ti, k)),
                    None => {
                        edges.insert(key, (ti, k, None));
                    }
                }
            }
        }
        let set = |polys: &mut [[u8; 16]], t: usize, k: usize, to: i32| {
            put_u16(&mut polys[t], 10 + k * 2, if to < 0 { 0xFFFF } else { to as u16 });
        };
        for &(t, k, to) in &extra {
            set(&mut self.polys, t, k, to as i32);
        }
        for (t1, k1, second) in edges.into_values() {
            match second {
                None => set(&mut self.polys, t1, k1, -1),
                Some((t2, k2)) => {
                    set(&mut self.polys, t1, k1, t2 as i32);
                    set(&mut self.polys, t2, k2, t1 as i32);
                }
            }
        }
    }

    fn update_areas(&mut self) {
        for p in &mut self.polys {
            if p[0] & 7 != poly::TRIANGLE {
                continue;
            }
            let (v, _) = poly_vertices(p);
            let at = |i: usize| self.verts.get(i).copied().unwrap_or_default();
            let a = len(cross(sub(at(v[1]), at(v[0])), sub(at(v[2]), at(v[0])))) * 0.5;
            put_u32(p, 0, (a.to_bits() & !7) | poly::TRIANGLE as u32);
        }
    }

    /// Normals of each vertex from the triangles on it, for the fallback shrink.
    fn vertex_normals(&self) -> Vec<V3> {
        let mut n = vec![[0f32; 3]; self.verts.len()];
        for p in &self.polys {
            if p[0] & 7 != poly::TRIANGLE {
                continue;
            }
            let (v, _) = poly_vertices(p);
            if v[..3].iter().any(|&i| i >= self.verts.len()) {
                continue;
            }
            let (p1, p2, p3) = (self.verts[v[0]], self.verts[v[1]], self.verts[v[2]]);
            let f = norm(cross(sub(p1, p2), sub(p3, p2)));
            for &i in &v[..3] {
                n[i] = add(n[i], f);
            }
        }
        n.into_iter().map(norm).collect()
    }

    /// CodeWalker's `ShrinkPolysByMargin`: each vertex pulled in along its faces' normals.
    fn shrink_by(&self, margin: f32) -> Vec<V3> {
        let mut verts = self.verts.clone();
        let vc = verts.len();
        let tri = |i: usize| {
            let p = &self.polys[i];
            (p[0] & 7 == poly::TRIANGLE).then(|| {
                let (v, _) = poly_vertices(p);
                let e = |k: usize| i16::from_le_bytes([p[10 + k * 2], p[11 + k * 2]]) as i32;
                ([v[0], v[1], v[2]], [e(0), e(1), e(2)])
            })
        };
        let normals: Vec<V3> = (0..self.polys.len())
            .map(|i| match tri(i) {
                Some((v, _)) if v.iter().all(|&x| x < vc) => {
                    let (v1, v2, v3) = (self.verts[v[0]], self.verts[v[1]], self.verts[v[2]]);
                    norm(cross(sub(v3, v2), sub(v1, v2)))
                }
                _ => [0.; 3],
            })
            .collect();
        let mut done = vec![false; vc];
        let neg = -margin;
        let mut ns = [[0f32; 3]; 64];
        for pi in 0..self.polys.len() {
            let Some((tv, te)) = tri(pi) else { continue };
            for pv in 0..3 {
                let vi = tv[pv];
                if vi >= vc || done[vi] {
                    continue;
                }
                done[vi] = true;
                let vertex = verts[vi];
                let normal = normals[pi];
                ns[0] = normal;
                let mut avg = normal;
                let mut prev = pi as i32;
                let mut count = 1usize;
                let mut ncount = 0usize;
                let mut nb = te[(pv + 2) % 3];
                if nb < 0 {
                    nb = te[pv];
                }
                while nb >= 0 && (nb as usize) < self.polys.len() {
                    let nn = normals[nb as usize];
                    avg = add(avg, nn);
                    ns[ncount + 1] = nn;
                    count += 1;
                    ncount += 1;
                    let mut next = -1;
                    if let Some((nv, ne)) = tri(nb as usize) {
                        for j in 0..3 {
                            let n2 = (j + 1) % 3;
                            if nv[n2] == vi {
                                next = ne[j];
                                if next == prev {
                                    next = ne[n2];
                                }
                                prev = nb;
                                break;
                            }
                        }
                    }
                    nb = next;
                    if next == pi as i32 || ncount >= 63 {
                        break;
                    }
                }
                let avg = norm(avg);
                if count == 1 {
                    verts[vi] = add(vertex, scale(normal, neg));
                    continue;
                }
                if count == 2 {
                    let c = cross(normal, ns[1]);
                    let m2 = dot(c, c);
                    if m2 < 0.1 {
                        verts[vi] = add(vertex, scale(normal, neg));
                        continue;
                    }
                    ns[2] = scale(c, 1. / m2.sqrt());
                    count = 3;
                }
                let nn = count - 1;
                let mut shrunk = add(vertex, scale(avg, neg));
                for i in 0..nn.saturating_sub(1) {
                    for j in 0..nn - i - 1 {
                        for k in 0..nn - j - i - 1 {
                            let (n1, n2, n3) = (ns[i], ns[i + j + 1], ns[i + j + k + 2]);
                            let c23 = cross(n2, n3);
                            let d = dot(n1, c23);
                            if d.abs() > 0.25 {
                                let c31 = cross(n3, n1);
                                let c12 = cross(n1, n2);
                                let nnorm = scale(add(add(c23, c31), c12), 1. / d);
                                let cand = add(vertex, scale(nnorm, neg));
                                if dot(sub(cand, vertex), sub(cand, vertex))
                                    > dot(sub(shrunk, vertex), sub(shrunk, vertex))
                                {
                                    shrunk = cand;
                                }
                            }
                        }
                    }
                }
                verts[vi] = shrunk;
            }
        }
        verts
    }

    /// CodeWalker's `CheckShrunkPolys`: no vertex's path inward crosses a triangle.
    fn shrink_ok(&self, verts: &[V3]) -> bool {
        let vc = verts.len();
        let tris: Vec<[usize; 3]> = self
            .polys
            .iter()
            .filter(|p| p[0] & 7 == poly::TRIANGLE)
            .map(|p| {
                let (v, _) = poly_vertices(p);
                [v[0], v[1], v[2]]
            })
            .collect();
        if tris.iter().any(|t| t.iter().any(|&i| i >= vc)) {
            return false;
        }
        for i in 0..vc {
            let (v, s) = (self.verts[i], verts[i]);
            let d = sub(v, s);
            let l = len(d);
            if l == 0. {
                continue;
            }
            let d = scale(d, 1. / l);
            for t in &tris {
                if t.contains(&i) {
                    continue;
                }
                for src in [&self.verts[..], verts] {
                    let p = [src[t[0]], src[t[1]], src[t[2]]];
                    if ray_tri(s, d, &p).is_some_and(|h| h <= l) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// CodeWalker's `CalculateVertsShrunk`, for a plain mesh whose box is `min..max`.
    fn calculate_shrunk(&mut self, margin: f32, min: V3, max: V3) {
        let size = scale(sub(max, min), 0.5).map(f32::abs);
        let mut m = margin.min(size[0]).min(size[1]).min(size[2]);
        let mut out = None;
        // Checking is quadratic; past a few thousand vertices take the fallback directly.
        let check = self.verts.len() * self.polys.len() <= 50_000_000;
        while check && m > 1e-6 {
            let v = self.shrink_by(m);
            if self.shrink_ok(&v) {
                out = Some(v);
                break;
            }
            m *= 0.5;
        }
        let Some(mut v) = out else {
            let n = self.vertex_normals();
            self.shrunk =
                Some(self.verts.iter().zip(n).map(|(&v, n)| add(v, scale(n, -margin))).collect());
            return;
        };
        let m = m.max(0.025);
        let (lo, hi) = (add(min, [m; 3]), sub(max, [m; 3]));
        for x in &mut v {
            *x = vmax(vmin(*x, hi), lo);
        }
        self.shrunk = Some(v);
    }

    /// CodeWalker's `CalculateOctants`: for each octant, the shrunk vertices that nothing
    /// else lies beyond in that direction.
    fn calculate_octants(&mut self) {
        let Some(s) = &self.shrunk else {
            self.octants = None;
            return;
        };
        const FLIP: [V3; 8] = [
            [1., 1., 1.],
            [-1., 1., 1.],
            [1., -1., 1.],
            [-1., -1., 1.],
            [1., 1., -1.],
            [-1., 1., -1.],
            [1., -1., -1.],
            [-1., -1., -1.],
        ];
        let shadowed = |a: V3, b: V3, o: usize| {
            let d = sub(b, a);
            let f = FLIP[o];
            d[0] * f[0] >= 0. && d[1] * f[1] >= 0. && d[2] * f[2] >= 0.
        };
        let mut out: [Vec<u32>; 8] = Default::default();
        for (o, list) in out.iter_mut().enumerate() {
            let mut cur: Vec<u32> = Vec::new();
            for (i1, &v) in s.iter().enumerate() {
                let mut keep = true;
                let mut next: Vec<u32> = Vec::with_capacity(cur.len() + 1);
                for &i2 in &cur {
                    let v2 = s[i2 as usize];
                    if shadowed(v, v2, o) {
                        keep = false;
                        break;
                    }
                    if !shadowed(v2, v, o) {
                        next.push(i2);
                    }
                }
                if !keep {
                    continue;
                }
                next.push(i1 as u32);
                cur = next;
            }
            *list = cur;
        }
        self.octants = Some(Box::new(out));
    }
}

/// Möller-Trumbore, both faces.
fn ray_tri(o: V3, d: V3, t: &[V3; 3]) -> Option<f32> {
    let (e1, e2) = (sub(t[1], t[0]), sub(t[2], t[0]));
    let p = cross(d, e2);
    let det = dot(e1, p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1. / det;
    let s = sub(o, t[0]);
    let u = dot(s, p) * inv;
    if !(0. ..=1.).contains(&u) {
        return None;
    }
    let q = cross(s, e1);
    let v = dot(d, q) * inv;
    if v < 0. || u + v > 1. {
        return None;
    }
    let h = dot(e2, q) * inv;
    (h >= 0.).then_some(h)
}

// ---------------------------------------------------------------------------------------------
// Bounding volume trees, as CodeWalker's BVHBuilder makes them.

struct BItem {
    min: V3,
    max: V3,
    index: usize,
}

struct BNode {
    children: Vec<BNode>,
    items: Vec<usize>,
    min: V3,
    max: V3,
    index: usize,
}

impl BNode {
    fn total_nodes(&self) -> usize {
        1 + self.children.iter().map(BNode::total_nodes).sum::<usize>()
    }
    fn total_items(&self) -> usize {
        self.items.len() + self.children.iter().map(BNode::total_items).sum::<usize>()
    }

    fn build(items: Vec<usize>, all: &[BItem], threshold: usize) -> BNode {
        let mut n = BNode { children: Vec::new(), items, min: [0.; 3], max: [0.; 3], index: 0 };
        n.update(all);
        if n.items.len() <= threshold {
            return n;
        }
        let mut avg = [0f32; 3];
        for &i in &n.items {
            avg = add(avg, add(all[i].min, all[i].max));
        }
        let avg = scale(avg, 0.5 / n.items.len() as f32);
        let mut counts = [0usize; 3];
        for &i in &n.items {
            let c = scale(add(all[i].min, all[i].max), 0.5);
            for k in 0..3 {
                if c[k] < avg[k] {
                    counts[k] += 1;
                }
            }
        }
        let target = n.items.len() as f32 / 2.;
        let d = counts.map(|c| (target - c as f32).abs());
        let axis = if d[0] <= d[1] && d[0] <= d[2] {
            0
        } else if d[1] <= d[2] {
            1
        } else {
            2
        };
        let (mut l1, mut l2): (Vec<usize>, Vec<usize>) =
            n.items.iter().partition(|&&i| (all[i].min[axis] + all[i].max[axis]) * 0.5 > avg[axis]);
        if l1.is_empty() || l2.is_empty() {
            let mut l3: Vec<usize> = l1.into_iter().chain(l2).collect();
            let key = |i: usize| (all[i].min, all[i].max);
            l3.sort_by(|&a, &b| {
                let (ka, kb) = (key(a), key(b));
                cmp_v3(ka.0, kb.0).then_with(|| cmp_v3(ka.1, kb.1))
            });
            let h = l3.len() / 2;
            l2 = l3.split_off(h);
            l1 = l3;
        }
        n.items = Vec::new();
        let mut c = vec![BNode::build(l1, all, threshold), BNode::build(l2, all, threshold)];
        c.sort_by_key(|b| std::cmp::Reverse(b.total_items()));
        n.children = c;
        n
    }

    fn update(&mut self, all: &[BItem]) {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for &i in &self.items {
            lo = vmin(lo, all[i].min);
            hi = vmax(hi, all[i].max);
        }
        for c in &self.children {
            lo = vmin(lo, c.min);
            hi = vmax(hi, c.max);
        }
        self.min = lo;
        self.max = hi;
    }

    fn number(&mut self, next: &mut usize) {
        self.index = *next;
        *next += 1;
        for c in &mut self.children {
            c.number(next);
        }
    }

    fn gather<'a>(&'a self, out: &mut Vec<&'a BNode>) {
        out.push(self);
        for c in &self.children {
            c.gather(out);
        }
    }

    fn trees<'a>(&'a self, out: &mut Vec<&'a BNode>) {
        if self.total_nodes() > 127 && !self.children.is_empty() {
            for c in &self.children {
                c.trees(out);
            }
        } else {
            out.push(self);
        }
    }
}

/// SharpDX's `Vector3.CompareTo`: by length squared... CodeWalker sorts by it; any total order
/// works for the fallback split, so compare componentwise.
fn cmp_v3(a: V3, b: V3) -> std::cmp::Ordering {
    a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])).then(a[2].total_cmp(&b[2]))
}

/// Builds a tree over `items`; returns it and the order the items must be stored in for its
/// leaves (each leaf names a run of items).
fn build_bvh(items: &[BItem], threshold: usize) -> (Bvh, Vec<usize>) {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for it in items {
        lo = vmin(lo, it.min);
        hi = vmax(hi, it.max);
    }
    if items.is_empty() {
        lo = [0.; 3];
        hi = [0.; 3];
    }
    let cen = scale(add(lo, hi), 0.5);
    let q = scale(vmax(sub(lo, cen).map(f32::abs), sub(hi, cen).map(f32::abs)), 1. / 32767.);
    let q = q.map(|x| if x > 0. { x } else { 1e-7 });
    let qi = q.map(|x| 1. / x);
    let mut root = BNode::build((0..items.len()).collect(), items, threshold);
    root.number(&mut 0);
    let mut nodes: Vec<&BNode> = Vec::new();
    root.gather(&mut nodes);
    let mut order = Vec::with_capacity(items.len());
    let mut first = vec![0usize; nodes.len()];
    if threshold > 1 {
        for (ni, n) in nodes.iter().enumerate() {
            first[ni] = order.len();
            order.extend(n.items.iter().map(|&i| items[i].index));
        }
    } else {
        order.extend(items.iter().map(|it| it.index));
        for (ni, n) in nodes.iter().enumerate() {
            first[ni] = n.items.first().map_or(0, |&i| items[i].index);
        }
    }
    let quant = |v: V3, up: bool| -> [i16; 3] {
        let s = sub(v, cen);
        std::array::from_fn(|k| {
            let x = s[k] * qi[k];
            let x = if up { x.ceil() } else { x.floor() };
            x.clamp(-32767., 32767.) as i16
        })
    };
    let rec = |min: V3, max: V3, a: i16, b: i16| -> [u8; 16] {
        let mut r = [0u8; 16];
        let (lo, hi) = (quant(min, false), quant(max, true));
        for k in 0..3 {
            r[k * 2..k * 2 + 2].copy_from_slice(&lo[k].to_le_bytes());
            r[6 + k * 2..8 + k * 2].copy_from_slice(&hi[k].to_le_bytes());
        }
        r[12..14].copy_from_slice(&a.to_le_bytes());
        r[14..16].copy_from_slice(&b.to_le_bytes());
        r
    };
    let mut out_nodes: Vec<[u8; 16]> = nodes
        .iter()
        .enumerate()
        .map(|(ni, n)| {
            let tn = n.total_nodes();
            let (id, count) =
                if tn <= 1 { (first[ni] as i16, n.total_items() as i16) } else { (tn as i16, 0) };
            rec(n.min, n.max, id, count)
        })
        .collect();
    let node_count = out_nodes.len() as u32;
    if threshold <= 1 {
        let mut empty = [0u8; 16];
        empty[12] = 1;
        while out_nodes.len() < items.len() * 2 + 1 {
            out_nodes.push(empty);
        }
    }
    let mut trees: Vec<&BNode> = Vec::new();
    root.trees(&mut trees);
    let out_trees: Vec<[u8; 16]> = trees
        .iter()
        .map(|t| rec(t.min, t.max, t.index as i16, (t.index + t.total_nodes()) as i16))
        .collect();
    let mut head = vec![0u8; 128];
    let nan = f32::NAN;
    let v4 = |h: &mut [u8], at: usize, v: V3| {
        put_v3(h, at, v);
        put_f32(h, at + 12, nan);
    };
    v4(&mut head, 0x20, lo);
    v4(&mut head, 0x30, hi);
    v4(&mut head, 0x40, cen);
    v4(&mut head, 0x50, qi);
    v4(&mut head, 0x60, q);
    (Bvh { head, nodes: out_nodes, node_count, trees: out_trees }, order)
}

// ---------------------------------------------------------------------------------------------
// Writing.

#[derive(Default)]
struct W {
    blocks: Vec<Vec<u8>>,
    /// (block, offset in it, target block, offset in the target).
    links: Vec<(usize, usize, usize, usize)>,
}

impl W {
    fn add(&mut self, d: Vec<u8>) -> usize {
        self.blocks.push(d);
        self.blocks.len() - 1
    }

    /// Adds `d` as a block pointed to from `at` in `from`, unless it is empty.
    fn child(&mut self, from: usize, at: usize, d: Vec<u8>) -> Option<usize> {
        if d.is_empty() {
            return None;
        }
        let id = self.add(d);
        self.links.push((from, at, id, 0));
        Some(id)
    }
}

fn quantize(v: V3, c: V3, q: V3) -> [u8; 6] {
    let mut o = [0u8; 6];
    for k in 0..3 {
        let x = ((v[k] - c[k]) / q[k]).round().clamp(-32767., 32767.) as i16;
        o[k * 2..k * 2 + 2].copy_from_slice(&x.to_le_bytes());
    }
    o
}

fn bvh_blocks(w: &mut W, from: usize, at: usize, b: &Bvh) {
    let mut head = b.head.clone();
    head.resize(128, 0);
    put_u64(&mut head, 0, 0);
    put_u32(&mut head, 8, b.node_count.min(b.nodes.len() as u32));
    put_u32(&mut head, 0x0C, b.nodes.len() as u32);
    put_u64(&mut head, 0x70, 0);
    put_u16(&mut head, 0x78, b.trees.len() as u16);
    put_u16(&mut head, 0x7A, b.trees.len() as u16);
    put_u32(&mut head, 0x7C, 0);
    let id = w.add(head);
    w.links.push((from, at, id, 0));
    w.child(id, 0, b.nodes.concat());
    w.child(id, 0x70, b.trees.concat());
}

impl Node {
    /// Rebuilds what changed, children first.
    fn finish(&mut self) {
        let ty = self.ty();
        let margin = self.margin();
        match &mut self.body {
            Body::Simple => {}
            Body::Geometry(g) => {
                if !g.dirty {
                    return;
                }
                if ty == BoundType::Bvh {
                    let items: Vec<BItem> = (0..g.polys.len())
                        .map(|i| {
                            let (min, max) = g.poly_box(i);
                            BItem { min, max, index: i }
                        })
                        .collect();
                    if items.is_empty() {
                        g.bvh = None;
                    } else {
                        let (bvh, order) = build_bvh(&items, 4);
                        g.polys = order.iter().map(|&i| g.polys[i]).collect();
                        g.mats = order.iter().map(|&i| g.mats[i]).collect();
                        g.bvh = Some(bvh);
                    }
                }
                let (min, max) = if ty == BoundType::Bvh {
                    let (a, b) = geom_box(g, 0.);
                    (a, b)
                } else {
                    geom_box(g, margin)
                };
                let cen = scale(add(min, max), 0.5);
                put_v3(&mut self.head, 0x30, min);
                put_v3(&mut self.head, 0x20, max);
                put_v3(&mut self.head, 0x40, cen);
                put_v3(&mut self.head, 0x50, cen);
                put_f32(&mut self.head, 0x14, len(sub(max, cen)));
                // Vertices are stored relative to the middle, in steps that span the box.
                let (qmin, qmax) = (sub(min, [margin; 3]), add(max, [margin; 3]));
                let q = scale(sub(qmax, qmin), 0.5 / 32767.).map(|x| if x > 0. { x } else { 1e-7 });
                put_v3(&mut self.head, 0x90, q);
                put_v3(&mut self.head, 0xA0, cen);
                let Body::Geometry(g) = &mut self.body else { unreachable!() };
                g.update_edges();
                g.update_areas();
                if ty == BoundType::Geometry {
                    g.calculate_shrunk(margin, min, max);
                    g.calculate_octants();
                } else {
                    g.shrunk = None;
                    g.octants = None;
                }
            }
            Body::Composite(c) => {
                let changed = c.dirty || c.children.iter().any(|ch| ch.node.is_dirty());
                for ch in &mut c.children {
                    ch.node.finish();
                }
                if !changed {
                    return;
                }
                let boxes: Vec<(V3, V3)> = c
                    .children
                    .iter()
                    .map(|ch| transform_box(&ch.matrix, ch.node.box_min(), ch.node.box_max()))
                    .collect();
                for ch in &mut c.children {
                    ch.bbox = None;
                }
                c.bvh = if c.children.len() > 5 {
                    let items: Vec<BItem> = boxes
                        .iter()
                        .enumerate()
                        .map(|(i, &(min, max))| BItem { min, max, index: i })
                        .collect();
                    Some(build_bvh(&items, 1).0)
                } else {
                    None
                };
                let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
                for &(a, b) in &boxes {
                    lo = vmin(lo, a);
                    hi = vmax(hi, b);
                }
                if boxes.is_empty() {
                    lo = [0.; 3];
                    hi = [0.; 3];
                }
                let cen = scale(add(lo, hi), 0.5);
                put_v3(&mut self.head, 0x30, lo);
                put_v3(&mut self.head, 0x20, hi);
                put_v3(&mut self.head, 0x40, cen);
                put_v3(&mut self.head, 0x50, cen);
                put_f32(&mut self.head, 0x14, len(sub(hi, cen)));
            }
        }
    }

    /// Bakes a placement into the bound itself.
    fn bake(&mut self, m: &M4) {
        match &mut self.body {
            Body::Composite(c) => {
                for ch in &mut c.children {
                    ch.matrix = mul(&ch.matrix, m);
                    ch.bbox = None;
                }
                c.dirty = true;
            }
            Body::Geometry(g) => {
                for v in &mut g.verts {
                    *v = apply(m, *v);
                }
                g.touch();
            }
            Body::Simple => {
                let t = [m[12], m[13], m[14]];
                for at in [0x20, 0x30, 0x40, 0x50] {
                    let v = get_v3(&self.head, at);
                    put_v3(&mut self.head, at, add(v, t));
                }
            }
        }
    }

    fn write(&self, w: &mut W) -> usize {
        let mut head = self.head.clone();
        put_u32(&mut head, 4, 1);
        put_u64(&mut head, 8, 0);
        let id = w.add(head);
        match &self.body {
            Body::Simple => {}
            Body::Geometry(g) => {
                let h = &self.head;
                let (q, c) = (get_v3(h, 0x90), get_v3(h, 0xA0));
                let q = q.map(|x| if x != 0. { x } else { 1e-7 });
                let quant =
                    |v: &[V3]| -> Vec<u8> { v.iter().flat_map(|&v| quantize(v, c, q)).collect() };
                let n = g.verts.len();
                // Shrunk vertices must match the vertices one for one.
                let shrunk = g.shrunk.as_ref().filter(|s| s.len() == n);
                w.child(id, 0x78, shrunk.map(|s| quant(s)).unwrap_or_default());
                w.child(id, 0x88, g.polys.concat());
                w.child(id, 0xB0, quant(&g.verts));
                let cols = g.colours.as_ref().filter(|c| c.len() == n);
                w.child(
                    id,
                    0xB8,
                    cols.map_or_else(Vec::new, |c| {
                        c.iter().flat_map(|x| x.to_le_bytes()).collect()
                    }),
                );
                if let Some(o) = &g.octants {
                    let total: usize = o.iter().map(Vec::len).sum();
                    let mut d = vec![0u8; 96 + total * 4 + 32];
                    let mut at = 96;
                    for (i, items) in o.iter().enumerate() {
                        put_u32(&mut d, i * 4, items.len() as u32);
                        for (k, x) in items.iter().enumerate() {
                            put_u32(&mut d, at + k * 4, *x);
                        }
                        at += items.len() * 4;
                    }
                    let ob = w.add(d);
                    w.links.push((id, 0xC0, ob, 0));
                    w.links.push((id, 0xC8, ob, 32));
                    let mut at = 96;
                    for (i, items) in o.iter().enumerate() {
                        w.links.push((ob, 32 + i * 8, ob, at));
                        at += items.len() * 4;
                    }
                }
                // The material table, each distinct material once in first use order.
                let mut table: Vec<Material> = Vec::new();
                let mut idx: Vec<u8> = Vec::with_capacity(g.mats.len());
                for m in &g.mats {
                    let k = match table.iter().position(|t| t == m) {
                        Some(k) => k,
                        None => {
                            table.push(*m);
                            table.len() - 1
                        }
                    };
                    idx.push(k.min(255) as u8);
                }
                if table.is_empty() && !g.polys.is_empty() {
                    table.push(Material::default());
                }
                table.truncate(255);
                let count = table.len();
                let mut mt: Vec<u8> = table
                    .iter()
                    .flat_map(|m| m.data1.to_le_bytes().into_iter().chain(m.data2.to_le_bytes()))
                    .collect();
                if count > 0 {
                    mt.resize(count.max(4) * 8, 0);
                }
                w.child(id, 0xF0, mt);
                w.child(id, 0xF8, g.mat_colours.iter().flat_map(|x| x.to_le_bytes()).collect());
                w.child(id, 0x118, idx);
                if let Some(b) = g.bvh.as_ref().filter(|_| self.ty() == BoundType::Bvh) {
                    bvh_blocks(w, id, 0x130, b);
                }
                let h = &mut w.blocks[id];
                for at in [0x78, 0x88, 0xB0, 0xB8, 0xC0, 0xC8, 0xF0, 0xF8, 0x118] {
                    put_u64(h, at, 0);
                }
                put_u32(h, 0x84, n as u32);
                put_u32(h, 0xD0, n as u32);
                put_u32(h, 0xD4, g.polys.len() as u32);
                h[0x120] = count as u8;
                h[0x121] = g.mat_colours.len().min(255) as u8;
                if self.ty() == BoundType::Bvh {
                    put_u64(h, 0x130, 0);
                }
            }
            Body::Composite(c) => {
                let n = c.children.len();
                let arr = w.child(id, 0x70, vec![0u8; n * 8]);
                for (i, ch) in c.children.iter().enumerate() {
                    let cid = ch.node.write(w);
                    if let Some(a) = arr {
                        w.links.push((a, i * 8, cid, 0));
                    }
                }
                let mut tm = Vec::with_capacity(n * 64);
                let mut bx = Vec::with_capacity(n * 32);
                let mut f1 = Vec::with_capacity(n * 8);
                let mut f2 = Vec::with_capacity(n * 8);
                for ch in &c.children {
                    let mut m = ch.matrix;
                    m[3] = f32::from_bits(0);
                    m[7] = f32::from_bits(1);
                    m[11] = f32::from_bits(1);
                    m[15] = f32::from_bits(0);
                    tm.extend(m.iter().flat_map(|x| x.to_le_bytes()));
                    match ch.bbox {
                        Some(b) => bx.extend_from_slice(&b),
                        None => {
                            let (lo, hi) =
                                transform_box(&ch.matrix, ch.node.box_min(), ch.node.box_max());
                            let mut b = [0u8; 32];
                            put_v3(&mut b, 0, lo);
                            put_u32(&mut b, 12, 1);
                            put_v3(&mut b, 16, hi);
                            put_f32(&mut b, 28, ch.node.margin());
                            bx.extend_from_slice(&b);
                        }
                    }
                    f1.extend(ch.flags.iter().flat_map(|x| x.to_le_bytes()));
                    f2.extend(ch.flags2.iter().flat_map(|x| x.to_le_bytes()));
                }
                let t = w.child(id, 0x78, tm);
                if let Some(t) = t {
                    w.links.push((id, 0x80, t, 0));
                }
                w.child(id, 0x88, bx);
                w.child(id, 0x90, f1);
                w.child(id, 0x98, f2);
                if let Some(b) = &c.bvh {
                    bvh_blocks(w, id, 0xA8, b);
                }
                let h = &mut w.blocks[id];
                for at in [0x70, 0x78, 0x80, 0x88, 0x90, 0x98, 0xA8] {
                    put_u64(h, at, 0);
                }
                put_u16(h, 0xA0, n as u16);
                put_u16(h, 0xA2, n as u16);
            }
        }
        id
    }
}

impl Ybn {
    /// The file with everything that changed rebuilt.
    pub fn finished(&self) -> Ybn {
        let mut y = self.clone();
        if y.root_matrix != IDENTITY {
            let m = y.root_matrix;
            y.root.bake(&m);
            y.root_matrix = IDENTITY;
        }
        y.root.finish();
        y
    }

    /// The bound's blocks, the pointers between them as `(from, at, to, offset)` and the
    /// root block's index, for embedding the bound in another resource (a drawable or
    /// fragment). The pages info pointer at 8 is left null.
    pub fn blocks(&self) -> (Vec<Vec<u8>>, Vec<(usize, usize, usize, usize)>, usize) {
        let y = self.finished();
        let mut w = W::default();
        let root = y.root.write(&mut w);
        (w.blocks, w.links, root)
    }

    /// The whole `.ybn` file.
    pub fn write(&self) -> Vec<u8> {
        let y = self.finished();
        let mut w = W::default();
        let root = y.root.write(&mut w);
        let info = w.add(vec![0u8; PAGES_INFO]);
        let lens: Vec<usize> = w.blocks.iter().map(Vec::len).collect();
        let paged = lay_out(&lens);
        let mut mem = paged.memory();
        for (i, b) in w.blocks.iter().enumerate() {
            mem[paged.pos[i]..paged.pos[i] + b.len()].copy_from_slice(b);
        }
        for &(from, at, to, off) in &w.links {
            let va = SYSTEM_BASE + (paged.pos[to] + off) as u64;
            put_u64(&mut mem[paged.pos[from]..], at, va);
        }
        let v = get_u32(&w.blocks[root], 0);
        debug_assert_eq!(paged.pos[root], 0);
        file_base(&mut mem, v, &paged, info);
        rsc7(&mem, &paged, crate::bounds::YBN_VERSION)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounds::Bound;

    fn grid(n: usize) -> Ybn {
        let mut node = Node::new(BoundType::Bvh).unwrap();
        let g = node.geometry_mut().unwrap();
        for y in 0..=n {
            for x in 0..=n {
                g.verts.push([x as f32, y as f32, (x * y) as f32 * 0.01]);
            }
        }
        let at = |x: usize, y: usize| y * (n + 1) + x;
        for y in 0..n {
            for x in 0..n {
                let mat = Material { data1: (x % 3) as u32, data2: 0 };
                g.polys.push(new_poly(poly::TRIANGLE, &[at(x, y), at(x + 1, y), at(x, y + 1)], 0.));
                g.mats.push(mat);
                g.polys.push(new_poly(
                    poly::TRIANGLE,
                    &[at(x + 1, y), at(x + 1, y + 1), at(x, y + 1)],
                    0.,
                ));
                g.mats.push(mat);
            }
        }
        let mut comp = Ybn {
            root: Node::new(BoundType::Composite).unwrap(),
            root_matrix: IDENTITY,
            place: IDENTITY,
        };
        let mut m = IDENTITY;
        m[12] = 100.;
        comp.add_part(node, None, m).unwrap();
        comp
    }

    fn tris(file: &[u8]) -> Vec<[V3; 3]> {
        let res = Resource::from_file(file).unwrap();
        let mut out = Vec::new();
        Bound::from_ybn(&res).for_each_leaf(|b, m| {
            let g = b.geometry().unwrap();
            for p in g.polygons() {
                if let Polygon::Triangle { v, .. } = p {
                    out.push(v.map(|i| apply(m, g.vertex(i as usize))));
                }
            }
        });
        out
    }

    #[test]
    fn writes_what_it_reads() {
        let y = grid(12);
        let file = y.write();
        let t = tris(&file);
        assert_eq!(t.len(), 12 * 12 * 2);
        // Every triangle lands back where it was, within a quantum.
        let mut want: Vec<[V3; 3]> = Vec::new();
        y.for_each_part(|_, n, m| {
            let g = n.geometry().unwrap();
            for p in &g.polys {
                let (v, _) = poly_vertices(p);
                want.push([v[0], v[1], v[2]].map(|i| apply(m, g.verts[i])));
            }
        });
        let key = |t: &[V3; 3]| {
            let c = scale(add(add(t[0], t[1]), t[2]), 1. / 3.);
            ((c[0] * 64.).round() as i64, (c[1] * 64.).round() as i64)
        };
        let mut a: Vec<_> = t.iter().map(key).collect();
        let mut b: Vec<_> = want.iter().map(key).collect();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);
        // It reads back and writes the same again.
        let again = Ybn::read(&file).unwrap();
        let res = Resource::from_file(&file).unwrap();
        let root = Bound::from_ybn(&res);
        assert_eq!(root.ty(), BoundType::Composite);
        let c = root.composite().unwrap();
        let (child, m) = c.children().next().unwrap();
        assert_eq!(child.ty(), BoundType::Bvh);
        assert_eq!(m[12], 100.);
        let g = child.geometry().unwrap();
        // Triangles inside the grid link on all three edges.
        let inner = g
            .polygons()
            .filter(
                |p| matches!(p, Polygon::Triangle { edges, .. } if edges.iter().all(|&e| e >= 0)),
            )
            .count();
        assert!(inner > 200);
        assert_eq!(g.material_count(), 3);
        assert!(child.block().deref(0x130).is_some(), "the tree is written");
        let file2 = again.write();
        assert_eq!(tris(&file2).len(), t.len());
    }

    #[test]
    fn edits_reach_the_file() {
        let mut y = Ybn::read(&grid(4).write()).unwrap();
        assert_eq!(y.part_count(), 1);
        let p = y.vertex_world(0, 0).unwrap();
        assert!((p[0] - 100.).abs() < 1e-3);
        y.set_vertices_world(0, &[(0, [90., -5., 3.])]);
        let (n, _) = y.part(0).unwrap();
        let polys = n.geometry().unwrap().polys.len();
        let file = y.write();
        let t = tris(&file);
        assert!(t.iter().flatten().any(|v| (v[0] - 90.).abs() < 1e-2 && (v[1] + 5.).abs() < 1e-2));
        // Deleting a polygon drops it and the vertex only it used.
        let mut y = Ybn::read(&file).unwrap();
        let (n, _) = y.part_mut(0).unwrap();
        let g = n.geometry_mut().unwrap();
        let verts = g.verts.len();
        let corner = g
            .polys
            .iter()
            .position(|p| {
                let (v, _) = poly_vertices(p);
                v[..3].iter().any(|&i| {
                    g.polys.iter().filter(|q| poly_vertices(q).0[..3].contains(&i)).count() == 1
                })
            })
            .unwrap();
        g.delete_poly(corner);
        assert_eq!(g.polys.len(), polys - 1);
        assert_eq!(g.verts.len(), verts - 1);
        // A new box bound beside it, and a sphere polygon.
        let node = Node::new(BoundType::Box).unwrap();
        let mut at = IDENTITY;
        at[12] = 5.;
        let id = y.add_part(node, Some(0), at).unwrap();
        assert_eq!(id, 1);
        let (n, _) = y.part_mut(0).unwrap();
        n.geometry_mut().unwrap().add_poly(
            poly::SPHERE,
            &[[100., 0., 10.]],
            2.,
            Material::default(),
        );
        let file = y.write();
        let res = Resource::from_file(&file).unwrap();
        let c = Bound::from_ybn(&res).composite().unwrap();
        assert_eq!(c.len(), 2);
        let (b, m) = c.children().nth(1).unwrap();
        assert_eq!(b.ty(), BoundType::Box);
        assert_eq!(m[12], 5.);
        let root = Bound::from_ybn(&res);
        assert!(root.aabb().min[0] <= 4. && root.aabb().max[0] >= 104.);
        let y2 = Ybn::read(&file).unwrap();
        assert!(y2.delete_part_ok());
    }

    #[test]
    fn deleting_several_matches_deleting_each() {
        let y = Ybn::read(&grid(6).write()).unwrap();
        let g = y.part(0).unwrap().0.geometry().unwrap().clone();
        let at = |g: &Geom| -> Vec<Vec<V3>> {
            g.polys
                .iter()
                .map(|p| {
                    let (v, n) = poly_vertices(p);
                    v[..n].iter().map(|&i| g.verts[i]).collect()
                })
                .collect()
        };
        // Polygons alone, named in any order and twice.
        let mut many = g.clone();
        assert!(many.delete_many(&[3, 0, 9, 1, 3], &[]));
        let mut each = g.clone();
        for i in [9, 3, 1, 0] {
            assert!(each.delete_poly(i));
        }
        assert_eq!(at(&many), at(&each));
        assert_eq!(many.verts.len(), each.verts.len());
        assert_eq!(many.mats.len(), many.polys.len());
        // Vertices alone.
        let mut many = g.clone();
        assert!(many.delete_many(&[], &[2, 7]));
        let mut each = g.clone();
        assert!(each.delete_vertex(7) && each.delete_vertex(2));
        assert_eq!(at(&many), at(&each));
        assert_eq!(many.verts, each.verts);
        // Both: no polygon named or on the vertex is left.
        let mut many = g.clone();
        assert!(many.delete_many(&[5], &[2]));
        let gone = &at(&g)[5];
        assert!(at(&many).iter().all(|p| p != gone && !p.contains(&g.verts[2])));
        assert!(!g.clone().delete_many(&[usize::MAX], &[usize::MAX]));
    }

    impl Ybn {
        fn delete_part_ok(mut self) -> bool {
            self.delete_part(1) && self.part_count() == 1 && !self.delete_part(0)
        }
    }

    #[test]
    fn whole_file_turns() {
        let mut y = Ybn::read(&grid(2).write()).unwrap();
        // A quarter turn about z, then a move.
        let mut m = [0., 1., 0., 0., -1., 0., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];
        m[12] = 10.;
        y.root_matrix = m;
        let t = tris(&y.write());
        // (100, 0) turns to (0, 100), then moves to (10, 100).
        assert!(
            t.iter().flatten().any(|v| (v[0] - 10.).abs() < 1e-2 && (v[1] - 100.).abs() < 1e-2)
        );
    }

    #[test]
    fn a_placed_file_is_edited_in_the_world_and_written_in_its_own_space() {
        let plain = Ybn::read(&grid(2).write()).unwrap();
        let before = tris(&plain.write());
        let mut y = plain.clone();
        // An interior's instance: a quarter turn about z, then a move far from the origin.
        let mut place = [0., 1., 0., 0., -1., 0., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];
        place[12..15].copy_from_slice(&[500., -300., 40.]);
        y.place = place;
        // Parts are read where the instance puts them.
        let (_, w) = y.part(0).unwrap();
        let own = plain.part(0).unwrap().1;
        assert_eq!(apply(&w, [1., 2., 3.]), apply(&place, apply(&own, [1., 2., 3.])));
        let at = y.vertex_world(0, 0).unwrap();
        assert_eq!(at, apply(&place, plain.vertex_world(0, 0).unwrap()));
        // Unchanged, the file is written as it was: the placement is not baked in.
        assert_eq!(tris(&y.write()), before);
        // A vertex set to a world position lands in the file's own space.
        let to = [at[0] + 1., at[1] + 2., at[2] + 3.];
        y.set_vertices_world(0, &[(0, to)]);
        let got = y.vertex_world(0, 0).unwrap();
        assert!((0..3).all(|k| (got[k] - to[k]).abs() < 1e-3), "{got:?}");
        let back = Ybn::read(&y.write()).unwrap();
        let local = apply(&inverse(&place), to);
        let wrote = back.vertex_world(0, 0).unwrap();
        assert!((0..3).all(|k| (wrote[k] - local[k]).abs() < 0.05), "{wrote:?} {local:?}");
        // A part placed in the world, and the whole file moved in the world, the same way.
        let mut y = plain.clone();
        y.place = place;
        let (_, mut w) = y.part(0).unwrap();
        w[12] += 4.;
        y.set_part_world(0, w);
        let got = y.part(0).unwrap().1;
        assert!((0..16).all(|k| (got[k] - w[k]).abs() < 1e-3));
        let a = y.vertex_world(0, 0).unwrap();
        y.translate([0., 0., 2.]);
        let b = y.vertex_world(0, 0).unwrap();
        assert!((b[0] - a[0]).abs() < 1e-3 && (b[2] - a[2] - 2.).abs() < 1e-3);
        // The move up in the world is up in the file too (the turn is about z).
        assert!((y.root_matrix[14] - 2.).abs() < 1e-3 && y.root_matrix[12].abs() < 1e-3);
    }

    #[test]
    fn a_detached_polygon_moves_without_its_neighbours() {
        let mut y = Ybn::read(&grid(2).write()).unwrap();
        let before = tris(&y.write());
        let g = y.part_mut(0).unwrap().0.geometry_mut().unwrap();
        let n = g.verts.len();
        assert!(g.detach_poly(0));
        // Its three corners were all shared; a second detach finds nothing to split.
        assert_eq!(g.verts.len(), n + 3);
        assert!(!g.detach_poly(0));
        let (vi, c) = poly_vertices(&g.polys[0]);
        assert!(c == 3 && vi[..3].iter().all(|&v| v >= n));
        for &v in &vi[..3] {
            g.verts[v][2] += 50.;
        }
        g.touch();
        let after = tris(&y.write());
        // Only the moved triangle differs from the file as it was.
        assert_eq!(after.len(), before.len());
        let high = |t: &[[f32; 3]; 3]| t.iter().all(|v| v[2] > 40.);
        assert_eq!(after.iter().filter(|t| high(t)).count(), 1);
        assert_eq!(after.iter().filter(|t| t.iter().any(|v| v[2] > 40.)).count(), 1);
    }

    #[test]
    fn plain_mesh_gets_shrunk_vertices_and_octants() {
        let mut node = Node::new(BoundType::Geometry).unwrap();
        node.set_margin(0.04);
        let g = node.geometry_mut().unwrap();
        // A closed box of twelve triangles.
        for k in 0..8 {
            g.verts.push([(k & 1) as f32, ((k >> 1) & 1) as f32, ((k >> 2) & 1) as f32]);
        }
        for f in
            [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]]
        {
            g.polys.push(new_poly(poly::TRIANGLE, &[f[0], f[1], f[2]], 0.));
            g.polys.push(new_poly(poly::TRIANGLE, &[f[0], f[2], f[3]], 0.));
            g.mats.extend([Material::default(); 2]);
        }
        let y = Ybn { root: node, root_matrix: IDENTITY, place: IDENTITY };
        let f = y.finished();
        let g = f.root.geometry().unwrap();
        let s = g.shrunk.as_ref().unwrap();
        assert_eq!(s.len(), 8);
        assert!(s.iter().all(|v| v.iter().all(|&x| x > 0. && x < 1.)), "{s:?}");
        let o = g.octants.as_ref().unwrap();
        assert!(o.iter().all(|l| l.len() == 1));
        let file = y.write();
        let res = Resource::from_file(&file).unwrap();
        let b = Bound::from_ybn(&res);
        assert_eq!(b.ty(), BoundType::Geometry);
        assert!(b.block().deref(0xC0).is_some());
        let back = Ybn::read(&file).unwrap();
        assert_eq!(back.root.geometry().unwrap().octants.as_ref().unwrap()[0].len(), 1);
    }
}
