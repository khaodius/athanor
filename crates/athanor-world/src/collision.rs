//! Static collision: which `.ybn` files lie around the camera, from the game's cache, and their
//! meshes as coloured triangles for the collision view.

use athanor_crypto::hash::joaat_lower;
use athanor_formats::bounds::{Bound, Polygon};
use athanor_formats::cachedat::{BoundsItem, bounds_store};
use athanor_formats::res::Resource;
use athanor_formats::ybn::apply;
use athanor_game::{FileKind, GameFs, HashMap, HashSet, WorldIndex};
use rayon::prelude::*;

use crate::gizmo::{LineVertex, rgba};

/// The layer an interior's collision file is listed under once an instance places it in the
/// world: past CodeWalker's four, and never in the game's cache, which leaves interiors out.
pub const INTERIOR_LAYER: u32 = 0x100;

/// Every exterior collision file's box and layer. Interior collision is in its interior's own
/// space, so it is left out, as CodeWalker leaves it out.
pub fn bounds_index(fs: &GameFs, world: &WorldIndex) -> Vec<BoundsItem> {
    // The update's cache first, as CodeWalker reads it; a file found by name alone may be
    // another pack's cache without the bounds store.
    let data = [
        "update\\update.rpf\\common\\data\\gta5_cache_y.dat",
        "update\\update2.rpf\\common\\data\\gta5_cache_y.dat",
        "common.rpf\\data\\gta5_cache_y.dat",
    ]
    .iter()
    .filter_map(|p| fs.read_path(p))
    .chain(fs.find_name("gta5_cache_y.dat").and_then(|f| fs.read(f)))
    .find(|d| !bounds_store(d).is_empty());
    let Some(data) = data else {
        log::warn!(target: "athanor::collision", "no gta5_cache_y.dat with a bounds store was found");
        return Vec::new();
    };
    let interiors: HashSet<u32> = world
        .archetypes
        .values()
        .filter(|a| a.kind == athanor_formats::map::ArchetypeKind::Mlo)
        .map(|a| a.name)
        .collect();
    // Then each DLC pack's own cache, as CodeWalker reads them: the main one lists only the
    // original map's files, not the copies the multiplayer packs replace them with.
    let mut dlc = Vec::new();
    fs.walk_files(|f, path| {
        if path.len() > 12
            && path.as_bytes()[path.len() - 12..].eq_ignore_ascii_case(b"_cache_y.dat")
            && !fs.name(f).eq_ignore_ascii_case("gta5_cache_y.dat")
        {
            dlc.push(f);
        }
    });
    let more: Vec<Vec<BoundsItem>> =
        dlc.par_iter().map(|&f| fs.read(f).map_or_else(Vec::new, |d| bounds_store(&d))).collect();
    let mut at: HashMap<u32, usize> = HashMap::default();
    let mut items: Vec<BoundsItem> = Vec::new();
    for b in bounds_store(&data).into_iter().chain(more.into_iter().flatten()) {
        match at.entry(b.name) {
            std::collections::hash_map::Entry::Occupied(e) => items[*e.get()] = b,
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(items.len());
                items.push(b);
            }
        }
    }
    // Replacements no cache lists: their boxes from the files, on the original's layer.
    let unlisted: Vec<(u32, athanor_game::FileRef, u32)> = fs
        .files_of(FileKind::Ybn)
        .filter(|(h, _)| !at.contains_key(h))
        .filter_map(|(h, f)| {
            let n = fs.name(f);
            let stem = n.rsplit_once('.').map_or(&*n, |(s, _)| s);
            let of = joaat_lower(athanor_game::renamed_from(stem)?.as_bytes());
            Some((h, f, items[*at.get(&of)?].layer))
        })
        .collect();
    items.par_extend(unlisted.par_iter().filter_map(|&(name, f, layer)| {
        let res = fs.resource(f)?;
        let bb = Bound::from_ybn(&res).aabb();
        (bb.min[0] <= bb.max[0]).then_some(BoundsItem { name, min: bb.min, max: bb.max, layer })
    }));
    let all = items.len();
    // Those with no file belong to replaced map archives.
    items.retain(|b| {
        !interiors.contains(&b.name)
            && !world.txd.interior_ybns.contains(&b.name)
            && b.layer < 4
            && fs.find(b.name, FileKind::Ybn).is_some()
    });
    log::info!(target: "athanor::collision", "bounds store: {} collision files, {} exterior", all, items.len());
    items
}

/// Collision material names by index, from `materials.dat` as CodeWalker reads it: the
/// update's copy first.
pub fn material_names(fs: &GameFs) -> Vec<String> {
    let data = [
        "update\\update.rpf\\common\\data\\materials\\materials.dat",
        "common.rpf\\data\\materials\\materials.dat",
    ]
    .iter()
    .find_map(|p| fs.read_path(p));
    let Some(data) = data else { return Vec::new() };
    String::from_utf8_lossy(&data)
        .lines()
        .skip(1)
        .filter(|l| l.len() >= 20 && !l.starts_with('#'))
        .filter_map(|l| {
            let mut parts = l.split([' ', '\t']).filter(|p| !p.is_empty());
            let name = parts.next()?;
            (parts.count() >= 9).then(|| name.to_string())
        })
        .collect()
}

/// A colour per material type, spread around the hue circle.
fn material_colour(ty: u8) -> [f32; 3] {
    let h = (ty as f32 * 0.618_034).fract() * 6.;
    let x = 1. - (h % 2. - 1.).abs();
    let (r, g, b) = match h as u32 {
        0 => (1., x, 0.),
        1 => (x, 1., 0.),
        2 => (0., 1., x),
        3 => (0., x, 1.),
        4 => (x, 0., 1.),
        _ => (1., 0., x),
    };
    [0.35 + 0.55 * r, 0.35 + 0.55 * g, 0.35 + 0.55 * b]
}

fn push_tri(out: &mut Vec<LineVertex>, p: [[f32; 3]; 3], col: [f32; 3]) {
    let e1 = [p[1][0] - p[0][0], p[1][1] - p[0][1], p[1][2] - p[0][2]];
    let e2 = [p[2][0] - p[0][0], p[2][1] - p[0][1], p[2][2] - p[0][2]];
    let n = [
        e1[1] * e2[2] - e1[2] * e2[1],
        e1[2] * e2[0] - e1[0] * e2[2],
        e1[0] * e2[1] - e1[1] * e2[0],
    ];
    let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-9);
    // Lit from above and a little to the side, both faces alike.
    let shade = 0.45 + 0.55 * ((n[2] * 0.8 + n[0] * 0.35 + n[1] * 0.2) / l).abs();
    let c = rgba(
        (col[0] * shade * 255.) as u8,
        (col[1] * shade * 255.) as u8,
        (col[2] * shade * 255.) as u8,
        255,
    );
    for v in p {
        out.push(LineVertex { position: v, colour: c });
    }
}

