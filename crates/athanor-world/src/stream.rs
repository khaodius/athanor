//! Which map files are loaded, which entities are drawn, and the jobs that load them.
//!
//! Map files load when the camera is inside their streaming extents. Each frame the loaded
//! entities are tested against the camera: an entity draws when it is nearer than its LOD
//! distance and, if it has children, farther than the distance at which they take over. Entities
//! outside the view frustum are dropped by their bounding spheres.

use std::sync::mpsc::{Receiver, Sender, channel};

use crate::assets::{Assets, EntityInst, ModelData, YmapData};
use crate::camera::Camera;
use crate::math::{Frustum, Mat4, Vec3};
use athanor_formats::map::EntityFields;
use athanor_game::HashMap;

/// A file's size and write time, standing for its contents: a saved project file is read
/// again, and nothing is read for an unchanged one, however many the project holds. 0 when the
/// file is missing.
pub fn file_stamp(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| {
        let t = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as u64);
        t ^ m.len().rotate_left(40)
    })
}

/// The key an interior instance's collision is kept under: its archetype mixed with where it
/// stands, so two placements of one interior are two meshes; the top bit set keeps it apart
/// from file names in practice.
fn interior_collision_key(archetype: u32, at: [f32; 3]) -> u32 {
    let mut h = archetype as u64 ^ 0x9E37_79B9_7F4A_7C15;
    for v in at {
        h = (h ^ ((v * 4.).round() as i64 as u64)).wrapping_mul(0x100_0000_01B3);
    }
    ((h >> 32) as u32 ^ h as u32) | 0x8000_0000
}

/// What decides which map files are switched on: the filter's scripted, as-server, hour and
/// weather choices, and [`Streamer::maps_version`].
type OffKey = (bool, bool, Option<u32>, Option<u32>, u32);

/// An interior's collision file as one instance places it.
#[derive(Clone, Copy)]
struct InteriorPlace {
    name: u32,
    key: u32,
    transform: Mat4,
    min: [f32; 3],
    max: [f32; 3],
}

/// The boxes of a project's collision files, the last of a name winning, as the game's cache
/// would list them; interiors' collision (in the interior's own space) is left out, as the
/// cache leaves it out.
fn project_bounds(
    a: &Assets,
    files: &[athanor_game::FileRef],
) -> Vec<athanor_formats::cachedat::BoundsItem> {
    use rayon::prelude::*;
    let interiors: athanor_game::HashSet<u32> = a
        .world
        .archetypes
        .values()
        .filter(|t| t.kind == athanor_formats::map::ArchetypeKind::Mlo)
        .map(|t| t.name)
        .collect();
    let found: Vec<athanor_formats::cachedat::BoundsItem> = files
        .par_iter()
        .filter_map(|&f| {
            let n = a.fs.name(f);
            let stem = n.rsplit_once('.').map_or(&*n, |(s, _)| s);
            let name = athanor_crypto::hash::joaat_lower(stem.as_bytes());
            if interiors.contains(&name) {
                return None;
            }
            let res = a.fs.resource(f)?;
            let bb = athanor_formats::bounds::Bound::from_ybn(&res).aabb();
            (bb.min[0] <= bb.max[0]).then_some(athanor_formats::cachedat::BoundsItem {
                name,
                min: bb.min,
                max: bb.max,
                layer: 0,
            })
        })
        .collect();
    let mut seen = athanor_game::HashSet::default();
    let mut out: Vec<_> = found.into_iter().rev().filter(|b| seen.insert(b.name)).collect();
    out.reverse();
    out
}

/// Leaves out the files a FiveM resource carries outside its `stream` folder, such as the
/// backups and `_original` copies many packs ship next to their edits: FiveM streams only what
/// is under the resource's own `stream` folder, plus the files its manifest names in a
/// `data_file` line, and drawn here the copies replaced the edited files or drew over them.
/// Every kind counts, models, texture dictionaries and `.ytyp` files as well as map files. A
/// file in no resource (no `fxmanifest.lua` or `__resource.lua` above it) is kept, as
/// CodeWalker keeps any project file.
fn streamed_only(paths: Vec<std::path::PathBuf>) -> Vec<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    // A folder's resource root, and that resource's data_file paths (lowercase, `/`).
    let mut root_of: HashMap<PathBuf, Option<PathBuf>> = HashMap::default();
    let mut data_files: HashMap<PathBuf, Vec<String>> = HashMap::default();
    let mut find_root = |dir: &Path| -> Option<PathBuf> {
        if let Some(r) = root_of.get(dir) {
            return r.clone();
        }
        let r = dir
            .ancestors()
            .find(|a| a.join("fxmanifest.lua").is_file() || a.join("__resource.lua").is_file())
            .map(Path::to_path_buf);
        root_of.insert(dir.to_path_buf(), r.clone());
        r
    };
    let before = paths.len();
    let mut left: HashMap<String, usize> = HashMap::default();
    let out: Vec<PathBuf> = paths
        .into_iter()
        .filter(|p| {
            let Some(root) = p.parent().and_then(&mut find_root) else { return true };
            let Ok(rel) = p.strip_prefix(&root) else { return true };
            // The resource's own `stream` folder, at any depth under it.
            let mut parts = rel.components();
            if parts.next().is_some_and(|c| c.as_os_str().eq_ignore_ascii_case("stream"))
                && parts.next().is_some()
            {
                return true;
            }
            let listed =
                data_files.entry(root.clone()).or_insert_with(|| manifest_data_files(&root));
            let rel = rel.to_string_lossy().replace('\\', "/").to_lowercase();
            if listed.iter().any(|pat| glob_match(pat, &rel)) {
                return true;
            }
            let ext =
                p.extension().map_or_else(String::new, |e| e.to_string_lossy().to_lowercase());
            *left.entry(ext).or_default() += 1;
            false
        })
        .collect();
    if out.len() < before {
        let mut kinds: Vec<_> = left.into_iter().collect();
        kinds.sort_unstable();
        let kinds: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} .{k}")).collect();
        log::info!(
            target: "athanor::fivem",
            "{} project files outside their resource's stream folder and not named by its manifest left out (FiveM never loads them): {}",
            before - out.len(),
            kinds.join(", ")
        );
    }
    out
}

