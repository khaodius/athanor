//! Drawables from CodeWalker's XML (`Drawable.ReadXml` and the blocks under it), built into
//! resources with [`Builder`] the way CodeWalker writes them: shader groups with their embedded
//! textures and parameter blocks, skeletons with bone tags, indices and transforms rebuilt,
//! joints, the models block (lists, models and geometries in one block), vertex and index
//! buffers in graphics memory, bounds and lights.

use std::path::Path;

use athanor_crypto::hash::joaat_lower;
use athanor_formats::builder::{BlockId, Builder};
use athanor_texture::Tex;

use crate::Error;
use crate::dom::{Node, parse_f32, parse_u32};
use crate::drawable::{BONE_FLAGS, DECL_TYPES, SEMANTICS, component_size};
use crate::names::hash_of;
use crate::ybn::parse_flags;
use crate::{ybn, ytd};

pub const DRAWABLE_VFT: u32 = 1079456120;
pub const YDR_VERSION: u32 = 165;
pub const YDD_VERSION: u32 = 165;

#[inline]
pub(crate) fn put<const N: usize>(d: &mut [u8], at: usize, b: [u8; N]) {
    d[at..at + N].copy_from_slice(&b);
}
#[inline]
pub(crate) fn put_u16(d: &mut [u8], at: usize, v: u16) {
    put(d, at, v.to_le_bytes());
}
#[inline]
pub(crate) fn put_u32(d: &mut [u8], at: usize, v: u32) {
    put(d, at, v.to_le_bytes());
}
#[inline]
pub(crate) fn put_u64(d: &mut [u8], at: usize, v: u64) {
    put(d, at, v.to_le_bytes());
}
#[inline]
pub(crate) fn put_f32(d: &mut [u8], at: usize, v: f32) {
    put(d, at, v.to_le_bytes());
}
pub(crate) fn put_v3(d: &mut [u8], at: usize, v: [f32; 3]) {
    for (k, x) in v.iter().enumerate() {
        put_f32(d, at + k * 4, *x);
    }
}
pub(crate) fn put_v4(d: &mut [u8], at: usize, v: [f32; 4]) {
    for (k, x) in v.iter().enumerate() {
        put_f32(d, at + k * 4, *x);
    }
}
#[inline]
fn pad16(o: usize) -> usize {
    (16 - o % 16) % 16
}

/// A float as a half, by SharpDX's table method (truncating), as CodeWalker stores them.
pub fn f32_to_half(v: f32) -> u16 {
    let f = v.to_bits();
    let sign = ((f >> 16) & 0x8000) as u16;
    let e = ((f >> 23) & 0xFF) as i32 - 127;
    let m = f & 0x007F_FFFF;
    let (base, shift): (u32, u32) = if e < -24 {
        (0, 24)
    } else if e < -14 {
        (0x0400 >> (-e - 14), (-e - 1) as u32)
    } else if e <= 15 {
        (((e + 15) as u32) << 10, 13)
    } else if e < 128 {
        (0x7C00, 24)
    } else {
        (0x7C00, 13)
    };
    sign | (base + (m >> shift)) as u16
}

// ---------------------------------------------------------------------------------------------
// Shader groups.

struct Param {
    hash: u32,
    kind: u8,
    tex: Option<String>,
    vecs: Vec<[f32; 4]>,
}

fn read_params(p: &Node<'_>) -> Vec<Param> {
    p.all("Item")
        .map(|pn| {
            let name = pn.attr("name").unwrap_or("").to_ascii_lowercase();
            let hash = if !name.is_empty() && name.bytes().all(|c| c.is_ascii_digit()) {
                parse_u32(&name)
            } else {
                hash_of(&name)
            };
            let f = |n: &Node<'_>| {
                [n.attr("x"), n.attr("y"), n.attr("z"), n.attr("w")]
                    .map(|v| v.map_or(0., parse_f32))
            };
            match pn.attr("type").unwrap_or("") {
                "Texture" => Param {
                    hash,
                    kind: 0,
                    tex: pn.child("Name").map(|n| n.text.trim().to_string()),
                    vecs: Vec::new(),
                },
                "Vector" => Param { hash, kind: 1, tex: None, vecs: vec![f(pn)] },
                _ => {
                    let vecs: Vec<[f32; 4]> = pn.all("Value").map(f).collect();
                    Param { hash, kind: vecs.len().min(255) as u8, tex: None, vecs }
                }
            }
        })
        .collect()
}

/// A texture referenced by name only, as CodeWalker writes one for a texture kept in a `.ytd`.
fn texture_ref(b: &mut Builder, name: &str) -> BlockId {
    let mut h = vec![0u8; 0x50];
    put_u32(&mut h, 4, 1);
    put_u16(&mut h, 0x30, 1);
    put_u16(&mut h, 0x32, 2);
    let t = b.system(h);
    let s = b.string(name);
    b.ptr(t, 0x28, s, 0);
    t
}

