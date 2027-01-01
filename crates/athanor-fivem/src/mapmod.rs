//! Map-mod helpers: vanilla entities removed by a replacement map file, interior instances'
//! entity sets, and the interior proxy order file.
//!
//! FiveM replaces a game map file with a streamed file of the same name, so removing a vanilla
//! entity is a copy of its `.ymap` without it. A building's occluders still hide what is behind
//! it once it is gone, so the box occluders and occlusion meshes that overlap the removed
//! entities go too; the rest of the file (LOD links fixed up, extensions, lights, car
//! generators) stays.

use std::collections::BTreeMap;

use athanor_crypto::hash::joaat;
use athanor_formats::map::{CENTITYDEF, CMAPDATA, CMLOINSTANCEDEF, YmapChanges};
use athanor_formats::map_write::{NewMap, write_ymap};
use athanor_formats::meta_write::{HASH, MetaWriter, Schema, write_array};
use athanor_formats::{MapData, MapTypes, Meta, Resource};

/// An axis-aligned box in world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Bounds {
    /// A cube of `radius` about `p`.
    pub fn around(p: [f32; 3], radius: f32) -> Self {
        Self { min: p.map(|v| v - radius), max: p.map(|v| v + radius) }
    }

    pub fn overlaps(&self, o: &Bounds) -> bool {
        (0..3).all(|k| self.min[k] <= o.max[k] && o.min[k] <= self.max[k])
    }

    /// An archetype's local box placed by a position, stored rotation and scale; the stored
    /// rotation of a map entity is the inverse, as the game keeps it.
    pub fn placed(
        min: [f32; 3],
        max: [f32; 3],
        p: [f32; 3],
        stored: [f32; 4],
        scale: [f32; 2],
    ) -> Self {
        let [x, y, z, w] = stored;
        let q = [-x, -y, -z, w];
        let m = athanor_formats::map::quat_to_mat3(q);
        let mut lo = [f32::MAX; 3];
        let mut hi = [f32::MIN; 3];
        for c in 0..8 {
            let corner = [
                if c & 1 == 0 { min[0] } else { max[0] } * scale[0],
                if c & 2 == 0 { min[1] } else { max[1] } * scale[0],
                if c & 4 == 0 { min[2] } else { max[2] } * scale[1],
            ];
            for k in 0..3 {
                let v = p[k] + m[k][0] * corner[0] + m[k][1] * corner[1] + m[k][2] * corner[2];
                lo[k] = lo[k].min(v);
                hi[k] = hi[k].max(v);
            }
        }
        Self { min: lo, max: hi }
    }
}

/// What a removal did.
#[derive(Debug, Clone, Default)]
pub struct Removal {
    /// The new map file.
    pub bytes: Vec<u8>,
    pub entities: usize,
    pub box_occluders: usize,
    pub occlude_models: usize,
    /// LOD parent indices (in the parent map file) of the removed entities: those still draw
    /// at range until their own file is edited too.
    pub lod_parents: Vec<i32>,
}

/// A copy of the map file `file` (an RSC7 `.ymap`) without the entities at `indices`, and,
/// with `occlusion`, without the box occluders and occlusion meshes that overlap `removed`
/// (the removed entities' world bounds).
pub fn remove_entities(
    file: &[u8],
    indices: &[usize],
    removed: &[Bounds],
    occlusion: bool,
) -> Result<Removal, String> {
    let res = Resource::from_file(file).map_err(|e| e.to_string())?;
    let md = MapData::from_ymap(&res).ok_or("not a map file")?;
    let count = md.entity_count();
    let mut deleted: Vec<usize> = indices.iter().copied().filter(|&i| i < count).collect();
    deleted.sort_unstable();
    deleted.dedup();
    if deleted.is_empty() {
        return Err("none of the entities is in this file".into());
    }
    let lod_parents = md
        .entities()
        .enumerate()
        .filter(|(i, _)| deleted.binary_search(i).is_ok())
        .map(|(_, e)| e.parent_index())
        .filter(|&p| p >= 0)
        .collect();
    let mut ch = YmapChanges { deleted: deleted.clone(), ..Default::default() };
    let mut out = Removal { entities: deleted.len(), lod_parents, ..Default::default() };
    if occlusion && !removed.is_empty() {
        for (i, b) in md.box_occluders().enumerate() {
            let r = (b.size[0] * b.size[0] + b.size[1] * b.size[1]).sqrt() * 0.5;
            let bb = Bounds {
                min: [b.centre[0] - r, b.centre[1] - r, b.centre[2] - b.size[2] * 0.5],
                max: [b.centre[0] + r, b.centre[1] + r, b.centre[2] + b.size[2] * 0.5],
            };
            if removed.iter().any(|x| x.overlaps(&bb)) {
                ch.box_deleted.push(i);
            }
        }
        let models: Vec<_> = md.occlude_model_fields().collect();
        let kept: Vec<_> = models
            .iter()
            .filter(|m| {
                let (min, max) = m.bounds();
                !removed.iter().any(|x| x.overlaps(&Bounds { min, max }))
            })
            .cloned()
            .collect();
        out.box_occluders = ch.box_deleted.len();
        out.occlude_models = models.len() - kept.len();
        if kept.len() != models.len() {
            ch.occlude_models = Some(kept);
        }
    }
    let mut schema = Schema::default();
    schema.absorb(&Meta::new(&res));
    out.bytes = write_ymap(Some(&res), &schema, &ch, NewMap::default())
        .ok_or("the file's infos do not describe its map data")?;
    Ok(out)
}

