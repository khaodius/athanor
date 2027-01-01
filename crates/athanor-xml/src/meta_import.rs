//! XML to resource meta (`.ymap`, `.ytyp`, `.ymt`), as CodeWalker's `XmlMeta.GetMeta` builds
//! one: the root element names the root structure, each child element fills the field of the
//! same name by the field's type, arrays become blocks of their own, and the file carries the
//! infos of every structure and enum it holds.

use std::collections::HashMap;

use athanor_formats::meta::{Field, FieldType};
use athanor_formats::meta_write::{BYTE, FLOAT, HASH, MetaWriter, Schema, UINT, write_array};

use crate::Error;
use crate::dom::{Node, parse_f32, parse_u32};
use crate::names::hash_of;

const ARRAYINFO: u32 = 0x100;
const USHORT: u32 = 0x13;
const VECTOR4: u32 = 0x33;
const COLOR: u32 = athanor_crypto::hash::joaat(b"color");

struct Cx<'s> {
    schema: &'s Schema,
    w: MetaWriter,
    missing: Vec<u32>,
}

fn put(d: &mut [u8], at: usize, b: &[u8]) {
    if let Some(s) = d.get_mut(at..at + b.len()) {
        s.copy_from_slice(b);
    }
}

fn split_ws(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| c.is_whitespace()).filter(|t| !t.is_empty())
}

