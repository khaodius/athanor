//! Environment cloth in fragments as CodeWalker's XML (`EnvironmentCloth.WriteXml` and the
//! blocks under it): the controller with its bridge, morph controller and verlet cloths, and the
//! instance tuning.

use std::path::Path;

use athanor_formats::res::Block;

use crate::Error;
use crate::writer::{Xml, escape, fl, v4, xyz};
use crate::ybn;

/// The fragment's cloths (`ResourcePointerList64<EnvironmentCloth>` at 0x60).
pub fn cloths(f: Block<'_>) -> Vec<Block<'_>> {
    let count = f.u16(0x68) as usize;
    let Some(arr) = f.deref(0x60) else { return Vec::new() };
    (0..count).filter_map(|i| f.resource().at(arr.u64(i * 8))).collect()
}

/// The pointer to a cloth's drawable, which is also the fragment's main or cloth drawable.
pub fn drawable_ptr(c: Block<'_>) -> Option<u64> {
    Some(c.u64(0x18)).filter(|&p| p != 0)
}

/// A `ResourceSimpleList64` of plain values at `at`: `None` when empty, as CodeWalker reads it.
fn simple<'r>(b: Block<'r>, at: usize, size: usize) -> Option<&'r [u8]> {
    let count = b.u16(at + 8) as usize;
    let d = b.deref(at)?;
    (count > 0).then(|| d.slice(0, count * size))
}

