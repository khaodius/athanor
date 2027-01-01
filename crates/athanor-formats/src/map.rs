//! Map data (`.ymap`) and map types (`.ytyp`), read in place from their meta resources.

use athanor_crypto::hash::joaat;

use crate::drawable::Aabb;
use crate::meta::{MStruct, Meta};
use crate::res::Resource;

pub const CMAPDATA: u32 = joaat(b"CMapData");
pub const CMAPTYPES: u32 = joaat(b"CMapTypes");
pub const CENTITYDEF: u32 = joaat(b"CEntityDef");
pub const CMLOINSTANCEDEF: u32 = joaat(b"CMloInstanceDef");
pub const CBASEARCHETYPEDEF: u32 = joaat(b"CBaseArchetypeDef");
pub const CTIMEARCHETYPEDEF: u32 = joaat(b"CTimeArchetypeDef");
pub const CMLOARCHETYPEDEF: u32 = joaat(b"CMloArchetypeDef");
pub const CCARGEN: u32 = joaat(b"CCarGen");
pub const CTIMECYCLEMODIFIER: u32 = joaat(b"CTimeCycleModifier");
pub const BOXOCCLUDER: u32 = joaat(b"BoxOccluder");

/// An entity's level in the LOD hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LodLevel {
    Hd,
    Lod,
    Slod1,
    Slod2,
    Slod3,
    OrphanHd,
    Slod4,
    Unknown(i32),
}

impl LodLevel {
    pub const fn from_code(c: i32) -> Self {
        match c {
            0 => Self::Hd,
            1 => Self::Lod,
            2 => Self::Slod1,
            3 => Self::Slod2,
            4 => Self::Slod3,
            5 => Self::OrphanHd,
            6 => Self::Slod4,
            c => Self::Unknown(c),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Hd => "HD",
            Self::Lod => "LOD",
            Self::Slod1 => "SLOD1",
            Self::Slod2 => "SLOD2",
            Self::Slod3 => "SLOD3",
            Self::OrphanHd => "ORPHANHD",
            Self::Slod4 => "SLOD4",
            Self::Unknown(_) => "unknown",
        }
    }
}

/// An extension of an entity or archetype: a light effect, particle effect, ladder, door, spawn
/// point and so on, placed at an offset in its owner's space. Every kind starts the same way.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ExtensionDef {
    /// The structure's name hash, which says the kind.
    pub kind: u32,
    pub name: u32,
    pub offset: [f32; 3],
}

const EXTENSION_KINDS: [&str; 15] = [
    "CExtensionDefLightEffect",
    "CExtensionDefParticleEffect",
    "CExtensionDefAudioCollisionSettings",
    "CExtensionDefAudioEmitter",
    "CExtensionDefSpawnPoint",
    "CExtensionDefExplosionEffect",
    "CExtensionDefLadder",
    "CExtensionDefBuoyancy",
    "CExtensionDefExpression",
    "CExtensionDefLightShaft",
    "CExtensionDefDoor",
    "CExtensionDefSpawnPointOverride",
    "CExtensionDefWindDisturbance",
    "CExtensionDefProcObject",
    "rage__phVerletClothCustomBounds",
];

impl ExtensionDef {
    pub fn read(m: MStruct<'_>) -> Self {
        // Cloth bounds have no offset; CodeWalker shows them at the owner's origin.
        let cloth = m.name == joaat(b"rage__phVerletClothCustomBounds");
        Self { kind: m.name, name: m.u32(8), offset: if cloth { [0.; 3] } else { m.vec3(16) } }
    }

    /// The kind's name without the `CExtensionDef` prefix, if it is a known kind.
    pub fn kind_name(&self) -> Option<&'static str> {
        EXTENSION_KINDS
            .iter()
            .find(|n| joaat(n.as_bytes()) == self.kind)
            .map(|n| n.strip_prefix("CExtensionDef").unwrap_or(n))
    }
}

/// A placed instance of an archetype (`CEntityDef`, 128 bytes; `CMloInstanceDef` adds 32).
#[derive(Clone, Copy, Debug)]
pub struct Entity<'r>(pub MStruct<'r>);

impl<'r> Entity<'r> {
    pub fn archetype(&self) -> u32 {
        self.0.u32(8)
    }

    pub fn flags(&self) -> u32 {
        self.0.u32(12)
    }

    pub fn guid(&self) -> u32 {
        self.0.u32(16)
    }

    pub fn position(&self) -> [f32; 3] {
        self.0.vec3(32)
    }

    /// Rotation quaternion `(x, y, z, w)` as stored. Map entities other than interior instances
    /// store the inverse of their rotation; see [`world_rotation`](Self::world_rotation).
    pub fn rotation(&self) -> [f32; 4] {
        self.0.vec4(48)
    }

    /// The rotation that places a ymap entity in the world (the conjugate of the stored one,
    /// except for interior instances).
    pub fn world_rotation(&self) -> [f32; 4] {
        let [x, y, z, w] = self.rotation();
        if self.is_mlo() { [x, y, z, w] } else { [x, y, z, -w] }
    }

    pub fn scale_xy(&self) -> f32 {
        self.0.f32(64)
    }

    pub fn scale_z(&self) -> f32 {
        self.0.f32(68)
    }

    /// Index of the parent LOD entity in the ymap's parent (or own) entity list, or -1.
    pub fn parent_index(&self) -> i32 {
        self.0.i32(72)
    }

    pub fn lod_dist(&self) -> f32 {
        self.0.f32(76)
    }

    pub fn child_lod_dist(&self) -> f32 {
        self.0.f32(80)
    }

    pub fn lod_level(&self) -> LodLevel {
        LodLevel::from_code(self.0.i32(84))
    }

    pub fn num_children(&self) -> u32 {
        self.0.u32(88)
    }

    pub fn priority(&self) -> i32 {
        self.0.i32(92)
    }

    pub fn ambient_occlusion(&self) -> i32 {
        self.0.i32(112)
    }

    pub fn artificial_ambient_occlusion(&self) -> i32 {
        self.0.i32(116)
    }

    pub fn tint(&self) -> u32 {
        self.0.u32(120)
    }

    pub fn extensions(&self) -> impl Iterator<Item = MStruct<'r>> + use<'r> {
        self.0.struct_ptrs(96)
    }

    /// An interior instance.
    pub fn is_mlo(&self) -> bool {
        self.0.name == CMLOINSTANCEDEF
    }

    pub fn mlo_group(&self) -> u32 {
        if self.is_mlo() { self.0.u32(128) } else { 0 }
    }

