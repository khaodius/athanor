//! Fragments (`.yft`) from CodeWalker's XML (`FragType.ReadXml` and the blocks under it).
//!
//! As CodeWalker does on import, the physics children's drawables take the main drawable's
//! skeleton and their bounds from the LOD archetype's composite (the main drawable's bounds
//! when there is no archetype), each LOD's bound is its archetype's, and each group's child and
//! child-group indices and the root group count are rebuilt from the parent indices and the
//! children's group indices.

use std::path::Path;

use athanor_formats::builder::{BlockId, Builder};

use crate::Error;
use crate::cloth;
use crate::dom::{Node, parse_f32, parse_u32};
use crate::drawable_import::{
    build_base_ex, build_bound_parts, build_light, layout_decl, put_f32, put_u16, put_u32, put_u64,
    put_v3, put_v4,
};

pub const FRAGMENT_VFT: u32 = 1079456040;
pub const FRAG_DRAWABLE_VFT: u32 = 1080060872;
pub const YFT_VERSION: u32 = 162;
const NAN_FLAG: u32 = 0x7f800001;
const NAN_FLAG_C: u32 = 0x7fc00001;

/// CodeWalker's raw arrays: values split on whitespace.
pub(crate) fn raw_floats(text: &str) -> Vec<f32> {
    text.split_ascii_whitespace().map(parse_f32).collect()
}

pub(crate) fn raw_u32s(text: &str) -> Vec<u32> {
    text.split_ascii_whitespace().map(|s| s.parse().unwrap_or(0)).collect()
}

/// `GetRawVector4Array`: one `x, y, z, w` a line.
pub(crate) fn raw_vec4s(text: &str) -> Vec<[f32; 4]> {
    text.split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            let mut v = [0.0f32; 4];
            for (i, p) in l.split(',').take(4).enumerate() {
                v[i] = parse_f32(p.trim());
            }
            v
        })
        .collect()
}

fn child_floats(e: &Node<'_>, name: &str) -> Vec<f32> {
    e.child(name).map_or_else(Vec::new, |c| raw_floats(&c.text))
}

fn f32_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn vec4_bytes(v: &[[f32; 4]]) -> Vec<u8> {
    v.iter().flatten().flat_map(|f| f.to_le_bytes()).collect()
}

/// A `Matrix4F_s` from 12 floats (four columns' xyz), identity when the count is wrong.
fn put_matrix4f(d: &mut [u8], at: usize, a: &[f32]) {
    let cols: [[f32; 3]; 4] = if a.len() == 12 {
        std::array::from_fn(|c| [a[c * 3], a[c * 3 + 1], a[c * 3 + 2]])
    } else {
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0; 3]]
    };
    for (c, v) in cols.iter().enumerate() {
        put_v3(d, at + c * 16, *v);
        put_u32(d, at + c * 16 + 12, NAN_FLAG);
    }
}

/// A list of pointers to `items`, `None` as null; returns the array block.
fn ptr_array(b: &mut Builder, items: &[Option<BlockId>]) -> BlockId {
    let arr = b.system(vec![0u8; items.len() * 8]);
    for (i, it) in items.iter().enumerate() {
        if let Some(t) = it {
            b.ptr(arr, i * 8, *t, 0);
        }
    }
    arr
}

/// What a fragment's child drawable takes from its parent.
#[derive(Clone, Copy, Default)]
struct Share {
    skeleton: Option<BlockId>,
    bound: Option<BlockId>,
}

/// A built `FragDrawable`: its block, skeleton and bounds (root and composite children).
struct Built {
    id: BlockId,
    skeleton: Option<BlockId>,
    bound: Option<(BlockId, Vec<Option<BlockId>>)>,
}