fn build_shader(b: &mut Builder, s: &Node<'_>, embedded: &[(u32, BlockId)]) -> BlockId {
    let mut fx = vec![0u8; 0x30];
    let bucket = s.value_u32("RenderBucket") as u8;
    put_u32(&mut fx, 0x08, hash_of(s.text_of("Name")));
    put_u32(&mut fx, 0x18, hash_of(s.text_of("FileName")));
    fx[0x11] = bucket;
    put_u16(&mut fx, 0x12, 32768);
    put_u32(&mut fx, 0x20, (1u32 << (bucket as u32 & 31)) | 0xFF00);
    let params = s.child("Parameters").map(read_params);
    let id = b.system(fx);
    let Some(params) = params else { return id };
    let n = params.len();
    let data: usize = params.iter().map(|p| 16 * p.kind as usize).sum();
    let base = 32 + n * 16 + data + n * 4;
    let psiz = base + pad16(base);
    let mut block = vec![0u8; base + psiz * 4];
    // CodeWalker's numbering of the second byte: textures by position, data backwards from 160.
    let mut unk1 = vec![0u8; n];
    for (i, p) in params.iter().enumerate() {
        if p.kind == 0 {
            unk1[i] = (i + 2) as u8;
        }
    }
    let mut off = 160usize;
    for i in (0..n).rev() {
        if params[i].kind != 0 {
            unk1[i] = off as u8;
            off += params[i].kind as usize;
        }
    }
    let mut at = n * 16;
    let mut textures = 0u8;
    for (i, p) in params.iter().enumerate() {
        block[i * 16] = p.kind;
        block[i * 16 + 1] = unk1[i];
        if p.kind == 0 {
            textures += 1;
        } else {
            for (k, v) in p.vecs.iter().enumerate() {
                put_v4(&mut block, at + k * 16, *v);
            }
            at += 16 * p.kind as usize;
        }
    }
    for (i, p) in params.iter().enumerate() {
        put_u32(&mut block, at + i * 4, p.hash);
    }
    let pb = b.system(block);
    // Pointers: textures to the embedded one of that name or a reference; data into the block.
    let mut at = n * 16;
    for (i, p) in params.iter().enumerate() {
        if p.kind == 0 {
            if let Some(name) = &p.tex {
                let h = joaat_lower(name.as_bytes());
                let t = embedded
                    .iter()
                    .find(|e| e.0 == h)
                    .map(|e| e.1)
                    .unwrap_or_else(|| texture_ref(b, name));
                b.ptr(pb, i * 16 + 8, t, 0);
            }
        } else {
            b.ptr(pb, i * 16 + 8, pb, at as u64);
            at += 16 * p.kind as usize;
        }
    }
    let size = n * 16 + data;
    let d = b.data_mut(id);
    d[0x10] = n as u8;
    put_u16(d, 0x14, size as u16);
    put_u16(d, 0x16, psiz as u16);
    d[0x27] = textures;
    b.ptr(id, 0x00, pb, 0);
    id
}

fn build_shader_group(b: &mut Builder, e: &Node<'_>, dds: Option<&Path>) -> Result<BlockId, Error> {
    let mut sg = vec![0u8; 0x40];
    put_u32(&mut sg, 0, 1080113136);
    put_u32(&mut sg, 4, 1);
    put_u32(&mut sg, 0x30, 4);
    let id = b.system(sg);
    let mut embedded: Vec<(u32, BlockId)> = Vec::new();
    if let Some(td) = e.child("TextureDictionary") {
        let list: Vec<Tex> = ytd::read_dict(td, dds)?;
        let mut d = vec![0u8; 0x40];
        put_u32(&mut d, 4, 1);
        put_u32(&mut d, 0x18, 1);
        let dict = b.system(d);
        embedded = athanor_texture::ytd::add_dictionary(b, dict, 0x20, &list)?;
        b.ptr(id, 0x08, dict, 0);
    }
    let shaders: Vec<BlockId> = e
        .child("Shaders")
        .map(|s| s.all("Item").map(|i| build_shader(b, i, &embedded)).collect())
        .unwrap_or_default();
    if !shaders.is_empty() {
        let arr = b.system(vec![0u8; shaders.len() * 8]);
        for (i, s) in shaders.iter().enumerate() {
            b.ptr(arr, i * 8, *s, 0);
        }
        b.ptr(id, 0x10, arr, 0);
        let d = b.data_mut(id);
        put_u16(d, 0x18, shaders.len() as u16);
        put_u16(d, 0x1A, shaders.len() as u16);
    }
    Ok(id)
}

// ---------------------------------------------------------------------------------------------
// Skeletons and joints.

struct Bone {
    name: String,
    tag: u16,
    index: i16,
    parent: i16,
    sibling: i16,
    flags: u16,
    t: [f32; 3],
    r: [f32; 4],
    s: [f32; 3],
    unk: [f32; 4],
}

fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (lx, ly, lz, lw) = (a[0], a[1], a[2], a[3]);
    let (rx, ry, rz, rw) = (b[0], b[1], b[2], b[3]);
    [
        lx * rw + rx * lw + (ly * rz - lz * ry),
        ly * rw + ry * lw + (lz * rx - lx * rz),
        lz * rw + rz * lw + (lx * ry - ly * rx),
        lw * rw - (lx * rx + ly * ry + lz * rz),
    ]
}

fn qrot(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let m = qmat(q);
    [
        v[0] * m[0] + v[1] * m[4] + v[2] * m[8],
        v[0] * m[1] + v[1] * m[5] + v[2] * m[9],
        v[0] * m[2] + v[1] * m[6] + v[2] * m[10],
    ]
}

/// SharpDX's `Matrix.RotationQuaternion`: row-major, row vectors.
fn qmat(q: [f32; 4]) -> [f32; 16] {
    let [x, y, z, w] = q;
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, zw, zx, yw, yz, xw) = (x * y, z * w, z * x, y * w, y * z, x * w);
    [
        1. - 2. * (yy + zz),
        2. * (xy + zw),
        2. * (zx - yw),
        0.,
        2. * (xy - zw),
        1. - 2. * (zz + xx),
        2. * (yz + xw),
        0.,
        2. * (zx + yw),
        2. * (yz - xw),
        1. - 2. * (yy + xx),
        0.,
        0.,
        0.,
        0.,
        1.,
    ]
}

fn affine(q: [f32; 4], t: [f32; 3]) -> [f32; 16] {
    let mut m = qmat(q);
    m[12] = t[0];
    m[13] = t[1];
    m[14] = t[2];
    m
}

const BUCKETS: [u32; 17] = [
    11, 29, 59, 107, 191, 331, 563, 953, 1609, 2729, 4621, 7841, 13297, 22571, 38351, 65167, 65521,
];
const BUCKET_LIMITS: [usize; 16] =
    [11, 29, 59, 107, 191, 331, 563, 953, 1609, 2729, 4621, 7841, 13297, 22571, 38351, 65167];

fn num_buckets(n: usize) -> u32 {
    BUCKET_LIMITS.iter().position(|&l| n < l).map_or(BUCKETS[16], |i| BUCKETS[i])
}

