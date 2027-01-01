//! Resource meta (`.ymap`, `.ytyp`, `.ymt` and the other `RSC` meta files) to XML, written the
//! way CodeWalker's `MetaXml.GetXml` writes it, so the files open in CodeWalker and its own XML
//! imports back through [`meta_import`](crate::meta_import). The walk is driven by the infos the
//! file carries.

use athanor_formats::meta::{Field, FieldType, Meta};

use crate::names::hash_str;
use crate::writer::{Xml, escape, fl, v4};

const ARRAYINFO: u32 = 0x100;
const MAX_DEPTH: usize = 64;
const COLOR: u32 = athanor_crypto::hash::joaat(b"color");

fn le8(d: &[u8], at: usize) -> u8 {
    d.get(at).copied().unwrap_or(0)
}
fn le16(d: &[u8], at: usize) -> u16 {
    d.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}
fn le32(d: &[u8], at: usize) -> u32 {
    d.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}
fn lef(d: &[u8], at: usize) -> f32 {
    f32::from_bits(le32(d, at))
}

/// Packed pointer: one-based block id in the low 12 bits, byte offset in the next 20.
fn split_ptr(p: u32) -> (usize, usize) {
    ((p & 0xFFF) as usize, ((p >> 12) & 0xF_FFFF) as usize)
}

#[derive(Clone, Copy)]
enum Tag {
    None,
    Structure,
    Item,
    ItemAndType,
}

struct Cx<'m, 'r> {
    meta: &'m Meta<'r>,
    x: Xml,
}

