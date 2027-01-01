//! Collision bounds as CodeWalker's XML (`Bounds.WriteXml` / `ReadXml`), for `.ybn` files and
//! the bounds inside drawables and fragments.
//!
//! Export reads the bound blocks straight from the resource, so material tables, polygon
//! material indices and vertex flags come out in file order exactly as CodeWalker shows them.
//! Import builds [`athanor_formats::ybn`] nodes and lets its writer rebuild what CodeWalker rebuilds
//! on import: materials, quantum, edges, areas, shrunk vertices, octants and trees.

use athanor_formats::bounds::{BoundType, IDENTITY, Material};
use athanor_formats::res::Block;
use athanor_formats::ybn::{self, Body, Child, Node, Ybn, poly};

use crate::Error;
use crate::dom::{self, parse_f32, parse_u32};
use crate::writer::{Xml, fl, v3, xyz};

const COMPOSITE_FLAGS: [&str; 33] = [
    "NONE",
    "UNKNOWN",
    "MAP_WEAPON",
    "MAP_DYNAMIC",
    "MAP_ANIMAL",
    "MAP_COVER",
    "MAP_VEHICLE",
    "VEHICLE_NOT_BVH",
    "VEHICLE_BVH",
    "VEHICLE_BOX",
    "PED",
    "RAGDOLL",
    "ANIMAL",
    "ANIMAL_RAGDOLL",
    "OBJECT",
    "OBJECT_ENV_CLOTH",
    "PLANT",
    "PROJECTILE",
    "EXPLOSION",
    "PICKUP",
    "FOLIAGE",
    "FORKLIFT_FORKS",
    "TEST_WEAPON",
    "TEST_CAMERA",
    "TEST_AI",
    "TEST_SCRIPT",
    "TEST_VEHICLE_WHEEL",
    "GLASS",
    "MAP_RIVER",
    "SMOKE",
    "UNSMASHED",
    "MAP_STAIRS",
    "MAP_DEEP_SURFACE",
];

const MATERIAL_FLAGS: [&str; 17] = [
    "NONE",
    "FLAG_STAIRS",
    "FLAG_NOT_CLIMBABLE",
    "FLAG_SEE_THROUGH",
    "FLAG_SHOOT_THROUGH",
    "FLAG_NOT_COVER",
    "FLAG_WALKABLE_PATH",
    "FLAG_NO_CAM_COLLISION",
    "FLAG_SHOOT_THROUGH_FX",
    "FLAG_NO_DECAL",
    "FLAG_NO_NAVMESH",
    "FLAG_NO_RAGDOLL",
    "FLAG_VEHICLE_WHEEL",
    "FLAG_NO_PTFX",
    "FLAG_TOO_STEEP_FOR_PLAYER",
    "FLAG_NO_NETWORK_SPAWN",
    "FLAG_NO_CAM_COLLISION_ALLOW_CLIPPING",
];

/// A .NET `[Flags]` enum's `ToString`: `names[0]` for zero, then the set bits' names joined by
/// ", " lowest first; the number when a bit has no name.
pub fn flags_name(v: u32, names: &[&str]) -> String {
    if v == 0 {
        return names[0].to_string();
    }
    let bits = names.len() - 1;
    if bits < 32 && v >> bits != 0 {
        return v.to_string();
    }
    let mut s = String::new();
    for b in 0..bits {
        if v & (1 << b) != 0 {
            if !s.is_empty() {
                s.push_str(", ");
            }
            s.push_str(names[b + 1]);
        }
    }
    s
}

/// Reads [`flags_name`] text back; numbers are taken as they are.
pub fn parse_flags(s: &str, names: &[&str]) -> u32 {
    let s = s.trim();
    if s.is_empty() {
        return 0;
    }
    if s.bytes().next().is_some_and(|c| c.is_ascii_digit()) {
        return parse_u32(s);
    }
    s.split(',')
        .map(str::trim)
        .filter_map(|n| names.iter().position(|x| x.eq_ignore_ascii_case(n)))
        .filter(|&i| i > 0)
        .fold(0, |a, i| a | (1 << (i - 1)))
}

pub fn type_name(code: u8) -> String {
    match BoundType::from_code(code) {
        BoundType::Sphere => "Sphere".into(),
        BoundType::Capsule => "Capsule".into(),
        BoundType::Box => "Box".into(),
        BoundType::Geometry => "Geometry".into(),
        BoundType::Bvh => "GeometryBVH".into(),
        BoundType::Composite => "Composite".into(),
        BoundType::Disc => "Disc".into(),
        BoundType::Cylinder => "Cylinder".into(),
        BoundType::Cloth => "Cloth".into(),
        BoundType::Unknown(c) => c.to_string(),
    }
}