fn build_skeleton(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let bones: Vec<Bone> = e
        .child("Bones")
        .map(|bs| {
            bs.all("Item")
                .map(|i| Bone {
                    name: i.text_of("Name").to_string(),
                    tag: i.value_u32("Tag") as u16,
                    index: i.value_i32("Index") as i16,
                    parent: i.value_i32("ParentIndex") as i16,
                    sibling: i.value_i32("SiblingIndex") as i16,
                    flags: parse_flags(i.text_of("Flags"), &BONE_FLAGS) as u16,
                    t: i.xyz("Translation"),
                    r: i.xyzw("Rotation"),
                    s: i.xyz("Scale"),
                    unk: i.xyzw("TransformUnk"),
                })
                .collect()
        })
        .unwrap_or_default();
    let n = bones.len();
    let mut sk = vec![0u8; 0x70];
    put_u32(&mut sk, 0, 1080114336);
    put_u32(&mut sk, 4, 1);
    put_u32(&mut sk, 0x1C, e.value_u32("Unknown1C"));
    put_u32(&mut sk, 0x50, e.value_u32("Unknown50"));
    put_u32(&mut sk, 0x54, e.value_u32("Unknown54"));
    put_u32(&mut sk, 0x58, e.value_u32("Unknown58"));
    put_u16(&mut sk, 0x5C, 1);
    let id = b.system(sk);
    if n == 0 {
        return id;
    }
    // Bones: a 16-byte count header, then 80 bytes each.
    let mut bb = vec![0u8; 16 + n * 80];
    put_u32(&mut bb, 0, n as u32);
    for (i, bn) in bones.iter().enumerate() {
        let o = 16 + i * 80;
        put_v4(&mut bb, o, bn.r);
        put_v3(&mut bb, o + 0x10, bn.t);
        put_v3(&mut bb, o + 0x20, bn.s);
        put_f32(&mut bb, o + 0x2C, 1.);
        put(&mut bb, o + 0x30, bn.sibling.to_le_bytes());
        put(&mut bb, o + 0x32, bn.parent.to_le_bytes());
        put_u16(&mut bb, o + 0x40, bn.flags);
        put(&mut bb, o + 0x42, bn.index.to_le_bytes());
        put_u16(&mut bb, o + 0x44, bn.tag);
        put(&mut bb, o + 0x46, bn.index.to_le_bytes());
    }
    let bones_id = b.system(bb);
    for (i, bn) in bones.iter().enumerate() {
        let s = b.string(&bn.name);
        b.ptr(bones_id, 16 + i * 80 + 0x38, s, 0);
    }
    b.ptr(id, 0x20, bones_id, 16);

    // Parent and child indices.
    let parents: Vec<i16> = bones.iter().map(|b| b.parent).collect();
    let children_of =
        |idx: i16| -> Vec<usize> { (0..n).filter(|&k| bones[k].parent == idx).collect() };
    let all_children = |list: &[usize]| -> Vec<usize> {
        list.iter().flat_map(|&k| children_of(bones[k].index)).collect()
    };
    let roots: Vec<usize> = (0..n).filter(|&k| bones[k].parent < 0).collect();
    let mut childs: Vec<i16> = Vec::new();
    let mut layer = all_children(&roots);
    let mut guard = 0usize;
    while !layer.is_empty() && guard < 1 << 20 {
        guard += 1;
        let take = layer.len().min(4);
        let ins: Vec<usize> = layer.drain(..take).collect();
        let ext = all_children(&ins);
        layer.splice(0..0, ext);
        for &k in &ins {
            childs.push(bones[k].index);
            childs.push(bones[k].parent);
        }
        let last = *ins.last().unwrap();
        let npad = 8 - childs.len() % 8;
        if npad < 8 {
            for _ in (0..npad).step_by(2) {
                childs.push(bones[last].index);
                childs.push(bones[last].parent);
            }
        }
    }
    let pi = b.system(parents.iter().flat_map(|v| v.to_le_bytes()).collect());
    b.ptr(id, 0x40, pi, 0);
    if !childs.is_empty() {
        let ci = b.system(childs.iter().flat_map(|v| v.to_le_bytes()).collect());
        b.ptr(id, 0x48, ci, 0);
    }

    // Transforms: local with the odd fourth column, and inverse global binds.
    let mut tr = Vec::with_capacity(n * 64);
    let mut inv = Vec::with_capacity(n * 64);
    for bn in &bones {
        let mut m = affine(bn.r, bn.t);
        m[0] *= bn.s[0];
        m[5] *= bn.s[1];
        m[10] *= bn.s[2];
        m[3] = bn.unk[0];
        m[7] = bn.unk[1];
        m[11] = bn.unk[2];
        m[15] = bn.unk[3];
        let (mut pos, mut ori) = (bn.t, bn.r);
        let mut p = bn.parent;
        let mut depth = 0;
        while p >= 0 && (p as usize) < n && depth < 256 {
            let pb = &bones[p as usize];
            let r = qrot(pb.r, pos);
            pos = [r[0] + pb.t[0], r[1] + pb.t[1], r[2] + pb.t[2]];
            ori = qmul(pb.r, ori);
            p = pb.parent;
            depth += 1;
        }
        let mut mi = athanor_formats::ybn::inverse(&affine(ori, pos));
        mi[3] = 0.;
        mi[7] = 0.;
        mi[11] = 0.;
        mi[15] = 0.;
        tr.extend(m.iter().flat_map(|x| x.to_le_bytes()));
        inv.extend(mi.iter().flat_map(|x| x.to_le_bytes()));
    }
    let inv_id = b.system(inv);
    let tr_id = b.system(tr);
    b.ptr(id, 0x28, inv_id, 0);
    b.ptr(id, 0x30, tr_id, 0);

    // Bone tags: hash buckets of (tag, index) chained by next pointers.
    if n >= 2 {
        let nb = num_buckets(n) as usize;
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); nb];
        for (i, bn) in bones.iter().enumerate() {
            buckets[bn.tag as usize % nb].push(i);
        }
        let arr = b.system(vec![0u8; nb * 8]);
        for (k, list) in buckets.iter().enumerate() {
            let mut prev: Option<BlockId> = None;
            for &i in list.iter().rev() {
                let mut t = vec![0u8; 16];
                put_u32(&mut t, 0, bones[i].tag as u32);
                put_u32(&mut t, 4, i as u32);
                let tid = b.system(t);
                match prev {
                    None => b.ptr(arr, k * 8, tid, 0),
                    Some(p) => b.ptr(p, 8, tid, 0),
                }
                prev = Some(tid);
            }
        }
        b.ptr(id, 0x10, arr, 0);
        let d = b.data_mut(id);
        put_u16(d, 0x18, nb as u16);
        put_u16(d, 0x1A, n.min(nb) as u16);
    }
    let d = b.data_mut(id);
    put_u16(d, 0x5E, n as u16);
    put_u16(d, 0x60, childs.len() as u16);
    id
}

