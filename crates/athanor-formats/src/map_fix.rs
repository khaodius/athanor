//! What a map file needs before a server streams it, done on every save instead of by hand:
//! flags and content flags from what the file holds, entities and streaming extents from what
//! it places, each LOD entity's child count from the entities that name it, and the parent
//! links of child files after their LOD file loses entities.
//!
//! Flags and extents follow CodeWalker's `YmapFile.CalcFlags` and `CalcExtents`, which its
//! project window runs on every save by default; the rest are steps it leaves to the user.
//!
//! Everything is patched in place over the inflated pages: the file keeps its layout and only
//! the words that change are written, and a file that needs nothing is not compressed again.

use crate::drawable::Aabb;
use crate::map::{LodLevel, MapData};
use crate::res::Resource;

/// What an archetype tells the extents: its box and its LOD distance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArchetypeBounds {
    pub aabb: Aabb,
    pub lod_dist: f32,
}

/// What a file's own bytes cannot tell.
#[derive(Default)]
pub struct FixInputs<'a> {
    /// An archetype's bounds by name; entities of unknown archetypes count as points.
    pub archetype: Option<&'a dyn Fn(u32) -> Option<ArchetypeBounds>>,
    /// The positions of a LOD lights file's lights, which are kept in its distant lights
    /// parent; without them its old extents are kept around them.
    pub lod_light_positions: Option<&'a [[f32; 3]]>,
    /// How many entities of other files name each entity of this one as their LOD parent,
    /// when every child file is known; the counts stay as they are without it.
    pub child_counts: Option<&'a [u32]>,
}

/// What was changed.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct FixReport {
    /// `(old, new)` flags, when they changed.
    pub flags: Option<(u32, u32)>,
    pub content_flags: Option<(u32, u32)>,
    pub extents: bool,
    /// Entities whose child count was corrected.
    pub child_counts: usize,
    /// Archetypes the file places that no loaded `.ytyp` defines: invisible in game.
    pub missing_archetypes: Vec<u32>,
}

impl FixReport {
    pub fn changed(&self) -> bool {
        self.flags.is_some()
            || self.content_flags.is_some()
            || self.extents
            || self.child_counts > 0
    }
}

#[inline]
fn bit(v: &mut u32, b: u32) {
    *v |= 1 << b;
}

/// CodeWalker's `CalcFlags`.
pub fn calc_flags(m: &MapData<'_>) -> (u32, u32) {
    let (mut flags, mut content) = (0u32, 0u32);
    for e in m.entities() {
        match e.lod_level() {
            LodLevel::OrphanHd | LodLevel::Hd => bit(&mut content, 0),
            LodLevel::Lod => {
                bit(&mut content, 1);
                bit(&mut flags, 1);
            }
            LodLevel::Slod1 => {
                bit(&mut content, 4);
                bit(&mut flags, 1);
            }
            LodLevel::Slod2 | LodLevel::Slod3 | LodLevel::Slod4 => {
                bit(&mut content, 2);
                bit(&mut content, 4);
                bit(&mut flags, 1);
            }
            LodLevel::Unknown(_) => {}
        }
        if e.is_mlo() {
            bit(&mut content, 3);
        }
    }
    if m.physics_dictionaries().len() > 0 {
        bit(&mut content, 6);
    }
    if m.grass_batches().len() > 0 {
        bit(&mut content, 10);
    }
    if m.lod_lights().array(8).1 > 0 {
        bit(&mut content, 7);
    }
    if m.distant_lod_lights().array(8).1 > 0 {
        bit(&mut flags, 1);
        bit(&mut content, 8);
    }
    if m.box_occluders().len() > 0 || m.occlude_models().len() > 0 {
        bit(&mut content, 5);
    }
    (flags, content)
}

/// Rotates `v` by the unit quaternion `q` (`x, y, z, w`).
#[inline]
fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = q;
    // t = 2 * cross(q.xyz, v); v' = v + w * t + cross(q.xyz, t)
    let t = [2. * (y * v[2] - z * v[1]), 2. * (z * v[0] - x * v[2]), 2. * (x * v[1] - y * v[0])];
    [
        v[0] + w * t[0] + (y * t[2] - z * t[1]),
        v[1] + w * t[1] + (z * t[0] - x * t[2]),
        v[2] + w * t[2] + (x * t[1] - y * t[0]),
    ]
}