fn build_frag_drawable(
    b: &mut Builder,
    e: &Node<'_>,
    dds: Option<&Path>,
    share: Option<Share>,
) -> Result<Built, Error> {
    let mut d = vec![0u8; 0x150];
    put_u32(&mut d, 0, FRAG_DRAWABLE_VFT);
    put_u32(&mut d, 4, 1);
    put_matrix4f(&mut d, 0xB0, &child_floats(e, "Matrix"));
    put_u16(&mut d, 0x112, 1);
    let id = b.system(d);
    let name = e.text_of("Name");
    if !name.is_empty() {
        let s = b.string(name);
        b.ptr(id, 0x130, s, 0);
    }
    if let Some(ms) = e.child("Matrices") {
        let cap = ms.attr("capacity").map_or(0, parse_u32) as usize;
        let items: Vec<&Node<'_>> = ms.all("Item").collect();
        let total = items.len().max(cap);
        let mut inds = vec![0u8; total * 8];
        let mut mats = vec![0u8; total * 64];
        for (i, it) in items.iter().enumerate() {
            let idv: u64 = it.attr("id").map_or(0, |v| v.trim().parse().unwrap_or(0));
            put_u64(&mut inds, i * 8, idv);
            put_matrix4f(&mut mats, i * 64, &raw_floats(&it.text));
        }
        for i in items.len()..total {
            put_matrix4f(&mut mats, i * 64, &[f32::NAN; 12]);
        }
        if total > 0 {
            let ib = b.system(inds);
            let mb = b.system(mats);
            b.ptr(id, 0xF8, ib, 0);
            b.ptr(id, 0x108, mb, 0);
        }
        let dd = b.data_mut(id);
        put_u16(dd, 0x100, total as u16);
        put_u16(dd, 0x102, total as u16);
        put_u16(dd, 0x110, items.len() as u16);
    }
    let skeleton = build_base_ex(b, id, e, dds, share.and_then(|s| s.skeleton))?;
    let mut bound = None;
    match share {
        Some(s) => {
            if let Some(bd) = s.bound {
                b.ptr(id, 0xF0, bd, 0);
            }
        }
        None => {
            if let Some(bn) = e.child("Bounds") {
                bound = build_bound_parts(b, bn, true)?;
                if let Some((r, _)) = &bound {
                    b.ptr(id, 0xF0, *r, 0);
                }
            }
        }
    }
    Ok(Built { id, skeleton, bound })
}

fn build_bone_transforms(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let items: Vec<Vec<f32>> = e.all("Item").map(|i| raw_floats(&i.text)).collect();
    let mut d = vec![0u8; 32 + items.len() * 48];
    d[0x10] = items.len() as u8;
    d[0x11] = items.len() as u8;
    put_u16(&mut d, 0x12, e.attr("unk").map_or(0, parse_u32) as u16);
    for (i, m) in items.iter().enumerate() {
        for (k, v) in m.iter().take(12).enumerate() {
            put_f32(&mut d, 0x20 + i * 48 + k * 4, *v);
        }
    }
    b.system(d)
}

fn build_glass_window(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let mut d = vec![0u8; 112];
    let proj = child_floats(e, "Projection");
    for r in 0..3 {
        if proj.len() == 9 {
            put_v3(&mut d, r * 16, [proj[r * 3], proj[r * 3 + 1], proj[r * 3 + 2]]);
        }
        put_u32(&mut d, r * 16 + 12, NAN_FLAG);
    }
    put_f32(&mut d, 0x30, e.value_f32("UnkFloat13"));
    put_f32(&mut d, 0x34, e.value_f32("UnkFloat14"));
    put_f32(&mut d, 0x38, e.value_f32("UnkFloat15"));
    put_f32(&mut d, 0x3C, e.value_f32("UnkFloat16"));
    let decl = e.child("Layout").map_or([0u8; 16], layout_decl);
    d[0x40..0x50].copy_from_slice(&decl);
    put_f32(&mut d, 0x50, e.value_f32("Thickness"));
    put_u16(&mut d, 0x54, 2);
    put_u16(&mut d, 0x56, e.value_u32("Flags") as u16);
    put_f32(&mut d, 0x58, e.value_f32("UnkFloat18"));
    put_f32(&mut d, 0x5C, e.value_f32("UnkFloat19"));
    put_v3(&mut d, 0x60, e.xyz("Tangent"));
    put_u32(&mut d, 0x6C, NAN_FLAG);
    b.system(d)
}

