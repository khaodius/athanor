//! Drawables as CodeWalker's XML (`Drawable.WriteXml` and the blocks under it): shader groups
//! with embedded textures, skeletons, joints, models, geometries with their vertex and index
//! buffers, bounds and lights. Shared by `.ydr`, `.ydd` and `.yft`.

use std::fmt::Write as _;
use std::path::Path;

use athanor_formats::drawable::half_to_f32;
use athanor_formats::res::Block;
use athanor_formats::texture::TextureDictionary;
use athanor_texture::Tex;

use crate::Error;
use crate::names::hash_str;
use crate::shader_params::param_name;
use crate::writer::{Xml, escape, fl, xyz, xyzw};
use crate::{ybn, ytd};

pub const SEMANTICS: [&str; 16] = [
    "Position",
    "BlendWeights",
    "BlendIndices",
    "Normal",
    "Colour0",
    "Colour1",
    "TexCoord0",
    "TexCoord1",
    "TexCoord2",
    "TexCoord3",
    "TexCoord4",
    "TexCoord5",
    "TexCoord6",
    "TexCoord7",
    "Tangent",
    "Binormal",
];

pub const DECL_TYPES: [(&str, u64); 4] = [
    ("GTAV1", 0x7755555555996996),
    ("GTAV2", 0x030000000199A006),
    ("GTAV3", 0x0300000001996006),
    ("GTAV4", 0x7655555555996996),
];

pub const BONE_FLAGS: [&str; 17] = [
    "None",
    "RotX",
    "RotY",
    "RotZ",
    "LimitRotation",
    "TransX",
    "TransY",
    "TransZ",
    "LimitTranslation",
    "ScaleX",
    "ScaleY",
    "ScaleZ",
    "LimitScale",
    "Unk0",
    "Unk1",
    "Unk2",
    "Unk3",
];

pub fn light_type_name(t: u8) -> String {
    match t {
        1 => "Point".into(),
        2 => "Spot".into(),
        4 => "Capsule".into(),
        t => t.to_string(),
    }
}

pub fn decl_type_name(t: u64) -> String {
    DECL_TYPES.iter().find(|d| d.1 == t).map_or_else(|| t.to_string(), |d| d.0.to_string())
}

/// Bytes and value count of a vertex component type.
pub const fn component_size(ct: u8) -> (usize, usize) {
    match ct {
        1 => (4, 2),
        2 => (4, 1),
        3 => (8, 4),
        5 => (8, 2),
        6 => (12, 3),
        7 => (16, 4),
        8..=10 => (4, 4),
        _ => (0, 0),
    }
}

/// The textures embedded in a drawable's shader group.
pub fn embedded_textures(d: Block<'_>) -> Vec<Tex> {
    d.deref(0x10)
        .and_then(|sg| sg.deref(0x08))
        .map(|td| TextureDictionary::new(td).textures().map(|t| Tex::from_view(&t)).collect())
        .unwrap_or_default()
}

/// Which drawable class a block is, for the fields after the base.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// `Drawable` (`.ydr`, `.ydd` items): name, bounds and lights follow the base.
    Drawable,
    /// `FragDrawable`: the caller writes its own fields.
    Base,
}

/// `<tag>` with a whole drawable inside.
pub fn write_node(
    x: &mut Xml,
    n: usize,
    d: Block<'_>,
    tag: &str,
    dds: Option<&Path>,
) -> Result<(), Error> {
    x.open(n, tag);
    write_drawable(x, n + 1, d, dds)?;
    x.close(n, tag);
    Ok(())
}

/// A `Drawable`'s fields: its name, the base, its bounds and lights.
pub fn write_drawable(
    x: &mut Xml,
    n: usize,
    d: Block<'_>,
    dds: Option<&Path>,
) -> Result<(), Error> {
    x.string(n, "Name", &escape(d.str(0xA8).unwrap_or("")));
    write_base(x, n, d, dds)?;
    if let Some(b) = d.deref(0xC8) {
        ybn::write_node(x, n, Some(b), "Bounds", None);
    }
    let count = d.u16(0xB8) as usize;
    if let Some(l) = d.deref(0xB0).filter(|_| count > 0) {
        x.open(n, "Lights");
        for i in 0..count {
            x.open(n + 1, "Item");
            write_light(x, n + 2, l.offset(i * 168));
            x.close(n + 1, "Item");
        }
        x.close(n, "Lights");
    } else {
        x.self_closing(n, "Lights");
    }
    Ok(())
}