fn type_of(name: &str) -> Option<BoundType> {
    Some(match name.trim() {
        "Sphere" => BoundType::Sphere,
        "Capsule" => BoundType::Capsule,
        "Box" => BoundType::Box,
        "Geometry" => BoundType::Geometry,
        "GeometryBVH" => BoundType::Bvh,
        "Composite" => BoundType::Composite,
        "Disc" => BoundType::Disc,
        "Cylinder" => BoundType::Cylinder,
        "Cloth" => BoundType::Cloth,
        "None" => return None,
        n => BoundType::from_code(n.parse().ok()?),
    })
}

fn colour(c: &u32) -> String {
    let b = c.to_le_bytes();
    format!("{}, {}, {}, {}", b[0], b[1], b[2], b[3])
}

/// Where a bound sits in its parent composite.
#[derive(Clone, Copy)]
pub struct InParent {
    pub matrix: [f32; 16],
    pub flags: [u32; 2],
    /// Fragment composites carry no flags in the XML.
    pub fragment: bool,
}

/// `<tag type="...">` with the bound inside, or `<tag type="None" />` for none.
pub fn write_node(
    x: &mut Xml,
    n: usize,
    b: Option<Block<'_>>,
    tag: &str,
    parent: Option<InParent>,
) {
    let Some(b) = b else {
        x.self_closing(n, &format!("{tag} type=\"None\""));
        return;
    };
    let code = b.u8(0x10);
    x.open(n, &format!("{tag} type=\"{}\"", type_name(code)));
    let fragment = parent.is_some_and(|p| p.fragment);
    write_fields(x, n + 1, b, parent, fragment);
    x.close(n, tag);
}

/// `write_node` for a bound owned by a fragment (a `FragDrawable`, physics LOD or archetype):
/// its composite children carry no flags.
pub fn write_frag_node(x: &mut Xml, n: usize, b: Option<Block<'_>>, tag: &str) {
    let Some(b) = b else {
        x.self_closing(n, &format!("{tag} type=\"None\""));
        return;
    };
    x.open(n, &format!("{tag} type=\"{}\"", type_name(b.u8(0x10))));
    write_fields(x, n + 1, b, None, true);
    x.close(n, tag);
}

fn write_fields(x: &mut Xml, n: usize, b: Block<'_>, parent: Option<InParent>, fragment: bool) {
    x.self_closing(n, &format!("BoxMin {}", xyz(b.vec3(0x30))));
    x.self_closing(n, &format!("BoxMax {}", xyz(b.vec3(0x20))));
    x.self_closing(n, &format!("BoxCenter {}", xyz(b.vec3(0x40))));
    x.self_closing(n, &format!("SphereCenter {}", xyz(b.vec3(0x50))));
    x.value(n, "SphereRadius", fl(b.f32(0x14)));
    x.value(n, "Margin", fl(b.f32(0x2C)));
    x.value(n, "Volume", fl(b.f32(0x6C)));
    x.self_closing(n, &format!("Inertia {}", xyz(b.vec3(0x60))));
    x.value(n, "MaterialIndex", b.u8(0x4C));
    x.value(n, "MaterialColourIndex", b.u8(0x5D));
    x.value(n, "ProceduralID", b.u8(0x4D));
    x.value(n, "RoomID", b.u8(0x4E) & 0x1F);
    x.value(n, "PedDensity", b.u8(0x4E) >> 5);
    x.value(n, "UnkFlags", b.u8(0x4F));
    x.value(n, "PolyFlags", b.u8(0x5C));
    x.value(n, "UnkType", b.u32(0x3C));
    if let Some(p) = parent {
        x.raw_array(n, "CompositeTransform", &p.matrix, |v| fl(*v), 4);
        if !p.fragment {
            x.string(n, "CompositeFlags1", &flags_name(p.flags[0], &COMPOSITE_FLAGS));
            x.string(n, "CompositeFlags2", &flags_name(p.flags[1], &COMPOSITE_FLAGS));
        }
    }
    match BoundType::from_code(b.u8(0x10)) {
        BoundType::Geometry | BoundType::Bvh => write_geometry(x, n, b),
        BoundType::Composite => write_composite(x, n, b, fragment),
        _ => {}
    }
}