/// The paths a resource's manifest names in `data_file` lines, lowercase with `/`, relative to
/// the resource.
fn manifest_data_files(root: &std::path::Path) -> Vec<String> {
    let text = ["fxmanifest.lua", "__resource.lua"]
        .iter()
        .find_map(|m| std::fs::read(root.join(m)).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    data_file_paths(&text)
}

/// The paths of a manifest's `data_file` entries, in any of the forms Lua allows:
/// `data_file 'TYPE' 'path'`, `data_file('TYPE')('path')`, and a table of paths,
/// `data_file 'TYPE' { 'a', 'b' }`, over lines too. Comments, `--` and `--[[ ]]`, are skipped.
fn data_file_paths(text: &str) -> Vec<String> {
    #[derive(PartialEq)]
    enum Tok<'a> {
        Word(&'a str),
        Str(&'a str),
        Open,
        Close,
    }
    let b = text.as_bytes();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if b[i..].starts_with(b"--") {
            // A block comment, `--[[` or `--[==[`, runs to its matching close; a line one to
            // the line's end.
            let rest = &text[i + 2..];
            let level = rest.strip_prefix('[').and_then(|r| {
                let eq = r.bytes().take_while(|&c| c == b'=').count();
                (r.as_bytes().get(eq) == Some(&b'[')).then_some(eq)
            });
            i = match level {
                Some(eq) => {
                    let close = format!("]{}]", "=".repeat(eq));
                    rest.find(&close).map_or(b.len(), |p| i + 2 + p + close.len())
                }
                None => text[i..].find('\n').map_or(b.len(), |p| i + p),
            };
        } else if c == b'\'' || c == b'"' {
            let end = text[i + 1..].find(c as char).map_or(b.len(), |p| i + 1 + p);
            toks.push(Tok::Str(&text[i + 1..end.min(b.len())]));
            i = end + 1;
        } else if c == b'[' && matches!(b.get(i + 1), Some(b'[' | b'=')) {
            let eq = b[i + 1..].iter().take_while(|&&c| c == b'=').count();
            let close = format!("]{}]", "=".repeat(eq));
            let start = i + 2 + eq;
            let end = text.get(start..).and_then(|r| r.find(&close)).map_or(b.len(), |p| start + p);
            toks.push(Tok::Str(&text[start.min(b.len())..end]));
            i = end + close.len();
        } else if c == b'{' {
            toks.push(Tok::Open);
            i += 1;
        } else if c == b'}' {
            toks.push(Tok::Close);
            i += 1;
        } else if c.is_ascii_alphanumeric() || c == b'_' {
            let end = b[i..].iter().position(|c| !(c.is_ascii_alphanumeric() || *c == b'_'));
            let end = end.map_or(b.len(), |p| i + p);
            toks.push(Tok::Word(&text[i..end]));
            i = end;
        } else {
            i += 1;
        }
    }
    let clean = |p: &str| p.trim().trim_start_matches("./").replace('\\', "/").to_lowercase();
    let mut out = Vec::new();
    let mut k = 0;
    while k < toks.len() {
        if toks[k] != Tok::Word("data_file") {
            k += 1;
            continue;
        }
        k += 1;
        // The type, then a path or a table of paths.
        if matches!(toks.get(k), Some(Tok::Str(_))) {
            k += 1;
        }
        match toks.get(k) {
            Some(Tok::Str(p)) => {
                out.push(clean(p));
                k += 1;
            }
            Some(Tok::Open) => {
                k += 1;
                while let Some(t) = toks.get(k) {
                    k += 1;
                    match t {
                        Tok::Str(p) => out.push(clean(p)),
                        Tok::Close => break,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out.retain(|p| !p.is_empty());
    out
}

/// `*` matches any run of characters, `?` one.
fn glob_match(pat: &str, s: &str) -> bool {
    let (p, t) = (pat.as_bytes(), s.as_bytes());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, usize::MAX, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = pi;
            mark = ti;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Puts project files in FiveM's start order, so that where several resources stream a file of
/// the same name the one FiveM starts last wins here too, as later files win in
/// [`Streamer::set_project_files`]. A category folder such as `[MLO]` lists its resources in
/// name order, case folded to upper case as NTFS orders names (so `_core` comes after `zoo`),
/// and the server scans breadth first: a category's own resources before those of the
/// categories inside it. Files in no resource come last, as the user's own. Logs each name
/// more than one resource streams, with the winner, so a server's overrides can be followed.
/// The order a server really starts resources in follows its `ensure` lines; this is the order
/// a whole category starts in, the best guess without the server's config.
pub fn fivem_order(paths: Vec<std::path::PathBuf>) -> Vec<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    let mut roots: HashMap<PathBuf, Option<PathBuf>> = HashMap::default();
    let mut root_of = |dir: &Path| -> Option<PathBuf> {
        for a in dir.ancestors() {
            if let Some(r) = roots.get(a) {
                return r.clone();
            }
            if a.join("fxmanifest.lua").is_file() || a.join("__resource.lua").is_file() {
                let r = Some(a.to_path_buf());
                roots.insert(a.to_path_buf(), r.clone());
                return r;
            }
        }
        roots.insert(dir.to_path_buf(), None);
        None
    };
    let upper = |p: &Path| -> Vec<String> {
        p.components().map(|c| c.as_os_str().to_string_lossy().to_uppercase()).collect()
    };
    type Key = (u8, usize, Vec<String>, Vec<String>, Option<PathBuf>, PathBuf);
    let mut keyed: Vec<Key> = paths
        .into_iter()
        .map(|p| {
            let root = p.parent().and_then(&mut root_of);
            let rk = root.as_deref().map(upper).unwrap_or_default();
            (root.is_none() as u8, rk.len(), rk, upper(&p), root, p)
        })
        .collect();
    keyed.sort_unstable_by(|a, b| (a.0, a.1, &a.2, &a.3).cmp(&(b.0, b.1, &b.2, &b.3)));
    // Names streamed by more than one resource, in start order.
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::default();
    for (i, k) in keyed.iter().enumerate() {
        if let Some(n) = k.5.file_name() {
            by_name.entry(n.to_string_lossy().to_lowercase()).or_default().push(i);
        }
    }
    let res_name = |r: &Option<PathBuf>| -> String {
        r.as_deref()
            .and_then(Path::file_name)
            .map_or_else(|| "(no resource)".into(), |n| n.to_string_lossy().into_owned())
    };
    let mut clashes: Vec<(&String, &Vec<usize>)> = by_name
        .iter()
        .filter(|(_, v)| v.len() > 1 && v.iter().any(|&i| keyed[i].4 != keyed[v[0]].4))
        .collect();
    clashes.sort_unstable_by_key(|(n, _)| n.as_str());
    if !clashes.is_empty() {
        log::info!(
            target: "athanor::fivem",
            "{} file names are streamed by more than one resource; the resource started last wins (start order guessed from the folders: a server's ensure lines decide)",
            clashes.len()
        );
    }
    for (n, v) in clashes.iter().take(2000) {
        let winner = res_name(&keyed[*v.last().unwrap()].4);
        let losers: Vec<String> = v[..v.len() - 1].iter().map(|&i| res_name(&keyed[i].4)).collect();
        log::info!(target: "athanor::fivem", "override {n}: {winner} over {}", losers.join(", "));
    }
    keyed.into_iter().map(|k| k.5).collect()
}

/// A finished background load.
#[allow(clippy::large_enum_variant)]
pub enum Loaded {
    Ymap(usize, Option<YmapData>),
    /// An interior archetype's contents.
    Mlo(u32, Option<crate::assets::MloData>),
    Water(crate::water::Water),
    Paths(u16, Option<athanor_formats::nodes::NodeDictionary>),
    BoundsIndex(Vec<athanor_formats::cachedat::BoundsItem>),
    /// The boxes of a project's exterior collision files, for the project files set `.0`.
    ProjectBounds(u32, Vec<athanor_formats::cachedat::BoundsItem>),
    /// Whether scripts leave each of the game's map files off, by its index, for the project
    /// files set `.0`; `None` without a FiveM resource.
    Scripts(u32, Option<Vec<bool>>),
    Trains(Vec<crate::trains::TrainTrack>),
    PopZones(Vec<crate::popzones::PopZoneBox>),
    Heightmaps(Vec<athanor_formats::heightmap::Heightmap>),
    Watermap(Vec<athanor_formats::watermap::WaterItem>),
    Scenarios(Vec<crate::scenarios::ScenarioRegion>, crate::scenarios::ScenarioTypes),
    Audio(Vec<(String, Vec<crate::audio::AudioPlacement>)>),
    /// The extensions of one `.ytyp`'s archetypes.
    ArchetypeExtensions(Vec<(u32, Vec<athanor_formats::map::ExtensionDef>)>),
    /// A collision file's triangles, by file name hash.
    Collision(u32, Option<Vec<crate::gizmo::LineVertex>>),
    /// A nav mesh cell by area id (x + y*100), and its polygons as coloured triangles. The
    /// streamer keeps the mesh and passes the triangles on.
    NavMesh(
        u32,
        Option<std::sync::Arc<athanor_formats::navmesh::NavMesh>>,
        Vec<crate::gizmo::LineVertex>,
    ),
    Model(u32, Option<std::sync::Arc<ModelData>>),
    Txd(u32, crate::ramcache::Txd),
    /// A dictionary whose file is there but could not be read.
    TxdFailed(u32),
}

/// An entity of a loaded map file: the map's index in [`athanor_game::WorldIndex::ymaps`] and the
/// entity's index in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntityRef {
    pub ymap: u32,
    pub index: u32,
}

/// Seconds a loaded map file stays after the camera leaves its extents: CodeWalker's file cache
/// time (CacheTime, 10 s).
const YMAP_CACHE_SECS: f32 = 10.;

/// Metres from the camera within which models' embedded collision is drawn: one mesh per
/// placement, so it is kept to the props around the camera.
const EMBEDDED_COLLISION_RANGE: f32 = 150.;

/// The most out-of-view entities kept for loading ahead.
const PREFETCH_MAX: usize = 4096;
/// How near a room's bounds (metres) the camera counts as in it, and how much a portal's
/// bounds are padded for the view test: a camera in a doorway sees both sides.
const ROOM_PAD: f32 = 0.5;
/// Entities under this many pixels across are left out, and an interior's seen from outside
/// it under the second: a map view holds thousands, each costing its draws for a speck.
const TINY: f32 = 1.5;
const TINY_INSIDE: f32 = 3.;
/// Rooms this near (metres) are loaded before a portal shows them.
const ROOM_AHEAD: f32 = 60.;

/// The top bit of [`EntityRef::index`] marks an entity inside an interior instance.
const INTERIOR: u32 = 1 << 31;

impl EntityRef {
    /// An entity inside the interior instance `instance` of map file `ymap`: the interior's
    /// `child`th entity, counting its own entities and then every entity set's, as CodeWalker
    /// selects them. `None` past the 65536 instances and 32768 entities a reference holds.
    pub fn interior(ymap: u32, instance: u32, child: u32) -> Option<Self> {
        (instance < 1 << 16 && child < 1 << 15)
            .then_some(Self { ymap, index: INTERIOR | (child << 16) | instance })
    }

    /// For an entity inside an interior: the instance's index in its map file, and the
    /// entity's index in the interior.
    pub fn interior_parts(self) -> Option<(u32, u32)> {
        (self.index & INTERIOR != 0).then_some((self.index & 0xFFFF, (self.index >> 16) & 0x7FFF))
    }

    /// The interior instance an interior entity is in; the entity itself otherwise.
    pub fn instance(self) -> Self {
        match self.interior_parts() {
            Some((i, _)) => Self { ymap: self.ymap, index: i },
            None => self,
        }
    }
}

/// One entity to draw this frame.
#[derive(Debug, Clone, Copy)]
pub struct DrawItem {
    pub archetype: u32,
    pub transform: Mat4,
    pub distance: f32,
    /// Bounding sphere radius in the world.
    pub radius: f32,
    pub entity: EntityRef,
    /// The LOD parent to draw instead while this one's model loads, as CodeWalker waits for
    /// children to load.
    pub parent: Option<EntityRef>,
    /// The tint palette row.
    pub tint: u8,
    /// Which of the frame's drawable lights reach the bounds, one bit each; the renderer fills
    /// it in.
    pub lights: [u32; 4],
    /// Inside an interior: lit by the interior's artificial ambient light, and by the sun only
    /// where its shadows let it through the walls.
    pub interior: bool,
    /// Drawn into the shadow map. Not for an interior's room contents while the camera is
    /// outside every room: walled in, their shadows fall where nothing outside sees them, and
    /// a FiveM folder's hundreds of interiors filled the shadow cascades with their props.
    pub casts_shadow: bool,
}

impl DrawItem {
    /// Distance from the camera to the bounding sphere's surface, 0 inside it: what the game
    /// compares with an archetype's HD texture distance.
    pub fn near_distance(&self) -> f32 {
        (self.distance - self.radius).max(0.)
    }
}

/// Distance along a ray (in the ray's own units) to an axis-aligned box, if it hits.
pub fn ray_box(o: Vec3, d: Vec3, min: Vec3, max: Vec3) -> Option<f32> {
    let (mut t0, mut t1) = (0f32, f32::MAX);
    for (o, d, lo, hi) in
        [(o.x, d.x, min.x, max.x), (o.y, d.y, min.y, max.y), (o.z, d.z, min.z, max.z)]
    {
        if d.abs() < 1e-12 {
            if o < lo || o > hi {
                return None;
            }
            continue;
        }
        let (a, b) = ((lo - o) / d, (hi - o) / d);
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        t0 = t0.max(a);
        t1 = t1.min(b);
        if t0 > t1 {
            return None;
        }
    }
    Some(t0)
}

#[derive(Debug, Default, Clone, Copy)]
pub struct StreamStats {
    pub ymaps_loaded: usize,
    pub ymaps_pending: usize,
    pub entities_considered: usize,
    /// Interior instances reached by the LOD walk, those whose contents have loaded, and the
    /// interior entities drawn.
    pub interiors: usize,
    pub interiors_loaded: usize,
    pub interior_entities: usize,
    pub entities_drawn: usize,
    pub jobs_in_flight: usize,
    /// Entities left out behind the map's occluders, and the occluder triangles drawn.
    pub occluded: usize,
    pub occluder_tris: usize,
    /// Interior entities left out past their own LOD distance.
    pub interior_far: usize,
    /// Interior entities left out as in rooms not seen through any portal.
    pub unseen_rooms: usize,
    /// Entities left out as too small on screen to see.
    pub tiny: usize,
}

#[allow(clippy::large_enum_variant)]
enum Slot {
    Pending,
    Ready(YmapData, u64),
    Missing,
}

/// What the streamer draws, as CodeWalker's view options choose it.
#[derive(Debug, Clone, PartialEq)]
pub struct Filter {
    pub entities: bool,
    /// Map files only scripts load (map data flag 1).
    pub scripted: bool,
    /// With a FiveM resource open, leave out the game's scripted map files that no script of
    /// the resources requests.
    pub as_server: bool,
    pub proxies: bool,
    /// Time archetypes: shown at their hours, always, or never.
    pub timed: bool,
    pub timed_always: bool,
    pub hour: f32,
    /// The coarsest level drawn, as a LOD code (0 HD .. 4 SLOD3, 6 SLOD4); `None` draws the
    /// usual hierarchy down to orphan HD.
    pub max_lod: Option<i32>,
    pub interiors: bool,
    /// The prologue's North Yankton and the heist island's Cayo Perico.
    pub north_yankton: bool,
    pub cayo_perico: bool,
    /// Hide the map files the manifests switch on at other hours, or in other weathers (by
    /// name hash), as CodeWalker's ymap time and weather filters do.
    pub ymap_hour: Option<u32>,
    pub ymap_weather: Option<u32>,
    /// Ymap view: only these map files (by name hash), wherever the camera is.
    pub only: Option<std::sync::Arc<[u32]>>,
    /// Ymap view: walk the LOD tree by distance (CodeWalker's dynamic LOD); else draw the root
    /// entities, or with `children` the leaves.
    pub dynamic_lod: bool,
    pub children: bool,
    /// Model view: only this archetype, at the origin.
    pub model: Option<u32>,
}

/// Which island a map file belongs to, by its name: 1 North Yankton (`prologue*`, `plg_*`),
/// 2 Cayo Perico (`h4_*`, `mph4_*`, and its lamps seen from afar, `island_distantlights` and
/// `island_lodlights`), 0 neither.
fn island_of(name: &str) -> u8 {
    let n = name.to_ascii_lowercase();
    if n.starts_with("prologue") || n.starts_with("plg_") || n.starts_with("prol_") {
        1
    } else if n.starts_with("h4_") || n.starts_with("mph4_") || n.starts_with("island_") {
        2
    } else {
        0
    }
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            entities: true,
            scripted: true,
            as_server: true,
            proxies: false,
            timed: true,
            timed_always: false,
            hour: 12.,
            max_lod: None,
            interiors: true,
            north_yankton: true,
            cayo_perico: true,
            ymap_hour: None,
            ymap_weather: None,
            only: None,
            dynamic_lod: true,
            children: false,
            model: None,
        }
    }
}

impl Filter {
    fn shows(&self, e: &EntityInst) -> bool {
        if e.proxy && !self.proxies {
            return false;
        }
        if let Some(t) = e.timed {
            if !self.timed {
                return false;
            }
            let h = (self.hour as i32).rem_euclid(24);
            if !self.timed_always && t & (1 << h) == 0 {
                return false;
            }
        }
        true
    }
}

pub(crate) fn lod_code(l: crate::LodLevel) -> i32 {
    use crate::LodLevel::*;
    match l {
        Hd => 0,
        Lod => 1,
        Slod1 => 2,
        Slod2 => 3,
        Slod3 => 4,
        OrphanHd => 5,
        Slod4 => 6,
        Unknown(c) => c,
    }
}

/// The path node cell holding a point: 32 × 32 cells of 512 m from (-8192, -8192).
pub fn path_area(x: f32, y: f32) -> Option<u16> {
    let cx = ((x + 8192.) / 512.).floor();
    let cy = ((y + 8192.) / 512.).floor();
    ((0. ..32.).contains(&cx) && (0. ..32.).contains(&cy)).then(|| (cy as u16) * 32 + cx as u16)
}

pub struct Streamer {
    pub filter: Filter,
    /// Leave out what the map files' occluders hide, as the game does.
    pub occlusion: bool,
    /// The view's width over its height, for the occlusion buffer.
    pub aspect: f32,
    /// Metres the camera may move between gathering a frame and drawing it: bounds tested
    /// against occluders grow by this.
    pub occlusion_margin: f32,
    /// The view's height in pixels, which tells what is too small to see; 0 draws everything.
    pub view_height: f32,
    /// Archetypes of the entities occlusion left out this frame: their models are kept, so
    /// stepping out from behind an occluder does not load them again.
    pub occluded: Vec<u32>,
    /// The camera stood in an interior room last frame: occluders, placed for the outside,
    /// are not used.
    in_room: bool,
    /// Load the water quads (once) and the path nodes around the camera.
    pub want_water: bool,
    pub want_paths: bool,
    /// How many cells around the camera's path nodes are loaded for.
    pub paths_reach: i32,
    pub water: Option<std::sync::Arc<crate::water::Water>>,
    /// Counts edits to `water`, so what is drawn from it is made again.
    pub water_version: u32,
    water_requested: bool,
    /// Path node cells by area: `None` once one has no file.
    pub paths: HashMap<u16, Option<std::sync::Arc<athanor_formats::nodes::NodeDictionary>>>,
    /// Load the train tracks (once).
    pub want_trains: bool,
    /// Load the population zones (once).
    pub want_popzones: bool,
    pub popzones: Option<std::sync::Arc<Vec<crate::popzones::PopZoneBox>>>,
    popzones_requested: bool,
    /// Load the heightmaps and the watermap (once each).
    pub want_heightmaps: bool,
    pub heightmaps: Option<std::sync::Arc<Vec<athanor_formats::heightmap::Heightmap>>>,
    heightmaps_requested: bool,
    pub want_watermap: bool,
    pub watermap: Option<std::sync::Arc<Vec<athanor_formats::watermap::WaterItem>>>,
    watermap_requested: bool,
    pub trains: Option<std::sync::Arc<Vec<crate::trains::TrainTrack>>>,
    trains_requested: bool,
    /// Load the scenario regions (once).
    pub want_scenarios: bool,
    pub scenarios: Option<std::sync::Arc<Vec<crate::scenarios::ScenarioRegion>>>,
    /// Scenario types and model sets, loaded with the regions.
    pub scenario_types: Option<std::sync::Arc<crate::scenarios::ScenarioTypes>>,
    scenarios_requested: bool,
    /// Load the audio placements (once).
    pub want_audio: bool,
    /// Each game-data file's name and placements.
    pub audio: Option<std::sync::Arc<Vec<(String, Vec<crate::audio::AudioPlacement>)>>>,
    audio_requested: bool,
    /// Archetype extensions read so far, for archetypes that have any.
    pub archetype_extensions: HashMap<u32, Vec<athanor_formats::map::ExtensionDef>>,
    ytyps_requested: athanor_game::HashSet<athanor_game::FileRef>,
    /// Load the collision files within `collision_range` metres, on the layers chosen.
    pub want_collision: bool,
    pub collision_range: f32,
    pub collision_layers: [bool; 4],
    /// Read the collision files' boxes without waiting for loading to calm.
    pub want_bounds: bool,
    /// Every exterior collision file's box, once read from the game's cache.
    pub bounds: Option<std::sync::Arc<Vec<athanor_formats::cachedat::BoundsItem>>>,
    bounds_requested: bool,
    /// The game's collision boxes, before the project's own files and the editor's moves.
    base_bounds: Option<std::sync::Arc<Vec<athanor_formats::cachedat::BoundsItem>>>,
    /// The project's exterior collision files' boxes, as on disk, and the set they are for.
    project_bounds: Vec<athanor_formats::cachedat::BoundsItem>,
    project_bounds_gen: u32,
    /// Collision files moved in the editor, by name: how far from the file the game or the
    /// project holds.
    collision_offsets: HashMap<u32, Vec3>,
    /// What saving already wrote into project files saved over, by path.
    collision_written: HashMap<std::path::PathBuf, Vec3>,
    /// Collision files whose drawn and ray meshes no longer match their placement; the
    /// renderer takes these each frame.
    pub collision_moved: Vec<u32>,
    /// Collision files being edited, by name: drawn, hit and saved from here.
    collision_models: HashMap<u32, std::sync::Arc<athanor_formats::ybn::Ybn>>,
    /// Collision files read for a look at their parts, a few at a time.
    collision_peek: HashMap<u32, std::sync::Arc<athanor_formats::ybn::Ybn>>,
    /// Collision files that could not be read whole for picking: not tried again each frame.
    collision_unreadable: athanor_game::HashSet<u32>,
    /// The collision file the selection is in: kept when the files read for a look are let go.
    pub collision_keep: Option<u32>,
    /// Interiors' collision files as placed in the world, in the order first seen: the
    /// interior's name (its `.ybn` has the same), the placement's mesh key, the instance's
    /// transform and a box around it. The file is in the interior's own space; picked and
    /// edited through the first instance in range.
    interior_places: Vec<InteriorPlace>,
    /// The game's scripted map files that no script of the project's resources requests, by
    /// index; `None` while unknown or with no resource open, when all of them draw.
    unscripted: Option<Vec<bool>>,
    /// Collision files whose map files are all switched off, and what they were found for.
    collision_off: athanor_game::HashSet<u32>,
    collision_off_key: Option<OffKey>,
    /// Counts changes to `unscripted` and the project's files.
    maps_version: u32,
    collision_requested: athanor_game::HashSet<u32>,
    /// The collision files in range this frame, by name hash.
    pub collision_wanted: Vec<u32>,
    /// Drawn models' triangles, for picking.
    pub(crate) pick_meshes: crate::pick::PickMeshes,
    /// Models' embedded collision in their own space, by archetype, read once each for the
    /// placements drawn from them; `None` for models without any.
    embedded_collision: std::sync::Arc<
        std::sync::Mutex<HashMap<u32, Option<std::sync::Arc<Vec<crate::gizmo::LineVertex>>>>>,
    >,
    /// Load the nav mesh cells within `navmesh_range` cells of the camera's.
    pub want_navmeshes: bool,
    pub navmesh_range: i32,
    /// Nav mesh cells by area id, once asked for: `None` while loading or when there is none.
    pub navmeshes: HashMap<u32, Option<std::sync::Arc<athanor_formats::navmesh::NavMesh>>>,
    /// Edited and generated nav mesh cells, used instead of the files when a cell loads again.
    nav_overrides: HashMap<u32, std::sync::Arc<athanor_formats::navmesh::NavMesh>>,
    /// Results made here rather than by a loader, handed out with the next poll.
    injected: Vec<Loaded>,
    /// The nav mesh cells in range this frame.
    pub navmesh_wanted: Vec<u32>,
    pub assets: Assets,
    ymaps: HashMap<u32, Slot>,
    /// Each map file's parent file, by index; `u32::MAX` for none.
    parent_of: Vec<u32>,
    /// Each map file's island, from [`island_of`].
    island: Vec<u8>,
    /// Children in other map files, by parent entity; and which parent file each child file's
    /// entities are linked into.
    cross: HashMap<EntityRef, Vec<EntityRef>>,
    attached: HashMap<u32, u32>,
    /// Interior archetypes' contents: `None` while loading or when there are none.
    mlos: HashMap<u32, Option<std::sync::Arc<crate::assets::MloData>>>,
    /// Interiors the editor changed, kept over the project's files being read again.
    mlo_overrides: HashMap<u32, std::sync::Arc<crate::assets::MloData>>,
    /// Map files kept loaded wherever the camera goes: edited ones and a project's.
    pinned: athanor_game::HashSet<u32>,
    /// Pinned map files drawn wherever the camera goes: edited and new ones. A project's other
    /// map files draw only while the camera is within their reach, as the game streams them.
    always: athanor_game::HashSet<u32>,
    /// A project's unedited map files' reach, from their own entities: the box of entity
    /// origins (x, y) and the farthest any of them draws, before the LOD scale.
    reach: HashMap<u32, Reach>,
    /// The game's map files by file name hash, which the game streams them by and a project's
    /// files replace them by, made on first use.
    by_file_name: Option<HashMap<u32, u32>>,
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
    in_flight: usize,
    frame: u64,
    /// When the last update ran, and the seconds between updates, smoothed: what turns
    /// [`YMAP_CACHE_SECS`] into frames at any frame rate.
    last_update: Option<std::time::Instant>,
    frame_secs: f32,
    pub stats: StreamStats,
    /// The timecycle modifier of the interior room the camera is in, 0 outside every room.
    pub camera_timecycle: u32,
    /// Metres around the camera within which map extents count as containing it.
    pub margin: f32,
    /// Multiplies every LOD distance.
    pub lod_scale: f32,
    pub max_jobs: usize,
    /// Collect [`prefetch`](Self::prefetch) during the update.
    pub want_prefetch: bool,
    /// Entities the LOD walk picked that the view leaves out, nearest first: their distance to
    /// the camera and archetype, for loading ahead of a turn.
    pub prefetch: Vec<(f32, u32)>,
    next_virtual: u32,
    /// The game's own index, before a project's loose `.ytyp` files were added over it.
    base_world: Option<std::sync::Arc<athanor_game::WorldIndex>>,
    /// A project's loose map files: the id each is drawn under, and a stamp of its contents.
    project: HashMap<std::path::PathBuf, (u32, u64)>,
}

/// Whether an entity is drawn as an interior: placed as an interior instance and its
/// archetype an interior (MLO) one, or not known yet. Packs place plain props as interior
/// instances now and then; CodeWalker and the game draw those as the plain models they are.
fn is_interior(world: &athanor_game::WorldIndex, e: &EntityInst) -> bool {
    e.is_mlo
        && world
            .archetype(e.archetype)
            .is_none_or(|a| a.kind == athanor_formats::map::ArchetypeKind::Mlo)
}

impl Streamer {
    pub fn new(assets: Assets) -> Self {
        let (tx, rx) = channel();
        let w = &assets.world;
        let parent_of = w
            .ymaps
            .iter()
            .map(|y| {
                if y.parent == 0 {
                    u32::MAX
                } else {
                    w.ymap_by_name.get(&y.parent).copied().unwrap_or(u32::MAX)
                }
            })
            .collect();
        let island = w.ymaps.iter().map(|y| island_of(&assets.fs.name(y.file))).collect();
        Self {
            parent_of,
            island,
            cross: HashMap::default(),
            attached: HashMap::default(),
            mlos: HashMap::default(),
            mlo_overrides: HashMap::default(),
            filter: Filter::default(),
            want_water: false,
            want_paths: false,
            paths_reach: 1,
            water: None,
            water_requested: false,
            water_version: 0,
            paths: HashMap::default(),
            want_trains: false,
            want_popzones: false,
            popzones: None,
            popzones_requested: false,
            want_heightmaps: false,
            heightmaps: None,
            heightmaps_requested: false,
            want_watermap: false,
            watermap: None,
            watermap_requested: false,
            trains: None,
            trains_requested: false,
            want_scenarios: false,
            scenarios: None,
            scenario_types: None,
            scenarios_requested: false,
            want_audio: false,
            audio: None,
            audio_requested: false,
            archetype_extensions: HashMap::default(),
            ytyps_requested: Default::default(),
            want_collision: false,
            want_bounds: false,
            collision_range: 300.,
            collision_layers: [true; 4],
            bounds: None,
            bounds_requested: false,
            base_bounds: None,
            project_bounds: Vec::new(),
            project_bounds_gen: 0,
            collision_offsets: HashMap::default(),
            collision_written: HashMap::default(),
            collision_moved: Vec::new(),
            collision_models: HashMap::default(),
            collision_peek: HashMap::default(),
            collision_unreadable: Default::default(),
            collision_keep: None,
            interior_places: Vec::new(),
            unscripted: None,
            collision_off: Default::default(),
            collision_off_key: None,
            maps_version: 0,
            collision_requested: Default::default(),
            collision_wanted: Vec::new(),
            pick_meshes: Default::default(),
            embedded_collision: Default::default(),
            want_navmeshes: false,
            navmesh_range: 6,
            navmeshes: HashMap::default(),
            nav_overrides: HashMap::default(),
            injected: Vec::new(),
            navmesh_wanted: Vec::new(),
            assets,
            ymaps: HashMap::default(),
            pinned: Default::default(),
            always: Default::default(),
            reach: HashMap::default(),
            by_file_name: None,
            tx,
            rx,
            in_flight: 0,
            frame: 0,
            last_update: None,
            frame_secs: 1. / 60.,
            stats: StreamStats::default(),
            camera_timecycle: 0,
            margin: 50.,
            lod_scale: 1.,
            next_virtual: 0,
            base_world: None,
            project: HashMap::default(),
            max_jobs: (std::thread::available_parallelism().map_or(4, |n| n.get()) * 6).max(8),
            want_prefetch: true,
            prefetch: Vec::new(),
            occlusion: true,
            aspect: 16. / 9.,
            occlusion_margin: 1.5,
            view_height: 0.,
            occluded: Vec::new(),
            in_room: false,
        }
    }

    /// The occluders of the map files drawn this frame near the camera and in view, as world
    /// space triangles: box occluders and occlusion meshes. One holding the camera is left
    /// out, so a camera inside a building's occluder (an interior a pack added without
    /// editing the occluders) still sees.
    fn occluder_triangles(&self, p: Vec3, frustum: &Frustum) -> Vec<[Vec3; 3]> {
        use rayon::prelude::*;
        const RANGE: f32 = 1000.;
        let frame = self.frame;
        let files: Vec<&YmapData> = self
            .ymaps
            .values()
            .filter_map(|s| match s {
                Slot::Ready(d, seen) if *seen == frame => Some(d),
                _ => None,
            })
            .collect();
        // Within reach of the camera's move before the frame is drawn, and the near plane.
        let pad = self.occlusion_margin + 0.5;
        let inside = |lo: Vec3, hi: Vec3| {
            p.x >= lo.x - pad
                && p.y >= lo.y - pad
                && p.z >= lo.z - pad
                && p.x <= hi.x + pad
                && p.y <= hi.y + pad
                && p.z <= hi.z + pad
        };
        files
            .par_iter()
            .fold(Vec::new, |mut out, d| {
                let o = d.occluders.get_or_init(|| {
                    crate::occlusion::Occluders::from_items(&d.items, &d.occlude_flags)
                });
                for g in &o.groups {
                    if (g.centre - p).length() - g.radius > RANGE
                        || !frustum.sphere(g.centre, g.radius)
                        || inside(g.min, g.max)
                    {
                        continue;
                    }
                    out.extend_from_slice(&o.tris[g.tris.start as usize..g.tris.end as usize]);
                }
                out
            })
            .reduce(Vec::new, |mut a, mut b| {
                a.append(&mut b);
                a
            })
    }

    fn spawn(&mut self, job: impl FnOnce(&Assets) -> Loaded + Send + 'static) {
        let assets = self.assets.clone();
        let tx = self.tx.clone();
        self.in_flight += 1;
        pool().spawn(move || {
            let _ = tx.send(job(&assets));
        });
    }

    /// Whether background loads are still out.
    pub fn loading(&self) -> bool {
        self.in_flight > 0
    }

    pub fn can_spawn(&self) -> bool {
        self.in_flight < self.max_jobs
    }

    /// Queues a model load; its result comes back from [`poll`](Self::poll).
    pub fn request_model(&mut self, archetype: u32) {
        use crate::ramcache::{Entry, model_key};
        self.spawn(move |a| {
            // Read once: the key and the load agree even if the option changes meanwhile.
            let all = a.all_lods.load(std::sync::atomic::Ordering::Relaxed);
            let key = model_key(archetype, all);
            let generation = a.ram.generation();
            if let Some(Entry::Model(m)) = a.ram.get(key) {
                return Loaded::Model(archetype, m);
            }
            let m = a.load_model(archetype, all).map(std::sync::Arc::new);
            let bytes = m.as_deref().map_or(0, ModelData::byte_size);
            a.ram.put(key, Entry::Model(m.clone()), bytes, generation);
            Loaded::Model(archetype, m)
        });
    }

    pub fn request_txd(&mut self, txd: u32) {
        use crate::ramcache::{Entry, txd_key};
        self.spawn(move |a| {
            let generation = a.ram.generation();
            if let Some(Entry::Txd(l)) = a.ram.get(txd_key(txd)) {
                return Loaded::Txd(txd, l);
            }
            // A failed read is not kept: the next try reads the file again.
            let Some(l) = a.try_load_txd(txd) else { return Loaded::TxdFailed(txd) };
            let l = std::sync::Arc::new(l);
            let bytes = l.iter().map(|(_, t)| t.byte_size()).sum();
            a.ram.put(txd_key(txd), Entry::Txd(l.clone()), bytes, generation);
            Loaded::Txd(txd, l)
        });
    }

    /// Finished loads. Map files are kept here; models and textures go to the caller.
    pub fn poll(&mut self) -> Vec<Loaded> {
        let mut out = std::mem::take(&mut self.injected);
        while let Ok(l) = self.rx.try_recv() {
            self.in_flight = self.in_flight.saturating_sub(1);
            match l {
                // A project's file of the same name took its place while it loaded.
                Loaded::Ymap(i, _) if self.assets.project_ymaps.contains_key(&(i as u32)) => {}
                Loaded::Ymap(i, Some(d)) => {
                    self.ymaps.insert(i as u32, Slot::Ready(d, self.frame));
                }
                Loaded::Mlo(a, m) => {
                    if m.is_none() {
                        // Where it is placed, to find the resource it belongs to.
                        let placed = self.ymaps.iter().find_map(|(&y, s)| {
                            let Slot::Ready(d, _) = s else { return None };
                            let e = d.entities.iter().find(|e| e.archetype == a && e.is_mlo)?;
                            let file = self
                                .assets
                                .ymap_file(y)
                                .map_or_else(String::new, |f| self.assets.fs.name(f).into_owned());
                            Some(format!(
                                "; placed by {file} at {:.1}, {:.1}, {:.1}",
                                e.centre.x, e.centre.y, e.centre.z
                            ))
                        });
                        log::warn!(
                            target: "athanor::fivem",
                            "interior {a:#010x} could not be read: {}{}",
                            self.assets.mlo_failure(a),
                            placed.unwrap_or_default()
                        );
                    }
                    self.mlos.insert(a, m.map(std::sync::Arc::new));
                }
                Loaded::Ymap(i, None) => {
                    log::warn!(
                        "map file {} could not be read",
                        self.assets.world.ymaps.get(i).map_or_else(String::new, |y| self
                            .assets
                            .fs
                            .name(y.file)
                            .into_owned())
                    );
                    self.ymaps.insert(i as u32, Slot::Missing);
                }
                Loaded::Water(w) => self.water = Some(std::sync::Arc::new(w)),
                Loaded::Paths(a, d) => {
                    self.paths.insert(a, d.map(std::sync::Arc::new));
                }
                Loaded::BoundsIndex(b) => {
                    self.base_bounds = Some(std::sync::Arc::new(b));
                    self.rebuild_bounds();
                }
                Loaded::ProjectBounds(set, b) => {
                    if set == self.project_bounds_gen {
                        self.project_bounds = b;
                        self.rebuild_bounds();
                    }
                }
                Loaded::Scripts(set, off) => {
                    if set == self.project_bounds_gen {
                        self.unscripted = off;
                        self.maps_version = self.maps_version.wrapping_add(1);
                    }
                }
                Loaded::Trains(t) => self.trains = Some(std::sync::Arc::new(t)),
                Loaded::PopZones(z) => self.popzones = Some(std::sync::Arc::new(z)),
                Loaded::Heightmaps(h) => self.heightmaps = Some(std::sync::Arc::new(h)),
                Loaded::Watermap(w) => self.watermap = Some(std::sync::Arc::new(w)),
                Loaded::Scenarios(s, t) => {
                    self.scenarios = Some(std::sync::Arc::new(s));
                    self.scenario_types = Some(std::sync::Arc::new(t));
                }
                Loaded::Audio(a) => self.audio = Some(std::sync::Arc::new(a)),
                Loaded::ArchetypeExtensions(list) => {
                    for (a, x) in list {
                        if !x.is_empty() {
                            self.archetype_extensions.insert(a, x);
                        }
                    }
                }
                Loaded::NavMesh(a, m, tris) => {
                    self.navmeshes.insert(a, m);
                    out.push(Loaded::NavMesh(a, None, tris));
                }
                other => out.push(other),
            }
        }
        out
    }

    /// Whether the game's map file `i` is switched on: by a script, and by the hour and the
    /// weather where the filters ask for them.
    fn switched_on(
        &self,
        world: &athanor_game::WorldIndex,
        i: usize,
        y: &athanor_game::YmapInfo,
    ) -> bool {
        let f = &self.filter;
        !(f.as_server
            && self.unscripted.as_ref().is_some_and(|u| u.get(i).copied().unwrap_or(false)))
            && f.ymap_hour.is_none_or(|h| {
                world.txd.ymap_hours.get(&y.name).is_none_or(|m| m & (1 << h.min(23)) != 0)
            })
            && f.ymap_weather
                .is_none_or(|w| world.txd.ymap_weathers.get(&y.name).is_none_or(|l| l.contains(&w)))
    }

    /// Finds the collision files to leave out: those a manifest's map data group ties to map
    /// files that are all switched off. The game loads and drops them with the map file, so the
    /// states of one place (a house whole, wrecked and rebuilt) never collide at once.
    fn update_collision_off(&mut self) {
        let f = &self.filter;
        let key = (f.scripted, f.as_server, f.ymap_hour, f.ymap_weather, self.maps_version);
        if self.collision_off_key == Some(key) {
            return;
        }
        self.collision_off_key = Some(key);
        let world = self.assets.world.clone();
        let on = |map: &u32| {
            // A map file the active map does not have (a replaced archive's) never loads, unless
            // the project brings it.
            let Some(&i) = world.ymap_by_name.get(map) else {
                return self.assets.fs.find(*map, athanor_game::FileKind::Ymap).is_some();
            };
            // A project's file of the name draws in place of the game's.
            if self.assets.project_ymaps.contains_key(&i) {
                return true;
            }
            let y = &world.ymaps[i as usize];
            (self.filter.scripted || y.flags & 1 == 0) && self.switched_on(&world, i as usize, y)
        };
        let off: athanor_game::HashSet<u32> = world
            .txd
            .ybn_ymaps
            .iter()
            .filter(|(_, maps)| !maps.iter().any(on))
            .map(|(&b, _)| b)
            .collect();
        if off != self.collision_off {
            self.collision_off = off;
            self.rebuild_bounds();
        }
    }

    /// Updates which map files are wanted and collects the entities to draw.
    pub fn update(&mut self, cam: &Camera, frustum: &Frustum, out: &mut Vec<DrawItem>) {
        self.frame += 1;
        let now = std::time::Instant::now();
        if let Some(last) = self.last_update.replace(now) {
            let dt = (now - last).as_secs_f32().min(0.25);
            self.frame_secs += (dt - self.frame_secs) * 0.05;
        }
        let p = cam.position;
        let m = self.margin;
        let world = self.assets.world.clone();
        // Model view: the one archetype, nothing streamed.
        if let Some(a) = self.filter.model {
            let (centre, radius) = world.archetype(a).map_or((Vec3::ZERO, 2.), |i| {
                (Vec3::from_array(i.sphere_centre), i.sphere_radius.max(0.5))
            });
            out.push(DrawItem {
                lights: [0; 4],
                interior: false,
                casts_shadow: true,
                archetype: a,
                transform: Mat4::IDENTITY,
                distance: (centre - p).length(),
                radius,
                entity: EntityRef { ymap: u32::MAX, index: u32::MAX },
                parent: None,
                tint: 0,
            });
            self.stats = StreamStats { entities_considered: 1, entities_drawn: 1, ..self.stats };
            self.camera_timecycle = 0;
            return;
        }
        self.update_collision_off();
        let mut wanted = Vec::new();
        // Edited map files and those made in the editor stay drawn wherever the camera goes; a
        // project's others while the camera is within their reach. A FiveM folder can hold
        // thousands, and walking all of them every frame, with their parent files loaded, was
        // most of the frame.
        for i in &self.pinned {
            if !self.always.contains(i)
                && let Some(r) = self.reach.get(i)
                && !r.contains(p, self.lod_scale, m)
            {
                continue;
            }
            if let Some(Slot::Ready(_, seen)) = self.ymaps.get_mut(i) {
                *seen = self.frame;
            }
            // Their parent files load with them, so their LOD trees stay whole.
            wanted.push(*i);
        }
        let only = self.filter.only.clone();
        if let Some(names) = &only {
            wanted.extend(names.iter().filter_map(|h| world.ymap_by_name.get(h).copied()));
        }
        for (i, y) in world.ymaps.iter().enumerate().filter(|_| only.is_none()) {
            let s = &y.streaming;
            let island = match self.island.get(i).copied().unwrap_or(0) {
                1 => self.filter.north_yankton,
                2 => self.filter.cayo_perico,
                _ => true,
            };
            if island
                && self.switched_on(&world, i, y)
                && p.x >= s.min[0] - m
                && p.x <= s.max[0] + m
                && p.y >= s.min[1] - m
                && p.y <= s.max[1] + m
            {
                wanted.push(i as u32);
            }
        }
        // Parent files too, which hold the LODs the children hang from. A set, not a scan of
        // the list: a project can pin thousands of map files.
        let mut have: athanor_game::HashSet<u32> = wanted.iter().copied().collect();
        let mut k = 0;
        while k < wanted.len() {
            let p = self.parent_of.get(wanted[k] as usize).copied().unwrap_or(u32::MAX);
            if p != u32::MAX && have.insert(p) {
                wanted.push(p);
            }
            k += 1;
        }
        let mut spawns = Vec::new();
        for &i in &wanted {
            let frame = self.frame;
            match self.ymaps.get_mut(&i) {
                Some(Slot::Ready(_, seen)) => *seen = frame,
                Some(_) => {}
                None => spawns.push(i),
            }
        }
        // Parent files first, coarsest first: a child file's entities wait for their parent's,
        // and the coarse levels cover the view while the detail loads.
        if spawns.len() > 1 {
            spawns.sort_by_cached_key(|&i| self.lod_depth(i));
        }
        for i in spawns {
            if !self.can_spawn() {
                break;
            }
            self.ymaps.insert(i, Slot::Pending);
            let idx = i as usize;
            self.spawn(move |a| Loaded::Ymap(idx, a.load_ymap(idx)));
        }
        if self.want_water && !self.water_requested && self.can_spawn() {
            self.water_requested = true;
            self.spawn(|a| Loaded::Water(crate::water::Water::load(&a.fs)));
        }
        if self.want_paths
            && let Some(c) = path_area(p.x, p.y)
        {
            // The nearest first: each round asks again for what the one inside it has.
            for r in 1..=self.paths_reach {
                for a in crate::traffic::neighbours(c, r) {
                    if self.paths.contains_key(&a) || !self.can_spawn() {
                        continue;
                    }
                    // Marked missing until it loads, so it is asked for once.
                    self.paths.insert(a, None);
                    self.spawn(move |assets| {
                        let d = assets
                            .fs
                            .find_name(&format!("nodes{a}.ynd"))
                            .and_then(|f| assets.fs.resource(f))
                            .map(|r| athanor_formats::nodes::NodeDictionary::from_ynd(&r));
                        Loaded::Paths(a, d)
                    });
                }
            }
        }
        if self.want_scenarios && !self.scenarios_requested && self.can_spawn() {
            self.scenarios_requested = true;
            self.spawn(|a| {
                let (r, t) = crate::scenarios::load(&a.fs);
                Loaded::Scenarios(r, t)
            });
        }
        if self.want_audio && !self.audio_requested && self.can_spawn() {
            self.audio_requested = true;
            self.spawn(|a| Loaded::Audio(crate::audio::load(&a.fs)));
        }
        if self.want_heightmaps && !self.heightmaps_requested && self.can_spawn() {
            self.heightmaps_requested = true;
            self.spawn(|a| Loaded::Heightmaps(crate::terrainmaps::load_heightmaps(&a.fs)));
        }
        if self.want_watermap && !self.watermap_requested && self.can_spawn() {
            self.watermap_requested = true;
            self.spawn(|a| Loaded::Watermap(crate::terrainmaps::load_watermap(&a.fs)));
        }
        if self.want_popzones && !self.popzones_requested && self.can_spawn() {
            self.popzones_requested = true;
            self.spawn(|a| Loaded::PopZones(crate::popzones::load(&a.fs)));
        }
        if self.want_trains && !self.trains_requested && self.can_spawn() {
            self.trains_requested = true;
            self.spawn(|a| Loaded::Trains(crate::trains::load(&a.fs)));
        }
        // The collision boxes ahead of need once loading has calmed: picking and adding a prop
        // ask for them, and read there they held a frame for a tenth of a second.
        let calm = self.frame > 600 && self.in_flight == 0;
        if !self.bounds_requested && (calm || self.want_bounds && self.can_spawn()) {
            self.bounds_requested = true;
            self.spawn(|a| Loaded::BoundsIndex(crate::collision::bounds_index(&a.fs, &a.world)));
        }
        self.collision_wanted.clear();
        if self.want_collision {
            if !self.bounds_requested && self.can_spawn() {
                self.bounds_requested = true;
                self.spawn(|a| {
                    Loaded::BoundsIndex(crate::collision::bounds_index(&a.fs, &a.world))
                });
            }
            if let Some(b) = self.bounds.clone() {
                let r = self.collision_range;
                for it in b.iter() {
                    let layer = it.layer as usize;
                    // An interior's file is drawn by its placements below, until it is edited.
                    let interior = it.layer == crate::collision::INTERIOR_LAYER;
                    if (interior && !self.collision_models.contains_key(&it.name))
                        || !self.collision_layers.get(layer).copied().unwrap_or(true)
                        || p.x < it.min[0] - r
                        || p.x > it.max[0] + r
                        || p.y < it.min[1] - r
                        || p.y > it.max[1] + r
                    {
                        continue;
                    }
                    self.collision_wanted.push(it.name);
                    if !self.collision_requested.contains(&it.name) && self.can_spawn() {
                        self.collision_requested.insert(it.name);
                        let name = it.name;
                        let model = self.collision_models.get(&name).cloned();
                        self.spawn(move |a| {
                            let mesh = match model {
                                Some(m) => Some(crate::collision::model_mesh(&m).0),
                                None => {
                                    a.fs.find(name, athanor_game::FileKind::Ybn)
                                        .and_then(|f| a.fs.resource(f))
                                        .map(|r| crate::collision::collision_mesh(&r))
                                }
                            };
                            Loaded::Collision(name, mesh)
                        });
                    }
                }
            }
            // Interiors' collision, as CodeWalker draws it: the .ybn named as the interior,
            // in the interior's own space, placed by each instance. The game's cache leaves
            // these out.
            let r = self.collision_range;
            let mut placed: Vec<(u32, u32, Mat4)> = Vec::new();
            let mut boxes: Vec<([f32; 3], [f32; 3])> = Vec::new();
            for s in self.ymaps.values() {
                let Slot::Ready(d, seen) = s else { continue };
                if *seen != self.frame {
                    continue;
                }
                for e in d.entities.iter().filter(|e| e.is_mlo && !e.hidden) {
                    if (e.centre - p).length() - e.radius > r {
                        continue;
                    }
                    let m = &e.transform.0;
                    let at = e.transform.transform_point(Vec3::ZERO).to_array();
                    // The turn too, so an interior turned in place is placed again.
                    let turn = (m[0][0] * 8. + m[1][0] * 64. + m[2][2] * 512.).round();
                    let key = interior_collision_key(e.archetype, at)
                        ^ ((turn as i32 as u32).rotate_left(7) & 0x7FFF_FFFF);
                    placed.push((key, e.archetype, e.transform));
                    let pad = e.radius * 1.1 + 2.;
                    let c = e.centre;
                    boxes.push((
                        [c.x - pad, c.y - pad, c.z - pad],
                        [c.x + pad, c.y + pad, c.z + pad],
                    ));
                }
            }
            self.place_interior_collision(&placed, &boxes);
            for (key, arch, m) in placed {
                // The placement being edited is drawn from its edit, under the file's name.
                if self.collision_models.contains_key(&arch)
                    && self.interior_places.iter().any(|i| i.name == arch && i.key == key)
                {
                    continue;
                }
                self.collision_wanted.push(key);
                if !self.collision_requested.contains(&key) && self.can_spawn() {
                    self.collision_requested.insert(key);
                    self.spawn(move |a| {
                        let mesh = a
                            .fs
                            .find(arch, athanor_game::FileKind::Ybn)
                            .and_then(|f| a.fs.resource(f))
                            .map(|res| {
                                let mut v = crate::collision::collision_mesh(&res);
                                for x in &mut v {
                                    x.position =
                                        m.transform_point(Vec3::from_array(x.position)).to_array();
                                }
                                v
                            });
                        Loaded::Collision(key, mesh)
                    });
                }
            }
        }
        // Models' embedded collision, as CodeWalker draws it on its drawable layer: HD
        // placements whose flag 4 leaves it on, each placed by its entity.
        if self.want_collision && self.collision_layers[3] {
            use athanor_formats::map::LodLevel;
            let r = self.collision_range.min(EMBEDDED_COLLISION_RANGE);
            let mut placed: Vec<(u32, u32, Mat4)> = Vec::new();
            for s in self.ymaps.values() {
                let Slot::Ready(d, seen) = s else { continue };
                if *seen != self.frame {
                    continue;
                }
                let inner = d.interiors.values().flat_map(|i| i.entities.iter());
                for e in d.entities.iter().chain(inner) {
                    if e.hidden
                        || e.is_mlo
                        || e.flags & crate::collision::NO_EMBEDDED_COLLISION != 0
                        || !matches!(e.lod_level, LodLevel::Hd | LodLevel::OrphanHd)
                        || (e.centre - p).length() - e.radius > r
                    {
                        continue;
                    }
                    let m = &e.transform.0;
                    let at = [m[0][3], m[1][3], m[2][3]];
                    let turn = (m[0][0] * 8. + m[1][0] * 64. + m[2][2] * 512.).round();
                    let key = interior_collision_key(e.archetype ^ 0x5BD1_E995, at)
                        ^ (turn as i32 as u32).rotate_left(7);
                    placed.push((key | 0x8000_0000, e.archetype, e.transform));
                }
            }
            for (key, arch, m) in placed {
                if self.collision_requested.contains(&key) {
                    self.collision_wanted.push(key);
                    continue;
                }
                let known = self
                    .embedded_collision
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&arch)
                    .cloned();
                // Models known to have no collision are not asked for again.
                if matches!(known, Some(None)) {
                    continue;
                }
                if !self.can_spawn() {
                    continue;
                }
                self.collision_wanted.push(key);
                self.collision_requested.insert(key);
                let cache = self.embedded_collision.clone();
                self.spawn(move |a| {
                    let local = match known {
                        Some(k) => k,
                        None => {
                            let k = a
                                .world
                                .archetype(arch)
                                .and_then(|i| crate::collision::embedded_mesh(&a.fs, i))
                                .map(std::sync::Arc::new);
                            cache.lock().unwrap_or_else(|e| e.into_inner()).insert(arch, k.clone());
                            k
                        }
                    };
                    let mesh = local.map(|v| {
                        v.iter()
                            .map(|x| crate::gizmo::LineVertex {
                                position: m
                                    .transform_point(Vec3::from_array(x.position))
                                    .to_array(),
                                colour: x.colour,
                            })
                            .collect()
                    });
                    Loaded::Collision(key, mesh)
                });
            }
        }
        self.navmesh_wanted.clear();
        if self.want_navmeshes {
            // CodeWalker's nav grid: 100 x 100 cells of 150 m from -6000, files named by three
            // times the cell.
            let cell = |v: f32| (((v + 6000.) / 150.).floor() as i32).clamp(0, 99);
            let (cx, cy, r) = (cell(p.x), cell(p.y), self.navmesh_range.max(0));
            for y in (cy - r).max(0)..=(cy + r).min(99) {
                for x in (cx - r).max(0)..=(cx + r).min(99) {
                    let a = (y * 100 + x) as u32;
                    self.navmesh_wanted.push(a);
                    if self.navmeshes.contains_key(&a) || !self.can_spawn() {
                        continue;
                    }
                    if let Some(m) = self.nav_overrides.get(&a).cloned() {
                        let tris = crate::navmesh::triangles(&m);
                        self.navmeshes.insert(a, Some(m));
                        self.injected.push(Loaded::NavMesh(a, None, tris));
                        continue;
                    }
                    self.navmeshes.insert(a, None);
                    self.spawn(move |assets| {
                        let mesh = assets
                            .fs
                            .find_name(&format!("navmesh[{}][{}].ynv", x * 3, y * 3))
                            .and_then(|f| assets.fs.resource(f))
                            .map(|r| {
                                std::sync::Arc::new(athanor_formats::navmesh::NavMesh::from_ynv(&r))
                            });
                        let tris =
                            mesh.as_deref().map(crate::navmesh::triangles).unwrap_or_default();
                        Loaded::NavMesh(a, mesh, tris)
                    });
                }
            }
        }
        // Drop map files out of range for longer than CodeWalker keeps an unused file cached.
        let frame = self.frame;
        let max_idle = self.keep_frames();
        let pinned = &self.pinned;
        let mut dropped = Vec::new();
        self.ymaps.retain(|i, s| {
            let keep = pinned.contains(i)
                || !matches!(s, Slot::Ready(_, seen) if frame.saturating_sub(*seen) > max_idle);
            if !keep {
                dropped.push(*i);
            }
            keep
        });
        for y in dropped {
            self.detach(y);
            // Its children lose their parents.
            let kids: Vec<u32> =
                self.attached.iter().filter(|(_, p)| **p == y).map(|(c, _)| *c).collect();
            for c in kids {
                self.detach(c);
            }
        }
        // Link newly loaded child files into their parents' entities.
        let mut attach = Vec::new();
        for (&y, s) in &self.ymaps {
            let Slot::Ready(..) = s else { continue };
            let p = self.parent_of.get(y as usize).copied().unwrap_or(u32::MAX);
            if p != u32::MAX
                && self.attached.get(&y) != Some(&p)
                && matches!(self.ymaps.get(&p), Some(Slot::Ready(..)))
            {
                attach.push((y, p));
            }
        }
        for (y, p) in attach {
            self.detach(y);
            let (Some(Slot::Ready(d, _)), Some(Slot::Ready(pd, _))) =
                (self.ymaps.get(&y), self.ymaps.get(&p))
            else {
                continue;
            };
            let n = pd.entities.len() as u32;
            for &(ei, pi) in &d.lod_in_parent {
                if pi < n {
                    self.cross
                        .entry(EntityRef { ymap: p, index: pi })
                        .or_default()
                        .push(EntityRef { ymap: y, index: ei });
                }
            }
            self.attached.insert(y, p);
        }

        // CodeWalker's LOD tree walk: from each root in range, go down to the children while
        // all of them are loaded and the parent (or any child) is within its switch distance;
        // the leaves reached are drawn.
        // Collected afresh only when asked; otherwise the last list stands.
        let mut prefetch = std::mem::take(&mut self.prefetch);
        if self.want_prefetch {
            prefetch.clear();
        }
        let occ = if self.occlusion && !self.in_room && self.filter.only.is_none() {
            let tris = self.occluder_triangles(p, frustum);
            if tris.is_empty() {
                None
            } else {
                crate::occlusion::Occlusion::build(cam, self.aspect, &tris)
            }
        } else {
            None
        };
        let mut occluded = std::mem::take(&mut self.occluded);
        occluded.clear();
        let pixel = if cam.projection == crate::Projection::Perspective && self.view_height > 0. {
            2. * (cam.fov_y * 0.5).tan() / self.view_height
        } else {
            0.
        };
        let tree = Tree {
            ymaps: &self.ymaps,
            cross: &self.cross,
            mlos: &self.mlos,
            filter: &self.filter,
            world: &world,
        };
        let new_walk = || Walk {
            occ: occ.as_ref(),
            occ_margin: self.occlusion_margin,
            pixel,
            tiny: 0,
            occluded: Vec::new(),
            interior_far: 0,
            unseen_rooms: 0,
            s: tree,
            p,
            scale: self.lod_scale,
            frustum,
            out: Vec::new(),
            want_mlo: Vec::new(),
            want_placed: Vec::new(),
            prefetch: self.want_prefetch.then(Vec::new),
            considered: 0,
            interiors: [0; 3],
            room: None,
        };
        let (filter, parent_of, attached, ymaps) =
            (&self.filter, &self.parent_of, &self.attached, &self.ymaps);
        let mut pending = 0;
        let mut files: Vec<(u32, &YmapData)> = Vec::with_capacity(ymaps.len());
        for (&yi, s) in ymaps {
            match s {
                Slot::Ready(d, seen) if *seen == frame && filter.entities => files.push((yi, d)),
                Slot::Pending => pending += 1,
                _ => {}
            }
        }
        let walk_file = |walk: &mut Walk<'_>, yi: u32, d: &YmapData| {
            if !filter.scripted && world.ymaps.get(yi as usize).is_some_and(|y| y.flags & 1 != 0) {
                return;
            }
            // Ymap view: each listed file on its own, its entities in other files' trees as
            // roots.
            if only.is_some() {
                let in_parent = d.lod_in_parent.iter().map(|(ei, _)| *ei);
                if filter.dynamic_lod {
                    for ei in d.lod_roots.iter().copied().chain(in_parent) {
                        walk.root(yi, d, ei);
                    }
                } else if filter.children {
                    for (ei, e) in d.entities.iter().enumerate() {
                        if d.kids(ei as u32).is_empty() {
                            walk.considered += 1;
                            walk.leaf(EntityRef { ymap: yi, index: ei as u32 }, d, e, None);
                        }
                    }
                } else {
                    for ei in d.lod_roots.iter().copied().chain(in_parent) {
                        if let Some(e) = d.entities.get(ei as usize) {
                            walk.considered += 1;
                            walk.leaf(EntityRef { ymap: yi, index: ei }, d, e, None);
                        }
                    }
                }
                return;
            }
            let par = parent_of.get(yi as usize).copied().unwrap_or(u32::MAX);
            let pn = if par == u32::MAX {
                0
            } else if attached.get(&yi) == Some(&par)
                && let Some(Slot::Ready(pd, _)) = ymaps.get(&par)
            {
                pd.entities.len() as u32
            } else {
                // Skipped until its parent file is loaded, as CodeWalker does.
                return;
            };
            let roots = d
                .lod_roots
                .iter()
                .copied()
                .chain(d.lod_in_parent.iter().filter(|(_, pi)| *pi >= pn).map(|(ei, _)| *ei));
            for ei in roots {
                walk.root(yi, d, ei);
            }
        };
        // Across the cores, a few files at a time: some hold thousands of entities or a dozen
        // interiors, most a handful.
        let walks: Vec<Walk<'_>> = {
            use rayon::prelude::*;
            files
                .par_iter()
                .with_min_len(8)
                .fold(new_walk, |mut w, &(yi, d)| {
                    walk_file(&mut w, yi, d);
                    w
                })
                .collect()
        };
        let mut considered = 0;
        let [mut interiors, mut interiors_loaded, mut interior_entities] = [0; 3];
        let mut nearest_room: Option<(f32, u32)> = None;
        let (mut interior_far, mut unseen_rooms, mut tiny) = (0, 0, 0);
        let (mut want_mlo, mut want_placed) = (Vec::new(), Vec::new());
        out.reserve(walks.iter().map(|w| w.out.len()).sum());
        for mut w in walks {
            considered += w.considered;
            interiors += w.interiors[0];
            interiors_loaded += w.interiors[1];
            interior_entities += w.interiors[2];
            interior_far += w.interior_far;
            unseen_rooms += w.unseen_rooms;
            tiny += w.tiny;
            if let Some(r) = w.room
                && nearest_room.is_none_or(|n| r.0 < n.0)
            {
                nearest_room = Some(r);
            }
            out.append(&mut w.out);
            occluded.append(&mut w.occluded);
            want_mlo.append(&mut w.want_mlo);
            want_placed.append(&mut w.want_placed);
            if let Some(v) = &mut w.prefetch {
                prefetch.append(v);
            }
        }
        let room = nearest_room.map_or(0, |(_, t)| t);
        let in_room = nearest_room.is_some();
        let drawn = out.len();
        self.camera_timecycle = room;
        self.in_room = in_room;
        let n_occluded = occluded.len();
        self.occluded = occluded;
        if self.want_prefetch {
            // The nearest few thousand, in order, found in linear time.
            if prefetch.len() > PREFETCH_MAX {
                prefetch.select_nth_unstable_by(PREFETCH_MAX, |a, b| a.0.total_cmp(&b.0));
                prefetch.truncate(PREFETCH_MAX);
            }
            prefetch.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        }
        self.prefetch = prefetch;
        for r in want_placed {
            let Some(Slot::Ready(d, _)) = self.ymaps.get(&r.ymap) else { continue };
            let Some(inst) = d.entities.get(r.index as usize) else { continue };
            let Some(Some(m)) = self.mlos.get(&inst.archetype) else { continue };
            let placed = crate::assets::Interior::place(inst, m, &world);
            if let Some(Slot::Ready(d, _)) = self.ymaps.get_mut(&r.ymap) {
                d.interiors.insert(r.index, placed);
            }
        }
        for a in want_mlo {
            if self.mlos.contains_key(&a) || !self.can_spawn() {
                continue;
            }
            self.mlos.insert(a, None);
            self.spawn(move |assets| Loaded::Mlo(a, assets.load_mlo(a)));
        }
        self.stats = StreamStats {
            ymaps_loaded: self.ymaps.values().filter(|s| matches!(s, Slot::Ready(..))).count(),
            ymaps_pending: pending,
            entities_considered: considered,
            entities_drawn: drawn,
            interiors,
            interiors_loaded,
            interior_entities,
            jobs_in_flight: self.in_flight,
            occluded: n_occluded,
            occluder_tris: occ.as_ref().map_or(0, |o| o.triangles),
            interior_far,
            unseen_rooms,
            tiny,
        };
    }

    /// How many files up a map file's parent chain goes: 0 for a file with no parent.
    fn lod_depth(&self, mut i: u32) -> u32 {
        let mut d = 0;
        while let Some(&p) = self.parent_of.get(i as usize) {
            if p == u32::MAX || d >= 8 {
                break;
            }
            d += 1;
            i = p;
        }
        d
    }

    /// Frames a map file out of range stays loaded: [`YMAP_CACHE_SECS`] at the recent frame
    /// rate, so coming back to a place shortly after leaving it finds it still there.
    fn keep_frames(&self) -> u64 {
        (YMAP_CACHE_SECS / self.frame_secs.max(1e-4)).ceil().max(1.) as u64
    }

    /// Brings a project's loose files in over the game's, as CodeWalker's project does,
    /// replacing the previous set. `.ytyp` archetypes (interiors included) and `.ydr`, `.ydd`,
    /// `.yft` and `.ytd` files override the game's of the same name; each `.ymap` is drawn
    /// wherever the camera is and can be edited, in place of the game's file of the same name
    /// when there is one. Returns each map file's id.
    pub fn set_project_files(
        &mut self,
        paths: Vec<std::path::PathBuf>,
    ) -> Vec<(std::path::PathBuf, u32)> {
        use rayon::prelude::*;
        // Models and textures read before may come from files this set replaces.
        self.assets.ram.clear();
        self.assets.uv_clips.lock().unwrap_or_else(|e| e.into_inner()).clear();
        // Clip dictionaries are not project items, but billboards and screens beside them play
        // their texture animation from them: the folders' `.ycd` files come in too.
        let mut paths = paths;
        let mut dirs: Vec<&std::path::Path> = paths.iter().filter_map(|p| p.parent()).collect();
        dirs.sort_unstable();
        dirs.dedup();
        let ycds: Vec<std::path::PathBuf> = dirs
            .par_iter()
            .flat_map_iter(|d| {
                std::fs::read_dir(d)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("ycd")))
            })
            .collect();
        let have: std::collections::HashSet<&std::path::PathBuf> = paths.iter().collect();
        let ycds: Vec<_> = ycds.into_iter().filter(|p| !have.contains(p)).collect();
        paths.extend(ycds);
        // An open FiveM workspace leaves out its disabled resources and sets the load order.
        let paths = athanor_fivem::workspace::apply(fivem_order(streamed_only(paths)));
        // Files that are gone (not saved yet, or deleted) are left out.
        let (paths, stamps): (Vec<_>, Vec<_>) = paths
            .into_par_iter()
            .map(|p| {
                let s = file_stamp(&p);
                (p, s)
            })
            .filter(|(_, s)| *s != 0)
            .unzip();
        use athanor_game::FileKind;
        let fs = self.assets.fs.clone();
        let refs = fs.set_loose(paths.clone());
        // The project's collision files are not in the game's cache: their boxes are read in
        // the background, so they can be drawn, picked and moved like the game's.
        let ybns: Vec<athanor_game::FileRef> =
            refs.iter().copied().filter(|&f| fs.kind(f) == FileKind::Ybn).collect();
        let base = self.base_world.get_or_insert_with(|| self.assets.world.clone()).clone();
        let ytyps: Vec<athanor_game::FileRef> =
            refs.iter().copied().filter(|&f| fs.kind(f) == FileKind::Ytyp).collect();
        self.assets.world = if ytyps.is_empty() {
            base.clone()
        } else {
            std::sync::Arc::new(base.with_ytyps(&fs, &ytyps))
        };
        // After the project's archetypes are in: its interiors' collision files are told from
        // exterior ones by them, and read before, each was listed where its own space put it,
        // around the map's origin.
        self.project_bounds_gen = self.project_bounds_gen.wrapping_add(1);
        let set = self.project_bounds_gen;
        self.interior_places.clear();
        // Files read for a look may be ones this set replaces.
        self.collision_peek.clear();
        self.collision_unreadable.clear();
        if ybns.is_empty() {
            self.project_bounds.clear();
            self.rebuild_bounds();
        } else {
            self.spawn(move |a| Loaded::ProjectBounds(set, project_bounds(a, &ybns)));
        }
        // Which of the game's scripted map files the resources' scripts load.
        self.maps_version = self.maps_version.wrapping_add(1);
        let roots = athanor_fivem::ipl::script_roots(&paths);
        if roots.is_empty() {
            self.unscripted = None;
        } else {
            let island = self.island.clone();
            self.spawn(move |a| {
                let asked = athanor_fivem::ipl::requested(&roots);
                let off: Vec<bool> = a
                    .world
                    .ymaps
                    .iter()
                    .enumerate()
                    .map(|(i, y)| {
                        // The islands have switches of their own.
                        y.flags & 1 != 0
                            && island.get(i).copied().unwrap_or(0) == 0
                            && !asked.contains(&y.name)
                            && {
                                let n = a.fs.name(y.file);
                                let stem = n.rsplit_once('.').map_or(&*n, |(s, _)| s);
                                !asked.contains(&athanor_crypto::hash::joaat_lower(stem.as_bytes()))
                            }
                    })
                    .collect();
                log::info!(
                    target: "athanor::fivem",
                    "{} of the game's scripted map files left out: no script of {} resources requests them",
                    off.iter().filter(|o| **o).count(),
                    roots.len()
                );
                Loaded::Scripts(set, Some(off))
            });
        }
        // Interiors read again, from the project's definitions where it has them.
        self.mlos.clear();
        for (&a, m) in &self.mlo_overrides {
            self.mlos.insert(a, Some(m.clone()));
        }
        for s in self.ymaps.values_mut() {
            if let Slot::Ready(d, _) = s {
                d.interiors.clear();
            }
        }
        let mut files_by_id = HashMap::default();
        let mut project = HashMap::default();
        let mut out = Vec::new();
        // Map files to read, read together once their ids are known.
        let mut todo: Vec<(u32, athanor_game::FileRef, bool, std::path::PathBuf)> = Vec::new();
        let mut by_name: HashMap<u32, u32> = HashMap::default();
        let by_file = self
            .by_file_name
            .get_or_insert_with(|| {
                base.ymaps
                    .iter()
                    .enumerate()
                    .map(|(i, y)| {
                        let n = fs.name(y.file);
                        let stem = n.rsplit_once('.').map_or(&*n, |(s, _)| s);
                        (athanor_crypto::hash::joaat_lower(stem.as_bytes()), i as u32)
                    })
                    .collect()
            })
            .clone();
        for ((path, stamp), f) in paths.into_iter().zip(stamps).zip(refs) {
            if fs.kind(f) != FileKind::Ymap {
                continue;
            }
            let prev = self.project.get(&path).copied();
            let stem =
                path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let name = athanor_crypto::hash::joaat_lower(stem.as_bytes());
            // By file name, as the game streams map files and FiveM replaces them; the name
            // inside the file only when no file has the name.
            let game = by_file.get(&name).or_else(|| base.ymap_by_name.get(&name)).copied();
            // Map files are known by name, as the game streams them: several resources
            // shipping a file of one name (two versions of an interior, shared occlusion files)
            // give one map, the last in the project's order, not copies drawn over each other.
            let id = match game.or_else(|| by_name.get(&name).copied()).or(prev.map(|p| p.0)) {
                Some(id) => id,
                None => {
                    let id = (base.ymaps.len() as u32).max(self.next_virtual);
                    self.next_virtual = id + 1;
                    id
                }
            };
            by_name.insert(name, id);
            files_by_id.insert(id, f);
            project.insert(path.clone(), (id, stamp));
            out.push((path.clone(), id));
            if prev == Some((id, stamp)) && matches!(self.ymaps.get(&id), Some(Slot::Ready(..))) {
                continue;
            }
            let has_parent =
                game.and_then(|g| base.ymaps.get(g as usize)).is_some_and(|y| y.parent != 0);
            todo.push((id, f, has_parent, path));
        }
        let assets = &self.assets;
        let read: Vec<_> = todo
            .into_par_iter()
            .map(|(id, f, has_parent, path)| (id, path, assets.load_ymap_file(f, has_parent)))
            .collect();
        let mut failed = 0usize;
        for (id, path, d) in read {
            match d {
                Some(d) => {
                    self.detach_tree(id);
                    self.reach.insert(id, Reach::of(&d));
                    self.ymaps.insert(id, Slot::Ready(d, self.frame));
                    self.pinned.insert(id);
                }
                None => {
                    failed += 1;
                    log::debug!("project map file {} could not be read", path.display());
                }
            }
        }
        if failed > 0 {
            log::warn!("{failed} project map files could not be read (escrowed or damaged)");
        }
        // Parent files as each project file names its own, as CodeWalker links a map file to
        // the one its CMapData names: a project's HD file hangs from its own LOD file (or the
        // game's), so its LODs give way to it. Taking the parent from the game's file of the
        // same name, or none for a new name, left a custom building's HD and LOD files as two
        // roots, every level drawn at once on top of each other.
        let base_len = base.ymaps.len();
        for (i, p) in self.parent_of.iter_mut().enumerate() {
            *p = match base.ymaps.get(i) {
                Some(y) if y.parent != 0 => {
                    base.ymap_by_name.get(&y.parent).copied().unwrap_or(u32::MAX)
                }
                _ => u32::MAX,
            };
        }
        self.parent_of.truncate(base_len);
        let mut relink = Vec::new();
        for &id in files_by_id.keys() {
            let Some(Slot::Ready(d, _)) = self.ymaps.get(&id) else { continue };
            let pid = match d.parent {
                0 => u32::MAX,
                n => by_name
                    .get(&n)
                    .or_else(|| by_file.get(&n))
                    .or_else(|| base.ymap_by_name.get(&n))
                    .copied()
                    .filter(|&p| p != id)
                    .unwrap_or(u32::MAX),
            };
            if self.parent_of.len() <= id as usize {
                self.parent_of.resize(id as usize + 1, u32::MAX);
            }
            self.parent_of[id as usize] = pid;
            relink.push((id, pid != u32::MAX));
        }
        for (id, has) in relink {
            self.detach_tree(id);
            if let Some(Slot::Ready(d, _)) = self.ymaps.get_mut(&id) {
                d.link_lods(has);
            }
        }
        let gone: Vec<u32> =
            self.project.values().map(|v| v.0).filter(|id| !files_by_id.contains_key(id)).collect();
        for id in gone {
            self.detach_tree(id);
            self.ymaps.remove(&id);
            self.pinned.remove(&id);
            self.always.remove(&id);
            self.reach.remove(&id);
        }
        self.project = project;
        self.assets.project_ymaps = std::sync::Arc::new(files_by_id);
        out
    }

    /// Each map file's parent file by id, `u32::MAX` for none, with a project's files linked
    /// to the parents they name.
    pub fn parent_links(&self) -> &[u32] {
        &self.parent_of
    }

    /// Takes note that the editor saved project files over themselves: their new stamps are
    /// kept so the next [`Streamer::set_project_files`] does not read them back. The loaded
    /// map already shows the edits, which stay recorded against the file as first loaded.
    pub fn note_saved(&mut self, paths: &[std::path::PathBuf]) {
        for p in paths {
            if let Some(v) = self.project.get_mut(p) {
                v.1 = file_stamp(p);
            }
        }
    }

    /// Sets an interior entity in its interior's definition, in the interior's own space, so
    /// every instance of the interior shows it: the edited instance keeps its placed copy, the
    /// others are placed again.
    pub fn set_interior_entity(&mut self, r: EntityRef, local: EntityFields) {
        let Some((i, k)) = r.interior_parts() else { return };
        let Some(arch) = self.entity(r.instance()).map(|e| e.archetype) else { return };
        let world = self.assets.world.clone();
        if let Some(Some(m)) = self.mlos.get_mut(&arch)
            && let Some(c) = std::sync::Arc::make_mut(m).child_mut(k as usize)
        {
            let lod = c.lod_dist;
            c.apply(local, &world);
            c.lod_dist = lod;
        }
        if self.mlo_overrides.contains_key(&arch)
            && let Some(Some(m)) = self.mlos.get(&arch)
        {
            self.mlo_overrides.insert(arch, m.clone());
        }
        for (&y, s) in self.ymaps.iter_mut() {
            let Slot::Ready(d, _) = s else { continue };
            let YmapData { entities, interiors, .. } = d;
            interiors.retain(|&n, _| {
                (y == r.ymap && n == i)
                    || entities.get(n as usize).is_none_or(|e| e.archetype != arch)
            });
        }
    }

    /// Replaces an interior's definition with an edited one: every instance of it is placed
    /// again from it, and it stays over the project's files being read again.
    pub fn replace_mlo(&mut self, arch: u32, m: crate::assets::MloData) {
        let m = std::sync::Arc::new(m);
        self.mlo_overrides.insert(arch, m.clone());
        self.mlos.insert(arch, Some(m));
        for s in self.ymaps.values_mut() {
            let Slot::Ready(d, _) = s else { continue };
            let YmapData { entities, interiors, .. } = d;
            interiors.retain(|&n, _| entities.get(n as usize).is_none_or(|e| e.archetype != arch));
        }
    }

    /// An interior's definition, once loaded.
    pub fn mlo(&self, arch: u32) -> Option<&crate::assets::MloData> {
        self.mlos.get(&arch)?.as_deref()
    }

    /// Loaded interior instances: each one's reference and entity.
    pub fn interior_instances(&self) -> impl Iterator<Item = (EntityRef, &EntityInst)> {
        self.ymaps.iter().flat_map(|(&y, s)| {
            let ents: &[EntityInst] = match s {
                Slot::Ready(d, _) => &d.entities,
                _ => &[],
            };
            ents.iter()
                .enumerate()
                .filter(|(_, e)| e.is_mlo && !e.hidden)
                .map(move |(i, e)| (EntityRef { ymap: y, index: i as u32 }, e))
        })
    }

    /// Places an interior instance's entities again, after the instance moved.
    pub fn replace_interior(&mut self, r: EntityRef) {
        if let Some(Slot::Ready(d, _)) = self.ymaps.get_mut(&r.ymap) {
            d.interiors.remove(&r.index);
        }
    }

    /// Unlinks a map file from its parent file, and its child files from it.
    fn detach_tree(&mut self, y: u32) {
        self.detach(y);
        let kids: Vec<u32> =
            self.attached.iter().filter(|(_, p)| **p == y).map(|(c, _)| *c).collect();
        for c in kids {
            self.detach(c);
        }
    }

    fn detach(&mut self, y: u32) {
        let Some(p) = self.attached.remove(&y) else { return };
        if let Some(Slot::Ready(d, _)) = self.ymaps.get(&y) {
            for &(_, pi) in &d.lod_in_parent {
                let k = EntityRef { ymap: p, index: pi };
                if let Some(v) = self.cross.get_mut(&k) {
                    v.retain(|r| r.ymap != y);
                    if v.is_empty() {
                        self.cross.remove(&k);
                    }
                }
            }
        } else {
            self.cross.retain(|k, v| {
                v.retain(|r| r.ymap != y);
                k.ymap != y && !v.is_empty()
            });
        }
    }

    /// The draw item for one entity, as seen from `p`.
    pub fn draw_item(&self, r: EntityRef, p: Vec3) -> Option<DrawItem> {
        let e = self.entity(r)?;
        (!e.hidden && !is_interior(&self.assets.world, e)).then(|| DrawItem {
            lights: [0; 4],
            interior: r.interior_parts().is_some(),
            casts_shadow: true,
            archetype: e.archetype,
            transform: e.transform,
            distance: (e.centre - p).length(),
            radius: e.radius,
            entity: r,
            parent: None,
            tint: e.tint,
        })
    }

    /// An entity of a loaded map file; an interior's entity once the interior is placed, in
    /// the world.
    pub fn entity(&self, r: EntityRef) -> Option<&EntityInst> {
        let Slot::Ready(d, _) = self.ymaps.get(&r.ymap)? else { return None };
        match r.interior_parts() {
            Some((i, k)) => d.interiors.get(&i)?.entities.get(k as usize),
            None => d.entities.get(r.index as usize),
        }
    }

    /// An entity's LOD parent, in its own file or its parent file, while that is loaded.
    pub fn lod_parent(&self, r: EntityRef) -> Option<EntityRef> {
        if r.interior_parts().is_some() {
            return None;
        }
        let Slot::Ready(d, _) = self.ymaps.get(&r.ymap)? else { return None };
        let pi = u32::try_from(d.entities.get(r.index as usize)?.parent_index).ok()?;
        if d.kids(pi).contains(&r.index) {
            return Some(EntityRef { ymap: r.ymap, index: pi });
        }
        let p = *self.attached.get(&r.ymap)?;
        // In entity order, as the list was made.
        d.lod_in_parent
            .binary_search_by_key(&r.index, |l| l.0)
            .is_ok_and(|k| d.lod_in_parent[k].1 == pi)
            .then_some(EntityRef { ymap: p, index: pi })
    }

    /// An entity's loaded LOD children, in its own file and in child files.
    pub fn lod_children(&self, r: EntityRef) -> Vec<EntityRef> {
        if r.interior_parts().is_some() {
            return Vec::new();
        }
        let Some(Slot::Ready(d, _)) = self.ymaps.get(&r.ymap) else { return Vec::new() };
        let own = d.kids(r.index).iter().map(|&index| EntityRef { ymap: r.ymap, index });
        let cross = self.cross.get(&r).map_or(&[][..], Vec::as_slice);
        own.chain(cross.iter().copied()).collect()
    }

    /// The models that stand for one object at its levels of detail: up through parents that
    /// have this one child line only (a parent over several objects, such as a block's SLOD,
    /// is not one object's), then every loaded descendant of the topmost. Starts with `r`.
    pub fn lod_group(&self, r: EntityRef) -> Vec<EntityRef> {
        let mut top = r;
        while let Some(p) = self.lod_parent(top) {
            let own = self.entity(p).is_some_and(|e| e.num_children <= 1);
            if !own || self.lod_children(p).len() > 1 {
                break;
            }
            top = p;
        }
        let mut out = vec![r];
        let mut stack = vec![top];
        while let Some(e) = stack.pop() {
            if e != r {
                out.push(e);
            }
            // A cycle in a broken file stops here.
            if out.len() > 4096 {
                break;
            }
            stack.extend(self.lod_children(e));
        }
        out
    }

    pub fn entity_mut(&mut self, r: EntityRef) -> Option<&mut EntityInst> {
        let Slot::Ready(d, _) = self.ymaps.get_mut(&r.ymap)? else { return None };
        match r.interior_parts() {
            Some((i, k)) => d.interiors.get_mut(&i)?.entities.get_mut(k as usize),
            None => d.entities.get_mut(r.index as usize),
        }
    }

    /// A map file's item of a kind kept in its item list (time cycle modifiers, car generators,
    /// grass batches, box occluders), by its index among that kind.
    pub fn map_item_mut(&mut self, r: crate::items::ItemRef) -> Option<&mut crate::items::MapItem> {
        match self.ymaps.get_mut(&r.ymap)? {
            Slot::Ready(d, _) => {
                d.occluders = Default::default();
                d.items.iter_mut().filter(|it| it.kind() == r.kind).nth(r.index as usize)
            }
            _ => None,
        }
    }

    /// The distant lights of a loaded map file, as drawn.
    pub fn distant_lights_mut(&mut self, ymap: u32) -> Option<&mut Vec<crate::gizmo::LineVertex>> {
        match self.ymaps.get_mut(&ymap)? {
            Slot::Ready(d, _) => Some(&mut d.distant_lights),
            _ => None,
        }
    }

    /// The grass batches of a loaded map file, as drawn.
    pub fn grass_mut(&mut self, ymap: u32) -> Option<&mut Vec<crate::assets::GrassData>> {
        match self.ymaps.get_mut(&ymap)? {
            Slot::Ready(d, _) => Some(&mut d.grass),
            _ => None,
        }
    }

    /// Appends an item to a loaded map file; returns its reference among items of its kind.
    pub fn push_map_item(
        &mut self,
        ymap: u32,
        it: crate::items::MapItem,
    ) -> Option<crate::items::ItemRef> {
        match self.ymaps.get_mut(&ymap)? {
            Slot::Ready(d, _) => {
                let kind = it.kind();
                let index = d.items.iter().filter(|x| x.kind() == kind).count() as u32;
                d.items.push(it);
                d.occluders = Default::default();
                Some(crate::items::ItemRef { kind, ymap, index })
            }
            _ => None,
        }
    }

    /// Adds a map file that exists only in the editor, under an id past the game's own, and
    /// keeps it drawn. Returns its id.
    pub fn add_ymap(&mut self, mut data: YmapData) -> u32 {
        data.link_lods(false);
        let id = (self.assets.world.ymaps.len() as u32).max(self.next_virtual);
        self.next_virtual = id + 1;
        self.ymaps.insert(id, Slot::Ready(data, self.frame));
        self.pinned.insert(id);
        self.always.insert(id);
        id
    }

    /// Whether an entity put into a map file is drawn now: the file is loaded, walked in the
    /// last frame, not hidden as a scripted one, and its parent file is loaded.
    pub fn takes_entities(&self, ymap: u32) -> bool {
        let Some(Slot::Ready(_, seen)) = self.ymaps.get(&ymap) else { return false };
        if *seen != self.frame {
            return false;
        }
        let i = ymap as usize;
        let world = &self.assets.world;
        if !self.filter.scripted && world.ymaps.get(i).is_some_and(|y| y.flags & 1 != 0) {
            return false;
        }
        if let Some(only) = &self.filter.only {
            return only.iter().any(|h| world.ymap_by_name.get(h) == Some(&ymap));
        }
        match self.parent_of.get(i) {
            Some(&p) if p != u32::MAX => matches!(self.ymaps.get(&p), Some(Slot::Ready(..))),
            _ => true,
        }
    }

    /// Appends an entity to a loaded map file; returns its reference.
    pub fn push_entity(&mut self, ymap: u32, e: EntityInst) -> Option<EntityRef> {
        match self.ymaps.get_mut(&ymap)? {
            Slot::Ready(d, _) => {
                d.entities.push(e);
                d.link_lods(self.parent_of.get(ymap as usize).is_some_and(|&p| p != u32::MAX));
                Some(EntityRef { ymap, index: d.entities.len() as u32 - 1 })
            }
            _ => None,
        }
    }

    /// Keeps a map file loaded (with its edits) when the camera leaves it.
    pub fn pin(&mut self, ymap: u32) {
        self.pinned.insert(ymap);
        self.always.insert(ymap);
    }

    /// The nearest drawn entity hit by a ray: a sphere test, then the archetype box in the
    /// entity's own space.
    pub fn pick(&self, drawn: &[DrawItem], origin: Vec3, dir: Vec3) -> Option<(EntityRef, f32)> {
        // CodeWalker's entity hit test: the bounding sphere, then the archetype box in the
        // entity's space; a box the camera is inside counts only while nothing else is hit, and
        // the smaller of two hits wins, so props are picked over the buildings and ground
        // around them.
        let mut best: Option<(EntityRef, f32, f32)> = None;
        let mut last = None;
        for it in drawn {
            if last == Some(it.entity) {
                continue;
            }
            last = Some(it.entity);
            let Some(e) = self.entity(it.entity) else { continue };
            let oc = e.centre - origin;
            let t = oc.dot(dir);
            if t < 0. && oc.length() > e.radius {
                continue;
            }
            let d2 = oc.dot(oc) - t * t;
            if d2 > e.radius * e.radius {
                continue;
            }
            let inv = e.transform.inverse_affine();
            let o = inv.transform_point(origin);
            let d = inv.transform_dir(dir);
            let Some(hit) = ray_box(o, d, e.local_min, e.local_max) else { continue };
            let take = match best {
                None => true,
                Some((_, _, r)) => hit > 0. && e.radius <= r,
            };
            if take {
                let dist = if hit > 0. { hit } else { best.map_or(0., |b| b.1) };
                best = Some((it.entity, dist, e.radius));
            }
        }
        best.map(|(r, d, _)| (r, d))
    }

    /// Every entity of the map files in use this frame, interiors' included.
    pub(crate) fn each_loaded(&self, mut f: impl FnMut(EntityRef, &EntityInst)) {
        for (&ymap, s) in &self.ymaps {
            let Slot::Ready(d, seen) = s else { continue };
            if *seen != self.frame {
                continue;
            }
            for (i, e) in d.entities.iter().enumerate() {
                f(EntityRef { ymap, index: i as u32 }, e);
            }
            for (&i, inner) in &d.interiors {
                for (k, e) in inner.entities.iter().enumerate() {
                    if let Some(at) = EntityRef::interior(ymap, i, k as u32) {
                        f(at, e);
                    }
                }
            }
        }
    }

    /// The drawn entity whose model's own (embedded) collision a ray hits first, among those
    /// the collision view draws it for, and how far along the ray. That collision is inside
    /// the model file, not a `.ybn`: many custom interiors carry theirs this way.
    pub fn pick_embedded(&self, origin: Vec3, dir: Vec3) -> Option<(EntityRef, f32)> {
        use athanor_formats::map::LodLevel;
        if !self.want_collision || !self.collision_layers[3] {
            return None;
        }
        let known = self.embedded_collision.lock().unwrap_or_else(|e| e.into_inner());
        let r = self.collision_range.min(EMBEDDED_COLLISION_RANGE);
        let mut best: Option<(EntityRef, f32)> = None;
        // Every placement the view draws collision for, by the rule it draws by, whether or
        // not its model is on screen: one behind its LOD, culled, or inside an interior has
        // its collision drawn all the same.
        let mut test = |at: EntityRef, e: &EntityInst| {
            if e.hidden
                || e.is_mlo
                || e.flags & crate::collision::NO_EMBEDDED_COLLISION != 0
                || !matches!(e.lod_level, LodLevel::Hd | LodLevel::OrphanHd)
                || (e.centre - origin).length() - e.radius > r
            {
                return;
            }
            let Some(Some(mesh)) = known.get(&e.archetype) else { return };
            let inv = e.transform.inverse_affine();
            let (o, d) = (inv.transform_point(origin), inv.transform_dir(dir));
            for tri in mesh.as_chunks::<3>().0.iter() {
                let v = |k: usize| Vec3::from_array(tri[k].position);
                if let Some(h) = crate::collision::ray_triangle(o, d, &[v(0), v(1), v(2)])
                    && h > 0.
                    && best.is_none_or(|b| h < b.1)
                {
                    best = Some((at, h));
                }
            }
        };
        self.each_loaded(&mut test);
        best
    }

    /// Every drawn entity a ray hits, in the order clicks at one spot go through them: the
    /// `first` one, which a click there picks, then the rest from the smallest up, and last those whose
    /// box the ray starts inside. Entities laid over each other (two interiors built into one
    /// building, a prop inside a shell) are all reached this way.
    pub fn pick_all(
        &self,
        drawn: &[DrawItem],
        origin: Vec3,
        dir: Vec3,
        first: Option<EntityRef>,
    ) -> Vec<EntityRef> {
        let mut hits: Vec<(bool, f32, f32, EntityRef)> = Vec::new();
        let mut seen: athanor_game::HashSet<EntityRef> = Default::default();
        for it in drawn {
            if !seen.insert(it.entity) {
                continue;
            }
            let Some(e) = self.entity(it.entity) else { continue };
            let oc = e.centre - origin;
            let t = oc.dot(dir);
            if t < 0. && oc.length() > e.radius {
                continue;
            }
            if oc.dot(oc) - t * t > e.radius * e.radius {
                continue;
            }
            let inv = e.transform.inverse_affine();
            let o = inv.transform_point(origin);
            let d = inv.transform_dir(dir);
            let Some(hit) = ray_box(o, d, e.local_min, e.local_max) else { continue };
            hits.push((hit <= 0., e.radius, hit, it.entity));
        }
        hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then(a.2.total_cmp(&b.2)));
        let mut out: Vec<EntityRef> = hits.into_iter().map(|h| h.3).collect();
        if let Some(first) = first
            && let Some(i) = out.iter().position(|&r| r == first)
        {
            out[..=i].rotate_right(1);
        }
        out
    }

    /// The distant lights of the map files in range this frame.
    pub fn distant_lights(&self, out: &mut Vec<crate::gizmo::LineVertex>) {
        for s in self.ymaps.values() {
            if let Slot::Ready(d, seen) = s
                && *seen == self.frame
            {
                out.extend_from_slice(&d.distant_lights);
            }
        }
    }

    /// Vehicles at the car generators within `range` of `p`, as CodeWalker draws them with "Show
    /// car generators": the generator's model, or the infernus when it names none, turned a
    /// quarter right as fragments need. They name no entity, so nothing picks them.
    pub fn car_generators(&self, p: Vec3, range: f32, out: &mut Vec<DrawItem>) {
        const INFERNUS: u32 = 418536135;
        for s in self.ymaps.values() {
            let Slot::Ready(d, seen) = s else { continue };
            if *seen != self.frame {
                continue;
            }
            for (i, it) in d.items.iter().enumerate() {
                let crate::items::ItemData::CarGenerator(c) = it.data else { continue };
                let at = Vec3::from_array(c.position);
                let distance = (at - p).length();
                if distance > range {
                    continue;
                }
                let yaw = c.orient[1].atan2(c.orient[0]) - std::f32::consts::FRAC_PI_2;
                out.push(DrawItem {
                    lights: [0; 4],
                    interior: false,
                    casts_shadow: true,
                    archetype: if c.model != 0 { c.model } else { INFERNUS },
                    transform: Mat4::translation(at.x, at.y, at.z).mul(&Mat4::rotation_z(yaw)),
                    distance,
                    radius: c.perpendicular_length.max(1.),
                    entity: EntityRef { ymap: u32::MAX, index: i as u32 },
                    parent: None,
                    tint: 0,
                });
            }
        }
    }

    /// The map files' timecycle modifier boxes that reach `p` at `hour`, each with its
    /// strength: the box's percentage inside it, fading to nothing over its range outside, as
    /// the game blends them. Boxes whose start and end hours match apply all day.
    pub fn timecycle_zones(&self, p: Vec3, hour: f32, out: &mut Vec<(u32, f32)>) {
        let h = hour.rem_euclid(24.) as u32;
        let start = out.len();
        let mut found: Vec<(f32, u32, f32)> = Vec::new();
        for s in self.ymaps.values() {
            // Only the map files in use this frame: hidden, replaced or idle ones tint nothing.
            let Slot::Ready(d, seen) = s else { continue };
            if *seen != self.frame {
                continue;
            }
            for it in &d.items {
                let crate::items::ItemData::TimeCycleModifier(t) = it.data else { continue };
                if let Some(z) = zone_strength(&t, p, h) {
                    let (lo, hi) = (t.aabb.min, t.aabb.max);
                    let vol = (hi[0] - lo[0]) * (hi[1] - lo[1]) * (hi[2] - lo[2]);
                    found.push((vol, t.name, z));
                }
            }
        }
        // Largest box first, so the smaller, more local ones blend over it, in an order that
        // does not change as map files come and go.
        found.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        out.truncate(start);
        out.extend(found.into_iter().map(|(_, n, z)| (n, z)));
    }

    /// The grass batches of the map files in range this frame that reach `p`: CodeWalker's test,
    /// the batch's box grown by three quarters of its LOD distance times `detail`. Each comes
    /// with its map file and index in it, which name it.
    pub fn grass_near<'a>(
        &'a self,
        p: Vec3,
        detail: f32,
        out: &mut Vec<(u32, u32, &'a crate::assets::GrassData)>,
    ) {
        for (&y, s) in &self.ymaps {
            let Slot::Ready(d, seen) = s else { continue };
            if *seen != self.frame {
                continue;
            }
            for (i, g) in d.grass.iter().enumerate() {
                if g.instances.is_empty() {
                    continue;
                }
                let r = g.lod_dist * detail * 0.75;
                let inside = (0..3).all(|k| {
                    let (lo, hi, c) = (g.min.to_array()[k], g.max.to_array()[k], p.to_array()[k]);
                    c >= lo - r && c <= hi + r
                });
                if inside {
                    out.push((y, i as u32, g));
                }
            }
        }
    }

    /// The items of one kind within `range` of `p`, in map files in range this frame.
    pub fn items_near(
        &self,
        kind: crate::items::ItemKind,
        p: Vec3,
        range: f32,
        out: &mut Vec<(crate::items::ItemRef, crate::items::MapItem)>,
    ) {
        use crate::items::{ItemKind, ItemRef, interior_item, light_item, path_item, water_item};
        // Water quads and path nodes are not in map files: `ymap` is the quad's list index or
        // the node's area.
        if let Some(w) = self.water.as_ref().filter(|_| {
            matches!(kind, ItemKind::WaterQuad | ItemKind::WaterCalming | ItemKind::WaterWave)
        }) {
            let list = match kind {
                ItemKind::WaterQuad => &w.quads,
                ItemKind::WaterCalming => &w.calming,
                _ => &w.waves,
            };
            for (i, q) in list.iter().enumerate() {
                let it = water_item(kind, q);
                let near = |v: f32, a: f32, b: f32| v.clamp(a.min(b), a.max(b));
                let dx = p.x - near(p.x, q.min[0], q.max[0]);
                let dy = p.y - near(p.y, q.min[1], q.max[1]);
                if (dx * dx + dy * dy).sqrt() <= range {
                    out.push((ItemRef { ymap: 0, kind, index: i as u32 }, it));
                }
            }
            return;
        }
        if kind == ItemKind::TrainTrack {
            for (ti, t) in self.trains.iter().flat_map(|t| t.iter().enumerate()) {
                for (ni, (pos, ty)) in t.nodes.iter().enumerate() {
                    if (Vec3::from_array(*pos) - p).length() <= range {
                        out.push((
                            ItemRef { ymap: ti as u32, kind, index: ni as u32 },
                            crate::items::train_item(ti as u32, ni as u32, *pos, *ty),
                        ));
                    }
                }
            }
            return;
        }
        if kind == ItemKind::Collision {
            if let Some(b) = &self.bounds {
                for (i, it) in b.iter().enumerate() {
                    let c = Vec3::new(
                        (it.min[0] + it.max[0]) * 0.5,
                        (it.min[1] + it.max[1]) * 0.5,
                        (it.min[2] + it.max[2]) * 0.5,
                    );
                    let half = (it.max[0] - it.min[0]).max(it.max[1] - it.min[1]) * 0.5;
                    if (c - p).length() - half <= range {
                        out.push((
                            ItemRef { ymap: i as u32, kind, index: 0 },
                            crate::items::collision_item(it),
                        ));
                    }
                }
            }
            return;
        }
        if matches!(kind, ItemKind::EntityExtension | ItemKind::ArchetypeExtension) {
            let arch = kind == ItemKind::ArchetypeExtension;
            for (&ymap, s) in &self.ymaps {
                let Slot::Ready(d, seen) = s else { continue };
                if *seen != self.frame {
                    continue;
                }
                let mut push = |ei: u32, xi: usize, x: &athanor_formats::map::ExtensionDef| {
                    let Some(e) = d.entities.get(ei as usize).filter(|e| !e.hidden) else {
                        return;
                    };
                    let it = crate::items::extension_item(arch, ei, e, xi as u32, x);
                    if xi < 64 && (it.centre - p).length() <= range {
                        out.push((ItemRef { ymap, kind, index: ei << 6 | xi as u32 }, it));
                    }
                };
                if arch {
                    for (ei, e) in d.entities.iter().enumerate() {
                        if (e.centre - p).length() - e.radius > range {
                            continue;
                        }
                        for (xi, x) in self
                            .archetype_extensions
                            .get(&e.archetype)
                            .into_iter()
                            .flatten()
                            .enumerate()
                        {
                            push(ei as u32, xi, x);
                        }
                    }
                } else {
                    let mut last = (u32::MAX, 0usize);
                    for (ei, x) in &d.extensions {
                        let xi = if last.0 == *ei { last.1 + 1 } else { 0 };
                        last = (*ei, xi);
                        push(*ei, xi, x);
                    }
                }
            }
            return;
        }
        if kind == ItemKind::Audio {
            for (fi, (_, list)) in self.audio.iter().flat_map(|a| a.iter().enumerate()) {
                for (i, a) in list.iter().enumerate() {
                    let v = a.hit_volume();
                    if (Vec3::from_array(v.position) - p).length() <= range {
                        out.push((
                            ItemRef { ymap: fi as u32, kind, index: i as u32 },
                            crate::items::audio_item(fi as u32, i as u32, a),
                        ));
                    }
                }
            }
            return;
        }
        if kind == ItemKind::Scenario {
            for (ri, r) in self.scenarios.iter().flat_map(|s| s.iter().enumerate()) {
                if p.x < r.min[0] - range
                    || p.x > r.max[0] + range
                    || p.y < r.min[1] - range
                    || p.y > r.max[1] + range
                {
                    continue;
                }
                for (i, sp) in r.points.iter().enumerate() {
                    if (Vec3::from_array(sp.position) - p).length() <= range
                        && let Some(it) = crate::items::scenario_item(r, ri as u32, i as u32)
                    {
                        out.push((ItemRef { ymap: ri as u32, kind, index: i as u32 }, it));
                    }
                }
            }
            return;
        }
        if kind == ItemKind::ScenarioNode {
            for (ri, r) in self.scenarios.iter().flat_map(|s| s.iter().enumerate()) {
                if p.x < r.min[0] - range
                    || p.x > r.max[0] + range
                    || p.y < r.min[1] - range
                    || p.y > r.max[1] + range
                {
                    continue;
                }
                for (i, n) in r.nodes.iter().enumerate() {
                    if (Vec3::from_array(n.position) - p).length() <= range
                        && let Some(it) = crate::items::scenario_node_item(r, ri as u32, i as u32)
                    {
                        out.push((ItemRef { ymap: ri as u32, kind, index: i as u32 }, it));
                    }
                }
            }
            return;
        }
        if kind == ItemKind::NavMesh {
            for a in &self.navmesh_wanted {
                let Some(Some(m)) = self.navmeshes.get(a) else { continue };
                for i in 0..m.polys.len() as u32 {
                    let Some(it) = crate::items::nav_poly_item(m, i) else { continue };
                    if (it.centre - p).length() <= range {
                        out.push((ItemRef { ymap: *a, kind, index: i }, it));
                    }
                }
            }
            return;
        }
        if matches!(kind, ItemKind::NavPoint | ItemKind::NavPortal) {
            for a in &self.navmesh_wanted {
                let Some(Some(m)) = self.navmeshes.get(a) else { continue };
                let n = if kind == ItemKind::NavPoint { m.points.len() } else { m.portals.len() };
                for i in 0..n as u32 {
                    let Some(it) = crate::items::nav_extra_item(m, kind, i) else { continue };
                    if (it.centre - p).length() <= range {
                        out.push((ItemRef { ymap: *a, kind, index: i }, it));
                    }
                }
            }
            return;
        }
        if kind == ItemKind::Path {
            for (&a, d) in &self.paths {
                let Some(d) = d else { continue };
                for (i, n) in d.nodes.iter().enumerate() {
                    if (Vec3::from_array(n.position) - p).length() <= range {
                        out.push((ItemRef { ymap: a as u32, kind, index: i as u32 }, path_item(n)));
                    }
                }
            }
            return;
        }
        for (&ymap, s) in &self.ymaps {
            let Slot::Ready(d, seen) = s else { continue };
            if *seen != self.frame {
                continue;
            }
            let mut push = |index: usize, it: crate::items::MapItem| {
                if (it.centre - p).length() <= range {
                    out.push((ItemRef { ymap, kind, index: index as u32 }, it));
                }
            };
            match kind {
                ItemKind::LodLight => {
                    for (i, l) in d.distant_lights.iter().enumerate() {
                        if (Vec3::from_array(l.position) - p).length() <= range {
                            push(i, light_item(l.position, l.colour));
                        }
                    }
                }
                ItemKind::Interior => {
                    for (i, e) in d.entities.iter().enumerate().filter(|(_, e)| e.is_mlo) {
                        let t = crate::gizmo::entity_transform(&e.fields, true);
                        push(i, interior_item(i as u32, t.position, t.rotation));
                    }
                }
                _ => {
                    for (i, it) in d.items.iter().filter(|it| it.kind() == kind).enumerate() {
                        push(i, *it);
                    }
                }
            }
        }
    }

    /// Reads, in the background, the archetype extensions of the entities within `range` of `p`.
    pub fn request_archetype_extensions(&mut self, p: Vec3, range: f32) {
        let mut want = Vec::new();
        for s in self.ymaps.values() {
            let Slot::Ready(d, seen) = s else { continue };
            if *seen != self.frame {
                continue;
            }
            for e in d.entities.iter().filter(|e| !e.hidden) {
                if (e.centre - p).length() - e.radius > range {
                    continue;
                }
                if let Some(a) = self.assets.world.archetype(e.archetype)
                    && !self.ytyps_requested.contains(&a.ytyp)
                {
                    want.push(a.ytyp);
                }
            }
        }
        for f in want {
            if !self.can_spawn() {
                break;
            }
            if self.ytyps_requested.insert(f) {
                self.spawn(move |a| Loaded::ArchetypeExtensions(a.load_archetype_extensions(f)));
            }
        }
    }

    /// Replaces a loaded nav mesh cell with an edited one, and has it drawn again.
    pub fn set_navmesh(&mut self, area: u32, m: athanor_formats::navmesh::NavMesh) {
        let tris = crate::navmesh::triangles(&m);
        let m = std::sync::Arc::new(m);
        self.nav_overrides.insert(area, m.clone());
        self.navmeshes.insert(area, Some(m));
        self.injected.push(Loaded::NavMesh(area, None, tris));
    }

    /// A nav mesh cell as loaded or edited, whether or not it is in view.
    pub fn navmesh(&self, area: u32) -> Option<std::sync::Arc<athanor_formats::navmesh::NavMesh>> {
        self.nav_overrides
            .get(&area)
            .cloned()
            .or_else(|| self.navmeshes.get(&area).cloned().flatten())
    }

    /// Forgets the edits of every nav mesh cell, so cells load from their files again.
    pub fn clear_nav_overrides(&mut self) {
        for a in std::mem::take(&mut self.nav_overrides).into_keys() {
            self.navmeshes.remove(&a);
        }
    }

    /// Lets a nav mesh cell be loaded again after the renderer dropped it.
    pub fn forget_navmesh(&mut self, area: u32) {
        self.navmeshes.remove(&area);
    }

    /// Lets a collision file be loaded again after the renderer dropped it.
    pub fn forget_collision(&mut self, name: u32) {
        self.collision_requested.remove(&name);
    }

    /// The water quads, for editing; what is drawn from them is made again.
    pub fn water_mut(&mut self) -> Option<&mut crate::water::Water> {
        self.water_version = self.water_version.wrapping_add(1);
        self.water.as_mut().map(std::sync::Arc::make_mut)
    }

    /// How far a collision file is drawn from where the file read for it puts it: the editor's
    /// move, less what saving already wrote into that file.
    pub fn collision_shift(&self, name: u32) -> Vec3 {
        let Some(&total) = self.collision_offsets.get(&name) else { return Vec3::ZERO };
        let fs = &self.assets.fs;
        let written = fs
            .find(name, athanor_game::FileKind::Ybn)
            .filter(|f| f.is_loose())
            .and_then(|f| self.collision_written.get(std::path::Path::new(&*fs.path(f))))
            .copied()
            .unwrap_or(Vec3::ZERO);
        total - written
    }

    /// A collision file as owned data: the edit of it, or the file as read (with the
    /// editor's move of the whole file applied), kept for a few files.
    pub fn collision_ybn(
        &mut self,
        name: u32,
    ) -> Option<std::sync::Arc<athanor_formats::ybn::Ybn>> {
        if let Some(m) = self.collision_models.get(&name).or(self.collision_peek.get(&name)) {
            return Some(m.clone());
        }
        let fs = &self.assets.fs;
        // Through the resource: a file in an archive is read as its pages, without the
        // header a standalone file starts with, so parsing its bytes as a file found nothing
        // and no part of the game's own collision could be picked.
        if self.collision_unreadable.contains(&name) {
            return None;
        }
        let res = fs.find(name, athanor_game::FileKind::Ybn).and_then(|f| fs.resource(f));
        let Some(mut y) = res.as_ref().and_then(athanor_formats::ybn::Ybn::from_resource) else {
            self.collision_unreadable.insert(name);
            log::warn!(
                target: "athanor::collision",
                "collision file {} could not be read for picking",
                fs.name_of(name).map_or_else(|| format!("{name:#010x}"), str::to_owned)
            );
            return None;
        };
        let s = self.collision_shift(name);
        if s != Vec3::ZERO {
            y.translate(s.to_array());
        }
        if let Some(i) = self.interior_places.iter().find(|i| i.name == name) {
            y.place = crate::items::rows(i.transform);
        }
        if self.collision_peek.len() >= 16 {
            let keep = self.collision_keep;
            self.collision_peek.retain(|n, _| Some(*n) == keep);
        }
        let y = std::sync::Arc::new(y);
        self.collision_peek.insert(name, y.clone());
        Some(y)
    }

    /// Whether a collision file is an interior's, placed in the world by an instance in range.
    pub fn is_interior_collision(&self, name: u32) -> bool {
        self.interior_places.iter().any(|i| i.name == name)
    }

    /// An interior's collision file's own box, placed in the world. The archetype's sphere
    /// will not do: most custom interiors leave their bounds at zero, and a click outside
    /// the few metres that makes around the origin never reached the file.
    fn interior_file_box(&self, name: u32, at: Mat4) -> Option<([f32; 3], [f32; 3])> {
        let fs = &self.assets.fs;
        let res = fs.find(name, athanor_game::FileKind::Ybn).and_then(|f| fs.resource(f))?;
        let b = athanor_formats::bounds::Bound::from_ybn(&res).aabb();
        (b.min[0] <= b.max[0]).then(|| {
            let (lo, hi) =
                athanor_formats::ybn::transform_box(&crate::items::rows(at), b.min, b.max);
            (lo.map(|v| v - 0.5), hi.map(|v| v + 0.5))
        })
    }

    /// Keeps the interiors' collision files where this frame's instances place them: the
    /// first instance in range of each interior, kept while it stays. A file placed anew (its
    /// interior moved, or another instance took over) is read, hit and drawn again.
    fn place_interior_collision(
        &mut self,
        placed: &[(u32, u32, Mat4)],
        boxes: &[([f32; 3], [f32; 3])],
    ) {
        let mut changed = false;
        for (k, &(key, name, transform)) in placed.iter().enumerate() {
            let file_box = || self.interior_file_box(name, transform).unwrap_or(boxes[k]);
            match self.interior_places.iter().position(|i| i.name == name) {
                Some(i) => {
                    let cur = self.interior_places[i];
                    if cur.key == key || placed.iter().any(|q| q.0 == cur.key) {
                        continue;
                    }
                    let (min, max) = file_box();
                    self.interior_places[i] = InteriorPlace { name, key, transform, min, max };
                    self.collision_peek.remove(&name);
                    if let Some(m) = self.collision_models.get_mut(&name) {
                        std::sync::Arc::make_mut(m).place = crate::items::rows(transform);
                    }
                    self.collision_moved.push(name);
                }
                None => {
                    let (min, max) = file_box();
                    self.interior_places.push(InteriorPlace { name, key, transform, min, max });
                    self.collision_peek.remove(&name);
                }
            }
            changed = true;
        }
        if changed {
            self.rebuild_bounds();
        }
    }

    /// Surfaces of the map's static collision inside entity `r`'s box: the collision files
    /// `bounds` places over it (the game's bounds store with the project's files and the
    /// editor's moves, as [`Self::bounds`] holds it), read from their edit when one is being
    /// edited. Interiors' collision is in the interior's own space and not in `bounds`. Each
    /// file with any, by name, the most first.
    pub fn map_collision_files(
        &self,
        r: EntityRef,
        bounds: &[athanor_formats::cachedat::BoundsItem],
    ) -> Option<crate::collision::MapCollision> {
        let e = self.entity(r)?;
        let whole = crate::collision::EntityBox {
            to_local: e.transform.inverse_affine(),
            min: e.local_min,
            max: e.local_max,
        };
        let fs = &self.assets.fs;
        // Where the model's own collision shape is, a little wider: a tree's box takes in
        // everything under its crown, its trunk only what the map bakes in for the trunk.
        let shape = self
            .assets
            .world
            .archetype(e.archetype)
            .and_then(|i| crate::collision::model_bound_box(fs, i))
            .map(|(lo, hi)| {
                let pad = Vec3::new(0.2, 0.2, 0.2);
                crate::collision::EntityBox {
                    to_local: whole.to_local,
                    min: Vec3::from_array(lo) - pad,
                    max: Vec3::from_array(hi) + pad,
                }
            });
        let by_shape = shape.is_some();
        let b = shape.unwrap_or(whole);
        let (lo, hi) = whole.world_aabb();
        let mut files: Vec<(u32, u32)> = Vec::new();
        let mut in_box = 0u32;
        let mut count = |name: u32, n: (u32, u32)| {
            if n.0 > 0 {
                files.push((name, n.0));
            }
            in_box += n.1;
        };
        // Inside an interior: the interior's own collision, placed by its instance.
        if r.interior_parts().is_some()
            && let Some(inst) = self.entity(r.instance())
            && let Some(res) =
                fs.find(inst.archetype, athanor_game::FileKind::Ybn).and_then(|f| fs.resource(f))
        {
            let inner = |b: &crate::collision::EntityBox| crate::collision::EntityBox {
                to_local: b.to_local.mul(&inst.transform),
                min: b.min,
                max: b.max,
            };
            let n = crate::collision::surfaces_inside(&res, [0.; 3], &inner(&b));
            let all = if by_shape {
                crate::collision::surfaces_inside(&res, [0.; 3], &inner(&whole))
            } else {
                n
            };
            count(inst.archetype, (n, all));
        }
        for it in bounds {
            if (0..3).any(|k| it.max[k] < lo[k] || it.min[k] > hi[k]) {
                continue;
            }
            // An interior's file is in its own space, counted above; its edit is in the world.
            if it.layer == crate::collision::INTERIOR_LAYER
                && (r.interior_parts().is_some() || !self.collision_models.contains_key(&it.name))
            {
                continue;
            }
            if let Some(m) = self.collision_models.get(&it.name) {
                let tris = crate::collision::model_mesh(m).0;
                let n = crate::collision::triangles_inside(&tris, &b);
                let all =
                    if by_shape { crate::collision::triangles_inside(&tris, &whole) } else { n };
                count(it.name, (n, all));
                continue;
            }
            let shift = self.collision_shift(it.name).to_array();
            if let Some(res) =
                fs.find(it.name, athanor_game::FileKind::Ybn).and_then(|f| fs.resource(f))
            {
                let n = crate::collision::surfaces_inside(&res, shift, &b);
                let all = if by_shape {
                    crate::collision::surfaces_inside(&res, shift, &whole)
                } else {
                    n
                };
                count(it.name, (n, all));
            }
        }
        files.sort_unstable_by_key(|f| std::cmp::Reverse(f.1));
        Some(crate::collision::MapCollision { files, by_shape, in_box })
    }

    /// [`Self::map_collision_files`] in all.
    pub fn map_collision_inside(
        &self,
        r: EntityRef,
        bounds: &[athanor_formats::cachedat::BoundsItem],
    ) -> Option<u32> {
        self.map_collision_files(r, bounds).map(|f| f.surfaces())
    }

    /// The edit of a collision file, if it is being edited.
    pub fn collision_model(&self, name: u32) -> Option<std::sync::Arc<athanor_formats::ybn::Ybn>> {
        self.collision_models.get(&name).cloned()
    }

    /// Names of the collision files being edited.
    pub fn collision_models(&self) -> impl Iterator<Item = u32> + '_ {
        self.collision_models.keys().copied()
    }

    /// Sets the edit of a collision file, which it is then drawn, hit and saved from; `None`
    /// goes back to the file. The first edit takes in the editor's move of the whole file.
    pub fn set_collision_model(
        &mut self,
        name: u32,
        model: Option<std::sync::Arc<athanor_formats::ybn::Ybn>>,
    ) {
        self.collision_peek.remove(&name);
        match model {
            Some(m) => {
                if !self.collision_models.contains_key(&name) {
                    // The edit holds the move now: the file is drawn where it lies.
                    let s = self.collision_shift(name);
                    if s != Vec3::ZERO
                        && let Some(&total) = self.collision_offsets.get(&name)
                    {
                        let written = total - s;
                        if written == Vec3::ZERO {
                            self.collision_offsets.remove(&name);
                        } else {
                            self.collision_offsets.insert(name, written);
                        }
                    }
                }
                let (lo, hi) = m.world_box();
                self.collision_models.insert(name, m);
                if let Some(list) = self.bounds.as_mut() {
                    for b in std::sync::Arc::make_mut(list).iter_mut().filter(|b| b.name == name) {
                        b.min = lo;
                        b.max = hi;
                    }
                }
            }
            None => {
                self.collision_models.remove(&name);
                self.rebuild_bounds();
            }
        }
        self.collision_moved.push(name);
    }

    /// How far the editor has moved a collision file in all, as held for saving.
    pub fn collision_offset(&self, name: u32) -> Vec3 {
        self.collision_offsets.get(&name).copied().unwrap_or(Vec3::ZERO)
    }

    /// [`Streamer::collision_shift`] of every moved collision file.
    /// The collision files a click can land on: those the view draws now (in range, on a
    /// shown layer), and interiors' files placed by an instance in range.
    pub fn collision_pickable(&self) -> Vec<u32> {
        let Some(b) = &self.bounds else { return Vec::new() };
        let wanted: athanor_game::HashSet<u32> = self.collision_wanted.iter().copied().collect();
        b.iter()
            .filter(|it| {
                wanted.contains(&it.name)
                    || (it.layer == crate::collision::INTERIOR_LAYER
                        && self.interior_places.iter().any(|i| i.name == it.name))
            })
            .map(|it| it.name)
            .collect()
    }

    pub fn collision_shifts(&self) -> HashMap<u32, Vec3> {
        self.collision_offsets.keys().map(|&n| (n, self.collision_shift(n))).collect()
    }

    /// Sets how far the editor has moved a collision file from where the game or the project
    /// holds it.
    pub fn set_collision_offset(&mut self, name: u32, total: Vec3) {
        self.collision_peek.remove(&name);
        let before = self.collision_shift(name);
        if total == Vec3::ZERO {
            self.collision_offsets.remove(&name);
        } else {
            self.collision_offsets.insert(name, total);
        }
        self.collision_moved.push(name);
        self.shift_bounds(name, before);
    }

    /// Notes that a collision file was saved over a project file with a move written in.
    pub fn note_collision_written(&mut self, name: u32, path: std::path::PathBuf, offset: Vec3) {
        self.collision_peek.remove(&name);
        let before = self.collision_shift(name);
        self.collision_written.insert(path, offset);
        self.collision_moved.push(name);
        self.shift_bounds(name, before);
    }

    /// Moves one file's box from where `before` put it to where its shift puts it now: during a
    /// widget drag this runs every frame, so the list is not built again.
    fn shift_bounds(&mut self, name: u32, before: Vec3) {
        let d = (self.collision_shift(name) - before).to_array();
        if d == [0.; 3] {
            return;
        }
        let Some(list) = self.bounds.as_mut() else { return };
        for b in std::sync::Arc::make_mut(list).iter_mut().filter(|b| b.name == name) {
            for k in 0..3 {
                b.min[k] += d[k];
                b.max[k] += d[k];
            }
        }
    }

    /// The collision boxes: the game's, the project's own files in place of the game's of the
    /// same name, each where the editor has moved it.
    fn rebuild_bounds(&mut self) {
        let Some(base) = self.base_bounds.clone() else { return };
        let inner: athanor_game::HashSet<u32> =
            self.interior_places.iter().map(|i| i.name).collect();
        let own: athanor_game::HashSet<u32> =
            self.project_bounds.iter().map(|b| b.name).chain(inner.iter().copied()).collect();
        let mut v: Vec<athanor_formats::cachedat::BoundsItem> =
            Vec::with_capacity(base.len() + self.project_bounds.len() + self.interior_places.len());
        v.extend(base.iter().filter(|b| !own.contains(&b.name)).copied());
        v.extend(self.project_bounds.iter().filter(|b| !inner.contains(&b.name)).copied());
        // Interiors' files last, so the others keep their places in the list.
        v.extend(self.interior_places.iter().map(|i| athanor_formats::cachedat::BoundsItem {
            name: i.name,
            min: i.min,
            max: i.max,
            layer: crate::collision::INTERIOR_LAYER,
        }));
        // Those being edited stay, whatever their map files do.
        v.retain(|b| {
            !self.collision_off.contains(&b.name) || self.collision_models.contains_key(&b.name)
        });
        for b in &mut v {
            if let Some(m) = self.collision_models.get(&b.name) {
                (b.min, b.max) = m.world_box();
                continue;
            }
            if !self.collision_offsets.contains_key(&b.name) {
                continue;
            }
            let s = self.collision_shift(b.name).to_array();
            for k in 0..3 {
                b.min[k] += s[k];
                b.max[k] += s[k];
            }
        }
        self.bounds = Some(std::sync::Arc::new(v));
    }

    /// The collision boxes now, read from the game's cache here if not loaded yet: for rays
    /// against the ground.
    pub fn bounds_now(&mut self) -> std::sync::Arc<Vec<athanor_formats::cachedat::BoundsItem>> {
        self.update_collision_off();
        if self.base_bounds.is_none() {
            let b = crate::collision::bounds_index(&self.assets.fs, &self.assets.world);
            self.base_bounds = Some(std::sync::Arc::new(b));
            self.bounds_requested = true;
            self.rebuild_bounds();
        }
        self.bounds.clone().unwrap_or_default()
    }

    /// Whether a collision file is left out with the map files it belongs to.
    pub fn collision_is_off(&self, name: u32) -> bool {
        self.collision_off.contains(&name) && !self.collision_models.contains_key(&name)
    }

    /// One item by reference, if its map file is loaded.
    pub fn item(&self, r: crate::items::ItemRef) -> Option<crate::items::MapItem> {
        use crate::items::{ItemKind, interior_item, light_item, path_item, water_item};
        match r.kind {
            ItemKind::WaterQuad | ItemKind::WaterCalming | ItemKind::WaterWave => {
                let w = self.water.as_ref()?;
                let list = match r.kind {
                    ItemKind::WaterQuad => &w.quads,
                    ItemKind::WaterCalming => &w.calming,
                    _ => &w.waves,
                };
                return list.get(r.index as usize).map(|q| water_item(r.kind, q));
            }
            ItemKind::Path => {
                let d = self.paths.get(&(r.ymap as u16))?.as_ref()?;
                return d.nodes.get(r.index as usize).map(path_item);
            }
            ItemKind::EntityExtension | ItemKind::ArchetypeExtension => {
                let Slot::Ready(d, _) = self.ymaps.get(&r.ymap)? else { return None };
                let (ei, xi) = (r.index >> 6, (r.index & 63) as usize);
                let e = d.entities.get(ei as usize)?;
                let arch = r.kind == ItemKind::ArchetypeExtension;
                let x = if arch {
                    self.archetype_extensions.get(&e.archetype)?.get(xi)?
                } else {
                    d.extensions.iter().filter(|(i, _)| *i == ei).nth(xi).map(|(_, x)| x)?
                };
                return Some(crate::items::extension_item(arch, ei, e, xi as u32, x));
            }
            ItemKind::Audio => {
                let (_, list) = self.audio.as_ref()?.get(r.ymap as usize)?;
                let a = list.get(r.index as usize)?;
                return Some(crate::items::audio_item(r.ymap, r.index, a));
            }
            ItemKind::Scenario => {
                let reg = self.scenarios.as_ref()?.get(r.ymap as usize)?;
                return crate::items::scenario_item(reg, r.ymap, r.index);
            }
            ItemKind::ScenarioNode => {
                let reg = self.scenarios.as_ref()?.get(r.ymap as usize)?;
                return crate::items::scenario_node_item(reg, r.ymap, r.index);
            }
            ItemKind::NavMesh => {
                let m = self.navmesh(r.ymap)?;
                return crate::items::nav_poly_item(&m, r.index);
            }
            ItemKind::NavPoint | ItemKind::NavPortal => {
                let m = self.navmesh(r.ymap)?;
                return crate::items::nav_extra_item(&m, r.kind, r.index);
            }
            ItemKind::Collision => {
                return self
                    .bounds
                    .as_ref()?
                    .get(r.ymap as usize)
                    .map(crate::items::collision_item);
            }
            ItemKind::CollisionBound | ItemKind::CollisionPoly | ItemKind::CollisionVertex => {
                let y = self.collision_models.get(&r.ymap).or(self.collision_peek.get(&r.ymap))?;
                return crate::items::collision_part_item(r, y);
            }
            _ => {}
        }
        let Slot::Ready(d, _) = self.ymaps.get(&r.ymap)? else { return None };
        let i = r.index as usize;
        match r.kind {
            ItemKind::LodLight => d.distant_lights.get(i).map(|l| light_item(l.position, l.colour)),
            ItemKind::Interior => d.entities.get(i).map(|e| {
                let t = crate::gizmo::entity_transform(&e.fields, true);
                interior_item(r.index, t.position, t.rotation)
            }),
            k => d.items.iter().filter(|it| it.kind() == k).nth(i).copied(),
        }
    }

    /// Every loaded map file's entities, for editors and pickers.
    pub fn loaded(&self) -> impl Iterator<Item = (u32, &YmapData)> {
        self.ymaps.iter().filter_map(|(i, s)| match s {
            Slot::Ready(d, _) => Some((*i, d)),
            _ => None,
        })
    }
}