fn build_joints(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let mut j = vec![0u8; 0x40];
    put_u32(&mut j, 0, 1080130656);
    put_u32(&mut j, 4, 1);
    put_u16(&mut j, 0x36, 1);
    let id = b.system(j);
    let pi = std::f32::consts::PI;
    if let Some(r) = e.child("RotationLimits") {
        let items: Vec<&Node<'_>> = r.all("Item").collect();
        if !items.is_empty() {
            let mut d = vec![0u8; items.len() * 0xC0];
            for (i, it) in items.iter().enumerate() {
                let o = i * 0xC0;
                put_u16(&mut d, o + 8, it.value_u32("BoneId") as u16);
                put_u16(&mut d, o + 0xA, it.value_u32("UnknownA") as u16);
                put_u32(&mut d, o + 0xC, 1);
                put_u32(&mut d, o + 0x10, 3);
                put_f32(&mut d, o + 0x2C, 1.);
                put_f32(&mut d, o + 0x40, 1.);
                put_f32(&mut d, o + 0x50, -pi);
                put_f32(&mut d, o + 0x54, pi);
                put_f32(&mut d, o + 0x58, 1.);
                put_v3(&mut d, o + 0x5C, it.xyz("Min"));
                put_v3(&mut d, o + 0x68, it.xyz("Max"));
                for (k, s) in
                    [1., -1., 1., 1., -1., 1., 1., -1., 1., 1., -1., 1., 1., -1., 1., 1., -1., 1.]
                        .iter()
                        .enumerate()
                {
                    put_f32(&mut d, o + 0x74 + k * 4, s * pi);
                }
                put_u32(&mut d, o + 0xBC, 0x100);
            }
            let rb = b.system(d);
            b.ptr(id, 0x10, rb, 0);
            put_u16(b.data_mut(id), 0x30, items.len() as u16);
        }
    }
    if let Some(t) = e.child("TranslationLimits") {
        let items: Vec<&Node<'_>> = t.all("Item").collect();
        if !items.is_empty() {
            let mut d = vec![0u8; items.len() * 0x40];
            for (i, it) in items.iter().enumerate() {
                let o = i * 0x40;
                put_u32(&mut d, o + 8, it.value_u32("BoneId") & 0xFFFF);
                put_v3(&mut d, o + 0x20, it.xyz("Min"));
                put_v3(&mut d, o + 0x30, it.xyz("Max"));
            }
            let tb = b.system(d);
            b.ptr(id, 0x18, tb, 0);
            put_u16(b.data_mut(id), 0x32, items.len() as u16);
        }
    }
    id
}

// ---------------------------------------------------------------------------------------------
// Models and geometries.

struct Geom {
    shader: u16,
    min: [f32; 4],
    max: [f32; 4],
    bone_ids: Option<Vec<u16>>,
    vb: Option<BlockId>,
    ib: Option<BlockId>,
    data: Option<BlockId>,
    verts: usize,
    stride: usize,
    indices: usize,
}

fn geom_len(g: &Geom) -> usize {
    152 + g.bone_ids.as_ref().map_or(0, |ids| if ids.len() > 4 { 8 } else { 0 } + ids.len() * 2)
}

/// One vertex buffer: its declaration, data in graphics memory, and the block.
/// A 16-byte `VertexDeclaration` from a `Layout` element: semantic flags, stride, count and
/// component types, as `ReadXml` then `UpdateCountAndStride` leave it.
pub(crate) fn layout_decl(l: &Node<'_>) -> [u8; 16] {
    let ty = l.attr("type").unwrap_or("GTAV1").trim();
    let types = DECL_TYPES
        .iter()
        .find(|d| d.0 == ty)
        .map_or_else(|| ty.parse().unwrap_or(DECL_TYPES[0].1), |d| d.1);
    let mut flags = 0u32;
    for c in &l.children {
        if let Some(k) = SEMANTICS.iter().position(|s| *s == c.name) {
            flags |= 1 << k;
        }
    }
    let comps: Vec<u8> =
        (0..16).filter(|k| flags >> k & 1 == 1).map(|k| ((types >> (k * 4)) & 0xF) as u8).collect();
    let stride: usize = comps.iter().map(|&c| component_size(c).0).sum();
    let mut d = [0u8; 16];
    put_u32(&mut d, 0, flags);
    put_u16(&mut d, 4, stride as u16);
    d[7] = comps.len() as u8;
    put_u64(&mut d, 8, types);
    d
}