/// A growing box, empty until something is added.
#[derive(Clone, Copy)]
struct Grow {
    min: [f32; 3],
    max: [f32; 3],
}

impl Grow {
    const EMPTY: Self = Self { min: [f32::MAX; 3], max: [f32::MIN; 3] };

    #[inline]
    fn add(&mut self, lo: [f32; 3], hi: [f32; 3]) {
        for k in 0..3 {
            self.min[k] = self.min[k].min(lo[k]);
            self.max[k] = self.max[k].max(hi[k]);
        }
    }

    #[inline]
    fn pad(p: [f32; 3], r: f32) -> ([f32; 3], [f32; 3]) {
        ([p[0] - r, p[1] - r, p[2] - r], [p[0] + r, p[1] + r, p[2] + r])
    }

    fn is_empty(&self) -> bool {
        self.min[0] > self.max[0]
    }
}

/// CodeWalker's `CalcExtents`: `(entities, streaming)`, or `None` when the file places nothing.
pub fn calc_extents(m: &MapData<'_>, inp: &FixInputs<'_>) -> Option<(Aabb, Aabb)> {
    let (mut e, mut s) = (Grow::EMPTY, Grow::EMPTY);
    for ent in m.entities() {
        let p = ent.position();
        let mut lod = ent.lod_dist();
        match inp.archetype.and_then(|f| f(ent.archetype())) {
            Some(a) => {
                if lod <= 0. {
                    lod = a.lod_dist;
                }
                let q = ent.world_rotation();
                let sc = [ent.scale_xy(), ent.scale_xy(), ent.scale_z()];
                let (bmin, bmax) = (a.aabb.min, a.aabb.max);
                for c in 0..8 {
                    let pick = |k: usize| if c >> k & 1 == 0 { bmin[k] } else { bmax[k] };
                    let corner = [pick(0) * sc[0], pick(1) * sc[1], pick(2) * sc[2]];
                    // The streaming box is the entity box grown by the LOD distance before
                    // rotating, as CodeWalker does.
                    let grown = [
                        corner[0] + if c & 1 == 0 { -lod } else { lod },
                        corner[1] + if c & 2 == 0 { -lod } else { lod },
                        corner[2] + if c & 4 == 0 { -lod } else { lod },
                    ];
                    let r = rotate(q, corner);
                    let w = [r[0] + p[0], r[1] + p[1], r[2] + p[2]];
                    e.add(w, w);
                    let r = rotate(q, grown);
                    let w = [r[0] + p[0], r[1] + p[1], r[2] + p[2]];
                    s.add(w, w);
                }
            }
            None => {
                e.add(p, p);
                let (lo, hi) = Grow::pad(p, lod.max(0.));
                s.add(lo, hi);
            }
        }
    }
    for g in m.grass_batches() {
        let bb = g.aabb();
        let d = g.lod_dist() as f32;
        e.add(bb.min, bb.max);
        s.add(Grow::pad(bb.min, d).0, Grow::pad(bb.max, d).1);
    }
    for c in m.car_generators() {
        let len = c.perpendicular_length();
        let p = c.position();
        let (lo, hi) = Grow::pad(p, len);
        e.add(lo, hi);
        let (lo, hi) = Grow::pad(p, len * 2.);
        s.add(lo, hi);
    }
    let lights = |pos: &mut dyn Iterator<Item = [f32; 3]>,
                  near: f32,
                  far: f32,
                  e: &mut Grow,
                  s: &mut Grow| {
        let mut bb = Grow::EMPTY;
        for p in pos {
            bb.add(p, p);
        }
        if !bb.is_empty() {
            e.add(Grow::pad(bb.min, near).0, Grow::pad(bb.max, near).1);
            s.add(Grow::pad(bb.min, far).0, Grow::pad(bb.max, far).1);
        }
    };
    if m.lod_lights().array(8).1 > 0 {
        match inp.lod_light_positions {
            Some(p) => lights(&mut p.iter().copied(), 20., 950., &mut e, &mut s),
            None => {
                // Where the lights are is in the parent file: keep what the file said.
                let (oe, os) = (m.entities_extents(), m.streaming_extents());
                if oe.min[0] <= oe.max[0] {
                    e.add(oe.min, oe.max);
                }
                if os.min[0] <= os.max[0] {
                    s.add(os.min, os.max);
                }
            }
        }
    }
    let d = m.distant_lod_lights();
    let pos = d.array_bytes(8, 12);
    if !pos.is_empty() {
        let f = |b: &[u8], i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        let mut it = pos.as_chunks::<12>().0.iter().map(|c| [f(c, 0), f(c, 4), f(c, 8)]);
        lights(&mut it, 20., 3000., &mut e, &mut s);
    }
    for b in m.box_occluders() {
        let h =
            0.5 * (b.size[0] * b.size[0] + b.size[1] * b.size[1] + b.size[2] * b.size[2]).sqrt();
        let (lo, hi) = Grow::pad(b.centre, h);
        e.add(lo, hi);
        s.add(lo, hi);
    }
    for o in m.occlude_models() {
        let (lo, hi) = (o.vec3(0), o.vec3(16));
        e.add(lo, hi);
        s.add(lo, hi);
    }
    (!e.is_empty() && !s.is_empty())
        .then_some((Aabb { min: e.min, max: e.max }, Aabb { min: s.min, max: s.max }))
}