impl Cx<'_> {
    /// One structure's bytes, its arrays and strings added to the writer.
    fn traverse(&mut self, node: &Node<'_>, ty: u32) -> Option<Vec<u8>> {
        let Some(def) = self.schema.structs.get(&ty) else {
            if !self.missing.contains(&ty) {
                self.missing.push(ty);
            }
            return None;
        };
        let mut data = vec![0u8; def.size as usize];
        // Children by name hash, first one wins as in CodeWalker.
        let mut kids: HashMap<u32, &Node<'_>> = HashMap::with_capacity(node.children.len());
        for c in &node.children {
            kids.entry(hash_of(c.name)).or_insert(c);
        }
        let mut arr: Option<Field> = None;
        for e in def.fields.clone() {
            if e.name == ARRAYINFO {
                arr = Some(e);
                continue;
            }
            let Some(c) = kids.get(&e.name).copied() else { continue };
            let at = e.offset as usize;
            match e.ty {
                FieldType::Array => {
                    if let Some(a) = arr {
                        self.array(c, &a, &mut data, at);
                    }
                }
                FieldType::ArrayOfBytes => {
                    bytes_field(c, arr.map(|a| a.ty), &mut data, at, e.ref_key as usize)
                }
                FieldType::ArrayOfChars => {
                    let t = c.text.as_bytes();
                    let n = t.len().min(e.ref_key as usize);
                    put(&mut data, at, &t[..n]);
                }
                FieldType::Boolean => {
                    put(&mut data, at, &[(c.attr("value").unwrap_or("") != "false") as u8]);
                }
                FieldType::ByteEnum | FieldType::UnsignedByte => {
                    put(&mut data, at, &[parse_u32(c.attr("value").unwrap_or("0")) as u8])
                }
                FieldType::SignedByte => put(
                    &mut data,
                    at,
                    &[c.attr("value").unwrap_or("0").trim().parse::<i8>().unwrap_or(0) as u8],
                ),
                FieldType::CharPointer => {
                    if !c.text.is_empty() {
                        let p = self.w.add_string(&c.text);
                        put(&mut data, at, &p.to_le_bytes());
                        let n = c.text.len() as u16;
                        put(&mut data, at + 8, &n.to_le_bytes());
                        put(&mut data, at + 10, &n.to_le_bytes());
                    }
                }
                FieldType::DataBlockPointer => {
                    let bytes: Vec<u8> =
                        split_ws(&c.text).filter_map(|t| u8::from_str_radix(t, 16).ok()).collect();
                    let p = self.w.add_block(BYTE, &bytes);
                    put(&mut data, at, &p.to_le_bytes());
                }
                FieldType::Float => {
                    put(&mut data, at, &parse_f32(c.attr("value").unwrap_or("0")).to_le_bytes())
                }
                FieldType::FloatXyz | FieldType::FloatXyzw => {
                    let n = if e.ty == FieldType::FloatXyz { 3 } else { 4 };
                    for (i, k) in ["x", "y", "z", "w"].iter().take(n).enumerate() {
                        put(
                            &mut data,
                            at + i * 4,
                            &parse_f32(c.attr(k).unwrap_or("0")).to_le_bytes(),
                        );
                    }
                }
                FieldType::Hash => put(&mut data, at, &hash_of(&c.text).to_le_bytes()),
                FieldType::IntEnum | FieldType::IntFlags1 | FieldType::IntFlags2 => {
                    let v = self.enum_int(e.ref_key, &c.text, e.ty);
                    put(&mut data, at, &v.to_le_bytes());
                }
                FieldType::ShortFlags => {
                    let v = self.enum_int(e.ref_key, &c.text, e.ty) as i16;
                    put(&mut data, at, &v.to_le_bytes());
                }
                FieldType::SignedInt => {
                    let v = c.attr("value").unwrap_or("0").trim();
                    put(
                        &mut data,
                        at,
                        &v.parse::<i32>().unwrap_or(parse_u32(v) as i32).to_le_bytes(),
                    )
                }
                FieldType::SignedShort => {
                    let v = c.attr("value").unwrap_or("0").trim().parse::<i16>().unwrap_or(0);
                    put(&mut data, at, &v.to_le_bytes())
                }
                FieldType::UnsignedInt => {
                    let s = c.attr("value").unwrap_or("0").trim();
                    let v = if e.name == COLOR {
                        u32::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16)
                            .unwrap_or(0)
                    } else {
                        parse_u32(s)
                    };
                    put(&mut data, at, &v.to_le_bytes());
                }
                FieldType::UnsignedShort => put(
                    &mut data,
                    at,
                    &(parse_u32(c.attr("value").unwrap_or("0")) as u16).to_le_bytes(),
                ),
                FieldType::Structure => {
                    if let Some(s) = self.traverse(c, e.ref_key) {
                        put(&mut data, at, &s);
                    }
                }
                FieldType::StructurePointer | FieldType::Unknown(_) => {}
            }
        }
        Some(data)
    }

    fn array(&mut self, node: &Node<'_>, a: &Field, data: &mut [u8], at: usize) {
        let (ptr, count) = match a.ty {
            FieldType::Structure => {
                let mut all = Vec::new();
                let mut n = 0;
                for c in &node.children {
                    if let Some(s) = self.traverse(c, a.ref_key) {
                        all.extend_from_slice(&s);
                        n += 1;
                    }
                }
                if n == 0 {
                    return write_array(data, at, 0, 0);
                }
                (self.w.add(a.ref_key, &all), n)
            }
            FieldType::StructurePointer => {
                let mut ptrs = Vec::new();
                for c in &node.children {
                    let ty = hash_of(c.attr("type").unwrap_or(""));
                    if let Some(s) = self.traverse(c, ty) {
                        ptrs.push(self.w.add(ty, &s));
                    }
                }
                if ptrs.is_empty() {
                    return write_array(data, at, 0, 0);
                }
                (self.w.add_pointers(&ptrs), ptrs.len())
            }
            FieldType::UnsignedInt => {
                let v: Vec<u8> =
                    split_ws(&node.text).flat_map(|t| parse_u32(t).to_le_bytes()).collect();
                self.raw(UINT, v, 4)
            }
            FieldType::UnsignedShort => {
                let v: Vec<u8> = split_ws(&node.text)
                    .flat_map(|t| (parse_u32(t) as u16).to_le_bytes())
                    .collect();
                self.raw(USHORT, v, 2)
            }
            FieldType::UnsignedByte => {
                let v: Vec<u8> = split_ws(&node.text).map(|t| parse_u32(t) as u8).collect();
                self.raw(BYTE, v, 1)
            }
            FieldType::Float => {
                let v: Vec<u8> =
                    split_ws(&node.text).flat_map(|t| parse_f32(t).to_le_bytes()).collect();
                self.raw(FLOAT, v, 4)
            }
            FieldType::FloatXyz => {
                let mut v = Vec::new();
                let items: Vec<&Node<'_>> = node.all("Item").collect();
                if !items.is_empty() {
                    for it in items {
                        let p: Vec<f32> = it.text.split(',').map(parse_f32).collect();
                        if p.len() >= 3 {
                            for k in 0..4 {
                                v.extend_from_slice(
                                    &p.get(k).copied().unwrap_or(0.0).to_le_bytes(),
                                );
                            }
                        }
                    }
                } else {
                    for line in node.text.lines() {
                        let p: Vec<f32> = split_ws(line).map(parse_f32).collect();
                        if p.len() >= 3 {
                            for k in 0..3 {
                                v.extend_from_slice(&p[k].to_le_bytes());
                            }
                            v.extend_from_slice(&0f32.to_le_bytes());
                        }
                    }
                }
                self.raw(VECTOR4, v, 16)
            }
            FieldType::Hash => {
                let v: Vec<u8> =
                    node.children.iter().flat_map(|c| hash_of(&c.text).to_le_bytes()).collect();
                self.raw(HASH, v, 4)
            }
            _ => return,
        };
        write_array(data, at, ptr, count);
    }

    fn raw(&mut self, ty: u32, v: Vec<u8>, size: usize) -> (u32, usize) {
        if v.is_empty() {
            return (0, 0);
        }
        (self.w.add(ty, &v), v.len() / size)
    }

    fn enum_int(&self, key: u32, s: &str, ty: FieldType) -> i32 {
        let s = s.trim();
        if let Ok(v) = s.parse::<i32>() {
            return v;
        }
        let Some(e) = self.schema.enums.get(&key) else { return 0 };
        let find = |n: &str| {
            let h = hash_of(n.trim());
            e.entries.iter().find(|(name, _)| *name == h).map(|(_, v)| *v)
        };
        if matches!(ty, FieldType::IntFlags1 | FieldType::IntFlags2) {
            s.split([',', ' ', '\t', '\r', '\n'])
                .filter(|t| !t.is_empty())
                .filter_map(find)
                .fold(0i32, |acc, bit| acc.wrapping_add(1i32.wrapping_shl(bit as u32)))
        } else {
            find(s).unwrap_or(0)
        }
    }
}

