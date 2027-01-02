//! Writing map files whole, as CodeWalker saves a `.ymap`: a new meta resource with every part
//! of the source copied across and the entities and inline arrays replaced by their edited
//! lists. Unlike patching in place this can start from nothing (a new map file), and the file
//! carries the infos of everything it holds.

use athanor_crypto::hash::joaat;

use crate::map::{
    Archetype, BoxOccluder, CBASEARCHETYPEDEF, CENTITYDEF, CMAPDATA, CMAPTYPES, CarGenFields,
    MapData, MapTypes, Record, TimeCycleModifier, YmapChanges, blank_entity,
};
use crate::meta::Meta;
use crate::meta_write::{MetaWriter, Schema, write_array};
use crate::res::Resource;

const ENTITIES: u32 = joaat(b"entities");
const CAR_GENS: u32 = joaat(b"carGenerators");
const TCMS: u32 = joaat(b"timeCycleModifiers");
const BOXES: u32 = joaat(b"boxOccluders");
const LOD_LIGHTS: u32 = joaat(b"LODLightsSOA");
const DISTANT_LIGHTS: u32 = joaat(b"DistantLODLightsSOA");
pub const CLODLIGHT: u32 = joaat(b"CLODLight");
pub const CDISTANTLODLIGHT: u32 = joaat(b"CDistantLODLight");
const FLOAT_XYZ: u32 = joaat(b"FloatXYZ");
const GRASS_LIST: u32 = joaat(b"GrassInstanceList");
const OCCLUDE_MODELS: u32 = joaat(b"occludeModels");
pub const GRASS_BATCH: u32 = joaat(b"rage__fwGrassInstanceListDef");
pub const GRASS_INSTANCE: u32 = joaat(b"rage__fwGrassInstanceListDef__InstanceData");
pub const OCCLUDE_MODEL: u32 = joaat(b"OccludeModel");
/// `CMapData`'s size, when the schema does not say.
const MAP_DATA_SIZE: usize = 512;

/// The header of a new map file.
#[derive(Debug, Clone, Copy, Default)]
pub struct NewMap {
    pub name: u32,
    pub parent: u32,
    pub flags: u32,
    pub content_flags: u32,
}

/// The types a map file's infos must cover for the parts this writer fills.
pub const REQUIRED: [u32; 2] = [CMAPDATA, CENTITYDEF];