    pub fn mlo_floor(&self) -> u32 {
        if self.is_mlo() { self.0.u32(132) } else { 0 }
    }

    pub fn mlo_default_entity_sets(&self) -> impl ExactSizeIterator<Item = u32> + use<'r> {
        let s = self.0;
        let at = if self.is_mlo() { 136 } else { usize::MAX / 2 };
        s.u32s(at)
    }
}

/// The editable fields of an entity, as stored.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EntityFields {
    pub archetype: u32,
    pub flags: u32,
    pub position: [f32; 3],
    /// As stored (the inverse rotation for map entities).
    pub rotation: [f32; 4],
    pub scale_xy: f32,
    pub scale_z: f32,
    pub lod_dist: f32,
    pub child_lod_dist: f32,
}

impl Entity<'_> {
    pub fn fields(&self) -> EntityFields {
        EntityFields {
            archetype: self.archetype(),
            flags: self.flags(),
            position: self.position(),
            rotation: self.rotation(),
            scale_xy: self.scale_xy(),
            scale_z: self.scale_z(),
            lod_dist: self.lod_dist(),
            child_lod_dist: self.child_lod_dist(),
        }
    }
}

impl EntityFields {
    /// Writes the fields over an entity whose bytes start at `at` in `pages`.
    pub fn write(&self, pages: &mut [u8], at: usize) {
        let mut put = |off: usize, v: [u8; 4]| {
            if let Some(d) = pages.get_mut(at + off..at + off + 4) {
                d.copy_from_slice(&v);
            }
        };
        put(8, self.archetype.to_le_bytes());
        put(12, self.flags.to_le_bytes());
        for k in 0..3 {
            put(32 + k * 4, self.position[k].to_le_bytes());
        }
        for k in 0..4 {
            put(48 + k * 4, self.rotation[k].to_le_bytes());
        }
        put(64, self.scale_xy.to_le_bytes());
        put(68, self.scale_z.to_le_bytes());
        put(76, self.lod_dist.to_le_bytes());
        put(80, self.child_lod_dist.to_le_bytes());
    }
}

/// Rewrites entities of a `.ymap` in place: `edits` pairs entity indices (in file order) with
/// new fields. Returns the patched file, with the original page layout.
pub fn patch_ymap(res: Resource<'_>, edits: &[(usize, EntityFields)]) -> Option<Vec<u8>> {
    rebuild_ymap(res, &YmapChanges { edits: edits.to_vec(), ..Default::default() })
}

/// Changes to one map file's entities.
#[derive(Debug, Clone, Default)]
pub struct YmapChanges {
    /// New fields for entities, by index.
    pub edits: Vec<(usize, EntityFields)>,
    /// Entities to remove, by index.
    pub deleted: Vec<usize>,
    /// Entities to append, as plain HD-less orphans.
    pub added: Vec<EntityFields>,
    /// New fields for car generators, by index.
    pub car_gen_edits: Vec<(usize, CarGenFields)>,
    /// Car generators to remove, by index.
    pub car_gen_deleted: Vec<usize>,
    /// Car generators to append.
    pub car_gen_added: Vec<CarGenFields>,
    /// Time cycle modifiers: new fields by index, removals, additions.
    pub tcm_edits: Vec<(usize, TimeCycleModifier)>,
    pub tcm_deleted: Vec<usize>,
    pub tcm_added: Vec<TimeCycleModifier>,
    /// Box occluders: new fields by index, removals, additions.
    pub box_edits: Vec<(usize, BoxOccluder)>,
    pub box_deleted: Vec<usize>,
    pub box_added: Vec<BoxOccluder>,
    /// Every distant light (`CDistantLODLight`: position and colour), replacing the file's.
    pub distant_lights: Option<Vec<crate::map_write::LodLightFields>>,
    /// Every LOD light (`CLODLight`: the rest of each light), replacing the file's.
    pub lod_lights: Option<Vec<crate::map_write::LodLightFields>>,
    /// Every grass batch, replacing the file's.
    pub grass: Option<Vec<crate::map_write::GrassBatchFields>>,
    /// Every occlusion mesh, replacing the file's.
    pub occlude_models: Option<Vec<crate::map_write::OccludeModelFields>>,
    /// LOD links of kept entities, by index in the source; written as given, after removals.
    /// Only [`crate::map_write::write_ymap`] applies these and the fields below.
    pub links: Vec<(usize, LodLink)>,
    /// LOD links of the added entities, in order; those past its end are orphan HD entities.
    pub added_links: Vec<LodLink>,
    /// The map file's name, parent, flags and content flags, in place of the source's.
    pub header: Option<crate::map_write::NewMap>,
    /// Streaming and entity extents, in place of the ones grown from what was added.
    pub extents: Option<(Aabb, Aabb)>,
}

/// Where an entity sits in the LOD hierarchy: its parent's index (in its own map file, or in
/// the parent map file when the entity's flags carry [`LOD_IN_PARENT_MAP`]), its level, how
/// many entities name it as parent, and its streaming priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LodLink {
    pub parent_index: i32,
    pub lod_level: i32,
    pub num_children: u32,
    pub priority: i32,
}

impl LodLink {
    /// An entity with no parent and no children: an orphan HD one.
    pub const ORPHAN: Self = Self { parent_index: -1, lod_level: 5, num_children: 0, priority: 0 };

    pub fn write(&self, e: &mut [u8], at: usize) {
        let mut put = |off: usize, v: [u8; 4]| {
            if let Some(d) = e.get_mut(at + off..at + off + 4) {
                d.copy_from_slice(&v);
            }
        };
        put(72, self.parent_index.to_le_bytes());
        put(84, self.lod_level.to_le_bytes());
        put(88, self.num_children.to_le_bytes());
        put(92, self.priority.to_le_bytes());
    }
}

/// Entity flag: the parent index points into the parent map file (`LOD_IN_PARENT_MAPDATA`).
pub const LOD_IN_PARENT_MAP: u32 = 8;

/// A record of one of `CMapData`'s inline arrays, written over its bytes in place.
pub(crate) trait Record {
    /// The array's offset in `CMapData`, its stride, and its structure's name hash.
    const AT: usize;
    const STRIDE: usize;
    const NAME: u32;
    fn write(&self, d: &mut [u8], at: usize);
}

impl Record for CarGenFields {
    const AT: usize = 240;
    const STRIDE: usize = 80;
    const NAME: u32 = CCARGEN;
    fn write(&self, d: &mut [u8], at: usize) {
        CarGenFields::write(self, d, at);
    }
}