/// A collision file's triangles in the world, coloured by material and shaded by facing.
pub fn collision_mesh(res: &Resource<'_>) -> Vec<LineVertex> {
    collision_mesh_ids(res).0
}

/// What part of a collision file a drawn triangle is: `part << 16 | polygon`, with
/// [`WHOLE_PART`] as the polygon for a primitive bound (a sphere, box, capsule, disc or
/// cylinder that is a bound of its own).
pub const WHOLE_PART: u32 = 0xFFFF;

/// [`collision_mesh`] with each triangle's part and polygon, for picking. Boxes are their
/// twelve triangles; spheres, capsules and cylinders a coarse mesh around their shape.
pub fn collision_mesh_ids(res: &Resource<'_>) -> (Vec<LineVertex>, Vec<u32>) {
    let mut out = (Vec::new(), Vec::new());
    bound_mesh_into(Bound::from_ybn(res), &mut out);
    out
}

/// The triangles of any bound, such as one embedded in a model, in the bound's own space.
pub fn bound_mesh(b: Bound<'_>) -> Vec<LineVertex> {
    let mut out = (Vec::new(), Vec::new());
    bound_mesh_into(b, &mut out);
    out.0
}

fn bound_mesh_into(root: Bound<'_>, out: &mut Out) {
    let mut part = 0u32;
    root.for_each_leaf(|b, m| {
        let id = part << 16;
        part += 1;
        match b.geometry() {
            Some(g) => {
                let verts: Vec<[f32; 3]> = g.vertices().map(|v| apply(m, v)).collect();
                let at = |i: usize| verts.get(i).copied();
                for (pi, p) in g.polygons().enumerate() {
                    let col = material_colour(g.material(pi).ty());
                    emit_polygon(out, id | pi as u32 & 0xFFFF, p, &at, m, col);
                }
            }
            None => {
                let blk = b.block();
                let prim = Primitive {
                    ty: b.ty(),
                    min: blk.vec3(0x30),
                    max: blk.vec3(0x20),
                    centre: blk.vec3(0x50),
                    radius: blk.f32(0x14),
                    margin: blk.f32(0x2C),
                };
                emit_primitive(out, id | WHOLE_PART, &prim, m, material_colour(b.material_index()));
            }
        }
    });
}

/// [`collision_mesh_ids`] of a collision file being edited.
pub fn model_mesh(y: &athanor_formats::ybn::Ybn) -> (Vec<LineVertex>, Vec<u32>) {
    let mut out = (Vec::new(), Vec::new());
    y.for_each_part(|part, n, m| {
        let id = (part as u32) << 16;
        match n.geometry() {
            Some(g) => {
                let verts: Vec<[f32; 3]> = g.verts.iter().map(|&v| apply(m, v)).collect();
                let at = |i: usize| verts.get(i).copied();
                for (pi, raw) in g.polys.iter().enumerate() {
                    let col = material_colour(g.mats.get(pi).map_or(0, |m| m.ty()));
                    let p = Polygon::parse(raw);
                    emit_polygon(&mut out, id | pi as u32 & 0xFFFF, p, &at, m, col);
                }
            }
            None => {
                let (min, max) = (n.box_min(), n.box_max());
                let prim = Primitive {
                    ty: n.ty(),
                    min,
                    max,
                    centre: n.sphere_centre(),
                    radius: n.sphere_radius(),
                    margin: n.margin(),
                };
                emit_primitive(&mut out, id | WHOLE_PART, &prim, m, material_colour(n.head[0x4C]));
            }
        }
    });
    out
}

type Out = (Vec<LineVertex>, Vec<u32>);

fn tri(out: &mut Out, id: u32, p: [[f32; 3]; 3], col: [f32; 3]) {
    push_tri(&mut out.0, p, col);
    out.1.push(id);
}

fn emit_polygon(
    out: &mut Out,
    id: u32,
    p: Polygon,
    at: &dyn Fn(usize) -> Option<[f32; 3]>,
    m: &[f32; 16],
    col: [f32; 3],
) {
    // Radii scale with the placement, as the bound's axes do.
    let s = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt();
    match p {
        Polygon::Triangle { v, .. } => {
            if let (Some(a), Some(b), Some(c)) =
                (at(v[0] as usize), at(v[1] as usize), at(v[2] as usize))
            {
                tri(out, id, [a, b, c], col);
            }
        }
        Polygon::Box { v } => {
            let c: Vec<[f32; 3]> =
                v.iter().filter_map(|&i| at((i as u16 & 0x7FFF) as usize)).collect();
            if c.len() != 4 {
                return;
            }
            // As CodeWalker builds it: a corner and three edges from the four stored corners.
            let a1 = scale3(sub3(add3(c[2], c[3]), add3(c[0], c[1])), 0.5);
            let e2 = sub3(sub3(c[2], a1), c[0]);
            let e3 = sub3(sub3(c[3], a1), c[0]);
            box_tris(out, id, c[0], [a1, e2, e3], col);
        }
        Polygon::Sphere { v, radius } => {
            if let Some(c) = at(v as usize) {
                sphere_tris(out, id, c, radius * s, col);
            }
        }
        Polygon::Capsule { v, radius } => {
            if let (Some(a), Some(b)) = (at(v[0] as usize), at(v[1] as usize)) {
                tube_tris(out, id, a, b, radius * s, true, col);
            }
        }
        Polygon::Cylinder { v, radius } => {
            if let (Some(a), Some(b)) = (at(v[0] as usize), at(v[1] as usize)) {
                tube_tris(out, id, a, b, radius * s, false, col);
            }
        }
        Polygon::Unknown => {}
    }
}

/// A bound that is a shape of its own, from its header.
struct Primitive {
    ty: athanor_formats::bounds::BoundType,
    min: [f32; 3],
    max: [f32; 3],
    centre: [f32; 3],
    radius: f32,
    margin: f32,
}