/// Writes a map file: `src`'s parts with `ch` applied, or a new one with `new`'s header when
/// there is no source. `None` when `schema` lacks the map data's info.
pub fn write_ymap(
    src: Option<&Resource<'_>>,
    schema: &Schema,
    ch: &YmapChanges,
    new: NewMap,
) -> Option<Vec<u8>> {
    let size = schema.size_of(CMAPDATA)?.max(MAP_DATA_SIZE);
    let mut w = MetaWriter::new(CMAPDATA, size);
    let meta = src.map(Meta::new);
    let map = src.and_then(MapData::from_ymap);
    let (lights_lod, lights_far) = (ch.lod_lights.is_some(), ch.distant_lights.is_some());
    let (grass, occluders) = (ch.grass.is_some(), ch.occlude_models.is_some());
    let skip = |n: u32| {
        matches!(n, ENTITIES | CAR_GENS | TCMS | BOXES)
            || (n == LOD_LIGHTS && lights_lod)
            || (n == DISTANT_LIGHTS && lights_far)
            || (n == GRASS_LIST && grass)
            || (n == OCCLUDE_MODELS && occluders)
    };

    let mut root = match (&meta, &map) {
        (Some(m), Some(md)) => w.copy_struct(schema, m, CMAPDATA, md.0.data, &skip),
        _ => {
            let mut r = vec![0u8; size];
            r[8..12].copy_from_slice(&new.name.to_le_bytes());
            r[12..16].copy_from_slice(&new.parent.to_le_bytes());
            r[16..20].copy_from_slice(&new.flags.to_le_bytes());
            r[20..24].copy_from_slice(&new.content_flags.to_le_bytes());
            // Empty extents, widened below.
            for k in 0..3 {
                for base in [32, 64] {
                    r[base + k * 4..base + k * 4 + 4].copy_from_slice(&f32::MAX.to_le_bytes());
                    r[base + 16 + k * 4..base + 20 + k * 4]
                        .copy_from_slice(&f32::MIN.to_le_bytes());
                }
            }
            r
        }
    };

    // Entities: the kept ones copied with their extensions and edits, then the added ones.
    let mut ptrs = Vec::new();
    let mut template: Option<Vec<u8>> = None;
    if let (Some(m), Some(md)) = (&meta, &map) {
        let ents: Vec<_> = md.0.struct_ptrs(96).collect();
        let own = crate::map_fix::own_links(md);
        let mut remap = vec![-1i32; ents.len()];
        let mut n = 0;
        for (i, slot) in remap.iter_mut().enumerate() {
            if !ch.deleted.contains(&i) {
                *slot = n;
                n += 1;
            }
        }
        for (i, e) in ents.iter().enumerate() {
            if remap[i] < 0 {
                continue;
            }
            let mut b = w.copy_struct(schema, m, e.name, e.data, &|_| false);
            if template.is_none() && e.name == CENTITYDEF {
                template = Some(b.clone());
            }
            if let Some((_, f)) = ch.edits.iter().find(|(k, _)| *k == i) {
                f.write(&mut b, 0);
            }
            // A LOD parent in the parent map file keeps its place there.
            if own.get(i) == Some(&true) {
                let parent = i32::from_le_bytes(b[72..76].try_into().ok()?);
                let np =
                    usize::try_from(parent).ok().and_then(|p| remap.get(p).copied()).unwrap_or(-1);
                b[72..76].copy_from_slice(&np.to_le_bytes());
            }
            if let Some((_, l)) = ch.links.iter().find(|(k, _)| *k == i) {
                l.write(&mut b, 0);
            }
            ptrs.push(w.add(e.name, &b));
        }
    }
    let template = template.unwrap_or_else(blank_entity);
    let entity_size = schema.size_of(CENTITYDEF).unwrap_or(128);
    for (k, f) in ch.added.iter().enumerate() {
        let mut e = template.clone();
        e.resize(entity_size, 0);
        // No extensions, no LOD links, an orphan HD entity with a fresh id.
        e[96..112].fill(0);
        f.write(&mut e, 0);
        e[72..76].copy_from_slice(&(-1i32).to_le_bytes());
        e[84..88].copy_from_slice(&5i32.to_le_bytes());
        e[88..92].copy_from_slice(&0u32.to_le_bytes());
        // The prefix stays as first written, so saving a file again keeps its guids.
        let guid = joaat(format!("rcw{:?}{k}", f.position).as_bytes());
        e[16..20].copy_from_slice(&guid.to_le_bytes());
        if let Some(l) = ch.added_links.get(k) {
            l.write(&mut e, 0);
        }
        ptrs.push(w.add(CENTITYDEF, &e));
    }
    let entities = if ptrs.is_empty() { 0 } else { w.add_pointers(&ptrs) };
    write_array(&mut root, 96, entities, ptrs.len());

    // The inline arrays.
    inline::<CarGenFields>(
        &mut w,
        &mut root,
        &map,
        &ch.car_gen_edits,
        &ch.car_gen_deleted,
        &ch.car_gen_added,
    );
    inline::<TimeCycleModifier>(
        &mut w,
        &mut root,
        &map,
        &ch.tcm_edits,
        &ch.tcm_deleted,
        &ch.tcm_added,
    );
    inline::<BoxOccluder>(&mut w, &mut root, &map, &ch.box_edits, &ch.box_deleted, &ch.box_added);

    // Extents: widened to what was added (and, for a new file, set from it).
    let grown =
        ch.added
            .iter()
            .map(|f| (f.position, f.lod_dist.max(50.), 5.))
            .chain(ch.car_gen_added.iter().map(|c| (c.position, 100., 5.)))
            .chain(ch.box_added.iter().map(|b| (b.centre, 100., 5.)))
            .chain(ch.tcm_added.iter().flat_map(|t| {
                [(t.aabb.min, t.range.max(50.), 0.), (t.aabb.max, t.range.max(50.), 0.)]
            }))
            .chain(ch.grass.iter().flatten().filter(|g| !g.instances.is_empty()).flat_map(|g| {
                let r = g.lod_dist as f32;
                [(g.min, r, 0.), (g.max, r, 0.)]
            }));
    let rd = |r: &[u8], at: usize| f32::from_le_bytes(r[at..at + 4].try_into().unwrap());
    for (p, stream_pad, entity_pad) in grown {
        for (base, pad) in [(32usize, stream_pad), (64, entity_pad)] {
            for k in 0..3 {
                let (lo, hi) = (base + k * 4, base + 16 + k * 4);
                let (a, b) = (rd(&root, lo).min(p[k] - pad), rd(&root, hi).max(p[k] + pad));
                root[lo..lo + 4].copy_from_slice(&a.to_le_bytes());
                root[hi..hi + 4].copy_from_slice(&b.to_le_bytes());
            }
        }
    }
    if let Some((streaming, entities)) = ch.extents {
        for (base, b) in [(32usize, streaming), (64, entities)] {
            for k in 0..3 {
                root[base + k * 4..base + k * 4 + 4].copy_from_slice(&b.min[k].to_le_bytes());
                root[base + 16 + k * 4..base + 20 + k * 4].copy_from_slice(&b.max[k].to_le_bytes());
            }
        }
    }
    // A new file with nothing in it has zero extents rather than inverted ones.
    for base in [32usize, 64] {
        if rd(&root, base) > rd(&root, base + 16) {
            root[base..base + 32].fill(0);
        }
    }
    if let Some(h) = ch.header {
        root[8..12].copy_from_slice(&h.name.to_le_bytes());
        root[12..16].copy_from_slice(&h.parent.to_le_bytes());
        root[16..20].copy_from_slice(&h.flags.to_le_bytes());
        root[20..24].copy_from_slice(&h.content_flags.to_le_bytes());
    }

    if let Some(l) = &ch.lod_lights {
        write_lod_lights(&mut w, &mut root[256..392], l);
    }
    if let Some(l) = &ch.distant_lights {
        write_distant_lights(&mut w, &mut root[392..440], l);
    }
    if let Some(g) = &ch.grass {
        write_grass(&mut w, &mut root[176..224], g);
    }
    if let Some(o) = &ch.occlude_models {
        let mut arr = Vec::with_capacity(o.len() * 64);
        for m in o {
            let mut b = [0u8; 64];
            m.write(&mut w, &mut b);
            arr.extend_from_slice(&b);
        }
        let p = if o.is_empty() { 0 } else { w.add(OCCLUDE_MODEL, &arr) };
        write_array(&mut root, 144, p, o.len());
    }

    w.set_root(&root);
    let name = meta.map_or("", |m| m.name());
    Some(w.finish(schema, name))
}

/// One of `CMapData`'s inline arrays, rewritten: kept records with edits, then the added ones
/// written over the first record (or zeros).
fn inline<T: Record>(
    w: &mut MetaWriter,
    root: &mut [u8],
    map: &Option<MapData<'_>>,
    edits: &[(usize, T)],
    deleted: &[usize],
    added: &[T],
) {
    let (mut arr, mut name, mut template) = (Vec::new(), T::NAME, vec![0u8; T::STRIDE]);
    if let Some(md) = map {
        for (i, s) in md.0.structs(T::AT, T::STRIDE).enumerate() {
            let mut b = s.data.get(..T::STRIDE).map(<[u8]>::to_vec).unwrap_or_default();
            b.resize(T::STRIDE, 0);
            if i == 0 {
                name = s.name;
                template = b.clone();
            }
            if deleted.contains(&i) {
                continue;
            }
            if let Some((_, f)) = edits.iter().find(|(k, _)| *k == i) {
                f.write(&mut b, 0);
            }
            arr.extend(b);
        }
    }
    for f in added {
        let mut b = template.clone();
        f.write(&mut b, 0);
        arr.extend(b);
    }
    let n = arr.len() / T::STRIDE;
    let ptr = if n == 0 { 0 } else { w.add(name, &arr) };
    write_array(root, T::AT, ptr, n);
}