impl Record for TimeCycleModifier {
    const AT: usize = 224;
    const STRIDE: usize = 64;
    const NAME: u32 = CTIMECYCLEMODIFIER;
    fn write(&self, d: &mut [u8], at: usize) {
        let mut put = |o: usize, b: [u8; 4]| {
            if let Some(s) = d.get_mut(at + o..at + o + 4) {
                s.copy_from_slice(&b);
            }
        };
        put(8, self.name.to_le_bytes());
        for k in 0..3 {
            put(16 + k * 4, self.aabb.min[k].to_le_bytes());
            put(32 + k * 4, self.aabb.max[k].to_le_bytes());
        }
        put(48, self.percentage.to_le_bytes());
        put(52, self.range.to_le_bytes());
        put(56, self.hours[0].to_le_bytes());
        put(60, self.hours[1].to_le_bytes());
    }
}

impl Record for BoxOccluder {
    const AT: usize = 128;
    const STRIDE: usize = 16;
    const NAME: u32 = BOXOCCLUDER;
    fn write(&self, d: &mut [u8], at: usize) {
        let q = |v: f32| ((v * 4.).round().clamp(-32768., 32767.) as i16).to_le_bytes();
        let n = |v: f32| ((v * 32767.).round().clamp(-32767., 32767.) as i16).to_le_bytes();
        let vals = [
            q(self.centre[0]),
            q(self.centre[1]),
            q(self.centre[2]),
            n(self.rotation[0]),
            q(self.size[0]),
            q(self.size[1]),
            q(self.size[2]),
            n(self.rotation[1]),
        ];
        for (k, b) in vals.iter().enumerate() {
            if let Some(s) = d.get_mut(at + k * 2..at + k * 2 + 2) {
                s.copy_from_slice(b);
            }
        }
    }
}

/// One inline array as found in the file: its records' offsets and its structure name.
struct InlineArray {
    offs: Vec<usize>,
    name: u32,
}

impl InlineArray {
    fn read<T: Record>(res: &Resource<'_>, m: &MapData<'_>) -> Self {
        let name = m.0.structs(T::AT, T::STRIDE).next().map_or(T::NAME, |s| s.name);
        let offs = m.0.structs(T::AT, T::STRIDE).filter_map(|s| res.offset_of(s.data)).collect();
        Self { offs, name }
    }

    /// Edits in place, then closes the gaps removals leave. Returns how many records remain.
    fn apply<T: Record>(
        &self,
        pages: &mut [u8],
        root_off: usize,
        edits: &[(usize, T)],
        deleted: &[usize],
    ) -> Option<usize> {
        for (i, f) in edits {
            f.write(pages, *self.offs.get(*i)?);
        }
        if deleted.is_empty() {
            return Some(self.offs.len());
        }
        let kept: Vec<Vec<u8>> = self
            .offs
            .iter()
            .enumerate()
            .filter(|(i, _)| !deleted.contains(i))
            .map(|(_, &o)| pages.get(o..o + T::STRIDE).map(<[u8]>::to_vec))
            .collect::<Option<_>>()?;
        for (k, b) in kept.iter().enumerate() {
            pages.get_mut(self.offs[k]..self.offs[k] + T::STRIDE)?.copy_from_slice(b);
        }
        wr16(pages, root_off + T::AT + 8, kept.len() as u16)?;
        wr16(pages, root_off + T::AT + 10, kept.len() as u16)?;
        Some(kept.len())
    }

    /// Copies the `kept` records and the added ones, written over the first record (or zeros),
    /// into a new block, and points the array at it.
    #[allow(clippy::too_many_arguments)]
    fn grow<T: Record>(
        &self,
        data: &mut Vec<u8>,
        root_off: usize,
        kept: usize,
        added: &[T],
        blocks: &mut Vec<(u32, usize, usize)>,
        block_count: usize,
    ) -> Option<()> {
        if added.is_empty() {
            return Some(());
        }
        let template = self
            .offs
            .first()
            .and_then(|&o| data.get(o..o + T::STRIDE))
            .map_or_else(|| vec![0u8; T::STRIDE], <[u8]>::to_vec);
        let mut arr = Vec::with_capacity((kept + added.len()) * T::STRIDE);
        for &o in self.offs.iter().take(kept) {
            arr.extend_from_slice(data.get(o..o + T::STRIDE)?);
        }
        for f in added {
            let mut c = template.clone();
            f.write(&mut c, 0);
            arr.extend_from_slice(&c);
        }
        data.resize(data.len().div_ceil(16) * 16, 0);
        let off = data.len();
        let id = (block_count + blocks.len()) as u32 + 1;
        data.extend_from_slice(&arr);
        blocks.push((self.name, arr.len(), off));
        let n = (kept + added.len()) as u16;
        wr32(data, root_off + T::AT, id)?;
        wr16(data, root_off + T::AT + 8, n)?;
        wr16(data, root_off + T::AT + 10, n)
    }
}

fn rd32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn wr32(d: &mut [u8], at: usize, v: u32) -> Option<()> {
    d.get_mut(at..at + 4)?.copy_from_slice(&v.to_le_bytes());
    Some(())
}

fn wr16(d: &mut [u8], at: usize, v: u16) -> Option<()> {
    d.get_mut(at..at + 2)?.copy_from_slice(&v.to_le_bytes());
    Some(())
}

const SYSTEM_BASE: u64 = 0x5000_0000;