/// One frame's walk down the LOD tree.
/// Where a map file's entities can be drawn from: the box of their origins, and the farthest
/// any of them draws. The game streams a map file by its streaming extents, which mods often
/// leave wrong; this comes from the entities themselves.
#[derive(Debug, Clone, Copy)]
struct Reach {
    min: [f32; 2],
    max: [f32; 2],
    dist: f32,
}

impl Reach {
    fn of(d: &YmapData) -> Self {
        let mut r = Self { min: [f32::MAX; 2], max: [f32::MIN; 2], dist: 0. };
        for e in &d.entities {
            let o = origin(e);
            r.min = [r.min[0].min(o.x), r.min[1].min(o.y)];
            r.max = [r.max[0].max(o.x), r.max[1].max(o.y)];
            // Interiors are measured from their bounds' surface (see `lod_distance`).
            let far = if e.is_mlo { e.lod_dist + (e.centre - o).length() + e.radius } else { 0. };
            r.dist = r.dist.max(e.lod_dist).max(far);
        }
        r
    }

    /// Whether a camera at `p` can see any of the entities, with the LOD scale and `margin`
    /// metres more. A file with no entities (occluders, lights, car generators) counts by its
    /// items' own tests, so it is always in.
    fn contains(&self, p: Vec3, scale: f32, margin: f32) -> bool {
        if self.min[0] > self.max[0] {
            return true;
        }
        let g = self.dist * scale.max(1.) + margin;
        p.x >= self.min[0] - g
            && p.x <= self.max[0] + g
            && p.y >= self.min[1] - g
            && p.y <= self.max[1] + g
    }
}