/// One LOD light: its distant half (position, colour) and its LOD half (the rest), which two
/// files hold at the same index (`distlodlights_*` and its child `lodlights_*`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LodLightFields {
    pub position: [f32; 3],
    /// `0xIIRRGGBB`: colour and intensity.
    pub rgbi: u32,
    pub direction: [f32; 3],
    pub falloff: f32,
    pub falloff_exponent: f32,
    /// Hours on (bits 0-23), state (24-25), type (26-28: 1 point, 2 spot, 4 capsule).
    pub time_and_state_flags: u32,
    pub hash: u32,
    pub cone_inner: u8,
    pub cone_outer_or_cap: u8,
    pub corona_intensity: u8,
}

impl LodLightFields {
    /// A new light with CodeWalker's defaults: a white point light on all day, pointing down,
    /// falling off over 10 m.
    pub fn new(position: [f32; 3]) -> Self {
        Self {
            position,
            rgbi: 0x7FFF_FFFF,
            direction: [0., 0., -1.],
            falloff: 10.,
            time_and_state_flags: 0x00FF_FFFF | (1 << 26),
            ..Default::default()
        }
    }

    pub fn light_type(&self) -> u32 {
        (self.time_and_state_flags >> 26) & 7
    }

    pub fn hours(&self) -> u32 {
        self.time_and_state_flags & 0xFF_FFFF
    }
}

/// Reads every LOD light of a distant lights file, with the LOD halves from its child file
/// when given (lights past the child's count keep defaults there).
pub fn read_lod_lights(distant: &MapData<'_>, lod: Option<&MapData<'_>>) -> Vec<LodLightFields> {
    let d = distant.distant_lod_lights();
    let pos = d.array_bytes(8, 12);
    let col: Vec<u32> = d.u32s(24).collect();
    let f32_at = |b: &[u8], i: usize| {
        b.get(i..i + 4).map_or(0., |x| f32::from_le_bytes(x.try_into().unwrap()))
    };
    let mut out: Vec<LodLightFields> = pos
        .as_chunks::<12>()
        .0
        .iter()
        .enumerate()
        .map(|(i, p)| LodLightFields {
            position: [f32_at(p, 0), f32_at(p, 4), f32_at(p, 8)],
            rgbi: col.get(i).copied().unwrap_or(0),
            ..LodLightFields::new([0.; 3])
        })
        .collect();
    if let Some(l) = lod.map(|m| m.lod_lights()) {
        let dir = l.array_bytes(8, 12);
        let falloff = l.array_bytes(24, 4);
        let exp = l.array_bytes(40, 4);
        let flags: Vec<u32> = l.u32s(56).collect();
        let hash: Vec<u32> = l.u32s(72).collect();
        let (inner, outer, corona) =
            (l.array_bytes(88, 1), l.array_bytes(104, 1), l.array_bytes(120, 1));
        for (i, o) in out.iter_mut().enumerate() {
            if dir.len() >= i * 12 + 12 {
                o.direction =
                    [f32_at(dir, i * 12), f32_at(dir, i * 12 + 4), f32_at(dir, i * 12 + 8)];
            }
            o.falloff = f32_at(falloff, i * 4);
            o.falloff_exponent = f32_at(exp, i * 4);
            o.time_and_state_flags = flags.get(i).copied().unwrap_or(o.time_and_state_flags);
            o.hash = hash.get(i).copied().unwrap_or(0);
            o.cone_inner = inner.get(i).copied().unwrap_or(0);
            o.cone_outer_or_cap = outer.get(i).copied().unwrap_or(0);
            o.corona_intensity = corona.get(i).copied().unwrap_or(0);
        }
    }
    out
}

/// Writes one structure-of-arrays array: the header at `at` in `soa`, the data in a block.
fn soa_array(w: &mut MetaWriter, soa: &mut [u8], at: usize, ty: u32, data: &[u8], n: usize) {
    let p = if n == 0 { 0 } else { w.add(ty, data) };
    write_array(soa, at, p, n);
}

fn write_lod_lights(w: &mut MetaWriter, soa: &mut [u8], l: &[LodLightFields]) {
    use crate::meta_write::{BYTE, FLOAT, UINT};
    let n = l.len();
    let f3: Vec<u8> = l.iter().flat_map(|x| x.direction).flat_map(f32::to_le_bytes).collect();
    let f = |g: fn(&LodLightFields) -> f32| -> Vec<u8> {
        l.iter().flat_map(|x| g(x).to_le_bytes()).collect()
    };
    let u = |g: fn(&LodLightFields) -> u32| -> Vec<u8> {
        l.iter().flat_map(|x| g(x).to_le_bytes()).collect()
    };
    let b = |g: fn(&LodLightFields) -> u8| -> Vec<u8> { l.iter().map(g).collect() };
    soa_array(w, soa, 8, FLOAT_XYZ, &f3, n);
    soa_array(w, soa, 24, FLOAT, &f(|x| x.falloff), n);
    soa_array(w, soa, 40, FLOAT, &f(|x| x.falloff_exponent), n);
    soa_array(w, soa, 56, UINT, &u(|x| x.time_and_state_flags), n);
    soa_array(w, soa, 72, UINT, &u(|x| x.hash), n);
    soa_array(w, soa, 88, BYTE, &b(|x| x.cone_inner), n);
    soa_array(w, soa, 104, BYTE, &b(|x| x.cone_outer_or_cap), n);
    soa_array(w, soa, 120, BYTE, &b(|x| x.corona_intensity), n);
}

fn write_distant_lights(w: &mut MetaWriter, soa: &mut [u8], l: &[LodLightFields]) {
    use crate::meta_write::UINT;
    let n = l.len();
    let pos: Vec<u8> = l.iter().flat_map(|x| x.position).flat_map(f32::to_le_bytes).collect();
    let col: Vec<u8> = l.iter().flat_map(|x| x.rgbi.to_le_bytes()).collect();
    soa_array(w, soa, 8, FLOAT_XYZ, &pos, n);
    soa_array(w, soa, 24, UINT, &col, n);
    // The street light count leads the list; keep it within it.
    let streets = u16::from_le_bytes([soa[40], soa[41]]).min(n as u16);
    soa[40..42].copy_from_slice(&streets.to_le_bytes());
}