/// Writes a map file with entities edited, removed and added.
///
/// Edits are written in place. Removals take entries out of the entity pointer array and fix
/// the parent indices of the rest. Additions go into two new meta blocks appended after the
/// existing data (a `CEntityDef` block and a new pointer array), with the block table moved
/// after them; the system pages then become one page large enough for everything, so nothing
/// crosses a page boundary. New entities copy an existing plain entity's layout, without
/// extensions, and widen the map's extents.
pub fn rebuild_ymap(mut res: Resource<'_>, ch: &YmapChanges) -> Option<Vec<u8>> {
    let growing = !ch.added.is_empty()
        || !ch.car_gen_added.is_empty()
        || !ch.tcm_added.is_empty()
        || !ch.box_added.is_empty();
    if !res.graphics().is_empty() && growing {
        return None;
    }
    let (root_off, ptrs_off, count, ptr_block_name, entity_offs, template, arrays, own) = {
        let m = MapData::from_ymap(&res)?;
        let root_off = res.offset_of(m.0.data)?;
        let arr_ptr = m.0.u32(96);
        let count = m.0.u16(96 + 8) as usize;
        let meta = m.0.meta;
        let (ptrs_off, ptr_block_name) = if count > 0 {
            let first = meta.resolve(arr_ptr)?;
            let name = meta.block(((arr_ptr & 0xFFF) as usize).checked_sub(1)?)?.0;
            (Some(res.offset_of(first.data)?), name)
        } else {
            (None, 7)
        };
        let ents: Vec<(usize, u32)> =
            m.entities().filter_map(|e| Some((res.offset_of(e.0.data)?, e.0.name))).collect();
        let template = ents
            .iter()
            .find(|(_, n)| *n == CENTITYDEF)
            .and_then(|(o, _)| res.system().get(*o..*o + 128))
            .map(<[u8]>::to_vec);
        let arrays = [
            InlineArray::read::<CarGenFields>(&res, &m),
            InlineArray::read::<TimeCycleModifier>(&res, &m),
            InlineArray::read::<BoxOccluder>(&res, &m),
        ];
        let own = crate::map_fix::own_links(&m);
        (root_off, ptrs_off, count, ptr_block_name, ents, template, arrays, own)
    };
    let [car_gens, tcms, boxes] = arrays;
    let version = res.system_flags.version();
    let pages = res.pages_mut();

    for (i, f) in &ch.edits {
        f.write(pages, entity_offs.get(*i)?.0);
    }

    // Car generators, time cycle modifiers and box occluders are inline arrays: edits in
    // place, removals close the gaps up.
    let cg_kept = car_gens.apply(pages, root_off, &ch.car_gen_edits, &ch.car_gen_deleted)?;
    let tcm_kept = tcms.apply(pages, root_off, &ch.tcm_edits, &ch.tcm_deleted)?;
    let box_kept = boxes.apply(pages, root_off, &ch.box_edits, &ch.box_deleted)?;

    // Removals: the surviving pointers in order, and each old index's new one.
    let mut remap: Vec<Option<u32>> = vec![None; count];
    let mut kept_ptrs: Vec<[u8; 8]> = Vec::with_capacity(count);
    if let Some(po) = ptrs_off {
        for (i, slot) in remap.iter_mut().enumerate() {
            if ch.deleted.contains(&i) {
                continue;
            }
            *slot = Some(kept_ptrs.len() as u32);
            kept_ptrs.push(pages.get(po + i * 8..po + i * 8 + 8)?.try_into().ok()?);
        }
    }
    if !ch.deleted.is_empty() {
        for (i, (off, _)) in entity_offs.iter().enumerate() {
            // A LOD parent in the parent map file keeps its place there.
            if remap.get(i).copied().flatten().is_none() || own.get(i) != Some(&true) {
                continue;
            }
            let parent = rd32(pages, off + 72)? as i32;
            let np = usize::try_from(parent)
                .ok()
                .and_then(|p| remap.get(p).copied().flatten())
                .map_or(-1, |p| p as i32);
            wr32(pages, off + 72, np as u32)?;
        }
    }

    if ch.added.is_empty()
        && let Some(po) = ptrs_off
    {
        for (i, p) in kept_ptrs.iter().enumerate() {
            pages.get_mut(po + i * 8..po + i * 8 + 8)?.copy_from_slice(p);
        }
        wr16(pages, root_off + 96 + 8, kept_ptrs.len() as u16)?;
        wr16(pages, root_off + 96 + 10, kept_ptrs.len() as u16)?;
    }
    if !growing {
        return Some(res.to_file(9));
    }

    // Additions go in new blocks at the end of the system data, with a new block table.
    let template = template.unwrap_or_else(blank_entity);
    let mut data = res.system().to_vec();
    let align = |d: &mut Vec<u8>| d.resize(d.len().div_ceil(16) * 16, 0);
    let blocks_ptr = u64::from_le_bytes(data.get(0x30..0x38)?.try_into().ok()?);
    let block_count = i16::from_le_bytes(data.get(0x4C..0x4E)?.try_into().ok()?).max(0) as usize;
    let blocks_off = blocks_ptr.checked_sub(SYSTEM_BASE)? as usize;
    let old_table = data.get(blocks_off..blocks_off + block_count * 16)?.to_vec();
    // (name, length, offset) of each new block; ids follow the old table's.
    let mut blocks: Vec<(u32, usize, usize)> = Vec::new();

    if !ch.added.is_empty() {
        align(&mut data);
        let ent_block_off = data.len();
        let ent_block_id = (block_count + blocks.len()) as u32 + 1;
        let mut new_ptrs = kept_ptrs;
        for (k, f) in ch.added.iter().enumerate() {
            let at = data.len();
            let mut e = template.clone();
            // No extensions, no LOD links, an orphan HD entity with a fresh id.
            e[96..112].fill(0);
            f.write(&mut e, 0);
            e[72..76].copy_from_slice(&(-1i32).to_le_bytes());
            e[84..88].copy_from_slice(&5i32.to_le_bytes());
            e[88..92].copy_from_slice(&0u32.to_le_bytes());
            // The prefix stays as first written, so saving a file again keeps its guids.
            let guid = joaat(format!("rcw{:?}{k}", f.position).as_bytes());
            e[16..20].copy_from_slice(&guid.to_le_bytes());
            data.extend_from_slice(&e);
            let rel = (at - ent_block_off) as u32;
            let mut p = [0u8; 8];
            p[..4].copy_from_slice(&(ent_block_id | (rel << 12)).to_le_bytes());
            new_ptrs.push(p);
        }
        blocks.push((CENTITYDEF, data.len() - ent_block_off, ent_block_off));
        align(&mut data);
        let ptr_block_off = data.len();
        let ptr_block_id = (block_count + blocks.len()) as u32 + 1;
        for p in &new_ptrs {
            data.extend_from_slice(p);
        }
        blocks.push((ptr_block_name, data.len() - ptr_block_off, ptr_block_off));
        wr32(&mut data, root_off + 96, ptr_block_id)?;
        wr16(&mut data, root_off + 96 + 8, new_ptrs.len() as u16)?;
        wr16(&mut data, root_off + 96 + 10, new_ptrs.len() as u16)?;
    }

    // Inline arrays with additions: the kept records and the new, copied into new blocks.
    car_gens.grow(&mut data, root_off, cg_kept, &ch.car_gen_added, &mut blocks, block_count)?;
    tcms.grow(&mut data, root_off, tcm_kept, &ch.tcm_added, &mut blocks, block_count)?;
    boxes.grow(&mut data, root_off, box_kept, &ch.box_added, &mut blocks, block_count)?;

    align(&mut data);
    let table_off = data.len();
    data.extend_from_slice(&old_table);
    for &(name, len, off) in &blocks {
        data.extend_from_slice(&name.to_le_bytes());
        data.extend_from_slice(&(len as u32).to_le_bytes());
        data.extend_from_slice(&(SYSTEM_BASE + off as u64).to_le_bytes());
    }
    align(&mut data);
    data.get_mut(0x30..0x38)?.copy_from_slice(&(SYSTEM_BASE + table_off as u64).to_le_bytes());
    data.get_mut(0x4C..0x4E)?.copy_from_slice(&((block_count + blocks.len()) as i16).to_le_bytes());

    // Widen the streaming and entity extents to the new entities and car generators.
    let rdf = |d: &[u8], at: usize| rd32(d, at).map(f32::from_bits);
    let grown = ch
        .added
        .iter()
        .map(|f| (f.position, f.lod_dist.max(50.), 5.))
        .chain(ch.car_gen_added.iter().map(|c| (c.position, 100., 5.)))
        .chain(ch.box_added.iter().map(|b| (b.centre, 100., 5.)))
        .chain(ch.tcm_added.iter().flat_map(|t| {
            [(t.aabb.min, t.range.max(50.), 0.), (t.aabb.max, t.range.max(50.), 0.)]
        }));
    for (position, stream_pad, entity_pad) in grown {
        for (base, pad) in [(32usize, stream_pad), (64, entity_pad)] {
            for k in 0..3 {
                let (lo, hi) = (root_off + base + k * 4, root_off + base + 16 + k * 4);
                let v = position[k];
                let (a, b) = (rdf(&data, lo)?, rdf(&data, hi)?);
                wr32(&mut data, lo, a.min(v - pad).to_bits())?;
                wr32(&mut data, hi, b.max(v + pad).to_bits())?;
            }
        }
    }

    // One page large enough for everything.
    let mut shift = 0u32;
    while (0x200usize << shift) < data.len() {
        shift += 1;
    }
    if shift > 15 {
        return None;
    }
    data.resize(0x200usize << shift, 0);
    let flags = athanor_rpf::PageFlags((version << 28) | (1 << 27) | shift);
    let out = Resource::from_pages(std::borrow::Cow::Owned(data), flags, res.graphics_flags);
    Some(out.to_file(9))
}