/// Shapes as CodeWalker draws them: a box over the box; a sphere; a capsule and cylinder
/// along y; a disc along x, as thick as twice its margin.
fn emit_primitive(out: &mut Out, id: u32, p: &Primitive, m: &[f32; 16], col: [f32; 3]) {
    use athanor_formats::bounds::BoundType as T;
    let s = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt();
    let axis = |v: [f32; 3]| {
        [
            v[0] * m[0] + v[1] * m[4] + v[2] * m[8],
            v[0] * m[1] + v[1] * m[5] + v[2] * m[9],
            v[0] * m[2] + v[1] * m[6] + v[2] * m[10],
        ]
    };
    match p.ty {
        T::Box => {
            let e = sub3(p.max, p.min);
            let corner = apply(m, p.min);
            box_tris(
                out,
                id,
                corner,
                [axis([e[0], 0., 0.]), axis([0., e[1], 0.]), axis([0., 0., e[2]])],
                col,
            );
        }
        T::Sphere => sphere_tris(out, id, apply(m, p.centre), p.radius * s, col),
        T::Capsule => {
            let h = (p.radius - p.margin).max(0.);
            let a = apply(m, sub3(p.centre, [0., h, 0.]));
            let b = apply(m, add3(p.centre, [0., h, 0.]));
            tube_tris(out, id, a, b, p.margin * s, true, col);
        }
        T::Cylinder => {
            let e = sub3(p.max, p.min).map(f32::abs);
            let a = apply(m, sub3(p.centre, [0., e[1] * 0.5, 0.]));
            let b = apply(m, add3(p.centre, [0., e[1] * 0.5, 0.]));
            tube_tris(out, id, a, b, e[0] * 0.5 * s, false, col);
        }
        T::Disc => {
            let a = apply(m, sub3(p.centre, [p.margin, 0., 0.]));
            let b = apply(m, add3(p.centre, [p.margin, 0., 0.]));
            tube_tris(out, id, a, b, p.radius * s, false, col);
        }
        _ => {}
    }
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn scale3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn box_tris(out: &mut Out, id: u32, p: [f32; 3], e: [[f32; 3]; 3], col: [f32; 3]) {
    let corner = |k: usize| {
        let mut c = p;
        for (bit, ek) in e.iter().enumerate() {
            if k & (1 << bit) != 0 {
                c = add3(c, *ek);
            }
        }
        c
    };
    const FACES: [[usize; 4]; 6] =
        [[0, 1, 3, 2], [4, 6, 7, 5], [0, 4, 5, 1], [2, 3, 7, 6], [0, 2, 6, 4], [1, 5, 7, 3]];
    for f in FACES {
        let q = f.map(corner);
        tri(out, id, [q[0], q[1], q[2]], col);
        tri(out, id, [q[0], q[2], q[3]], col);
    }
}

const SEG: usize = 10;

fn sphere_tris(out: &mut Out, id: u32, c: [f32; 3], r: f32, col: [f32; 3]) {
    let at = |i: usize, j: usize| {
        let th = std::f32::consts::PI * i as f32 / (SEG / 2) as f32;
        let ph = std::f32::consts::TAU * j as f32 / SEG as f32;
        add3(c, [r * th.sin() * ph.cos(), r * th.sin() * ph.sin(), r * th.cos()])
    };
    for i in 0..SEG / 2 {
        for j in 0..SEG {
            let (a, b, cc, d) = (at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1));
            tri(out, id, [a, b, cc], col);
            tri(out, id, [a, cc, d], col);
        }
    }
}

/// A tube from `a` to `b`, with half spheres on the ends for a capsule or flat ends.
fn tube_tris(out: &mut Out, id: u32, a: [f32; 3], b: [f32; 3], r: f32, round: bool, col: [f32; 3]) {
    let d = sub3(b, a);
    let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    let z = if l > 1e-6 { scale3(d, 1. / l) } else { [0., 0., 1.] };
    let t = if z[2].abs() < 0.9 { [0., 0., 1.] } else { [1., 0., 0.] };
    let cr = |u: [f32; 3], v: [f32; 3]| {
        [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]]
    };
    let x = cr(t, z);
    let xl = (x[0] * x[0] + x[1] * x[1] + x[2] * x[2]).sqrt().max(1e-9);
    let x = scale3(x, 1. / xl);
    let y = cr(z, x);
    let ring = |o: [f32; 3], j: usize| {
        let ph = std::f32::consts::TAU * j as f32 / SEG as f32;
        add3(o, add3(scale3(x, r * ph.cos()), scale3(y, r * ph.sin())))
    };
    for j in 0..SEG {
        let (p0, p1, q0, q1) = (ring(a, j), ring(a, j + 1), ring(b, j), ring(b, j + 1));
        tri(out, id, [p0, q0, q1], col);
        tri(out, id, [p0, q1, p1], col);
        if !round {
            tri(out, id, [a, p1, p0], col);
            tri(out, id, [b, q0, q1], col);
        }
    }
    if round {
        sphere_tris(out, id, a, r, col);
        sphere_tris(out, id, b, r, col);
    }
}

/// Rays against the static collision, as CodeWalker's world raycast places things on the
/// ground: the collision files whose boxes the ray crosses are read as needed and kept, a few
/// dozen at a time, each with a bounding volume tree over its triangles.
#[derive(Default)]
pub struct Ground {
    meshes: athanor_game::HashMap<u32, std::sync::Arc<TriTree>>,
    /// Files being edited: their triangles come from the edit, not the file.
    models: athanor_game::HashMap<u32, std::sync::Arc<athanor_formats::ybn::Ybn>>,
    /// Loaded files, oldest first.
    order: std::collections::VecDeque<u32>,
}

const GROUND_FILES: usize = 48;

impl Ground {
    /// The nearest hit along a ray within `max_t`: the distance and the face's unit normal,
    /// turned to face the ray. `index` is every collision file's box where it is drawn, and
    /// `shift` how far a file is drawn from where its own data puts it.
    pub fn ray(
        &mut self,
        fs: &GameFs,
        index: &[BoundsItem],
        shift: &dyn Fn(u32) -> crate::math::Vec3,
        o: crate::math::Vec3,
        d: crate::math::Vec3,
        max_t: f32,
    ) -> Option<(f32, crate::math::Vec3)> {
        self.ray_file(fs, index, shift, o, d, max_t, None).map(|(t, n, _, _)| (t, n))
    }

    /// [`Ground::ray`], also naming the collision file hit and the part and polygon there
    /// (see [`WHOLE_PART`]); only the files in `only` when given.
    #[allow(clippy::too_many_arguments)]
    pub fn ray_file(
        &mut self,
        fs: &GameFs,
        index: &[BoundsItem],
        shift: &dyn Fn(u32) -> crate::math::Vec3,
        o: crate::math::Vec3,
        d: crate::math::Vec3,
        max_t: f32,
        only: Option<&[u32]>,
    ) -> Option<(f32, crate::math::Vec3, u32, u32)> {
        use crate::math::Vec3;
        let mut names: Vec<(f32, u32)> = index
            .iter()
            .filter(|b| only.is_none_or(|l| l.contains(&b.name)))
            // An interior's file is in the interior's own space: hit through its placed copy
            // only.
            .filter(|b| b.layer != INTERIOR_LAYER || self.models.contains_key(&b.name))
            .filter_map(|b| {
                crate::stream::ray_box(o, d, Vec3::from_array(b.min), Vec3::from_array(b.max))
                    .filter(|&t| t <= max_t)
                    .map(|t| (t, b.name))
            })
            .collect();
        // Nearest boxes first, so farther files are skipped once something nearer is hit.
        names.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut best: Option<(f32, Vec3, u32, u32)> = None;
        for (enter, name) in names {
            if best.is_some_and(|b| b.0 < enter) {
                break;
            }
            let Some(tree) = self.mesh(fs, name, shift(name)) else { continue };
            if let Some((t, n, id)) = tree.ray_id(o, d, best.map_or(max_t, |b| b.0)) {
                best = Some((t, n, name, id));
            }
        }
        best.map(|(t, n, f, id)| (t, if n.dot(d) > 0. { n * -1. } else { n }, f, id))
    }