/// A grass batch (`rage::fwGrassInstanceListDef`): one archetype placed many times in a box.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GrassBatchFields {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub scale_range: [f32; 3],
    pub archetype: u32,
    pub lod_dist: u32,
    pub lod_fade_start_dist: f32,
    pub lod_inst_fade_range: f32,
    pub orient_to_terrain: f32,
    /// As stored, four words each: see [`crate::map::GrassBatch::raw_instances`].
    pub instances: Vec<[u32; 4]>,
}

impl GrassBatchFields {
    fn write(&self, w: &mut MetaWriter, d: &mut [u8]) {
        let f = |d: &mut [u8], at: usize, v: f32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        for k in 0..3 {
            f(d, k * 4, self.min[k]);
            f(d, 16 + k * 4, self.max[k]);
            f(d, 32 + k * 4, self.scale_range[k]);
        }
        d[48..52].copy_from_slice(&self.archetype.to_le_bytes());
        d[52..56].copy_from_slice(&self.lod_dist.to_le_bytes());
        f(d, 56, self.lod_fade_start_dist);
        f(d, 60, self.lod_inst_fade_range);
        f(d, 64, self.orient_to_terrain);
        let bytes: Vec<u8> =
            self.instances.iter().flatten().flat_map(|x| x.to_le_bytes()).collect();
        let n = self.instances.len();
        let p = if n == 0 { 0 } else { w.add(GRASS_INSTANCE, &bytes) };
        write_array(d, 72, p, n);
    }
}

/// Writes `rage::fwInstancedMapData`'s grass list over `inst` (its 48 bytes).
fn write_grass(w: &mut MetaWriter, inst: &mut [u8], g: &[GrassBatchFields]) {
    let mut arr = vec![0u8; g.len() * 96];
    for (b, d) in g.iter().zip(arr.as_chunks_mut::<96>().0.iter_mut()) {
        b.write(w, d);
    }
    let p = if g.is_empty() { 0 } else { w.add(GRASS_BATCH, &arr) };
    write_array(inst, 32, p, g.len());
}

/// An occlusion mesh (`OccludeModel`): up to 256 vertices and byte triangle indices.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OccludeModelFields {
    pub vertices: Vec<[f32; 3]>,
    /// Three per triangle, into `vertices`.
    pub indices: Vec<u8>,
    pub flags: u32,
}

impl OccludeModelFields {
    /// Reads one from its `OccludeModel` record: float3 vertices then byte indices, in one
    /// data block.
    pub fn read(m: &crate::meta::MStruct<'_>) -> Self {
        let size = m.u32(32) as usize;
        let vbytes = m.u16(48) as usize;
        let data = m.meta.resolve(m.u32(40)).map_or(&[][..], |b| b.data);
        let data = data.get(..size.min(data.len())).unwrap_or(&[]);
        let vertices = data
            .get(..vbytes.min(data.len()))
            .unwrap_or(&[])
            .as_chunks::<12>()
            .0
            .iter()
            .map(|c| {
                let f = |i: usize| f32::from_le_bytes(c[i..i + 4].try_into().unwrap());
                [f(0), f(4), f(8)]
            })
            .collect();
        let mut indices = data.get(vbytes.min(data.len())..).unwrap_or(&[]).to_vec();
        indices.truncate(indices.len() / 3 * 3);
        Self { vertices, indices, flags: m.u32(52) }
    }

    /// The triangles' corners.
    pub fn triangles(&self) -> Vec<[[f32; 3]; 3]> {
        let v = |i: u8| self.vertices.get(i as usize).copied().unwrap_or_default();
        self.indices.as_chunks::<3>().0.iter().map(|t| [v(t[0]), v(t[1]), v(t[2])]).collect()
    }

    /// Builds one from triangles, sharing equal corners, as CodeWalker does; corners past the
    /// 256th fall back to the first.
    pub fn from_triangles(tris: &[[[f32; 3]; 3]], flags: u32) -> Self {
        let mut vertices: Vec<[f32; 3]> = Vec::new();
        let mut seen: std::collections::HashMap<[u32; 3], u8> = Default::default();
        let mut indices = Vec::with_capacity(tris.len() * 3);
        for t in tris {
            for c in t {
                let key = c.map(f32::to_bits);
                let i = match seen.get(&key) {
                    Some(&i) => i,
                    None if vertices.len() < 256 => {
                        let i = vertices.len() as u8;
                        seen.insert(key, i);
                        vertices.push(*c);
                        i
                    }
                    None => 0,
                };
                indices.push(i);
            }
        }
        Self { vertices, indices, flags }
    }

    /// The box around the vertices.
    pub fn bounds(&self) -> ([f32; 3], [f32; 3]) {
        let mut mn = [f32::MAX; 3];
        let mut mx = [f32::MIN; 3];
        for v in &self.vertices {
            for k in 0..3 {
                mn[k] = mn[k].min(v[k]);
                mx[k] = mx[k].max(v[k]);
            }
        }
        if self.vertices.is_empty() { ([0.; 3], [0.; 3]) } else { (mn, mx) }
    }

    /// Writes the record into `d` (64 bytes) and its data block into `w`, as CodeWalker's
    /// `BuildData` lays it out.
    fn write(&self, w: &mut MetaWriter, d: &mut [u8]) {
        let (mn, mx) = self.bounds();
        let f = |d: &mut [u8], at: usize, v: f32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        for k in 0..3 {
            f(d, k * 4, mn[k]);
            f(d, 16 + k * 4, mx[k]);
        }
        f(d, 12, mn[0]);
        f(d, 28, mx[0]);
        let mut data: Vec<u8> =
            self.vertices.iter().flatten().flat_map(|x| x.to_le_bytes()).collect();
        let vbytes = data.len();
        data.extend_from_slice(&self.indices);
        d[32..36].copy_from_slice(&(data.len() as u32).to_le_bytes());
        let p = if data.is_empty() { 0 } else { w.add_block(crate::meta_write::BYTE, &data) };
        d[40..44].copy_from_slice(&p.to_le_bytes());
        d[48..50].copy_from_slice(&(vbytes as u16).to_le_bytes());
        let tris = (self.indices.len() / 3) as u16 | 0x8000;
        d[50..52].copy_from_slice(&tris.to_le_bytes());
        d[52..56].copy_from_slice(&self.flags.to_le_bytes());
    }
}