/// A `CEntityDef` with defaults, for map files that have no entity to copy.
pub(crate) fn blank_entity() -> Vec<u8> {
    let mut e = vec![0u8; 128];
    // Ambient occlusion multipliers and tint as the game writes them for plain entities.
    e[112..116].copy_from_slice(&255u32.to_le_bytes());
    e[116..120].copy_from_slice(&255u32.to_le_bytes());
    e
}

/// A vehicle spawn point (`CCarGen`).
#[derive(Clone, Copy, Debug)]
pub struct CarGen<'r>(pub MStruct<'r>);

impl CarGen<'_> {
    pub fn position(&self) -> [f32; 3] {
        self.0.vec3(16)
    }

    pub fn orient(&self) -> [f32; 2] {
        [self.0.f32(32), self.0.f32(36)]
    }

    pub fn perpendicular_length(&self) -> f32 {
        self.0.f32(40)
    }

    pub fn model(&self) -> u32 {
        self.0.u32(44)
    }

    pub fn flags(&self) -> u32 {
        self.0.u32(48)
    }

    pub fn body_colours(&self) -> [i32; 4] {
        [self.0.i32(52), self.0.i32(56), self.0.i32(60), self.0.i32(64)]
    }

    pub fn pop_group(&self) -> u32 {
        self.0.u32(68)
    }

    pub fn livery(&self) -> i8 {
        self.0.i8(72)
    }

    pub fn fields(&self) -> CarGenFields {
        CarGenFields {
            position: self.position(),
            orient: self.orient(),
            perpendicular_length: self.perpendicular_length(),
            model: self.model(),
            flags: self.flags(),
            body_colours: self.body_colours(),
            pop_group: self.pop_group(),
            livery: self.livery(),
        }
    }
}

/// A car generator's editable fields (`CCarGen`, 80 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CarGenFields {
    pub position: [f32; 3],
    /// The direction the vehicle faces, as x and y.
    pub orient: [f32; 2],
    pub perpendicular_length: f32,
    pub model: u32,
    pub flags: u32,
    pub body_colours: [i32; 4],
    pub pop_group: u32,
    pub livery: i8,
}

impl CarGenFields {
    /// Writes the fields over a `CCarGen` at `at`, leaving its other bytes as they are.
    pub fn write(&self, d: &mut [u8], at: usize) {
        let mut put = |o: usize, b: &[u8]| {
            if let Some(s) = d.get_mut(at + o..at + o + b.len()) {
                s.copy_from_slice(b);
            }
        };
        for k in 0..3 {
            put(16 + k * 4, &self.position[k].to_le_bytes());
        }
        put(32, &self.orient[0].to_le_bytes());
        put(36, &self.orient[1].to_le_bytes());
        put(40, &self.perpendicular_length.to_le_bytes());
        put(44, &self.model.to_le_bytes());
        put(48, &self.flags.to_le_bytes());
        for k in 0..4 {
            put(52 + k * 4, &self.body_colours[k].to_le_bytes());
        }
        put(68, &self.pop_group.to_le_bytes());
        put(72, &[self.livery as u8]);
    }
}

/// A box occluder (`BoxOccluder`), quantized to quarter metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxOccluder {
    pub centre: [f32; 3],
    pub size: [f32; 3],
    /// Rotation about Z as `(cos, sin)`.
    pub rotation: [f32; 2],
}

/// A time cycle modifier box (`CTimeCycleModifier`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeCycleModifier {
    pub name: u32,
    pub aabb: Aabb,
    pub percentage: f32,
    pub range: f32,
    pub hours: [u32; 2],
}

/// A batch of grass instances (`rage::fwGrassInstanceListDef`).
#[derive(Clone, Copy, Debug)]
pub struct GrassBatch<'r>(pub MStruct<'r>);

/// One grass instance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GrassInstance {
    pub position: [f32; 3],
    pub normal: [f32; 2],
    pub colour: [u8; 3],
    pub scale: u8,
    pub ao: u8,
}

impl<'r> GrassBatch<'r> {
    pub fn aabb(&self) -> Aabb {
        Aabb { min: self.0.vec3(0), max: self.0.vec3(16) }
    }

