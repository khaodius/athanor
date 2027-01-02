//! Loading what the world shows, on worker threads: map files into entity lists, archetypes into
//! converted meshes, texture dictionaries into upload-ready textures.

use std::sync::Arc;

use athanor_formats::drawable::{Drawable, DrawableDictionary, Lod};
use athanor_formats::fragment::Fragment;
use athanor_formats::map::{EntityFields, LodLevel, MapData};
use athanor_formats::texture::TextureDictionary;
use athanor_game::{FileKind, GameFs, WorldIndex};

use crate::math::{Mat4, Vec3};
use crate::mesh::{Mesh, convert};
use crate::texture::TextureData;

/// Loading settings.
#[derive(Debug, Clone, Copy)]
pub struct LoadOptions {
    /// Largest texture edge kept; bigger mips are dropped at load.
    pub max_texture: u32,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self { max_texture: 2048 }
    }
}

/// The game and its index, shared by every loader.
#[derive(Clone)]
pub struct Assets {
    pub fs: Arc<GameFs>,
    pub world: Arc<WorldIndex>,
    pub options: LoadOptions,
    /// Load every LOD of a drawable, not only the highest it has; read at each load.
    pub all_lods: Arc<std::sync::atomic::AtomicBool>,
    /// A project's loose map files, by the id they are drawn under.
    pub project_ymaps: Arc<athanor_game::HashMap<u32, athanor_game::FileRef>>,
    /// Models and texture dictionaries read before, kept in system memory.
    pub ram: Arc<crate::ramcache::RamCache>,
    /// Clip dictionaries' texture coordinate clips, by dictionary, read once each.
    pub uv_clips: Arc<std::sync::Mutex<athanor_game::HashMap<u32, UvClips>>>,
    /// The parents `vehicles.meta` gives vehicles' texture dictionaries, read when traffic first
    /// loads one.
    pub vehicle_txds: Arc<std::sync::OnceLock<athanor_game::HashMap<u32, u32>>>,
}

/// A clip dictionary's texture coordinate clips, by clip hash, sorted.
pub type UvClips = Arc<Vec<(u32, Arc<athanor_formats::clip::UvClip>)>>;

/// A placed entity, resolved against its archetype.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EntityInst {
    pub archetype: u32,
    pub transform: Mat4,
    /// Bounding sphere in the world.
    pub centre: Vec3,
    pub radius: f32,
    pub lod_dist: f32,
    pub child_lod_dist: f32,
    pub num_children: u32,
    pub lod_level: LodLevel,
    pub parent_index: i32,
    pub flags: u32,
    pub guid: u32,
    /// The fields as stored, for editing and saving.
    pub fields: EntityFields,
    /// An interior instance, whose stored rotation is used as is.
    pub is_mlo: bool,
    /// The archetype's box, in the entity's own space.
    pub local_min: Vec3,
    pub local_max: Vec3,
    /// Deleted in the editor: kept in the list so indices stay stable, never drawn.
    pub hidden: bool,
    /// The hours a time archetype shows, one bit per hour; `None` for always.
    pub timed: Option<u32>,
    /// A shadow or reflection proxy, which CodeWalker hides unless asked.
    pub proxy: bool,
    /// The tint palette row its tinted shaders use.
    pub tint: u8,
}

/// Entity flag values of reflection and water proxies, as CodeWalker lists them.
const PROXY_FLAGS: [u32; 6] = [135790592, 135790593, 672661504, 536870912, 35127296, 39321602];

/// The entity flags that keep a model out of the main view: only in shadows (23), only in
/// reflections (25), only in water reflections (27). CodeWalker's list has whole values with
/// these set; a custom interior's reflection shell carries flag 25 alone, and drew as a black
/// box around the building. Flag 29 (only in mirrors) is left to that list: custom interiors
/// set it on their mirrors, which are to be seen and picked.
const PROXY_BITS: u32 = 1 << 23 | 1 << 25 | 1 << 27;

/// Whether an entity stands only in shadows or reflections, by its archetype's and own flags.
fn is_proxy(archetype_flags: u32, flags: u32) -> bool {
    archetype_flags & 2048 != 0 || flags & PROXY_BITS != 0 || PROXY_FLAGS.contains(&flags)
}