/// `WindowShatterMapRow.ReadLine` then `Write`.
fn shatter_row(s: &str) -> Vec<u8> {
    let (mut d1, mut d2) = (Vec::new(), Vec::new());
    let (mut b1, mut b2) = (false, false);
    let (mut s1, mut s2, mut e1, mut e2) = (0usize, 255usize, 0usize, 0usize);
    let bytes = s.as_bytes();
    for i in 0..bytes.len() / 2 {
        let sc = &s[i * 2..i * 2 + 2];
        if sc == "##" {
            if !b1 {
                s1 = i + 1;
            } else {
                break;
            }
        } else if sc == "--" {
            s2 = i + 1;
            b2 = true;
        } else {
            b1 = true;
            let val = u8::from_str_radix(sc, 16).unwrap_or(0);
            if b2 {
                d2.push(val);
                e2 = i;
            } else {
                d1.push(val);
                e1 = i;
                if val == 255 && i == 0 {
                    s2 = i + 1;
                    b2 = true;
                }
            }
        }
    }
    let mut out = vec![s1 as u8, e1 as u8];
    if !d1.is_empty() {
        out.extend_from_slice(&d1);
        out.push(s2 as u8);
        if s2 as u8 != 255 {
            out.push(e2 as u8);
            out.extend_from_slice(&d2);
        }
    }
    out
}

/// The end column of a parsed row, for the shatter map's width.
fn row_ends(row: &[u8]) -> (usize, usize) {
    let e1 = row[1] as usize;
    let n1 = (row[1] as i32 - row[0] as i32 + 1).max(0) as usize;
    let e2 = if row.len() > 2 + n1 + 1 && row[2 + n1] != 255 { row[3 + n1] as usize } else { 0 };
    (e1, e2)
}

fn build_vehicle_glass(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let windows: Vec<&Node<'_>> = e.all("Window").collect();
    let n = windows.len();
    let slots = n + (n & 1);
    let mut bodies: Vec<Vec<u8>> = Vec::with_capacity(n);
    for w in &windows {
        let rows: Vec<Vec<u8>> = w.child("ShatterMap").map_or_else(Vec::new, |sm| {
            sm.text.trim().split('\n').map(|l| shatter_row(l.trim())).collect()
        });
        let mut maxend = 0usize;
        let mut offs = Vec::with_capacity(rows.len());
        let mut o = 0usize;
        for r in &rows {
            offs.push(o as u16);
            o += r.len();
            let (e1, e2) = row_ends(r);
            maxend = maxend.max(e1).max(e2);
        }
        let has_map = w.child("ShatterMap").is_some();
        if has_map {
            o += rows.len() * 2;
        }
        let mut h = vec![0u8; 112];
        let proj = child_floats(w, "Projection");
        for (k, v) in proj.iter().take(16).enumerate() {
            put_f32(&mut h, k * 4, *v);
        }
        put_u32(&mut h, 0x40, 0x56475743);
        put_u16(&mut h, 0x44, w.value_u32("ItemID") as u16);
        put_u16(&mut h, 0x46, w.value_u32("UnkUshort1") as u16);
        put_u16(&mut h, 0x48, if has_map { (maxend + 1) as u16 } else { 1 });
        put_u16(&mut h, 0x4A, rows.len() as u16);
        put_u16(&mut h, 0x4C, o as u16);
        put_f32(&mut h, 0x58, w.value_f32("UnkFloat17"));
        put_f32(&mut h, 0x5C, w.value_f32("UnkFloat18"));
        put_u16(&mut h, 0x60, w.value_u32("UnkUshort4") as u16);
        put_u16(&mut h, 0x62, w.value_u32("UnkUshort5") as u16);
        put_f32(&mut h, 0x64, w.value_f32("CracksTextureTiling"));
        for off in &offs {
            h.extend_from_slice(&off.to_le_bytes());
        }
        for r in &rows {
            h.extend_from_slice(r);
        }
        bodies.push(h);
    }
    let mut out = vec![0u8; 16 + slots * 8];
    put_u32(&mut out, 0, 0x56475748);
    put_u16(&mut out, 4, 112);
    put_u16(&mut out, 6, n as u16);
    for (i, (w, body)) in windows.iter().zip(&bodies).enumerate() {
        let at = out.len();
        put_u32(&mut out, 12 + i * 8, w.value_u32("ItemID"));
        put_u32(&mut out, 12 + i * 8 + 4, at as u32);
        out.extend_from_slice(body);
        out.resize(out.len().div_ceil(16) * 16, 0);
    }
    let total = out.len() as u32;
    put_u32(&mut out, 8, total);
    b.system(out)
}

