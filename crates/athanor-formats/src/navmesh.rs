//! Nav meshes (`.ynv`): the ped and vehicle navigation polygons of one 150 m grid cell, read
//! whole and written whole, as CodeWalker's `YnvFile` builds them.
//!
//! Vertices, indices, edges and polygons are each a paged list: a header naming an array of
//! `{ u64 pointer, u32 count }` parts whose items run on from each other, at most 16 KiB a part.
//!
//! ```text
//! root:  0x10 u32 content flags  0x14 u32 version  0x20 matrix  0x60 vec3 size  0x6C u32
//!        0x70 *vertices  0x80 *indices  0x88 *edges  0x90 u32 index count
//!        0x94 u32 adjacent area count, 32 x u32 areas  0x118 *polys  0x120 *sector tree
//!        0x128 *portals  0x130 *portal links  0x138 u32 vertex count  0x13C u32 poly count
//!        0x140 u32 area (x + y*100)  0x144 u32 total bytes  0x148 u32 point count
//!        0x14C u32 portal count  0x150 u32 portal link count  0x160 u32 build hash
//! list:  0x00 table word  0x08 u32 items  0x10 *parts  0x18 *part offsets  0x20 u32 parts
//! part:  0x0 *items  0x8 u32 count
//! vertex: 3 x u16, a fraction of the size from the sector tree's minimum (its first vec4)
//! edge:  2 x u32: bits 0-4 adjacent area index, 5-18 poly, 19-20 and 21-31 flags
//! poly:  0x0 u16 flags0  0x2 u16 index count << 5  0x4 u16 first index  0x6 u16 area
//!        0x18 6 x i16 box*4 (min x, max x, min y, max y, min z, max z)  0x24 u32 flags1
//!        0x28 u32 flags2  0x2C u32 part flags (4-11 part, 12-14 link count, 15-31 first link)
//! sector (96): 0x00 vec4 min  0x10 vec4 max  0x20 6 x i16 box*4  0x2C *data  0x34 4 x *subtree
//! sector data (32): 0x00 u32 first point  0x08 *poly ids  0x10 *points  0x18 u16 poly ids
//!        0x1A u16 points
//! point (8): 3 x u16 position, u8 angle, u8 type;  portal (28): u8 type, u8 angle, u16 flags,
//!        2 x 3 x u16 from and to, 4 x u16 polys (from twice, to twice), u32 areas
//! ```

use std::collections::{BTreeMap, HashMap};

use crate::res::{Block, Resource};

/// The world's nav mesh grid: 100 x 100 cells of 150 m from (-6000, -6000).
pub const CELL_SIZE: f32 = 150.;
pub const CELL_CORNER: f32 = -6000.;
pub const CELL_COUNT: i32 = 100;
/// The id an edge or portal carries for "no polygon" and "no area".
pub const NONE: u16 = 0x3FFF;
/// The area id of a vehicle's own nav mesh.
pub const VEHICLE_AREA: u32 = 10000;

/// Content flags.
pub const HAS_POLYS: u32 = 1;
pub const HAS_PORTALS: u32 = 2;
pub const VEHICLE: u32 = 4;
pub const STATIC: u32 = 8;

/// `flags1`: the polygon has an edge onto another cell.
pub const CELL_EDGE: u32 = 1 << 11;

const LIST_VFT: [u32; 4] = [1080158456, 1080158424, 1080158440, 1080158408];
const PART_BYTES: usize = 0x4000;
const BUILD_HASH: u32 = 0x85CB_3561;

/// The cell a world position falls in, clamped to the grid.
pub fn cell_at(x: f32, y: f32) -> (u32, u32) {
    let c = |v: f32| (((v - CELL_CORNER) / CELL_SIZE) as i32).clamp(0, CELL_COUNT - 1) as u32;
    (c(x), c(y))
}

/// A cell's area id.
pub fn area_of(x: u32, y: u32) -> u32 {
    x + y * CELL_COUNT as u32
}

/// A cell's corner with the smallest x and y.
pub fn cell_min(area: u32) -> [f32; 2] {
    let (x, y) = (area % CELL_COUNT as u32, area / CELL_COUNT as u32);
    [CELL_CORNER + x as f32 * CELL_SIZE, CELL_CORNER + y as f32 * CELL_SIZE]
}

/// The game's name for a cell's file: three times its x and y.
pub fn file_name(area: u32) -> String {
    format!("navmesh[{}][{}].ynv", (area % 100) * 3, (area / 100) * 3)
}

/// The area id a file name like `navmesh[123][45]` names.
pub fn area_from_name(name: &str) -> Option<u32> {
    let s = name.to_ascii_lowercase();
    let rest = s.split('\\').next_back()?.split('/').next_back()?.strip_prefix("navmesh[")?;
    let (x, rest) = rest.split_once("][")?;
    let y = rest.split(']').next()?;
    let (x, y): (u32, u32) = (x.parse().ok()?, y.parse().ok()?);
    (x % 3 == 0 && y % 3 == 0 && x < 300 && y < 300).then(|| area_of(x / 3, y / 3))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NavPoly {
    pub flags0: u16,
    /// The five low bits of the index count's word, kept as read.
    pub index_low: u8,
    pub first_index: u16,
    pub index_count: u16,
    pub area: u16,
    pub flags1: u32,
    pub flags2: u32,
    pub part_flags: u32,
}

impl NavPoly {
    pub fn part_id(&self) -> u8 {
        (self.part_flags >> 4) as u8
    }

    pub fn portal_links(&self) -> u8 {
        ((self.part_flags >> 12) & 7) as u8
    }

    pub fn first_portal_link(&self) -> u32 {
        self.part_flags >> 15
    }

    /// The colour CodeWalker gives a polygon from its flags, as linear RGB; alpha is 0.75.
    pub fn colour(&self) -> [f32; 3] {
        let (u0, u2) = (self.flags0, self.flags1);
        let mut c = [0f32; 3];
        let mut add = |bit: bool, i: usize, v: f32| {
            if bit {
                c[i] += v;
            }
        };
        add(u0 & 1 != 0, 0, 0.01);
        add(u0 & 2 != 0, 0, 0.01);
        add(u0 & 4 != 0, 1, 0.25);
        add(u0 & 8 != 0, 1, 0.02);
        add(u0 & 64 != 0, 0, 0.25);
        add(u0 & 128 != 0, 2, 0.25);
        add(u2 & 64 != 0, 2, 0.1);
        add(u2 & 512 != 0, 1, 0.1);
        add(u2 & 1024 != 0, 2, 0.03);
        add(u2 & 4096 != 0, 1, 0.75);
        add(u2 & 8192 != 0, 2, 0.75);
        add(u2 & 16384 != 0, 0, 0.2);
        add(u2 & 32768 != 0, 2, 0.2);
        if u2 & 65536 != 0 {
            c[1] = 0.2;
        }
        c
    }
}

/// What lies across one side of a polygon: the side from corner `n` to corner `n + 1`. Both
/// halves name the same polygon in the game's files; `extra` holds each half's flag bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavEdge {
    pub area: [u16; 2],
    pub poly: [u16; 2],
    pub extra: [u16; 2],
}

impl Default for NavEdge {
    fn default() -> Self {
        Self::NONE
    }
}

impl NavEdge {
    /// A side with nothing across it.
    pub const NONE: Self = Self { area: [NONE; 2], poly: [NONE; 2], extra: [0; 2] };

    /// A side onto polygon `poly` of area `area`, its flags clear.
    pub fn to(area: u16, poly: u16) -> Self {
        Self { area: [area; 2], poly: [poly; 2], extra: [0; 2] }
    }

