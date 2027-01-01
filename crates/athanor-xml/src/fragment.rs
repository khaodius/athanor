//! Fragments (`.yft`) as CodeWalker's XML (`FragType.WriteXml` and the blocks under it): the
//! main drawable and its variants, bone transforms, the three physics LODs with archetypes,
//! articulated bodies and joints, groups and children, glass windows, vehicle glass shatter
//! maps, lights and cloths.

use std::path::Path;

use athanor_formats::res::Block;

use crate::Error;
use crate::drawable::{write_base_ex, write_layout, write_light};
use crate::writer::{Xml, escape, fl, v4, xyz, xyzw};
use crate::ybn::write_frag_node;

/// Which drawables export without their skeleton and bounds: with a physics LOD group, the
/// physics children's drawables and the drawable array share the main drawable's.
#[derive(Clone, Copy)]
struct Ctx<'a> {
    dds: Option<&'a Path>,
    children_share: bool,
}

fn f32s(b: Block<'_>, at: usize, n: usize) -> Vec<f32> {
    (0..n).map(|i| b.f32(at + i * 4)).collect()
}

/// `Matrix4F_s.ToArray`: the four columns' xyz.
fn matrix4f(b: Block<'_>, at: usize) -> Vec<f32> {
    (0..4).flat_map(|c| b.vec3(at + c * 16)).collect()
}

fn write_frag_drawable(
    x: &mut Xml,
    n: usize,
    d: Block<'_>,
    tag: &str,
    name: Option<&str>,
    child: bool,
    cx: Ctx<'_>,
) -> Result<(), Error> {
    x.open(n, tag);
    let n1 = n + 1;
    let name = name.unwrap_or_else(|| d.str(0x130).unwrap_or(""));
    x.string(n1, "Name", &escape(name));
    x.raw_array(n1, "Matrix", &matrix4f(d, 0xB0), |v| fl(*v), 3);
    let cap = d.u16(0x102) as usize;
    if let Some(mats) = d.deref(0x108).filter(|_| cap > 0) {
        x.open(n1, &format!("Matrices capacity=\"{cap}\""));
        let inds = d.deref(0xF8);
        let ni = d.u16(0x100) as usize;
        for i in 0..cap.min(d.u16(0x110) as usize) {
            let id = inds.filter(|_| i < ni).map_or(0, |b| b.u64(i * 8));
            x.open(n1 + 1, &format!("Item id=\"{id}\""));
            x.raw_rows(n1 + 2, &matrix4f(mats, i * 64), |v| fl(*v), 3);
            x.close(n1 + 1, "Item");
        }
        x.close(n1, "Matrices");
    }
    write_base_ex(x, n1, d, cx.dds, !child)?;
    if !child && let Some(b) = d.deref(0xF0) {
        write_frag_node(x, n1, Some(b), "Bounds");
    }
    x.close(n, tag);
    Ok(())
}

fn write_bone_transforms(x: &mut Xml, n: usize, b: Block<'_>) {
    let tag = format!("BoneTransforms unk=\"{}\"", b.u16(0x12));
    let count = b.u8(0x10) as usize;
    if count == 0 {
        return x.self_closing(n, &tag);
    }
    x.open(n, &tag);
    for i in 0..count {
        x.open(n + 1, "Item");
        x.raw_rows(n + 2, &f32s(b, 0x20 + i * 48, 12), |v| fl(*v), 4);
        x.close(n + 1, "Item");
    }
    x.close(n, "BoneTransforms");
}

fn write_glass_window(x: &mut Xml, n: usize, w: Block<'_>) {
    x.value(n, "Flags", w.u16(0x56));
    x.open(n, "Projection");
    let rows: Vec<f32> = [0x00, 0x10, 0x20].into_iter().flat_map(|r| w.vec3(r)).collect();
    x.raw_rows(n + 1, &rows, |v| fl(*v), 3);
    x.close(n, "Projection");
    x.value(n, "UnkFloat13", fl(w.f32(0x30)));
    x.value(n, "UnkFloat14", fl(w.f32(0x34)));
    x.value(n, "UnkFloat15", fl(w.f32(0x38)));
    x.value(n, "UnkFloat16", fl(w.f32(0x3C)));
    x.value(n, "Thickness", fl(w.f32(0x50)));
    x.value(n, "UnkFloat18", fl(w.f32(0x58)));
    x.value(n, "UnkFloat19", fl(w.f32(0x5C)));
    x.self_closing(n, &format!("Tangent {}", xyz(w.vec3(0x60))));
    write_layout(x, n, w.offset(0x40), "Layout");
}