fn build_archetype(
    b: &mut Builder,
    e: &Node<'_>,
) -> Result<(BlockId, Option<(BlockId, Vec<Option<BlockId>>)>), Error> {
    let mut d = vec![0u8; 224];
    put_u32(&mut d, 0, 1080215944);
    put_u32(&mut d, 4, 1);
    put_u64(&mut d, 0x10, 2);
    put_u32(&mut d, 0x28, 1);
    put_u32(&mut d, 0x2C, 0xFFFFFFFF);
    put_u32(&mut d, 0x30, 0x00010000);
    put_f32(&mut d, 0x40, e.value_f32("Mass"));
    put_f32(&mut d, 0x44, e.value_f32("MassInv"));
    put_f32(&mut d, 0x48, e.value_f32("Unknown48"));
    put_f32(&mut d, 0x4C, e.value_f32("Unknown4C"));
    put_f32(&mut d, 0x50, e.value_f32("Unknown50"));
    put_f32(&mut d, 0x54, e.value_f32("Unknown54"));
    put_v3(&mut d, 0x60, e.xyz("InertiaTensor"));
    put_u32(&mut d, 0x6C, NAN_FLAG_C);
    put_v3(&mut d, 0x70, e.xyz("InertiaTensorInv"));
    put_u32(&mut d, 0x7C, NAN_FLAG_C);
    for at in [0x8C, 0x9C, 0xAC, 0xBC, 0xCC, 0xDC] {
        put_u32(&mut d, at, NAN_FLAG);
    }
    let id = b.system(d);
    let name = e.text_of("Name");
    let s = b.string(name);
    b.ptr(id, 0x18, s, 0);
    let bound = match e.child("Bounds") {
        Some(bn) => build_bound_parts(b, bn, true)?,
        None => None,
    };
    if let Some((r, _)) = &bound {
        b.ptr(id, 0x20, *r, 0);
    }
    Ok((id, bound))
}

fn build_articulated_body(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let mut d = vec![0u8; 176];
    put_u32(&mut d, 0, 1080211704);
    put_u32(&mut d, 4, 1);
    let ii = e.child("ItemIndices").map_or_else(Vec::new, |c| raw_u32s(&c.text));
    if ii.len() == 22 {
        for (i, v) in ii.iter().enumerate() {
            put_u32(&mut d, 0x10 + i * 4, *v);
        }
    }
    put_f32(&mut d, 0x6C, 1.0);
    let fi: Vec<u8> = e.child("ItemFlags").map_or_else(Vec::new, |c| {
        c.text.split_ascii_whitespace().map(|s| s.parse().unwrap_or(0)).collect()
    });
    if fi.len() == 22 {
        d[0x8A..0x8A + 22].copy_from_slice(&fi);
    }
    let uv = e.child("UnknownVectors").map_or_else(Vec::new, |c| raw_vec4s(&c.text));
    let joints: Vec<Option<BlockId>> = e
        .child("Joints")
        .map(|js| {
            js.all("Item")
                .map(|j| {
                    let ty = match j.attr("type").unwrap_or("").trim() {
                        "DOF1" | "0" => 0u8,
                        _ => 1u8,
                    };
                    let mut jd = vec![0u8; if ty == 0 { 176 } else { 240 }];
                    put_u32(&mut jd, 0, if ty == 0 { 1080212656 } else { 1080212544 });
                    put_u32(&mut jd, 4, 1);
                    put_f32(&mut jd, 0x10, j.value_f32("Unknown10"));
                    jd[0x15] = ty;
                    jd[0x16] = j.value_u32("FragIndex1") as u8;
                    jd[0x17] = j.value_u32("FragIndex2") as u8;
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
                        put_v4(&mut jd, 0x20 + k * 16, j.xyzw(t));
                    }
                    if ty == 1 {
                        put_v4(&mut jd, 0xC0, [1e8; 4]);
                        put_v4(&mut jd, 0xD0, [-1e8; 4]);
                    }
                    Some(b.system(jd))
                })
                .collect()
        })
        .unwrap_or_default();
    d[0x88] = uv.len() as u8;
    d[0x89] = joints.len() as u8;
    let id = b.system(d);
    if e.child("Joints").is_some() {
        let arr = ptr_array(b, &joints);
        b.ptr(id, 0x78, arr, 0);
    }
    if !uv.is_empty() {
        let v = b.system(vec4_bytes(&uv));
        b.ptr(id, 0x80, v, 0);
    }
    id
}

fn build_transforms(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let mats: Vec<Vec<f32>> = e.all("Item").map(|i| raw_floats(&i.text)).collect();
    let mut d = vec![0u8; 32 + mats.len() * 64];
    put_u32(&mut d, 0, 1080043536);
    put_u32(&mut d, 4, 1);
    put_u32(&mut d, 0x10, mats.len() as u32);
    for (i, m) in mats.iter().enumerate() {
        for (k, v) in m.iter().take(16).enumerate() {
            put_f32(&mut d, 0x20 + i * 64 + k * 4, *v);
        }
    }
    b.system(d)
}