/// `ArrayOfBytes`: hex pairs, or a space-separated list of the element type.
fn bytes_field(c: &Node<'_>, ety: Option<FieldType>, data: &mut [u8], at: usize, len: usize) {
    let t = c.text.trim();
    let mut o = at;
    let mut emit = |b: &[u8], data: &mut [u8]| {
        put(data, o, b);
        o += b.len();
    };
    match ety {
        Some(FieldType::SignedByte) => {
            split_ws(t).take(len).for_each(|v| emit(&[v.parse::<i8>().unwrap_or(0) as u8], data))
        }
        Some(FieldType::UnsignedByte) => {
            split_ws(t).take(len).for_each(|v| emit(&[v.parse::<u8>().unwrap_or(0)], data))
        }
        Some(FieldType::SignedShort) => split_ws(t)
            .take(len)
            .for_each(|v| emit(&v.parse::<i16>().unwrap_or(0).to_le_bytes(), data)),
        Some(FieldType::UnsignedShort) => split_ws(t)
            .take(len)
            .for_each(|v| emit(&v.parse::<u16>().unwrap_or(0).to_le_bytes(), data)),
        Some(FieldType::SignedInt) => split_ws(t)
            .take(len)
            .for_each(|v| emit(&v.parse::<i32>().unwrap_or(0).to_le_bytes(), data)),
        Some(FieldType::UnsignedInt) => split_ws(t)
            .take(len)
            .for_each(|v| emit(&v.parse::<u32>().unwrap_or(0).to_le_bytes(), data)),
        Some(FieldType::Float) => {
            split_ws(t).take(len).for_each(|v| emit(&parse_f32(v).to_le_bytes(), data))
        }
        _ => {
            let b = t.as_bytes();
            for i in 0..(b.len() / 2).min(len) {
                let s = std::str::from_utf8(&b[i * 2..i * 2 + 2]).unwrap_or("00");
                emit(&[u8::from_str_radix(s, 16).unwrap_or(0)], data);
            }
        }
    }
}

/// A meta resource (`RSC7` version 2) from CodeWalker meta XML. `extra` adds infos for types the
/// built-in list lacks, usually absorbed from the game's own files.
pub fn xml_to_meta(xml: &str, extra: Option<&Schema>) -> Result<Vec<u8>, Error> {
    let root = crate::dom::parse(xml)?;
    let schema = crate::schema::with(extra);
    node_to_meta(&root, &schema)
}