    /// Takes a file's triangles from an edit of it from now on, or from the file again.
    pub fn set_model(
        &mut self,
        name: u32,
        model: Option<std::sync::Arc<athanor_formats::ybn::Ybn>>,
    ) {
        match model {
            Some(m) => {
                self.models.insert(name, m);
            }
            None => {
                self.models.remove(&name);
            }
        }
        self.forget(name);
    }

    /// Whether a file's triangles come from a copy held here.
    pub fn has_model(&self, name: u32) -> bool {
        self.models.contains_key(&name)
    }

    /// Drops a file's triangles, after it moved or changed on disk.
    pub fn forget(&mut self, name: u32) {
        if self.meshes.remove(&name).is_some() {
            self.order.retain(|&n| n != name);
        }
    }

    fn mesh(
        &mut self,
        fs: &GameFs,
        name: u32,
        shift: crate::math::Vec3,
    ) -> Option<std::sync::Arc<TriTree>> {
        if let Some(m) = self.meshes.get(&name) {
            return Some(m.clone());
        }
        let (verts, ids, shift) = match self.models.get(&name) {
            Some(m) => {
                let (v, i) = model_mesh(m);
                (v, i, crate::math::Vec3::ZERO)
            }
            None => {
                let res = fs.find(name, athanor_game::FileKind::Ybn).and_then(|f| fs.resource(f));
                let (v, i) = res.map(|r| collision_mesh_ids(&r)).unwrap_or_default();
                (v, i, shift)
            }
        };
        let tris: Vec<[crate::math::Vec3; 3]> = verts
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| {
                let v = |k: usize| crate::math::Vec3::from_array(t[k].position) + shift;
                [v(0), v(1), v(2)]
            })
            .collect();
        let tree = std::sync::Arc::new(TriTree::with_ids(tris, ids));
        if self.order.len() >= GROUND_FILES
            && let Some(old) = self.order.pop_front()
        {
            self.meshes.remove(&old);
        }
        self.order.push_back(name);
        self.meshes.insert(name, tree.clone());
        Some(tree)
    }
}

/// A bounding volume tree over triangles, split at the median of the longest side.
pub struct TriTree {
    tris: Vec<[crate::math::Vec3; 3]>,
    /// Each triangle's id, kept in step with `tris`.
    ids: Vec<u32>,
    /// Box, then either children (`left`, `left + 1`) or a run of triangles.
    nodes: Vec<TriNode>,
}

struct TriNode {
    min: crate::math::Vec3,
    max: crate::math::Vec3,
    /// Leaf: first triangle and count. Inner: left child index and 0.
    start: u32,
    count: u32,
}

const LEAF: usize = 8;

impl TriTree {
    pub fn new(tris: Vec<[crate::math::Vec3; 3]>) -> Self {
        let n = tris.len();
        Self::with_ids(tris, vec![0; n])
    }

    /// A tree over triangles that each carry an id, which [`TriTree::ray_id`] returns.
    pub fn with_ids(tris: Vec<[crate::math::Vec3; 3]>, ids: Vec<u32>) -> Self {
        // Sorted together: each triangle with its id.
        let mut both: Vec<([crate::math::Vec3; 3], u32)> = tris.into_iter().zip(ids).collect();
        let nodes = Self::nodes(&mut both);
        let (tris, ids) = both.into_iter().unzip();
        Self { tris, ids, nodes }
    }

    /// How many triangles it holds.
    pub fn len(&self) -> usize {
        self.tris.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tris.is_empty()
    }

    fn nodes(tris: &mut [([crate::math::Vec3; 3], u32)]) -> Vec<TriNode> {
        let mut nodes = Vec::with_capacity(tris.len() / LEAF * 2 + 1);
        if !tris.is_empty() {
            nodes.push(TriNode {
                min: crate::math::Vec3::ZERO,
                max: crate::math::Vec3::ZERO,
                start: 0,
                count: 0,
            });
            let n = tris.len();
            Self::build(tris, &mut nodes, 0, 0, n);
        }
        nodes
    }