/// A group as XML gives it; the child and child-group links are filled in later.
fn group_bytes(g: &Node<'_>) -> Vec<u8> {
    let mut d = vec![0u8; 176];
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
        put_f32(&mut d, 0x10 + i * 4, g.value_f32(t));
    }
    d[0x4D] = g.value_u32("ParentIndex") as u8;
    d[0x51] = 255;
    d[0x52] = g.value_u32("GlassWindowIndex") as u8;
    d[0x53] = g.value_u32("GlassFlags") as u8;
    put_f32(&mut d, 0x54, g.value_f32("MinDamageForce"));
    put_f32(&mut d, 0x58, g.value_f32("DamageHealth"));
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
        put_f32(&mut d, 0x5C + i * 4, g.value_f32(t));
    }
    // FragPhysNameStruct_s: the name's characters' low bytes, 40 at most.
    for (i, c) in g.text_of("Name").chars().take(40).enumerate() {
        d[0x80 + i] = (c as u32 & 0xFF) as u8;
    }
    put_f32(&mut d, 0xA8, g.value_f32("UnkFloatA8"));
    d
}

struct LodCtx<'a> {
    dds: Option<&'a Path>,
    /// The main (or cloth) drawable's skeleton and bounds.
    parent: Option<(Option<BlockId>, Option<&'a (BlockId, Vec<Option<BlockId>>)>)>,
}