impl EntityInst {
    /// Rebuilds the placement from edited fields.
    pub fn apply(&mut self, f: EntityFields, world: &WorldIndex) {
        let arch = world.archetype(f.archetype);
        let s = Vec3::new(f.scale_xy, f.scale_xy, f.scale_z);
        let s = if s.x == 0. || s.z == 0. { Vec3::new(1., 1., 1.) } else { s };
        let [x, y, z, w] = f.rotation;
        let q = if self.is_mlo { [x, y, z, w] } else { [x, y, z, -w] };
        let t = Mat4::from_trs(Vec3::from_array(f.position), q, s);
        let (c, r) = arch.map_or(([0.; 3], 10.), |a| (a.sphere_centre, a.sphere_radius));
        let (mn, mx) = arch.map_or(([-1.; 3], [1.; 3]), |a| (a.aabb.min, a.aabb.max));
        self.archetype = f.archetype;
        self.transform = t;
        self.timed = arch
            .filter(|a| a.kind == athanor_formats::map::ArchetypeKind::Time)
            .map(|a| a.time_flags);
        self.proxy = is_proxy(arch.map_or(0, |a| a.flags), f.flags);
        self.centre = t.transform_point(Vec3::from_array(c));
        self.radius = r * t.max_scale();
        self.local_min = Vec3::from_array(mn);
        self.local_max = Vec3::from_array(mx);
        if f.lod_dist > 0. {
            self.lod_dist = f.lod_dist;
        }
        self.child_lod_dist = f.child_lod_dist;
        self.flags = f.flags;
        self.fields = f;
    }
}

/// A loaded map file.
#[derive(Debug, Clone, Default)]
pub struct YmapData {
    pub entities: Vec<EntityInst>,
    /// The parent map file's name hash (`CMapData.parent`), 0 for none: the file holding the
    /// LODs this one's entities hang from.
    pub parent: u32,
    /// Distant LOD lights: the coronas of street and building lights seen from afar at night.
    /// The colour is RGBA with the intensity in alpha.
    pub distant_lights: Vec<crate::gizmo::LineVertex>,
    /// Time cycle modifiers, car generators, grass batches and box occluders.
    pub items: Vec<crate::items::MapItem>,
    /// Entity extensions: the entity's index and the extension.
    pub extensions: Vec<(u32, athanor_formats::map::ExtensionDef)>,
    /// The LOD tree within this file, as CodeWalker builds it: entities with no parent here...
    pub lod_roots: Vec<u32>,
    /// ...each entity's children here, as `lod_kids[lod_kid_start[i]..lod_kid_start[i + 1]]`...
    pub lod_kid_start: Vec<u32>,
    pub lod_kids: Vec<u32>,
    /// ...and roots whose parent is in the parent map file: the entity and the parent's index.
    pub lod_in_parent: Vec<(u32, u32)>,
    /// Interior instances' default entity sets, by entity index.
    pub mlo_sets: Vec<(u32, Vec<u32>)>,
    /// Grass batches, drawn instanced as CodeWalker does.
    pub grass: Vec<GrassData>,
    /// Interior instances' entities placed in the world, by instance index, made once their
    /// interior has loaded: each can then be picked and moved on its own.
    pub interiors: athanor_game::HashMap<u32, Interior>,
    /// Its occluders as triangles, made from `items` when first wanted; cleared when an item
    /// changes.
    pub occluders: std::sync::OnceLock<crate::occlusion::Occluders>,
    /// Each occlusion mesh's flags, by its index in the file, as read.
    pub occlude_flags: Vec<u32>,
}

/// An interior instance's entities in the world, in [`MloData`] order: its own entities, then
/// every entity set's.
#[derive(Debug, Clone, Default)]
pub struct Interior {
    pub entities: Vec<EntityInst>,
    /// The entity set each belongs to; 0 for the interior's own.
    pub sets: Vec<u32>,
}

impl Interior {
    /// The interior `m` placed by its instance `inst`.
    pub fn place(inst: &EntityInst, m: &MloData, world: &WorldIndex) -> Self {
        let mut out = Self::default();
        let all = m
            .entities
            .iter()
            .map(|c| (c, 0))
            .chain(m.sets.iter().flat_map(|(n, v)| v.iter().map(move |c| (c, *n))));
        for (c, set) in all {
            let mut e = *c;
            e.apply(child_world_fields(inst, c.fields), world);
            e.lod_dist = c.lod_dist;
            out.entities.push(e);
            out.sets.push(set);
        }
        out
    }
}