fn write_geometry(x: &mut Xml, n: usize, b: Block<'_>) {
    x.self_closing(n, &format!("GeometryCenter {}", xyz(b.vec3(0xA0))));
    x.value(n, "UnkFloat1", fl(b.f32(0x9C)));
    x.value(n, "UnkFloat2", fl(b.f32(0xAC)));
    let q = b.vec3(0x90);
    let vn = b.u32(0xD0) as usize;
    let pn = b.u32(0xD4) as usize;
    let mc = b.u8(0x120) as usize;
    if let Some(m) = b.deref(0xF0) {
        let mats: Vec<Material> =
            (0..mc).map(|i| Material { data1: m.u32(i * 8), data2: m.u32(i * 8 + 4) }).collect();
        if mats.is_empty() {
            x.self_closing(n, "Materials");
        } else {
            x.open(n, "Materials");
            for m in &mats {
                x.open(n + 1, "Item");
                let c = n + 2;
                x.value(c, "Type", m.ty());
                x.value(c, "ProceduralID", m.procedural_id());
                x.value(c, "RoomID", m.room_id());
                x.value(c, "PedDensity", m.ped_density());
                x.string(c, "Flags", &flags_name(m.flags() as u32, &MATERIAL_FLAGS));
                x.value(c, "MaterialColourIndex", m.colour_index());
                x.value(c, "Unk", m.data2 >> 16);
                x.close(n + 1, "Item");
            }
            x.close(n, "Materials");
        }
    }
    let cc = b.u8(0x121) as usize;
    if cc > 0
        && let Some(c) = b.deref(0xF8)
    {
        let cols: Vec<u32> = (0..cc).map(|i| c.u32(i * 4)).collect();
        x.raw_array(n, "MaterialColours", &cols, colour, 1);
    }
    if vn > 0
        && let Some(v) = b.deref(0xB0)
    {
        let verts: Vec<[f32; 3]> = (0..vn)
            .map(|i| {
                let s = |k: usize| v.i16(i * 6 + k * 2) as f32;
                [s(0) * q[0], s(1) * q[1], s(2) * q[2]]
            })
            .collect();
        x.raw_array(n, "Vertices", &verts, |v| v3(*v), 1);
    }
    if vn > 0
        && let Some(c) = b.deref(0xB8)
    {
        let cols: Vec<u32> = (0..vn).map(|i| c.u32(i * 4)).collect();
        x.raw_array(n, "VertexColours", &cols, colour, 1);
    }
    if pn > 0
        && let Some(p) = b.deref(0x88)
    {
        let idx = b.deref(0x118);
        x.open(n, "Polygons");
        for i in 0..pn {
            let d = p.slice(i * 16, 16);
            if d.len() < 16 {
                break;
            }
            let m = idx.map_or(0, |b| b.u8(i));
            let u = |at: usize| u16::from_le_bytes([d[at], d[at + 1]]);
            let s = |at: usize| i16::from_le_bytes([d[at], d[at + 1]]);
            let f = |at: usize| f32::from_le_bytes(d[at..at + 4].try_into().unwrap());
            x.indent(n + 1);
            let line = match d[0] & 7 {
                poly::TRIANGLE => format!(
                    "<Triangle m=\"{m}\" v1=\"{}\" v2=\"{}\" v3=\"{}\" f1=\"{}\" f2=\"{}\" f3=\"{}\" />",
                    u(4) & 0x7FFF,
                    u(6) & 0x7FFF,
                    u(8) & 0x7FFF,
                    u(4) >> 15,
                    u(6) >> 15,
                    u(8) >> 15
                ),
                poly::SPHERE => {
                    format!("<Sphere m=\"{m}\" v=\"{}\" radius=\"{}\" />", u(2), fl(f(4)))
                }
                poly::CAPSULE => format!(
                    "<Capsule m=\"{m}\" v1=\"{}\" v2=\"{}\" radius=\"{}\" />",
                    u(2),
                    u(8),
                    fl(f(4))
                ),
                poly::BOX => format!(
                    "<Box m=\"{m}\" v1=\"{}\" v2=\"{}\" v3=\"{}\" v4=\"{}\" />",
                    s(4),
                    s(6),
                    s(8),
                    s(10)
                ),
                poly::CYLINDER => format!(
                    "<Cylinder m=\"{m}\" v1=\"{}\" v2=\"{}\" radius=\"{}\" />",
                    u(2),
                    u(8),
                    fl(f(4))
                ),
                _ => {
                    x.s.truncate(x.s.len() - (n + 1));
                    continue;
                }
            };
            x.s.push_str(&line);
            x.nl();
        }
        x.close(n, "Polygons");
    }
}

