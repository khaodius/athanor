//! Nav mesh polygons as CodeWalker draws them (a fan of triangles each, coloured by flags), and
//! CodeWalker's nav mesh XML (`.ynv.xml`), which Sollumz and other tools write: exported from
//! and imported into a cell.

use std::fmt::Write;

use athanor_formats::navmesh::{
    HAS_POLYS, HAS_PORTALS, NavEdge, NavMesh, NavPoint, NavPoly, NavPortal, STATIC, VEHICLE,
    angle_radians, radians_angle,
};

use crate::gizmo::{LineVertex, rgba};
use crate::xml;

/// Every polygon of a cell as translucent triangles.
pub fn triangles(m: &NavMesh) -> Vec<LineVertex> {
    let mut out = Vec::with_capacity(m.indices.len() * 3);
    let mut corners = Vec::with_capacity(16);
    for p in &m.polys {
        corners.clear();
        corners.extend(m.poly_vertices(p));
        if corners.len() < 3 {
            continue;
        }
        let c = p.colour().map(|v| (v.clamp(0., 1.) * 255.) as u8);
        let colour = rgba(c[0], c[1], c[2], 191);
        let v = |position| LineVertex { position, colour };
        for t in 1..corners.len() - 1 {
            out.extend_from_slice(&[v(corners[0]), v(corners[t]), v(corners[t + 1])]);
        }
    }
    out
}

/// The flags bytes CodeWalker's XML carries for a polygon, in its order: `Flags1` (flags0's
/// low byte), `Flags2` (flags1 bits 0-7), `Flags3` (flags1 bits 9-16), `Flags4` (flags2 bits
/// 16-23), `UnkX` and `UnkY` (flags2's low bytes) and `Flags5` (flags1 bit 8).
fn flag_bytes(p: &NavPoly) -> [u8; 7] {
    [
        p.flags0 as u8,
        p.flags1 as u8,
        (p.flags1 >> 9) as u8,
        (p.flags2 >> 16) as u8,
        p.flags2 as u8,
        (p.flags2 >> 8) as u8,
        ((p.flags1 >> 8) & 1) as u8,
    ]
}

fn set_flag_bytes(p: &mut NavPoly, b: &[u8]) {
    let g = |i: usize| b.get(i).copied().unwrap_or(0) as u32;
    p.flags0 = (p.flags0 & 0xFF00) | g(0) as u16;
    p.flags1 = (p.flags1 & !0x1_FFFF) | g(1) | (g(6) & 1) << 8 | g(2) << 9;
    p.flags2 = (p.flags2 & 0xFF00_0000) | g(4) | g(5) << 8 | g(3) << 16;
}

fn content_names(f: u32) -> String {
    let names: Vec<&str> = [
        (HAS_POLYS, "Polygons"),
        (HAS_PORTALS, "Portals"),
        (VEHICLE, "Vehicle"),
        (STATIC, "Unknown8"),
        (16, "Unknown16"),
    ]
    .iter()
    .filter(|(b, _)| f & b != 0)
    .map(|(_, n)| *n)
    .collect();
    if names.is_empty() { "None".into() } else { names.join(", ") }
}

fn content_flags(s: &str) -> u32 {
    s.split(',')
        .map(|n| match n.trim() {
            "Polygons" => HAS_POLYS,
            "Portals" => HAS_PORTALS,
            "Vehicle" => VEHICLE,
            "Unknown8" => STATIC,
            "Unknown16" => 16,
            other => other.parse().unwrap_or(0),
        })
        .fold(0, |a, b| a | b)
}

fn v3(o: &mut String, ind: &str, name: &str, v: [f32; 3]) {
    let _ = writeln!(o, "{ind}<{name} x=\"{}\" y=\"{}\" z=\"{}\" />", v[0], v[1], v[2]);
}