/// What the walk reads of the streamer, shared by the threads walking.
#[derive(Clone, Copy)]
struct Tree<'a> {
    ymaps: &'a HashMap<u32, Slot>,
    cross: &'a HashMap<EntityRef, Vec<EntityRef>>,
    mlos: &'a HashMap<u32, Option<std::sync::Arc<crate::assets::MloData>>>,
    filter: &'a Filter,
    world: &'a athanor_game::WorldIndex,
}

impl<'a> Tree<'a> {
    fn entity(self, r: EntityRef) -> Option<&'a EntityInst> {
        let Slot::Ready(d, _) = self.ymaps.get(&r.ymap)? else { return None };
        d.entities.get(r.index as usize)
    }
}

/// The directions from the camera to a sphere: its unit axis, the sine and cosine of its half
/// angle, and how near it comes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Cone {
    axis: Vec3,
    sin: f32,
    cos: f32,
    near: f32,
}

impl Cone {
    /// `None` with the camera inside the sphere, which then covers every direction.
    #[inline]
    fn of(eye: Vec3, c: Vec3, r: f32) -> Option<Self> {
        let v = c - eye;
        let d = v.length();
        if !d.is_finite() || d <= r * 1.001 {
            return None;
        }
        let sin = r / d;
        Some(Self { axis: v * (1. / d), sin, cos: (1. - sin * sin).max(0.).sqrt(), near: d - r })
    }

