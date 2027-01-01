//! Path nodes (`.ynd`) as CodeWalker's XML (`YndXml`, `XmlYnd`): nodes with their links,
//! junctions with their height maps, and junction references. Import writes the structures as
//! given, as CodeWalker does (it does not rebuild them on save after an XML import).

use athanor_formats::builder::Builder;
use athanor_formats::res::Block;

use crate::Error;
use crate::dom::{Node, parse_f32};
use crate::drawable_import::{put_u16, put_u32};
use crate::names::hash_str;
use crate::writer::{Xml, fl};

pub const YND_VERSION: u32 = 1;

fn write_node(x: &mut Xml, n: usize, nd: Block<'_>, links: Option<Block<'_>>) {
    let p = [nd.i16(0x1C) as f32 / 4.0, nd.i16(0x1E) as f32 / 4.0, nd.i16(0x22) as f32 / 32.0];
    let lcf = nd.u8(0x25);
    let (count, unk) = ((lcf >> 3) as usize, lcf & 7);
    x.value(n, "AreaID", nd.u16(0x10));
    x.value(n, "NodeID", nd.u16(0x12));
    x.string(n, "StreetName", &hash_str(nd.u32(0x14)));
    x.self_closing(
        n,
        &format!("Position x=\"{}\" y=\"{}\" z=\"{}\"", fl(p[0]), fl(p[1]), fl(p[2])),
    );
    x.value(n, "Flags0", nd.u8(0x20));
    x.value(n, "Flags1", nd.u8(0x21));
    x.value(n, "Flags2", nd.u8(0x24));
    x.value(n, "Flags3", nd.u8(0x26));
    x.value(n, "Flags4", nd.u8(0x27));
    x.value(n, "Flags5", unk);
    let first = nd.u16(0x1A) as usize;
    match links.filter(|_| count > 0) {
        Some(l) => {
            x.open(n, "Links");
            for i in 0..count {
                let k = l.offset((first + i) * 8);
                x.open(n + 1, "Item");
                x.value(n + 2, "ToAreaID", k.u16(0));
                x.value(n + 2, "ToNodeID", k.u16(2));
                x.value(n + 2, "Flags0", k.u8(4));
                x.value(n + 2, "Flags1", k.u8(5));
                x.value(n + 2, "Flags2", k.u8(6));
                x.value(n + 2, "LinkLength", k.u8(7));
                x.close(n + 1, "Item");
            }
            x.close(n, "Links");
        }
        None => x.self_closing(n, "Links"),
    }
}

/// A `.ynd` as CodeWalker's `YndXml.GetXml` writes it.
pub fn ynd_to_xml(file: &[u8]) -> Result<String, Error> {
    let res = athanor_formats::Resource::from_file(file)?;
    let r = res.root();
    let mut x = Xml::new();
    x.open(0, "NodeDictionary");
    x.value(1, "VehicleNodeCount", r.u32(0x1C));
    x.value(1, "PedNodeCount", r.u32(0x20));
    let nc = r.u32(0x18) as usize;
    let links = r.deref(0x28);
    match r.deref(0x10).filter(|_| nc > 0) {
        Some(nodes) => {
            x.open(1, "Nodes");
            for i in 0..nc {
                x.open(2, "Item");
                write_node(&mut x, 3, nodes.offset(i * 40), links);
                x.close(2, "Item");
            }
            x.close(1, "Nodes");
        }
        None => x.self_closing(1, "Nodes"),
    }
    let jc = r.u32(0x60) as usize;
    let hm = r.deref(0x40);
    match r.deref(0x38).filter(|_| jc > 0) {
        Some(js) => {
            x.open(1, "Junctions");
            for i in 0..jc {
                let j = js.offset(i * 12);
                let (dx, dy) = (j.u8(10) as usize, j.u8(11) as usize);
                x.open(2, "Item");
                x.self_closing(
                    3,
                    &format!(
                        "Position x=\"{}\" y=\"{}\"",
                        fl(j.i16(2) as f32 / 4.0),
                        fl(j.i16(4) as f32 / 4.0)
                    ),
                );
                x.value(3, "MinZ", fl(j.i16(6) as f32 / 32.0));
                x.value(3, "MaxZ", fl(j.i16(0) as f32 / 32.0));
                x.value(3, "SizeX", dx);
                x.value(3, "SizeY", dy);
                let data = hm.map_or(&[][..], |h| h.slice(j.u16(8) as usize, dx * dy));
                x.raw_array(3, "Heightmap", data, |b| format!("{b:02X}"), dx.max(1));
                x.close(2, "Item");
            }
            x.close(1, "Junctions");
        }
        None => x.self_closing(1, "Junctions"),
    }
    let rc = r.u16(0x5A) as usize;
    match r.deref(0x50).filter(|_| rc > 0) {
        Some(refs) => {
            x.open(1, "JunctionRefs");
            for i in 0..rc {
                let k = refs.offset(i * 8);
                x.open(2, "Item");
                x.value(3, "AreaID", k.u16(0));
                x.value(3, "NodeID", k.u16(2));
                x.value(3, "JunctionID", k.u16(4));
                x.value(3, "Unk0", k.u16(6));
                x.close(2, "Item");
            }
            x.close(1, "JunctionRefs");
        }
        None => x.self_closing(1, "JunctionRefs"),
    }
    x.close(0, "NodeDictionary");
    Ok(x.finish())
}