impl MloData {
    /// An interior's contents placed in its own space, as the world draws them.
    pub fn build(c: &athanor_formats::mlo::MloContents, world: &WorldIndex) -> Self {
        let inst = |e: &athanor_formats::mlo::MloEntity| {
            let f = e.fields;
            let arch = world.archetype(f.archetype);
            let lod_dist =
                if f.lod_dist > 0. { f.lod_dist } else { arch.map_or(100., |a| a.lod_dist) };
            let mut i = EntityInst {
                archetype: f.archetype,
                transform: Mat4::IDENTITY,
                centre: Vec3::ZERO,
                radius: 0.,
                lod_dist,
                child_lod_dist: f.child_lod_dist,
                num_children: 0,
                lod_level: e.lod_level,
                is_mlo: false,
                parent_index: -1,
                flags: f.flags,
                guid: e.guid,
                fields: f,
                local_min: Vec3::ZERO,
                local_max: Vec3::ZERO,
                hidden: false,
                timed: None,
                proxy: false,
                tint: e.tint as u8,
            };
            i.apply(f, world);
            i.lod_dist = lod_dist;
            i
        };
        let entities: Vec<EntityInst> = c.entities.iter().map(inst).collect();
        // Rooms' attached objects index the own entities; room 0 is the limbo outside.
        let mut room_of = vec![NO_ROOM; entities.len()];
        for (ri, room) in c.rooms.iter().enumerate() {
            for &k in &room.attached {
                if let Some(o) = room_of.get_mut(k as usize) {
                    *o = ri as u32;
                }
            }
        }
        let sets: Vec<(u32, Vec<EntityInst>)> = c
            .sets
            .iter()
            .map(|s| {
                let v: Vec<EntityInst> = s.entities.iter().map(inst).collect();
                let mut rooms = s.locations.iter().copied();
                room_of.extend((0..v.len()).map(|_| rooms.next().unwrap_or(NO_ROOM)));
                (s.name, v)
            })
            .collect();
        let rooms = c
            .rooms
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(i, r)| {
                let (min, max) = (Vec3::from_array(r.bb_min), Vec3::from_array(r.bb_max));
                let ok = min.x <= max.x && min.y <= max.y && min.z <= max.z;
                ok.then_some(Room { min, max, timecycle: r.timecycle, index: i as u32 })
            })
            .collect();
        let portals = c
            .portals
            .iter()
            .filter_map(|p| {
                let pts: Vec<Vec3> = p
                    .corners
                    .iter()
                    .map(|c| Vec3::from_array(*c))
                    .filter(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite())
                    .collect();
                if pts.is_empty() {
                    return None;
                }
                let centre = pts.iter().fold(Vec3::ZERO, |a, v| a + *v) * (1. / pts.len() as f32);
                let radius = pts.iter().map(|v| (*v - centre).length()).fold(0f32, f32::max);
                Some(Portal { from: p.room_from, to: p.room_to, centre, radius })
            })
            .collect();
        let room_count = c.rooms.len() as u32;
        let reach = reach_of(entities.iter().chain(sets.iter().flat_map(|(_, v)| v)));
        MloData { entities, sets, rooms, room_of, room_count, portals, reach }
    }

    /// An entity by its index in [`Interior`] order.
    pub fn child_mut(&mut self, k: usize) -> Option<&mut EntityInst> {
        let n = self.entities.len();
        if k < n {
            return self.entities.get_mut(k);
        }
        self.sets.iter_mut().flat_map(|(_, v)| v.iter_mut()).nth(k - n)
    }
}

/// An interior entity's fields in the world, from its fields in the interior's own space.
/// Stored rotations are inverted, except the interior instance's own.
pub fn child_world_fields(inst: &EntityInst, f: EntityFields) -> EntityFields {
    use crate::math::{quat_conj, quat_mul};
    let mut w = f;
    w.position = inst.transform.transform_point(Vec3::from_array(f.position)).to_array();
    let q = quat_mul(inst.fields.rotation, quat_conj(f.rotation));
    w.rotation = quat_conj(q);
    w
}

/// The inverse of [`child_world_fields`]: world fields back into the interior's space.
pub fn child_local_fields(inst: &EntityInst, f: EntityFields) -> EntityFields {
    use crate::math::{quat_conj, quat_mul};
    let mut l = f;
    l.position =
        inst.transform.inverse_affine().transform_point(Vec3::from_array(f.position)).to_array();
    let q = quat_mul(quat_conj(inst.fields.rotation), quat_conj(f.rotation));
    l.rotation = quat_conj(q);
    l
}

/// One grass batch: an archetype placed many times within a box.
#[derive(Debug, Clone, PartialEq)]
pub struct GrassData {
    pub archetype: u32,
    pub min: Vec3,
    pub max: Vec3,
    /// Smallest and largest scale, and the random part.
    pub scale_range: [f32; 3],
    pub lod_dist: f32,
    /// As stored; see [`athanor_formats::map::GrassBatch::raw_instances`].
    pub instances: Arc<[[u32; 4]]>,
    /// Bumped by each edit, so drawn copies of the instances are made again.
    pub version: u32,
}