/// `DrawableBase.WriteXml`.
pub fn write_base(x: &mut Xml, n: usize, d: Block<'_>, dds: Option<&Path>) -> Result<(), Error> {
    write_base_ex(x, n, d, dds, true)
}

/// `DrawableBase.WriteXml`, leaving out the skeleton for a fragment's child drawables, which
/// share their parent's.
pub fn write_base_ex(
    x: &mut Xml,
    n: usize,
    d: Block<'_>,
    dds: Option<&Path>,
    skeleton: bool,
) -> Result<(), Error> {
    x.self_closing(n, &format!("BoundingSphereCenter {}", xyz(d.vec3(0x20))));
    x.value(n, "BoundingSphereRadius", fl(d.f32(0x2C)));
    x.self_closing(n, &format!("BoundingBoxMin {}", xyz(d.vec3(0x30))));
    x.self_closing(n, &format!("BoundingBoxMax {}", xyz(d.vec3(0x40))));
    x.value(n, "LodDistHigh", fl(d.f32(0x70)));
    x.value(n, "LodDistMed", fl(d.f32(0x74)));
    x.value(n, "LodDistLow", fl(d.f32(0x78)));
    x.value(n, "LodDistVlow", fl(d.f32(0x7C)));
    x.value(n, "FlagsHigh", d.u32(0x80) & 0xFF);
    x.value(n, "FlagsMed", d.u32(0x84) & 0xFF);
    x.value(n, "FlagsLow", d.u32(0x88) & 0xFF);
    x.value(n, "FlagsVlow", d.u32(0x8C) & 0xFF);
    if let Some(sg) = d.deref(0x10) {
        x.open(n, "ShaderGroup");
        write_shader_group(x, n + 1, sg, dds)?;
        x.close(n, "ShaderGroup");
    }
    if let Some(sk) = d.deref(0x18).filter(|_| skeleton) {
        x.open(n, "Skeleton");
        write_skeleton(x, n + 1, sk);
        x.close(n, "Skeleton");
    }
    if let Some(j) = d.deref(0x90) {
        x.open(n, "Joints");
        write_joints(x, n + 1, j);
        x.close(n, "Joints");
    }
    let high = d.u64(0x50);
    let lists = [
        (high, "DrawableModelsHigh"),
        (d.u64(0x58), "DrawableModelsMedium"),
        (d.u64(0x60), "DrawableModelsLow"),
        (d.u64(0x68), "DrawableModelsVeryLow"),
    ];
    for (ptr, tag) in lists {
        write_models(x, n, d, ptr, tag);
    }
    let models = d.u64(0xA0);
    if models != 0 && models != high {
        write_models(x, n, d, models, "DrawableModelsX");
    }
    Ok(())
}

fn write_models(x: &mut Xml, n: usize, d: Block<'_>, ptr: u64, tag: &str) {
    let Some(h) = d.resource().at(ptr) else { return };
    let cap = h.u16(0x0A) as usize;
    let Some(arr) = h.deref(0) else { return };
    if cap == 0 {
        return;
    }
    x.open(n, tag);
    for i in 0..cap {
        if let Some(m) = d.resource().at(arr.u64(i * 8)) {
            x.open(n + 1, "Item");
            write_model(x, n + 2, m);
            x.close(n + 1, "Item");
        }
    }
    x.close(n, tag);
}