    fn build(
        tris: &mut [([crate::math::Vec3; 3], u32)],
        nodes: &mut Vec<TriNode>,
        at: usize,
        start: usize,
        end: usize,
    ) {
        use crate::math::Vec3;
        let span = &mut tris[start..end];
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for (t, _) in span.iter() {
            for &v in t {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        nodes[at].min = lo;
        nodes[at].max = hi;
        if span.len() <= LEAF {
            nodes[at].start = start as u32;
            nodes[at].count = span.len() as u32;
            return;
        }
        let s = hi - lo;
        let axis = if s.x >= s.y && s.x >= s.z {
            0
        } else if s.y >= s.z {
            1
        } else {
            2
        };
        let key = |t: &([Vec3; 3], u32)| (t.0[0] + t.0[1] + t.0[2]).to_array()[axis];
        let mid = span.len() / 2;
        span.select_nth_unstable_by(mid, |a, b| key(a).total_cmp(&key(b)));
        let left = nodes.len();
        let blank = || TriNode { min: Vec3::ZERO, max: Vec3::ZERO, start: 0, count: 0 };
        nodes.push(blank());
        nodes.push(blank());
        nodes[at].start = left as u32;
        nodes[at].count = 0;
        Self::build(tris, nodes, left, start, start + mid);
        Self::build(tris, nodes, left + 1, start + mid, end);
    }

    /// The nearest hit closer than `max_t`: distance and unit face normal.
    pub fn ray(
        &self,
        o: crate::math::Vec3,
        d: crate::math::Vec3,
        max_t: f32,
    ) -> Option<(f32, crate::math::Vec3)> {
        self.ray_id(o, d, max_t).map(|(t, n, _)| (t, n))
    }

    /// [`TriTree::ray`], also giving the triangle's id.
    pub fn ray_id(
        &self,
        o: crate::math::Vec3,
        d: crate::math::Vec3,
        max_t: f32,
    ) -> Option<(f32, crate::math::Vec3, u32)> {
        let mut best: Option<(f32, crate::math::Vec3, u32)> = None;
        let mut stack = Vec::with_capacity(64);
        if !self.nodes.is_empty() {
            stack.push(0usize);
        }
        while let Some(i) = stack.pop() {
            let n = &self.nodes[i];
            let limit = best.map_or(max_t, |b| b.0);
            if !crate::stream::ray_box(o, d, n.min, n.max).is_some_and(|t| t <= limit) {
                continue;
            }
            if n.count == 0 {
                stack.push(n.start as usize);
                stack.push(n.start as usize + 1);
                continue;
            }
            let (a, b) = (n.start as usize, (n.start + n.count) as usize);
            for (t, &id) in self.tris[a..b].iter().zip(&self.ids[a..b]) {
                if let Some(h) = ray_triangle(o, d, t)
                    && h < best.map_or(max_t, |b| b.0)
                {
                    best = Some((h, (t[1] - t[0]).cross(t[2] - t[0]).normalize(), id));
                }
            }
        }
        best
    }
}

/// Möller-Trumbore, both faces; the distance along `d` in its units.
#[inline]
pub fn ray_triangle(
    o: crate::math::Vec3,
    d: crate::math::Vec3,
    t: &[crate::math::Vec3; 3],
) -> Option<f32> {
    let (e1, e2) = (t[1] - t[0], t[2] - t[0]);
    let p = d.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-9 {
        return None;
    }
    let inv = 1. / det;
    let s = o - t[0];
    let u = s.dot(p) * inv;
    if !(0. ..=1.).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = d.dot(q) * inv;
    if v < 0. || u + v > 1. {
        return None;
    }
    let h = e2.dot(q) * inv;
    (h >= 0.).then_some(h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Vec3;

    #[test]
    fn rays_hit_the_nearest_triangle() {
        let mut tris = Vec::new();
        for x in 0..40 {
            for y in 0..40 {
                let (x, y) = (x as f32, y as f32);
                let z = if x > 20. { 5. } else { 0. };
                tris.push([Vec3::new(x, y, z), Vec3::new(x + 1., y, z), Vec3::new(x, y + 1., z)]);
                tris.push([
                    Vec3::new(x + 1., y, z),
                    Vec3::new(x + 1., y + 1., z),
                    Vec3::new(x, y + 1., z),
                ]);
            }
        }
        let t = TriTree::new(tris);
        let down = Vec3::new(0., 0., -1.);
        let (h, n) = t.ray(Vec3::new(10.3, 10.6, 20.), down, 100.).unwrap();
        assert!((h - 20.).abs() < 1e-4 && n.z.abs() > 0.99);
        let (h, _) = t.ray(Vec3::new(30.3, 10.6, 20.), down, 100.).unwrap();
        assert!((h - 15.).abs() < 1e-4);
        assert!(t.ray(Vec3::new(30.3, 10.6, 20.), down, 10.).is_none());
        assert!(t.ray(Vec3::new(-5., 10.6, 20.), down, 100.).is_none());
    }
}

// ---------------------------------------------------------------------------------------------
// Whether a placed entity collides, resolved as the game does.
//
// A placement is solid from two places that are independent of each other:
//
// * the model's own collision: the bound embedded in its `.ydr` (or its drawable in a `.ydd`),
//   which the game only loads when the archetype's physics dictionary is set (CodeWalker's
//   "New archetypes from YDR" sets it to the model's own name for this reason), or a fragment's
//   physics. Entity flag 4 ("Disable embedded collisions") switches it off for one placement,
//   and only HD and orphan HD placements have it at all (CodeWalker's
//   `Space.EntityCollisionsEnabled`): LOD models never collide;
// * the map's static collision: the `.ybn` files the game's bounds store places over the area,
//   and an interior's own `.ybn`. Most of the base game's buildings collide only through
//   these; the entity's flags do not reach them.
// ---------------------------------------------------------------------------------------------

/// Where a model's own collision comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelCollision {
    /// The model file was not found, so its collision is not known.
    #[default]
    Unknown,
    /// The model carries no bound.
    None,
    /// An embedded bound the archetype links through its physics dictionary.
    Embedded,
    /// An embedded bound, but the archetype's physics dictionary is empty, so the game never
    /// loads it.
    Unlinked,
    /// A fragment's physics (`.yft`).
    Fragment,
    /// An interior: its collision is the `.ybn` named as the interior, `true` when it exists.
    Interior(bool),
    /// An archetype without a model.
    Assetless,
}

impl ModelCollision {
    /// Resolves an archetype's own collision from its asset type (1 fragment, 2 drawable,
    /// 3 drawable dictionary, 4 assetless), its physics dictionary, and whether its model was
    /// found carrying a bound (`None`: the model was not found).
    pub fn resolve(
        mlo: Option<bool>,
        asset_type: i32,
        physics_dictionary: u32,
        has_bound: Option<bool>,
    ) -> Self {
        if let Some(file) = mlo {
            return Self::Interior(file);
        }
        if asset_type == 4 {
            return Self::Assetless;
        }
        match has_bound {
            None => Self::Unknown,
            Some(false) => Self::None,
            Some(true) if asset_type == 1 => Self::Fragment,
            Some(true) if physics_dictionary == 0 => Self::Unlinked,
            Some(true) => Self::Embedded,
        }
    }

    /// Whether entity flag 4 can switch this collision on and off.
    pub fn switchable(self) -> bool {
        matches!(self, Self::Embedded | Self::Fragment)
    }
}

/// Entity flag 4: the model's own (embedded) collision is left out for this placement.
pub const NO_EMBEDDED_COLLISION: u32 = 1 << 2;

/// What makes a placed entity solid, read when it is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CollisionFacts {
    pub model: ModelCollision,
    /// Surfaces of the map's static collision counted as the entity's; `None` when the map's
    /// collision was not read.
    pub map_surfaces: Option<u32>,
    /// Whether those were counted where the model's own collision shape is; else anywhere in
    /// its box, which cannot tell the entity's from what stands beside it.
    pub by_shape: bool,
    /// Surfaces anywhere in the entity's box.
    pub in_box: u32,
}

/// The verdict for one placement, with its flags and LOD level now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollisionVerdict {
    /// Whether players and vehicles hit it; `None` when that is not known.
    pub solid: Option<bool>,
    /// Whether the model's own collision is on for this placement.
    pub own: bool,
    /// Whether flag 4 changes anything for this placement.
    pub switchable: bool,
    /// One line on why.
    pub reason: String,
    /// Everything that was checked, a row each: what it is and what was found.
    pub checks: Vec<(&'static str, String)>,
}

impl CollisionFacts {
    pub fn verdict(&self, flags: u32, lod: athanor_formats::map::LodLevel) -> CollisionVerdict {
        use athanor_formats::map::LodLevel;
        let hd = matches!(lod, LodLevel::Hd | LodLevel::OrphanHd);
        let off = flags & NO_EMBEDDED_COLLISION != 0;
        let map = self.map_surfaces.unwrap_or(0);
        let map_note = match self.map_surfaces {
            Some(0) => String::new(),
            Some(n) if self.by_shape => format!(
                "; {n} surface{} of the map's collision (.ybn) where its own shape is still block",
                if n == 1 { "" } else { "s" }
            ),
            Some(n) => format!(
                "; {n} surface{} of the map's collision (.ybn) inside its box, its own or its surroundings'",
                if n == 1 { "" } else { "s" }
            ),
            None => "; the map's collision was not read".into(),
        };
        let (own, switchable, why): (bool, bool, String) = match self.model {
            ModelCollision::Interior(true) => {
                (true, false, "Interior: its own .ybn collides, whatever the flags".into())
            }
            ModelCollision::Interior(false) => {
                (false, false, "Interior without a collision file of its own".into())
            }
            _ if !hd => (
                false,
                false,
                format!("{} placements never collide; the HD model's collision counts", lod.name()),
            ),
            m if m.switchable() && off => {
                (false, true, "Its model's collision is switched off for this placement".into())
            }
            ModelCollision::Embedded => (true, true, "Its model's embedded collision is on".into()),
            ModelCollision::Fragment => (true, true, "Its fragment's collision is on".into()),
            ModelCollision::Unlinked => (
                false,
                false,
                "The model embeds a bound but the archetype's physics dictionary is empty, so \
                 the game never loads it: set the physics dictionary to the model's name"
                    .into(),
            ),
            ModelCollision::None => (false, false, "The model has no collision of its own".into()),
            ModelCollision::Assetless => (false, false, "The archetype has no model".into()),
            ModelCollision::Unknown => {
                (false, false, "The model file was not found; its collision is unknown".into())
            }
        };
        let interior = matches!(self.model, ModelCollision::Interior(_));
        let solid = if own || map > 0 {
            Some(true)
        } else if self.model == ModelCollision::Unknown
            || (self.map_surfaces.is_none() && !interior)
        {
            None
        } else {
            Some(false)
        };
        let reason = if interior { why } else { format!("{why}{map_note}") };
        let model = match self.model {
            ModelCollision::Embedded => {
                "A bound in the model file, loaded through the physics dictionary"
            }
            ModelCollision::Unlinked => {
                "A bound in the model file, never loaded: the physics dictionary is empty"
            }
            ModelCollision::Fragment => "A fragment (.yft) with its own physics",
            ModelCollision::None => "None in the model file",
            ModelCollision::Interior(true) => "An interior: the .ybn named as it",
            ModelCollision::Interior(false) => "An interior with no .ybn named as it",
            ModelCollision::Assetless => "None: the archetype has no model",
            ModelCollision::Unknown => "Unknown: the model file was not found",
        };
        let flag = match (off, self.model.switchable() && hd) {
            (true, true) => "Set: the model's own collision is off here",
            (false, true) => "Clear: the model's own collision is on here",
            (true, false) => "Set, changing nothing: there is no model collision for it to switch",
            (false, false) => {
                "Clear, changing nothing: there is no model collision for it to switch"
            }
        };
        let level = if hd {
            format!("{}: collides", lod.name())
        } else {
            format!("{}: never collides, the HD model does", lod.name())
        };
        let s = |n: u32| if n == 1 { "" } else { "s" };
        let map_row = match self.map_surfaces {
            Some(0) if self.by_shape && self.in_box > 0 => format!(
                "None where its own collision shape is. {} surface{} elsewhere in its box belong to the ground or to what stands beside it",
                self.in_box,
                s(self.in_box)
            ),
            Some(0) => "No surface inside its box".to_string(),
            Some(n) if self.by_shape => format!(
                "{n} surface{} where its own collision shape is: baked into the map, solid whatever the flag says",
                s(n)
            ),
            Some(n) => format!(
                "{n} surface{} inside its box. The model has no collision shape to compare with, so these may be its own or belong to the ground or to what stands beside it: look in Mode: Collision",
                s(n)
            ),
            None => "Not read".into(),
        };
        let result = match (solid, own, map > 0) {
            (Some(true), true, true) => "Solid, from its model and from the map's collision",
            (Some(true), true, false) => "Solid, from its model",
            (Some(true), false, _) if self.by_shape => "Solid, from the map's collision alone",
            (Some(true), false, _) => "Likely solid: the map has collision in its box",
            (Some(false), ..) => "Not solid",
            (None, ..) => "Unknown",
        };
        let checks = vec![
            ("Result", result.to_string()),
            ("Model", model.to_string()),
            ("Flag 4", flag.to_string()),
            ("LOD level", level),
            ("Map .ybn", map_row),
        ];
        CollisionVerdict { solid, own, switchable, reason, checks }
    }
}

/// Whether a model file carries collision: a `.ydr`'s embedded bound, the bound of its
/// drawable in a `.ydd`, or a `.yft`'s drawable bound or physics. `None` when the file is not
/// a model.
pub fn model_has_bound<'r>(
    res: &'r Resource<'r>,
    kind: athanor_game::FileKind,
    name: u32,
) -> Option<bool> {
    use athanor_formats::drawable::{Drawable, DrawableDictionary};
    use athanor_formats::fragment::Fragment;
    use athanor_game::FileKind;
    Some(match kind {
        FileKind::Ydr => Drawable::from_ydr(res).bound().is_some(),
        FileKind::Ydd => DrawableDictionary::from_ydd(res).get(name)?.bound().is_some(),
        FileKind::Yft => {
            let f = Fragment::from_yft(res);
            f.drawable().and_then(|d| d.bound()).is_some()
                || (0..3).any(|i| f.physics_lod(i).and_then(|l| l.bound()).is_some())
        }
        _ => return None,
    })
}