/// A cell (or vehicle mesh) as CodeWalker writes it with "Export XML".
pub fn to_xml(m: &NavMesh) -> String {
    let mut o = String::with_capacity(256 + m.indices.len() * 64);
    o.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<NavMesh>\n");
    let _ = writeln!(o, " <ContentFlags>{}</ContentFlags>", content_names(m.content_flags));
    let _ = writeln!(o, " <AreaID value=\"{}\" />", m.area);
    v3(&mut o, " ", "BBMin", m.min);
    v3(&mut o, " ", "BBMax", m.max);
    v3(&mut o, " ", "BBSize", m.size);
    if m.polys.is_empty() {
        o.push_str(" <Polygons />\n");
    } else {
        o.push_str(" <Polygons>\n");
        for p in &m.polys {
            o.push_str("  <Item>\n");
            let f = flag_bytes(p).map(|b| b.to_string()).join(" ");
            let _ = writeln!(o, "   <Flags>{f}</Flags>");
            o.push_str("   <Vertices>\n");
            for v in m.poly_vertices(p) {
                let _ = writeln!(o, "    {}, {}, {}", v[0], v[1], v[2]);
            }
            o.push_str("   </Vertices>\n   <Edges>\n");
            for e in m.poly_edges(p) {
                let _ = writeln!(o, "    {}:{}, {}:{}", e.area[0], e.poly[0], e.area[1], e.poly[1]);
            }
            o.push_str("   </Edges>\n   <EdgesFlags>\n");
            for e in m.poly_edges(p) {
                let (a, b) = (e.extra[0], e.extra[1]);
                let _ = writeln!(o, "    {}:{}, {}:{}", a & 3, a >> 2, b & 3, b >> 2);
            }
            o.push_str("   </EdgesFlags>\n");
            let (s, n) = (p.first_portal_link() as usize, p.portal_links() as usize);
            if let Some(links) = m.portal_links.get(s..s + n).filter(|l| !l.is_empty()) {
                let l: Vec<String> = links.iter().map(u16::to_string).collect();
                let _ = writeln!(o, "   <Portals>{}</Portals>", l.join(" "));
            }
            o.push_str("  </Item>\n");
        }
        o.push_str(" </Polygons>\n");
    }
    if m.portals.is_empty() {
        o.push_str(" <Portals />\n");
    } else {
        o.push_str(" <Portals>\n");
        for p in &m.portals {
            o.push_str("  <Item>\n");
            let _ = writeln!(o, "   <Type value=\"{}\" />", p.kind);
            let _ = writeln!(o, "   <Angle value=\"{}\" />", angle_radians(p.angle));
            let _ = writeln!(o, "   <PolyFrom value=\"{}\" />", p.poly_from);
            let _ = writeln!(o, "   <PolyTo value=\"{}\" />", p.poly_to);
            v3(&mut o, "   ", "PositionFrom", p.from);
            v3(&mut o, "   ", "PositionTo", p.to);
            o.push_str("  </Item>\n");
        }
        o.push_str(" </Portals>\n");
    }
    if m.points.is_empty() {
        o.push_str(" <Points />\n");
    } else {
        o.push_str(" <Points>\n");
        for p in &m.points {
            o.push_str("  <Item>\n");
            let _ = writeln!(o, "   <Type value=\"{}\" />", p.kind);
            let _ = writeln!(o, "   <Angle value=\"{}\" />", angle_radians(p.angle));
            v3(&mut o, "   ", "Position", p.position);
            o.push_str("  </Item>\n");
        }
        o.push_str(" </Points>\n");
    }
    o.push_str("</NavMesh>\n");
    o
}

fn attr_v3(e: Option<&xml::Element<'_>>) -> [f32; 3] {
    let Some(e) = e else { return [0.; 3] };
    let f = |n: &str| e.attr_f32(n).unwrap_or(0.);
    [f("x"), f("y"), f("z")]
}