/// As [`xml_to_meta`] from a parsed root element.
pub fn node_to_meta(root: &Node<'_>, schema: &Schema) -> Result<Vec<u8>, Error> {
    let ty = hash_of(root.name);
    let size = schema.size_of(ty).ok_or_else(|| Error::UnknownType(root.name.to_string()))?;
    let mut cx = Cx { schema, w: MetaWriter::new(ty, size), missing: Vec::new() };
    let data = cx.traverse(root, ty).ok_or_else(|| Error::UnknownType(root.name.to_string()))?;
    if let Some(&m) = cx.missing.first() {
        return Err(Error::UnknownType(crate::names::hash_str(m).into_owned()));
    }
    cx.w.set_root(&data);
    Ok(cx.w.finish(schema, root.attr("name").unwrap_or("")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use athanor_formats::Resource;
    use athanor_formats::meta::Meta;

    const YMAP: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<CMapData name="test_map">
 <name>test_map</name>
 <parent />
 <flags value="2" />
 <contentFlags value="65" />
 <streamingExtentsMin x="-10" y="-20.5" z="0" />
 <streamingExtentsMax x="10" y="20.5" z="30" />
 <entitiesExtentsMin x="-1" y="-2" z="-3" />
 <entitiesExtentsMax x="1" y="2" z="3" />
 <entities>
  <Item type="CEntityDef">
   <archetypeName>prop_bench_01a</archetypeName>
   <flags value="1572864" />
   <guid value="12345" />
   <position x="1.5" y="2.25" z="3" />
   <rotation x="0" y="0" z="0.70710677" w="0.70710677" />
   <scaleXY value="1" />
   <scaleZ value="1" />
   <parentIndex value="-1" />
   <lodDist value="100" />
   <childLodDist value="0" />
   <lodLevel>LODTYPES_DEPTH_ORPHANHD</lodLevel>
   <numChildren value="0" />
   <priorityLevel>PRI_REQUIRED</priorityLevel>
   <extensions />
   <ambientOcclusionMultiplier value="255" />
   <artificialAmbientOcclusion value="255" />
   <tintValue value="0" />
  </Item>
 </entities>
 <physicsDictionaries>
  <Item>v_bench</Item>
 </physicsDictionaries>
 <carGenerators itemType="CCarGen">
  <Item>
   <position x="5" y="6" z="7" />
   <orientX value="1" />
   <orientY value="0" />
   <perpendicularLength value="2.5" />
   <carModel>adder</carModel>
   <flags value="3680" />
   <bodyColorRemap1 value="-1" />
   <bodyColorRemap2 value="-1" />
   <bodyColorRemap3 value="-1" />
   <bodyColorRemap4 value="-1" />
   <popGroup />
   <livery value="-1" />
  </Item>
 </carGenerators>
</CMapData>
"#;

    #[test]
    fn ymap_round_trips_through_codewalker_xml() {
        crate::names::add_names(["v_bench", "prop_bench_01a", "adder"]);
        let file = xml_to_meta(YMAP, None).expect("import");
        let res = Resource::from_file(&file).unwrap();
        let m = Meta::new(&res);
        assert_eq!(m.name(), "test_map");
        let map = athanor_formats::map::MapData::from_ymap(&res).expect("reads as a map");
        let ents: Vec<_> = map.entities().collect();
        assert_eq!(ents.len(), 1);
        assert_eq!(ents[0].archetype(), athanor_crypto::hash::joaat(b"prop_bench_01a"));
        let xml = crate::meta_to_xml(&m).unwrap();
        for want in [
            "<CMapData name=\"test_map\">",
            "  <Item type=\"CEntityDef\">",
            "   <position x=\"1.5\" y=\"2.25\" z=\"3\" />",
            "   <lodLevel>LODTYPES_DEPTH_ORPHANHD</lodLevel>",
            "   <parentIndex value=\"-1\" />",
            "  <Item>v_bench</Item>",
            "   <archetypeName>prop_bench_01a</archetypeName>",
            " <carGenerators itemType=\"CCarGen\">",
            "   <perpendicularLength value=\"2.5\" />",
        ] {
            assert!(xml.contains(want), "missing {want:?} in\n{xml}");
        }
        // Exporting what was imported and importing again gives the same file.
        let again = xml_to_meta(&xml, None).unwrap();
        let r2 = Resource::from_file(&again).unwrap();
        assert_eq!(crate::meta_to_xml(&Meta::new(&r2)).unwrap(), xml);
    }
}