    /// Whether some direction is in both. Both half angles are under a right angle.
    #[inline]
    fn meets(&self, o: &Self) -> bool {
        self.axis.dot(o.axis) >= self.cos * o.cos - self.sin * o.sin - 1e-5
    }
}

/// What the camera sees of an interior's room through the portals into it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum RoomView {
    Unseen,
    /// Through up to [`ROOM_CONES`] portals.
    Through([Cone; ROOM_CONES], u8),
    All,
}

/// Portals a room is seen through one by one; past that it counts as seen whole.
const ROOM_CONES: usize = 6;

impl RoomView {
    fn cones(&self) -> &[Cone] {
        match self {
            Self::Through(c, n) => &c[..*n as usize],
            _ => &[],
        }
    }

    /// Adds a view through a portal; `None` is of everything. Returns whether it grew.
    fn add(&mut self, c: Option<Cone>) -> bool {
        match (&mut *self, c) {
            (Self::All, _) => false,
            (_, None) => {
                *self = Self::All;
                true
            }
            (Self::Unseen, Some(c)) => {
                *self = Self::Through([c; ROOM_CONES], 1);
                true
            }
            (Self::Through(v, n), Some(c)) => {
                if v[..*n as usize].contains(&c) {
                    return false;
                }
                if *n as usize == ROOM_CONES {
                    *self = Self::All;
                } else {
                    v[*n as usize] = c;
                    *n += 1;
                }
                true
            }
        }
    }

