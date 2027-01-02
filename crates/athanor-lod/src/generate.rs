//! Generation from map files: the HD entities picked out of them, the hierarchy and its proxies
//! built over them, occluders made from them, and every file written: the LOD and SLOD map
//! files, a `.ytyp` for the proxies, the proxies' meshes, and the source map files again with
//! their entities linked to the LODs and their occluders added.

use std::collections::HashMap;

use athanor_crypto::hash::joaat;
use athanor_formats::drawable::Aabb;
use athanor_formats::map::{
    BOXOCCLUDER, CBASEARCHETYPEDEF, CENTITYDEF, CMAPDATA, CMAPTYPES, EntityFields,
    LOD_IN_PARENT_MAP, LodLevel, LodLink, MapData, YmapChanges,
};
use athanor_formats::map_write::{
    ArchetypeFields, NewMap, OCCLUDE_MODEL, YtypChanges, write_ymap, write_ytyp,
};
use athanor_formats::meta_write::Schema;
use athanor_formats::res::Resource;
use athanor_game::WorldIndex;
use athanor_world::math::Vec3;
use rayon::prelude::*;

use crate::hierarchy::{
    self, HdEntity, Hierarchy, LEVEL_NAMES, Model as NodeModel, Options, level_code,
};
use crate::occlude::{OccluderOptions, OrientedBox, boxes_to_models, solid_boxes, yaw_of_stored};
use crate::proxy::{Proxy, ProxyOptions, build_proxies, placement, to_obj};
use crate::source::{Detail, ModelSource};

/// A map file to generate from.
pub struct SourceMap<'a> {
    /// The file's name without extension.
    pub name: String,
    pub res: Resource<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OccluderKind {
    /// Box occluders: the cheapest for the game, turned about Z only.
    Boxes,
    /// Occlusion meshes made of the boxes.
    Meshes,
}

#[derive(Debug, Clone)]
pub struct Settings {
    /// What the generated files are named after: `<base>_lod.ymap`, `<base>_slod1.ymap`, ...
    pub base: String,
    /// The hierarchy to build, if any.
    pub lod: Option<Options>,
    pub proxy: ProxyOptions,
    /// Occluders to make, if any.
    pub occluders: Option<(OccluderOptions, OccluderKind)>,
    /// LOD models given for HD archetypes, by name hash.
    pub lod_models: HashMap<u32, u32>,
    /// Also look for LOD models named after the HD archetype: `<name>_lod` or `lod_<name>`.
    pub match_names: bool,
    /// Proxy meshes as OBJ files under `proxies/`.
    pub write_obj: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base: "custom".into(),
            lod: Some(Options::default()),
            proxy: ProxyOptions::default(),
            occluders: None,
            lod_models: HashMap::new(),
            match_names: true,
            write_obj: true,
        }
    }
}

/// What generation made.
#[derive(Debug, Clone, Default)]
pub struct Generated {
    /// File names (with folders below the output folder) and contents.
    pub files: Vec<(String, Vec<u8>)>,
    /// What was done and what was left out, and why, for the user.
    pub notes: Vec<String>,
    pub hierarchy: Hierarchy,
    pub occluders: usize,
}

/// The structures generation writes, which the schema must hold.
pub fn required_types(s: &Settings) -> Vec<u32> {
    let mut v = vec![CMAPDATA, CENTITYDEF];
    if s.lod.is_some() {
        v.extend([CMAPTYPES, CBASEARCHETYPEDEF]);
    }
    match s.occluders.map(|o| o.1) {
        Some(OccluderKind::Boxes) => v.push(BOXOCCLUDER),
        Some(OccluderKind::Meshes) => v.push(OCCLUDE_MODEL),
        None => {}
    }
    v
}

