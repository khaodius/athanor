//! PSO and RBF to XML. The walks are driven by the type infos each file carries, read
//! through the format crate's public views; nothing here parses a file format itself. Names come
//! from [`names`](super::names), unknown ones print as `hash_XXXXXXXX`.

use std::fmt::Write as _;

use athanor_formats::pso::{Pso, PsoField, PsoStructInfo, ty};
use athanor_formats::rbf::{RbfNode, RbfValue};

use crate::names::hash_str;

/// The name of an array's element description in both meta and PSO schemas.
const ARRAYINFO: u32 = 0x100;
/// Output stops growing past this, so a huge file cannot exhaust memory.
const MAX_OUT: usize = 256 << 20;
const MAX_DEPTH: usize = 64;

struct Out {
    s: String,
    full: bool,
}

impl Out {
    fn new() -> Self {
        let mut s = String::with_capacity(1 << 16);
        s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        Self { s, full: false }
    }

    fn ind(&mut self, n: usize) {
        for _ in 0..n {
            self.s.push(' ');
        }
    }

    fn line(&mut self, n: usize, text: &str) {
        if self.full {
            return;
        }
        if self.s.len() > MAX_OUT {
            self.full = true;
            self.s.push_str("<!-- output cut short: the file is too large to show whole -->\n");
            return;
        }
        self.ind(n);
        self.s.push_str(text);
        self.s.push('\n');
    }

    fn open(&mut self, n: usize, tag: &str) {
        self.line(n, &format!("<{tag}>"));
    }

    fn close(&mut self, n: usize, name: &str) {
        self.line(n, &format!("</{name}>"));
    }

    fn empty(&mut self, n: usize, tag: &str) {
        self.line(n, &format!("<{tag} />"));
    }

    fn value(&mut self, n: usize, name: &str, v: impl std::fmt::Display) {
        self.line(n, &format!("<{name} value=\"{v}\" />"));
    }

    fn string(&mut self, n: usize, name: &str, v: &str) {
        if v.is_empty() {
            self.empty(n, name);
        } else {
            self.line(n, &format!("<{name}>{}</{name}>", escape(v)));
        }
    }

    fn error(&mut self, n: usize, msg: &str) {
        self.line(n, &format!("<!-- {} -->", msg.replace("--", "- -")));
    }

    /// A list of values, `per` to a line, inside `<name content="kind">`.
    fn raw_array(&mut self, n: usize, name: &str, kind: &str, items: &[String], per: usize) {
        if items.is_empty() {
            self.empty(n, &format!("{name} content=\"{kind}\""));
            return;
        }
        self.open(n, &format!("{name} content=\"{kind}\""));
        for chunk in items.chunks(per.max(1)) {
            self.line(n + 1, &chunk.join(" "));
        }
        self.close(n, name);
    }

    fn finish(self) -> String {
        self.s
    }
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => {}
            c => o.push(c),
        }
    }
    o
}

fn f(v: f32) -> String {
    format!("{v}")
}

#[derive(Clone, Copy)]
enum Tag {
    None,
    Structure,
    Item,
    ItemAndType,
}

impl Tag {
    /// Writes the opening tag and returns what closes it.
    fn open(self, out: &mut Out, n: usize, name: &str) -> Self {
        match self {
            Tag::None => {}
            Tag::Structure => out.open(n, name),
            Tag::Item => out.open(n, "Item"),
            Tag::ItemAndType => out.open(n, &format!("Item type=\"{name}\"")),
        }
        self
    }