impl GrassData {
    pub fn from_fields(g: &athanor_formats::map_write::GrassBatchFields, version: u32) -> Self {
        Self {
            archetype: g.archetype,
            min: Vec3::from_array(g.min),
            max: Vec3::from_array(g.max),
            scale_range: g.scale_range,
            lod_dist: g.lod_dist as f32,
            instances: g.instances.as_slice().into(),
            version,
        }
    }
}

/// An interior archetype's contents, placed in the interior's own space.
#[derive(Debug, Clone, Default)]
pub struct MloData {
    pub entities: Vec<EntityInst>,
    /// Entity sets by name, shown when an instance lists them.
    pub sets: Vec<(u32, Vec<EntityInst>)>,
    /// The rooms past the first (the limbo outside every room), in the interior's space.
    pub rooms: Vec<Room>,
    /// Each entity's room, in [`Interior`] order: 0 the limbo outside every room (often the
    /// whole shell, inside walls included, so it is lit as the interior), [`NO_ROOM`] for none.
    pub room_of: Vec<u32>,
    /// How many rooms the interior has, the limbo included.
    pub room_count: u32,
    /// The portals between rooms, in the interior's space.
    pub portals: Vec<Portal>,
    /// A sphere around every entity, sets included, in the interior's space, and the largest
    /// LOD distance among them (infinite when any has none): past that, none of it draws.
    pub reach: (Vec3, f32, f32),
}

/// [`MloData::reach`] of a set of entities.
fn reach_of<'a>(all: impl Iterator<Item = &'a EntityInst> + Clone) -> (Vec3, f32, f32) {
    let n = all.clone().count();
    if n == 0 {
        return (Vec3::ZERO, 0., 0.);
    }
    let c = all.clone().fold(Vec3::ZERO, |a, e| a + e.centre) * (1. / n as f32);
    let r = all.clone().map(|e| (e.centre - c).length() + e.radius).fold(0f32, f32::max);
    let lod =
        all.map(|e| if e.lod_dist > 0. { e.lod_dist } else { f32::INFINITY }).fold(0f32, f32::max);
    (c, r, lod)
}

/// [`MloData::room_of`] for an entity no room lists.
pub const NO_ROOM: u32 = u32::MAX;

/// A portal between two rooms: a door or window, through which one is seen from the other.
#[derive(Debug, Clone, Copy)]
pub struct Portal {
    pub from: u32,
    pub to: u32,
    pub centre: Vec3,
    pub radius: f32,
}

/// An interior room's bounds and the timecycle modifier that lights the frame while the camera
/// is in it.
#[derive(Debug, Clone, Copy)]
pub struct Room {
    pub min: Vec3,
    pub max: Vec3,
    /// The modifier's name hash, 0 for none.
    pub timecycle: u32,
    /// Its index among the interior's rooms, the limbo being 0.
    pub index: u32,
}

impl YmapData {
    /// Builds the LOD links from the entities' parent indices, as CodeWalker does: a parent in
    /// this file must be at a coarser level, and entities flagged as having their LOD in the
    /// parent file (or whose parent here is unusable) link to the parent file instead.
    pub fn link_lods(&mut self, has_parent_file: bool) {
        let n = self.entities.len();
        let code = |e: &EntityInst| crate::stream::lod_code(e.lod_level);
        let mut parent = vec![u32::MAX; n];
        self.lod_roots.clear();
        self.lod_in_parent.clear();
        for (i, e) in self.entities.iter().enumerate() {
            let pi = e.parent_index;
            let own = pi >= 0 && (pi as usize) < n && e.flags & 8 == 0 && {
                let (pc, c) = (code(&self.entities[pi as usize]), code(e));
                !(pc <= c || (pc == 5 && c != 5))
            };
            if own {
                parent[i] = pi as u32;
            } else if pi >= 0 && has_parent_file {
                self.lod_in_parent.push((i as u32, pi as u32));
            } else {
                self.lod_roots.push(i as u32);
            }
        }
        let mut count = vec![0u32; n + 1];
        for &p in parent.iter().filter(|&&p| p != u32::MAX) {
            count[p as usize + 1] += 1;
        }
        for i in 0..n {
            count[i + 1] += count[i];
        }
        let mut next = count.clone();
        self.lod_kids = vec![0; count[n] as usize];
        for (i, &p) in parent.iter().enumerate() {
            if p != u32::MAX {
                self.lod_kids[next[p as usize] as usize] = i as u32;
                next[p as usize] += 1;
            }
        }
        self.lod_kid_start = count;
    }

    /// An entity's children within this file.
    pub fn kids(&self, i: u32) -> &[u32] {
        let i = i as usize;
        match (self.lod_kid_start.get(i), self.lod_kid_start.get(i + 1)) {
            (Some(&a), Some(&b)) => &self.lod_kids[a as usize..b as usize],
            _ => &[],
        }
    }
}