    /// Whether a sphere in the room shows from anywhere within the margin already in `r`:
    /// through one of the portals, and not wholly on the camera's side of it.
    #[inline]
    fn shows(&self, eye: Vec3, c: Vec3, r: f32) -> bool {
        match self {
            Self::Unseen => false,
            Self::All => true,
            Self::Through(..) => {
                let Some(e) = Cone::of(eye, c, r) else { return true };
                let far = (c - eye).length() + r;
                self.cones().iter().any(|p| far >= p.near && p.meets(&e))
            }
        }
    }
}

struct Walk<'a> {
    s: Tree<'a>,
    occ: Option<&'a crate::occlusion::Occlusion>,
    occ_margin: f32,
    /// The view's radians a pixel, 0 when sizes on screen do not follow distance.
    pixel: f32,
    /// Entities left out as smaller than a pixel or so.
    tiny: usize,
    occluded: Vec<u32>,
    interior_far: usize,
    /// Interior entities left out as in rooms not seen through any portal.
    unseen_rooms: usize,
    p: Vec3,
    scale: f32,
    frustum: &'a Frustum,
    out: Vec<DrawItem>,
    want_mlo: Vec<u32>,
    /// Interior instances whose interior has loaded but is not yet placed in the world.
    want_placed: Vec<EntityRef>,
    /// Picked leaves the view culls, when asked for.
    prefetch: Option<Vec<(f32, u32)>>,
    considered: usize,
    interiors: [usize; 3],
    /// The smallest interior room holding the camera: its volume and timecycle modifier.
    room: Option<(f32, u32)>,
}