/// The editable fields of an archetype (`CBaseArchetypeDef`'s first 120 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ArchetypeFields {
    pub lod_dist: f32,
    pub flags: u32,
    pub special_attribute: u32,
    pub bb_min: [f32; 3],
    pub bb_max: [f32; 3],
    pub bs_centre: [f32; 3],
    pub bs_radius: f32,
    pub hd_texture_dist: f32,
    pub name: u32,
    pub texture_dictionary: u32,
    pub clip_dictionary: u32,
    pub drawable_dictionary: u32,
    pub physics_dictionary: u32,
    /// 0 uninitialized, 1 fragment, 2 drawable, 3 drawable dictionary, 4 assetless.
    pub asset_type: i32,
    pub asset_name: u32,
}

impl ArchetypeFields {
    /// A new archetype with CodeWalker's defaults: a drawable, 60 m LOD distance, 15 m HD
    /// texture distance.
    pub fn new(name: u32) -> Self {
        Self {
            name,
            asset_name: name,
            asset_type: 2,
            lod_dist: 60.,
            hd_texture_dist: 15.,
            ..Default::default()
        }
    }

    /// An archetype for a drawable, as CodeWalker's "New archetypes from YDR" fills one in:
    /// named after the file, its bounds, and its own texture and collision dictionaries when
    /// it embeds them.
    pub fn from_drawable(name: &str, d: &crate::drawable::Drawable<'_>) -> Self {
        let hash = joaat(name.to_ascii_lowercase().as_bytes());
        let aabb = d.aabb();
        let (centre, radius) = d.sphere();
        let embedded_textures = d.shader_group().and_then(|g| g.texture_dictionary()).is_some();
        Self {
            name: hash,
            asset_name: hash,
            asset_type: 2,
            flags: 32,
            bb_min: aabb.min,
            bb_max: aabb.max,
            bs_centre: centre,
            bs_radius: radius,
            hd_texture_dist: 60.,
            lod_dist: 60.,
            texture_dictionary: if embedded_textures { hash } else { 0 },
            physics_dictionary: if d.bound().is_some() { hash } else { 0 },
            ..Default::default()
        }
    }

    pub fn write(&self, d: &mut [u8], at: usize) {
        let mut put = |o: usize, b: [u8; 4]| {
            if let Some(s) = d.get_mut(at + o..at + o + 4) {
                s.copy_from_slice(&b);
            }
        };
        put(8, self.lod_dist.to_le_bytes());
        put(12, self.flags.to_le_bytes());
        put(16, self.special_attribute.to_le_bytes());
        for k in 0..3 {
            put(32 + k * 4, self.bb_min[k].to_le_bytes());
            put(48 + k * 4, self.bb_max[k].to_le_bytes());
            put(64 + k * 4, self.bs_centre[k].to_le_bytes());
        }
        put(80, self.bs_radius.to_le_bytes());
        put(84, self.hd_texture_dist.to_le_bytes());
        put(88, self.name.to_le_bytes());
        put(92, self.texture_dictionary.to_le_bytes());
        put(96, self.clip_dictionary.to_le_bytes());
        put(100, self.drawable_dictionary.to_le_bytes());
        put(104, self.physics_dictionary.to_le_bytes());
        put(108, self.asset_type.to_le_bytes());
        put(112, self.asset_name.to_le_bytes());
    }
}

impl Archetype<'_> {
    pub fn fields(&self) -> ArchetypeFields {
        let (bs_centre, bs_radius) = self.sphere();
        let aabb = self.aabb();
        ArchetypeFields {
            lod_dist: self.lod_dist(),
            flags: self.flags(),
            special_attribute: self.special_attribute(),
            bb_min: aabb.min,
            bb_max: aabb.max,
            bs_centre,
            bs_radius,
            hd_texture_dist: self.hd_texture_dist(),
            name: self.name(),
            texture_dictionary: self.texture_dictionary(),
            clip_dictionary: self.clip_dictionary(),
            drawable_dictionary: self.drawable_dictionary(),
            physics_dictionary: self.physics_dictionary(),
            asset_type: self.asset_type(),
            asset_name: self.asset_name(),
        }
    }
}

/// Changes to a `.ytyp`: archetypes edited, removed (by index) and added, and interior
/// entities edited (by archetype and entity index).
#[derive(Debug, Clone, Default)]
pub struct YtypChanges {
    pub edits: Vec<(usize, ArchetypeFields)>,
    pub deleted: Vec<usize>,
    pub added: Vec<ArchetypeFields>,
    pub mlo_entity_edits: Vec<(usize, usize, crate::map::EntityFields)>,
    /// Interiors rewritten whole, by archetype index: entities, rooms, portals and entity
    /// sets. Takes the place of `mlo_entity_edits` for that archetype.
    pub mlo_edits: Vec<(usize, crate::mlo::MloContents)>,
}

/// The types a `.ytyp`'s infos must cover for the parts this writer fills.
pub const REQUIRED_TYPES: [u32; 2] = [CMAPTYPES, CBASEARCHETYPEDEF];

const ARCHETYPES: u32 = joaat(b"archetypes");
const MLO_ENTITIES: u32 = joaat(b"entities");