/// The collision embedded in an archetype's model, in the model's space, as CodeWalker draws
/// it in the collision view (a `.ydr`'s or `.ydd` drawable's bound, a `.yft`'s drawable bound
/// and first physics LOD): left out, as the game leaves it out, when a drawable's archetype has
/// no physics dictionary. `None` when the model has none or is not found.
pub fn embedded_mesh(
    fs: &athanor_game::GameFs,
    info: &athanor_game::ArchetypeInfo,
) -> Option<Vec<LineVertex>> {
    use athanor_formats::drawable::{Drawable, DrawableDictionary};
    use athanor_formats::fragment::Fragment;
    use athanor_game::FileKind;
    let (kind, file) = info.asset(fs)?;
    if matches!(kind, FileKind::Ydr | FileKind::Ydd) && info.physics_dictionary == 0 {
        return None;
    }
    let res = fs.resource(file)?;
    let mut out = Vec::new();
    match kind {
        FileKind::Ydr => out = bound_mesh(Bound::new(Drawable::from_ydr(&res).bound()?)),
        FileKind::Ydd => {
            let d = DrawableDictionary::from_ydd(&res).get(info.name)?;
            out = bound_mesh(Bound::new(d.bound()?));
        }
        FileKind::Yft => {
            let f = Fragment::from_yft(&res);
            if let Some(b) = f.drawable().and_then(|d| d.bound()) {
                out.extend(bound_mesh(Bound::new(b)));
            }
            if let Some(b) = f.physics_lod(0).and_then(|l| l.bound()) {
                out.extend(bound_mesh(Bound::new(b)));
            }
        }
        _ => return None,
    }
    (!out.is_empty()).then_some(out)
}