    /// A side onto a polygon of another cell, flagged as the game needs it (CodeWalker found
    /// the game crashes without these).
    pub fn across_cells(area: u16, poly: u16) -> Self {
        Self { area: [area; 2], poly: [poly; 2], extra: [0, 4 << 2] }
    }

    pub fn is_linked(&self) -> bool {
        self.poly[0] != NONE
    }
}

/// A cover or spawn point, held in the sector tree's leaves.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NavPoint {
    pub position: [f32; 3],
    pub angle: u8,
    pub kind: u8,
}

/// A special link between two polygons: a climb, a drop, a ladder.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NavPortal {
    pub kind: u8,
    pub angle: u8,
    pub flags: u16,
    pub from: [f32; 3],
    pub to: [f32; 3],
    pub poly_from: u16,
    pub poly_to: u16,
    /// Area from (bits 0-13), area to (14-27), and four more bits.
    pub area_flags: u32,
}

/// An angle byte (a 256th of a turn, as CodeWalker scales it) in radians.
pub fn angle_radians(a: u8) -> f32 {
    std::f32::consts::TAU * a as f32 / 255.
}

/// Radians as an angle byte.
pub fn radians_angle(r: f32) -> u8 {
    (r.rem_euclid(std::f32::consts::TAU) * 255. / std::f32::consts::TAU).round() as u8
}

#[derive(Debug, Clone, PartialEq)]
pub struct NavMesh {
    /// The root's table word; 0 for a new file, as CodeWalker writes one.
    pub vft: u32,
    pub content_flags: u32,
    pub version: u32,
    pub build_hash: u32,
    pub transform: [f32; 16],
    pub area: u32,
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub size: [f32; 3],
    pub vertices: Vec<[f32; 3]>,
    pub indices: Vec<u16>,
    /// One per index: the side from that corner to the next.
    pub edges: Vec<NavEdge>,
    pub polys: Vec<NavPoly>,
    /// In the sector tree's order: each leaf's points, then its four subtrees.
    pub points: Vec<NavPoint>,
    pub portals: Vec<NavPortal>,
    pub portal_links: Vec<u16>,
    /// Where a sector holds its data pointer: 0x2C in CodeWalker's layout, 0x30 when a file
    /// pads it to eight bytes. Kept from the source, so a file is written as it was read.
    pub sector_data_at: u8,
}

impl Default for NavMesh {
    fn default() -> Self {
        Self::new(0, false)
    }
}

/// Changes to one nav mesh's polygons, points and portals, written over the file in place.
#[derive(Debug, Clone, Default)]
pub struct YnvChanges {
    pub polys: Vec<(usize, NavPoly)>,
    pub points: Vec<(usize, NavPoint)>,
    pub portals: Vec<(usize, NavPortal)>,
}

/// The data pointer's place in a sector, found by which reading gives a system pointer.
fn sector_data_at(s: Block<'_>) -> usize {
    let ok = |at: usize| {
        let p = s.u64(at);
        p == 0 || (p >> 28 == 5 && p < 0x6000_0000)
    };
    if ok(0x2C) && ok(0x34) { 0x2C } else { 0x30 }
}

/// The addresses of a sector tree's points, leaf data first, then subtrees one to four.
fn tree_points(sector: Option<Block<'_>>, out: &mut Vec<u64>, depth: u32) {
    let Some(s) = sector else { return };
    if depth > 16 {
        return;
    }
    let at = sector_data_at(s);
    if let Some(d) = s.deref(at)
        && let Some(p) = d.deref(16)
    {
        for i in 0..d.u16(26) as usize {
            out.push(p.offset(i * 8).ptr());
        }
    }
    for k in 0..4 {
        tree_points(s.deref(at + 8 + k * 8), out, depth + 1);
    }
}

fn quantize(v: [f32; 3], min: [f32; 3], size: [f32; 3]) -> [u16; 3] {
    let q = |k: usize| {
        if size[k] <= 0. {
            0
        } else {
            (((v[k] - min[k]) / size[k]) * u16::MAX as f32).round().clamp(0., u16::MAX as f32)
                as u16
        }
    };
    [q(0), q(1), q(2)]
}

/// Every item of a paged list, each `stride` bytes, mapped by `f`.
fn paged<T>(list: Option<Block<'_>>, stride: usize, mut f: impl FnMut(Block<'_>) -> T) -> Vec<T> {
    let Some(l) = list else { return Vec::new() };
    let total = l.u32(0x08) as usize;
    let mut out = Vec::with_capacity(total.min(1 << 20));
    let Some(parts) = l.deref(0x10) else { return out };
    for pi in 0..l.u32(0x20) as usize {
        let part = parts.offset(pi * 16);
        let Some(items) = part.deref(0) else { continue };
        for i in 0..part.u32(8) as usize {
            out.push(f(items.offset(i * stride)));
        }
    }
    out
}

/// The address of every item of a paged list, each `stride` bytes.
fn paged_ptrs(list: Option<Block<'_>>, stride: usize) -> Vec<u64> {
    paged(list, stride, |b| b.ptr())
}

fn root_min_size(r: Block<'_>) -> ([f32; 3], [f32; 3]) {
    let size = r.vec3(0x60);
    let min =
        r.deref(0x120).map_or([size[0] * -0.5, size[1] * -0.5, size[2] * -0.5], |s| s.vec3(0));
    (min, size)
}

impl NavMesh {
    /// An empty cell (or a vehicle's mesh), with CodeWalker's defaults: a cell's box is the
    /// cell, its height set when written.
    pub fn new(area: u32, vehicle: bool) -> Self {
        let mut transform = [0f32; 16];
        for i in 0..4 {
            transform[i * 5] = 1.;
        }
        let m = cell_min(area);
        Self {
            vft: 0,
            content_flags: if vehicle { VEHICLE } else { STATIC },
            version: 0x0001_0011,
            build_hash: if vehicle { 0 } else { BUILD_HASH },
            transform,
            area,
            min: [m[0], m[1], 0.],
            max: [m[0] + CELL_SIZE, m[1] + CELL_SIZE, 0.],
            size: [CELL_SIZE, CELL_SIZE, 0.],
            vertices: Vec::new(),
            indices: Vec::new(),
            edges: Vec::new(),
            polys: Vec::new(),
            points: Vec::new(),
            portals: Vec::new(),
            portal_links: Vec::new(),
            sector_data_at: 0x2C,
        }
    }

    pub fn is_vehicle(&self) -> bool {
        self.content_flags & VEHICLE != 0
    }