/// A shatter map row as CodeWalker reads and writes it: `Start1 End1 Data1 [Start2 [End2 Data2]]`.
struct ShatterRow<'a> {
    start1: u8,
    data1: Option<&'a [u8]>,
    start2: u8,
    data2: Option<&'a [u8]>,
}

fn read_shatter_row<'a>(d: &'a [u8], pos: &mut usize) -> Option<ShatterRow<'a>> {
    let take = |pos: &mut usize, n: usize| -> Option<&'a [u8]> {
        let s = d.get(*pos..*pos + n)?;
        *pos += n;
        Some(s)
    };
    let h = take(pos, 2)?;
    let (start1, end1) = (h[0], h[1]);
    let mut row = ShatterRow { start1, data1: None, start2: 0, data2: None };
    let n = end1 as i32 - start1 as i32 + 1;
    if n > 0 {
        row.data1 = Some(take(pos, n as usize)?);
        row.start2 = take(pos, 1)?[0];
        if row.start2 != 255 {
            let end2 = take(pos, 1)?[0];
            let n2 = end2 as i32 - row.start2 as i32 + 1;
            if n2 > 0 {
                row.data2 = Some(take(pos, n2 as usize)?);
            }
        }
    }
    Some(row)
}

fn shatter_line(r: &ShatterRow<'_>, width: usize) -> String {
    let mut s = String::with_capacity(width * 2);
    let mut cpos = 0usize;
    if let Some(d1) = r.data1 {
        for _ in 0..r.start1 {
            s.push_str("##");
        }
        for b in d1 {
            s.push_str(&format!("{b:02X}"));
        }
        cpos = r.start1 as usize + d1.len();
    }
    if let Some(d2) = r.data2 {
        for _ in cpos..r.start2 as usize {
            s.push_str("--");
        }
        for b in d2 {
            s.push_str(&format!("{b:02X}"));
        }
        cpos = r.start2 as usize + d2.len();
    }
    for _ in cpos..width {
        s.push_str("##");
    }
    s
}

fn write_vehicle_glass(x: &mut Xml, n: usize, b: Block<'_>) {
    let count = b.u16(6) as usize;
    let total = b.u32(8) as usize;
    let data = b.slice(0, total.max(16));
    let mut pos = 16 + (count + (count & 1)) * 8;
    for _ in 0..count {
        if pos + 112 > data.len() {
            break;
        }
        let w = b.offset(pos);
        x.open(n, "Window");
        let m = n + 1;
        x.value(m, "ItemID", w.u16(0x44));
        x.value(m, "UnkUshort1", w.u16(0x46));
        x.value(m, "UnkUshort4", w.u16(0x60));
        x.value(m, "UnkUshort5", w.u16(0x62));
        x.open(m, "Projection");
        x.raw_rows(m + 1, &f32s(w, 0, 16), |v| fl(*v), 4);
        x.close(m, "Projection");
        x.value(m, "UnkFloat17", fl(w.f32(0x58)));
        x.value(m, "UnkFloat18", fl(w.f32(0x5C)));
        x.value(m, "CracksTextureTiling", fl(w.f32(0x64)));
        let width = w.u16(0x48) as usize;
        let rows = w.u16(0x4A) as usize;
        let bytes = w.u16(0x4C) as usize;
        let mut p = pos + 112;
        if bytes != 0 {
            p += rows * 2;
            x.open(m, "ShatterMap");
            for _ in 0..rows {
                let Some(r) = read_shatter_row(data, &mut p) else { break };
                x.indent(m + 1);
                x.push(&shatter_line(&r, width));
                x.nl();
            }
            x.close(m, "ShatterMap");
        }
        x.close(n, "Window");
        pos = p + (16 - p % 16) % 16;
    }
}

fn write_archetype(x: &mut Xml, n: usize, a: Block<'_>) {
    x.string(n, "Name", &escape(a.str(0x18).unwrap_or("")));
    x.value(n, "Mass", fl(a.f32(0x40)));
    x.value(n, "MassInv", fl(a.f32(0x44)));
    x.value(n, "Unknown48", fl(a.f32(0x48)));
    x.value(n, "Unknown4C", fl(a.f32(0x4C)));
    x.value(n, "Unknown50", fl(a.f32(0x50)));
    x.value(n, "Unknown54", fl(a.f32(0x54)));
    x.self_closing(n, &format!("InertiaTensor {}", xyz(a.vec3(0x60))));
    x.self_closing(n, &format!("InertiaTensorInv {}", xyz(a.vec3(0x70))));
    if let Some(b) = a.deref(0x20) {
        write_frag_node(x, n, Some(b), "Bounds");
    }
}