/// The box of the collision a model carries (see [`embedded_mesh`]), in the model's space,
/// whether or not the game loads it: where the model's own shape is, the trunk of a tree rather
/// than the whole of its crown. `None` when the model has none or is not found.
pub fn model_bound_box(
    fs: &athanor_game::GameFs,
    info: &athanor_game::ArchetypeInfo,
) -> Option<([f32; 3], [f32; 3])> {
    use athanor_formats::drawable::{Drawable, DrawableDictionary};
    use athanor_formats::fragment::Fragment;
    use athanor_game::FileKind;
    let (kind, file) = info.asset(fs)?;
    let res = fs.resource(file)?;
    let mut tris = Vec::new();
    match kind {
        FileKind::Ydr => tris = bound_mesh(Bound::new(Drawable::from_ydr(&res).bound()?)),
        FileKind::Ydd => {
            let d = DrawableDictionary::from_ydd(&res).get(info.name)?;
            tris = bound_mesh(Bound::new(d.bound()?));
        }
        FileKind::Yft => {
            let f = Fragment::from_yft(&res);
            if let Some(b) = f.drawable().and_then(|d| d.bound()) {
                tris.extend(bound_mesh(Bound::new(b)));
            }
            if let Some(b) = f.physics_lod(0).and_then(|l| l.bound()) {
                tris.extend(bound_mesh(Bound::new(b)));
            }
        }
        _ => return None,
    }
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for v in &tris {
        for k in 0..3 {
            lo[k] = lo[k].min(v.position[k]);
            hi[k] = hi[k].max(v.position[k]);
        }
    }
    (lo[0] <= hi[0]).then_some((lo, hi))
}

/// The map's static collision found at a placement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapCollision {
    /// The collision files with surfaces counted as the entity's, each with how many, the
    /// most first.
    pub files: Vec<(u32, u32)>,
    /// Whether they were counted where the model's own collision shape is (the model carries
    /// one) rather than anywhere in its whole box, where the ground, walls and neighbours
    /// count too.
    pub by_shape: bool,
    /// Surfaces anywhere in the entity's whole box, when counted by shape.
    pub in_box: u32,
}

impl MapCollision {
    pub fn surfaces(&self) -> u32 {
        self.files.iter().map(|f| f.1).sum()
    }
}

/// A placement's box: world to the entity's own space, and its box there.
#[derive(Debug, Clone, Copy)]
pub struct EntityBox {
    pub to_local: crate::math::Mat4,
    pub min: crate::math::Vec3,
    pub max: crate::math::Vec3,
}

impl EntityBox {
    /// How far outside the box a surface may reach and still count as the entity's.
    const MARGIN: f32 = 0.1;
    /// How far above the box's floor a surface must reach: ground under the model is not its
    /// collision.
    const FLOOR: f32 = 0.25;

    #[inline]
    fn local(&self, p: [f32; 3]) -> Option<f32> {
        let l = self.to_local.transform_point(crate::math::Vec3::from_array(p));
        let m = Self::MARGIN;
        (l.x >= self.min.x - m
            && l.x <= self.max.x + m
            && l.y >= self.min.y - m
            && l.y <= self.max.y + m
            && l.z >= self.min.z - m
            && l.z <= self.max.z + m)
            .then_some(l.z)
    }

    /// Whether a surface with these corners is the entity's: every corner inside the box and
    /// one above its floor.
    #[inline]
    pub fn holds(&self, corners: &[[f32; 3]]) -> bool {
        let mut top = f32::MIN;
        for &c in corners {
            match self.local(c) {
                Some(z) => top = top.max(z),
                None => return false,
            }
        }
        !corners.is_empty() && top > self.min.z + Self::FLOOR
    }

    /// The box in the world, axis aligned, to pick the collision files to read.
    pub fn world_aabb(&self) -> ([f32; 3], [f32; 3]) {
        let to_world = self.to_local.inverse_affine();
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for k in 0..8 {
            let c = crate::math::Vec3::new(
                if k & 1 == 0 { self.min.x } else { self.max.x },
                if k & 2 == 0 { self.min.y } else { self.max.y },
                if k & 4 == 0 { self.min.z } else { self.max.z },
            );
            let w = to_world.transform_point(c).to_array();
            for a in 0..3 {
                lo[a] = lo[a].min(w[a]);
                hi[a] = hi[a].max(w[a]);
            }
        }
        (lo, hi)
    }
}

/// Surfaces of a collision file, moved by `shift`, that lie inside `b`.
pub fn surfaces_inside(res: &Resource<'_>, shift: [f32; 3], b: &EntityBox) -> u32 {
    let mut n = 0u32;
    let mv = |p: [f32; 3]| [p[0] + shift[0], p[1] + shift[1], p[2] + shift[2]];
    Bound::from_ybn(res).for_each_leaf(|leaf, m| match leaf.geometry() {
        Some(g) => {
            let verts: Vec<[f32; 3]> = g.vertices().map(|v| mv(apply(m, v))).collect();
            let at = |i: usize| verts.get(i).copied();
            for p in g.polygons() {
                let hit = match p {
                    Polygon::Triangle { v, .. } => {
                        match (at(v[0] as usize), at(v[1] as usize), at(v[2] as usize)) {
                            (Some(a), Some(c), Some(d)) => b.holds(&[a, c, d]),
                            _ => false,
                        }
                    }
                    Polygon::Box { v } => {
                        let c: Vec<[f32; 3]> =
                            v.iter().filter_map(|&i| at((i as u16 & 0x7FFF) as usize)).collect();
                        c.len() == 4 && b.holds(&c)
                    }
                    Polygon::Sphere { v, .. } => at(v as usize).is_some_and(|c| b.holds(&[c])),
                    Polygon::Capsule { v, .. } | Polygon::Cylinder { v, .. } => {
                        match (at(v[0] as usize), at(v[1] as usize)) {
                            (Some(a), Some(c)) => b.holds(&[a, c]),
                            _ => false,
                        }
                    }
                    Polygon::Unknown => false,
                };
                n += hit as u32;
            }
        }
        None => {
            let blk = leaf.block();
            let (lo, hi) = (blk.vec3(0x30), blk.vec3(0x20));
            let c: Vec<[f32; 3]> = (0..8)
                .map(|k| {
                    mv(apply(
                        m,
                        [
                            if k & 1 == 0 { lo[0] } else { hi[0] },
                            if k & 2 == 0 { lo[1] } else { hi[1] },
                            if k & 4 == 0 { lo[2] } else { hi[2] },
                        ],
                    ))
                })
                .collect();
            n += b.holds(&c) as u32;
        }
    });
    n
}