fn build_lod(b: &mut Builder, e: &Node<'_>, cx: &LodCtx<'_>) -> Result<BlockId, Error> {
    let mut d = vec![0u8; 304];
    put_u32(&mut d, 0, 1080055512);
    put_u32(&mut d, 4, 1);
    put_f32(&mut d, 0x14, e.value_f32("Unknown14"));
    put_f32(&mut d, 0x18, e.value_f32("Unknown18"));
    put_f32(&mut d, 0x1C, e.value_f32("Unknown1C"));
    const V: [(&str, usize, u32); 9] = [
        ("PositionOffset", 0x30, NAN_FLAG_C),
        ("Unknown40", 0x40, NAN_FLAG_C),
        ("Unknown50", 0x50, NAN_FLAG),
        ("DampingLinearC", 0x60, NAN_FLAG),
        ("DampingLinearV", 0x70, NAN_FLAG),
        ("DampingLinearV2", 0x80, NAN_FLAG),
        ("DampingAngularC", 0x90, NAN_FLAG),
        ("DampingAngularV", 0xA0, NAN_FLAG),
        ("DampingAngularV2", 0xB0, NAN_FLAG),
    ];
    for (t, at, w) in V {
        put_v3(&mut d, at, e.xyz(t));
        put_u32(&mut d, at + 12, w);
    }
    d[0x11C] = 1;
    let id = b.system(d);

    let arch1 = e.child("Archetype").map(|a| build_archetype(b, a)).transpose()?;
    let arch2 = e.child("Archetype2").map(|a| build_archetype(b, a)).transpose()?;
    if let Some((a, bound)) = &arch1 {
        b.ptr(id, 0xD8, *a, 0);
        if let Some((r, _)) = bound {
            b.ptr(id, 0xE8, *r, 0);
        }
    }
    if let Some((a, _)) = &arch2 {
        b.ptr(id, 0xE0, *a, 0);
    }
    if let Some(ab) = e.child("ArticulatedBody") {
        let a = build_articulated_body(b, ab);
        b.ptr(id, 0x20, a, 0);
    }
    if let Some(t) = e.child("Transforms") {
        let t = build_transforms(b, t);
        b.ptr(id, 0x100, t, 0);
    }

    // Groups, then children: each child's drawables share the parent's skeleton and take the
    // archetype composite's child bound at the same index.
    let mut groups: Vec<Vec<u8>> =
        e.child("Groups").map(|g| g.all("Item").map(group_bytes).collect()).unwrap_or_default();
    let composite = |arch: &Option<(BlockId, Option<(BlockId, Vec<Option<BlockId>>)>)>| {
        arch.as_ref()
            .and_then(|(_, bd)| bd.as_ref().map(|(_, ch)| ch.clone()))
            .or_else(|| cx.parent.and_then(|(_, pb)| pb.map(|(_, ch)| ch.clone())))
            .unwrap_or_default()
    };
    let comp1 = composite(&arch1);
    let comp2 = composite(&arch2);
    let mut children: Vec<Option<BlockId>> = Vec::new();
    let mut child_groups: Vec<Option<usize>> = Vec::new();
    let mut unk_floats = Vec::new();
    let mut unk_vecs = Vec::new();
    let mut tensors = Vec::new();
    if let Some(ch) = e.child("Children") {
        for (i, c) in ch.all("Item").enumerate() {
            if c.children.is_empty() {
                children.push(None);
                child_groups.push(None);
                unk_floats.push(0.0);
                unk_vecs.push([0.0; 4]);
                tensors.push([0.0; 4]);
                continue;
            }
            let mut cd = vec![0u8; 256];
            put_u32(&mut cd, 0, 1080061712);
            put_u32(&mut cd, 4, 1);
            put_f32(&mut cd, 0x08, c.value_f32("PristineMass"));
            put_f32(&mut cd, 0x0C, c.value_f32("DamagedMass"));
            let gi = c.value_u32("GroupIndex") as u16;
            put_u16(&mut cd, 0x10, gi);
            put_u16(&mut cd, 0x12, c.value_u32("BoneTag") as u16);
            let cid = b.system(cd);
            unk_floats.push(c.value_f32("UnkFloat"));
            unk_vecs.push(c.xyzw("UnkVec"));
            tensors.push(c.xyzw("InertiaTensor"));
            if c.child("EventSet").is_some() {
                let mut es = vec![0u8; 48];
                put_u32(&mut es, 0, 1080060072);
                put_u32(&mut es, 4, 1);
                let es = b.system(es);
                b.ptr(cid, 0xB0, es, 0);
            }
            for (tag, at, comp) in [("Drawable", 0xA0, &comp1), ("Drawable2", 0xA8, &comp2)] {
                if let Some(dn) = c.child(tag) {
                    let share = cx.parent.map(|(skel, _)| Share {
                        skeleton: skel,
                        bound: comp.get(i).copied().flatten(),
                    });
                    let built = build_frag_drawable(b, dn, cx.dds, share)?;
                    b.ptr(cid, at, built.id, 0);
                }
            }
            children.push(Some(cid));
            child_groups.push(Some(gi as usize));
        }
    }

    // BuildGroupsData.
    let n = groups.len();
    let parents: Vec<u8> = groups.iter().map(|g| g[0x4D]).collect();
    let mut roots = 0u8;
    for (i, g) in groups.iter_mut().enumerate() {
        if parents[i] == 255 {
            roots = roots.wrapping_add(1);
        }
        let kids: Vec<usize> = (0..n).filter(|&k| parents[k] as usize == i).collect();
        g[0x4C] = kids.first().map_or(255, |&k| k as u8);
        g[0x50] = kids.len() as u8;
        let ch: Vec<usize> = (0..children.len()).filter(|&k| child_groups[k] == Some(i)).collect();
        g[0x4E] = ch.first().map_or(255, |&k| k as u8);
        g[0x4F] = ch.len() as u8;
    }
    let gids: Vec<Option<BlockId>> = groups.into_iter().map(|g| Some(b.system(g))).collect();
    if e.child("Groups").is_some() && n > 0 {
        let arr = ptr_array(b, &gids);
        b.ptr(id, 0xC8, arr, 0);
        let mut names = vec![0u8; n * 8 + 8];
        put_u32(&mut names, n * 8, 1095046985);
        put_u32(&mut names, n * 8 + 4, 1);
        let nb = b.system(names);
        for (i, g) in gids.iter().enumerate() {
            b.ptr(nb, i * 8, g.unwrap(), 0x80);
        }
        b.ptr(id, 0xC0, nb, 0);
    }
    if e.child("Children").is_some() {
        let arr = ptr_array(b, &children);
        b.ptr(id, 0xD0, arr, 0);
        if !children.is_empty() {
            let uf = b.system(f32_bytes(&unk_floats));
            b.ptr(id, 0x28, uf, 0);
            let it = b.system(vec4_bytes(&tensors));
            b.ptr(id, 0xF0, it, 0);
            let uv = b.system(vec4_bytes(&unk_vecs));
            b.ptr(id, 0xF8, uv, 0);
        }
    }
    for (tag, at, cat) in [("UnknownData1", 0x108, 0x118), ("UnknownData2", 0x110, 0x119)] {
        let data: Vec<u8> = e.child(tag).map_or_else(Vec::new, |c| {
            c.text.split_ascii_whitespace().map(|s| s.parse().unwrap_or(0)).collect()
        });
        if !data.is_empty() {
            let len = data.len();
            let blk = b.system(data);
            b.ptr(id, at, blk, 0);
            b.data_mut(id)[cat] = len as u8;
        }
    }
    let dd = b.data_mut(id);
    dd[0x11A] = n as u8;
    dd[0x11B] = roots;
    dd[0x11D] = children.len() as u8;
    dd[0x11E] = children.len() as u8;
    Ok(id)
}