/// Structure infos for writing: the sources' own, then the game's map and type files read
/// until every type `need` lists is found.
pub fn gather_schema(
    fs: &athanor_game::GameFs,
    world: &WorldIndex,
    sources: &[&Resource<'_>],
    need: &[u32],
) -> Schema {
    let mut schema = Schema::default();
    for r in sources {
        schema.absorb(&athanor_formats::meta::Meta::new(r));
    }
    let missing = |s: &Schema| need.iter().any(|n| !s.has(*n));
    if missing(&schema) {
        let files = world
            .ymaps
            .iter()
            .map(|y| y.file)
            .chain(fs.files_of(athanor_game::FileKind::Ytyp).map(|(_, f)| f));
        for f in files.take(8000) {
            if let Some(res) = fs.resource(f) {
                schema.absorb(&athanor_formats::meta::Meta::new(&res));
                if !missing(&schema) {
                    break;
                }
            }
        }
    }
    schema
}

/// The world with the archetypes of the loose (project) `.ytyp` files the file system holds
/// over the game's.
pub fn with_project_types(fs: &athanor_game::GameFs, world: &WorldIndex) -> WorldIndex {
    let mut ytyps = Vec::new();
    for entry in 0..u32::MAX {
        let f = athanor_game::FileRef { archive: athanor_game::FileRef::LOOSE, entry };
        let name = fs.name(f);
        if name.is_empty() {
            break;
        }
        if fs.kind(f) == athanor_game::FileKind::Ytyp {
            ytyps.push(f);
        }
    }
    if ytyps.is_empty() { world.clone() } else { world.with_ytyps(fs, &ytyps) }
}

/// An entity picked from a source map file.
#[derive(Debug, Clone, Copy)]
struct Picked {
    map: usize,
    index: usize,
    priority: i32,
    hd: HdEntity,
}

fn world_bounds(f: &EntityFields, a: &athanor_game::ArchetypeInfo) -> ([f32; 3], [f32; 3]) {
    let t = placement(f.position, f.rotation, f.scale_xy, f.scale_z);
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for i in 0..8 {
        let c = Vec3::new(
            if i & 1 != 0 { a.aabb.max[0] } else { a.aabb.min[0] },
            if i & 2 != 0 { a.aabb.max[1] } else { a.aabb.min[1] },
            if i & 4 != 0 { a.aabb.max[2] } else { a.aabb.min[2] },
        );
        let w = t.transform_point(c).to_array();
        for k in 0..3 {
            lo[k] = lo[k].min(w[k]);
            hi[k] = hi[k].max(w[k]);
        }
    }
    (lo, hi)
}

/// Generates LODs and occluders for the entities of `maps` that `select(map, entity)` takes.
/// `names` gives the names of hashes where known (archetype names, to find LOD models by).
pub fn generate(
    maps: &[SourceMap<'_>],
    names: &(dyn Fn(u32) -> Option<String> + Sync),
    world: &WorldIndex,
    models: &dyn ModelSource,
    schema: &Schema,
    s: &Settings,
    select: &(dyn Fn(usize, usize) -> bool + Sync),
) -> Result<Generated, String> {
    let missing: Vec<u32> = required_types(s).into_iter().filter(|t| !schema.has(*t)).collect();
    if !missing.is_empty() {
        return Err(format!(
            "the structure infos for {} were not found in the game's map files; open the game folder so they can be read",
            missing.iter().map(|m| format!("{m:08x}")).collect::<Vec<_>>().join(", ")
        ));
    }
    let base = s.base.to_ascii_lowercase();
    let mut out = Generated::default();
    let datas: Vec<Option<MapData<'_>>> = maps.iter().map(|m| MapData::from_ymap(&m.res)).collect();

    // Pick the HD entities.
    let mut picked: Vec<Picked> = Vec::new();
    let mut occl_candidates: Vec<Picked> = Vec::new();
    let (mut n_mlo, mut n_lod, mut n_parented, mut n_unknown) = (0, 0, 0, 0usize);
    let mut unknown_names: Vec<String> = Vec::new();
    let mut locked_maps = vec![false; maps.len()];
    for (mi, md) in datas.iter().enumerate() {
        let Some(md) = md else {
            out.notes.push(format!("{}: not a map file, left out", maps[mi].name));
            continue;
        };
        let has_links = md.entities().any(|e| e.parent_index() >= 0 && !e.is_mlo());
        if md.parent() != 0 && has_links {
            locked_maps[mi] = true;
            out.notes.push(format!(
                "{}: already has a parent map file ({}) its entities link to; LODs are not added to it, only occluders",
                maps[mi].name,
                name_of(names, md.parent())
            ));
        } else if md.parent() != 0 {
            out.notes.push(format!(
                "{}: names a parent map file ({}) none of its entities link to; it is replaced by the new LOD file",
                maps[mi].name,
                name_of(names, md.parent())
            ));
        }
        for (ei, e) in md.entities().enumerate() {
            if !select(mi, ei) {
                continue;
            }
            if e.is_mlo() {
                n_mlo += 1;
                continue;
            }
            if !matches!(e.lod_level(), LodLevel::Hd | LodLevel::OrphanHd) {
                n_lod += 1;
                continue;
            }
            let Some(a) = world.archetype(e.archetype()) else {
                n_unknown += 1;
                if unknown_names.len() < 8 {
                    unknown_names.push(name_of(names, e.archetype()));
                }
                continue;
            };
            let mut f = e.fields();
            if f.lod_dist <= 0. {
                f.lod_dist = a.lod_dist;
            }
            let (min, max) = world_bounds(&f, a);
            let p = Picked {
                map: mi,
                index: ei,
                priority: e.priority(),
                hd: HdEntity { fields: f, min, max },
            };
            occl_candidates.push(p);
            if e.parent_index() >= 0 || locked_maps[mi] {
                n_parented += 1;
                continue;
            }
            picked.push(p);
        }
    }
    if n_mlo > 0 {
        out.notes
            .push(format!("{n_mlo} interior instances left out: interiors keep their own LODs"));
    }
    if n_lod > 0 {
        out.notes.push(format!("{n_lod} entities left out that are already LOD or SLOD entities"));
    }
    if n_parented > 0 {
        out.notes.push(format!(
            "{n_parented} entities left out of the hierarchy that already have a LOD parent"
        ));
    }
    if n_unknown > 0 {
        out.notes.push(format!(
            "{n_unknown} entities left out whose archetype was not found (load the .ytyp that defines them): {}{}",
            unknown_names.join(", "),
            if n_unknown > unknown_names.len() { ", ..." } else { "" }
        ));
    }

    let mut changes: Vec<YmapChanges> = vec![YmapChanges::default(); maps.len()];
    let mut map_parent: Vec<Option<u32>> = vec![None; maps.len()];
    let mut grown: Vec<Option<Aabb>> = vec![None; maps.len()];

    // The hierarchy.
    if let (Some(opt), false) = (&s.lod, picked.is_empty()) {
        let hd: Vec<HdEntity> = picked.iter().map(|p| p.hd).collect();
        let lod_model = |a: u32| -> Option<u32> {
            if let Some(&l) = s.lod_models.get(&a) {
                return Some(l);
            }
            if !s.match_names {
                return None;
            }
            let n = names(a)?.to_ascii_lowercase();
            [format!("{n}_lod"), format!("lod_{n}")]
                .into_iter()
                .map(|c| joaat(c.as_bytes()))
                .find(|h| world.archetype(*h).is_some())
        };
        let h = hierarchy::build(&hd, opt, lod_model);
        let level_name = |l: usize| format!("{base}_{}", LEVEL_NAMES[l.min(3)]);
        let proxy_name = |l: usize, i: usize| format!("{base}_{}_{i:03}", LEVEL_NAMES[l.min(3)]);
        let proxies = build_proxies(&h, &hd, models, &s.proxy, proxy_name);

        // HD entities: linked to their LOD in the first level's file.
        let lod_file = joaat(level_name(0).as_bytes());
        for (k, p) in picked.iter().enumerate() {
            let Some(parent) = h.hd_parent[k] else { continue };
            let mut f = p.hd.fields;
            f.flags |= LOD_IN_PARENT_MAP;
            f.lod_dist = h.hd_lod_dist[k];
            f.child_lod_dist = 0.;
            let ch = &mut changes[p.map];
            ch.edits.push((p.index, f));
            ch.links.push((
                p.index,
                LodLink {
                    parent_index: parent as i32,
                    lod_level: 0,
                    num_children: 0,
                    priority: p.priority,
                },
            ));
            map_parent[p.map] = Some(lod_file);
            let r = f.lod_dist;
            let b = Aabb { min: p.hd.min.map(|x| x - r), max: p.hd.max.map(|x| x + r) };
            grown[p.map] = Some(grown[p.map].map_or(b, |g| g.union(b)));
        }

        // One file per level.
        let mut archetypes = Vec::new();
        for (l, nodes) in h.levels.iter().enumerate() {
            let parent_file = (l + 1 < h.levels.len()).then(|| joaat(level_name(l + 1).as_bytes()));
            let mut ch = YmapChanges::default();
            let (mut ent, mut stream): (Option<Aabb>, Option<Aabb>) = (None, None);
            let mut empty = Vec::new();
            for (i, n) in nodes.iter().enumerate() {
                let archetype = match n.model {
                    NodeModel::Existing(a) => a,
                    NodeModel::Proxy => {
                        let p = proxies[l][i].as_ref().expect("every proxy node has a proxy");
                        if p.mesh.triangle_count() == 0 {
                            empty.push(p.name.clone());
                        }
                        archetypes.push(proxy_archetype(p, n.lod_dist));
                        joaat(p.name.as_bytes())
                    }
                };
                ch.added.push(EntityFields {
                    archetype,
                    flags: if n.parent.is_some() { LOD_IN_PARENT_MAP } else { 0 },
                    position: n.position,
                    rotation: n.rotation,
                    scale_xy: n.scale_xy,
                    scale_z: n.scale_z,
                    lod_dist: n.lod_dist,
                    child_lod_dist: n.child_lod_dist,
                });
                ch.added_links.push(LodLink {
                    parent_index: n.parent.map_or(-1, |p| p as i32),
                    lod_level: level_code(l),
                    num_children: n.children.len() as u32,
                    priority: 0,
                });
                let b = Aabb { min: n.min, max: n.max };
                let sb =
                    Aabb { min: n.min.map(|x| x - n.lod_dist), max: n.max.map(|x| x + n.lod_dist) };
                ent = Some(ent.map_or(b, |e| e.union(b)));
                stream = Some(stream.map_or(sb, |e| e.union(sb)));
            }
            ch.extents = stream.zip(ent);
            let content = match l {
                0 => 2,
                1 => 16,
                _ => 4 | 16,
            };
            ch.header = Some(NewMap {
                name: joaat(level_name(l).as_bytes()),
                parent: parent_file.unwrap_or(0),
                flags: 2,
                content_flags: content,
            });
            let bytes = write_ymap(None, schema, &ch, NewMap::default())
                .ok_or_else(|| format!("could not write {}.ymap", level_name(l)))?;
            out.files.push((format!("{}.ymap", level_name(l)), bytes));
            let existing =
                nodes.iter().filter(|n| matches!(n.model, NodeModel::Existing(_))).count();
            out.notes.push(format!(
                "{}.ymap: {} {} entities ({} existing LOD models, {} proxies), drawn to {:.0}-{:.0} m{}",
                level_name(l),
                nodes.len(),
                LEVEL_NAMES[l.min(3)].to_uppercase(),
                existing,
                nodes.len() - existing,
                nodes.iter().map(|n| n.lod_dist).fold(f32::MAX, f32::min),
                nodes.iter().map(|n| n.lod_dist).fold(0f32, f32::max),
                parent_file.map_or(String::new(), |_| format!(", under {}.ymap", level_name(l + 1)))
            ));
            if !empty.is_empty() {
                out.notes.push(format!(
                    "{} proxies have no geometry (their children's models were not found): {}",
                    empty.len(),
                    empty.join(", ")
                ));
            }
        }
        if !archetypes.is_empty() {
            let name = format!("{base}_lod");
            let ch = YtypChanges { added: archetypes, ..Default::default() };
            let bytes = write_ytyp(None, schema, &ch, joaat(name.as_bytes()))
                .ok_or_else(|| format!("could not write {name}.ytyp"))?;
            out.files.push((format!("{name}.ytyp"), bytes));
            out.notes.push(format!(
                "{name}.ytyp: {} proxy archetypes; stream it with the .ydr files and add it as a DLC_ITYP_REQUEST data file",
                ch.added.len()
            ));
        }
        let mut built = 0;
        let mut failed = Vec::new();
        for p in proxies.iter().flatten().flatten() {
            if p.mesh.triangle_count() == 0 {
                continue;
            }
            match athanor_xml::drawable_import::xml_to_ydr(&crate::proxy::to_ydr_xml(p), None) {
                Ok(b) => {
                    out.files.push((format!("{}.ydr", p.name), b));
                    built += 1;
                }
                Err(e) => failed.push(format!("{}: {e}", p.name)),
            }
            if s.write_obj {
                let mtl = format!("{}.mtl", p.name);
                let (obj, lib) = to_obj(p, &mtl);
                out.files.push((format!("proxies/{}.obj", p.name), obj.into_bytes()));
                out.files.push((format!("proxies/{mtl}"), lib.into_bytes()));
            }
        }
        if built > 0 {
            out.notes.push(format!(
                "{built} proxy .ydr files built, untextured where a texture is not in the proxy's dictionary (the one most of its children use); OBJ copies under proxies/ to rework by hand"
            ));
        }
        if !failed.is_empty() {
            out.notes.push(format!("proxies that could not be built: {}", failed.join("; ")));
        }
        let linked = h.linked();
        out.notes.push(format!("{linked} of {} HD entities put under a LOD", picked.len()));
        if linked < picked.len() {
            out.notes.push(format!(
                "{} entities have no LOD model of their own and proxies are off; they stay as they are",
                picked.len() - linked
            ));
        }
        out.hierarchy = h;
    }

    // Occluders.
    if let Some((opt, kind)) = s.occluders {
        let big = |p: &&Picked| {
            let d: [f32; 3] = std::array::from_fn(|k| p.hd.max[k] - p.hd.min[k]);
            d[0] >= opt.min_size[0] * 2.
                && d[1] >= opt.min_size[1] * 2.
                && d[2] >= opt.min_size[2] * 2.
        };
        let cands: Vec<&Picked> = occl_candidates.iter().filter(big).collect();
        let made: Vec<(usize, Vec<OrientedBox>)> = cands
            .par_iter()
            .filter_map(|p| {
                let f = &p.hd.fields;
                let m = models.model(f.archetype, Detail::High)?;
                let t = placement(f.position, f.rotation, f.scale_xy, f.scale_z);
                let world: Vec<[[f32; 3]; 3]> = m
                    .mesh
                    .corners
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(&m.mesh.materials)
                    .filter(|(_, mat)| m.materials.get(**mat as usize).is_some_and(|x| x.opaque))
                    .map(|(c, _)| {
                        [0, 1, 2].map(|k| {
                            t.transform_point(Vec3::from_array(m.mesh.positions[c[k].0 as usize]))
                                .to_array()
                        })
                    })
                    .collect();
                let boxes = solid_boxes(&world, yaw_of_stored(f.rotation), &opt);
                (!boxes.is_empty()).then_some((p.map, boxes))
            })
            .collect();
        let mut per_map: Vec<Vec<OrientedBox>> = vec![Vec::new(); maps.len()];
        let mut sources = 0;
        for (m, b) in made {
            per_map[m].extend(b);
            sources += 1;
        }
        for (mi, boxes) in per_map.into_iter().enumerate() {
            if boxes.is_empty() {
                continue;
            }
            out.occluders += boxes.len();
            let ch = &mut changes[mi];
            match kind {
                OccluderKind::Boxes => {
                    ch.box_added.extend(boxes.iter().map(OrientedBox::to_box_occluder))
                }
                OccluderKind::Meshes => {
                    let md = datas[mi].as_ref().expect("picked maps parse");
                    let mut all: Vec<_> = md.occlude_model_fields().collect();
                    all.extend(boxes_to_models(&boxes, 0));
                    ch.occlude_models = Some(all);
                }
            }
            let b = boxes.iter().fold(None::<Aabb>, |acc, b| {
                let (lo, hi) =
                    b.corners().iter().fold(([f32::MAX; 3], [f32::MIN; 3]), |(lo, hi), c| {
                        (
                            std::array::from_fn(|k| lo[k].min(c[k])),
                            std::array::from_fn(|k| hi[k].max(c[k])),
                        )
                    });
                let x = Aabb { min: lo, max: hi };
                Some(acc.map_or(x, |a| a.union(x)))
            });
            if let Some(b) = b {
                grown[mi] = Some(grown[mi].map_or(b, |g| g.union(b)));
            }
        }
        out.notes.push(format!(
            "{} occluders made from {sources} of {} entities large enough to hold one ({} looked at)",
            out.occluders,
            cands.len(),
            occl_candidates.len()
        ));
    }

    // The source map files again, with their changes.
    for (mi, ch) in changes.iter_mut().enumerate() {
        let empty = ch.edits.is_empty() && ch.box_added.is_empty() && ch.occlude_models.is_none();
        if empty {
            continue;
        }
        let md = datas[mi].as_ref().expect("changed maps parse");
        let mut content = md.content_flags();
        if !ch.box_added.is_empty() || ch.occlude_models.is_some() {
            content |= 32;
        }
        ch.header = Some(NewMap {
            name: md.name(),
            parent: map_parent[mi].unwrap_or(md.parent()),
            flags: md.flags(),
            content_flags: content,
        });
        let (st, en) = (md.streaming_extents(), md.entities_extents());
        ch.extents = Some(match grown[mi] {
            Some(g) => (st.union(g), en),
            None => (st, en),
        });
        let mut sch = schema.clone();
        sch.absorb(&athanor_formats::meta::Meta::new(&maps[mi].res));
        let bytes = write_ymap(Some(&maps[mi].res), &sch, ch, NewMap::default())
            .ok_or_else(|| format!("could not write {}.ymap", maps[mi].name))?;
        out.files.push((format!("{}.ymap", maps[mi].name), bytes));
    }
    Ok(out)
}

/// The archetype of a proxy: its bounds and draw distance, a drawable of its own name.
fn proxy_archetype(p: &Proxy, lod_dist: f32) -> ArchetypeFields {
    let (lo, hi) = p.bounds();
    let centre: [f32; 3] = std::array::from_fn(|k| (lo[k] + hi[k]) * 0.5);
    let d: [f32; 3] = std::array::from_fn(|k| hi[k] - lo[k]);
    let mut a = ArchetypeFields::new(joaat(p.name.as_bytes()));
    a.lod_dist = lod_dist;
    a.hd_texture_dist = lod_dist.min(100.);
    a.bb_min = lo;
    a.bb_max = hi;
    a.bs_centre = centre;
    a.bs_radius = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() * 0.5;
    a.texture_dictionary = p.txd;
    a
}

fn name_of(names: &(dyn Fn(u32) -> Option<String> + Sync), h: u32) -> String {
    names(h).unwrap_or_else(|| format!("0x{h:08x}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simplify::TriMesh;
    use crate::source::{Material, Model};
    use athanor_formats::map::{Archetype, MapTypes};
    use athanor_formats::meta::{Field, FieldType};
    use athanor_formats::meta_write::StructDef;
    use std::sync::Arc;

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
        let mut put = |name: u32, size: u32, fields: Vec<Field>| {
            s.structs.insert(name, StructDef { name, key: name, unknown: 0x400, size, fields });
        };
        put(
            CMAPDATA,
            512,
            vec![
                f("name", 8, 0x4A, 0, 0),
                f("", 0, 0x07, 0, 0),
                f("entities", 96, 0x52, 1, 0),
                f("", 0, 0x05, 0, BOXOCCLUDER),
                f("boxOccluders", 128, 0x52, 3, 0),
            ],
        );
        put(CENTITYDEF, 128, vec![f("archetypeName", 8, 0x4A, 0, 0)]);
        put(BOXOCCLUDER, 16, vec![]);
        put(CMAPTYPES, 80, vec![f("", 0, 0x07, 0, 0), f("archetypes", 24, 0x52, 0, 0)]);
        put(CBASEARCHETYPEDEF, 144, vec![f("name", 88, 0x4A, 0, 0)]);
        s
    }

    struct Blocks;

    impl ModelSource for Blocks {
        fn model(&self, _a: u32, _d: Detail) -> Option<Arc<Model>> {
            // A 20 by 20 by 30 m block on the ground.
            let b = OrientedBox { centre: [0., 0., 15.], size: [20., 20., 30.], yaw: 0. };
            let mut mesh = TriMesh::default();
            for t in b.triangles() {
                let base = mesh.positions.len() as u32;
                mesh.positions.extend_from_slice(&t);
                mesh.corners.extend([(base, [0., 0.]), (base + 1, [1., 0.]), (base + 2, [1., 1.])]);
                mesh.materials.push(0);
            }
            mesh.weld();
            let m =
                Material { texture: "wall".into(), texture_hash: 5, colour: [90; 4], opaque: true };
            Some(Arc::new(Model { mesh, materials: vec![m], txd: 77 }))
        }
    }

    fn world() -> WorldIndex {
        let mut w = WorldIndex::default();
        for (name, lod) in [("block", 150.), ("block_lod", 600.)] {
            let h = joaat(name.as_bytes());
            w.archetypes.insert(
                h,
                athanor_game::ArchetypeInfo {
                    name: h,
                    kind: athanor_formats::map::ArchetypeKind::Base,
                    lod_dist: lod,
                    flags: 0,
                    aabb: Aabb { min: [-10., -10., 0.], max: [10., 10., 30.] },
                    sphere_centre: [0., 0., 15.],
                    sphere_radius: 20.,
                    hd_texture_dist: 0.,
                    texture_dictionary: 77,
                    drawable_dictionary: 0,
                    physics_dictionary: 0,
                    clip_dictionary: 0,
                    asset_type: 2,
                    asset_name: h,
                    time_flags: 0,
                    ytyp: athanor_game::FileRef { archive: 0, entry: 0 },
                },
            );
        }
        w.archetypes.insert(
            joaat(b"tree"),
            athanor_game::ArchetypeInfo { name: joaat(b"tree"), ..w.archetypes[&joaat(b"block")] },
        );
        w
    }

    fn source(arches: &[(&str, f32)]) -> Vec<u8> {
        let added = arches
            .iter()
            .map(|(a, x)| EntityFields {
                archetype: joaat(a.as_bytes()),
                position: [*x, 0., 0.],
                rotation: [0., 0., 0., 1.],
                scale_xy: 1.,
                scale_z: 1.,
                lod_dist: 0.,
                ..Default::default()
            })
            .collect();
        let ch = YmapChanges { added, ..Default::default() };
        write_ymap(None, &schema(), &ch, NewMap { name: joaat(b"street"), ..Default::default() })
            .unwrap()
    }

    #[test]
    fn links_hd_entities_to_new_lod_files_with_counts_and_distances() {
        let file = source(&[("block", 0.), ("tree", 30.), ("tree", 60.), ("tree", 2000.)]);
        let res = Resource::from_file(&file).unwrap();
        let maps = [SourceMap { name: "street".into(), res }];
        let names = |h: u32| (h == joaat(b"block")).then(|| "block".to_string());
        let s = Settings {
            base: "test".into(),
            occluders: Some((OccluderOptions::default(), OccluderKind::Boxes)),
            ..Default::default()
        };
        let g = generate(&maps, &names, &world(), &Blocks, &schema(), &s, &|_, _| true).unwrap();
        let file = |n: &str| {
            &g.files
                .iter()
                .find(|(f, _)| f == n)
                .unwrap_or_else(|| panic!("{n} missing: {:?}", g.notes))
                .1
        };

        // The HD file: parent set, entities linked, occluders added.
        let hd_res = Resource::from_file(file("street.ymap")).unwrap();
        let hd = MapData::from_ymap(&hd_res).unwrap();
        assert_eq!(hd.parent(), joaat(b"test_lod"));
        assert_ne!(hd.content_flags() & 32, 0);
        let ents: Vec<_> = hd.entities().collect();
        assert!(
            ents.iter()
                .all(|e| e.lod_level() == LodLevel::Hd && e.flags() & LOD_IN_PARENT_MAP != 0)
        );
        assert_eq!(ents[0].lod_dist(), 150.);
        assert!(hd.box_occluders().len() >= 4);

        // The LOD file: the block's own LOD model, then proxies for the trees.
        let lod_res = Resource::from_file(file("test_lod.ymap")).unwrap();
        let lod = MapData::from_ymap(&lod_res).unwrap();
        assert_eq!(lod.parent(), joaat(b"test_slod1"));
        let lods: Vec<_> = lod.entities().collect();
        assert_eq!(lods[0].archetype(), joaat(b"block_lod"));
        assert_eq!(lods[0].num_children(), 1);
        assert_eq!(ents[0].parent_index(), 0);
        // Two near trees share a proxy, the far one has its own.
        assert_eq!(lods.len(), 3);
        assert_eq!(lods[1].num_children(), 2);
        assert_eq!(ents[1].parent_index(), 1);
        assert_eq!(ents[2].parent_index(), 1);
        assert_eq!(ents[3].parent_index(), 2);
        assert!(lods.iter().all(|e| e.lod_level() == LodLevel::Lod
            && e.child_lod_dist() >= 150.
            && e.lod_dist() > e.child_lod_dist()));
        assert!(lods.iter().all(|e| e.parent_index() >= 0 && e.flags() & LOD_IN_PARENT_MAP != 0));
        assert!(lod.streaming_extents().max[0] > 2000. + 700.);

        // The SLOD file counts every LOD.
        let slod_res = Resource::from_file(file("test_slod1.ymap")).unwrap();
        let slod = MapData::from_ymap(&slod_res).unwrap();
        assert_eq!(slod.parent(), 0);
        let total: u32 = slod.entities().map(|e| e.num_children()).sum();
        assert_eq!(total, 3);
        assert!(
            slod.entities().all(|e| e.lod_level() == LodLevel::Slod1 && e.parent_index() == -1)
        );

        // The proxies' archetypes, and their meshes.
        let types_res = Resource::from_file(file("test_lod.ytyp")).unwrap();
        let types = MapTypes::from_ytyp(&types_res).unwrap();
        let arch: Vec<Archetype<'_>> = types.archetypes().collect();
        assert_eq!(arch.len(), 2 + slod.entity_count());
        assert_eq!(arch[0].name(), joaat(b"test_lod_001"));
        assert_eq!(arch[0].texture_dictionary(), 77);
        assert!(g.files.iter().any(|(n, _)| n == "proxies/test_lod_001.obj"));
        assert!(g.files.iter().any(|(n, _)| n == "test_lod_001.ydr"));

        // The links hold up to the checker.
        let named = vec![
            crate::check::Named { name: "street".into(), map: hd },
            crate::check::Named { name: "test_lod".into(), map: lod },
            crate::check::Named { name: "test_slod1".into(), map: slod },
        ];
        let issues = crate::check::check(&named, &|_| None);
        assert!(issues.is_empty(), "{issues:#?}");
    }

    #[test]
    fn maps_already_under_a_parent_get_occluders_only() {
        let file = source(&[("block", 0.)]);
        let mut res = Resource::from_file(&file).unwrap();
        // Give it a parent, and its entity a link.
        let md_off = {
            let md = MapData::from_ymap(&res).unwrap();
            let e = md.entities().next().unwrap();
            (res.offset_of(md.0.data).unwrap(), res.offset_of(e.0.data).unwrap())
        };
        let pages = res.pages_mut();
        pages[md_off.0 + 12..md_off.0 + 16].copy_from_slice(&joaat(b"other").to_le_bytes());
        pages[md_off.1 + 72..md_off.1 + 76].copy_from_slice(&0i32.to_le_bytes());
        let maps = [SourceMap { name: "street".into(), res }];
        let s = Settings {
            occluders: Some((OccluderOptions::default(), OccluderKind::Boxes)),
            ..Default::default()
        };
        let g = generate(&maps, &|_| None, &world(), &Blocks, &schema(), &s, &|_, _| true).unwrap();
        assert!(g.notes.iter().any(|n| n.contains("already has a parent")), "{:?}", g.notes);
        assert!(g.hierarchy.levels.is_empty());
        assert!(g.occluders > 0);
        let out = Resource::from_file(&g.files.iter().find(|(n, _)| n == "street.ymap").unwrap().1)
            .unwrap();
        assert_eq!(MapData::from_ymap(&out).unwrap().parent(), joaat(b"other"));
    }
}