fn write_model(x: &mut Xml, n: usize, m: Block<'_>) {
    let bind = m.u32(0x28);
    let rmf = m.u16(0x2C);
    x.value(n, "RenderMask", rmf & 0xFF);
    x.value(n, "Flags", rmf >> 8);
    x.value(n, "HasSkin", (bind >> 8) & 0xFF);
    x.value(n, "BoneIndex", bind >> 24);
    x.value(n, "Unknown1", bind & 0xFF);
    let count = m.u16(0x10) as usize;
    let Some(geoms) = m.deref(0x08).filter(|_| count > 0) else { return };
    let map = m.deref(0x20);
    let bounds = m.deref(0x18);
    let nb = if count > 1 { count + 1 } else { count };
    x.open(n, "Geometries");
    for i in 0..count {
        let Some(g) = m.resource().at(geoms.u64(i * 8)) else { continue };
        let shader = map.map_or(0, |s| s.u16(i * 2));
        let k = if nb > 1 && i + 1 < nb { i + 1 } else { 0 };
        let (min, max) =
            bounds.map_or(([0.; 4], [0.; 4]), |b| (b.vec4(k * 32), b.vec4(k * 32 + 16)));
        x.open(n + 1, "Item");
        write_geometry(x, n + 2, g, shader, min, max);
        x.close(n + 1, "Item");
    }
    x.close(n, "Geometries");
}

fn write_geometry(x: &mut Xml, n: usize, g: Block<'_>, shader: u16, min: [f32; 4], max: [f32; 4]) {
    x.value(n, "ShaderIndex", shader);
    x.self_closing(n, &format!("BoundingBoxMin {}", xyzw(min)));
    x.self_closing(n, &format!("BoundingBoxMax {}", xyzw(max)));
    let bn = g.u16(0x72) as usize;
    if bn > 0
        && let Some(b) = g.deref(0x68)
    {
        let mut s = String::with_capacity(bn * 4);
        for i in 0..bn {
            if i > 0 {
                s.push_str(", ");
            }
            let _ = write!(s, "{}", b.u16(i * 2));
        }
        x.string(n, "BoneIDs", &s);
    }
    if let Some(vb) = g.deref(0x18) {
        x.open(n, "VertexBuffer");
        write_vertex_buffer(x, n + 1, vb);
        x.close(n, "VertexBuffer");
    }
    if let Some(ib) = g.deref(0x38) {
        x.open(n, "IndexBuffer");
        let count = ib.u32(0x08) as usize;
        if count > 0
            && let Some(d) = ib.deref(0x10)
        {
            let idx: Vec<u16> = (0..count).map(|i| d.u16(i * 2)).collect();
            x.raw_array(n + 1, "Data", &idx, |v| v.to_string(), 24);
        }
        x.close(n, "IndexBuffer");
    }
}

fn write_vertex_buffer(x: &mut Xml, n: usize, vb: Block<'_>) {
    x.value(n, "Flags", vb.u16(0x0A));
    let info = vb.deref(0x30);
    if let Some(i) = info {
        write_layout(x, n, i, "Layout");
    }
    let count = vb.u32(0x18) as usize;
    let p1 = vb.u64(0x10);
    let p2 = vb.u64(0x20);
    if let Some(d) = vb.resource().at(p1) {
        x.open(n, "Data");
        write_vertex_data(x, n + 1, d, info, count);
        x.close(n, "Data");
    }
    if p2 != p1
        && let Some(d) = vb.resource().at(p2)
    {
        x.open(n, "Data2");
        write_vertex_data(x, n + 1, d, info, count);
        x.close(n, "Data2");
    }
}

/// `VertexDeclaration.WriteXml`: the layout type and one empty tag per declared semantic.
pub fn write_layout(x: &mut Xml, n: usize, decl: Block<'_>, tag: &str) {
    let flags = decl.u32(0);
    x.open(n, &format!("{tag} type=\"{}\"", decl_type_name(decl.u64(8))));
    for (k, s) in SEMANTICS.iter().enumerate() {
        if flags >> k & 1 == 1 {
            x.self_closing(n + 1, s);
        }
    }
    x.close(n, tag);
}