/// An archetype's model: up to four LOD meshes and the textures embedded with them.
#[derive(Debug, Clone, Default)]
pub struct ModelData {
    pub archetype: u32,
    pub lods: [Option<Mesh>; 4],
    pub lod_dist: [f32; 4],
    pub embedded: Vec<(u32, TextureData)>,
    /// The archetype's texture dictionary, for textures not embedded.
    pub txd: u32,
    /// Dictionaries searched for textures not embedded: the archetype's, then its parents.
    pub sd_chain: Vec<u32>,
    /// HD dictionaries searched first when near: the asset's own (HD versions of embedded
    /// textures), the archetype dictionary's, then its parents'.
    pub hd_chain: Vec<u32>,
    /// Distance within which HD textures are used.
    pub hd_dist: f32,
    /// The drawable's own lights, in its space.
    pub lights: Vec<crate::lights::LightDef>,
    /// The skeleton's bones placed in the drawable (three rows each) and their parents, for the
    /// skeleton overlay.
    pub bones: Vec<([[f32; 4]; 3], Option<u16>)>,
    /// The clips that move parts' texture coordinates, by [`crate::mesh::Part::uv_anim`].
    pub uv_clips: Vec<(u32, Arc<athanor_formats::clip::UvClip>)>,
}

impl ModelData {
    /// The mesh to draw at a distance: the drawable's own LOD thresholds, falling back to the
    /// nearest LOD that exists.
    pub fn mesh_for(&self, distance: f32) -> Option<&Mesh> {
        let mut pick = None;
        for (i, m) in self.lods.iter().enumerate() {
            if m.is_none() {
                continue;
            }
            pick = Some(i);
            if distance <= self.lod_dist[i] {
                break;
            }
        }
        pick.and_then(|i| self.lods[i].as_ref())
    }

    pub fn byte_size(&self) -> usize {
        self.lods.iter().flatten().map(Mesh::byte_size).sum::<usize>()
            + self.embedded.iter().map(|(_, t)| t.byte_size()).sum::<usize>()
    }
}

impl Assets {
    pub fn new(fs: Arc<GameFs>, world: Arc<WorldIndex>) -> Self {
        Self {
            fs,
            world,
            options: LoadOptions::default(),
            all_lods: Default::default(),
            project_ymaps: Default::default(),
            ram: Default::default(),
            uv_clips: Default::default(),
            vehicle_txds: Default::default(),
        }
    }

    /// A clip dictionary's texture coordinate clips, read on first use.
    pub fn uv_clips(&self, dict: u32) -> UvClips {
        if let Some(c) = self.uv_clips.lock().unwrap_or_else(|e| e.into_inner()).get(&dict) {
            return c.clone();
        }
        let mut v: Vec<(u32, Arc<athanor_formats::clip::UvClip>)> = self
            .fs
            .find(dict, FileKind::Ycd)
            .and_then(|f| self.fs.resource(f))
            .map(|res| {
                athanor_formats::clip::uv_clips(&res)
                    .into_iter()
                    .map(|(h, c)| (h, Arc::new(c)))
                    .collect()
            })
            .unwrap_or_default();
        v.sort_unstable_by_key(|(h, _)| *h);
        let v = Arc::new(v);
        self.uv_clips.lock().unwrap_or_else(|e| e.into_inner()).insert(dict, v.clone());
        v
    }

    /// The file a drawn map file reads from: a project's loose file, or the game's.
    pub fn ymap_file(&self, id: u32) -> Option<athanor_game::FileRef> {
        self.project_ymaps
            .get(&id)
            .copied()
            .or_else(|| self.world.ymaps.get(id as usize).map(|y| y.file))
    }

    /// The entities of map file `index` (into [`WorldIndex::ymaps`]).
    pub fn load_ymap(&self, index: usize) -> Option<YmapData> {
        let info = self.world.ymaps.get(index)?;
        self.load_ymap_file(self.ymap_file(index as u32)?, info.parent != 0)
    }

