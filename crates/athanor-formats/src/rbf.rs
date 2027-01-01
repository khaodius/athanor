//! RBF: the binary XML some `.ymt` and `.ymf` files use. A stream of tagged elements where each
//! element names a descriptor (declared inline on first use) and a value type.

/// A value in an RBF tree.
#[derive(Debug, Clone, PartialEq)]
pub enum RbfValue<'a> {
    Struct(RbfNode<'a>),
    U32(u32),
    Bool(bool),
    F32(f32),
    Vec3([f32; 3]),
    Str(&'a str),
    Bytes(&'a [u8]),
}

/// An element and its children, in file order. Byte blocks have an empty name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RbfNode<'a> {
    pub name: &'a str,
    pub children: Vec<(&'a str, RbfValue<'a>)>,
}

impl<'a> RbfNode<'a> {
    /// The first child struct of a name.
    pub fn child(&self, name: &str) -> Option<&RbfNode<'a>> {
        self.children.iter().find_map(|(n, v)| match v {
            RbfValue::Struct(s) if *n == name => Some(s),
            _ => None,
        })
    }

    /// Every child struct of a name.
    pub fn children_named<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'s RbfNode<'a>> {
        self.children.iter().filter_map(move |(n, v)| match v {
            RbfValue::Struct(s) if *n == name => Some(s),
            _ => None,
        })
    }

    /// A child's text: a string value, or a struct holding a byte block (NULs trimmed).
    pub fn text(&self, name: &str) -> Option<&'a str> {
        self.children.iter().find_map(|(n, v)| match v {
            RbfValue::Str(s) if *n == name => Some(*s),
            RbfValue::Struct(s) if *n == name => s.own_text(),
            _ => None,
        })
    }

    /// This element's own text, from its first string or byte block.
    pub fn own_text(&self) -> Option<&'a str> {
        self.children.iter().find_map(|(_, v)| match v {
            RbfValue::Str(s) => Some(*s),
            RbfValue::Bytes(b) => {
                let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                std::str::from_utf8(&b[..end]).ok()
            }
            _ => None,
        })
    }
}

const IDENT: &[u8; 4] = b"RBF0";

pub fn is_rbf(data: &[u8]) -> bool {
    data.starts_with(IDENT)
}

struct Cursor<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.d.get(self.p..self.p.checked_add(n)?)?;
        self.p += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits)
    }
}

/// Parses an RBF file into its root element.
pub fn parse(data: &[u8]) -> Option<RbfNode<'_>> {
    if !is_rbf(data) {
        return None;
    }
    let mut c = Cursor { d: data, p: 4 };
    let mut descriptors: Vec<(&str, u8)> = Vec::new();
    let mut stack: Vec<RbfNode> = Vec::new();
    loop {
        let index = c.u8()?;
        if index == 0xFF {
            c.u8()?;
            let done = stack.pop()?;
            match stack.last_mut() {
                Some(parent) => parent.children.push((done.name, RbfValue::Struct(done))),
                None => return Some(done),
            }
            continue;
        }
        if index == 0xFD {
            c.u8()?;
            let len = c.u32()? as usize;
            let b = c.take(len)?;
            stack.last_mut()?.children.push(("", RbfValue::Bytes(b)));
            continue;
        }
        let ty = c.u8()?;
        let name = if index as usize == descriptors.len() {
            let len = c.u16()? as usize;
            let name = std::str::from_utf8(c.take(len)?).ok()?;
            descriptors.push((name, ty));
            name
        } else {
            descriptors.get(index as usize)?.0
        };
        let value = match ty {
            0x00 => {
                c.take(6)?;
                stack.push(RbfNode { name, children: Vec::new() });
                continue;
            }
            0x10 => RbfValue::U32(c.u32()?),
            0x20 => RbfValue::Bool(true),
            0x30 => RbfValue::Bool(false),
            0x40 => RbfValue::F32(c.f32()?),
            0x50 => RbfValue::Vec3([c.f32()?, c.f32()?, c.f32()?]),
            0x60 => {
                let len = c.u16()? as usize;
                RbfValue::Str(std::str::from_utf8(c.take(len)?).ok()?)
            }
            _ => return None,
        };
        stack.last_mut()?.children.push((name, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(out: &mut Vec<u8>, descs: &mut Vec<&'static str>, name: &'static str, ty: u8) {
        match descs.iter().position(|d| *d == name) {
            Some(i) => out.extend([i as u8, ty]),
            None => {
                out.extend([descs.len() as u8, ty]);
                out.extend((name.len() as u16).to_le_bytes());
                out.extend(name.as_bytes());
                descs.push(name);
            }
        }
    }

    #[test]
    fn parses_txd_relationships() {
        let mut d = b"RBF0".to_vec();
        let mut descs = Vec::new();
        let close = |d: &mut Vec<u8>| d.extend([0xFF, 0xFF]);
        open(&mut d, &mut descs, "CMapParentTxds", 0);
        d.extend([0; 6]);
        open(&mut d, &mut descs, "txdRelationships", 0);
        d.extend([0; 6]);
        open(&mut d, &mut descs, "item", 0);
        d.extend([0; 6]);
        for (tag, v) in [("parent", &b"vehshare\0"[..]), ("child", &b"vehshare_truck\0"[..])] {
            open(&mut d, &mut descs, tag, 0);
            d.extend([0; 6]);
            d.extend([0xFD, 0xFF]);
            d.extend((v.len() as u32).to_le_bytes());
            d.extend(v);
            close(&mut d);
        }
        close(&mut d);
        close(&mut d);
        close(&mut d);
        let root = parse(&d).unwrap();
        assert_eq!(root.name, "CMapParentTxds");
        let item = root.child("txdRelationships").unwrap().children_named("item").next().unwrap();
        assert_eq!(item.text("parent"), Some("vehshare"));
        assert_eq!(item.text("child"), Some("vehshare_truck"));
    }
}