/// One line a vertex: the declared components in semantic order, three spaces between
/// components and one between their values.
fn write_vertex_data(x: &mut Xml, n: usize, d: Block<'_>, info: Option<Block<'_>>, count: usize) {
    let Some(info) = info else {
        for _ in 0..count {
            x.indent(n);
            x.nl();
        }
        return;
    };
    let flags = info.u32(0);
    let types = info.u64(8);
    let stride = info.u16(4) as usize;
    let mut comps: Vec<(u8, usize)> = Vec::with_capacity(16);
    let mut off = 0;
    for k in 0..16 {
        if flags >> k & 1 == 1 {
            let ct = ((types >> (k * 4)) & 0xF) as u8;
            comps.push((ct, off));
            off += component_size(ct).0;
        }
    }
    let data = d.tail();
    x.s.reserve(count * comps.len() * 24);
    for v in 0..count {
        x.indent(n);
        let base = v * stride;
        for (ci, &(ct, o)) in comps.iter().enumerate() {
            if ci > 0 {
                x.s.push_str("   ");
            }
            let at = base + o;
            let len = component_size(ct).0;
            let Some(b) = data.get(at..at + len) else { continue };
            let f32_at = |i: usize| f32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
            let h_at = |i: usize| half_to_f32(u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]));
            let s = &mut x.s;
            match ct {
                2 | 5 | 6 | 7 => {
                    for i in 0..component_size(ct).1 {
                        if i > 0 {
                            s.push(' ');
                        }
                        s.push_str(&fl(f32_at(i)));
                    }
                }
                1 | 3 => {
                    for i in 0..component_size(ct).1 {
                        if i > 0 {
                            s.push(' ');
                        }
                        s.push_str(&fl(h_at(i)));
                    }
                }
                8 | 9 => {
                    let _ = write!(s, "{} {} {} {}", b[0], b[1], b[2], b[3]);
                }
                10 => {
                    for i in 0..4 {
                        if i > 0 {
                            s.push(' ');
                        }
                        s.push_str(&fl(b[i] as i8 as f32 / 127.));
                    }
                }
                _ => {}
            }
        }
        x.nl();
    }
}

fn write_shader_group(
    x: &mut Xml,
    n: usize,
    sg: Block<'_>,
    dds: Option<&Path>,
) -> Result<(), Error> {
    if let Some(td) = sg.deref(0x08) {
        let list: Vec<Tex> =
            TextureDictionary::new(td).textures().map(|t| Tex::from_view(&t)).collect();
        ytd::write_dict(x, n, "TextureDictionary", &list, dds)?;
    }
    let count = sg.u16(0x18) as usize;
    let Some(arr) = sg.deref(0x10).filter(|_| count > 0) else {
        x.self_closing(n, "Shaders");
        return Ok(());
    };
    x.open(n, "Shaders");
    for i in 0..count {
        if let Some(s) = sg.resource().at(arr.u64(i * 8)) {
            x.open(n + 1, "Item");
            write_shader(x, n + 2, s);
            x.close(n + 1, "Item");
        }
    }
    x.close(n, "Shaders");
    Ok(())
}

fn write_shader(x: &mut Xml, n: usize, s: Block<'_>) {
    x.string(n, "Name", &hash_str(s.u32(0x08)));
    x.string(n, "FileName", &hash_str(s.u32(0x18)));
    x.value(n, "RenderBucket", s.u8(0x11));
    let Some(p) = s.deref(0x00) else { return };
    x.open(n, "Parameters");
    let c = n + 1;
    let count = s.u8(0x10) as usize;
    let data_len: usize = (0..count).map(|i| 16 * p.u8(i * 16) as usize).sum();
    let res = s.resource();
    for i in 0..count {
        let kind = p.u8(i * 16);
        let ptr = p.u64(i * 16 + 8);
        let hash = p.u32(count * 16 + data_len + i * 4);
        let ty = match kind {
            0 => "Texture",
            1 => "Vector",
            _ => "Array",
        };
        let head = format!("Item name=\"{}\" type=\"{ty}\"", param_name(hash));
        match (kind, res.at(ptr)) {
            (0, Some(t)) => {
                x.open(c, &head);
                x.string(c + 1, "Name", &escape(t.str(0x28).unwrap_or("")));
                x.close(c, "Item");
            }
            (1, Some(v)) => x.self_closing(c, &format!("{head} {}", xyzw(v.vec4(0)))),
            (k, Some(v)) if k > 1 => {
                x.open(c, &head);
                for j in 0..k as usize {
                    x.self_closing(c + 1, &format!("Value {}", xyzw(v.vec4(j * 16))));
                }
                x.close(c, "Item");
            }
            _ => x.self_closing(c, &head),
        }
    }
    x.close(n, "Parameters");
}