/// `XmlYnd.GetTextHash`: `hash_` and hex, or the text's hash.
fn text_hash(s: &str) -> u32 {
    let s = s.trim();
    if s.is_empty() {
        return 0;
    }
    match s.strip_prefix("hash_") {
        Some(h) => u32::from_str_radix(h, 16).unwrap_or(0),
        None => athanor_crypto::hash::joaat(s.as_bytes()),
    }
}

/// A `.ynd` from CodeWalker's XML.
pub fn xml_to_ynd(xml: &str) -> Result<Vec<u8>, Error> {
    let doc = crate::dom::parse(xml)?;
    let mut nodes: Vec<u8> = Vec::new();
    let mut links: Vec<u8> = Vec::new();
    let mut juncs: Vec<u8> = Vec::new();
    let mut heights: Vec<u8> = Vec::new();
    let mut refs: Vec<u8> = Vec::new();
    let items = |name: &str| -> Vec<&Node<'_>> {
        doc.child(name).map(|c| c.all("Item").collect()).unwrap_or_default()
    };
    for it in items("Nodes") {
        let mut d = [0u8; 40];
        put_u16(&mut d, 0x10, it.value_u32("AreaID") as u16);
        put_u16(&mut d, 0x12, it.value_u32("NodeID") as u16);
        put_u32(&mut d, 0x14, text_hash(it.text_of("StreetName")));
        put_u16(&mut d, 0x1A, (links.len() / 8) as u16);
        let p = it.xyz("Position");
        put_u16(&mut d, 0x1C, (p[0] * 4.0) as i16 as u16);
        put_u16(&mut d, 0x1E, (p[1] * 4.0) as i16 as u16);
        put_u16(&mut d, 0x22, (p[2] * 32.0) as i16 as u16);
        d[0x20] = it.value_u32("Flags0") as u8;
        d[0x21] = it.value_u32("Flags1") as u8;
        d[0x24] = it.value_u32("Flags2") as u8;
        d[0x26] = it.value_u32("Flags3") as u8;
        d[0x27] = it.value_u32("Flags4") as u8;
        let unk = it.value_u32("Flags5") as u8 & 7;
        let mut count = 0u8;
        for l in it.child("Links").map(|c| c.all("Item").collect::<Vec<_>>()).unwrap_or_default() {
            let mut k = [0u8; 8];
            put_u16(&mut k, 0, l.value_u32("ToAreaID") as u16);
            put_u16(&mut k, 2, l.value_u32("ToNodeID") as u16);
            k[4] = l.value_u32("Flags0") as u8;
            k[5] = l.value_u32("Flags1") as u8;
            k[6] = l.value_u32("Flags2") as u8;
            k[7] = l.value_u32("LinkLength") as u8;
            links.extend_from_slice(&k);
            count = count.wrapping_add(1);
        }
        d[0x25] = (count << 3).wrapping_add(unk);
        nodes.extend_from_slice(&d);
    }
    for it in items("Junctions") {
        let mut d = [0u8; 12];
        let (px, py) = it.child("Position").map_or((0.0, 0.0), |c| {
            (c.attr("x").map_or(0.0, parse_f32), c.attr("y").map_or(0.0, parse_f32))
        });
        put_u16(&mut d, 0, (it.value_f32("MaxZ") * 32.0) as i16 as u16);
        put_u16(&mut d, 2, (px * 4.0) as i16 as u16);
        put_u16(&mut d, 4, (py * 4.0) as i16 as u16);
        put_u16(&mut d, 6, (it.value_f32("MinZ") * 32.0) as i16 as u16);
        put_u16(&mut d, 8, heights.len() as u16);
        d[10] = it.value_u32("SizeX") as u8;
        d[11] = it.value_u32("SizeY") as u8;
        if let Some(h) = it.child("Heightmap") {
            heights.extend(
                h.text.split_ascii_whitespace().map(|s| u8::from_str_radix(s, 16).unwrap_or(0)),
            );
        }
        juncs.extend_from_slice(&d);
    }
    for it in items("JunctionRefs") {
        let mut d = [0u8; 8];
        put_u16(&mut d, 0, it.value_u32("AreaID") as u16);
        put_u16(&mut d, 2, it.value_u32("NodeID") as u16);
        put_u16(&mut d, 4, it.value_u32("JunctionID") as u16);
        put_u16(&mut d, 6, it.value_u32("Unk0") as u16);
        refs.extend_from_slice(&d);
    }

    let mut b = Builder::new();
    let mut root = vec![0u8; 0x70];
    put_u32(&mut root, 4, 1);
    put_u32(&mut root, 0x18, (nodes.len() / 40) as u32);
    put_u32(&mut root, 0x1C, doc.value_u32("VehicleNodeCount"));
    put_u32(&mut root, 0x20, doc.value_u32("PedNodeCount"));
    put_u32(&mut root, 0x30, (links.len() / 8) as u32);
    put_u32(&mut root, 0x48, 1);
    put_u16(&mut root, 0x58, (refs.len() / 8) as u16);
    put_u16(&mut root, 0x5A, (refs.len() / 8) as u16);
    put_u32(&mut root, 0x60, (juncs.len() / 12) as u32);
    put_u32(&mut root, 0x64, heights.len() as u32);
    let rid = b.system(root);
    for (data, at) in [(nodes, 0x10), (links, 0x28), (juncs, 0x38), (heights, 0x40), (refs, 0x50)] {
        if !data.is_empty() {
            let id = b.system(data);
            b.ptr(rid, at, id, 0);
        }
    }
    Ok(b.build(YND_VERSION, true)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r
<NodeDictionary>\r
 <VehicleNodeCount value=\"2\" />\r
 <PedNodeCount value=\"0\" />\r
 <Nodes>\r
  <Item>\r
   <AreaID value=\"400\" />\r
   <NodeID value=\"0\" />\r
   <StreetName>hash_1234ABCD</StreetName>\r
   <Position x=\"-100.25\" y=\"200.5\" z=\"30.125\" />\r
   <Flags0 value=\"2\" />\r
   <Flags1 value=\"0\" />\r
   <Flags2 value=\"128\" />\r
   <Flags3 value=\"64\" />\r
   <Flags4 value=\"0\" />\r
   <Flags5 value=\"1\" />\r
   <Links>\r
    <Item>\r
     <ToAreaID value=\"400\" />\r
     <ToNodeID value=\"1\" />\r
     <Flags0 value=\"0\" />\r
     <Flags1 value=\"0\" />\r
     <Flags2 value=\"9\" />\r
     <LinkLength value=\"12\" />\r
    </Item>\r
   </Links>\r
  </Item>\r
  <Item>\r
   <AreaID value=\"400\" />\r
   <NodeID value=\"1\" />\r
   <StreetName />\r
   <Position x=\"-90\" y=\"200\" z=\"30\" />\r
   <Flags0 value=\"0\" />\r
   <Flags1 value=\"0\" />\r
   <Flags2 value=\"0\" />\r
   <Flags3 value=\"0\" />\r
   <Flags4 value=\"0\" />\r
   <Flags5 value=\"0\" />\r
   <Links />\r
  </Item>\r
 </Nodes>\r
 <Junctions>\r
  <Item>\r
   <Position x=\"-100\" y=\"200\" />\r
   <MinZ value=\"29\" />\r
   <MaxZ value=\"31.5\" />\r
   <SizeX value=\"2\" />\r
   <SizeY value=\"2\" />\r
   <Heightmap>\r
    0A FF\r
    10 20\r
   </Heightmap>\r
  </Item>\r
 </Junctions>\r
 <JunctionRefs>\r
  <Item>\r
   <AreaID value=\"400\" />\r
   <NodeID value=\"0\" />\r
   <JunctionID value=\"0\" />\r
   <Unk0 value=\"0\" />\r
  </Item>\r
 </JunctionRefs>\r
</NodeDictionary>\r
";

    #[test]
    fn ynd_round_trip() {
        let ynd = xml_to_ynd(XML).unwrap();
        assert_eq!(ynd_to_xml(&ynd).unwrap(), XML);
        let res = athanor_formats::Resource::from_file(&ynd).unwrap();
        let d = athanor_formats::nodes::NodeDictionary::from_ynd(&res);
        assert_eq!(d.nodes.len(), 2);
        assert_eq!(d.links.len(), 1);
    }
}