    pub fn scale_range(&self) -> [f32; 3] {
        self.0.vec3(32)
    }

    pub fn archetype(&self) -> u32 {
        self.0.u32(48)
    }

    pub fn lod_dist(&self) -> u32 {
        self.0.u32(52)
    }

    pub fn len(&self) -> usize {
        self.0.array(72).1
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Instances as stored, four words each: x and y position, z position and normal, colour
    /// and scale, ambient occlusion. Positions are quantized into the batch's box.
    pub fn raw_instances(&self) -> impl ExactSizeIterator<Item = [u32; 4]> + use<'r> {
        self.0.structs(72, 16).map(|i| [i.u32(0), i.u32(4), i.u32(8), i.u32(12)])
    }

    /// Every field, with the instances as stored.
    pub fn fields(&self) -> crate::map_write::GrassBatchFields {
        let bb = self.aabb();
        crate::map_write::GrassBatchFields {
            min: bb.min,
            max: bb.max,
            scale_range: self.scale_range(),
            archetype: self.archetype(),
            lod_dist: self.lod_dist(),
            lod_fade_start_dist: self.0.f32(56),
            lod_inst_fade_range: self.0.f32(60),
            orient_to_terrain: self.0.f32(64),
            instances: self.raw_instances().collect(),
        }
    }

    /// Instances, dequantized into the batch's box.
    pub fn instances(&self) -> impl Iterator<Item = GrassInstance> + use<'r> {
        let bb = self.aabb();
        let ext = [bb.max[0] - bb.min[0], bb.max[1] - bb.min[1], bb.max[2] - bb.min[2]];
        self.0.structs(72, 16).map(move |i| {
            let q = |k: usize| i.u16(k * 2) as f32 / 65535.;
            GrassInstance {
                position: [
                    bb.min[0] + q(0) * ext[0],
                    bb.min[1] + q(1) * ext[1],
                    bb.min[2] + q(2) * ext[2],
                ],
                normal: [i.u8(6) as f32 / 255. * 2. - 1., i.u8(7) as f32 / 255. * 2. - 1.],
                colour: [i.u8(8), i.u8(9), i.u8(10)],
                scale: i.u8(11),
                ao: i.u8(12),
            }
        })
    }
}

/// `CMapData`: the contents of a `.ymap`.
#[derive(Clone, Copy, Debug)]
pub struct MapData<'r>(pub MStruct<'r>);

impl<'r> MapData<'r> {
    pub fn from_ymap(res: &'r Resource<'r>) -> Option<Self> {
        let root = Meta::new(res).root()?;
        (root.name == CMAPDATA).then_some(Self(root))
    }

    pub fn name(&self) -> u32 {
        self.0.u32(8)
    }

    pub fn parent(&self) -> u32 {
        self.0.u32(12)
    }

    pub fn flags(&self) -> u32 {
        self.0.u32(16)
    }

    pub fn content_flags(&self) -> u32 {
        self.0.u32(20)
    }

    pub fn streaming_extents(&self) -> Aabb {
        Aabb { min: self.0.vec3(32), max: self.0.vec3(48) }
    }

    pub fn entities_extents(&self) -> Aabb {
        Aabb { min: self.0.vec3(64), max: self.0.vec3(80) }
    }

    pub fn entities(&self) -> impl Iterator<Item = Entity<'r>> + use<'r> {
        self.0.struct_ptrs(96).map(Entity)
    }

    pub fn entity_count(&self) -> usize {
        self.0.array(96).1
    }

    pub fn physics_dictionaries(&self) -> impl ExactSizeIterator<Item = u32> + use<'r> {
        self.0.u32s(160)
    }

    pub fn box_occluders(&self) -> impl ExactSizeIterator<Item = BoxOccluder> + use<'r> {
        self.0.structs(128, 16).map(|b| {
            let s = |k: usize| b.i16(k * 2) as f32 * 0.25;
            BoxOccluder {
                centre: [s(0), s(1), s(2)],
                size: [s(4), s(5), s(6)],
                rotation: [b.i16(6) as f32 / 32767., b.i16(14) as f32 / 32767.],
            }
        })
    }

    /// Occlusion meshes: `(aabb, vertex bytes, triangle count, flags)`. Vertices are float3s
    /// followed by `u8` triangle indices in the same block.
    pub fn occlude_models(&self) -> impl ExactSizeIterator<Item = MStruct<'r>> + use<'r> {
        self.0.structs(144, 64)
    }

    /// Occlusion meshes, read into their vertices and triangle indices.
    pub fn occlude_model_fields(
        &self,
    ) -> impl ExactSizeIterator<Item = crate::map_write::OccludeModelFields> + use<'r> {
        self.occlude_models().map(|m| crate::map_write::OccludeModelFields::read(&m))
    }

    pub fn time_cycle_modifiers(
        &self,
    ) -> impl ExactSizeIterator<Item = TimeCycleModifier> + use<'r> {
        self.0.structs(224, 64).map(|t| TimeCycleModifier {
            name: t.u32(8),
            aabb: Aabb { min: t.vec3(16), max: t.vec3(32) },
            percentage: t.f32(48),
            range: t.f32(52),
            hours: [t.u32(56), t.u32(60)],
        })
    }

    pub fn car_generators(&self) -> impl ExactSizeIterator<Item = CarGen<'r>> + use<'r> {
        self.0.structs(240, 80).map(CarGen)
    }

    pub fn grass_batches(&self) -> impl ExactSizeIterator<Item = GrassBatch<'r>> + use<'r> {
        // rage__fwInstancedMapData at 176: GrassInstanceList at +32.
        self.0.sub(176, 0).structs(32, 96).map(GrassBatch)
    }

    /// LOD lights, structure of arrays (`CLODLight` at 256).
    pub fn lod_lights(&self) -> MStruct<'r> {
        self.0.sub(256, 0)
    }

    /// Distant LOD lights (`CDistantLODLight` at 392).
    pub fn distant_lod_lights(&self) -> MStruct<'r> {
        self.0.sub(392, 0)
    }

    /// `CBlockDesc` at 440: name, exporter, owner and time.
    pub fn block_desc(&self) -> [&'r str; 4] {
        let b = self.0.sub(440, 0);
        [b.char_ptr(8), b.char_ptr(24), b.char_ptr(40), b.char_ptr(56)]
    }
}