fn write_composite(x: &mut Xml, n: usize, b: Block<'_>, fragment: bool) {
    let count = b.u16(0xA0) as usize;
    let arr = b.deref(0x70);
    if count == 0 || arr.is_none() {
        x.self_closing(n, "Children");
        return;
    }
    let arr = arr.unwrap();
    let tr = b.deref(0x78).or_else(|| b.deref(0x80));
    let f1 = b.deref(0x90);
    x.open(n, "Children");
    for i in 0..count {
        let child = b.resource().at(arr.u64(i * 8));
        let mut m: [f32; 16] =
            tr.map_or(IDENTITY, |t| std::array::from_fn(|k| t.f32(i * 64 + k * 4)));
        m[3] = 0.;
        m[7] = 0.;
        m[11] = 0.;
        m[15] = 1.;
        let flags = f1.map_or([0; 2], |f| [f.u32(i * 8), f.u32(i * 8 + 4)]);
        write_node(x, n + 1, child, "Item", Some(InParent { matrix: m, flags, fragment }));
    }
    x.close(n, "Children");
}

/// A `.ybn` as CodeWalker's `YbnXml.GetXml` writes it.
pub fn ybn_to_xml(file: &[u8]) -> Result<String, Error> {
    let res = athanor_formats::Resource::from_file(file)?;
    let mut x = Xml::new();
    x.open(0, "BoundsFile");
    write_node(&mut x, 1, Some(res.root()), "Bounds", None);
    x.close(0, "BoundsFile");
    Ok(x.finish())
}

// ---------------------------------------------------------------------------------------------
// Import.

fn put(d: &mut [u8], at: usize, b: &[u8]) {
    d[at..at + b.len()].copy_from_slice(b);
}
fn put_v3(d: &mut [u8], at: usize, v: [f32; 3]) {
    for (k, x) in v.iter().enumerate() {
        put(d, at + k * 4, &x.to_le_bytes());
    }
}

fn raw_floats(s: &str) -> Vec<f32> {
    s.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .map(parse_f32)
        .collect()
}

/// CodeWalker's `GetRawVector3Array`: one `x, y, z` a line.
fn raw_v3(s: &str) -> Vec<[f32; 3]> {
    s.lines()
        .filter_map(|l| {
            let f: Vec<f32> =
                l.split(',').map(str::trim).filter(|t| !t.is_empty()).map(parse_f32).collect();
            (f.len() >= 3).then(|| [f[0], f[1], f[2]])
        })
        .collect()
}

/// CodeWalker's `GetRawBoundMaterialColourArray`: one `r, g, b, a` a line.
fn raw_colours(s: &str) -> Vec<u32> {
    s.lines()
        .filter_map(|l| {
            let b: Vec<u8> = l
                .split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| t.parse::<u8>().unwrap_or(0))
                .collect();
            (b.len() >= 2).then(|| {
                u32::from_le_bytes([
                    b[0],
                    b[1],
                    b.get(2).copied().unwrap_or(0),
                    b.get(3).copied().unwrap_or(0),
                ])
            })
        })
        .collect()
}

fn attr_u(n: &dom::Node<'_>, a: &str) -> u32 {
    n.attr(a).map_or(0, parse_u32)
}