/// Whether each entity's parent index points into its own file, as CodeWalker tells: in a file
/// with a parent file, only an entity not flagged as having its LOD there, whose parent here is
/// at a coarser level. The others' point into the parent file (or nowhere).
pub fn own_links(m: &MapData<'_>) -> Vec<bool> {
    let list: Vec<(i32, i32, u32)> =
        m.entities().map(|e| (e.parent_index(), level_code(e.lod_level()), e.flags())).collect();
    let alone = m.parent() == 0;
    list.iter()
        .map(|&(p, level, flags)| {
            let Some(&(_, above, _)) = usize::try_from(p).ok().and_then(|p| list.get(p)) else {
                return alone && p >= 0;
            };
            alone || (flags & crate::map::LOD_IN_PARENT_MAP == 0 && above > level && above != 5)
        })
        .collect()
}

const fn level_code(l: LodLevel) -> i32 {
    match l {
        LodLevel::Hd => 0,
        LodLevel::Lod => 1,
        LodLevel::Slod1 => 2,
        LodLevel::Slod2 => 3,
        LodLevel::Slod3 => 4,
        LodLevel::OrphanHd => 5,
        LodLevel::Slod4 => 6,
        LodLevel::Unknown(c) => c,
    }
}

/// How many entities of the file name each of its entities as LOD parent.
fn own_child_counts(m: &MapData<'_>) -> Vec<u32> {
    let mut n = vec![0u32; m.entity_count()];
    for (e, _) in m.entities().zip(own_links(m)).filter(|(_, own)| *own) {
        if let Some(c) = usize::try_from(e.parent_index()).ok().and_then(|p| n.get_mut(p)) {
            *c += 1;
        }
    }
    n
}

/// How many entities of a child file name each entity of its parent as LOD parent, added
/// into `counts`.
pub fn add_child_counts(child: &MapData<'_>, counts: &mut [u32]) {
    for (e, _) in child.entities().zip(own_links(child)).filter(|(_, own)| !*own) {
        if let Some(c) = usize::try_from(e.parent_index()).ok().and_then(|p| counts.get_mut(p)) {
            *c += 1;
        }
    }
}

fn put(d: &mut [u8], at: usize, v: &[u8]) -> Option<()> {
    d.get_mut(at..at + v.len())?.copy_from_slice(v);
    Some(())
}

fn put_vec3(d: &mut [u8], at: usize, v: [f32; 3]) -> Option<()> {
    for k in 0..3 {
        put(d, at + k * 4, &v[k].to_le_bytes())?;
    }
    Some(())
}