/// An archetype: a model definition entities instance.
#[derive(Clone, Copy, Debug)]
pub struct Archetype<'r>(pub MStruct<'r>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchetypeKind {
    Base,
    Time,
    Mlo,
}

impl<'r> Archetype<'r> {
    pub fn kind(&self) -> ArchetypeKind {
        match self.0.name {
            CTIMEARCHETYPEDEF => ArchetypeKind::Time,
            CMLOARCHETYPEDEF => ArchetypeKind::Mlo,
            _ => ArchetypeKind::Base,
        }
    }

    pub fn lod_dist(&self) -> f32 {
        self.0.f32(8)
    }

    pub fn flags(&self) -> u32 {
        self.0.u32(12)
    }

    pub fn special_attribute(&self) -> u32 {
        self.0.u32(16)
    }

    pub fn aabb(&self) -> Aabb {
        Aabb { min: self.0.vec3(32), max: self.0.vec3(48) }
    }

    pub fn sphere(&self) -> ([f32; 3], f32) {
        (self.0.vec3(64), self.0.f32(80))
    }

    pub fn hd_texture_dist(&self) -> f32 {
        self.0.f32(84)
    }

    pub fn name(&self) -> u32 {
        self.0.u32(88)
    }

    pub fn texture_dictionary(&self) -> u32 {
        self.0.u32(92)
    }

    pub fn clip_dictionary(&self) -> u32 {
        self.0.u32(96)
    }

    pub fn drawable_dictionary(&self) -> u32 {
        self.0.u32(100)
    }

    pub fn physics_dictionary(&self) -> u32 {
        self.0.u32(104)
    }

    /// 0 uninitialized, 1 fragment, 2 drawable, 3 drawable dictionary, 4 assetless.
    pub fn asset_type(&self) -> i32 {
        self.0.i32(108)
    }

    pub fn asset_name(&self) -> u32 {
        self.0.u32(112)
    }

    pub fn extensions(&self) -> impl Iterator<Item = MStruct<'r>> + use<'r> {
        self.0.struct_ptrs(120)
    }

    /// Hours the archetype is visible, one bit per hour (time archetypes).
    pub fn time_flags(&self) -> Option<u32> {
        (self.kind() == ArchetypeKind::Time).then(|| self.0.u32(144))
    }

    pub fn mlo(&self) -> Option<Mlo<'r>> {
        (self.kind() == ArchetypeKind::Mlo).then_some(Mlo(self.0))
    }
}

/// An interior archetype's contents.
#[derive(Clone, Copy, Debug)]
pub struct Mlo<'r>(pub MStruct<'r>);

impl<'r> Mlo<'r> {
    pub fn flags(&self) -> u32 {
        self.0.u32(144)
    }

    pub fn entities(&self) -> impl Iterator<Item = Entity<'r>> + use<'r> {
        self.0.struct_ptrs(152).map(Entity)
    }

    pub fn rooms(&self) -> impl ExactSizeIterator<Item = MStruct<'r>> + use<'r> {
        self.0.structs(168, 112)
    }

    pub fn portals(&self) -> impl ExactSizeIterator<Item = MStruct<'r>> + use<'r> {
        self.0.structs(184, 64)
    }

    pub fn entity_sets(&self) -> impl ExactSizeIterator<Item = MStruct<'r>> + use<'r> {
        self.0.structs(200, 48)
    }

    pub fn time_cycle_modifiers(&self) -> impl ExactSizeIterator<Item = MStruct<'r>> + use<'r> {
        self.0.structs(216, 48)
    }
}

/// `CMapTypes`: the contents of a `.ytyp`.
#[derive(Clone, Copy, Debug)]
pub struct MapTypes<'r>(pub MStruct<'r>);

impl<'r> MapTypes<'r> {
    pub fn from_ytyp(res: &'r Resource<'r>) -> Option<Self> {
        let root = Meta::new(res).root()?;
        (root.name == CMAPTYPES).then_some(Self(root))
    }

    pub fn name(&self) -> u32 {
        self.0.u32(40)
    }

    pub fn archetypes(&self) -> impl Iterator<Item = Archetype<'r>> + use<'r> {
        self.0.struct_ptrs(24).map(Archetype)
    }

    pub fn dependencies(&self) -> impl ExactSizeIterator<Item = u32> + use<'r> {
        self.0.u32s(48)
    }

    pub fn composite_entity_types(&self) -> impl ExactSizeIterator<Item = MStruct<'r>> + use<'r> {
        self.0.structs(64, 0)
    }
}

