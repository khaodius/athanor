//! What the selection panel's archetype, drawable and extension tabs show for an entity, read
//! from its files when the selection changes.

use athanor_formats::drawable::{Drawable, DrawableDictionary, Lod, ParamValue};
use athanor_formats::fragment::Fragment;
use athanor_formats::map::{ArchetypeKind, ExtensionDef, MapData, MapTypes};
use athanor_game::{FileKind, GameFs};

use crate::assets::Assets;

/// Field names and values for each tab.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SelectionDetails {
    pub archetype: Vec<(String, String)>,
    pub drawable: Vec<(String, String)>,
    pub extensions: Vec<(String, String)>,
    /// Where the model's own collision comes from.
    pub collision: crate::collision::ModelCollision,
}

fn named(fs: &GameFs, h: u32) -> String {
    if h == 0 {
        return String::new();
    }
    fs.name_of(h).map_or_else(|| format!("{h:#010x}"), str::to_string)
}

fn v3(v: [f32; 3]) -> String {
    format!("{:.3}, {:.3}, {:.3}", v[0], v[1], v[2])
}

/// The details of the entity at `index` in map file `ymap`, of archetype `archetype`.
pub fn describe(a: &Assets, archetype: u32, ymap: u32, index: u32) -> SelectionDetails {
    let fs = &*a.fs;
    let mut d = SelectionDetails::default();
    let p = |v: &mut Vec<(String, String)>, k: &str, s: String| v.push((k.to_string(), s));

    let info = a.world.archetype(archetype).copied();
    if let Some(i) = info {
        let t = &mut d.archetype;
        p(t, "Name", named(fs, i.name));
        p(t, "Type", format!("{:?}", i.kind));
        let asset = match i.asset_type {
            1 => "Fragment",
            2 => "Drawable",
            3 => "Drawable dictionary",
            4 => "Assetless",
            _ => "Uninitialized",
        };
        p(t, "Asset type", asset.to_string());
        p(t, "Asset name", named(fs, if i.asset_name != 0 { i.asset_name } else { i.name }));
        p(t, "Texture dictionary", named(fs, i.texture_dictionary));
        p(t, "Drawable dictionary", named(fs, i.drawable_dictionary));
        p(t, "Physics dictionary", named(fs, i.physics_dictionary));
        p(t, "Clip dictionary", named(fs, i.clip_dictionary));
        p(t, "Flags", format!("{:#010x} ({})", i.flags, i.flags));
        p(t, "LOD distance", format!("{:.2}", i.lod_dist));
        p(t, "HD texture distance", format!("{:.2}", i.hd_texture_dist));
        p(t, "Bounding box min", v3(i.aabb.min));
        p(t, "Bounding box max", v3(i.aabb.max));
        p(t, "Bounding sphere centre", v3(i.sphere_centre));
        p(t, "Bounding sphere radius", format!("{:.3}", i.sphere_radius));
        if i.kind == ArchetypeKind::Time {
            p(t, "Time flags", format!("{:#010x}", i.time_flags));
        }
        p(t, "Ytyp", fs.name(i.ytyp).into_owned());
        let mut has_bound = None;
        if let Some((kind, file)) = i.asset(fs) {
            p(t, "Asset file", format!("{} ({kind:?})", fs.name(file)));
            drawable_tab(a, archetype, kind, file, &mut d.drawable);
            has_bound = fs
                .resource(file)
                .and_then(|res| crate::collision::model_has_bound(&res, kind, archetype));
        }
        // An interior collides through the .ybn named as it, as the streamer draws it.
        let mlo = (i.kind == ArchetypeKind::Mlo).then(|| fs.find(i.name, FileKind::Ybn).is_some());
        d.collision = crate::collision::ModelCollision::resolve(
            mlo,
            i.asset_type,
            i.physics_dictionary,
            has_bound,
        );
    }

    let ext = |v: &mut Vec<(String, String)>, owner: &str, k: usize, e: &ExtensionDef| {
        let kind = e.kind_name().map_or_else(|| format!("{:#010x}", e.kind), str::to_string);
        let name = if e.name == 0 { String::new() } else { format!(" {}", named(fs, e.name)) };
        p(v, &format!("{owner} {k}"), format!("{kind}{name} at {}", v3(e.offset)));
    };
    if let Some(file) = a.ymap_file(ymap)
        && let Some(res) = fs.resource(file)
        && let Some(m) = MapData::from_ymap(&res)
        && let Some(e) = m.entities().nth(index as usize)
    {
        for (k, x) in e.extensions().enumerate() {
            ext(&mut d.extensions, "Entity", k, &ExtensionDef::read(x));
        }
    }
    if let Some(i) = info
        && let Some(res) = fs.resource(i.ytyp)
        && let Some(t) = MapTypes::from_ytyp(&res)
        && let Some(arch) = t.archetypes().find(|x| x.name() == archetype)
    {
        for (k, x) in arch.extensions().enumerate() {
            ext(&mut d.extensions, "Archetype", k, &ExtensionDef::read(x));
        }
    }
    d
}

fn drawable_tab(
    a: &Assets,
    archetype: u32,
    kind: FileKind,
    file: athanor_game::FileRef,
    out: &mut Vec<(String, String)>,
) {
    let fs = &*a.fs;
    let Some(res) = fs.resource(file) else { return };
    let dr = match kind {
        FileKind::Ydr => Some(Drawable::from_ydr(&res)),
        FileKind::Ydd => DrawableDictionary::from_ydd(&res).get(archetype),
        FileKind::Yft => Fragment::from_yft(&res).drawable().map(|d| d.drawable()),
        _ => None,
    };
    let Some(dr) = dr else { return };
    let p = |v: &mut Vec<(String, String)>, k: String, s: String| v.push((k, s));
    p(out, "Name".into(), dr.name().to_string());
    for lod in Lod::ALL {
        if !dr.has_lod(lod) {
            continue;
        }
        let (mut models, mut geoms, mut verts, mut tris) = (0, 0, 0, 0);
        for m in dr.models(lod) {
            models += 1;
            for g in m.geometries() {
                geoms += 1;
                verts += g.vertex_count();
                tris += g.index_count() / 3;
            }
        }
        p(
            out,
            format!("LOD {}", lod.name()),
            format!(
                "{models} models, {geoms} geometries, {verts} vertices, {tris} triangles, \
                 distance {:.1}",
                dr.lod_distance(lod)
            ),
        );
    }
    let Some(sg) = dr.shader_group() else { return };
    for (k, s) in sg.shaders().enumerate() {
        p(
            out,
            format!("Shader {k}"),
            format!("{} ({})", named(fs, s.name_hash()), named(fs, s.file_hash())),
        );
        for (h, v) in s.params() {
            if let ParamValue::Texture(Some(t)) = v {
                let name =
                    if t.name().is_empty() { named(fs, t.name_hash()) } else { t.name().into() };
                let embedded = if t.has_data() { " (embedded)" } else { "" };
                p(out, format!("  {}", named(fs, h)), format!("{name}{embedded}"));
            }
        }
    }
    if let Some(td) = sg.texture_dictionary() {
        for t in td.textures() {
            p(
                out,
                format!("Embedded {}", t.name()),
                format!("{}x{} {:?}", t.width(), t.height(), t.format()),
            );
        }
    }
}