/// Writes a `.ytyp`: `src`'s parts with `ch` applied, or a new one named `name` when there is
/// no source. `None` when `schema` lacks `CMapTypes`.
pub fn write_ytyp(
    src: Option<&Resource<'_>>,
    schema: &Schema,
    ch: &YtypChanges,
    name: u32,
) -> Option<Vec<u8>> {
    let size = schema.size_of(CMAPTYPES)?.max(80);
    let mut w = MetaWriter::new(CMAPTYPES, size);
    let meta = src.map(Meta::new);
    let types = src.and_then(MapTypes::from_ytyp);
    let mut root = match (&meta, &types) {
        (Some(m), Some(t)) => w.copy_struct(schema, m, CMAPTYPES, t.0.data, &|n| n == ARCHETYPES),
        _ => {
            let mut r = vec![0u8; size];
            r[40..44].copy_from_slice(&name.to_le_bytes());
            r
        }
    };

    let mut ptrs = Vec::new();
    let mut template: Option<Vec<u8>> = None;
    if let (Some(m), Some(t)) = (&meta, &types) {
        for (i, a) in t.archetypes().enumerate() {
            if ch.deleted.contains(&i) {
                continue;
            }
            let edits: Vec<_> = ch
                .mlo_entity_edits
                .iter()
                .filter(|(ai, ..)| *ai == i)
                .map(|e| (e.1, e.2))
                .collect();
            let whole = ch.mlo_edits.iter().find(|(k, _)| *k == i).map(|e| &e.1);
            let mut b = if let Some(c) = whole.filter(|_| a.mlo().is_some()) {
                use crate::mlo::{AT_ENTITIES, AT_PORTALS, AT_ROOMS, AT_SETS};
                const SKIP: [u32; 4] =
                    [MLO_ENTITIES, joaat(b"rooms"), joaat(b"portals"), joaat(b"entitySets")];
                let mut b = w.copy_struct(schema, m, a.0.name, a.0.data, &|n| SKIP.contains(&n));
                // The entities as read, in child order, for what the edits do not cover.
                let originals: Vec<_> =
                    a.0.struct_ptrs(AT_ENTITIES)
                        .chain(a.0.structs(AT_SETS, 48).flat_map(|s| s.struct_ptrs(32)))
                        .collect();
                for at in [AT_ENTITIES, AT_ROOMS, AT_PORTALS, AT_SETS] {
                    write_array(&mut b, at, 0, 0);
                }
                c.write(&mut w, schema, Some(m), &originals, &mut b);
                b
            } else if edits.is_empty() {
                w.copy_struct(schema, m, a.0.name, a.0.data, &|_| false)
            } else {
                // The interior's entities, copied one by one so edits land in them.
                let mut b = w.copy_struct(schema, m, a.0.name, a.0.data, &|n| n == MLO_ENTITIES);
                let ents: Vec<u32> =
                    a.0.struct_ptrs(152)
                        .enumerate()
                        .map(|(k, e)| {
                            let mut eb = w.copy_struct(schema, m, e.name, e.data, &|_| false);
                            if let Some((_, f)) = edits.iter().find(|(ek, _)| *ek == k) {
                                f.write(&mut eb, 0);
                            }
                            w.add(e.name, &eb)
                        })
                        .collect();
                let p = if ents.is_empty() { 0 } else { w.add_pointers(&ents) };
                write_array(&mut b, 152, p, ents.len());
                b
            };
            if template.is_none() && a.0.name == CBASEARCHETYPEDEF {
                template = Some(b.clone());
            }
            if let Some((_, f)) = ch.edits.iter().find(|(k, _)| *k == i) {
                f.write(&mut b, 0);
            }
            ptrs.push(w.add(a.0.name, &b));
        }
    }
    let arch_size = schema.size_of(CBASEARCHETYPEDEF).unwrap_or(144);
    for f in &ch.added {
        let mut b = template.clone().unwrap_or_else(|| vec![0u8; arch_size]);
        b.resize(arch_size, 0);
        // No extensions.
        b[120..136].fill(0);
        f.write(&mut b, 0);
        ptrs.push(w.add(CBASEARCHETYPEDEF, &b));
    }
    let p = if ptrs.is_empty() { 0 } else { w.add_pointers(&ptrs) };
    write_array(&mut root, 24, p, ptrs.len());
    w.set_root(&root);
    Some(w.finish(schema, meta.map_or("", |m| m.name())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::EntityFields;
    use crate::meta::{Field, FieldType};
    use crate::meta_write::StructDef;

    fn f(name: &str, offset: u32, ty: u8, ref_index: i16, ref_key: u32) -> Field {
        Field {
            name: if name.is_empty() { 0x100 } else { joaat(name.as_bytes()) },
            offset,
            ty: FieldType::from_code(ty),
            sub: 0,
            ref_index,
            ref_key,
        }
    }

    fn schema() -> Schema {
        let mut s = Schema::default();
        let cg = <CarGenFields as Record>::NAME;
        let fields = vec![
            f("name", 8, 0x4A, 0, 0),
            f("", 0, 0x07, 0, 0),
            f("entities", 96, 0x52, 1, 0),
            f("", 0, 0x05, 0, cg),
            f("carGenerators", 240, 0x52, 3, 0),
        ];
        s.structs.insert(
            CMAPDATA,
            StructDef { name: CMAPDATA, key: 1, unknown: 0x400, size: 512, fields },
        );
        let fields = vec![f("archetypeName", 8, 0x4A, 0, 0), f("", 0, 0x07, 0, 0)];
        s.structs.insert(
            CENTITYDEF,
            StructDef { name: CENTITYDEF, key: 2, unknown: 0x400, size: 128, fields },
        );
        s.structs
            .insert(cg, StructDef { name: cg, key: 3, unknown: 0x400, size: 80, fields: vec![] });
        s
    }

    fn entity(archetype: u32, x: f32) -> EntityFields {
        EntityFields {
            archetype,
            position: [x, 2., 3.],
            rotation: [0., 0., 0., 1.],
            scale_xy: 1.,
            scale_z: 1.,
            lod_dist: 100.,
            ..Default::default()
        }
    }

    #[test]
    fn writes_lod_lights_into_both_files() {
        let s = schema();
        let mut a = LodLightFields::new([1., 2., 3.]);
        a.falloff_exponent = 8.;
        a.corona_intensity = 9;
        let b = LodLightFields { rgbi: 0x10203040, ..LodLightFields::new([4., 5., 6.]) };
        let ch = YmapChanges {
            distant_lights: Some(vec![a, b]),
            lod_lights: Some(vec![a, b]),
            ..Default::default()
        };
        let file = write_ymap(None, &s, &ch, NewMap::default()).unwrap();
        let res = Resource::from_file(&file).unwrap();
        let m = MapData::from_ymap(&res).unwrap();
        let back = read_lod_lights(&m, Some(&m));
        assert_eq!(back, [a, b]);
        assert_eq!(read_lod_lights(&m, None)[1].rgbi, 0x10203040);
    }

    #[test]
    fn writes_grass_and_occlusion_meshes_and_keeps_them() {
        let mut s = schema();
        let inst = joaat(b"rage__fwInstancedMapData");
        let defs = [
            (
                inst,
                48,
                vec![f("", 0, 0x05, 0, GRASS_BATCH), f("GrassInstanceList", 32, 0x52, 0, 0)],
            ),
            (
                GRASS_BATCH,
                96,
                vec![f("", 0, 0x05, 0, GRASS_INSTANCE), f("InstanceList", 72, 0x52, 0, 0)],
            ),
            (GRASS_INSTANCE, 16, vec![]),
            (OCCLUDE_MODEL, 64, vec![f("verts", 40, 0x59, 0, 0)]),
        ];
        for (k, (name, size, fields)) in defs.into_iter().enumerate() {
            s.structs
                .insert(name, StructDef { name, key: 10 + k as u32, unknown: 0x400, size, fields });
        }
        let m = s.structs.get_mut(&CMAPDATA).unwrap();
        let n = m.fields.len() as i16;
        m.fields.extend([
            f("instancedData", 176, 0x05, 0, inst),
            f("", 0, 0x05, 0, OCCLUDE_MODEL),
            f("occludeModels", 144, 0x52, n + 1, 0),
        ]);

        let g = GrassBatchFields {
            min: [0., 0., 0.],
            max: [10., 10., 2.],
            scale_range: [0.5, 1.5, 0.2],
            archetype: 77,
            lod_dist: 60,
            orient_to_terrain: 1.,
            instances: vec![[1, 2, 3, 4], [5, 6, 7, 8]],
            ..Default::default()
        };
        let tris = [
            [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            [[1., 0., 0.], [1., 1., 0.], [0., 1., 0.]],
        ];
        let o = OccludeModelFields::from_triangles(&tris, 3);
        assert_eq!(o.vertices.len(), 4);
        let ch = YmapChanges {
            grass: Some(vec![g.clone()]),
            occlude_models: Some(vec![o.clone()]),
            ..Default::default()
        };
        let file = write_ymap(None, &s, &ch, NewMap::default()).unwrap();
        let check = |file: &[u8]| {
            let res = Resource::from_file(file).unwrap();
            let m = MapData::from_ymap(&res).unwrap();
            let got: Vec<_> = m.grass_batches().map(|b| b.fields()).collect();
            assert_eq!(got, std::slice::from_ref(&g));
            let got: Vec<_> = m.occlude_model_fields().collect();
            assert_eq!(got, std::slice::from_ref(&o));
            assert_eq!(got[0].triangles(), tris);
        };
        check(&file);
        // Saved again from itself with no changes to them, both are copied across.
        let res = Resource::from_file(&file).unwrap();
        let again = write_ymap(Some(&res), &s, &YmapChanges::default(), NewMap::default()).unwrap();
        check(&again);
    }

    #[test]
    fn writes_a_new_ytyp_and_edits_it() {
        let mut s = Schema::default();
        let fields =
            vec![f("", 0, 0x07, 0, 0), f("archetypes", 24, 0x52, 0, 0), f("name", 40, 0x4A, 0, 0)];
        s.structs.insert(
            CMAPTYPES,
            StructDef { name: CMAPTYPES, key: 1, unknown: 0x400, size: 80, fields },
        );
        s.structs.insert(
            CBASEARCHETYPEDEF,
            StructDef {
                name: CBASEARCHETYPEDEF,
                key: 2,
                unknown: 0x400,
                size: 144,
                fields: vec![],
            },
        );
        let ch = YtypChanges {
            added: vec![ArchetypeFields::new(5), ArchetypeFields::new(6)],
            ..Default::default()
        };
        let file = write_ytyp(None, &s, &ch, 42).unwrap();
        let res = Resource::from_file(&file).unwrap();
        let t = MapTypes::from_ytyp(&res).unwrap();
        assert_eq!(t.name(), 42);
        let names: Vec<u32> = t.archetypes().map(|a| a.name()).collect();
        assert_eq!(names, [5, 6]);
        assert_eq!(t.archetypes().next().unwrap().fields(), ArchetypeFields::new(5));

        let mut e = ArchetypeFields::new(7);
        e.lod_dist = 300.;
        let ch = YtypChanges { deleted: vec![0], edits: vec![(1, e)], ..Default::default() };
        let out = write_ytyp(Some(&res), &s, &ch, 0).unwrap();
        let res2 = Resource::from_file(&out).unwrap();
        let t2 = MapTypes::from_ytyp(&res2).unwrap();
        assert_eq!(t2.name(), 42);
        let a: Vec<ArchetypeFields> = t2.archetypes().map(|a| a.fields()).collect();
        assert_eq!(a, [e]);
    }

    #[test]
    fn writes_a_new_map_and_edits_it() {
        let s = schema();
        let ch = YmapChanges {
            added: vec![entity(11, 1.), entity(12, 200.)],
            car_gen_added: vec![CarGenFields {
                model: 77,
                position: [5., 5., 5.],
                ..Default::default()
            }],
            ..Default::default()
        };
        let file = write_ymap(None, &s, &ch, NewMap { name: 99, ..Default::default() }).unwrap();
        let res = Resource::from_file(&file).unwrap();
        let m = MapData::from_ymap(&res).unwrap();
        assert_eq!(m.name(), 99);
        let ents: Vec<u32> = m.entities().map(|e| e.archetype()).collect();
        assert_eq!(ents, [11, 12]);
        assert_eq!(m.car_generators().map(|c| c.model()).collect::<Vec<_>>(), [77]);
        assert_eq!(m.0.meta.struct_infos().len(), 3);
        let min = m.0.vec3(32);
        assert!(min[0] <= 1. - 50.);

        // Rewritten from itself: one removed, one edited, one added.
        let mut e = entity(13, 9.);
        e.lod_dist = 30.;
        let ch = YmapChanges {
            deleted: vec![0],
            edits: vec![(1, entity(21, 200.))],
            added: vec![e],
            car_gen_deleted: vec![0],
            ..Default::default()
        };
        let out = write_ymap(Some(&res), &s, &ch, NewMap::default()).unwrap();
        let res2 = Resource::from_file(&out).unwrap();
        let m2 = MapData::from_ymap(&res2).unwrap();
        assert_eq!(m2.name(), 99);
        assert_eq!(m2.entities().map(|e| e.archetype()).collect::<Vec<_>>(), [21, 13]);
        assert_eq!(m2.car_generators().len(), 0);
    }

    #[test]
    fn removals_leave_links_into_the_parent_file() {
        use crate::map::{LOD_IN_PARENT_MAP, LodLink, rebuild_ymap};
        use crate::map_fix::{FixInputs, add_child_counts, finalize_ymap, remap_parents};
        let s = schema();
        let link = |parent_index, lod_level| LodLink { parent_index, lod_level, ..LodLink::ORPHAN };
        // A prop, a LOD, its child here, and two whose LODs are in the parent file.
        let ch = YmapChanges {
            added: (0..5)
                .map(|k| {
                    let mut e = entity(20 + k, k as f32);
                    e.flags = if k > 2 { LOD_IN_PARENT_MAP } else { 0 };
                    e
                })
                .collect(),
            added_links: vec![link(-1, 5), link(-1, 1), link(1, 0), link(1, 0), link(12, 0)],
            ..Default::default()
        };
        let new = NewMap { name: 99, parent: 98, ..Default::default() };
        let file = write_ymap(None, &s, &ch, new).unwrap();
        let links = |f: &[u8]| {
            let r = Resource::from_file(f).unwrap();
            let m = MapData::from_ymap(&r).unwrap();
            m.entities().map(|e| e.parent_index()).collect::<Vec<_>>()
        };
        assert_eq!(links(&file), [-1, -1, 1, 1, 12]);
        let del = YmapChanges { deleted: vec![0], ..Default::default() };
        let patched = rebuild_ymap(Resource::from_file(&file).unwrap(), &del).unwrap();
        assert_eq!(links(&patched), [-1, 0, 1, 12]);
        let res = Resource::from_file(&file).unwrap();
        let whole = write_ymap(Some(&res), &s, &del, NewMap::default()).unwrap();
        assert_eq!(links(&whole), [-1, 0, 1, 12]);

        // The parent file losing its first entity moves only the links into it.
        let remap: Vec<Option<u32>> = (0..13u32).map(|i| i.checked_sub(1)).collect();
        let (moved, n) = remap_parents(Resource::from_file(&file).unwrap(), &remap).unwrap();
        assert_eq!((links(&moved.unwrap()), n), (vec![-1, -1, 1, 0, 11], 2));
        // Each file counts the children that are its own.
        let mut counts = vec![0u32; 13];
        add_child_counts(&MapData::from_ymap(&res).unwrap(), &mut counts);
        assert_eq!((counts[1], counts[12], counts.iter().sum::<u32>()), (1, 1, 2));
        let inp = FixInputs { child_counts: Some(&[0; 5]), ..Default::default() };
        let (out, _) = finalize_ymap(Resource::from_file(&file).unwrap(), &inp).unwrap();
        let res = Resource::from_file(&out.unwrap()).unwrap();
        let m = MapData::from_ymap(&res).unwrap();
        assert_eq!(m.entities().map(|e| e.num_children()).collect::<Vec<_>>(), [0, 1, 0, 0, 0]);
    }

    #[test]
    fn finalize_sets_flags_extents_and_child_counts() {
        use crate::map_fix::{ArchetypeBounds, FixInputs, finalize_ymap, remap_parents};
        let s = schema();
        let ch = YmapChanges { added: vec![entity(11, 0.), entity(12, 10.)], ..Default::default() };
        let file = write_ymap(None, &s, &ch, NewMap { name: 99, ..Default::default() }).unwrap();
        let bounds = |a: u32| {
            (a == 11).then_some(ArchetypeBounds {
                aabb: crate::drawable::Aabb { min: [-1.; 3], max: [1.; 3] },
                lod_dist: 0.,
            })
        };
        let kids = [3u32, 0];
        let inp =
            FixInputs { archetype: Some(&bounds), child_counts: Some(&kids), ..Default::default() };
        let (out, rep) = finalize_ymap(Resource::from_file(&file).unwrap(), &inp).unwrap();
        let out = out.unwrap();
        assert_eq!(rep.missing_archetypes, [12]);
        assert_eq!(rep.child_counts, 1);
        let res = Resource::from_file(&out).unwrap();
        let m = MapData::from_ymap(&res).unwrap();
        // Both are orphan HD entities: content flag 1 only.
        assert_eq!((m.flags(), m.content_flags()), (0, 1));
        let e = m.entities_extents();
        assert_eq!(e.min, [-1., 1., 2.]);
        assert_eq!(e.max, [10., 3., 4.]);
        let st = m.streaming_extents();
        assert_eq!(st.min, [-101., -99., -98.]);
        assert_eq!(st.max, [110., 103., 104.]);
        assert_eq!(m.entities().map(|e| e.num_children()).collect::<Vec<_>>(), [3, 0]);
        // Up to date: nothing to write.
        assert!(finalize_ymap(Resource::from_file(&out).unwrap(), &inp).unwrap().0.is_none());
        // No parent links to move.
        assert!(
            remap_parents(Resource::from_file(&out).unwrap(), &[None, Some(0)])
                .unwrap()
                .0
                .is_none()
        );
    }
}