/// Quaternion `(x, y, z, w)` to a row-major rotation matrix (row vectors).
pub fn quat_to_mat3(q: [f32; 4]) -> [[f32; 3]; 3] {
    let [x, y, z, w] = q;
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz, wx, wy, wz) = (x * y, x * z, y * z, w * x, w * y, w * z);
    [
        [1. - 2. * (yy + zz), 2. * (xy + wz), 2. * (xz - wy)],
        [2. * (xy - wz), 1. - 2. * (xx + zz), 2. * (yz + wx)],
        [2. * (xz + wy), 2. * (yz - wx), 1. - 2. * (xx + yy)],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_hashes() {
        assert_eq!(CENTITYDEF, 3_461_354_627);
        assert_eq!(CMLOINSTANCEDEF, 164_374_718);
        assert_eq!(CMAPDATA, 3_545_841_574);
        assert_eq!(CMAPTYPES, 3_649_811_809);
    }

    /// A map file with two entities, the second a child of the first.
    fn tiny_ymap() -> Vec<u8> {
        let mut d = vec![0u8; 0x400];
        let put32 =
            |d: &mut Vec<u8>, at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let put64 =
            |d: &mut Vec<u8>, at: usize, v: u64| d[at..at + 8].copy_from_slice(&v.to_le_bytes());
        put32(&mut d, 0x1C, 1);
        put64(&mut d, 0x30, 0x5000_0070);
        d[0x4C..0x4E].copy_from_slice(&3i16.to_le_bytes());
        for (i, (name, len, off)) in
            [(CMAPDATA, 0x100u32, 0xA0u64), (CENTITYDEF, 256, 0x1A0), (7, 16, 0x2A0)]
                .iter()
                .enumerate()
        {
            put32(&mut d, 0x70 + i * 16, *name);
            put32(&mut d, 0x74 + i * 16, *len);
            put64(&mut d, 0x78 + i * 16, 0x5000_0000 + off);
        }
        put32(&mut d, 0xA0 + 96, 3);
        d[0xA0 + 104..0xA0 + 106].copy_from_slice(&2u16.to_le_bytes());
        for i in 0..2usize {
            let e = 0x1A0 + i * 128;
            put32(&mut d, e + 8, 100 + i as u32);
            put32(&mut d, e + 72, if i == 0 { u32::MAX } else { 0 });
            put32(&mut d, 0x2A0 + i * 8, 2 | ((i as u32 * 128) << 12));
        }
        let res = Resource::from_pages(
            std::borrow::Cow::Owned(d),
            athanor_rpf::PageFlags((1 << 27) | 1),
            athanor_rpf::PageFlags(0),
        );
        res.to_file(1)
    }

    /// A map file with three car generators and no entities.
    fn car_gen_ymap() -> Vec<u8> {
        let mut d = vec![0u8; 0x400];
        let put32 =
            |d: &mut Vec<u8>, at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let put64 =
            |d: &mut Vec<u8>, at: usize, v: u64| d[at..at + 8].copy_from_slice(&v.to_le_bytes());
        put32(&mut d, 0x1C, 1);
        put64(&mut d, 0x30, 0x5000_03B0);
        d[0x4C..0x4E].copy_from_slice(&2i16.to_le_bytes());
        for (i, (name, len, off)) in
            [(CMAPDATA, 0x100u32, 0xA0u64), (0x1234, 240, 0x2C0)].iter().enumerate()
        {
            put32(&mut d, 0x3B0 + i * 16, *name);
            put32(&mut d, 0x3B4 + i * 16, *len);
            put64(&mut d, 0x3B8 + i * 16, 0x5000_0000 + off);
        }
        put32(&mut d, 0xA0 + 240, 2);
        d[0xA0 + 248..0xA0 + 250].copy_from_slice(&3u16.to_le_bytes());
        d[0xA0 + 250..0xA0 + 252].copy_from_slice(&3u16.to_le_bytes());
        for i in 0..3usize {
            put32(&mut d, 0x2C0 + i * 80 + 44, 500 + i as u32);
        }
        let res = Resource::from_pages(
            std::borrow::Cow::Owned(d),
            athanor_rpf::PageFlags((1 << 27) | 1),
            athanor_rpf::PageFlags(0),
        );
        res.to_file(1)
    }

    #[test]
    fn rebuild_edits_and_removes_car_generators() {
        let file = car_gen_ymap();
        let res = Resource::from_file(&file).unwrap();
        let m = MapData::from_ymap(&res).unwrap();
        assert_eq!(m.car_generators().map(|c| c.model()).collect::<Vec<_>>(), [500, 501, 502]);
        let mut f = m.car_generators().nth(2).unwrap().fields();
        f.position = [1., 2., 3.];
        f.model = 9;
        let out = rebuild_ymap(
            res,
            &YmapChanges {
                car_gen_edits: vec![(2, f)],
                car_gen_deleted: vec![0],
                ..Default::default()
            },
        )
        .unwrap();
        let res = Resource::from_file(&out).unwrap();
        let m = MapData::from_ymap(&res).unwrap();
        let cg: Vec<CarGenFields> = m.car_generators().map(|c| c.fields()).collect();
        assert_eq!(cg.len(), 2);
        assert_eq!(cg[0].model, 501);
        assert_eq!(cg[1].model, 9);
        assert_eq!(cg[1].position, [1., 2., 3.]);
    }

    #[test]
    fn rebuild_adds_car_generators() {
        let file = car_gen_ymap();
        let res = Resource::from_file(&file).unwrap();
        let m = MapData::from_ymap(&res).unwrap();
        let mut f = m.car_generators().next().unwrap().fields();
        f.position = [40., 50., 60.];
        f.model = 77;
        let out = rebuild_ymap(
            res,
            &YmapChanges { car_gen_deleted: vec![1], car_gen_added: vec![f], ..Default::default() },
        )
        .unwrap();
        let res = Resource::from_file(&out).unwrap();
        let m = MapData::from_ymap(&res).unwrap();
        let models: Vec<u32> = m.car_generators().map(|c| c.model()).collect();
        assert_eq!(models, [500, 502, 77]);
        assert_eq!(m.car_generators().nth(2).unwrap().position(), [40., 50., 60.]);
    }

    #[test]
    fn rebuild_adds_time_cycle_modifiers_and_box_occluders() {
        let file = car_gen_ymap();
        let res = Resource::from_file(&file).unwrap();
        let tcm = TimeCycleModifier {
            name: 42,
            aabb: Aabb { min: [1., 2., 3.], max: [4., 5., 6.] },
            percentage: 50.,
            range: 30.,
            hours: [0, 23],
        };
        let b = BoxOccluder { centre: [10., 20., 5.], size: [8., 4., 2.], rotation: [1., 0.] };
        let out = rebuild_ymap(
            res,
            &YmapChanges { tcm_added: vec![tcm], box_added: vec![b], ..Default::default() },
        )
        .unwrap();
        let res = Resource::from_file(&out).unwrap();
        let m = MapData::from_ymap(&res).unwrap();
        assert_eq!(m.time_cycle_modifiers().collect::<Vec<_>>(), [tcm]);
        let got: Vec<BoxOccluder> = m.box_occluders().collect();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].centre, b.centre);
        assert_eq!(got[0].size, b.size);
        assert!((got[0].rotation[0] - 1.).abs() < 1e-3);
        assert_eq!(m.car_generators().len(), 3);
    }

    #[test]
    fn rebuild_removes_and_adds_entities() {
        let file = tiny_ymap();
        let res = Resource::from_file(&file).unwrap();
        let added = EntityFields {
            archetype: 7,
            flags: 0,
            position: [10., 20., 30.],
            rotation: [0., 0., 0., 1.],
            scale_xy: 1.,
            scale_z: 1.,
            lod_dist: 80.,
            child_lod_dist: 0.,
        };
        let out = rebuild_ymap(
            res,
            &YmapChanges { deleted: vec![0], added: vec![added], ..Default::default() },
        )
        .unwrap();
        let res = Resource::from_file(&out).unwrap();
        let m = MapData::from_ymap(&res).unwrap();
        let es: Vec<Entity> = m.entities().collect();
        assert_eq!(es.len(), 2);
        assert_eq!(es[0].archetype(), 101);
        assert_eq!(es[0].parent_index(), -1);
        assert_eq!(es[1].archetype(), 7);
        assert_eq!(es[1].position(), [10., 20., 30.]);
        assert_eq!(es[1].lod_level(), LodLevel::OrphanHd);
        assert!(m.entities_extents().max[2] >= 35.);
    }
}