fn write_articulated_body(x: &mut Xml, n: usize, ab: Block<'_>) {
    let ii: Vec<u32> = (0..22).map(|i| ab.u32(0x10 + i * 4)).collect();
    x.raw_array(n, "ItemIndices", &ii, |v| v.to_string(), 22);
    x.raw_array(n, "ItemFlags", ab.slice(0x8A, 22), |v| v.to_string(), 22);
    let vc = ab.u8(0x88) as usize;
    if let Some(uv) = ab.deref(0x80).filter(|_| vc > 0) {
        let vs: Vec<[f32; 4]> = (0..vc).map(|i| uv.vec4(i * 16)).collect();
        x.raw_array(n, "UnknownVectors", &vs, |v| v4(*v), 1);
    }
    let jc = ab.u8(0x89) as usize;
    if let Some(arr) = ab.deref(0x78) {
        x.open(n, "Joints");
        for i in 0..jc {
            match ab.resource().at(arr.u64(i * 8)) {
                Some(j) => {
                    let ty = j.u8(0x15);
                    let name = match ty {
                        0 => "DOF1".to_string(),
                        1 => "DOF3".to_string(),
                        t => t.to_string(),
                    };
                    x.open(n + 1, &format!("Item type=\"{name}\""));
                    let m = n + 2;
                    x.value(m, "FragIndex1", j.u8(0x16));
                    x.value(m, "FragIndex2", j.u8(0x17));
                    x.value(m, "Unknown10", fl(j.f32(0x10)));
                    const TAGS: [&str; 9] = [
                        "Unknown20",
                        "Unknown30",
                        "Unknown40",
                        "Unknown50",
                        "Unknown60",
                        "Unknown70",
                        "Unknown80",
                        "Unknown90",
                        "UnknownA0",
                    ];
                    for (k, t) in TAGS.iter().enumerate() {
                        x.self_closing(m, &format!("{t} {}", xyzw(j.vec4(0x20 + k * 16))));
                    }
                    x.close(n + 1, "Item");
                }
                None => x.self_closing(n + 1, "Item"),
            }
        }
        x.close(n, "Joints");
    }
}

/// A group's 40-byte name, its bytes as characters with the zeros left out.
fn group_name(g: Block<'_>) -> String {
    g.slice(0x80, 40).iter().filter(|&&c| c != 0).map(|&c| c as char).collect()
}

fn write_group(x: &mut Xml, n: usize, g: Block<'_>) {
    x.string(n, "Name", &escape(&group_name(g)));
    x.value(n, "ParentIndex", g.u8(0x4D));
    x.value(n, "GlassWindowIndex", g.u8(0x52));
    x.value(n, "GlassFlags", g.u8(0x53));
    const A: [&str; 14] = [
        "Strength",
        "ForceTransmissionScaleUp",
        "ForceTransmissionScaleDown",
        "JointStiffness",
        "MinSoftAngle1",
        "MaxSoftAngle1",
        "MaxSoftAngle2",
        "MaxSoftAngle3",
        "RotationSpeed",
        "RotationStrength",
        "RestoringStrength",
        "RestoringMaxTorque",
        "LatchStrength",
        "Mass",
    ];
    for (i, t) in A.iter().enumerate() {
        x.value(n, t, fl(g.f32(0x10 + i * 4)));
    }
    x.value(n, "MinDamageForce", fl(g.f32(0x54)));
    x.value(n, "DamageHealth", fl(g.f32(0x58)));
    const B: [&str; 8] = [
        "UnkFloat5C",
        "UnkFloat60",
        "UnkFloat64",
        "UnkFloat68",
        "UnkFloat6C",
        "UnkFloat70",
        "UnkFloat74",
        "UnkFloat78",
    ];
    for (i, t) in B.iter().enumerate() {
        x.value(n, t, fl(g.f32(0x5C + i * 4)));
    }
    x.value(n, "UnkFloatA8", fl(g.f32(0xA8)));
}