/// An interior instance in a map file.
#[derive(Debug, Clone, PartialEq)]
pub struct MloInstance {
    /// The entity's index in the file.
    pub index: usize,
    pub archetype: u32,
    pub position: [f32; 3],
    pub group: u32,
    pub floor: u32,
    pub default_sets: Vec<u32>,
}

/// The interior instances of a map file.
pub fn mlo_instances(file: &[u8]) -> Result<Vec<MloInstance>, String> {
    let res = Resource::from_file(file).map_err(|e| e.to_string())?;
    let md = MapData::from_ymap(&res).ok_or("not a map file")?;
    Ok(md
        .entities()
        .enumerate()
        .filter(|(_, e)| e.is_mlo())
        .map(|(index, e)| MloInstance {
            index,
            archetype: e.archetype(),
            position: e.position(),
            group: e.mlo_group(),
            floor: e.mlo_floor(),
            default_sets: e.mlo_default_entity_sets().collect(),
        })
        .collect())
}

const ENTITIES: u32 = joaat(b"entities");
const DEFAULT_SETS: u32 = joaat(b"defaultEntitySets");

/// The map file with interior instance `index`'s group, floor and default entity sets set.
/// The file is rewritten whole, so the list may grow.
pub fn set_mlo_instance(
    file: &[u8],
    index: usize,
    group: u32,
    floor: u32,
    sets: &[u32],
) -> Result<Vec<u8>, String> {
    let res = Resource::from_file(file).map_err(|e| e.to_string())?;
    let md = MapData::from_ymap(&res).ok_or("not a map file")?;
    let meta = Meta::new(&res);
    let mut schema = Schema::default();
    schema.absorb(&meta);
    if !schema.has(CMAPDATA) || !schema.has(CMLOINSTANCEDEF) {
        return Err("the file has no interior instances".into());
    }
    let size = schema.size_of(CMAPDATA).unwrap_or(512);
    let mut w = MetaWriter::new(CMAPDATA, size);
    let mut root = w.copy_struct(&schema, &meta, CMAPDATA, md.0.data, &|n| n == ENTITIES);
    let mut ptrs = Vec::new();
    let mut found = false;
    for (i, e) in md.0.struct_ptrs(96).enumerate() {
        let target = i == index && e.name == CMLOINSTANCEDEF;
        let mut b = w.copy_struct(&schema, &meta, e.name, e.data, &|n| target && n == DEFAULT_SETS);
        if target {
            found = true;
            b[128..132].copy_from_slice(&group.to_le_bytes());
            b[132..136].copy_from_slice(&floor.to_le_bytes());
            let mut arr = Vec::with_capacity(sets.len() * 4);
            for s in sets {
                arr.extend_from_slice(&s.to_le_bytes());
            }
            let p = if sets.is_empty() { 0 } else { w.add(HASH, &arr) };
            write_array(&mut b, 136, p, sets.len());
        }
        ptrs.push(w.add(e.name, &b));
    }
    if !found {
        return Err(format!("entity {index} is not an interior instance"));
    }
    let p = if ptrs.is_empty() { 0 } else { w.add_pointers(&ptrs) };
    write_array(&mut root, 96, p, ptrs.len());
    w.set_root(&root);
    let _ = CENTITYDEF;
    Ok(w.finish(&schema, meta.name()))
}