fn write_skeleton(x: &mut Xml, n: usize, sk: Block<'_>) {
    x.value(n, "Unknown1C", sk.u32(0x1C));
    x.value(n, "Unknown50", sk.u32(0x50));
    x.value(n, "Unknown54", sk.u32(0x54));
    x.value(n, "Unknown58", sk.u32(0x58));
    let count = sk.u16(0x5E) as usize;
    let Some(bones) = sk.deref(0x20) else { return };
    let tr = sk.deref(0x30);
    if count == 0 {
        x.self_closing(n, "Bones");
        return;
    }
    x.open(n, "Bones");
    for i in 0..count {
        let b = bones.offset(i * 0x50);
        let c = n + 2;
        x.open(n + 1, "Item");
        x.string(c, "Name", b.str(0x38).unwrap_or(""));
        x.value(c, "Tag", b.u16(0x44));
        x.value(c, "Index", b.i16(0x42));
        x.value(c, "ParentIndex", b.i16(0x32));
        x.value(c, "SiblingIndex", b.i16(0x30));
        x.string(c, "Flags", &ybn::flags_name(b.u16(0x40) as u32, &BONE_FLAGS));
        x.self_closing(c, &format!("Translation {}", xyz(b.vec3(0x10))));
        x.self_closing(c, &format!("Rotation {}", xyzw(b.vec4(0))));
        x.self_closing(c, &format!("Scale {}", xyz(b.vec3(0x20))));
        let unk = tr.map_or([0.; 4], |t| {
            let m = i * 64;
            [t.f32(m + 12), t.f32(m + 28), t.f32(m + 44), t.f32(m + 60)]
        });
        x.self_closing(c, &format!("TransformUnk {}", xyzw(unk)));
        x.close(n + 1, "Item");
    }
    x.close(n, "Bones");
}

fn write_joints(x: &mut Xml, n: usize, j: Block<'_>) {
    let rc = j.u16(0x30) as usize;
    if rc > 0
        && let Some(r) = j.deref(0x10)
    {
        x.open(n, "RotationLimits");
        for i in 0..rc {
            let l = r.offset(i * 0xC0);
            x.open(n + 1, "Item");
            x.value(n + 2, "BoneId", l.u16(0x08));
            x.value(n + 2, "UnknownA", l.u16(0x0A));
            x.self_closing(n + 2, &format!("Min {}", xyz(l.vec3(0x5C))));
            x.self_closing(n + 2, &format!("Max {}", xyz(l.vec3(0x68))));
            x.close(n + 1, "Item");
        }
        x.close(n, "RotationLimits");
    }
    let tc = j.u16(0x32) as usize;
    if tc > 0
        && let Some(t) = j.deref(0x18)
    {
        x.open(n, "TranslationLimits");
        for i in 0..tc {
            let l = t.offset(i * 0x40);
            x.open(n + 1, "Item");
            x.value(n + 2, "BoneId", l.u32(0x08));
            x.self_closing(n + 2, &format!("Min {}", xyz(l.vec3(0x20))));
            x.self_closing(n + 2, &format!("Max {}", xyz(l.vec3(0x30))));
            x.close(n + 1, "Item");
        }
        x.close(n, "TranslationLimits");
    }
}

fn rgb(l: Block<'_>, at: usize) -> String {
    format!("r=\"{}\" g=\"{}\" b=\"{}\"", l.u8(at), l.u8(at + 1), l.u8(at + 2))
}