fn value<T: std::str::FromStr + Default>(e: &xml::Element<'_>, name: &str) -> T {
    e.child(name)
        .and_then(|c| c.attr("value"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_default()
}

/// `a:b, c:d` lines.
fn pairs(text: &str) -> Vec<[u32; 4]> {
    text.lines()
        .filter_map(|l| {
            let (x, y) = l.trim().split_once(',')?;
            let (a, b) = x.trim().split_once(':')?;
            let (c, d) = y.trim().split_once(':')?;
            let n = |s: &str| s.trim().parse::<u32>().ok();
            Some([n(a)?, n(b)?, n(c)?, n(d)?])
        })
        .collect()
}

/// A cell (or vehicle mesh) from CodeWalker's XML, as its "Import XML" reads it: polygons
/// take the file's area, and so do portals.
pub fn from_xml(src: &str) -> Result<NavMesh, String> {
    let root = xml::parse(src).ok_or("not XML")?;
    if !root.name.eq_ignore_ascii_case("NavMesh") {
        return Err(format!("<{}> where <NavMesh> was expected", root.name));
    }
    let flags = content_flags(root.child_text("ContentFlags").unwrap_or(""));
    let area: u32 = value(&root, "AreaID");
    let mut m = NavMesh::new(area, flags & VEHICLE != 0);
    m.content_flags = flags;
    m.min = attr_v3(root.child("BBMin"));
    m.max = attr_v3(root.child("BBMax"));
    m.size = attr_v3(root.child("BBSize"));
    if m.size == [0.; 3] {
        m.size = [m.max[0] - m.min[0], m.max[1] - m.min[1], m.max[2] - m.min[2]];
    }
    for it in root.child("Polygons").map(|p| p.children_named("Item")).into_iter().flatten() {
        let mut p = NavPoly { area: area as u16, ..Default::default() };
        let fb: Vec<u8> = it
            .child_text("Flags")
            .unwrap_or("")
            .split_whitespace()
            .filter_map(|s| s.parse().ok())
            .collect();
        set_flag_bytes(&mut p, &fb);
        let verts: Vec<[f32; 3]> = it
            .child_text("Vertices")
            .unwrap_or("")
            .lines()
            .filter_map(|l| {
                let c: Vec<f32> = l.split(',').filter_map(|s| s.trim().parse().ok()).collect();
                (c.len() == 3).then(|| [c[0], c[1], c[2]])
            })
            .collect();
        let edges = pairs(it.child_text("Edges").unwrap_or(""));
        let eflags = pairs(it.child_text("EdgesFlags").unwrap_or(""));
        p.first_index = m.indices.len() as u16;
        p.index_count = verts.len() as u16;
        for (k, v) in verts.iter().enumerate() {
            m.vertices.push(*v);
            m.indices.push((m.vertices.len() - 1) as u16);
            let mut e = edges.get(k).map_or(NavEdge::NONE, |e| NavEdge {
                area: [e[0] as u16, e[2] as u16],
                poly: [e[1] as u16, e[3] as u16],
                extra: [0; 2],
            });
            if let Some(f) = eflags.get(k) {
                e.extra = [(f[0] & 3 | f[1] << 2) as u16, (f[2] & 3 | f[3] << 2) as u16];
            }
            m.edges.push(e);
        }
        let links: Vec<u16> = it
            .child_text("Portals")
            .unwrap_or("")
            .split_whitespace()
            .filter_map(|s| s.parse().ok())
            .collect();
        let n = links.len().min(7) as u32;
        p.part_flags = (n << 12) | ((m.portal_links.len() as u32) << 15);
        m.portal_links.extend(&links[..n as usize]);
        m.polys.push(p);
    }
    for it in root.child("Portals").map(|p| p.children_named("Item")).into_iter().flatten() {
        let a = area & 0x3FFF;
        m.portals.push(NavPortal {
            kind: value(it, "Type"),
            angle: radians_angle(value(it, "Angle")),
            flags: 0,
            from: attr_v3(it.child("PositionFrom")),
            to: attr_v3(it.child("PositionTo")),
            poly_from: value(it, "PolyFrom"),
            poly_to: value(it, "PolyTo"),
            area_flags: a | a << 14,
        });
    }
    for it in root.child("Points").map(|p| p.children_named("Item")).into_iter().flatten() {
        m.points.push(NavPoint {
            kind: value(it, "Type"),
            angle: radians_angle(value(it, "Angle")),
            position: attr_v3(it.child("Position")),
        });
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_round_trip() {
        let a = athanor_formats::navmesh::area_of(20, 31);
        let c = athanor_formats::navmesh::cell_min(a);
        let mut m = NavMesh::new(a, false);
        let sq = |x: f32| {
            [[x, c[1], 1.], [x + 2., c[1], 1.], [x + 2., c[1] + 2., 2.], [x, c[1] + 2., 2.]]
        };
        let like =
            NavPoly { flags0: 0x84, flags1: 0x1_2345, flags2: 0x00AB_CDEF, ..Default::default() };
        m.add_poly(&sq(c[0] + 1.), Some(like));
        m.add_poly(&sq(c[0] + 3.), Some(like));
        m.edges[0].extra = [2 | 5 << 2, 4 << 2];
        m.points.push(NavPoint { position: [c[0] + 2., c[1] + 1., 1.5], angle: 128, kind: 3 });
        m.portals.push(NavPortal {
            kind: 2,
            angle: 64,
            from: [c[0] + 2., c[1] + 1., 1.],
            to: [c[0] + 4., c[1] + 1., 1.],
            poly_from: 0,
            poly_to: 1,
            area_flags: a | a << 14,
            ..Default::default()
        });
        m.portal_links = vec![0];
        m.polys[0].part_flags |= 1 << 12;
        m.update_content_flags();
        m.fit_height();
        let x = to_xml(&m);
        let b = from_xml(&x).unwrap();
        assert_eq!(b.area, a);
        assert_eq!(b.content_flags, m.content_flags);
        assert_eq!(b.polys.len(), 2);
        for (p, q) in b.polys.iter().zip(&m.polys) {
            assert_eq!(flag_bytes(p), flag_bytes(q));
            assert_eq!(b.poly_edges(p), m.poly_edges(q));
            let (v, w): (Vec<_>, Vec<_>) =
                (b.poly_vertices(p).collect(), m.poly_vertices(q).collect());
            assert_eq!(v, w);
        }
        assert_eq!(b.polys[0].portal_links(), 1);
        assert_eq!(b.portal_links, vec![0]);
        assert_eq!(b.points, m.points);
        assert_eq!(b.portals, m.portals);
        assert_eq!((b.min, b.max, b.size), (m.min, m.max, m.size));
        // And the XML of what was read is the same XML.
        assert_eq!(to_xml(&b), x);
    }
}