fn write_child(
    x: &mut Xml,
    n: usize,
    c: Block<'_>,
    lod: Block<'_>,
    i: usize,
    cx: Ctx<'_>,
) -> Result<(), Error> {
    x.value(n, "GroupIndex", c.u16(0x10));
    x.value(n, "BoneTag", c.u16(0x12));
    x.value(n, "PristineMass", fl(c.f32(0x08)));
    x.value(n, "DamagedMass", fl(c.f32(0x0C)));
    let count = lod.u8(0x11D) as usize;
    let within = i < count;
    let uf = lod.deref(0x28).filter(|_| within).map_or(0.0, |b| b.f32(i * 4));
    let uv = lod.deref(0xF8).filter(|_| within).map_or([0.0; 4], |b| b.vec4(i * 16));
    let it = lod.deref(0xF0).filter(|_| within).map_or([0.0; 4], |b| b.vec4(i * 16));
    x.value(n, "UnkFloat", fl(uf));
    x.self_closing(n, &format!("UnkVec {}", xyzw(uv)));
    x.self_closing(n, &format!("InertiaTensor {}", xyzw(it)));
    if c.u64(0xB0) != 0 {
        x.self_closing(n, "EventSet");
    }
    if let Some(d) = c.deref(0xA0) {
        write_frag_drawable(x, n, d, "Drawable", None, cx.children_share, cx)?;
    }
    if let Some(d) = c.deref(0xA8) {
        write_frag_drawable(x, n, d, "Drawable2", None, cx.children_share, cx)?;
    }
    Ok(())
}

fn write_lod(x: &mut Xml, n: usize, l: Block<'_>, cx: Ctx<'_>) -> Result<(), Error> {
    x.value(n, "Unknown14", fl(l.f32(0x14)));
    x.value(n, "Unknown18", fl(l.f32(0x18)));
    x.value(n, "Unknown1C", fl(l.f32(0x1C)));
    const V: [(&str, usize); 9] = [
        ("PositionOffset", 0x30),
        ("Unknown40", 0x40),
        ("Unknown50", 0x50),
        ("DampingLinearC", 0x60),
        ("DampingLinearV", 0x70),
        ("DampingLinearV2", 0x80),
        ("DampingAngularC", 0x90),
        ("DampingAngularV", 0xA0),
        ("DampingAngularV2", 0xB0),
    ];
    for (t, at) in V {
        x.self_closing(n, &format!("{t} {}", xyz(l.vec3(at))));
    }
    for (at, tag) in [(0xD8, "Archetype"), (0xE0, "Archetype2")] {
        if let Some(a) = l.deref(at) {
            x.open(n, tag);
            write_archetype(x, n + 1, a);
            x.close(n, tag);
        }
    }
    if let Some(ab) = l.deref(0x20) {
        x.open(n, "ArticulatedBody");
        write_articulated_body(x, n + 1, ab);
        x.close(n, "ArticulatedBody");
    }
    if let Some(t) = l.deref(0x100) {
        x.open(n, "Transforms");
        for i in 0..t.u32(0x10) as usize {
            x.open(n + 1, "Item");
            x.raw_rows(n + 2, &f32s(t, 0x20 + i * 64, 16), |v| fl(*v), 4);
            x.close(n + 1, "Item");
        }
        x.close(n, "Transforms");
    }
    let res = l.resource();
    let gc = l.u8(0x11A) as usize;
    if let Some(arr) = l.deref(0xC8) {
        if gc == 0 {
            x.self_closing(n, "Groups");
        } else {
            x.open(n, "Groups");
            for i in 0..gc {
                if let Some(g) = res.at(arr.u64(i * 8)) {
                    x.open(n + 1, "Item");
                    write_group(x, n + 2, g);
                    x.close(n + 1, "Item");
                }
            }
            x.close(n, "Groups");
        }
    }
    let cc = l.u8(0x11D) as usize;
    if let Some(arr) = l.deref(0xD0) {
        x.open(n, "Children");
        for i in 0..cc {
            match res.at(arr.u64(i * 8)) {
                Some(c) => {
                    x.open(n + 1, "Item");
                    write_child(x, n + 2, c, l, i, cx)?;
                    x.close(n + 1, "Item");
                }
                None => x.self_closing(n + 1, "Item"),
            }
        }
        x.close(n, "Children");
    }
    for (at, cat, tag) in [(0x108, 0x118, "UnknownData1"), (0x110, 0x119, "UnknownData2")] {
        let c = l.u8(cat) as usize;
        if let Some(b) = l.deref(at) {
            x.raw_array(n, tag, b.slice(0, c), |v| v.to_string(), 10);
        }
    }
    Ok(())
}