    pub fn from_ynv(res: &Resource<'_>) -> Self {
        let r = res.root();
        let (min, size) = root_min_size(r);
        let max =
            r.deref(0x120).map_or([size[0] * 0.5, size[1] * 0.5, size[2] * 0.5], |s| s.vec3(0x10));
        const U: f32 = u16::MAX as f32;
        let deq = |b: Block<'_>, at: usize| {
            [
                min[0] + b.u16(at) as f32 / U * size[0],
                min[1] + b.u16(at + 2) as f32 / U * size[1],
                min[2] + b.u16(at + 4) as f32 / U * size[2],
            ]
        };
        let vertices = paged(r.deref(0x70), 6, |b| deq(b, 0));
        let indices = paged(r.deref(0x80), 2, |b| b.u16(0));
        let adj: Vec<u16> =
            (0..r.u32(0x94).min(32) as usize).map(|i| r.u32(0x98 + i * 4) as u16).collect();
        let half = |v: u32| {
            let a = adj.get((v & 0x1F) as usize).copied().unwrap_or(NONE);
            (a, ((v >> 5) & 0x3FFF) as u16, (v >> 19) as u16)
        };
        let edges = paged(r.deref(0x88), 8, |b| {
            let (a0, p0, x0) = half(b.u32(0));
            let (a1, p1, x1) = half(b.u32(4));
            NavEdge { area: [a0, a1], poly: [p0, p1], extra: [x0, x1] }
        });
        let polys = paged(r.deref(0x118), 48, |b| NavPoly {
            flags0: b.u16(0),
            index_low: (b.u16(2) & 31) as u8,
            index_count: b.u16(2) >> 5,
            first_index: b.u16(4),
            area: b.u16(6),
            flags1: b.u32(0x24),
            flags2: b.u32(0x28),
            part_flags: b.u32(0x2C),
        });
        let mut point_ptrs = Vec::new();
        tree_points(r.deref(0x120), &mut point_ptrs, 0);
        let points = point_ptrs
            .iter()
            .filter_map(|&p| res.at(p))
            .map(|b| NavPoint { position: deq(b, 0), angle: b.u8(6), kind: b.u8(7) })
            .collect();
        let portals = r.deref(0x128).map_or_else(Vec::new, |b| {
            (0..r.u32(0x14C) as usize)
                .map(|i| b.offset(i * 28))
                .map(|b| NavPortal {
                    kind: b.u8(0),
                    angle: b.u8(1),
                    flags: b.u16(2),
                    from: deq(b, 4),
                    to: deq(b, 10),
                    poly_from: b.u16(16),
                    poly_to: b.u16(20),
                    area_flags: b.u32(24),
                })
                .collect()
        });
        let portal_links = r
            .deref(0x130)
            .map_or_else(Vec::new, |b| (0..r.u32(0x150) as usize).map(|i| b.u16(i * 2)).collect());
        let mut transform = [0f32; 16];
        for (i, t) in transform.iter_mut().enumerate() {
            *t = r.f32(0x20 + i * 4);
        }
        Self {
            vft: r.u32(0),
            content_flags: r.u32(0x10),
            version: r.u32(0x14),
            build_hash: r.u32(0x160),
            transform,
            area: r.u32(0x140),
            min,
            max,
            size,
            vertices,
            indices,
            edges,
            polys,
            points,
            portals,
            portal_links,
            sector_data_at: r.deref(0x120).map_or(0x2C, sector_data_at) as u8,
        }
    }

    /// The file with `ch` written over it in place: polygon flags, areas and part flags (the
    /// corners stay); points and portals moved and their fields set. `None` when an index is
    /// past its list.
    pub fn patch_ynv(mut res: Resource<'_>, ch: &YnvChanges) -> Option<Vec<u8>> {
        let (min, size, polys, points, portals) = {
            let r = res.root();
            let (min, size) = root_min_size(r);
            let polys = paged_ptrs(r.deref(0x118), 48);
            let mut points = Vec::new();
            tree_points(r.deref(0x120), &mut points, 0);
            let portals: Vec<u64> = r.deref(0x128).map_or_else(Vec::new, |b| {
                (0..r.u32(0x14C) as usize).map(|i| b.offset(i * 28).ptr()).collect()
            });
            (min, size, polys, points, portals)
        };
        let off = |p: u64| (p & 0x0FFF_FFFF) as usize;
        let d = res.pages_mut();
        let put = |d: &mut [u8], at: usize, b: &[u8]| -> Option<()> {
            d.get_mut(at..at + b.len())?.copy_from_slice(b);
            Some(())
        };
        for (i, p) in &ch.polys {
            let at = off(*polys.get(*i)?);
            put(d, at, &p.flags0.to_le_bytes())?;
            put(d, at + 6, &p.area.to_le_bytes())?;
            put(d, at + 0x24, &p.flags1.to_le_bytes())?;
            put(d, at + 0x28, &p.flags2.to_le_bytes())?;
            put(d, at + 0x2C, &p.part_flags.to_le_bytes())?;
        }
        let q = |v: [f32; 3]| -> Vec<u8> {
            quantize(v, min, size).iter().flat_map(|x| x.to_le_bytes()).collect()
        };
        for (i, p) in &ch.points {
            let at = off(*points.get(*i)?);
            put(d, at, &q(p.position))?;
            put(d, at + 6, &[p.angle, p.kind])?;
        }
        for (i, p) in &ch.portals {
            let at = off(*portals.get(*i)?);
            put(d, at, &[p.kind, p.angle])?;
            put(d, at + 2, &p.flags.to_le_bytes())?;
            put(d, at + 4, &q(p.from))?;
            put(d, at + 10, &q(p.to))?;
            for (k, v) in [p.poly_from, p.poly_from, p.poly_to, p.poly_to].iter().enumerate() {
                put(d, at + 16 + k * 2, &v.to_le_bytes())?;
            }
            put(d, at + 24, &p.area_flags.to_le_bytes())?;
        }
        Some(res.to_file(9))
    }

    /// The index range of a polygon's corners, clamped to the lists.
    pub fn poly_range(&self, p: &NavPoly) -> std::ops::Range<usize> {
        let s = p.first_index as usize;
        let e = s + p.index_count as usize;
        if e <= self.indices.len() { s..e } else { 0..0 }
    }

    /// A polygon's corners, in order; empty when its indices run past the lists.
    pub fn poly_vertices(&self, p: &NavPoly) -> impl Iterator<Item = [f32; 3]> + '_ {
        self.indices[self.poly_range(p)]
            .iter()
            .map(|&i| self.vertices.get(i as usize).copied().unwrap_or_default())
    }

    /// A polygon's sides, one per corner.
    pub fn poly_edges(&self, p: &NavPoly) -> &[NavEdge] {
        let r = self.poly_range(p);
        self.edges.get(r).unwrap_or(&[])
    }

    /// The middle of a polygon's corners.
    pub fn poly_centre(&self, i: usize) -> Option<[f32; 3]> {
        let p = self.polys.get(i)?;
        let (mut c, mut n) = ([0f32; 3], 0f32);
        for v in self.poly_vertices(p) {
            for k in 0..3 {
                c[k] += v[k];
            }
            n += 1.;
        }
        (n > 0.).then(|| c.map(|x| x / n))
    }

    /// Moves a polygon by `d`: its corners, and so the same corners of the polygons that share
    /// them, so the mesh stays joined.
    pub fn move_poly(&mut self, i: usize, d: [f32; 3]) {
        let Some(p) = self.polys.get(i).copied() else { return };
        let mut ids: Vec<u16> = self.indices[self.poly_range(&p)].to_vec();
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            if let Some(v) = self.vertices.get_mut(id as usize) {
                for k in 0..3 {
                    v[k] += d[k];
                }
            }
        }
    }

    /// Sets a polygon's corners, joined with the corners already at the same places.
    /// Its sides become unlinked; [`NavMesh::link_poly`] links them again.
    pub fn set_poly_corners(&mut self, i: usize, corners: &[[f32; 3]]) {
        if i >= self.polys.len() || corners.len() < 3 {
            return;
        }
        // Appended at the end of the lists: the old range is left unused and dropped on write.
        let first = self.indices.len();
        for &c in corners {
            let id = self.vertex_id(c);
            self.indices.push(id);
            self.edges.push(NavEdge::NONE);
        }
        let p = &mut self.polys[i];
        p.first_index = first as u16;
        p.index_count = corners.len() as u16;
        self.unlink_poly_from_others(i);
    }

    /// The id of a vertex at `v`: one already there (to the file's precision), or a new one.
    fn vertex_id(&mut self, v: [f32; 3]) -> u16 {
        let key = quantize(v, self.min, self.size);
        if let Some(i) = self.vertices.iter().position(|&w| quantize(w, self.min, self.size) == key)
        {
            return i as u16;
        }
        self.vertices.push(v);
        (self.vertices.len() - 1) as u16
    }

    /// Adds a polygon with `like`'s flags (its corners and links are its own), links its
    /// sides to the polygons beside it, and returns its index.
    pub fn add_poly(&mut self, corners: &[[f32; 3]], like: Option<NavPoly>) -> Option<usize> {
        if corners.len() < 3 || self.polys.len() >= NONE as usize {
            return None;
        }
        let mut p = like.unwrap_or(NavPoly { flags1: 0, ..Default::default() });
        p.area = self.area as u16;
        p.part_flags &= 0xF;
        p.flags1 &= !CELL_EDGE;
        self.polys.push(p);
        let i = self.polys.len() - 1;
        self.set_poly_corners(i, corners);
        self.link_poly(i);
        Some(i)
    }

    /// Links a polygon's unlinked sides to the polygons of this cell that share them (the
    /// same two corners, the other way round), both ways.
    pub fn link_poly(&mut self, i: usize) {
        let Some(p) = self.polys.get(i).copied() else { return };
        let r = self.poly_range(&p);
        let n = r.len();
        let area = self.area as u16;
        for k in 0..n {
            if self.edges[r.start + k].is_linked() {
                continue;
            }
            let (a, b) = (self.indices[r.start + k], self.indices[r.start + (k + 1) % n]);
            for (j, q) in self.polys.iter().enumerate() {
                if j == i {
                    continue;
                }
                let s = self.poly_range(q);
                let m = s.len();
                let side = (0..m).find(|&t| {
                    self.indices[s.start + t] == b && self.indices[s.start + (t + 1) % m] == a
                });
                if let Some(t) = side {
                    self.edges[r.start + k] = NavEdge::to(area, j as u16);
                    self.edges[s.start + t] = NavEdge::to(area, i as u16);
                    break;
                }
            }
        }
    }

    /// Clears the sides of other polygons of this cell that lead to polygon `i`.
    fn unlink_poly_from_others(&mut self, i: usize) {
        let area = self.area as u16;
        let live: Vec<std::ops::Range<usize>> =
            self.polys.iter().map(|p| self.poly_range(p)).collect();
        for r in live {
            for e in &mut self.edges[r] {
                if e.area[0] == area && e.poly[0] == i as u16 {
                    *e = NavEdge::NONE;
                }
            }
        }
    }

    /// Removes a polygon. Sides that led to it are cleared, later polygons' ids drop by one in
    /// this cell's sides and portals; returns the old-to-new id map for other cells' sides
    /// that lead here (see [`NavMesh::renumber_links`]).
    pub fn remove_poly(&mut self, i: usize) -> Option<Vec<u16>> {
        if i >= self.polys.len() {
            return None;
        }
        self.unlink_poly_from_others(i);
        self.polys.remove(i);
        let map: Vec<u16> = (0..=self.polys.len())
            .map(|k| match k.cmp(&i) {
                std::cmp::Ordering::Less => k as u16,
                std::cmp::Ordering::Equal => NONE,
                std::cmp::Ordering::Greater => (k - 1) as u16,
            })
            .collect();
        let area = self.area;
        self.renumber_links(area, &map);
        self.portals.retain(|p| p.poly_from as usize != i && p.poly_to as usize != i);
        for p in &mut self.portals {
            for v in [&mut p.poly_from, &mut p.poly_to] {
                if let Some(&n) = map.get(*v as usize) {
                    *v = n;
                }
            }
        }
        Some(map)
    }

    /// Renumbers the sides that lead into cell `area` by `map` (old id to new, [`NONE`] for
    /// a removed polygon).
    pub fn renumber_links(&mut self, area: u32, map: &[u16]) {
        for e in &mut self.edges {
            for k in 0..2 {
                if e.area[k] == area as u16
                    && let Some(&n) = map.get(e.poly[k] as usize)
                {
                    e.poly[k] = n;
                    if n == NONE {
                        e.area[k] = NONE;
                    }
                }
            }
        }
    }

    /// Removes a point.
    pub fn remove_point(&mut self, i: usize) -> bool {
        (i < self.points.len()).then(|| self.points.remove(i)).is_some()
    }

    /// Removes a portal, and the polygons' links to it.
    pub fn remove_portal(&mut self, i: usize) -> bool {
        if i >= self.portals.len() {
            return false;
        }
        self.portals.remove(i);
        // Each polygon's links are rebuilt from its own range on write; drop this one.
        let mut links = Vec::with_capacity(self.portal_links.len());
        for p in &mut self.polys {
            let (s, n) = (p.first_portal_link() as usize, p.portal_links() as usize);
            let mine: Vec<u16> = self
                .portal_links
                .get(s..s + n)
                .unwrap_or(&[])
                .iter()
                .filter(|&&l| l as usize != i)
                .map(|&l| if l as usize > i { l - 1 } else { l })
                .collect();
            p.part_flags = (p.part_flags & 0xFFF)
                | ((mine.len() as u32 & 7) << 12)
                | ((links.len() as u32) << 15);
            links.extend(mine);
        }
        self.portal_links = links;
        true
    }

    /// The polygon whose corners, seen from above, hold `p`, nearest in height.
    pub fn poly_at(&self, p: [f32; 3]) -> Option<usize> {
        let mut best: Option<(f32, usize)> = None;
        for (i, q) in self.polys.iter().enumerate() {
            let c: Vec<[f32; 3]> = self.poly_vertices(q).collect();
            if c.len() < 3 || !inside_xy(&c, p) {
                continue;
            }
            let z = c.iter().map(|v| v[2]).sum::<f32>() / c.len() as f32;
            let d = (z - p[2]).abs();
            if best.is_none_or(|b| d < b.0) {
                best = Some((d, i));
            }
        }
        best.map(|b| b.1)
    }

    /// Sets the content flags from what the mesh holds, as CodeWalker does on build.
    pub fn update_content_flags(&mut self) {
        let vehicle = self.is_vehicle();
        let mut f = if vehicle { VEHICLE } else { STATIC };
        if !self.polys.is_empty() {
            f |= HAS_POLYS;
        }
        if !self.portals.is_empty() {
            f |= HAS_PORTALS;
        }
        self.content_flags = f;
    }

    /// The whole `.ynv` file, version 2, laid out as CodeWalker's builder lays it out:
    /// vertices joined and the lists rebuilt from the polygons, unused corners dropped,
    /// adjacent areas gathered from the sides, each polygon's box and part, the sector tree
    /// (three levels for a cell, one for a vehicle) with each leaf's polygons and points.
    pub fn write_ynv(&self) -> Vec<u8> {
        use crate::res_write::{PAGES_INFO, file_base, lay_out, rsc7};
        let (min, size) = (self.min, self.size);
        let q = |v: [f32; 3]| quantize(v, min, size);

        // Adjacent areas: this one, none, then the four beside it, then what sides name.
        let mut adj: Vec<u32> = Vec::with_capacity(32);
        fn ensure(a: u32, adj: &mut Vec<u32>) -> u32 {
            if let Some(i) = adj.iter().position(|&x| x == a) {
                return i as u32;
            }
            if adj.len() < 32 {
                adj.push(a);
                return adj.len() as u32 - 1;
            }
            // Past 32 areas the side is left pointing at "none".
            1
        }
        let area = self.area;
        for a in
            [area, NONE as u32, area.wrapping_sub(100), area.wrapping_sub(1), area + 1, area + 100]
        {
            ensure(a, &mut adj);
        }

        let mut verts: Vec<[u16; 3]> = Vec::with_capacity(self.vertices.len());
        let mut vmap: HashMap<[u16; 3], u16> = HashMap::with_capacity(self.vertices.len());
        let mut inds: Vec<u16> = Vec::with_capacity(self.indices.len());
        let mut edges: Vec<[u32; 2]> = Vec::with_capacity(self.indices.len());
        let mut polys: Vec<[u8; 48]> = Vec::with_capacity(self.polys.len());
        let mut boxes: Vec<[i16; 6]> = Vec::with_capacity(self.polys.len());
        let mut links: Vec<u16> = Vec::new();
        let per_part = PART_BYTES / 48;
        for (pi, p) in self.polys.iter().enumerate() {
            let r = self.poly_range(p);
            let first = inds.len();
            let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
            for k in r.clone() {
                let v = self.vertices.get(self.indices[k] as usize).copied().unwrap_or_default();
                for c in 0..3 {
                    lo[c] = lo[c].min(v[c]);
                    hi[c] = hi[c].max(v[c]);
                }
                let key = q(v);
                let id = *vmap.entry(key).or_insert_with(|| {
                    verts.push(key);
                    (verts.len() - 1) as u16
                });
                inds.push(id);
                let e = self.edges.get(k).copied().unwrap_or(NavEdge::NONE);
                let half = |h: usize, adj: &mut Vec<u32>| {
                    let ai = ensure(e.area[h] as u32, adj);
                    (ai & 0x1F) | ((e.poly[h] as u32 & 0x3FFF) << 5) | ((e.extra[h] as u32) << 19)
                };
                edges.push([half(0, &mut adj), half(1, &mut adj)]);
            }
            if r.is_empty() {
                (lo, hi) = ([0.; 3], [0.; 3]);
            }
            let bx = [
                (lo[0] * 4.).floor() as i16,
                (hi[0] * 4.).ceil() as i16,
                (lo[1] * 4.).floor() as i16,
                (hi[1] * 4.).ceil() as i16,
                (lo[2] * 4.).floor() as i16,
                (hi[2] * 4.).ceil() as i16,
            ];
            boxes.push(bx);
            let (ls, ln) = (p.first_portal_link() as usize, p.portal_links() as usize);
            let mine = self.portal_links.get(ls..ls + ln).unwrap_or(&[]);
            let link_id = links.len() as u32;
            links.extend_from_slice(mine);
            let part = (pi / per_part) as u32;
            let pf = (p.part_flags & 0xF)
                | ((part & 0xFF) << 4)
                | ((mine.len() as u32 & 7) << 12)
                | ((link_id & 0x1FFFF) << 15);
            let mut b = [0u8; 48];
            b[0..2].copy_from_slice(&p.flags0.to_le_bytes());
            let count = (r.len() as u16 & 0x7FF) << 5 | (p.index_low as u16 & 31);
            b[2..4].copy_from_slice(&count.to_le_bytes());
            b[4..6].copy_from_slice(&(first as u16).to_le_bytes());
            b[6..8].copy_from_slice(&p.area.to_le_bytes());
            for (k, v) in bx.iter().enumerate() {
                b[0x18 + k * 2..0x1A + k * 2].copy_from_slice(&v.to_le_bytes());
            }
            b[0x24..0x28].copy_from_slice(&p.flags1.to_le_bytes());
            b[0x28..0x2C].copy_from_slice(&p.flags2.to_le_bytes());
            b[0x2C..0x30].copy_from_slice(&pf.to_le_bytes());
            polys.push(b);
        }

        // The sector tree: boxes as CodeWalker splits them (its odd z values included).
        struct Node {
            min: [f32; 3],
            max: [f32; 3],
            kids: Option<[usize; 4]>,
            polys: Vec<u16>,
            points: Vec<[u8; 8]>,
            first_point: u32,
        }
        let depth = if self.is_vehicle() { 0 } else { 2 };
        let mut nodes: Vec<Node> = Vec::with_capacity(21);
        let mut taken = vec![false; self.points.len()];
        let mut next_point = 0u32;
        let cell_box = |mn: [f32; 3], mx: [f32; 3]| {
            [
                (mn[0] * 4.).floor() as i16,
                (mx[0] * 4.).ceil() as i16,
                (mn[1] * 4.).floor() as i16,
                (mx[1] * 4.).ceil() as i16,
                (mn[2] * 4.).floor() as i16,
                (mx[2] * 4.).ceil() as i16,
            ]
        };
        #[allow(clippy::too_many_arguments)]
        fn build(
            nodes: &mut Vec<Node>,
            mn: [f32; 3],
            mx: [f32; 3],
            depth: u32,
            boxes: &[[i16; 6]],
            points: &[NavPoint],
            taken: &mut [bool],
            next_point: &mut u32,
            cell_box: &dyn Fn([f32; 3], [f32; 3]) -> [i16; 6],
            pq: &dyn Fn([f32; 3]) -> [u16; 3],
        ) -> usize {
            let at = nodes.len();
            nodes.push(Node {
                min: mn,
                max: mx,
                kids: None,
                polys: Vec::new(),
                points: Vec::new(),
                first_point: 0,
            });
            if depth == 0 {
                let nb = cell_box(mn, mx);
                let polys: Vec<u16> = boxes
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| {
                        b[1] >= nb[0] && b[0] <= nb[1] && b[3] >= nb[2] && b[2] <= nb[3]
                    })
                    .map(|(i, _)| i as u16)
                    .collect();
                let mut pts = Vec::new();
                for (i, p) in points.iter().enumerate() {
                    let v = p.position;
                    if !taken[i] && v[0] >= mn[0] && v[0] <= mx[0] && v[1] >= mn[1] && v[1] <= mx[1]
                    {
                        taken[i] = true;
                        let k = pq(v);
                        let mut b = [0u8; 8];
                        for c in 0..3 {
                            b[c * 2..c * 2 + 2].copy_from_slice(&k[c].to_le_bytes());
                        }
                        b[6] = p.angle;
                        b[7] = p.kind;
                        pts.push(b);
                    }
                }
                let n = &mut nodes[at];
                n.first_point = *next_point;
                *next_point += pts.len() as u32;
                n.polys = polys;
                n.points = pts;
                return at;
            }
            let c = [(mn[0] + mx[0]) * 0.5, (mn[1] + mx[1]) * 0.5, (mn[2] + mx[2]) * 0.5];
            let boxes4 = [
                ([c[0], c[1], c[2]], [mx[0], mx[1], mx[2]]),
                ([c[0], mn[1], 0.], [mx[0], c[1], 0.]),
                ([mn[0], mn[1], mn[2]], [c[0], c[1], c[2]]),
                ([mn[0], c[1], 0.], [c[0], mx[1], 0.]),
            ];
            let mut kids = [0usize; 4];
            for (k, (a, b)) in boxes4.into_iter().enumerate() {
                kids[k] =
                    build(nodes, a, b, depth - 1, boxes, points, taken, next_point, cell_box, pq);
            }
            nodes[at].kids = Some(kids);
            at
        }
        // Points outside the cell go to the leaf nearest them rather than being lost.
        let points = self.clone_points_clamped();
        build(
            &mut nodes,
            self.min,
            self.max,
            depth,
            &boxes,
            &points,
            &mut taken,
            &mut next_point,
            &cell_box,
            &q,
        );

        // Blocks, in order.
        let nv = verts.len();
        let lists: [(usize, usize); 4] =
            [(nv, 6), (inds.len(), 2), (edges.len(), 8), (polys.len(), 48)];
        let mut lens: Vec<usize> = vec![0x170, PAGES_INFO];
        let mut list_at = [0usize; 4];
        for (li, &(n, stride)) in lists.iter().enumerate() {
            let parts = n.div_ceil(PART_BYTES / stride);
            list_at[li] = lens.len();
            lens.push(if n == 0 { 0 } else { 48 });
            lens.push(parts * 16);
            lens.push(parts * 4);
            for p in 0..parts {
                let items = (n - p * (PART_BYTES / stride)).min(PART_BYTES / stride);
                lens.push(items * stride);
            }
        }
        let node_at = lens.len();
        for n in &nodes {
            lens.push(96);
            let leaf = n.kids.is_none();
            lens.push(if leaf { 32 } else { 0 });
            lens.push(n.polys.len() * 2);
            lens.push(n.points.len() * 8);
        }
        let portals_at = lens.len();
        lens.push(self.portals.len() * 28);
        lens.push(links.len() * 2);
        let paged = lay_out(&lens);
        let mut d = paged.memory();
        file_base(&mut d, self.vft, &paged, 1);
        let put = |d: &mut [u8], at: usize, b: &[u8]| d[at..at + b.len()].copy_from_slice(b);
        let ptr = |d: &mut [u8], at: usize, block: usize| {
            let v = if lens[block] == 0 { 0 } else { paged.va(block) };
            d[at..at + 8].copy_from_slice(&v.to_le_bytes());
        };

        // Lists.
        let item_bytes = |li: usize, i: usize| -> Vec<u8> {
            match li {
                0 => verts[i].iter().flat_map(|v| v.to_le_bytes()).collect(),
                1 => inds[i].to_le_bytes().to_vec(),
                2 => edges[i].iter().flat_map(|v| v.to_le_bytes()).collect(),
                _ => polys[i].to_vec(),
            }
        };
        let root_ptr = [0x70usize, 0x80, 0x88, 0x118];
        for (li, &(n, stride)) in lists.iter().enumerate() {
            let at = list_at[li];
            if n == 0 {
                continue;
            }
            let per = PART_BYTES / stride;
            let parts = n.div_ceil(per);
            let h = paged.pos[at];
            put(&mut d, h, &LIST_VFT[li].to_le_bytes());
            put(&mut d, h + 4, &1u32.to_le_bytes());
            put(&mut d, h + 8, &(n as u32).to_le_bytes());
            ptr(&mut d, h + 0x10, at + 1);
            ptr(&mut d, h + 0x18, at + 2);
            put(&mut d, h + 0x20, &(parts as u32).to_le_bytes());
            for p in 0..parts {
                let pa = paged.pos[at + 1] + p * 16;
                ptr(&mut d, pa, at + 3 + p);
                let items = (n - p * per).min(per);
                put(&mut d, pa + 8, &(items as u32).to_le_bytes());
                put(&mut d, paged.pos[at + 2] + p * 4, &((p * per) as u32).to_le_bytes());
                let base = paged.pos[at + 3 + p];
                for i in 0..items {
                    put(&mut d, base + i * stride, &item_bytes(li, p * per + i));
                }
            }
            ptr(&mut d, root_ptr[li], at);
        }

        // The sector tree.
        let mut tree_bytes = 0u32;
        let mut point_count = 0u32;
        for (ni, n) in nodes.iter().enumerate() {
            let b = node_at + ni * 4;
            let s = paged.pos[b];
            let v4 = |v: [f32; 3]| -> Vec<u8> {
                v.iter().chain([f32::NAN].iter()).flat_map(|x| x.to_le_bytes()).collect()
            };
            put(&mut d, s, &v4(n.min));
            put(&mut d, s + 0x10, &v4(n.max));
            for (k, v) in cell_box(n.min, n.max).iter().enumerate() {
                put(&mut d, s + 0x20 + k * 2, &v.to_le_bytes());
            }
            let da = self.sector_data_at as usize;
            tree_bytes += 96;
            if let Some(kids) = n.kids {
                for (k, &c) in kids.iter().enumerate() {
                    ptr(&mut d, s + da + 8 + k * 8, node_at + c * 4);
                }
            } else {
                ptr(&mut d, s + da, b + 1);
                let dd = paged.pos[b + 1];
                put(&mut d, dd, &n.first_point.to_le_bytes());
                if !n.polys.is_empty() {
                    ptr(&mut d, dd + 8, b + 2);
                }
                if !n.points.is_empty() {
                    ptr(&mut d, dd + 0x10, b + 3);
                }
                put(&mut d, dd + 0x18, &(n.polys.len() as u16).to_le_bytes());
                put(&mut d, dd + 0x1A, &(n.points.len() as u16).to_le_bytes());
                for (k, id) in n.polys.iter().enumerate() {
                    put(&mut d, paged.pos[b + 2] + k * 2, &id.to_le_bytes());
                }
                for (k, p) in n.points.iter().enumerate() {
                    put(&mut d, paged.pos[b + 3] + k * 8, p);
                }
                tree_bytes += 32 + n.polys.len() as u32 * 2 + n.points.len() as u32 * 8;
                point_count += n.points.len() as u32;
            }
        }
        ptr(&mut d, 0x120, node_at);

        // Portals and their links.
        if !self.portals.is_empty() {
            let base = paged.pos[portals_at];
            for (i, p) in self.portals.iter().enumerate() {
                let at = base + i * 28;
                put(&mut d, at, &[p.kind, p.angle]);
                put(&mut d, at + 2, &p.flags.to_le_bytes());
                let (f, t) = (q(p.from), q(p.to));
                for c in 0..3 {
                    put(&mut d, at + 4 + c * 2, &f[c].to_le_bytes());
                    put(&mut d, at + 10 + c * 2, &t[c].to_le_bytes());
                }
                for (k, v) in [p.poly_from, p.poly_from, p.poly_to, p.poly_to].iter().enumerate() {
                    put(&mut d, at + 16 + k * 2, &v.to_le_bytes());
                }
                put(&mut d, at + 24, &p.area_flags.to_le_bytes());
            }
            ptr(&mut d, 0x128, portals_at);
        }
        if !links.is_empty() {
            for (i, l) in links.iter().enumerate() {
                put(&mut d, paged.pos[portals_at + 1] + i * 2, &l.to_le_bytes());
            }
            ptr(&mut d, 0x130, portals_at + 1);
        }

        // The root's fields.
        put(&mut d, 0x10, &self.content_flags.to_le_bytes());
        put(&mut d, 0x14, &self.version.to_le_bytes());
        for (i, t) in self.transform.iter().enumerate() {
            put(&mut d, 0x20 + i * 4, &t.to_le_bytes());
        }
        for (i, s) in size.iter().enumerate() {
            put(&mut d, 0x60 + i * 4, &s.to_le_bytes());
        }
        put(&mut d, 0x6C, &0x7F80_0001u32.to_le_bytes());
        put(&mut d, 0x90, &(inds.len() as u32).to_le_bytes());
        put(&mut d, 0x94, &(adj.len() as u32).to_le_bytes());
        for (i, a) in adj.iter().enumerate() {
            put(&mut d, 0x98 + i * 4, &a.to_le_bytes());
        }
        put(&mut d, 0x138, &(nv as u32).to_le_bytes());
        put(&mut d, 0x13C, &(polys.len() as u32).to_le_bytes());
        put(&mut d, 0x140, &self.area.to_le_bytes());
        let total = tree_bytes
            + nv as u32 * 6
            + inds.len() as u32 * 2
            + edges.len() as u32 * 8
            + polys.len() as u32 * 48
            + self.portals.len() as u32 * 28;
        put(&mut d, 0x144, &total.to_le_bytes());
        put(&mut d, 0x148, &point_count.to_le_bytes());
        put(&mut d, 0x14C, &(self.portals.len() as u32).to_le_bytes());
        put(&mut d, 0x150, &(links.len() as u32).to_le_bytes());
        put(&mut d, 0x160, &self.build_hash.to_le_bytes());
        rsc7(&d, &paged, 2)
    }

    /// The points, each pulled inside the mesh's box so a leaf takes it.
    fn clone_points_clamped(&self) -> Vec<NavPoint> {
        self.points
            .iter()
            .map(|p| {
                let mut p = *p;
                for k in 0..2 {
                    p.position[k] = p.position[k].clamp(self.min[k], self.max[k]);
                }
                p
            })
            .collect()
    }

    /// Fits the box's height to the corners, points and portals (a cell's x and y stay), as
    /// CodeWalker's builder does before writing a new cell.
    pub fn fit_height(&mut self) {
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        let zs = self
            .vertices
            .iter()
            .map(|v| v[2])
            .chain(self.points.iter().map(|p| p.position[2]))
            .chain(self.portals.iter().flat_map(|p| [p.from[2], p.to[2]]));
        for z in zs {
            lo = lo.min(z);
            hi = hi.max(z);
        }
        if lo > hi {
            (lo, hi) = (0., 0.);
        }
        self.min[2] = lo;
        self.max[2] = hi;
        self.size[2] = hi - lo;
        if self.is_vehicle() {
            return;
        }
        let m = cell_min(self.area);
        self.min[0] = m[0];
        self.min[1] = m[1];
        self.max[0] = m[0] + CELL_SIZE;
        self.max[1] = m[1] + CELL_SIZE;
        self.size[0] = CELL_SIZE;
        self.size[1] = CELL_SIZE;
    }

    /// Whether every corner, point and portal end lies in the box, so writing keeps them
    /// where they are (positions are fractions of the box).
    pub fn out_of_box(&self) -> usize {
        let out = |v: &[f32; 3]| {
            (0..3).any(|k| v[k] < self.min[k] - 0.01 || v[k] > self.min[k] + self.size[k] + 0.01)
        };
        self.vertices.iter().filter(|v| out(v)).count()
            + self.points.iter().filter(|p| out(&p.position)).count()
            + self.portals.iter().filter(|p| out(&p.from) || out(&p.to)).count()
    }
}