/// A bound from its XML element, and for a composite child where it sits.
pub fn read_node(
    e: &dom::Node<'_>,
    in_composite: bool,
    fragment: bool,
) -> Result<Option<(Node, Option<([f32; 16], [u32; 2])>)>, Error> {
    let tname = e.attr("type").unwrap_or("None");
    let Some(ty) = type_of(tname) else { return Ok(None) };
    let mut node = Node::new(ty)
        .ok_or_else(|| Error::Unsupported(format!("{tname} bounds can't be imported")))?;
    let h = &mut node.head;
    put_v3(h, 0x30, e.xyz("BoxMin"));
    put_v3(h, 0x20, e.xyz("BoxMax"));
    put_v3(h, 0x40, e.xyz("BoxCenter"));
    put_v3(h, 0x50, e.xyz("SphereCenter"));
    put(h, 0x14, &e.value_f32("SphereRadius").to_le_bytes());
    put(h, 0x2C, &e.value_f32("Margin").to_le_bytes());
    put(h, 0x6C, &e.value_f32("Volume").to_le_bytes());
    put_v3(h, 0x60, e.xyz("Inertia"));
    h[0x4C] = e.value_u32("MaterialIndex") as u8;
    h[0x5D] = e.value_u32("MaterialColourIndex") as u8;
    h[0x4D] = e.value_u32("ProceduralID") as u8;
    h[0x4E] = (e.value_u32("RoomID") as u8 & 0x1F) | ((e.value_u32("PedDensity") as u8 & 7) << 5);
    h[0x4F] = e.value_u32("UnkFlags") as u8;
    h[0x5C] = e.value_u32("PolyFlags") as u8;
    put(h, 0x3C, &e.value_u32("UnkType").to_le_bytes());
    let place = in_composite.then(|| {
        let f = raw_floats(e.text_of("CompositeTransform"));
        let mut m = IDENTITY;
        if f.len() == 16 {
            m.copy_from_slice(&f);
        }
        let flags = if fragment {
            [0; 2]
        } else {
            [
                parse_flags(e.text_of("CompositeFlags1"), &COMPOSITE_FLAGS),
                parse_flags(e.text_of("CompositeFlags2"), &COMPOSITE_FLAGS),
            ]
        };
        (m, flags)
    });
    match ty {
        BoundType::Geometry | BoundType::Bvh => read_geometry(e, &mut node),
        BoundType::Composite => {
            let mut children = Vec::new();
            if let Some(c) = e.child("Children") {
                for item in c.all("Item") {
                    // CodeWalker keeps empty slots; the writer needs a bound in each.
                    let Some((child, place)) = read_node(item, true, fragment)? else {
                        continue;
                    };
                    let (matrix, flags) = place.unwrap_or((IDENTITY, [0; 2]));
                    children.push(Child { node: child, matrix, flags, flags2: flags, bbox: None });
                }
            }
            if let Body::Composite(c) = &mut node.body {
                c.children = children;
                c.dirty = true;
            }
        }
        _ => {}
    }
    Ok(Some((node, place)))
}