/// A `FragType` block from its XML element; the block is the first added (the file's root).
pub fn build_fragment(b: &mut Builder, e: &Node<'_>, dds: Option<&Path>) -> Result<BlockId, Error> {
    let mut d = vec![0u8; 0x130];
    put_u32(&mut d, 0, FRAGMENT_VFT);
    put_u32(&mut d, 4, 1);
    put_v3(&mut d, 0x20, e.xyz("BoundingSphereCenter"));
    put_f32(&mut d, 0x2C, e.value_f32("BoundingSphereRadius"));
    put_u32(&mut d, 0xB0, e.value_i32("UnknownB0") as u32);
    put_u32(&mut d, 0xB8, e.value_i32("UnknownB8") as u32);
    put_u32(&mut d, 0xBC, e.value_i32("UnknownBC") as u32);
    put_u32(&mut d, 0xC0, e.value_i32("UnknownC0") as u32);
    put_u32(&mut d, 0xC4, e.value_i32("UnknownC4") as u32);
    put_u32(&mut d, 0xC8, u32::MAX);
    put_f32(&mut d, 0xCC, e.value_f32("UnknownCC"));
    put_f32(&mut d, 0xD0, e.value_f32("GravityFactor"));
    put_f32(&mut d, 0xD4, e.value_f32("BuoyancyFactor"));
    put_u32(&mut d, 0x4C, u32::MAX);
    let id = b.system(d);
    let name = e.text_of("Name");
    if !name.is_empty() {
        let s = b.string(name);
        b.ptr(id, 0x58, s, 0);
    }

    let mut main = match e.child("Drawable") {
        Some(dn) => Some(build_frag_drawable(b, dn, dds, None)?),
        None => None,
    };
    let mut cloth_drawable: Option<Built> = None;
    let mut cloths: Vec<Option<BlockId>> = Vec::new();
    if let Some(cn) = e.child("Cloths") {
        for item in cn.all("Item") {
            let (cid, drawable) = cloth::build_environment_cloth(b, item, |b, dn| {
                build_frag_drawable(b, dn, dds, None).map(|bt| (bt.id, bt))
            })?;
            cloths.push(Some(cid));
            if let Some(bt) = drawable {
                if main.is_none() {
                    main = Some(bt);
                } else {
                    cloth_drawable = Some(bt);
                }
            }
        }
    }
    if let Some(m) = &main {
        b.ptr(id, 0x30, m.id, 0);
    }
    if let Some(c) = &cloth_drawable {
        b.ptr(id, 0xF8, c.id, 0);
    }
    if !cloths.is_empty() {
        let arr = ptr_array(b, &cloths);
        b.ptr(id, 0x60, arr, 0);
        let dd = b.data_mut(id);
        put_u16(dd, 0x68, cloths.len() as u16);
        put_u16(dd, 0x6A, cloths.len() as u16);
    }

    if let Some(da) = e.child("DrawableArray") {
        let mut items = Vec::new();
        let mut names = Vec::new();
        for it in da.all("Item") {
            let bt = build_frag_drawable(b, it, dds, None)?;
            items.push(Some(bt.id));
            let nm = it.text_of("Name");
            names.push(if nm.is_empty() { None } else { Some(b.string(nm)) });
        }
        let arr = ptr_array(b, &items);
        let narr = ptr_array(b, &names);
        b.ptr(id, 0x38, arr, 0);
        b.ptr(id, 0x40, narr, 0);
        let dd = b.data_mut(id);
        put_u32(dd, 0x48, items.len() as u32);
        put_u32(dd, 0x4C, if items.is_empty() { u32::MAX } else { 0 });
    }
    if let Some(bt) = e.child("BoneTransforms") {
        let t = build_bone_transforms(b, bt);
        b.ptr(id, 0xA8, t, 0);
    }
    if let Some(p) = e.child("Physics") {
        let parent =
            main.as_ref().or(cloth_drawable.as_ref()).map(|m| (m.skeleton, m.bound.as_ref()));
        let cx = LodCtx { dds, parent };
        let mut g = vec![0u8; 48];
        put_u32(&mut g, 0, 1080055472);
        put_u32(&mut g, 4, 1);
        let gid = b.system(g);
        for (i, tag) in ["LOD1", "LOD2", "LOD3"].iter().enumerate() {
            if let Some(l) = p.child(tag) {
                let lid = build_lod(b, l, &cx)?;
                b.ptr(gid, 0x10 + i * 8, lid, 0);
            }
        }
        b.ptr(id, 0xF0, gid, 0);
    }
    if let Some(v) = e.child("VehicleGlassWindows") {
        let v = build_vehicle_glass(b, v);
        b.ptr(id, 0x120, v, 0);
    }
    if let Some(gw) = e.child("GlassWindows") {
        let ws: Vec<Option<BlockId>> =
            gw.all("Item").map(|w| Some(build_glass_window(b, w))).collect();
        if !ws.is_empty() {
            let arr = ptr_array(b, &ws);
            b.ptr(id, 0xE0, arr, 0);
            b.data_mut(id)[0xD9] = ws.len() as u8;
        }
    }
    let lights: Vec<&Node<'_>> =
        e.child("Lights").map(|l| l.all("Item").collect()).unwrap_or_default();
    if !lights.is_empty() {
        let mut ld = vec![0u8; lights.len() * 168];
        for (i, l) in lights.iter().enumerate() {
            build_light(&mut ld[i * 168..(i + 1) * 168], l);
        }
        let lb = b.system(ld);
        b.ptr(id, 0x110, lb, 0);
        let dd = b.data_mut(id);
        put_u16(dd, 0x118, lights.len() as u16);
        put_u16(dd, 0x11A, lights.len() as u16);
    }
    Ok(id)
}