fn build_vertex_buffer(b: &mut Builder, e: &Node<'_>) -> (BlockId, Option<BlockId>, usize, usize) {
    let mut flags = 0u32;
    let mut types = 0u64;
    if let Some(l) = e.child("Layout") {
        let ty = l.attr("type").unwrap_or("GTAV1").trim();
        types = DECL_TYPES
            .iter()
            .find(|d| d.0 == ty)
            .map_or_else(|| ty.parse().unwrap_or(DECL_TYPES[0].1), |d| d.1);
        for c in &l.children {
            if let Some(k) = SEMANTICS.iter().position(|s| *s == c.name) {
                flags |= 1 << k;
            }
        }
    }
    let comps: Vec<u8> =
        (0..16).filter(|k| flags >> k & 1 == 1).map(|k| ((types >> (k * 4)) & 0xF) as u8).collect();
    let stride: usize = comps.iter().map(|&c| component_size(c).0).sum();
    let parse = |text: &str| -> (Vec<u8>, usize) {
        let rows: Vec<&str> = text.trim().split('\n').filter(|r| !r.trim().is_empty()).collect();
        let mut out = vec![0u8; rows.len() * stride];
        for (v, row) in rows.iter().enumerate() {
            let vals: Vec<&str> = row.split([' ', '\t', '\r']).filter(|s| !s.is_empty()).collect();
            let mut si = 0;
            let mut o = v * stride;
            for &ct in &comps {
                let (size, cc) = component_size(ct);
                if si + cc > vals.len() {
                    break;
                }
                let f = |i: usize| parse_f32(vals[si + i]);
                let by = |i: usize| vals[si + i].trim().parse::<u8>().unwrap_or(0);
                let d = &mut out[o..o + size];
                match ct {
                    2 | 5 | 6 | 7 => {
                        for i in 0..cc {
                            d[i * 4..i * 4 + 4].copy_from_slice(&f(i).to_le_bytes());
                        }
                    }
                    1 | 3 => {
                        for i in 0..cc {
                            d[i * 2..i * 2 + 2].copy_from_slice(&f32_to_half(f(i)).to_le_bytes());
                        }
                    }
                    8 | 9 => {
                        for i in 0..4 {
                            d[i] = by(i);
                        }
                    }
                    10 => {
                        for i in 0..4 {
                            d[i] = (f(i) * 127.).clamp(-127., 127.) as i32 as u8;
                        }
                    }
                    _ => {}
                }
                si += cc;
                o += size;
            }
        }
        (out, rows.len())
    };
    let mut vb = vec![0u8; 0x80];
    put_u32(&mut vb, 0, 1080153080);
    put_u32(&mut vb, 4, 1);
    put_u16(&mut vb, 8, stride as u16);
    put_u16(&mut vb, 0xA, e.value_u32("Flags") as u16);
    let id = b.system(vb);
    let mut decl = vec![0u8; 16];
    put_u32(&mut decl, 0, flags);
    put_u16(&mut decl, 4, stride as u16);
    decl[7] = comps.len() as u8;
    put_u64(&mut decl, 8, types);
    let di = b.system(decl);
    b.ptr(id, 0x30, di, 0);
    let mut data = None;
    let mut count = 0;
    if let Some(d) = e.child("Data") {
        let (bytes, n) = parse(&d.text);
        count = n;
        let g = b.graphics(bytes);
        b.ptr(id, 0x10, g, 0);
        data = Some(g);
    }
    match (e.child("Data2"), data) {
        (Some(d2), _) => {
            let (bytes, _) = parse(&d2.text);
            let g = b.graphics(bytes);
            b.ptr(id, 0x20, g, 0);
        }
        (None, Some(g)) => b.ptr(id, 0x20, g, 0),
        _ => {}
    }
    put_u32(b.data_mut(id), 0x18, count as u32);
    (id, data, count, stride)
}

fn build_index_buffer(b: &mut Builder, e: &Node<'_>) -> (BlockId, usize) {
    let mut ib = vec![0u8; 0x60];
    put_u32(&mut ib, 0, 1080152408);
    put_u32(&mut ib, 4, 1);
    let id = b.system(ib);
    let mut count = 0;
    if e.child("Data").is_some() {
        let text = e.text_of("Data");
        let idx: Vec<u8> = text
            .split_ascii_whitespace()
            .flat_map(|s| s.parse::<u16>().unwrap_or(0).to_le_bytes())
            .collect();
        count = idx.len() / 2;
        if count > 0 {
            let g = b.graphics(idx);
            b.ptr(id, 0x10, g, 0);
        }
    }
    put_u32(b.data_mut(id), 8, count as u32);
    (id, count)
}

fn read_geometry(b: &mut Builder, g: &Node<'_>) -> Geom {
    let bone_ids = g.child("BoneIDs").and_then(|n| {
        let ids: Vec<u16> =
            n.text.split(',').filter_map(|s| s.trim().parse::<u16>().ok()).collect();
        (!ids.is_empty()).then_some(ids)
    });
    let (vb, data, verts, stride) = match g.child("VertexBuffer") {
        Some(v) => {
            let (id, d, n, s) = build_vertex_buffer(b, v);
            (Some(id), d, n, s)
        }
        None => (None, None, 0, 0),
    };
    let (ib, indices) = match g.child("IndexBuffer") {
        Some(i) => {
            let (id, n) = build_index_buffer(b, i);
            (Some(id), n)
        }
        None => (None, 0),
    };
    Geom {
        shader: g.value_u32("ShaderIndex") as u16,
        min: g.xyzw("BoundingBoxMin"),
        max: g.xyzw("BoundingBoxMax"),
        bone_ids,
        vb,
        ib,
        data,
        verts,
        stride,
        indices,
    }
}

struct Model {
    bind: u32,
    mask: u16,
    geoms: Vec<Geom>,
}

fn read_model(b: &mut Builder, m: &Node<'_>) -> Model {
    let bind = (m.value_u32("Unknown1") & 0xFF)
        | ((m.value_u32("HasSkin") & 0xFF) << 8)
        | ((m.value_u32("BoneIndex") & 0xFF) << 24);
    let mask =
        (m.value_u32("RenderMask") & 0xFF) as u16 | (((m.value_u32("Flags") & 0xFF) as u16) << 8);
    let geoms = m
        .child("Geometries")
        .map(|gs| gs.all("Item").map(|g| read_geometry(b, g)).collect())
        .unwrap_or_default();
    Model { bind, mask, geoms }
}

fn model_len(m: &Model) -> usize {
    let n = m.geoms.len();
    let mut off = 48 + n * 2;
    if n == 1 {
        off += 6;
    } else {
        off += pad16(off);
    }
    off += n * 8;
    off += pad16(off);
    off += (n + usize::from(n > 1)) * 32;
    for g in &m.geoms {
        off += pad16(off);
        off += geom_len(g);
    }
    off
}