/// `FragType.WriteXml`.
pub fn write_fragment(
    x: &mut Xml,
    n: usize,
    f: Block<'_>,
    dds: Option<&Path>,
) -> Result<(), Error> {
    let res = f.resource();
    x.string(n, "Name", &escape(f.str(0x58).unwrap_or("")));
    x.self_closing(n, &format!("BoundingSphereCenter {}", xyz(f.vec3(0x20))));
    x.value(n, "BoundingSphereRadius", fl(f.f32(0x2C)));
    x.value(n, "UnknownB0", f.i32(0xB0));
    x.value(n, "UnknownB8", f.i32(0xB8));
    x.value(n, "UnknownBC", f.i32(0xBC));
    x.value(n, "UnknownC0", f.i32(0xC0));
    x.value(n, "UnknownC4", f.i32(0xC4));
    x.value(n, "UnknownCC", fl(f.f32(0xCC)));
    x.value(n, "GravityFactor", fl(f.f32(0xD0)));
    x.value(n, "BuoyancyFactor", fl(f.f32(0xD4)));

    let main = f.deref(0x30).or_else(|| f.deref(0xF8));
    let cx = Ctx { dds, children_share: f.u64(0xF0) != 0 && main.is_some() };
    let cloths = crate::cloth::cloths(f);
    let cloth_drawables: Vec<u64> =
        cloths.iter().filter_map(|c| crate::cloth::drawable_ptr(*c)).collect();
    if let Some(d) = f.deref(0x30).filter(|d| !cloth_drawables.contains(&d.ptr())) {
        write_frag_drawable(x, n, d, "Drawable", None, false, cx)?;
    }
    let ac = f.u32(0x48) as usize;
    if let Some(arr) = f.deref(0x38).filter(|_| ac > 0) {
        let names = f.deref(0x40);
        x.open(n, "DrawableArray");
        for i in 0..ac {
            if let Some(d) = res.at(arr.u64(i * 8)) {
                let name = names.and_then(|nb| res.str_at(nb.u64(i * 8))).unwrap_or("");
                write_frag_drawable(x, n + 1, d, "Item", Some(name), cx.children_share, cx)?;
            }
        }
        x.close(n, "DrawableArray");
    }
    if let Some(bt) = f.deref(0xA8) {
        write_bone_transforms(x, n, bt);
    }
    if let Some(g) = f.deref(0xF0) {
        x.open(n, "Physics");
        for (i, tag) in ["LOD1", "LOD2", "LOD3"].iter().enumerate() {
            if let Some(l) = g.deref(0x10 + i * 8) {
                x.open(n + 1, tag);
                write_lod(x, n + 2, l, cx)?;
                x.close(n + 1, tag);
            }
        }
        x.close(n, "Physics");
    }
    if let Some(v) = f.deref(0x120) {
        x.open(n, "VehicleGlassWindows");
        write_vehicle_glass(x, n + 1, v);
        x.close(n, "VehicleGlassWindows");
    }
    if let Some(arr) = f.deref(0xE0) {
        let count = f.u8(0xD9) as usize;
        if count == 0 {
            x.self_closing(n, "GlassWindows");
        } else {
            x.open(n, "GlassWindows");
            for i in 0..count {
                if let Some(w) = res.at(arr.u64(i * 8)) {
                    x.open(n + 1, "Item");
                    write_glass_window(x, n + 2, w);
                    x.close(n + 1, "Item");
                }
            }
            x.close(n, "GlassWindows");
        }
    }
    let lc = f.u16(0x118) as usize;
    match f.deref(0x110).filter(|_| lc > 0) {
        Some(l) => {
            x.open(n, "Lights");
            for i in 0..lc {
                x.open(n + 1, "Item");
                write_light(x, n + 2, l.offset(i * 168));
                x.close(n + 1, "Item");
            }
            x.close(n, "Lights");
        }
        None => x.self_closing(n, "Lights"),
    }
    if !cloths.is_empty() {
        x.open(n, "Cloths");
        for c in &cloths {
            x.open(n + 1, "Item");
            crate::cloth::write_environment_cloth(x, n + 2, *c, dds, |x, n, d, tag| {
                write_frag_drawable(x, n, d, tag, None, false, cx)
            })?;
            x.close(n + 1, "Item");
        }
        x.close(n, "Cloths");
    }
    Ok(())
}

/// A `.yft` as CodeWalker's `YftXml.GetXml` writes it.
pub fn yft_to_xml(file: &[u8], dds: Option<&Path>) -> Result<String, Error> {
    let res = athanor_formats::Resource::from_file(file)?;
    let mut x = Xml::new();
    x.open(0, "Fragment");
    write_fragment(&mut x, 1, res.root(), dds)?;
    x.close(0, "Fragment");
    Ok(x.finish())
}