/// Whether `p` lies inside a polygon seen from above (even-odd).
fn inside_xy(c: &[[f32; 3]], p: [f32; 3]) -> bool {
    let mut inside = false;
    let n = c.len();
    for i in 0..n {
        let (a, b) = (c[i], c[(i + 1) % n]);
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x = a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
            if p[0] < x {
                inside = !inside;
            }
        }
    }
    inside
}

/// Polygons in world space, built into the cells they lie in, as CodeWalker's `YnvBuilder`
/// does: each polygon goes to the cell holding its middle, sides across cells name the other
/// cell's polygon and carry the flags the game needs there.
#[derive(Debug, Clone, Default)]
pub struct NavBuilder {
    pub polys: Vec<BuildPoly>,
}

/// A polygon to build: corners anticlockwise seen from above, the polygon across each side
/// (by index in the builder's list), and its flags.
#[derive(Debug, Clone, Default)]
pub struct BuildPoly {
    pub corners: Vec<[f32; 3]>,
    pub across: Vec<Option<usize>>,
    pub flags: NavPoly,
}

impl NavBuilder {
    /// Builds every cell the polygons fall in; `vft` is the table word for new files.
    pub fn build(&self, vft: u32) -> BTreeMap<u32, NavMesh> {
        let centre = |p: &BuildPoly| {
            let n = p.corners.len().max(1) as f32;
            let s = p.corners.iter().fold([0f32; 2], |a, v| [a[0] + v[0], a[1] + v[1]]);
            [s[0] / n, s[1] / n]
        };
        // Each polygon's cell and its index there.
        let mut place: Vec<(u32, u16)> = Vec::with_capacity(self.polys.len());
        let mut counts: BTreeMap<u32, u16> = BTreeMap::new();
        for p in &self.polys {
            let c = centre(p);
            let (x, y) = cell_at(c[0], c[1]);
            let a = area_of(x, y);
            let n = counts.entry(a).or_insert(0);
            place.push((a, *n));
            *n += 1;
        }
        let mut cells: BTreeMap<u32, NavMesh> = BTreeMap::new();
        for (pi, p) in self.polys.iter().enumerate() {
            if p.corners.len() < 3 {
                continue;
            }
            let (a, _) = place[pi];
            let m = cells.entry(a).or_insert_with(|| NavMesh { vft, ..NavMesh::new(a, false) });
            let first = m.indices.len();
            let mut border = false;
            for (k, &v) in p.corners.iter().enumerate() {
                m.vertices.push(v);
                m.indices.push((m.vertices.len() - 1) as u16);
                let e = match p.across.get(k).copied().flatten().and_then(|j| place.get(j)) {
                    Some(&(oa, oi)) if oa == a => NavEdge::to(oa as u16, oi),
                    Some(&(oa, oi)) => {
                        border = true;
                        NavEdge::across_cells(oa as u16, oi)
                    }
                    None => NavEdge::NONE,
                };
                m.edges.push(e);
            }
            let mut f = p.flags;
            f.area = a as u16;
            f.first_index = first as u16;
            f.index_count = p.corners.len() as u16;
            f.part_flags &= 0xF;
            if border {
                f.flags1 |= CELL_EDGE;
            } else {
                f.flags1 &= !CELL_EDGE;
            }
            m.polys.push(f);
        }
        for m in cells.values_mut() {
            m.fit_height();
            m.update_content_flags();
        }
        cells
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::res::test_util::resource;

    #[test]
    fn one_triangle() {
        let mut sys = vec![0u8; 0x400];
        let put = |s: &mut Vec<u8>, at: usize, b: &[u8]| s[at..at + b.len()].copy_from_slice(b);
        let ptr = |o: usize| (0x5000_0000u64 + o as u64).to_le_bytes();
        // Size 100 x 100 x 10, sector tree minimum (-50, -50, 0).
        for (i, v) in [100f32, 100., 10.].iter().enumerate() {
            put(&mut sys, 0x60 + i * 4, &v.to_le_bytes());
        }
        put(&mut sys, 0x120, &ptr(0x180));
        put(&mut sys, 0x180, &(-50f32).to_le_bytes());
        put(&mut sys, 0x184, &(-50f32).to_le_bytes());
        put(&mut sys, 0x140, &4242u32.to_le_bytes());
        // A list header at `h` with one part of `n` items at `items`.
        let list = |s: &mut Vec<u8>, root: usize, h: usize, n: u32, items: usize| {
            put(s, root, &ptr(h));
            put(s, h + 8, &n.to_le_bytes());
            put(s, h + 0x10, &ptr(h + 0x30));
            put(s, h + 0x20, &1u32.to_le_bytes());
            put(s, h + 0x30, &ptr(items));
            put(s, h + 0x38, &n.to_le_bytes());
        };
        list(&mut sys, 0x70, 0x1C0, 3, 0x300);
        list(&mut sys, 0x80, 0x200, 3, 0x320);
        list(&mut sys, 0x118, 0x240, 1, 0x340);
        put(&mut sys, 0x300, &[0, 0, 0, 0, 0, 0]);
        put(&mut sys, 0x306, &u16::MAX.to_le_bytes());
        put(&mut sys, 0x30C + 2, &u16::MAX.to_le_bytes());
        put(&mut sys, 0x320, &[0, 0, 1, 0, 2, 0]);
        put(&mut sys, 0x340, &4u16.to_le_bytes());
        put(&mut sys, 0x342, &(3u16 << 5).to_le_bytes());
        put(&mut sys, 0x364, &4096u32.to_le_bytes());
        let mut res = resource(sys, Vec::new());
        res.system_flags = athanor_rpf::PageFlags(crate::meta_write::page_flags(1, 0x400, 0));
        let n = NavMesh::from_ynv(&res);
        assert_eq!(n.area, 4242);
        assert_eq!(n.polys.len(), 1);
        let v: Vec<_> = n.poly_vertices(&n.polys[0]).collect();
        assert_eq!(v, vec![[-50., -50., 0.], [50., -50., 0.], [-50., 50., 0.]]);
        assert_eq!(n.polys[0].colour(), [0., 1., 0.]);

        // Patched: the polygon's flags, written and read back.
        let mut p = n.polys[0];
        p.flags1 = 1024;
        p.area = 7;
        let file = NavMesh::patch_ynv(
            res.clone(),
            &YnvChanges { polys: vec![(0, p)], ..Default::default() },
        )
        .unwrap();
        let back = NavMesh::from_ynv(&Resource::from_file(&file).unwrap());
        assert_eq!(back.polys[0], p);
        assert!(
            NavMesh::patch_ynv(res, &YnvChanges { polys: vec![(3, p)], ..Default::default() })
                .is_none()
        );
    }

    /// Two squares side by side in one cell, a third in the next cell east, a point and a
    /// portal: built, written whole and read back.
    #[test]
    fn build_write_read() {
        let a = area_of(40, 40);
        let m = cell_min(a);
        let sq = |x: f32, y: f32| {
            vec![[x, y, 10.], [x + 2., y, 10.], [x + 2., y + 2., 11.], [x, y + 2., 11.]]
        };
        let (x0, y0) = (m[0] + CELL_SIZE - 4., m[1] + 10.);
        let flags = NavPoly { flags0: 4, flags1: 1024, ..Default::default() };
        let b = NavBuilder {
            polys: vec![
                BuildPoly { corners: sq(x0, y0), across: vec![None, Some(1), None, None], flags },
                BuildPoly {
                    corners: sq(x0 + 2., y0),
                    across: vec![None, Some(2), None, Some(0)],
                    flags,
                },
                BuildPoly {
                    corners: sq(x0 + 4., y0),
                    across: vec![None, None, None, Some(1)],
                    flags,
                },
            ],
        };
        let mut cells = b.build(0x1234);
        assert_eq!(cells.len(), 2);
        let east = cells[&(a + 1)].clone();
        let m0 = cells.get_mut(&a).unwrap();
        assert_eq!(m0.polys.len(), 2);
        assert_eq!(m0.edges[1], NavEdge::to(a as u16, 1));
        assert_eq!(m0.edges[5], NavEdge::across_cells((a + 1) as u16, 0));
        assert!(m0.polys[1].flags1 & CELL_EDGE != 0);
        assert!(m0.polys[0].flags1 & CELL_EDGE == 0);
        assert_eq!(east.edges[3], NavEdge::across_cells(a as u16, 1));
        m0.points.push(NavPoint { position: [x0 + 1., y0 + 1., 10.], angle: 64, kind: 2 });
        m0.portals.push(NavPortal {
            kind: 1,
            from: [x0 + 0.5, y0 + 0.5, 10.],
            to: [x0 + 2.5, y0 + 0.5, 10.],
            poly_from: 0,
            poly_to: 1,
            ..Default::default()
        });
        m0.update_content_flags();
        let file = m0.write_ynv();
        let back = NavMesh::from_ynv(&Resource::from_file(&file).unwrap());
        assert_eq!(back.vft, 0x1234);
        assert_eq!(back.area, a);
        assert_eq!(back.polys.len(), 2);
        assert_eq!(back.content_flags, STATIC | HAS_POLYS | HAS_PORTALS);
        // Shared corners are joined.
        assert_eq!(back.vertices.len(), 6);
        assert_eq!(back.edges, m0.edges);
        for (p, q) in back.polys.iter().zip(&m0.polys) {
            assert_eq!((p.flags0, p.flags1, p.area), (q.flags0, q.flags1, q.area));
        }
        let near = |a: [f32; 3], b: [f32; 3]| (0..3).all(|k| (a[k] - b[k]).abs() < 0.01);
        let v: Vec<_> = back.poly_vertices(&back.polys[1]).collect();
        let w: Vec<_> = m0.poly_vertices(&m0.polys[1]).collect();
        assert!(v.iter().zip(&w).all(|(a, b)| near(*a, *b)));
        assert_eq!(back.points.len(), 1);
        assert!(near(back.points[0].position, m0.points[0].position));
        assert_eq!(back.points[0].angle, 64);
        assert_eq!(back.portals.len(), 1);
        assert!(near(back.portals[0].to, m0.portals[0].to));
        assert_eq!(back.sector_data_at, 0x2C);
        // Once on the file's grid, reading and writing again gives the same bytes (the first
        // write rounds corners to the grid, which can move a polygon's box by a quarter).
        let again = back.write_ynv();
        let third = NavMesh::from_ynv(&Resource::from_file(&again).unwrap()).write_ynv();
        assert_eq!(third, again);
    }

    #[test]
    fn edit_polys() {
        let a = area_of(10, 10);
        let m = cell_min(a);
        let mut n = NavMesh::new(a, false);
        let sq = |x: f32| {
            [[x, m[1], 0.], [x + 2., m[1], 0.], [x + 2., m[1] + 2., 0.], [x, m[1] + 2., 0.]]
        };
        let p0 = n.add_poly(&sq(m[0]), None).unwrap();
        let p1 = n.add_poly(&sq(m[0] + 2.), None).unwrap();
        let p2 = n.add_poly(&sq(m[0] + 4.), None).unwrap();
        assert_eq!(n.vertices.len(), 8);
        assert_eq!(n.poly_edges(&n.polys[p0])[1], NavEdge::to(a as u16, 1));
        assert_eq!(n.poly_edges(&n.polys[p1])[3], NavEdge::to(a as u16, 0));
        assert_eq!(n.poly_edges(&n.polys[p2])[3], NavEdge::to(a as u16, 1));
        n.portals.push(NavPortal { poly_from: 2, poly_to: 0, ..Default::default() });
        let map = n.remove_poly(1).unwrap();
        assert_eq!(map, vec![0, NONE, 1]);
        assert_eq!(n.polys.len(), 2);
        assert!(!n.poly_edges(&n.polys[0])[1].is_linked());
        assert_eq!(n.portals[0].poly_from, 1);
        // Moving a polygon moves the corners it shares.
        n.move_poly(0, [0., 0., 1.]);
        assert!(n.poly_vertices(&n.polys[0]).all(|v| v[2] == 1.));
        assert_eq!(n.poly_at([m[0] + 5., m[1] + 1., 0.]), Some(1));
        assert_eq!(area_from_name("x64\\navmesh[30][30].ynv"), Some(a));
        assert_eq!(file_name(a), "navmesh[30][30].ynv");
    }
}