/// Writes a model at `o` of the models block and returns where each geometry went.
fn write_model(b: &mut Builder, blk: BlockId, o: usize, m: &Model) {
    let n = m.geoms.len();
    let mut d = std::mem::take(b.data_mut(blk));
    put_u32(&mut d, o, 1080101528);
    put_u32(&mut d, o + 4, 1);
    put_u16(&mut d, o + 0x10, n as u16);
    put_u16(&mut d, o + 0x12, n as u16);
    put_u32(&mut d, o + 0x28, m.bind);
    put_u16(&mut d, o + 0x2C, m.mask);
    put_u16(&mut d, o + 0x2E, n as u16);
    let mut links: Vec<(usize, usize)> = Vec::new();
    let mut off = 48;
    let map_at = off;
    for (i, g) in m.geoms.iter().enumerate() {
        put_u16(&mut d, o + off + i * 2, g.shader);
    }
    off += n * 2;
    if n == 1 {
        off += 6;
    } else {
        off += pad16(off);
    }
    let ptrs_at = off;
    off += n * 8;
    off += pad16(off);
    let bounds_at = off;
    let mut k = 0;
    if n > 1 {
        let mut lo = [f32::MAX; 4];
        let mut hi = [f32::MIN; 4];
        for g in &m.geoms {
            for c in 0..4 {
                lo[c] = lo[c].min(g.min[c]);
                hi[c] = hi[c].max(g.max[c]);
            }
        }
        put_v4(&mut d, o + off, lo);
        put_v4(&mut d, o + off + 16, hi);
        k = 1;
    }
    for (i, g) in m.geoms.iter().enumerate() {
        put_v4(&mut d, o + off + (k + i) * 32, g.min);
        put_v4(&mut d, o + off + (k + i) * 32 + 16, g.max);
    }
    off += (n + usize::from(n > 1)) * 32;
    let mut geom_at = Vec::with_capacity(n);
    for g in &m.geoms {
        off += pad16(off);
        geom_at.push(off);
        let go = o + off;
        put_u32(&mut d, go, 1080133528);
        put_u32(&mut d, go + 4, 1);
        put_u32(&mut d, go + 0x58, g.indices as u32);
        put_u32(&mut d, go + 0x5C, (g.indices / 3) as u32);
        put_u16(&mut d, go + 0x60, g.verts as u16);
        put_u16(&mut d, go + 0x62, 3);
        put_u16(&mut d, go + 0x70, g.stride as u16);
        if let Some(ids) = &g.bone_ids {
            let at = 152 + if ids.len() > 4 { 8 } else { 0 };
            put_u16(&mut d, go + 0x72, ids.len() as u16);
            for (j, id) in ids.iter().enumerate() {
                put_u16(&mut d, go + at + j * 2, *id);
            }
            links.push((go + 0x68, go + at));
        }
        off += geom_len(g);
    }
    if n > 0 {
        links.push((o + 0x20, o + map_at));
        links.push((o + 0x08, o + ptrs_at));
        links.push((o + 0x18, o + bounds_at));
    }
    for (i, &ga) in geom_at.iter().enumerate() {
        links.push((o + ptrs_at + i * 8, o + ga));
    }
    *b.data_mut(blk) = d;
    for (at, to) in links {
        b.ptr(blk, at, blk, to as u64);
    }
    for (g, &ga) in m.geoms.iter().zip(&geom_at) {
        let go = o + ga;
        if let Some(vb) = g.vb {
            b.ptr(blk, go + 0x18, vb, 0);
        }
        if let Some(ib) = g.ib {
            b.ptr(blk, go + 0x38, ib, 0);
        }
        if let Some(data) = g.data {
            b.ptr(blk, go + 0x78, data, 0);
        }
    }
}

/// The models block: up to five lists, each a header, pointers and models, one block as
/// CodeWalker writes it. Fills the list pointers, render masks and block size into `owner`.
fn build_models(b: &mut Builder, owner: BlockId, lists: [Option<Vec<Model>>; 5]) {
    let mut len = 0usize;
    let mut starts = [None; 5];
    for (k, l) in lists.iter().enumerate() {
        if let Some(l) = l {
            len += pad16(len);
            starts[k] = Some(len);
            len += 16 + l.len() * 8;
            for m in l {
                len += pad16(len);
                len += model_len(m);
            }
        }
    }
    if len == 0 {
        return;
    }
    let blk = b.system(vec![0u8; len]);
    for (k, l) in lists.iter().enumerate() {
        let (Some(l), Some(s)) = (l, starts[k]) else { continue };
        {
            let d = b.data_mut(blk);
            put_u16(d, s + 8, l.len() as u16);
            put_u16(d, s + 10, l.len() as u16);
        }
        b.ptr(blk, s, blk, (s + 16) as u64);
        let mut p = s + 16 + l.len() * 8;
        for (i, m) in l.iter().enumerate() {
            p += pad16(p);
            b.ptr(blk, s + 16 + i * 8, blk, p as u64);
            write_model(b, blk, p, m);
            p += model_len(m);
        }
        if k < 4 {
            b.ptr(owner, 0x50 + k * 8, blk, s as u64);
            let mask = l.iter().fold(0u8, |a, m| a | (m.mask & 0xFF) as u8);
            let d = b.data_mut(owner);
            let at = 0x80 + k * 4;
            let v = u32::from_le_bytes(d[at..at + 4].try_into().unwrap());
            put_u32(d, at, (v & 0xFFFF00FF) | ((mask as u32) << 8));
        }
    }
    b.ptr(owner, 0xA0, blk, 0);
    put_u16(b.data_mut(owner), 0x9A, len.div_ceil(16) as u16);
}

/// Fills the `DrawableBase` fields of `id` (a block at least 0xA8 long) from XML.
pub fn build_base(
    b: &mut Builder,
    id: BlockId,
    e: &Node<'_>,
    dds: Option<&Path>,
) -> Result<Option<BlockId>, Error> {
    build_base_ex(b, id, e, dds, None)
}