    /// The entities of a map file; `has_parent` when its LOD parents are in another file.
    pub fn load_ymap_file(
        &self,
        file: athanor_game::FileRef,
        has_parent: bool,
    ) -> Option<YmapData> {
        let res = self.fs.resource(file)?;
        let m = MapData::from_ymap(&res)?;
        let mut entities = Vec::with_capacity(m.entity_count());
        let mut extensions = Vec::new();
        let mut mlo_sets = Vec::new();
        for (ei, e) in m.entities().enumerate() {
            if e.is_mlo() {
                let sets: Vec<u32> = e.mlo_default_entity_sets().collect();
                if !sets.is_empty() {
                    mlo_sets.push((ei as u32, sets));
                }
            }
            extensions.extend(
                e.extensions().map(|x| (ei as u32, athanor_formats::map::ExtensionDef::read(x))),
            );
            let arch = self.world.archetype(e.archetype());
            let lod_dist =
                if e.lod_dist() > 0. { e.lod_dist() } else { arch.map_or(100., |a| a.lod_dist) };
            let mut inst = EntityInst {
                archetype: e.archetype(),
                transform: Mat4::IDENTITY,
                centre: Vec3::ZERO,
                radius: 0.,
                lod_dist,
                child_lod_dist: e.child_lod_dist(),
                num_children: e.num_children(),
                lod_level: e.lod_level(),
                is_mlo: e.is_mlo(),
                parent_index: e.parent_index(),
                flags: e.flags(),
                guid: e.guid(),
                fields: e.fields(),
                local_min: Vec3::ZERO,
                local_max: Vec3::ZERO,
                hidden: false,
                timed: None,
                proxy: false,
                tint: e.tint() as u8,
            };
            inst.apply(e.fields(), &self.world);
            inst.lod_dist = lod_dist;
            entities.push(inst);
        }
        // CDistantLODLight: positions at 8 (float3s), colours at 24 as 0xIIRRGGBB.
        let dl = m.distant_lod_lights();
        let pos = dl.array_bytes(8, 12);
        let distant_lights = pos
            .as_chunks::<12>()
            .0
            .iter()
            .zip(dl.u32s(24))
            .map(|(p, c)| {
                let f = |i: usize| f32::from_le_bytes(p[i..i + 4].try_into().unwrap());
                let [b, g, r, i] = c.to_le_bytes();
                crate::gizmo::LineVertex {
                    position: [f(0), f(4), f(8)],
                    colour: crate::gizmo::rgba(r, g, b, i),
                }
            })
            .collect();
        let items = crate::items::map_items(&m);
        let occlude_flags = m.occlude_model_fields().map(|o| o.flags).collect();
        // Every batch, empty ones too, so indices match the file's and the editor's.
        let grass = m
            .grass_batches()
            .map(|g| {
                let bb = g.aabb();
                GrassData {
                    archetype: g.archetype(),
                    min: Vec3::from_array(bb.min),
                    max: Vec3::from_array(bb.max),
                    scale_range: g.scale_range(),
                    lod_dist: g.lod_dist() as f32,
                    instances: g.raw_instances().collect(),
                    version: 0,
                }
            })
            .collect();
        let mut d = YmapData {
            entities,
            parent: m.parent(),
            distant_lights,
            items,
            extensions,
            mlo_sets,
            grass,
            occlude_flags,
            ..Default::default()
        };
        d.link_lods(has_parent);
        Some(d)
    }

    /// An interior archetype's entities and entity sets, in its own space.
    pub fn load_mlo(&self, archetype: u32) -> Option<MloData> {
        Some(MloData::build(&self.read_mlo(archetype)?, &self.world))
    }

    /// An interior archetype's contents as its `.ytyp` holds them, for editing.
    pub fn read_mlo(&self, archetype: u32) -> Option<athanor_formats::mlo::MloContents> {
        let f = *self.world.mlo.get(&archetype)?;
        let res = self.fs.resource(f)?;
        let t = athanor_formats::map::MapTypes::from_ytyp(&res)?;
        let mlo = t.archetypes().find(|a| a.name() == archetype)?.mlo()?;
        Some(athanor_formats::mlo::MloContents::read(&mlo))
    }

    /// Why [`load_mlo`](Self::load_mlo) found no interior for an archetype, for the log.
    pub fn mlo_failure(&self, archetype: u32) -> String {
        let name =
            self.fs.name_of(archetype).map_or_else(|| format!("{archetype:#010x}"), str::to_owned);
        let Some(&f) = self.world.mlo.get(&archetype) else {
            return match self.world.archetype(archetype) {
                Some(a) => format!(
                    "{name}: {} defines it as a plain model, not an interior (an MLO archetype)",
                    self.fs.name(a.ytyp)
                ),
                None => format!(
                    "{name}: no loaded .ytyp defines it (missing, escrowed or outside a stream folder)"
                ),
            };
        };
        let file = self.fs.name(f).into_owned();
        let Some(res) = self.fs.resource(f) else {
            return format!("{name}: its .ytyp {file} could not be read or decrypted");
        };
        let Some(t) = athanor_formats::map::MapTypes::from_ytyp(&res) else {
            return format!("{name}: its .ytyp {file} could not be parsed");
        };
        match t.archetypes().find(|a| a.name() == archetype) {
            None => format!("{name}: not found in {file}"),
            Some(a) if a.mlo().is_none() => {
                format!("{name}: {file} defines it, but its interior data is unreadable")
            }
            Some(_) => format!("{name}: read from {file} on a second try"),
        }
    }