impl<'r> Cx<'_, 'r> {
    /// One-based block id to its type and bytes.
    fn block(&self, id: usize) -> Option<(u32, &'r [u8])> {
        self.meta.block(id.checked_sub(1)?)
    }

    fn enum_str(&self, f: &Field, v: i32) -> String {
        let Some(e) = self.meta.enum_info(f.ref_key) else { return v.to_string() };
        if matches!(f.ty, FieldType::IntFlags1 | FieldType::IntFlags2) {
            let mut s = String::new();
            for (name, bit) in e.entries() {
                if (0..32).contains(&bit) && (v as u32) & (1u32 << bit) != 0 {
                    if !s.is_empty() {
                        s.push_str(", ");
                    }
                    s.push_str(&hash_str(name));
                }
            }
            s
        } else {
            e.entries().find(|&(_, x)| x == v).map_or(v.to_string(), |(n, _)| hash_str(n).into())
        }
    }

    /// Elements of a raw array starting at packed pointer `p`, read across blocks when one ends.
    fn raw<T>(
        &self,
        p: u32,
        count: usize,
        size: usize,
        read: impl Fn(&[u8], usize) -> T,
    ) -> Vec<T> {
        let (mut bid, mut off) = split_ptr(p);
        let mut v = Vec::with_capacity(count);
        while v.len() < count {
            let Some((_, b)) = self.block(bid) else { break };
            if off + size > b.len() {
                bid += 1;
                off = 0;
                continue;
            }
            v.push(read(b, off));
            off += size;
        }
        v
    }

    fn node(
        &mut self,
        n: usize,
        bid: usize,
        off: usize,
        tag: Tag,
        sname: u32,
        meta_name: &str,
        depth: usize,
    ) {
        let Some((bname, data)) = self.block(bid) else {
            self.x.error(n, &format!("Couldn't find block {bid}!"));
            return;
        };
        if depth > MAX_DEPTH {
            self.x.error(n, "Nested too deep!");
            return;
        }
        let sname = if sname == 0 { bname } else { sname };
        let name = hash_str(sname).into_owned();
        let Some(info) = self.meta.struct_info(sname) else {
            self.x.error(n, &format!("Couldn't find structure info {name}!"));
            return;
        };
        match tag {
            Tag::None => {}
            Tag::Structure => self.x.open_named(n, &name, meta_name),
            Tag::Item => self.x.open(n, "Item"),
            Tag::ItemAndType => self.x.open(n, &format!("Item type=\"{name}\"")),
        }
        let c = n + 1;
        let mut arr = Field {
            name: 0,
            offset: 0,
            ty: FieldType::Unknown(0),
            sub: 0,
            ref_index: 0,
            ref_key: 0,
        };
        for e in info.fields() {
            if e.name == ARRAYINFO {
                arr = e;
                continue;
            }
            let en = hash_str(e.name).into_owned();
            let at = off + e.offset as usize;
            match e.ty {
                FieldType::Array => self.array(c, data, &arr, &en, at, depth),
                FieldType::ArrayOfBytes => self.bytes(c, data, &e, &arr, &en, at),
                FieldType::ArrayOfChars => {
                    let b = data.get(at..(at + e.ref_key as usize).min(data.len())).unwrap_or(&[]);
                    let end = b.iter().position(|&x| x == 0).unwrap_or(b.len());
                    let s: String = b[..end].iter().map(|&c| c as char).collect();
                    self.x.open_inline(c, &en);
                    self.x.s.push_str(&escape(&s));
                    self.x.close(0, &en);
                }
                FieldType::Boolean => {
                    self.x.value(c, &en, if le8(data, at) != 0 { "true" } else { "false" })
                }
                FieldType::ByteEnum => self.x.value(c, &en, le8(data, at)),
                FieldType::CharPointer => {
                    let (pb, po) = split_ptr(le32(data, at));
                    let len = le16(data, at + 8) as usize;
                    let s = self
                        .block(pb)
                        .and_then(|(_, b)| b.get(po..(po + len).min(b.len())))
                        .map(|s| {
                            let e = s.iter().position(|&c| c == 0).unwrap_or(s.len());
                            String::from_utf8_lossy(&s[..e]).into_owned()
                        })
                        .unwrap_or_default();
                    self.x.one_line(c, &en, &escape(&s));
                }
                FieldType::DataBlockPointer => {
                    let (pb, _) = split_ptr(le32(data, at));
                    let bytes = self.block(pb).map(|b| b.1).unwrap_or(&[]);
                    self.x.raw_array(c, &en, bytes, |b| format!("{b:02X}"), 32);
                }
                FieldType::Float => self.x.value(c, &en, fl(lef(data, at))),
                FieldType::FloatXyz => self.x.self_closing(
                    c,
                    &format!(
                        "{en} x=\"{}\" y=\"{}\" z=\"{}\"",
                        fl(lef(data, at)),
                        fl(lef(data, at + 4)),
                        fl(lef(data, at + 8))
                    ),
                ),
                FieldType::FloatXyzw => self.x.self_closing(
                    c,
                    &format!(
                        "{en} x=\"{}\" y=\"{}\" z=\"{}\" w=\"{}\"",
                        fl(lef(data, at)),
                        fl(lef(data, at + 4)),
                        fl(lef(data, at + 8)),
                        fl(lef(data, at + 12))
                    ),
                ),
                FieldType::Hash => self.x.string(c, &en, &escape(&hash_str(le32(data, at)))),
                FieldType::IntEnum | FieldType::IntFlags1 | FieldType::IntFlags2 => {
                    let s = self.enum_str(&e, le32(data, at) as i32);
                    self.x.string(c, &en, &s);
                }
                FieldType::ShortFlags => {
                    let s = self.enum_str(&e, le16(data, at) as i16 as i32);
                    self.x.string(c, &en, &s);
                }
                FieldType::SignedByte => self.x.value(c, &en, le8(data, at) as i8),
                FieldType::SignedInt => self.x.value(c, &en, le32(data, at) as i32),
                FieldType::SignedShort => self.x.value(c, &en, le16(data, at) as i16),
                FieldType::UnsignedByte => self.x.value(c, &en, le8(data, at)),
                FieldType::UnsignedShort => self.x.value(c, &en, le16(data, at)),
                FieldType::UnsignedInt => {
                    let v = le32(data, at);
                    if e.name == COLOR {
                        self.x.value(c, &en, format!("0x{v:08X}"));
                    } else {
                        self.x.value(c, &en, v);
                    }
                }
                FieldType::Structure => {
                    self.x.open(c, &en);
                    self.node(c, bid, at, Tag::None, e.ref_key, "", depth + 1);
                    self.x.close(c, &en);
                }
                FieldType::StructurePointer => {
                    self.x.open(c, &en);
                    self.x.error(c + 1, "StructurePointer not supported here! Tell dexy!");
                    self.x.close(c, &en);
                }
                FieldType::Unknown(t) => {
                    self.x.error(c, &format!("{en}: Unexpected entry DataType: {t}"));
                }
            }
        }
        match tag {
            Tag::None => {}
            Tag::Structure => self.x.close(n, &name),
            Tag::Item | Tag::ItemAndType => self.x.close(n, "Item"),
        }
    }

    fn bytes(&mut self, n: usize, data: &[u8], e: &Field, arr: &Field, en: &str, at: usize) {
        let len = e.ref_key as usize;
        let parts: Vec<String> = match arr.ty {
            FieldType::SignedByte => {
                (0..len).map(|i| (le8(data, at + i) as i8).to_string()).collect()
            }
            FieldType::UnsignedByte => (0..len).map(|i| le8(data, at + i).to_string()).collect(),
            FieldType::SignedShort => {
                (0..len).map(|i| (le16(data, at + i * 2) as i16).to_string()).collect()
            }
            FieldType::UnsignedShort => {
                (0..len).map(|i| le16(data, at + i * 2).to_string()).collect()
            }
            FieldType::SignedInt => {
                (0..len).map(|i| (le32(data, at + i * 4) as i32).to_string()).collect()
            }
            FieldType::UnsignedInt => {
                (0..len).map(|i| le32(data, at + i * 4).to_string()).collect()
            }
            FieldType::Float => (0..len).map(|i| fl(lef(data, at + i * 4))).collect(),
            _ => {
                let mut s = String::with_capacity(len * 2);
                for i in 0..len {
                    use std::fmt::Write as _;
                    let _ = write!(s, "{:02X}", le8(data, at + i));
                }
                vec![s]
            }
        };
        self.x.open_inline(n, en);
        self.x.s.push_str(&parts.join(" "));
        self.x.close(0, en);
    }

    fn array(&mut self, n: usize, data: &[u8], a: &Field, en: &str, at: usize, depth: usize) {
        let p = le32(data, at);
        let count = le16(data, at + 8) as usize;
        match a.ty {
            FieldType::Structure => {
                let tag = format!("{en} itemType=\"{}\"", hash_str(a.ref_key));
                if count == 0 {
                    return self.x.self_closing(n, &tag);
                }
                let size = self.meta.struct_info(a.ref_key).map_or(0, |s| s.size() as usize);
                self.x.open(n, &tag);
                let (mut b, mut off) = split_ptr(p);
                for i in 0..count {
                    self.node(n + 1, b, off, Tag::Item, a.ref_key, "", depth + 1);
                    off += size;
                    let len = self.block(b).map_or(0, |x| x.1.len());
                    if i + 1 < count && off >= len {
                        off = 0;
                        b += 1;
                    }
                    if size == 0 {
                        break;
                    }
                }
                self.x.close(n, en);
            }
            FieldType::StructurePointer => {
                let ptrs = self.raw(p, count, 8, le32);
                if ptrs.is_empty() {
                    return self.x.self_closing(n, en);
                }
                self.x.open(n, en);
                for q in ptrs {
                    let (pb, po) = split_ptr(q);
                    self.node(n + 1, pb, po, Tag::ItemAndType, 0, "", depth + 1);
                }
                self.x.close(n, en);
            }
            FieldType::UnsignedInt => {
                let v = self.raw(p, count, 4, le32);
                self.x.raw_array(n, en, &v, |v| v.to_string(), 10);
            }
            FieldType::UnsignedShort => {
                let v = self.raw(p, count, 2, le16);
                self.x.raw_array(n, en, &v, |v| v.to_string(), 10);
            }
            FieldType::UnsignedByte => {
                let v = self.raw(p, count, 1, le8);
                self.x.raw_array(n, en, &v, |v| v.to_string(), 10);
            }
            FieldType::Float => {
                let v = self.raw(p, count, 4, lef);
                self.x.raw_array(n, en, &v, |v| fl(*v), 10);
            }
            FieldType::FloatXyz => {
                let v = self.raw(p, count, 16, |b, o| {
                    [lef(b, o), lef(b, o + 4), lef(b, o + 8), lef(b, o + 12)]
                });
                self.x.item_array(n, en, &v, |v| v4(*v));
            }
            FieldType::Hash => {
                let v = self.raw(p, count, 4, le32);
                self.x.item_array(n, en, &v, |h| escape(&hash_str(*h)).into_owned());
            }
            FieldType::CharPointer => {
                self.x.error(n, "CharPointer ARRAY not supported here! Tell dexy!")
            }
            FieldType::DataBlockPointer => {
                self.x.error(n, "DataBlockPointer ARRAY not supported here! Tell dexy!")
            }
            t => self.x.error(n, &format!("{en}: Unexpected array entry DataType: {t:?}")),
        }
    }
}

/// A resource meta document as XML, as CodeWalker writes it. `None` when it has no root.
pub fn meta_to_xml(meta: &Meta<'_>) -> Option<String> {
    let root = meta.root_block()? + 1;
    meta.block(root - 1)?;
    let mut cx = Cx { meta, x: Xml::new() };
    cx.node(0, root, 0, Tag::Structure, 0, meta.name(), 0);
    Some(cx.x.finish())
}

/// What a meta document holds, for when it does not turn into XML.
pub fn meta_summary(meta: &Meta<'_>) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    let _ = writeln!(s, "<!-- meta document \"{}\" -->", escape(meta.name()));
    let _ = writeln!(
        s,
        "<!-- {} structure infos, {} enum infos, {} data blocks -->",
        meta.struct_infos().len(),
        meta.enum_infos().len(),
        meta.block_count()
    );
    for i in 0..meta.block_count() {
        if let Some((n, d)) = meta.block(i) {
            let _ = writeln!(s, "<!-- block {}: {} ({} bytes) -->", i + 1, hash_str(n), d.len());
        }
    }
    s
}