/// `build_base`, with `skeleton` used in place of the XML's for a fragment's child drawables,
/// which share their parent's. Returns the skeleton block.
pub fn build_base_ex(
    b: &mut Builder,
    id: BlockId,
    e: &Node<'_>,
    dds: Option<&Path>,
    skeleton: Option<BlockId>,
) -> Result<Option<BlockId>, Error> {
    {
        let d = b.data_mut(id);
        put_v3(d, 0x20, e.xyz("BoundingSphereCenter"));
        put_f32(d, 0x2C, e.value_f32("BoundingSphereRadius"));
        put_v3(d, 0x30, e.xyz("BoundingBoxMin"));
        put_u32(d, 0x3C, 0x7f800001);
        put_v3(d, 0x40, e.xyz("BoundingBoxMax"));
        put_u32(d, 0x4C, 0x7f800001);
        put_f32(d, 0x70, e.value_f32("LodDistHigh"));
        put_f32(d, 0x74, e.value_f32("LodDistMed"));
        put_f32(d, 0x78, e.value_f32("LodDistLow"));
        put_f32(d, 0x7C, e.value_f32("LodDistVlow"));
        put_u32(d, 0x80, e.value_u32("FlagsHigh") & 0xFF);
        put_u32(d, 0x84, e.value_u32("FlagsMed") & 0xFF);
        put_u32(d, 0x88, e.value_u32("FlagsLow") & 0xFF);
        put_u32(d, 0x8C, e.value_u32("FlagsVlow") & 0xFF);
    }
    if let Some(sg) = e.child("ShaderGroup") {
        let s = build_shader_group(b, sg, dds)?;
        b.ptr(id, 0x10, s, 0);
    }
    let skel = match skeleton {
        Some(s) => Some(s),
        None => e.child("Skeleton").map(|sk| build_skeleton(b, sk)),
    };
    if let Some(s) = skel {
        b.ptr(id, 0x18, s, 0);
    }
    if let Some(j) = e.child("Joints") {
        let s = build_joints(b, j);
        b.ptr(id, 0x90, s, 0);
    }
    let tags = [
        "DrawableModelsHigh",
        "DrawableModelsMedium",
        "DrawableModelsLow",
        "DrawableModelsVeryLow",
        "DrawableModelsX",
    ];
    let lists = tags
        .map(|t| e.child(t).map(|l| l.all("Item").map(|m| read_model(b, m)).collect::<Vec<_>>()));
    build_models(b, id, lists);
    Ok(skel)
}

pub(crate) fn build_light(d: &mut [u8], l: &Node<'_>) {
    let rgb = |n: &str| {
        l.child(n).map_or([0u8; 3], |c| {
            [c.attr("r"), c.attr("g"), c.attr("b")].map(|v| v.map_or(0, parse_u32) as u8)
        })
    };
    put_v3(d, 0x08, l.xyz("Position"));
    d[0x18..0x1B].copy_from_slice(&rgb("Colour"));
    d[0x1B] = l.value_u32("Flashiness") as u8;
    put_f32(d, 0x1C, l.value_f32("Intensity"));
    put_u32(d, 0x20, l.value_u32("Flags"));
    put_u16(d, 0x24, l.value_u32("BoneId") as u16);
    d[0x26] = match l.text_of("Type") {
        "Point" => 1,
        "Spot" => 2,
        "Capsule" => 4,
        t => t.parse().unwrap_or(0),
    };
    d[0x27] = l.value_u32("GroupId") as u8;
    put_u32(d, 0x28, l.value_u32("TimeFlags"));
    put_f32(d, 0x2C, l.value_f32("Falloff"));
    put_f32(d, 0x30, l.value_f32("FalloffExponent"));
    put_v3(d, 0x34, l.xyz("CullingPlaneNormal"));
    put_f32(d, 0x40, l.value_f32("CullingPlaneOffset"));
    d[0x44] = l.value_u32("ShadowBlur") as u8;
    d[0x45] = l.value_u32("Unknown45") as u8;
    put_u16(d, 0x46, l.value_u32("Unknown46") as u16);
    put_f32(d, 0x4C, l.value_f32("VolumeIntensity"));
    put_f32(d, 0x50, l.value_f32("VolumeSizeScale"));
    d[0x54..0x57].copy_from_slice(&rgb("VolumeOuterColour"));
    d[0x57] = l.value_u32("LightHash") as u8;
    put_f32(d, 0x58, l.value_f32("VolumeOuterIntensity"));
    put_f32(d, 0x5C, l.value_f32("CoronaSize"));
    put_f32(d, 0x60, l.value_f32("VolumeOuterExponent"));
    d[0x64] = l.value_u32("LightFadeDistance") as u8;
    d[0x65] = l.value_u32("ShadowFadeDistance") as u8;
    d[0x66] = l.value_u32("SpecularFadeDistance") as u8;
    d[0x67] = l.value_u32("VolumetricFadeDistance") as u8;
    put_f32(d, 0x68, l.value_f32("ShadowNearClip"));
    put_f32(d, 0x6C, l.value_f32("CoronaIntensity"));
    put_f32(d, 0x70, l.value_f32("CoronaZBias"));
    put_v3(d, 0x74, l.xyz("Direction"));
    put_v3(d, 0x80, l.xyz("Tangent"));
    put_f32(d, 0x8C, l.value_f32("ConeInnerAngle"));
    put_f32(d, 0x90, l.value_f32("ConeOuterAngle"));
    put_v3(d, 0x94, l.xyz("Extent"));
    put_u32(d, 0xA0, hash_of(l.text_of("ProjectedTextureHash")));
}

/// Embeds a bound built from XML; returns its root block.
pub fn build_bound(
    b: &mut Builder,
    e: &Node<'_>,
    fragment: bool,
) -> Result<Option<BlockId>, Error> {
    Ok(build_bound_parts(b, e, fragment)?.map(|(r, _)| r))
}

/// Embeds a bound built from XML; returns its root block and, for a composite, its children's
/// blocks in order (a fragment's child drawables point at them).
pub fn build_bound_parts(
    b: &mut Builder,
    e: &Node<'_>,
    fragment: bool,
) -> Result<Option<(BlockId, Vec<Option<BlockId>>)>, Error> {
    let Some((root, _)) = ybn::read_node(e, false, fragment)? else { return Ok(None) };
    let y = athanor_formats::ybn::Ybn {
        root,
        root_matrix: athanor_formats::bounds::IDENTITY,
        place: athanor_formats::bounds::IDENTITY,
    };
    let (blocks, links, r) = y.blocks();
    let ids: Vec<BlockId> = blocks.into_iter().map(|d| b.system(d)).collect();
    let mut children = Vec::new();
    if let Some(&(_, _, arr, _)) = links.iter().find(|l| l.0 == r && l.1 == 0x70) {
        let count = links.iter().filter(|l| l.0 == arr).map(|l| l.1 / 8 + 1).max().unwrap_or(0);
        children = vec![None; count];
        for &(_, at, to, _) in links.iter().filter(|l| l.0 == arr) {
            children[at / 8] = Some(ids[to]);
        }
    }
    for (from, at, to, off) in links {
        b.ptr(ids[from], at, ids[to], off as u64);
    }
    Ok(Some((ids[r], children)))
}