/// How strongly a timecycle modifier box applies at `p` and whole hour `h`, if at all.
pub fn zone_strength(t: &athanor_formats::map::TimeCycleModifier, p: Vec3, h: u32) -> Option<f32> {
    let [start, end] = t.hours;
    let on = if start == end {
        true
    } else if start < end {
        (start..=end).contains(&h)
    } else {
        h >= start || h <= end
    };
    if !on {
        return None;
    }
    let (lo, hi) = (t.aabb.min, t.aabb.max);
    let d = |i: usize, v: f32| (lo[i] - v).max(v - hi[i]).max(0.);
    let (dx, dy, dz) = (d(0, p.x), d(1, p.y), d(2, p.z));
    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
    let full = (t.percentage / 100.).clamp(0., 1.);
    let s = if dist <= 0. {
        full
    } else if t.range > 0. && dist < t.range {
        full * (1. - dist / t.range)
    } else {
        0.
    };
    (s > 0.).then_some(s)
}

/// Where the LOD distances are measured from: the entity's position.
#[inline]
fn origin(e: &EntityInst) -> Vec3 {
    let t = &e.transform.0;
    Vec3::new(t[0][3], t[1][3], t[2][3])
}

/// The distance an entity's LOD distance is measured against: from its origin, as CodeWalker
/// measures it, except for interiors, which stay while the camera is anywhere inside or near
/// them however far their origin is.
fn lod_distance(e: &EntityInst, p: Vec3) -> f32 {
    let d = (origin(e) - p).length();
    if e.is_mlo { d.min(((e.centre - p).length() - e.radius).max(0.)) } else { d }
}