pub fn write_light(x: &mut Xml, n: usize, l: Block<'_>) {
    x.self_closing(n, &format!("Position {}", xyz(l.vec3(0x08))));
    x.self_closing(n, &format!("Colour {}", rgb(l, 0x18)));
    x.value(n, "Flashiness", l.u8(0x1B));
    x.value(n, "Intensity", fl(l.f32(0x1C)));
    x.value(n, "Flags", l.u32(0x20));
    x.value(n, "BoneId", l.u16(0x24));
    x.string(n, "Type", &light_type_name(l.u8(0x26)));
    x.value(n, "GroupId", l.u8(0x27));
    x.value(n, "TimeFlags", l.u32(0x28));
    x.value(n, "Falloff", fl(l.f32(0x2C)));
    x.value(n, "FalloffExponent", fl(l.f32(0x30)));
    x.self_closing(n, &format!("CullingPlaneNormal {}", xyz(l.vec3(0x34))));
    x.value(n, "CullingPlaneOffset", fl(l.f32(0x40)));
    x.value(n, "Unknown45", l.u8(0x45));
    x.value(n, "Unknown46", l.u16(0x46));
    x.value(n, "VolumeIntensity", fl(l.f32(0x4C)));
    x.value(n, "VolumeSizeScale", fl(l.f32(0x50)));
    x.self_closing(n, &format!("VolumeOuterColour {}", rgb(l, 0x54)));
    x.value(n, "LightHash", l.u8(0x57));
    x.value(n, "VolumeOuterIntensity", fl(l.f32(0x58)));
    x.value(n, "CoronaSize", fl(l.f32(0x5C)));
    x.value(n, "VolumeOuterExponent", fl(l.f32(0x60)));
    x.value(n, "LightFadeDistance", l.u8(0x64));
    x.value(n, "ShadowBlur", l.u8(0x44));
    x.value(n, "ShadowFadeDistance", l.u8(0x65));
    x.value(n, "SpecularFadeDistance", l.u8(0x66));
    x.value(n, "VolumetricFadeDistance", l.u8(0x67));
    x.value(n, "ShadowNearClip", fl(l.f32(0x68)));
    x.value(n, "CoronaIntensity", fl(l.f32(0x6C)));
    x.value(n, "CoronaZBias", fl(l.f32(0x70)));
    x.self_closing(n, &format!("Direction {}", xyz(l.vec3(0x74))));
    x.self_closing(n, &format!("Tangent {}", xyz(l.vec3(0x80))));
    x.value(n, "ConeInnerAngle", fl(l.f32(0x8C)));
    x.value(n, "ConeOuterAngle", fl(l.f32(0x90)));
    x.self_closing(n, &format!("Extent {}", xyz(l.vec3(0x94))));
    x.string(n, "ProjectedTextureHash", &hash_str(l.u32(0xA0)));
}

/// A `.ydr` as CodeWalker's `YdrXml.GetXml` writes it.
pub fn ydr_to_xml(file: &[u8], dds: Option<&Path>) -> Result<String, Error> {
    let res = athanor_formats::Resource::from_file(file)?;
    let mut x = Xml::new();
    write_node(&mut x, 0, res.root(), "Drawable", dds)?;
    Ok(x.finish())
}

/// A `.ydd` as CodeWalker's `YddXml.GetXml` writes it.
pub fn ydd_to_xml(file: &[u8], dds: Option<&Path>) -> Result<String, Error> {
    let res = athanor_formats::Resource::from_file(file)?;
    let root = res.root();
    let mut x = Xml::new();
    x.open(0, "DrawableDictionary");
    let count = root.u16(0x38) as usize;
    if let Some(arr) = root.deref(0x30) {
        for i in 0..count {
            if let Some(d) = res.at(arr.u64(i * 8)) {
                write_node(&mut x, 1, d, "Item", dds)?;
            }
        }
    }
    x.close(0, "DrawableDictionary");
    Ok(x.finish())
}