fn read_geometry(e: &dom::Node<'_>, node: &mut Node) {
    let centre = e.xyz("GeometryCenter");
    put(&mut node.head, 0x9C, &e.value_f32("UnkFloat1").to_le_bytes());
    put(&mut node.head, 0xAC, &e.value_f32("UnkFloat2").to_le_bytes());
    let table: Vec<Material> = e
        .child("Materials")
        .map(|m| {
            m.all("Item")
                .map(|i| {
                    let data1 = (i.value_u32("Type") & 0xFF)
                        | ((i.value_u32("ProceduralID") & 0xFF) << 8)
                        | ((i.value_u32("RoomID") & 0x1F) << 16)
                        | ((i.value_u32("PedDensity") & 7) << 21);
                    let flags = parse_flags(i.text_of("Flags"), &MATERIAL_FLAGS);
                    Material {
                        data1: data1 | ((flags & 0xFF) << 24),
                        data2: ((flags >> 8) & 0xFF)
                            | ((i.value_u32("MaterialColourIndex") & 0xFF) << 8)
                            | ((i.value_u32("Unk") & 0xFFFF) << 16),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let Some(g) = node.geometry_mut() else { return };
    g.mat_colours = e.child("MaterialColours").map(|c| raw_colours(&c.text)).unwrap_or_default();
    g.verts = e
        .child("Vertices")
        .map(|v| raw_v3(&v.text))
        .unwrap_or_default()
        .into_iter()
        .map(|v| [v[0] + centre[0], v[1] + centre[1], v[2] + centre[2]])
        .collect();
    g.colours = e.child("VertexColours").map(|c| raw_colours(&c.text)).filter(|c| !c.is_empty());
    if let Some(p) = e.child("Polygons") {
        for pe in &p.children {
            let ty = match pe.name {
                "Triangle" => poly::TRIANGLE,
                "Sphere" => poly::SPHERE,
                "Capsule" => poly::CAPSULE,
                "Box" => poly::BOX,
                "Cylinder" => poly::CYLINDER,
                _ => continue,
            };
            let radius = pe.attr("radius").map_or(0., parse_f32);
            let mut raw = match ty {
                poly::SPHERE => ybn::new_poly(ty, &[attr_u(pe, "v") as usize], radius),
                poly::BOX => {
                    let mut p = ybn::new_poly(ty, &[], 0.);
                    for (k, a) in ["v1", "v2", "v3", "v4"].iter().enumerate() {
                        let v = pe.attr(a).map_or(0, |s| s.trim().parse::<i32>().unwrap_or(0));
                        put(&mut p, 4 + k * 2, &(v as i16).to_le_bytes());
                    }
                    p
                }
                _ => {
                    let vi =
                        [attr_u(pe, "v1"), attr_u(pe, "v2"), attr_u(pe, "v3")].map(|v| v as usize);
                    ybn::new_poly(ty, &vi, radius)
                }
            };
            if ty == poly::TRIANGLE {
                for (k, a) in ["f1", "f2", "f3"].iter().enumerate() {
                    if attr_u(pe, a) != 0 {
                        raw[5 + k * 2] |= 0x80;
                    }
                }
            }
            g.polys.push(raw);
            g.mats.push(table.get(attr_u(pe, "m") as usize).copied().unwrap_or_default());
        }
    }
    g.dirty = true;
}

/// A `.ybn` from CodeWalker's XML.
pub fn xml_to_ybn(xml: &str) -> Result<Vec<u8>, Error> {
    let doc = dom::parse(xml)?;
    let b = doc.child("Bounds").ok_or_else(|| Error::Unsupported("no <Bounds> element".into()))?;
    let (root, _) = read_node(b, false, false)?
        .ok_or_else(|| Error::Unsupported("the file's bounds are empty".into()))?;
    Ok(Ybn { root, root_matrix: IDENTITY, place: IDENTITY }.write())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut mesh = Node::new(BoundType::Bvh).unwrap();
        let g = mesh.geometry_mut().unwrap();
        for y in 0..4 {
            for x in 0..4 {
                g.verts.push([x as f32, y as f32, (x * y) as f32 * 0.1]);
            }
        }
        for y in 0..3 {
            for x in 0..3 {
                let a = y * 4 + x;
                let m = Material { data1: (x as u32) | (1 << 24), data2: 3 << 8 };
                g.polys.push(ybn::new_poly(poly::TRIANGLE, &[a, a + 1, a + 4], 0.));
                g.mats.push(m);
                g.polys.push(ybn::new_poly(poly::TRIANGLE, &[a + 1, a + 5, a + 4], 0.));
                g.mats.push(m);
            }
        }
        let mut y = Ybn {
            root: Node::new(BoundType::Composite).unwrap(),
            root_matrix: IDENTITY,
            place: IDENTITY,
        };
        let mut m = IDENTITY;
        m[12] = 10.;
        y.add_part(mesh, None, m).unwrap();
        y.add_part(Node::new(BoundType::Box).unwrap(), None, IDENTITY).unwrap();
        y.write()
    }

    #[test]
    fn flags_text() {
        assert_eq!(flags_name(0, &MATERIAL_FLAGS), "NONE");
        assert_eq!(flags_name(5, &MATERIAL_FLAGS), "FLAG_STAIRS, FLAG_SEE_THROUGH");
        assert_eq!(parse_flags("FLAG_STAIRS, FLAG_SEE_THROUGH", &MATERIAL_FLAGS), 5);
        assert_eq!(flags_name(1 << 31, &COMPOSITE_FLAGS), "MAP_DEEP_SURFACE");
        assert_eq!(parse_flags("MAP_DEEP_SURFACE", &COMPOSITE_FLAGS), 1 << 31);
    }

    #[test]
    fn round_trip() {
        let file = sample();
        let xml = ybn_to_xml(&file).unwrap();
        assert!(xml.contains("<Bounds type=\"Composite\">"));
        assert!(xml.contains("<Item type=\"GeometryBVH\">"));
        assert!(xml.contains("<Triangle m=\"0\""));
        assert!(xml.contains("FLAG_STAIRS"));
        let back = xml_to_ybn(&xml).unwrap();
        let xml2 = ybn_to_xml(&back).unwrap();
        // Boxes are fitted again on import, so numbers move by a quantum step at most.
        let split = |s: &str| -> Vec<String> {
            s.split(|c: char| c.is_whitespace() || c == '"' || c == ',')
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .collect()
        };
        let (a, b) = (split(&xml), split(&xml2));
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(&b) {
            match (x.parse::<f32>(), y.parse::<f32>()) {
                (Ok(p), Ok(q)) => assert!((p - q).abs() < 1e-3, "{x} vs {y}"),
                _ => assert_eq!(x, y),
            }
        }
    }
}