/// An interior archetype and its entity sets: each set's name and entity count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MloArchetype {
    pub name: u32,
    pub rooms: usize,
    pub entities: usize,
    pub sets: Vec<(u32, usize)>,
}

/// The interior archetypes of a `.ytyp`.
pub fn mlo_archetypes(file: &[u8]) -> Result<Vec<MloArchetype>, String> {
    let res = Resource::from_file(file).map_err(|e| e.to_string())?;
    let t = MapTypes::from_ytyp(&res).ok_or("not a type file")?;
    Ok(t.archetypes()
        .filter_map(|a| {
            let m = a.mlo()?;
            Some(MloArchetype {
                name: a.name(),
                rooms: m.rooms().len(),
                entities: m.entities().count(),
                // CMloEntitySet: name at 8, entities at 32.
                sets: m.entity_sets().map(|s| (s.u32(8), s.struct_ptrs(32).count())).collect(),
            })
        })
        .collect())
}

/// `interiorproxies.meta`: the interiors, by archetype name, in the order their proxies are
/// numbered from `start_from`. Loaded with `data_file 'INTERIOR_PROXY_ORDER_FILE'`, it pins
/// each interior's proxy index, so players on one server agree which interior is which (the
/// cause of people flickering and vanishing inside MLOs under OneSync).
pub fn proxies_meta(names: &[String], start_from: u32) -> String {
    let mut s = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<SInteriorOrderData>\n");
    s.push_str(&format!("  <startFrom value=\"{start_from}\" />\n  <proxies>\n"));
    for n in names {
        s.push_str(&format!("    <Item>{}</Item>\n", xml_escape(n)));
    }
    s.push_str("  </proxies>\n</SInteriorOrderData>\n");
    s
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The start index and names of an `interiorproxies.meta`.
pub fn parse_proxies(xml: &str) -> (u32, Vec<String>) {
    let start = xml
        .find("<startFrom")
        .and_then(|i| xml[i..].find("value=\"").map(|j| i + j + 7))
        .and_then(|i| xml[i..].split('"').next()?.trim().parse().ok())
        .unwrap_or(0);
    let body = xml.find("<proxies").map_or("", |i| &xml[i..]);
    let body = body.find("</proxies>").map_or(body, |e| &body[..e]);
    let names = body
        .split("<Item>")
        .skip(1)
        .filter_map(|p| p.split("</Item>").next())
        .map(|n| n.trim().replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&"))
        .filter(|n| !n.is_empty())
        .collect();
    (start, names)
}

/// Every interior archetype the workspace's enabled resources define, by name, with the
/// resource that defines it, in load order. Names come from `names`, else `hash_XXXXXXXX`.
pub fn workspace_interiors(
    ws: &crate::Workspace,
    names: &std::collections::HashMap<u32, String>,
) -> Vec<(String, usize)> {
    use rayon::prelude::*;
    let types: Vec<(usize, &std::path::Path)> = ws
        .resources
        .iter()
        .enumerate()
        .filter(|(_, r)| r.enabled)
        .flat_map(|(i, r)| {
            r.assets.iter().filter(|a| a.kind == "ytyp").map(move |a| (i, a.path.as_path()))
        })
        .collect();
    let found: Vec<(usize, Vec<u32>)> = types
        .par_iter()
        .map(|(i, p)| {
            let v = std::fs::read(p).ok().and_then(|b| mlo_archetypes(&b).ok()).unwrap_or_default();
            (*i, v.into_iter().map(|m| m.name).collect())
        })
        .collect();
    let mut seen = BTreeMap::new();
    let mut out = Vec::new();
    for (i, v) in found {
        for h in v {
            if seen.insert(h, ()).is_none() {
                out.push((names.get(&h).cloned().unwrap_or_else(|| format!("hash_{h:08X}")), i));
            }
        }
    }
    out.sort_by_key(|(_, i)| *i);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use athanor_formats::meta::{Field, FieldType};
    use athanor_formats::meta_write::StructDef;

    fn f(name: &str, offset: u32, ty: u8, ref_index: i16) -> Field {
        Field {
            name: if name.is_empty() { 0x100 } else { joaat(name.as_bytes()) },
            offset,
            ty: FieldType::from_code(ty),
            sub: 0,
            ref_index,
            ref_key: 0,
        }
    }

    /// A map file of a plain entity, an interior instance with one default set, and a plain
    /// entity whose LOD parent is the first.
    fn sample() -> Vec<u8> {
        let mut s = Schema::default();
        let def = |name, size, fields| StructDef { name, key: name, unknown: 0x400, size, fields };
        s.structs.insert(
            CMAPDATA,
            def(CMAPDATA, 512, vec![f("entities", 96, 0x52, 1), f("", 0, 0x07, 0)]),
        );
        s.structs.insert(CENTITYDEF, def(CENTITYDEF, 128, vec![f("archetypeName", 8, 0x4A, 0)]));
        s.structs.insert(
            CMLOINSTANCEDEF,
            def(
                CMLOINSTANCEDEF,
                160,
                vec![
                    f("archetypeName", 8, 0x4A, 0),
                    f("defaultEntitySets", 136, 0x52, 2),
                    f("", 0, 0x4A, 0),
                ],
            ),
        );
        let mut w = MetaWriter::new(CMAPDATA, 512);
        let ent = |arch: u32, x: f32, parent: i32, size: usize| {
            let mut b = vec![0u8; size];
            b[8..12].copy_from_slice(&arch.to_le_bytes());
            b[32..36].copy_from_slice(&x.to_le_bytes());
            b[60..64].copy_from_slice(&1f32.to_le_bytes());
            b[72..76].copy_from_slice(&parent.to_le_bytes());
            b
        };
        let a = w.add(CENTITYDEF, &ent(1, 0., -1, 128));
        let mut mlo = ent(2, 50., -1, 160);
        let sets = w.add(HASH, &5u32.to_le_bytes());
        write_array(&mut mlo, 136, sets, 1);
        let b = w.add(CMLOINSTANCEDEF, &mlo);
        let c = w.add(CENTITYDEF, &ent(3, 1., 0, 128));
        let p = w.add_pointers(&[a, b, c]);
        let mut root = vec![0u8; 512];
        write_array(&mut root, 96, p, 3);
        w.set_root(&root);
        w.finish(&s, "sample")
    }

    #[test]
    fn edits_an_interior_instance() {
        let file = sample();
        let m = mlo_instances(&file).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].index, m[0].archetype, m[0].default_sets.clone()), (1, 2, vec![5]));
        let out = set_mlo_instance(&file, 1, 7, 1, &[5, 6, 7]).unwrap();
        let m = mlo_instances(&out).unwrap();
        assert_eq!((m[0].group, m[0].floor, m[0].default_sets.clone()), (7, 1, vec![5, 6, 7]));
        let out = set_mlo_instance(&out, 1, 0, 0, &[]).unwrap();
        assert!(mlo_instances(&out).unwrap()[0].default_sets.is_empty());
        assert!(set_mlo_instance(&file, 0, 0, 0, &[]).is_err());
    }

    #[test]
    fn removes_entities_and_unlinks_their_children() {
        let file = sample();
        let r = remove_entities(&file, &[0, 9], &[Bounds::around([0., 0., 0.], 1.)], true).unwrap();
        assert_eq!(r.entities, 1);
        let res = Resource::from_file(&r.bytes).unwrap();
        let md = MapData::from_ymap(&res).unwrap();
        let left: Vec<(u32, i32)> =
            md.entities().map(|e| (e.archetype(), e.parent_index())).collect();
        assert_eq!(left, [(2, -1), (3, -1)]);
        assert!(remove_entities(&file, &[9], &[], false).is_err());
    }

    #[test]
    fn proxies_round_trip() {
        let names = vec!["vespucci_burgershot_milo_".to_string(), "a&b".to_string()];
        let xml = proxies_meta(&names, 2000);
        assert!(xml.contains("<startFrom value=\"2000\" />"));
        assert_eq!(parse_proxies(&xml), (2000, names));
    }

    #[test]
    fn placed_bounds_turn_with_the_entity() {
        // A 2 x 1 box turned 90 degrees about Z: 1 x 2 in the world.
        let h = std::f32::consts::FRAC_PI_4;
        let stored = [0., 0., -h.sin(), h.cos()];
        let b = Bounds::placed([-1., -0.5, 0.], [1., 0.5, 1.], [10., 0., 0.], stored, [1., 1.]);
        assert!((b.max[0] - 10.5).abs() < 1e-4 && (b.max[1] - 1.).abs() < 1e-4, "{b:?}");
        assert!(b.overlaps(&Bounds::around([10., 0.9, 0.5], 0.05)));
        assert!(!b.overlaps(&Bounds::around([11., 0., 0.5], 0.4)));
    }
}