fn floats(s: &[u8]) -> Vec<f32> {
    s.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

fn u32s(s: &[u8]) -> Vec<u32> {
    s.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect()
}

fn u16s(s: &[u8]) -> Vec<u16> {
    s.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect()
}

fn vec4s(s: &[u8]) -> Vec<[f32; 4]> {
    s.as_chunks::<16>()
        .0
        .iter()
        .map(|c| {
            std::array::from_fn(|i| f32::from_le_bytes(c[i * 4..i * 4 + 4].try_into().unwrap()))
        })
        .collect()
}

fn float_list(x: &mut Xml, n: usize, b: Block<'_>, at: usize, tag: &str) {
    if let Some(s) = simple(b, at, 4) {
        x.raw_array(n, tag, &floats(s), |v| fl(*v), 10);
    }
}

fn uint_list(x: &mut Xml, n: usize, b: Block<'_>, at: usize, tag: &str) {
    if let Some(s) = simple(b, at, 4) {
        x.raw_array(n, tag, &u32s(s), |v| v.to_string(), 10);
    }
}

fn ushort_list(x: &mut Xml, n: usize, b: Block<'_>, at: usize, tag: &str) {
    if let Some(s) = simple(b, at, 2) {
        x.raw_array(n, tag, &u16s(s), |v| v.to_string(), 10);
    }
}

fn vec4_list(x: &mut Xml, n: usize, b: Block<'_>, at: usize, tag: &str) {
    if let Some(s) = simple(b, at, 16) {
        x.raw_array(n, tag, &vec4s(s), |v| v4(*v), 1);
    }
}

/// `PsoChar32.ToString`: ASCII with the zeros removed.
pub fn char32(b: Block<'_>, at: usize) -> String {
    b.slice(at, 32)
        .iter()
        .filter(|&&c| c != 0)
        .map(|&c| if c < 128 { c as char } else { '?' })
        .collect()
}

fn write_bridge(x: &mut Xml, n: usize, b: Block<'_>) {
    x.value(n, "VertexCount", b.u32(0x10));
    x.value(n, "Unknown14", b.u32(0x14));
    x.value(n, "Unknown18", b.u32(0x18));
    float_list(x, n, b, 0x20, "Unknown20");
    float_list(x, n, b, 0x30, "Unknown30");
    float_list(x, n, b, 0x40, "Unknown40");
    float_list(x, n, b, 0x60, "Unknown60");
    uint_list(x, n, b, 0x70, "Unknown70");
    uint_list(x, n, b, 0x80, "Unknown80");
    float_list(x, n, b, 0xA0, "UnknownA0");
    uint_list(x, n, b, 0xB0, "UnknownB0");
    uint_list(x, n, b, 0xC0, "UnknownC0");
    ushort_list(x, n, b, 0xE0, "UnknownE0");
    ushort_list(x, n, b, 0xF0, "UnknownF0");
    ushort_list(x, n, b, 0x100, "Unknown100");
    uint_list(x, n, b, 0x128, "Unknown128");
}

fn write_c006(x: &mut Xml, n: usize, b: Block<'_>) {
    x.value(n, "Unknown180", fl(b.u32(0x180) as f32));
    vec4_list(x, n, b, 0x50, "Unknown50");
    for (at, tag) in
        [(0x60, "Unknown60"), (0x70, "Unknown70"), (0x80, "Unknown80"), (0x90, "Unknown90")]
    {
        ushort_list(x, n, b, at, tag);
    }
    vec4_list(x, n, b, 0xA0, "UnknownA0");
    for (at, tag) in [
        (0xB0, "UnknownB0"),
        (0xC0, "UnknownC0"),
        (0xD0, "UnknownD0"),
        (0xE0, "UnknownE0"),
        (0x150, "Unknown150"),
        (0x160, "Unknown160"),
    ] {
        ushort_list(x, n, b, at, tag);
    }
}

fn write_morph(x: &mut Xml, n: usize, m: Block<'_>) {
    for (at, tag) in [(0x18, "Unknown18"), (0x20, "Unknown20"), (0x28, "Unknown28")] {
        if let Some(d) = m.deref(at) {
            x.open(n, tag);
            write_c006(x, n + 1, d);
            x.close(n, tag);
        }
    }
}

fn write_constraints(x: &mut Xml, n: usize, v: Block<'_>, at: usize, tag: &str) {
    let Some(s) = simple(v, at, 16) else { return };
    x.open(n, tag);
    for c in s.as_chunks::<16>().0.iter() {
        let u16_ = |o: usize| u16::from_le_bytes([c[o], c[o + 1]]);
        let f = |o: usize| f32::from_le_bytes(c[o..o + 4].try_into().unwrap());
        x.open(n + 1, "Item");
        x.value(n + 2, "Unknown0", u16_(0));
        x.value(n + 2, "Unknown2", u16_(2));
        x.value(n + 2, "Unknown4", fl(f(4)));
        x.value(n + 2, "Unknown8", fl(f(8)));
        x.value(n + 2, "UnknownC", fl(f(12)));
        x.close(n + 1, "Item");
    }
    x.close(n, tag);
}

fn write_verlet(x: &mut Xml, n: usize, v: Block<'_>) {
    x.self_closing(n, &format!("BBMin {}", xyz(v.vec3(0x30))));
    x.self_closing(n, &format!("BBMax {}", xyz(v.vec3(0x40))));
    x.value(n, "Unknown3C", v.u32(0x3C));
    x.value(n, "Unknown4C", v.u32(0x4C));
    x.value(n, "Unknown50", fl(v.f32(0x50)));
    x.value(n, "UnknownA8", fl(v.f32(0xA8)));
    x.value(n, "UnknownAC", fl(v.f32(0xAC)));
    x.value(n, "UnknownE8", v.u32(0xE8));
    x.value(n, "UnknownFA", v.u16(0xFA));
    x.value(n, "Unknown148", v.u16(0x148));
    x.value(n, "Unknown158", fl(v.f32(0x158)));
    if v.u64(0x140) != 0 {
        x.self_closing(n, "Unknown140");
    }
    if v.u64(0x130) != 0 {
        x.self_closing(n, "Behaviour");
    }
    vec4_list(x, n, v, 0x80, "Vertices");
    vec4_list(x, n, v, 0x70, "Vertices2");
    write_constraints(x, n, v, 0x110, "Constraints");
    write_constraints(x, n, v, 0x100, "Constraints2");
    if let Some(b) = v.deref(0x18) {
        ybn::write_node(x, n, Some(b), "Bounds", None);
    }
}

fn write_controller(x: &mut Xml, n: usize, c: Block<'_>) {
    x.string(n, "Name", &escape(&char32(c, 0x58)));
    x.value(n, "Type", c.u32(0x50));
    x.value(n, "Unknown78", fl(c.f32(0x78)));
    if let Some(b) = c.deref(0x10) {
        x.open(n, "BridgeSimGfx");
        write_bridge(x, n + 1, b);
        x.close(n, "BridgeSimGfx");
    }
    if let Some(m) = c.deref(0x18) {
        x.open(n, "MorphController");
        write_morph(x, n + 1, m);
        x.close(n, "MorphController");
    }
    for (at, tag) in [(0x20, "VerletCloth1"), (0x28, "VerletCloth2"), (0x30, "VerletCloth3")] {
        if let Some(v) = c.deref(at) {
            x.open(n, tag);
            write_verlet(x, n + 1, v);
            x.close(n, tag);
        }
    }
}

fn write_tuning(x: &mut Xml, n: usize, t: Block<'_>) {
    x.value(n, "Unknown10", fl(t.f32(0x10)));
    x.value(n, "Unknown14", fl(t.f32(0x14)));
    x.value(n, "Unknown20", fl(t.f32(0x20)));
    x.value(n, "Unknown24", fl(t.f32(0x24)));
    x.value(n, "Unknown28", fl(t.f32(0x28)));
    x.value(n, "Unknown2C", fl(t.f32(0x2C)));
    x.value(n, "Flags", t.u32(0x30));
    x.value(n, "Unknown34", fl(t.f32(0x34)));
    x.value(n, "Unknown38", fl(t.f32(0x38)));
    x.value(n, "Unknown3C", t.u32(0x3C));
}

/// `EnvironmentCloth.WriteXml`; `drawable` writes the cloth's `FragDrawable`.
pub fn write_environment_cloth<'r>(
    x: &mut Xml,
    n: usize,
    c: Block<'r>,
    _dds: Option<&Path>,
    mut drawable: impl FnMut(&mut Xml, usize, Block<'r>, &str) -> Result<(), Error>,
) -> Result<(), Error> {
    x.value(n, "Unknown78", c.u32(0x78));
    let count = c.u16(0x68) as usize;
    if let Some(d) = c.deref(0x60).filter(|_| count > 0) {
        x.raw_array(n, "UnknownData", &u32s(d.slice(0, count * 4)), |v| v.to_string(), 10);
    }
    if let Some(ctl) = c.deref(0x28) {
        x.open(n, "Controller");
        write_controller(x, n + 1, ctl);
        x.close(n, "Controller");
    }
    if let Some(t) = c.deref(0x10) {
        x.open(n, "InstanceTuning");
        write_tuning(x, n + 1, t);
        x.close(n, "InstanceTuning");
    }
    if let Some(d) = c.deref(0x18) {
        drawable(x, n, d, "Drawable")?;
    }
    Ok(())
}

// Import: `EnvironmentCloth.ReadXml` and the blocks under it. CodeWalker leaves the
// controllers' table pointers zero on import; so does this.

use athanor_formats::builder::{BlockId, Builder};

use crate::dom::Node;
use crate::drawable_import::{put_f32, put_u16, put_u32, put_u64, put_v3};
use crate::fragment_import::{raw_floats, raw_u32s, raw_vec4s};

/// A `ResourceSimpleList64` at `at` in `owner` pointing at `data` (`count` items); nothing for
/// no items.
fn put_list(b: &mut Builder, owner: BlockId, at: usize, data: Vec<u8>, count: usize) {
    if count == 0 {
        return;
    }
    let blk = b.system(data);
    b.ptr(owner, at, blk, 0);
    let d = b.data_mut(owner);
    put_u16(d, at + 8, count as u16);
    put_u16(d, at + 10, count as u16);
}

fn list_floats(b: &mut Builder, owner: BlockId, at: usize, e: &Node<'_>, tag: &str) {
    let v = e.child(tag).map_or_else(Vec::new, |c| raw_floats(&c.text));
    put_list(b, owner, at, v.iter().flat_map(|f| f.to_le_bytes()).collect(), v.len());
}

fn list_u32s(b: &mut Builder, owner: BlockId, at: usize, e: &Node<'_>, tag: &str) {
    let v = e.child(tag).map_or_else(Vec::new, |c| raw_u32s(&c.text));
    put_list(b, owner, at, v.iter().flat_map(|f| f.to_le_bytes()).collect(), v.len());
}

fn list_u16s(b: &mut Builder, owner: BlockId, at: usize, e: &Node<'_>, tag: &str) {
    let v: Vec<u16> = e.child(tag).map_or_else(Vec::new, |c| {
        c.text.split_ascii_whitespace().map(|s| s.parse().unwrap_or(0)).collect()
    });
    put_list(b, owner, at, v.iter().flat_map(|f| f.to_le_bytes()).collect(), v.len());
}

fn list_vec4s(b: &mut Builder, owner: BlockId, at: usize, e: &Node<'_>, tag: &str) {
    let v = e.child(tag).map_or_else(Vec::new, |c| raw_vec4s(&c.text));
    put_list(b, owner, at, v.iter().flatten().flat_map(|f| f.to_le_bytes()).collect(), v.len());
}

fn header(len: usize) -> Vec<u8> {
    let mut d = vec![0u8; len];
    put_u32(&mut d, 4, 1);
    d
}

fn build_bridge(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let mut d = header(0x140);
    put_u32(&mut d, 0x10, e.value_u32("VertexCount"));
    put_u32(&mut d, 0x14, e.value_u32("Unknown14"));
    put_u32(&mut d, 0x18, e.value_u32("Unknown18"));
    let id = b.system(d);
    list_floats(b, id, 0x20, e, "Unknown20");
    list_floats(b, id, 0x30, e, "Unknown30");
    list_floats(b, id, 0x40, e, "Unknown40");
    list_floats(b, id, 0x60, e, "Unknown60");
    list_u32s(b, id, 0x70, e, "Unknown70");
    list_u32s(b, id, 0x80, e, "Unknown80");
    list_floats(b, id, 0xA0, e, "UnknownA0");
    list_u32s(b, id, 0xB0, e, "UnknownB0");
    list_u32s(b, id, 0xC0, e, "UnknownC0");
    list_u16s(b, id, 0xE0, e, "UnknownE0");
    list_u16s(b, id, 0xF0, e, "UnknownF0");
    list_u16s(b, id, 0x100, e, "Unknown100");
    list_u32s(b, id, 0x128, e, "Unknown128");
    id
}

fn build_c006(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let mut d = vec![0u8; 0x190];
    put_u32(&mut d, 0x180, e.value_u32("Unknown180"));
    let id = b.system(d);
    list_vec4s(b, id, 0x50, e, "Unknown50");
    for (at, tag) in
        [(0x60, "Unknown60"), (0x70, "Unknown70"), (0x80, "Unknown80"), (0x90, "Unknown90")]
    {
        list_u16s(b, id, at, e, tag);
    }
    list_vec4s(b, id, 0xA0, e, "UnknownA0");
    for (at, tag) in [
        (0xB0, "UnknownB0"),
        (0xC0, "UnknownC0"),
        (0xD0, "UnknownD0"),
        (0xE0, "UnknownE0"),
        (0x150, "Unknown150"),
        (0x160, "Unknown160"),
    ] {
        list_u16s(b, id, at, e, tag);
    }
    id
}

fn build_morph(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let id = b.system(header(0x40));
    for (at, tag) in [(0x18, "Unknown18"), (0x20, "Unknown20"), (0x28, "Unknown28")] {
        if let Some(n) = e.child(tag) {
            let c = build_c006(b, n);
            b.ptr(id, at, c, 0);
        }
    }
    id
}

fn constraints(b: &mut Builder, owner: BlockId, at: usize, e: &Node<'_>, tag: &str) -> usize {
    let items: Vec<&Node<'_>> = e.child(tag).map(|c| c.all("Item").collect()).unwrap_or_default();
    let mut data = vec![0u8; items.len() * 16];
    for (i, it) in items.iter().enumerate() {
        let o = i * 16;
        put_u16(&mut data, o, it.value_u32("Unknown0") as u16);
        put_u16(&mut data, o + 2, it.value_u32("Unknown2") as u16);
        put_f32(&mut data, o + 4, it.value_f32("Unknown4"));
        put_f32(&mut data, o + 8, it.value_f32("Unknown8"));
        put_f32(&mut data, o + 12, it.value_f32("UnknownC"));
    }
    let n = items.len();
    put_list(b, owner, at, data, n);
    n
}

fn build_verlet(b: &mut Builder, e: &Node<'_>) -> Result<BlockId, crate::Error> {
    let mut d = header(0x180);
    put_v3(&mut d, 0x30, e.xyz("BBMin"));
    put_u32(&mut d, 0x3C, e.value_u32("Unknown3C"));
    put_v3(&mut d, 0x40, e.xyz("BBMax"));
    put_u32(&mut d, 0x4C, e.value_u32("Unknown4C"));
    put_f32(&mut d, 0x50, e.value_f32("Unknown50"));
    put_u32(&mut d, 0x54, 1);
    put_f32(&mut d, 0xA8, e.value_f32("UnknownA8"));
    put_f32(&mut d, 0xAC, e.value_f32("UnknownAC"));
    put_u32(&mut d, 0xE8, e.value_u32("UnknownE8"));
    put_u16(&mut d, 0xF8, 3);
    put_u16(&mut d, 0xFA, e.value_u32("UnknownFA") as u16);
    put_u64(&mut d, 0x138, 0x100000);
    put_u16(&mut d, 0x148, e.value_u32("Unknown148") as u16);
    put_f32(&mut d, 0x158, e.value_f32("Unknown158"));
    let id = b.system(d);
    let verts = e.child("Vertices").map_or(0, |c| raw_vec4s(&c.text).len());
    list_vec4s(b, id, 0x80, e, "Vertices");
    list_vec4s(b, id, 0x70, e, "Vertices2");
    let cc = constraints(b, id, 0x110, e, "Constraints");
    constraints(b, id, 0x100, e, "Constraints2");
    if e.child("Behaviour").is_some() {
        let bh = b.system(vec![0u8; 0x40]);
        b.ptr(id, 0x130, bh, 0);
    }
    if e.child("Unknown140").is_some() {
        let u = b.system(vec![0u8; 16]);
        b.ptr(id, 0x140, u, 0);
    }
    if let Some(bn) = e.child("Bounds")
        && let Some(bound) = crate::drawable_import::build_bound(b, bn, false)?
    {
        b.ptr(id, 0x18, bound, 0);
    }
    let dd = b.data_mut(id);
    put_u32(dd, 0xEC, cc as u16 as u32);
    put_u32(dd, 0xF0, verts as u16 as u32);
    put_u16(dd, 0x14A, verts as u16);
    Ok(id)
}

fn build_controller(b: &mut Builder, e: &Node<'_>) -> Result<BlockId, crate::Error> {
    let mut d = header(0x80);
    put_u32(&mut d, 0x50, e.value_u32("Type"));
    for (i, c) in e.text_of("Name").chars().take(32).enumerate() {
        d[0x58 + i] = (c as u32 & 0xFF) as u8;
    }
    put_f32(&mut d, 0x78, e.value_f32("Unknown78"));
    let id = b.system(d);
    if let Some(n) = e.child("BridgeSimGfx") {
        let c = build_bridge(b, n);
        b.ptr(id, 0x10, c, 0);
    }
    if let Some(n) = e.child("MorphController") {
        let c = build_morph(b, n);
        b.ptr(id, 0x18, c, 0);
    }
    for (at, tag) in [(0x20, "VerletCloth1"), (0x28, "VerletCloth2"), (0x30, "VerletCloth3")] {
        if let Some(n) = e.child(tag) {
            let c = build_verlet(b, n)?;
            b.ptr(id, at, c, 0);
        }
    }
    Ok(id)
}

fn build_tuning(b: &mut Builder, e: &Node<'_>) -> BlockId {
    let mut d = header(0x40);
    put_f32(&mut d, 0x10, e.value_f32("Unknown10"));
    put_f32(&mut d, 0x14, e.value_f32("Unknown14"));
    put_f32(&mut d, 0x20, e.value_f32("Unknown20"));
    put_f32(&mut d, 0x24, e.value_f32("Unknown24"));
    put_f32(&mut d, 0x28, e.value_f32("Unknown28"));
    put_f32(&mut d, 0x2C, e.value_f32("Unknown2C"));
    put_u32(&mut d, 0x30, e.value_u32("Flags"));
    put_f32(&mut d, 0x34, e.value_f32("Unknown34"));
    put_f32(&mut d, 0x38, e.value_f32("Unknown38"));
    put_u32(&mut d, 0x3C, e.value_u32("Unknown3C"));
    b.system(d)
}

/// An `EnvironmentCloth` block; `drawable` builds its `FragDrawable` and returns the block
/// with whatever the caller keeps of it.
pub fn build_environment_cloth<T>(
    b: &mut Builder,
    e: &Node<'_>,
    drawable: impl FnOnce(&mut Builder, &Node<'_>) -> Result<(BlockId, T), crate::Error>,
) -> Result<(BlockId, Option<T>), crate::Error> {
    let mut d = vec![0u8; 0x80];
    put_u32(&mut d, 0, 1080059352);
    put_u32(&mut d, 4, 1);
    put_u32(&mut d, 0x78, e.value_u32("Unknown78"));
    let id = b.system(d);
    let data = e.child("UnknownData").map_or_else(Vec::new, |c| raw_u32s(&c.text));
    if !data.is_empty() {
        let n = data.len();
        let blk = b.system(data.iter().flat_map(|v| v.to_le_bytes()).collect());
        b.ptr(id, 0x60, blk, 0);
        let dd = b.data_mut(id);
        put_u16(dd, 0x68, n as u16);
        put_u16(dd, 0x6A, n as u16);
    }
    if let Some(n) = e.child("Controller") {
        let c = build_controller(b, n)?;
        b.ptr(id, 0x28, c, 0);
    }
    if let Some(n) = e.child("InstanceTuning") {
        let t = build_tuning(b, n);
        b.ptr(id, 0x10, t, 0);
    }
    let mut kept = None;
    if let Some(n) = e.child("Drawable") {
        let (did, t) = drawable(b, n)?;
        b.ptr(id, 0x18, did, 0);
        kept = Some(t);
    }
    Ok((id, kept))
}