/// [`surfaces_inside`] for drawn triangles, as an edited collision file is held.
pub fn triangles_inside(tris: &[LineVertex], b: &EntityBox) -> u32 {
    tris.as_chunks::<3>()
        .0
        .iter()
        .filter(|t| b.holds(&[t[0].position, t[1].position, t[2].position]))
        .count() as u32
}

#[cfg(test)]
mod check_tests {
    use super::*;
    use crate::math::{Mat4, Vec3};
    use athanor_formats::map::LodLevel;

    const NAME: u32 = 0x1234_5678;

    fn facts(model: ModelCollision, map: Option<u32>) -> CollisionFacts {
        CollisionFacts { model, map_surfaces: map, by_shape: true, in_box: map.unwrap_or(0) }
    }

    #[test]
    fn embedded_bound_needs_physics_dictionary() {
        // A .ydr with a bound and its physics dictionary set collides.
        assert_eq!(ModelCollision::resolve(None, 2, NAME, Some(true)), ModelCollision::Embedded);
        // The same bound with the dictionary empty is never loaded by the game.
        assert_eq!(ModelCollision::resolve(None, 2, 0, Some(true)), ModelCollision::Unlinked);
        assert_eq!(ModelCollision::resolve(None, 3, 0, Some(true)), ModelCollision::Unlinked);
        // A dictionary set on a model without a bound gives no collision.
        assert_eq!(ModelCollision::resolve(None, 2, NAME, Some(false)), ModelCollision::None);
        // Fragments carry their own physics, whatever the dictionary.
        assert_eq!(ModelCollision::resolve(None, 1, 0, Some(true)), ModelCollision::Fragment);
        assert_eq!(ModelCollision::resolve(None, 2, NAME, None), ModelCollision::Unknown);
        assert_eq!(ModelCollision::resolve(None, 4, 0, None), ModelCollision::Assetless);
        assert_eq!(ModelCollision::resolve(Some(true), 0, 0, None), ModelCollision::Interior(true));
    }

    #[test]
    fn flag_switches_only_embedded_collision() {
        let f = facts(ModelCollision::Embedded, Some(0));
        let on = f.verdict(0, LodLevel::Hd);
        assert_eq!((on.solid, on.own, on.switchable), (Some(true), true, true));
        let off = f.verdict(NO_EMBEDDED_COLLISION, LodLevel::Hd);
        assert_eq!((off.solid, off.own, off.switchable), (Some(false), false, true));
        // Orphan HD placements collide as HD ones do.
        assert_eq!(f.verdict(0, LodLevel::OrphanHd).solid, Some(true));
        let frag = facts(ModelCollision::Fragment, Some(0));
        assert_eq!(frag.verdict(NO_EMBEDDED_COLLISION, LodLevel::Hd).solid, Some(false));
    }

    #[test]
    fn model_without_collision_is_not_reported_solid() {
        // The old switch read "players and vehicles hit this model" from the flag alone.
        let v = facts(ModelCollision::None, Some(0)).verdict(0, LodLevel::Hd);
        assert_eq!((v.solid, v.own, v.switchable), (Some(false), false, false));
        let v = facts(ModelCollision::Unlinked, Some(0)).verdict(0, LodLevel::Hd);
        assert_eq!((v.solid, v.switchable), (Some(false), false));
        assert!(v.reason.contains("physics dictionary"));
    }

    #[test]
    fn map_collision_keeps_entity_solid_with_flag_set() {
        // The old switch read "collision off" from the flag although the map's .ybn holds it.
        let v =
            facts(ModelCollision::Embedded, Some(12)).verdict(NO_EMBEDDED_COLLISION, LodLevel::Hd);
        assert_eq!((v.solid, v.own), (Some(true), false));
        assert!(v.reason.contains("12 surfaces"));
        let v = facts(ModelCollision::None, Some(1)).verdict(0, LodLevel::Hd);
        assert_eq!(v.solid, Some(true));
    }

    #[test]
    fn lod_placements_never_collide_on_their_own() {
        let f = facts(ModelCollision::Embedded, Some(0));
        for lod in [LodLevel::Lod, LodLevel::Slod1, LodLevel::Slod2, LodLevel::Slod3] {
            let v = f.verdict(0, lod);
            assert_eq!((v.solid, v.own, v.switchable), (Some(false), false, false), "{lod:?}");
        }
    }

    #[test]
    fn unknown_when_nothing_was_read() {
        assert_eq!(facts(ModelCollision::Unknown, Some(0)).verdict(0, LodLevel::Hd).solid, None);
        assert_eq!(facts(ModelCollision::None, None).verdict(0, LodLevel::Hd).solid, None);
        // An interior's own file decides it, flags or not.
        let v = facts(ModelCollision::Interior(true), None)
            .verdict(NO_EMBEDDED_COLLISION, LodLevel::Hd);
        assert_eq!((v.solid, v.switchable), (Some(true), false));
        let v = facts(ModelCollision::Interior(false), Some(0)).verdict(0, LodLevel::Hd);
        assert_eq!(v.solid, Some(false));
    }

    fn placed(at: [f32; 3], turn: f32) -> EntityBox {
        let (s, c) = turn.sin_cos();
        let to_world =
            Mat4([[c, -s, 0., at[0]], [s, c, 0., at[1]], [0., 0., 1., at[2]], [0., 0., 0., 1.]]);
        EntityBox {
            to_local: to_world.inverse_affine(),
            min: Vec3::new(-2., -1., 0.),
            max: Vec3::new(2., 1., 3.),
        }
    }

    #[test]
    fn surfaces_inside_the_box_count() {
        let b = placed([100., 200., 10.], 0.);
        // A wall of the model.
        assert!(b.holds(&[[99., 200., 10.5], [101., 200., 10.5], [101., 200., 12.]]));
        // Ground under it: inside the footprint but on the floor.
        assert!(!b.holds(&[[99., 199.5, 10.], [101., 199.5, 10.], [100., 200.5, 10.1]]));
        // A large ground triangle reaching out of the box.
        assert!(!b.holds(&[[80., 180., 10.], [120., 180., 10.], [100., 230., 11.]]));
        // Collision of something beside it.
        assert!(!b.holds(&[[104., 200., 11.], [105., 200., 11.], [105., 201., 12.]]));
    }

    #[test]
    fn box_follows_the_placement_turn() {
        // Turned a quarter: the box's long side runs along y.
        let b = placed([0., 0., 0.], std::f32::consts::FRAC_PI_2);
        assert!(b.holds(&[[0., 1.8, 1.], [0., -1.8, 1.], [0.5, 0., 2.]]));
        assert!(!b.holds(&[[1.8, 0., 1.], [-1.8, 0., 1.], [0., 0.5, 2.]]));
        let (lo, hi) = b.world_aabb();
        assert!((lo[0] + 1.).abs() < 1e-4 && (hi[1] - 2.).abs() < 1e-4, "{lo:?} {hi:?}");
    }
}