    /// The extensions of every archetype in a `.ytyp` that has any.
    pub fn load_archetype_extensions(
        &self,
        ytyp: athanor_game::FileRef,
    ) -> Vec<(u32, Vec<athanor_formats::map::ExtensionDef>)> {
        let Some(res) = self.fs.resource(ytyp) else { return Vec::new() };
        let Some(t) = athanor_formats::map::MapTypes::from_ytyp(&res) else { return Vec::new() };
        t.archetypes()
            .map(|a| {
                (a.name(), a.extensions().map(athanor_formats::map::ExtensionDef::read).collect())
            })
            .collect()
    }

    /// An archetype's model, converted: every LOD with `all`, else the highest there is.
    pub fn load_model(&self, archetype: u32, all: bool) -> Option<ModelData> {
        if let Some(m) = crate::traffic::load_model(self, archetype) {
            return m;
        }
        // Vehicles have no archetype: their fragment and texture dictionary share the model's
        // name.
        let a = match self.world.archetype(archetype) {
            Some(a) => *a,
            None => athanor_game::ArchetypeInfo {
                name: archetype,
                kind: athanor_formats::map::ArchetypeKind::Base,
                lod_dist: 200.,
                flags: 0,
                aabb: athanor_formats::drawable::Aabb { min: [0.; 3], max: [0.; 3] },
                sphere_centre: [0.; 3],
                sphere_radius: 0.,
                hd_texture_dist: 0.,
                texture_dictionary: archetype,
                drawable_dictionary: 0,
                physics_dictionary: 0,
                clip_dictionary: 0,
                asset_type: 1,
                asset_name: archetype,
                time_flags: 0,
                ytyp: self.fs.find(archetype, FileKind::Yft)?,
            },
        };
        let (kind, file) = a.asset(&self.fs)?;
        let res = self.fs.resource(file)?;
        let pose = (kind == FileKind::Yft).then(|| Fragment::from_yft(&res).bone_pose()).flatten();
        let drawable = match kind {
            FileKind::Ydr => Some(Drawable::from_ydr(&res)),
            FileKind::Ydd => DrawableDictionary::from_ydd(&res).get(archetype),
            FileKind::Yft => Fragment::from_yft(&res).drawable().map(|d| d.drawable()),
            _ => None,
        }?;
        let rel = &self.world.txd;
        let txd = a.texture_dictionary;
        let mut sd_chain = Vec::new();
        let mut hd_chain = Vec::new();
        let asset = if a.asset_name != 0 { a.asset_name } else { a.name };
        if let Some(h) = rel.hd_of(asset) {
            hd_chain.push(h);
        }
        if txd != 0 {
            sd_chain.push(txd);
            sd_chain.extend(rel.parents_of(txd));
            for &t in &sd_chain {
                if let Some(h) = rel.hd_of(t) {
                    hd_chain.push(h);
                }
            }
        }
        let mut m = ModelData {
            archetype,
            txd,
            sd_chain,
            hd_chain,
            hd_dist: a.hd_texture_dist,
            ..Default::default()
        };
        // CodeWalker draws a drawable's high detail models at every distance; the entity LOD
        // tree does the distance switching. The next level stands in only when there is no high.
        // With all LODs on, every level loads and the renderer picks by the drawable's own
        // distances.
        for lod in Lod::ALL {
            m.lod_dist[lod as usize] = drawable.lod_distance(lod);
            if let Some(mesh) = convert(&drawable, lod, pose.as_deref()) {
                m.lods[lod as usize] = Some(mesh);
                if !all {
                    break;
                }
            }
        }
        if let Some(td) = drawable.shader_group().and_then(|g| g.texture_dictionary()) {
            for t in td.textures() {
                if let Some(data) = TextureData::from_texture(&t, self.options.max_texture) {
                    m.embedded.push((t.name_hash(), data));
                }
            }
        }
        let frag_lights: Vec<_> = if kind == FileKind::Yft {
            Fragment::from_yft(&res).lights().collect()
        } else {
            Vec::new()
        };
        m.lights =
            crate::lights::drawable_lights(&drawable, frag_lights.into_iter(), pose.as_deref());
        // Texture coordinate animation, as CodeWalker finds it: the archetype's clip
        // dictionary, the clip named by the archetype's hash plus the shader's index and one.
        if a.clip_dictionary != 0 {
            let mut want: Vec<u32> = m
                .lods
                .iter()
                .flatten()
                .flat_map(|l| l.parts.iter().map(|p| p.uv_anim))
                .filter(|&u| u != 0)
                .collect();
            want.sort_unstable();
            want.dedup();
            if !want.is_empty() {
                let clips = self.uv_clips(a.clip_dictionary);
                for u in &want {
                    let h = a.name.wrapping_add(*u);
                    if let Ok(i) = clips.binary_search_by_key(&h, |(k, _)| *k) {
                        m.uv_clips.push((*u, clips[i].1.clone()));
                    }
                }
                // Once per archetype, so the log says what plays and what was not found.
                static SEEN: std::sync::Mutex<Option<athanor_game::HashSet<u32>>> =
                    std::sync::Mutex::new(None);
                let first = SEEN
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_or_insert_with(Default::default)
                    .insert(archetype);
                if first {
                    log::info!(
                        target: "athanor::uvanim",
                        "texture animation: {:08x} clip dictionary {:08x} has {} clips; {} of {} animated shaders found",
                        a.name,
                        a.clip_dictionary,
                        clips.len(),
                        m.uv_clips.len(),
                        want.len()
                    );
                }
            }
        }
        if let (Some(sk), Some(t)) =
            (drawable.skeleton(), crate::mesh::bone_transforms(&drawable, pose.as_deref()))
        {
            m.bones = t
                .into_iter()
                .enumerate()
                .map(|(i, r)| (r, sk.parent(i).map(|p| p as u16)))
                .collect();
        }
        m.lods.iter().any(Option::is_some).then_some(m)
    }