/// A `.yft` from CodeWalker's XML, embedded textures read from `dds`.
pub fn xml_to_yft(xml: &str, dds: Option<&Path>) -> Result<Vec<u8>, Error> {
    let doc = crate::dom::parse(xml)?;
    let mut b = Builder::new();
    build_fragment(&mut b, &doc, dds)?;
    Ok(b.build(YFT_VERSION, true)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use athanor_texture::Tex;

    fn dds_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("athanor_xml_{tag}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rgba: Vec<u8> =
            (0..8 * 8).flat_map(|i| [i as u8 * 4, 128, 255 - i as u8, 255]).collect();
        let t = Tex::from_rgba(
            "test_diff",
            8,
            8,
            &rgba,
            athanor_formats::texture::Format::Dxt1,
            true,
            athanor_texture::codec::Quality::Fast,
        )
        .unwrap();
        std::fs::write(dir.join("test_diff.dds"), athanor_texture::image::to_dds(&t)).unwrap();
        dir
    }

    fn tokens(s: &str) -> Vec<Vec<String>> {
        s.lines()
            .map(|l| l.split_whitespace().map(str::to_string).collect::<Vec<_>>())
            .filter(|t| !t.is_empty())
            .collect()
    }

    #[test]
    fn yft_round_trip() {
        let xml = include_str!("../tests/fragment.xml").replace('\n', "\r\n");
        let dir = dds_dir("yft");
        let yft = xml_to_yft(&xml, Some(&dir)).unwrap();
        let out = dir.join("out");
        let back = crate::fragment::yft_to_xml(&yft, Some(&out)).unwrap();
        let (a, b) = (tokens(&xml), tokens(&back));
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            assert_eq!(x, y, "line {}", i + 1);
        }
        assert_eq!(a.len(), b.len(), "\n{back}");
        // A second pass changes nothing.
        let again = xml_to_yft(&back, Some(&out)).unwrap();
        assert_eq!(crate::fragment::yft_to_xml(&again, Some(&out)).unwrap(), back);
        let res = athanor_formats::Resource::from_file(&yft).unwrap();
        let f = athanor_formats::fragment::Fragment::from_yft(&res);
        assert_eq!(f.name(), "test_frag");
        let lod = f.physics_lod(0).unwrap();
        assert_eq!(lod.child_count(), 2);
        assert_eq!(lod.group_name(1), "door_dside_f");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