/// A `Drawable` block from its XML element. With `root`, the block is the first added and
/// becomes the file's root.
pub fn build_drawable(b: &mut Builder, e: &Node<'_>, dds: Option<&Path>) -> Result<BlockId, Error> {
    let mut d = vec![0u8; 0xD0];
    put_u32(&mut d, 0, DRAWABLE_VFT);
    put_u32(&mut d, 4, 1);
    let id = b.system(d);
    build_base(b, id, e, dds)?;
    let name = e.text_of("Name").to_string();
    if !name.is_empty() {
        let s = b.string(&name);
        b.ptr(id, 0xA8, s, 0);
    }
    if let Some(bn) = e.child("Bounds")
        && let Some(bound) = build_bound(b, bn, false)?
    {
        b.ptr(id, 0xC8, bound, 0);
    }
    let lights: Vec<&Node<'_>> =
        e.child("Lights").map(|l| l.all("Item").collect()).unwrap_or_default();
    if !lights.is_empty() {
        let mut ld = vec![0u8; lights.len() * 168];
        for (i, l) in lights.iter().enumerate() {
            build_light(&mut ld[i * 168..(i + 1) * 168], l);
        }
        let lb = b.system(ld);
        b.ptr(id, 0xB0, lb, 0);
        let d = b.data_mut(id);
        put_u16(d, 0xB8, lights.len() as u16);
        put_u16(d, 0xBA, lights.len() as u16);
    }
    Ok(id)
}

/// A `.ydr` from CodeWalker's XML, embedded textures read from `dds`.
pub fn xml_to_ydr(xml: &str, dds: Option<&Path>) -> Result<Vec<u8>, Error> {
    let doc = crate::dom::parse(xml)?;
    let mut b = Builder::new();
    build_drawable(&mut b, &doc, dds)?;
    Ok(b.build(YDR_VERSION, true)?)
}

/// A `.ydd` from CodeWalker's XML. Drawables are stored by name hash, sorted as the game looks
/// them up.
pub fn xml_to_ydd(xml: &str, dds: Option<&Path>) -> Result<Vec<u8>, Error> {
    let doc = crate::dom::parse(xml)?;
    let mut b = Builder::new();
    let mut root = vec![0u8; 0x40];
    put_u32(&mut root, 4, 1);
    put_u64(&mut root, 0x18, 1);
    let rid = b.system(root);
    let mut items: Vec<(u32, BlockId)> = Vec::new();
    for item in doc.all("Item") {
        let h = hash_of(item.text_of("Name"));
        items.push((h, build_drawable(&mut b, item, dds)?));
    }
    items.sort_by_key(|i| i.0);
    let n = items.len();
    if n > 0 {
        let hashes = b.system(items.iter().flat_map(|i| i.0.to_le_bytes()).collect());
        let arr = b.system(vec![0u8; n * 8]);
        for (i, it) in items.iter().enumerate() {
            b.ptr(arr, i * 8, it.1, 0);
        }
        b.ptr(rid, 0x20, hashes, 0);
        b.ptr(rid, 0x30, arr, 0);
        let d = b.data_mut(rid);
        put_u16(d, 0x28, n as u16);
        put_u16(d, 0x2A, n as u16);
        put_u16(d, 0x38, n as u16);
        put_u16(d, 0x3A, n as u16);
    }
    Ok(b.build(YDD_VERSION, true)?)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn normalise(s: &str) -> String {
        s.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim().to_string()
    }

    #[test]
    fn ydr_round_trip() {
        let xml = include_str!("../tests/drawable.xml").replace('\n', "\r\n");
        let dir = dds_dir("ydr");
        let ydr = xml_to_ydr(&xml, Some(&dir)).unwrap();
        let out = dir.join("out");
        let back = crate::drawable::ydr_to_xml(&ydr, Some(&out)).unwrap();
        // Vertex rows are written as CodeWalker writes them; compare value by value.
        let a = normalise(&xml);
        let b = normalise(&back);
        let (la, lb): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
        for (i, (x, y)) in la.iter().zip(&lb).enumerate() {
            let tx: Vec<&str> = x.split_whitespace().collect();
            let ty: Vec<&str> = y.split_whitespace().collect();
            assert_eq!(tx, ty, "line {}: {x:?} vs {y:?}", i + 1);
        }
        assert_eq!(la.len(), lb.len(), "\n{b}");
        assert!(out.join("test_diff.dds").exists());
        let res = athanor_formats::Resource::from_file(&ydr).unwrap();
        let d = athanor_formats::drawable::Drawable::from_ydr(&res);
        assert_eq!(d.name(), "test_prop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ydd_round_trip() {
        let one = include_str!("../tests/drawable.xml");
        let body: String = one
            .lines()
            .skip(2)
            .take_while(|l| *l != "</Drawable>")
            .map(|l| format!(" {l}\r\n"))
            .collect();
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<DrawableDictionary>\r\n <Item>\r\n{body} </Item>\r\n <Item>\r\n{} </Item>\r\n</DrawableDictionary>\r\n",
            body.replace("test_prop", "another")
        );
        let dir = dds_dir("ydd");
        let ydd = xml_to_ydd(&xml, Some(&dir)).unwrap();
        let back = crate::drawable::ydd_to_xml(&ydd, Some(&dir.join("out"))).unwrap();
        let res = athanor_formats::Resource::from_file(&ydd).unwrap();
        let dict = athanor_formats::drawable::DrawableDictionary::from_ydd(&res);
        let hashes: Vec<u32> = dict.entries().map(|e| e.0).collect();
        assert_eq!(hashes.len(), 2);
        assert!(hashes[0] < hashes[1]);
        assert!(back.contains("<Name>another</Name>") && back.contains("<Name>test_prop</Name>"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn halves() {
        assert_eq!(f32_to_half(1.0), 0x3C00);
        assert_eq!(f32_to_half(-2.0), 0xC000);
        assert_eq!(f32_to_half(0.5), 0x3800);
        assert_eq!(f32_to_half(65504.0), 0x7BFF);
        assert_eq!(f32_to_half(0.0), 0);
    }
}