    /// Every texture of a `.ytd`, by name hash.
    pub fn load_txd(&self, txd: u32) -> Vec<(u32, TextureData)> {
        self.try_load_txd(txd).unwrap_or_default()
    }

    /// A dictionary's textures: empty when the game has no such file, `None` when it has one
    /// that could not be read, which another try may.
    pub fn try_load_txd(&self, txd: u32) -> Option<Vec<(u32, TextureData)>> {
        let Some(f) = self.fs.find(txd, FileKind::Ytd) else { return Some(Vec::new()) };
        let Some(res) = self.fs.resource(f) else {
            log::warn!(
                target: "athanor::stream",
                "texture dictionary {} could not be read",
                self.fs.path(f)
            );
            return None;
        };
        let mut out = Vec::new();
        for t in TextureDictionary::from_ytd(&res).textures() {
            match TextureData::from_texture(&t, self.options.max_texture) {
                Some(d) => out.push((t.name_hash(), d)),
                None => log::warn!(
                    target: "athanor::stream",
                    "texture {:#010x} of {} cannot be drawn: {:?}, {}x{}",
                    t.name_hash(),
                    self.fs.path(f),
                    t.format(),
                    t.width(),
                    t.height()
                ),
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod lod_tests {
    use super::*;

    fn ent(level: athanor_formats::map::LodLevel, parent: i32, flags: u32) -> EntityInst {
        EntityInst {
            archetype: 0,
            transform: Mat4::IDENTITY,
            centre: Vec3::ZERO,
            radius: 1.,
            lod_dist: 100.,
            child_lod_dist: 50.,
            num_children: 0,
            lod_level: level,
            is_mlo: false,
            parent_index: parent,
            flags,
            guid: 0,
            fields: Default::default(),
            local_min: Vec3::ZERO,
            local_max: Vec3::ZERO,
            hidden: false,
            timed: None,
            proxy: false,
            tint: 0,
        }
    }

    #[test]
    fn proxies_by_flag() {
        for f in PROXY_FLAGS {
            assert!(is_proxy(0, f));
        }
        // A custom interior's reflection shell, and its mirror.
        assert!(is_proxy(0, 33554432));
        assert!(!is_proxy(0, 559415298));
        assert!(is_proxy(2048, 0));
        // Ordinary placements.
        for f in [0, 1, 32, 1572864, 1572872, 5767174] {
            assert!(!is_proxy(0, f));
        }
    }

    #[test]
    fn links_as_codewalker_does() {
        use athanor_formats::map::LodLevel::*;
        let mut d = YmapData {
            entities: vec![
                ent(Slod1, -1, 0),
                ent(Lod, 0, 0),
                ent(Hd, 1, 0),
                ent(Hd, 3, 0), // parent at the same level: a root
                ent(Hd, 5, 8), // LOD in the parent file
            ],
            ..Default::default()
        };
        d.link_lods(true);
        assert_eq!(d.lod_roots, vec![0]);
        assert_eq!(d.kids(0), &[1]);
        assert_eq!(d.kids(1), &[2]);
        assert_eq!(d.lod_in_parent, vec![(3, 3), (4, 5)]);
        d.link_lods(false);
        assert_eq!(d.lod_roots, vec![0, 3, 4]);
    }
}