    fn close(self, out: &mut Out, n: usize, name: &str) {
        match self {
            Tag::None => {}
            Tag::Structure => out.close(n, name),
            Tag::Item | Tag::ItemAndType => out.close(n, "Item"),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// PSO (big-endian).

fn be8(d: &[u8], at: usize) -> u8 {
    d.get(at).copied().unwrap_or(0)
}
fn be16(d: &[u8], at: usize) -> u16 {
    d.get(at..at + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
}
fn be32(d: &[u8], at: usize) -> u32 {
    d.get(at..at + 4).map_or(0, |b| u32::from_be_bytes(b.try_into().unwrap()))
}
fn be64(d: &[u8], at: usize) -> u64 {
    d.get(at..at + 8).map_or(0, |b| u64::from_be_bytes(b.try_into().unwrap()))
}
fn bef(d: &[u8], at: usize) -> f32 {
    f32::from_bits(be32(d, at))
}

struct PsoCx<'p, 'a> {
    pso: &'p Pso<'a>,
    out: Out,
}

impl PsoCx<'_, '_> {
    /// A packed pointer as an offset into the data section, with the block it lands in.
    fn ptr(&self, p: u32) -> Option<(u32, usize)> {
        let b = self.pso.block(p & 0xFFF)?;
        let mut off = ((p >> 12) & 0xF_FFFF) as usize;
        if off >= b.len as usize {
            // As CodeWalker does: some pointers carry the offset shifted.
            off >>= 8;
        }
        Some((b.name, b.offset as usize + off))
    }

    fn enum_name(&self, key: u32, v: i32) -> String {
        self.pso
            .enums
            .iter()
            .find(|e| e.0 == key)
            .and_then(|e| e.1.iter().find(|x| x.1 == v))
            .map_or(v.to_string(), |x| hash_str(x.0).into_owned())
    }

    fn cstr(&self, start: usize, len: Option<usize>) -> String {
        let d = self.pso.data;
        let end = len.map_or(d.len(), |l| (start + l).min(d.len()));
        let s = d.get(start..end).unwrap_or(&[]);
        let z = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        String::from_utf8_lossy(&s[..z]).into_owned()
    }

    fn string(&self, e: PsoField, at: usize) -> String {
        let d = self.pso.data;
        match e.sub {
            0 => self.cstr(at, Some((e.reference >> 16) as usize)),
            1 | 2 => self.ptr(be32(d, at)).map_or(String::new(), |(_, o)| self.cstr(o, None)),
            3 => {
                let n = be16(d, at + 8) as usize;
                self.ptr(be32(d, at))
                    .map_or(String::new(), |(_, o)| self.cstr(o, (n > 0).then_some(n)))
            }
            7 | 8 => hash_str(be32(d, at)).into_owned(),
            s => format!("(string subtype {s})"),
        }
    }

    /// The structure of type `sname` at `abs` in the data section.
    fn node(&mut self, n: usize, abs: usize, sname: u32, tag: Tag, depth: usize) {
        let name = hash_str(sname);
        if depth > MAX_DEPTH {
            self.out.error(n, "nested too deep");
            return;
        }
        let Some(info) = self.pso.struct_info(sname) else {
            self.out.error(n, &format!("couldn't find structure info {name}"));
            return;
        };
        let d = self.pso.data;
        let closer = tag.open(&mut self.out, n, &name);
        let c = n + 1;
        for e in &info.fields {
            if e.name == ARRAYINFO {
                continue;
            }
            let en = hash_str(e.name);
            let at = abs + e.offset as usize;
            match e.ty {
                ty::ARRAY => self.array(c, abs, *e, info, &en, depth),
                ty::BOOL => self.out.value(c, &en, if be8(d, at) != 0 { "true" } else { "false" }),
                ty::S8 => self.out.value(c, &en, be8(d, at) as i8),
                ty::U8 => self.out.value(c, &en, be8(d, at)),
                ty::ENUM => {
                    let v = match e.sub {
                        2 => be8(d, at) as i32,
                        _ => be32(d, at) as i32,
                    };
                    let s = self.enum_name(e.reference, v);
                    self.out.string(c, &en, &s);
                }
                ty::FLAGS => {
                    let v = match e.sub {
                        1 => be16(d, at) as u32,
                        2 => be8(d, at) as u32,
                        _ => be32(d, at),
                    };
                    let fi = (e.reference & 0xFFF) as usize;
                    let key =
                        info.fields.get(fi).filter(|x| x.name == ARRAYINFO).map(|x| x.reference);
                    let en_info = key.and_then(|k| self.pso.enums.iter().find(|x| x.0 == k));
                    match en_info {
                        Some((_, entries)) => {
                            let mut s = String::new();
                            for &(h, bit) in entries {
                                if (0..32).contains(&bit) && v & (1 << bit) != 0 {
                                    if !s.is_empty() {
                                        s.push(' ');
                                    }
                                    s.push_str(&hash_str(h));
                                }
                            }
                            self.out.string(c, &en, &s);
                        }
                        None if v != 0 => self.out.value(c, &en, v),
                        None => self.out.empty(c, &en),
                    }
                }
                ty::F32 => self.out.value(c, &en, f(bef(d, at))),
                ty::VEC2 => self
                    .out
                    .empty(c, &format!("{en} x=\"{}\" y=\"{}\"", f(bef(d, at)), f(bef(d, at + 4)))),
                ty::VEC3 | 0x14 | 0x15 => self.out.empty(
                    c,
                    &format!(
                        "{en} x=\"{}\" y=\"{}\" z=\"{}\"",
                        f(bef(d, at)),
                        f(bef(d, at + 4)),
                        f(bef(d, at + 8))
                    ),
                ),
                ty::VEC4 => self.out.empty(
                    c,
                    &format!(
                        "{en} x=\"{}\" y=\"{}\" z=\"{}\" w=\"{}\"",
                        f(bef(d, at)),
                        f(bef(d, at + 4)),
                        f(bef(d, at + 8)),
                        f(bef(d, at + 12))
                    ),
                ),
                ty::S32 => self.out.value(c, &en, be32(d, at) as i32),
                ty::U32 => match e.sub {
                    1 => self.out.value(c, &en, format!("0x{:08X}", be32(d, at))),
                    _ => self.out.value(c, &en, be32(d, at) as i32),
                },
                0x20 => self.out.value(c, &en, be64(d, at)),
                ty::S16 | 0x1E => self.out.value(c, &en, be16(d, at) as i16),
                ty::U16 => self.out.value(c, &en, be16(d, at)),
                ty::STRING => {
                    let s = self.string(*e, at);
                    self.out.string(c, &en, &s);
                }
                ty::STRUCT => match e.sub {
                    0 => {
                        self.out.open(c, &en);
                        self.node(c, at, e.reference, Tag::None, depth + 1);
                        self.out.close(c, &en);
                    }
                    3 | 4 => match self.ptr(be32(d, at)) {
                        Some((bname, o)) if be32(d, at) & 0xFFF != 0 => {
                            self.out.open(c, &format!("{en} type=\"{}\"", hash_str(bname)));
                            self.node(c, o, e.reference, Tag::None, depth + 1);
                            self.out.close(c, &en);
                        }
                        _ => self.out.empty(c, &en),
                    },
                    s => self.out.error(c, &format!("{en}: structure subtype {s} not shown")),
                },
                ty::MAP => self.out.error(c, &format!("{en}: maps are not shown")),
                t => self.out.error(c, &format!("{en}: field type {t:#x} not shown")),
            }
        }
        closer.close(&mut self.out, n, &name);
    }

    fn array(
        &mut self,
        n: usize,
        abs: usize,
        e: PsoField,
        info: &PsoStructInfo,
        en: &str,
        depth: usize,
    ) {
        let d = self.pso.data;
        let at = abs + e.offset as usize;
        let mut ai = (e.reference & 0xFFFF) as usize;
        if ai >= info.fields.len() {
            ai = (e.reference & 0xFFF) as usize;
        }
        let Some(a) = info.fields.get(ai).copied() else {
            self.out.error(n, &format!("{en}: array element info missing"));
            return;
        };
        let inline = ((e.reference >> 16) & 0xFFFF) as usize;
        let pointed = || {
            let p = be32(d, at);
            let count = be16(d, at + 8) as usize;
            (p != 0 && count > 0)
                .then(|| self.ptr(p).map(|(_, o)| (o, count)))
                .flatten()
                .unwrap_or((0, 0))
        };
        let (start, count) = match e.sub {
            0 => pointed(),
            1 | 2 | 129 => (at, inline),
            4 if a.sub == 3 => pointed(),
            4 => (at, inline),
            s => {
                self.out.error(n, &format!("{en}: array subtype {s} not shown"));
                return;
            }
        };
        let list = |elem: usize, read: &dyn Fn(usize) -> String| -> Vec<String> {
            (0..count).map(|i| read(start + i * elem)).collect()
        };
        match a.ty {
            ty::STRUCT if a.sub == 3 => {
                let (pstart, pcount) = pointed();
                if pcount == 0 {
                    self.out.empty(n, en);
                    return;
                }
                self.out.open(n, en);
                for i in 0..pcount {
                    let p = be32(d, pstart + i * 8);
                    match self.ptr(p) {
                        Some((bname, o)) if p != 0 => {
                            self.node(n + 1, o, bname, Tag::ItemAndType, depth + 1)
                        }
                        _ => self.out.empty(n + 1, "Item"),
                    }
                    if self.out.full {
                        break;
                    }
                }
                self.out.close(n, en);
            }
            ty::STRUCT => {
                let tag = format!("{en} itemType=\"{}\"", hash_str(a.reference));
                let size = self.pso.struct_info(a.reference).map_or(0, |s| s.size as usize);
                if count == 0 || size == 0 {
                    self.out.empty(n, &tag);
                    return;
                }
                self.out.open(n, &tag);
                for i in 0..count {
                    self.node(n + 1, start + i * size, a.reference, Tag::Item, depth + 1);
                    if self.out.full {
                        break;
                    }
                }
                self.out.close(n, en);
            }
            ty::STRING => {
                let v: Vec<String> = match a.sub {
                    7 | 8 => list(4, &|o| hash_str(be32(d, o)).into_owned()),
                    2 => list(8, &|o| {
                        self.ptr(be32(d, o)).map_or(String::new(), |(_, s)| self.cstr(s, None))
                    }),
                    3 => list(16, &|o| {
                        let len = be16(d, o + 8) as usize;
                        self.ptr(be32(d, o))
                            .map_or(String::new(), |(_, s)| self.cstr(s, (len > 0).then_some(len)))
                    }),
                    s => {
                        self.out.error(n, &format!("{en}: string arrays of subtype {s} not shown"));
                        return;
                    }
                };
                if v.is_empty() {
                    self.out.empty(n, en);
                } else {
                    self.out.open(n, en);
                    for s in v {
                        self.out.string(n + 1, "Item", &s);
                    }
                    self.out.close(n, en);
                }
            }
            ty::U8 | ty::BOOL => {
                let v = list(1, &|o| be8(d, o).to_string());
                self.out.raw_array(n, en, "char_array", &v, 16);
            }
            ty::F32 => {
                let v = list(4, &|o| f(bef(d, o)));
                self.out.raw_array(n, en, "float_array", &v, 10);
            }
            ty::U16 => {
                let v = list(2, &|o| be16(d, o).to_string());
                self.out.raw_array(n, en, "short_array", &v, 10);
            }
            ty::U32 | ty::S32 => {
                let v = list(4, &|o| be32(d, o).to_string());
                self.out.raw_array(n, en, "int_array", &v, 10);
            }
            ty::ENUM => {
                let v = list(4, &|o| self.enum_name(a.reference, be32(d, o) as i32));
                if v.is_empty() {
                    self.out.empty(n, en);
                } else {
                    self.out.open(n, en);
                    for s in v {
                        self.out.string(n + 1, "Item", &s);
                    }
                    self.out.close(n, en);
                }
            }
            ty::VEC2 => {
                let v: Vec<String> = (0..inline)
                    .map(|i| format!("{}, {}", f(bef(d, at + i * 8)), f(bef(d, at + i * 8 + 4))))
                    .collect();
                self.out.raw_array(n, en, "vector2_array", &v, 1);
            }
            ty::VEC3 => {
                let v = list(16, &|o| {
                    format!("{}, {}, {}", f(bef(d, o)), f(bef(d, o + 4)), f(bef(d, o + 8)))
                });
                self.out.raw_array(n, en, "vector3_array", &v, 1);
            }
            t => self.out.error(n, &format!("{en}: arrays of type {t:#x} not shown")),
        }
    }
}

/// A PSO file as XML. `None` when it has no root block.
pub fn pso_to_xml(pso: &Pso<'_>) -> Option<String> {
    let b = pso.block(pso.root_id)?;
    let mut cx = PsoCx { pso, out: Out::new() };
    cx.node(0, b.offset as usize, b.name, Tag::Structure, 0);
    Some(cx.out.finish())
}

pub fn pso_summary(pso: &Pso<'_>) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "<!-- PSO: {} structure infos, {} enums, {} blocks, root block {} -->",
        pso.structs.len(),
        pso.enums.len(),
        pso.blocks.len(),
        pso.root_id
    );
    for (i, b) in pso.blocks.iter().enumerate() {
        let _ = writeln!(s, "<!-- block {}: {} ({} bytes) -->", i + 1, hash_str(b.name), b.len);
    }
    s
}

// ---------------------------------------------------------------------------------------------
// RBF.

fn rbf_scalar(v: &RbfValue<'_>) -> Option<String> {
    Some(match v {
        RbfValue::U32(x) => x.to_string(),
        RbfValue::Bool(b) => if *b { "True" } else { "False" }.into(),
        RbfValue::F32(x) => f(*x),
        RbfValue::Str(s) => escape(s),
        _ => return None,
    })
}

fn rbf_node(out: &mut Out, n: usize, node: &RbfNode<'_>, depth: usize) {
    if depth > MAX_DEPTH {
        out.error(n, "nested too deep");
        return;
    }
    // Plain values before the first element or byte block are the element's attributes.
    let lead = node
        .children
        .iter()
        .take_while(|(_, v)| {
            !matches!(v, RbfValue::Struct(_) | RbfValue::Bytes(_) | RbfValue::Vec3(_))
        })
        .count();
    let mut tag = node.name.to_string();
    for (k, v) in &node.children[..lead] {
        if let Some(s) = rbf_scalar(v) {
            let _ = write!(tag, " {k}=\"{s}\"");
        }
    }
    let rest = &node.children[lead..];
    if rest.is_empty() {
        out.empty(n, &tag);
        return;
    }
    if let [(_, RbfValue::Bytes(b))] = rest {
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        if let Ok(s) = std::str::from_utf8(&b[..end])
            && !s.contains('\n')
        {
            out.line(n, &format!("<{tag}>{}</{}>", escape(s), node.name));
            return;
        }
    }
    out.open(n, &tag);
    for (k, v) in rest {
        match v {
            RbfValue::Struct(s) => rbf_node(out, n + 1, s, depth + 1),
            RbfValue::Bytes(b) => {
                let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                match std::str::from_utf8(&b[..end]) {
                    Ok(s) => {
                        for l in s.lines() {
                            out.line(n + 1, &escape(l));
                        }
                    }
                    Err(_) => {
                        let hex: Vec<String> = b.iter().map(|x| format!("{x:02X}")).collect();
                        for c in hex.chunks(32) {
                            out.line(n + 1, &c.concat());
                        }
                    }
                }
            }
            RbfValue::Vec3(p) => out.empty(
                n + 1,
                &format!("{k} x=\"{}\" y=\"{}\" z=\"{}\"", f(p[0]), f(p[1]), f(p[2])),
            ),
            v => {
                if let Some(s) = rbf_scalar(v) {
                    out.value(n + 1, k, s);
                }
            }
        }
    }
    out.close(n, node.name);
}

pub fn rbf_to_xml(root: &RbfNode<'_>) -> String {
    let mut out = Out::new();
    rbf_node(&mut out, 0, root, 0);
    out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rbf_attributes_and_text() {
        let child =
            RbfNode { name: "parent", children: vec![("", RbfValue::Bytes(b"vehshare\0"))] };
        let root = RbfNode {
            name: "CMapParentTxds",
            children: vec![("version", RbfValue::U32(2)), ("parent", RbfValue::Struct(child))],
        };
        let x = rbf_to_xml(&root);
        assert!(x.contains("<CMapParentTxds version=\"2\">"), "{x}");
        assert!(x.contains(" <parent>vehshare</parent>"), "{x}");
        assert!(x.trim_end().ends_with("</CMapParentTxds>"));
    }

    #[test]
    fn escapes() {
        assert_eq!(escape("a<b & \"c\""), "a&lt;b &amp; &quot;c&quot;");
    }

    fn section(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = id.to_vec();
        v.extend(((body.len() + 8) as u32).to_be_bytes());
        v.extend(body);
        v
    }

    #[test]
    fn pso_scalars_and_strings() {
        // PSIN: 8-byte header, then one 16-byte struct: u32 value, f32, inline string of 8.
        let mut data = Vec::new();
        data.extend(7u32.to_be_bytes());
        data.extend(1.5f32.to_bits().to_be_bytes());
        data.extend(b"abc\0\0\0\0\0");
        let psin = section(b"PSIN", &data);
        let sname = athanor_crypto::hash::joaat(b"CMapData");
        let mut pmap = Vec::new();
        pmap.extend(1u32.to_be_bytes()); // root id
        pmap.extend(1u16.to_be_bytes()); // count
        pmap.extend([0u8; 2]);
        pmap.extend(sname.to_be_bytes());
        pmap.extend(8u32.to_be_bytes()); // offset
        pmap.extend(0u32.to_be_bytes());
        pmap.extend(16u32.to_be_bytes()); // len
        let pmap = section(b"PMAP", &pmap);
        let mut psch = Vec::new();
        psch.extend(1u32.to_be_bytes());
        psch.extend(sname.to_be_bytes());
        psch.extend(20u32.to_be_bytes()); // info offset within section
        // Struct info at 20: head (type 0, 3 fields), size, pad.
        psch.extend(3u32.to_be_bytes());
        psch.extend(16u32.to_be_bytes());
        psch.extend(0u32.to_be_bytes());
        let field = |p: &mut Vec<u8>, name: &[u8], t: u8, sub: u8, off: u16, r: u32| {
            p.extend(athanor_crypto::hash::joaat(name).to_be_bytes());
            p.extend([t, sub]);
            p.extend(off.to_be_bytes());
            p.extend(r.to_be_bytes());
        };
        field(&mut psch, b"flags", ty::S32, 0, 0, 0);
        field(&mut psch, b"lodDist", ty::F32, 0, 4, 0);
        field(&mut psch, b"name", ty::STRING, 0, 8, 8 << 16);
        let psch = section(b"PSCH", &psch);
        let mut file = psin;
        file.extend(pmap);
        file.extend(psch);
        let pso = Pso::parse(&file).expect("parse");
        let x = pso_to_xml(&pso).expect("xml");
        assert!(x.contains("<CMapData>"), "{x}");
        assert!(x.contains("<flags value=\"7\" />"), "{x}");
        assert!(x.contains("<lodDist value=\"1.5\" />"), "{x}");
        assert!(x.contains("<name>abc</name>"), "{x}");
    }
}