/// Brings a map file (its inflated pages) up to date: flags, extents and child counts. Returns the new file when
/// anything changed, and what did. `None` for the file when it is not a map file.
pub fn finalize_ymap(
    mut res: Resource<'_>,
    inp: &FixInputs<'_>,
) -> Option<(Option<Vec<u8>>, FixReport)> {
    let mut report = FixReport::default();
    let (root, flags, extents, kids) = {
        let m = MapData::from_ymap(&res)?;
        let root = res.offset_of(m.0.data)?;
        let (old_f, old_c) = (m.flags(), m.content_flags());
        let (f, c) = calc_flags(&m);
        if f != old_f {
            report.flags = Some((old_f, f));
        }
        if c != old_c {
            report.content_flags = Some((old_c, c));
        }
        let extents = calc_extents(&m, inp)
            .filter(|(e, s)| *e != m.entities_extents() || *s != m.streaming_extents());
        report.extents = extents.is_some();
        if let Some(arch) = inp.archetype {
            let mut miss: Vec<u32> =
                m.entities().map(|e| e.archetype()).filter(|&a| arch(a).is_none()).collect();
            miss.sort_unstable();
            miss.dedup();
            report.missing_archetypes = miss;
        }
        // The counts the file should hold, from itself and from its child files.
        // A file with a parent file may have children of its own not told about here.
        let kids: Vec<(usize, u32)> = if inp.child_counts.is_some() || m.parent() == 0 {
            let mut want = own_child_counts(&m);
            for (a, b) in want.iter_mut().zip(inp.child_counts.unwrap_or_default()) {
                *a += b;
            }
            m.entities()
                .zip(want)
                .filter(|(e, n)| e.num_children() != *n)
                .filter_map(|(e, n)| Some((res.offset_of(e.0.data)?, n)))
                .collect()
        } else {
            Vec::new()
        };
        report.child_counts = kids.len();
        (root, (f, c), extents, kids)
    };
    if !report.changed() {
        return Some((None, report));
    }
    let d = res.pages_mut();
    put(d, root + 16, &flags.0.to_le_bytes())?;
    put(d, root + 20, &flags.1.to_le_bytes())?;
    if let Some((e, s)) = extents {
        put_vec3(d, root + 32, s.min)?;
        put_vec3(d, root + 48, s.max)?;
        put_vec3(d, root + 64, e.min)?;
        put_vec3(d, root + 80, e.max)?;
    }
    for (at, n) in kids {
        put(d, at + 88, &n.to_le_bytes())?;
    }
    Some((Some(res.to_file(9)), report))
}

/// Points a child file's entities at their LOD parents' new indices after the parent file
/// lost entities: `remap[old]` is the new index, or `None` for one removed, whose children
/// become orphans. Returns the new file and how many entities changed, or `None` for the file
/// when none did.
pub fn remap_parents(
    mut res: Resource<'_>,
    remap: &[Option<u32>],
) -> Option<(Option<Vec<u8>>, usize)> {
    let fix: Vec<(usize, i32, bool)> = {
        let m = MapData::from_ymap(&res)?;
        m.entities()
            .zip(own_links(&m))
            .filter(|(_, own)| !*own)
            .filter_map(|(e, _)| {
                let p = usize::try_from(e.parent_index()).ok()?;
                let np = remap.get(p).copied().flatten().map_or(-1, |n| n as i32);
                (np != p as i32).then(|| {
                    let orphan = np < 0 && e.lod_level() == LodLevel::Hd;
                    Some((res.offset_of(e.0.data)?, np, orphan))
                })?
            })
            .collect()
    };
    if fix.is_empty() {
        return Some((None, 0));
    }
    let d = res.pages_mut();
    for &(at, np, orphan) in &fix {
        put(d, at + 72, &np.to_le_bytes())?;
        if orphan {
            put(d, at + 84, &5i32.to_le_bytes())?;
        }
    }
    Some((Some(res.to_file(9)), fix.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_by_quaternion() {
        let s = std::f32::consts::FRAC_1_SQRT_2;
        // 90 degrees about z takes x to y.
        let r = rotate([0., 0., s, s], [1., 0., 0.]);
        assert!((r[0]).abs() < 1e-5 && (r[1] - 1.).abs() < 1e-5 && r[2].abs() < 1e-5);
        assert_eq!(rotate([0., 0., 0., 1.], [1., 2., 3.]), [1., 2., 3.]);
    }

    #[test]
    fn grows_boxes() {
        let mut g = Grow::EMPTY;
        assert!(g.is_empty());
        g.add([1., 2., 3.], [1., 2., 3.]);
        let (lo, hi) = Grow::pad([0.; 3], 2.);
        g.add(lo, hi);
        assert_eq!(g.min, [-2.; 3]);
        assert_eq!(g.max, [2., 2., 3.]);
    }
}