impl Walk<'_> {
    /// Whether an entity in view is behind the occluders; its archetype is noted if so.
    #[inline]
    fn hidden(&mut self, c: Vec3, r: f32, archetype: u32) -> bool {
        // What is kept around the camera whatever the view stands in the rain's way, seen or not.
        let h = self.occ.is_some_and(|o| o.hidden(c, r, self.occ_margin))
            && !self.frustum.reaches(c, r);
        if h {
            self.occluded.push(archetype);
            // Loaded ahead like what is out of view, so stepping out from behind the
            // occluder finds it.
            if let Some(v) = self.prefetch.as_mut() {
                v.push((((c - self.p).length() - r).max(0.), archetype));
            }
        }
        h
    }

    /// What a camera outside every room of interior `m`, placed by `e`, sees of each, as the
    /// game finds it: the limbo outside whole, then each room through the portals in view from
    /// a room already seen, and of it only what lies in those portals' directions. `None` when
    /// all are drawn: the camera is in a room, or the interior has no portals to go by. Drawn
    /// whole, a FiveM interior built into a game building showed its lit rooms through the
    /// building's own walls and roof, and a street of them drew thousands of props no door or
    /// window showed.
    fn seen_rooms(
        &self,
        m: &crate::assets::MloData,
        e: &EntityInst,
        in_room: bool,
    ) -> Option<Vec<RoomView>> {
        let n = m.room_count as usize;
        if in_room || n <= 1 || m.portals.is_empty() {
            return None;
        }
        let mut seen = vec![RoomView::Unseen; n];
        seen[0] = RoomView::All;
        let scale = e.transform.max_scale();
        // Each portal in view from here, its directions seen from anywhere the camera may move
        // to before the frame is drawn; the inner `None` with the camera in the portal.
        let portals: Vec<(usize, usize, Option<Cone>)> = m
            .portals
            .iter()
            .filter_map(|p| {
                let (a, b) = (p.from as usize, p.to as usize);
                if a >= n || b >= n || a == b {
                    return None;
                }
                let c = e.transform.transform_point(p.centre);
                let r = p.radius * scale + ROOM_PAD;
                if !self.frustum.sphere(c, r)
                    || self.occ.is_some_and(|o| o.hidden(c, r, self.occ_margin))
                {
                    return None;
                }
                let cone = Cone::of(self.p, c, r + self.occ_margin);
                // A doorway a pixel or two across shows nothing.
                if cone.is_some_and(|k| (p.radius * scale) / (k.near + r) < self.pixel) {
                    return None;
                }
                Some((a, b, cone))
            })
            .collect();
        // Every pass passes views on through at least one more portal; chains longer than this
        // show nothing through so many doors in line.
        for _ in 0..8 {
            let mut grew = false;
            for &(a, b, cone) in &portals {
                for (from, to) in [(a, b), (b, a)] {
                    if to == 0 {
                        continue;
                    }
                    let into = match (&seen[from], cone) {
                        (RoomView::Unseen, _) => continue,
                        (RoomView::All, c) => {
                            grew |= seen[to].add(c);
                            continue;
                        }
                        (v @ RoomView::Through(..), c) => (*v, c),
                    };
                    for k in into.0.cones() {
                        // Through both portals: the narrower of the two holds all of it.
                        let through = match into.1 {
                            None => *k,
                            Some(c) if !c.meets(k) => continue,
                            Some(c) if c.sin <= k.sin => c,
                            Some(_) => *k,
                        };
                        grew |= seen[to].add(Some(through));
                    }
                }
            }
            if !grew {
                break;
            }
        }
        Some(seen)
    }

    /// Notes an interior's entity no portal shows. Near ones are kept loaded and loaded ahead,
    /// so the door that opens onto them finds them there.
    #[inline]
    fn behind_walls(&mut self, c: Vec3, r: f32, archetype: u32) {
        self.unseen_rooms += 1;
        let near = ((c - self.p).length() - r).max(0.);
        if near < ROOM_AHEAD {
            self.occluded.push(archetype);
            if let Some(v) = self.prefetch.as_mut() {
                v.push((near, archetype));
            }
        }
    }

    /// Whether bounds are too small on screen to be worth a draw: under `pixels` across from
    /// the nearest the camera may be when the frame is drawn.
    #[inline]
    fn too_small(&mut self, distance: f32, radius: f32, pixels: f32) -> bool {
        let t = 2. * radius < (distance - self.occ_margin) * self.pixel * pixels;
        self.tiny += t as usize;
        t
    }

    /// Whether an interior's entity is past its own LOD distance, as the game leaves the
    /// props of an interior out from afar: a FiveM folder's hundred interiors each drew
    /// every cup and chair from across the map. Measured to its bounds, so a large one stays
    /// while any of it is near.
    #[inline]
    fn past_lod(&mut self, distance: f32, radius: f32, lod: f32) -> bool {
        let far = lod > 0. && distance - radius > lod * self.scale;
        self.interior_far += far as usize;
        far
    }

    fn root(&mut self, y: u32, d: &YmapData, ei: u32) {
        let Some(e) = d.entities.get(ei as usize) else { return };
        let code = lod_code(e.lod_level);
        if let Some(m) = self.s.filter.max_lod
            && (code == 5 || code < m)
        {
            return;
        }
        if lod_distance(e, self.p) <= e.lod_dist * self.scale {
            self.node(EntityRef { ymap: y, index: ei }, d, e, None);
        }
    }

    fn node(&mut self, r: EntityRef, d: &YmapData, e: &EntityInst, parent: Option<EntityRef>) {
        self.considered += 1;
        // Deleted: its children stand on their own, as they do once saved.
        if e.hidden && e.num_children > 0 {
            for &k in d.kids(r.index) {
                self.root(r.ymap, d, k);
            }
            for &c in self.s.cross.get(&r).map_or(&[][..], Vec::as_slice) {
                if let Some(Slot::Ready(cd, _)) = self.s.ymaps.get(&c.ymap) {
                    self.root(c.ymap, cd, c.index);
                }
            }
            return;
        }
        let code = lod_code(e.lod_level);
        let kids_ok = self.s.filter.max_lod.is_none_or(|m| code != 5 && code > m);
        if kids_ok && e.num_children > 0 {
            let own = d.kids(r.index);
            let cross = self.s.cross.get(&r).map_or(&[][..], Vec::as_slice);
            // With every child deleted this level is what the game is left to draw up close.
            let left = own.iter().any(|&k| d.entities.get(k as usize).is_some_and(|c| !c.hidden))
                || cross.iter().any(|&c| self.s.entity(c).is_some_and(|c| !c.hidden));
            if left && own.len() + cross.len() >= e.num_children as usize {
                let near = |c: &EntityInst| lod_distance(c, self.p) <= c.lod_dist * self.scale;
                let go = (origin(e) - self.p).length() <= e.child_lod_dist * self.scale
                    || own.iter().any(|&k| d.entities.get(k as usize).is_some_and(near))
                    || cross.iter().any(|&c| self.s.entity(c).is_some_and(near));
                if go {
                    for &k in own {
                        if let Some(c) = d.entities.get(k as usize) {
                            self.node(EntityRef { ymap: r.ymap, index: k }, d, c, Some(r));
                        }
                    }
                    for &c in cross {
                        if let Some(Slot::Ready(cd, _)) = self.s.ymaps.get(&c.ymap)
                            && let Some(ce) = cd.entities.get(c.index as usize)
                        {
                            self.node(c, cd, ce, Some(r));
                        }
                    }
                    return;
                }
            }
        }
        self.leaf(r, d, e, parent);
    }

    fn leaf(&mut self, r: EntityRef, d: &YmapData, e: &EntityInst, parent: Option<EntityRef>) {
        // Interiors are culled per entity inside, not by their own bounds, which may not cover
        // the rooms.
        if e.hidden || !self.s.filter.shows(e) {
            return;
        }
        let interior = is_interior(self.s.world, e);
        if !interior && !self.frustum.sphere(e.centre, e.radius) {
            if let Some(v) = self.prefetch.as_mut() {
                v.push((((e.centre - self.p).length() - e.radius).max(0.), e.archetype));
            }
            return;
        }
        if !interior {
            let distance = (e.centre - self.p).length();
            if self.too_small(distance, e.radius, TINY)
                || self.hidden(e.centre, e.radius, e.archetype)
            {
                return;
            }
            self.out.push(DrawItem {
                lights: [0; 4],
                interior: false,
                casts_shadow: true,
                archetype: e.archetype,
                transform: e.transform,
                distance,
                radius: e.radius,
                entity: r,
                parent,
                tint: e.tint,
            });
            return;
        }
        if !self.s.filter.interiors {
            return;
        }
        self.interiors[0] += 1;
        let Some(m) = self.s.mlos.get(&e.archetype) else {
            self.want_mlo.push(e.archetype);
            return;
        };
        let Some(m) = m else { return };
        self.interiors[1] += 1;
        // Past every entity's LOD distance the interior draws nothing: left out whole, before
        // its rooms and entities are walked one by one.
        let (rc, rr, rlod) = m.reach;
        if rlod.is_finite() {
            let c = e.transform.transform_point(rc);
            let r = rr * e.transform.max_scale();
            if (c - self.p).length() - r > rlod * self.scale {
                self.interior_far += m.room_of.len();
                return;
            }
        }
        // The room the camera stands in, as the game finds it: its timecycle modifier lights
        // the whole frame. The smallest room holding the camera wins where rooms overlap.
        let mut in_room = false;
        if !m.rooms.is_empty() {
            let lp = e.transform.inverse_affine().transform_point(self.p);
            let within = |lo: Vec3, hi: Vec3, pad: f32| {
                lp.x >= lo.x - pad
                    && lp.y >= lo.y - pad
                    && lp.z >= lo.z - pad
                    && lp.x <= hi.x + pad
                    && lp.y <= hi.y + pad
                    && lp.z <= hi.z + pad
            };
            for room in &m.rooms {
                let (lo, hi) = (room.min, room.max);
                in_room |= within(lo, hi, ROOM_PAD);
                if within(lo, hi, 0.) {
                    let s = hi - lo;
                    let vol = s.x * s.y * s.z;
                    if self.room.is_none_or(|(v, _)| vol < v) {
                        self.room = Some((vol, room.timecycle));
                    }
                }
            }
        }
        let seen = self.seen_rooms(m, e, in_room);
        // With the camera outside, only the limbo (the shell) and unroomed entities cast.
        let shadows = |k: usize| {
            in_room || m.room_of.get(k).is_none_or(|&r| r == 0 || r == crate::assets::NO_ROOM)
        };
        let (eye, pad) = (self.p, self.occ_margin);
        let seen_room = |k: usize, c: Vec3, r: f32| {
            seen.as_ref().is_none_or(|s| {
                let room = m.room_of.get(k).copied().unwrap_or(crate::assets::NO_ROOM);
                s.get(room as usize).is_none_or(|v| v.shows(eye, c, r + pad))
            })
        };
        // From outside, an interior's furnishings go sooner than the map's own.
        let tiny = if in_room { TINY } else { TINY_INSIDE };
        let sets = d.mlo_sets.iter().find(|(i, _)| *i == r.index).map_or(&[][..], |(_, s)| s);
        // Placed in the world: each entity is its own, to pick and move.
        if let Some(placed) = d.interiors.get(&r.index) {
            for (k, (c, set)) in placed.entities.iter().zip(&placed.sets).enumerate() {
                if c.hidden
                    || (*set != 0 && !sets.contains(set))
                    || !self.s.filter.shows(c)
                    || !self.frustum.sphere(c.centre, c.radius)
                {
                    continue;
                }
                if !seen_room(k, c.centre, c.radius) {
                    self.behind_walls(c.centre, c.radius, c.archetype);
                    continue;
                }
                let distance = (c.centre - self.p).length();
                if self.past_lod(distance, c.radius, c.lod_dist)
                    || self.too_small(distance, c.radius, tiny)
                    || self.hidden(c.centre, c.radius, c.archetype)
                {
                    continue;
                }
                self.interiors[2] += 1;
                self.out.push(DrawItem {
                    lights: [0; 4],
                    interior: true,
                    casts_shadow: shadows(k),
                    archetype: c.archetype,
                    transform: c.transform,
                    distance,
                    radius: c.radius,
                    entity: EntityRef::interior(r.ymap, r.index, k as u32).unwrap_or(r),
                    parent: None,
                    tint: c.tint,
                });
            }
            return;
        }
        self.want_placed.push(r);
        let all =
            m.entities.iter().map(|c| (c, true)).chain(
                m.sets.iter().flat_map(|(n, v)| v.iter().map(move |c| (c, sets.contains(n)))),
            );
        for (k, (c, shown)) in all.enumerate() {
            if !shown || !self.s.filter.shows(c) {
                continue;
            }
            let centre = e.transform.transform_point(c.centre);
            let radius = c.radius * e.transform.max_scale();
            if !seen_room(k, centre, radius) {
                self.behind_walls(centre, radius, c.archetype);
                continue;
            }
            if !self.frustum.sphere(centre, radius) {
                continue;
            }
            let distance = (centre - self.p).length();
            if self.past_lod(distance, radius, c.lod_dist)
                || self.too_small(distance, radius, tiny)
                || self.hidden(centre, radius, c.archetype)
            {
                continue;
            }
            self.interiors[2] += 1;
            self.out.push(DrawItem {
                lights: [0; 4],
                interior: true,
                casts_shadow: shadows(k),
                archetype: c.archetype,
                transform: e.transform.mul(&c.transform),
                distance,
                radius,
                entity: r,
                parent: None,
                tint: c.tint,
            });
        }
    }
}

/// The loaders' threads: all cores but two, so the window and render threads keep running while
/// a burst of loads inflates.
/// Run on each streaming thread as it starts: the renderer lowers their priority there, so
/// loading a new area never takes the CPU from the frame or the window.
static WORKER_START: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Sets what each streaming thread runs as it starts. Only the first call counts, and only
/// before the first load.
pub fn set_worker_start(f: fn()) {
    let _ = WORKER_START.set(f);
}

pub(crate) fn pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let n = std::thread::available_parallelism().map_or(4, |n| n.get());
        rayon::ThreadPoolBuilder::new()
            .num_threads(n.saturating_sub(2).max(1))
            .thread_name(|i| format!("stream-{i}"))
            .start_handler(|_| {
                if let Some(f) = WORKER_START.get() {
                    f();
                }
            })
            .build()
            .expect("starting the streaming threads")
    })
}

#[cfg(test)]
mod room_view_tests {
    use super::*;

    #[test]
    fn a_room_shows_only_through_its_portals() {
        let eye = Vec3::ZERO;
        let door = Cone::of(eye, Vec3::new(0., 10., 0.), 1.);
        let mut v = RoomView::Unseen;
        assert!(!v.shows(eye, Vec3::new(0., 12., 0.), 0.5));
        assert!(v.add(door));
        assert!(!v.add(door), "the same portal again adds nothing");
        assert!(v.shows(eye, Vec3::new(0., 15., 0.), 0.5), "straight through the door");
        assert!(v.shows(eye, Vec3::new(2., 15., 0.), 0.8), "at the edge of the door");
        assert!(!v.shows(eye, Vec3::new(8., 15., 0.), 0.5), "beside the door");
        assert!(!v.shows(eye, Vec3::new(0., 5., 0.), 0.5), "in front of the door");
        assert!(v.shows(eye, Vec3::new(0., 5., 0.), 6.), "a shell reaching past the door");
        // In the doorway everything shows.
        assert!(Cone::of(eye, Vec3::new(0., 0.5, 0.), 1.).is_none());
        assert!(v.add(None));
        assert_eq!(v, RoomView::All);
    }

    #[test]
    fn many_portals_show_the_whole_room() {
        let mut v = RoomView::Unseen;
        for k in 0..=ROOM_CONES {
            v.add(Cone::of(Vec3::ZERO, Vec3::new(k as f32 * 5., 50., 0.), 1.));
        }
        assert_eq!(v, RoomView::All);
    }
}

#[cfg(test)]
mod fivem_order_tests {
    #[test]
    fn backups_outside_stream_are_left_out() {
        let base = std::env::temp_dir().join(format!("athanor-stream-{}", std::process::id()));
        let r = base.join("[MLO]").join("res");
        for d in ["stream/sub", "backup", "data"] {
            std::fs::create_dir_all(r.join(d)).unwrap();
        }
        std::fs::write(
            r.join("fxmanifest.lua"),
            "data_file 'DLC_ITYP_REQUEST' 'data/*.ytyp' -- x\n",
        )
        .unwrap();
        let keep = [r.join("stream/sub/a.ydr"), r.join("data/b.ytyp"), base.join("loose.ytd")];
        let drop = [r.join("backup/a.ydr"), r.join("backup/c.ymap"), r.join("d.ytyp")];
        let all: Vec<_> = keep.iter().chain(&drop).cloned().collect();
        let out = super::streamed_only(all);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(out, keep.to_vec());
    }

    #[test]
    fn resources_start_in_name_order_and_loose_files_last() {
        let base = std::env::temp_dir().join(format!("athanor-fivem-{}", std::process::id()));
        let mk = |res: &str| {
            let d = base.join("[MLO]").join(res);
            std::fs::create_dir_all(d.join("stream")).unwrap();
            std::fs::write(d.join("fxmanifest.lua"), "").unwrap();
            d.join("stream").join("shell.ymap")
        };
        let (b, a, c) = (mk("Bravo"), mk("alpha"), mk("charlie"));
        let loose = base.join("loose.ymap");
        let out = super::fivem_order(vec![loose.clone(), c.clone(), b.clone(), a.clone()]);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(out, vec![a, b, c, loose]);
    }

    #[test]
    fn stream_folder_must_be_the_resources_own() {
        let base = std::env::temp_dir().join(format!("athanor-own-{}", std::process::id()));
        let r = base.join("res");
        for d in ["stream", "old/stream"] {
            std::fs::create_dir_all(r.join(d)).unwrap();
        }
        std::fs::write(r.join("fxmanifest.lua"), "").unwrap();
        let keep = r.join("stream/a.ydr");
        let out = super::streamed_only(vec![keep.clone(), r.join("old/stream/a.ydr")]);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(out, vec![keep]);
    }

    #[test]
    fn nested_categories_after_their_parents_resources_and_upper_case_order() {
        let base = std::env::temp_dir().join(format!("athanor-nest-{}", std::process::id()));
        let mk = |res: &str| {
            let d = base.join(res);
            std::fs::create_dir_all(d.join("stream")).unwrap();
            std::fs::write(d.join("fxmanifest.lua"), "").unwrap();
            d.join("stream").join("x.ymap")
        };
        let (a, z, under, inner) =
            (mk("[c]/abc"), mk("[c]/zoo"), mk("[c]/_core"), mk("[c]/[b]/aaa"));
        let out = super::fivem_order(vec![inner.clone(), under.clone(), z.clone(), a.clone()]);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(out, vec![a, z, under, inner]);
    }

    #[test]
    fn manifest_forms() {
        let m = "--[[ data_file 'X' 'no.ytyp' ]]\n\
                 data_file 'DLC_ITYP_REQUEST' 'stream/a.ytyp' -- data_file 'X' 'no2'\n\
                 data_file('DLC_ITYP_REQUEST')('B.ytyp')\n\
                 data_file 'DLC_ITYP_REQUEST' {\n  'c.ytyp',\n  \"d/*.ytyp\"\n}\n\
                 files { 'e.meta' }\n";
        assert_eq!(super::data_file_paths(m), ["stream/a.ytyp", "b.ytyp", "c.ytyp", "d/*.ytyp"]);
    }
}

#[cfg(test)]
mod add_tests {
    use super::*;
    use athanor_formats::drawable::Aabb;

    /// Two map files around the origin, a small scripted one inside a larger plain one.
    fn world() -> Streamer {
        let dir = std::env::temp_dir().join(format!("athanor-add-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("GTA5.exe"), []).unwrap();
        let keys = athanor_crypto::Keys {
            aes: [0; 32],
            ng_keys: vec![[0; 17 * 4]; 101].into_boxed_slice().try_into().unwrap(),
            ng_tables: vec![[[0; 256]; 16]; 17].into_boxed_slice().try_into().unwrap(),
            lut: [0; 256],
            awc: None,
            source: athanor_crypto::KeySource::Executable,
        };
        let fs = athanor_game::GameFs::open(&dir, keys, false).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        let file = fs.set_loose(vec![dir.join("a.ymap")])[0];
        let map = |name: u32, flags: u32, half: f32| {
            let b = Aabb { min: [-half; 3], max: [half; 3] };
            athanor_game::YmapInfo {
                name,
                parent: 0,
                file,
                flags,
                content_flags: 0,
                streaming: b,
                entities: b,
                entity_count: 1,
            }
        };
        let index = athanor_game::WorldIndex {
            ymaps: vec![map(1, 1, 10.), map(2, 0, 100.)],
            ..Default::default()
        };
        let mut s = Streamer::new(Assets::new(fs.into(), index.into()));
        // The editor's own map file lends the entity the game's files need to count.
        let r = crate::Project::default().add(&mut s, 7, Vec3::ZERO, None);
        let e = *s.entity(r).unwrap();
        s.ymaps.remove(&r.ymap);
        for id in [0, 1] {
            let d = YmapData { entities: vec![e], ..Default::default() };
            s.ymaps.insert(id, Slot::Ready(d, s.frame));
        }
        s
    }

    #[test]
    fn a_new_entity_goes_where_it_shows() {
        let mut s = world();
        let mut p = crate::Project::default();
        // Hidden scripted maps are passed over, asked for by name or by place.
        s.filter.scripted = false;
        assert_eq!(p.add(&mut s, 7, Vec3::ZERO, None).ymap, 1);
        assert_eq!(p.add(&mut s, 7, Vec3::ZERO, Some(0)).ymap, 1);
        // Shown, the smaller one is taken, as before.
        s.filter.scripted = true;
        assert_eq!(p.add(&mut s, 7, Vec3::ZERO, None).ymap, 0);
        // One not walked last frame is not drawn either.
        s.frame += 1;
        let own = p.add(&mut s, 7, Vec3::ZERO, None);
        assert!(own.ymap > 1);
        assert!(s.entity(own).unwrap().lod_dist > 0.);
        // The next one beside it stays in the same new file.
        if let Some(Slot::Ready(_, seen)) = s.ymaps.get_mut(&own.ymap) {
            *seen = s.frame;
        }
        assert_eq!(p.add(&mut s, 7, Vec3::ZERO, Some(own.ymap)).ymap, own.ymap);
    }
}
