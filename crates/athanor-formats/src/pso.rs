//! PSO: the big-endian binary metadata of `.ymf` manifests, `.ymt` files and many DLC tables.
//!
//! A file is a list of sections: `PSIN` holds the data, `PMAP` the blocks within it (one per
//! struct type, the first-level pointer target), `PSCH` the schema that names every struct's
//! fields. Fields are found by the case-sensitive Jenkins hash of their names, through the schema
//! the file carries, so no layouts are hard-coded.

use athanor_crypto::hash::joaat;

/// Field types as the schema stores them.
pub mod ty {
    pub const BOOL: u8 = 0x00;
    pub const S8: u8 = 0x01;
    pub const U8: u8 = 0x02;
    pub const S16: u8 = 0x03;
    pub const U16: u8 = 0x04;
    pub const S32: u8 = 0x05;
    pub const U32: u8 = 0x06;
    pub const F32: u8 = 0x07;
    pub const VEC2: u8 = 0x08;
    pub const VEC3: u8 = 0x09;
    pub const VEC4: u8 = 0x0a;
    pub const STRING: u8 = 0x0b;
    pub const STRUCT: u8 = 0x0c;
    pub const ARRAY: u8 = 0x0d;
    pub const ENUM: u8 = 0x0e;
    pub const FLAGS: u8 = 0x0f;
    pub const MAP: u8 = 0x10;
}

/// The schema's name for an array's element description.
const ARRAYINFO: u32 = 0x100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsoField {
    pub name: u32,
    pub ty: u8,
    pub sub: u8,
    pub offset: u16,
    pub reference: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsoStructInfo {
    pub name: u32,
    pub size: u32,
    pub fields: Vec<PsoField>,
}

impl PsoStructInfo {
    pub fn field(&self, name: u32) -> Option<PsoField> {
        self.fields.iter().copied().find(|f| f.name == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsoBlock {
    pub name: u32,
    pub offset: u32,
    pub len: u32,
}

/// A parsed PSO file, borrowing its data section.
#[derive(Debug, Clone)]
pub struct Pso<'a> {
    pub data: &'a [u8],
    pub root_id: u32,
    pub blocks: Vec<PsoBlock>,
    pub structs: Vec<PsoStructInfo>,
    pub enums: Vec<(u32, Vec<(u32, i32)>)>,
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn be16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

pub fn is_pso(data: &[u8]) -> bool {
    data.starts_with(b"PSIN")
}

impl<'a> Pso<'a> {
    pub fn parse(file: &'a [u8]) -> Option<Self> {
        if !is_pso(file) {
            return None;
        }
        let mut pso = Pso {
            data: &[],
            root_id: 0,
            blocks: Vec::new(),
            structs: Vec::new(),
            enums: Vec::new(),
        };
        let mut p = 0usize;
        while p + 8 <= file.len() {
            let ident = &file[p..p + 4];
            let len = be32(file, p + 4)? as usize;
            if len < 8 {
                return None;
            }
            let s = file.get(p..p + len)?;
            match ident {
                b"PSIN" => pso.data = s,
                b"PMAP" => {
                    pso.root_id = be32(s, 8)?;
                    let mut count = be16(s, 12)? as i16 as i32;
                    let mut at = 16;
                    if count <= 0 {
                        count = be16(s, 16)? as i16 as i32;
                        at = 24;
                    }
                    for i in 0..count.max(0) as usize {
                        let e = at + i * 16;
                        pso.blocks.push(PsoBlock {
                            name: be32(s, e)?,
                            offset: be32(s, e + 4)?,
                            len: be32(s, e + 12)?,
                        });
                    }
                }
                b"PSCH" => {
                    let count = be32(s, 8)? as usize;
                    for i in 0..count {
                        let name = be32(s, 12 + i * 8)?;
                        let off = be32(s, 16 + i * 8)? as usize;
                        let head = be32(s, off)?;
                        match head >> 24 {
                            0 => {
                                let n = (head & 0xFFFF) as usize;
                                let size = be32(s, off + 4)?;
                                let mut fields = Vec::with_capacity(n);
                                for j in 0..n {
                                    let e = off + 12 + j * 12;
                                    fields.push(PsoField {
                                        name: be32(s, e)?,
                                        ty: *s.get(e + 4)?,
                                        sub: *s.get(e + 5)?,
                                        offset: be16(s, e + 6)?,
                                        reference: be32(s, e + 8)?,
                                    });
                                }
                                pso.structs.push(PsoStructInfo { name, size, fields });
                            }
                            1 => {
                                let n = (head & 0xFF_FFFF) as usize;
                                let mut entries = Vec::with_capacity(n);
                                for j in 0..n {
                                    let e = off + 4 + j * 8;
                                    entries.push((be32(s, e)?, be32(s, e + 4)? as i32));
                                }
                                pso.enums.push((name, entries));
                            }
                            _ => return None,
                        }
                    }
                }
                _ => {}
            }
            p += len;
        }
        (!pso.data.is_empty()).then_some(pso)
    }

    pub fn struct_info(&self, name: u32) -> Option<&PsoStructInfo> {
        self.structs.iter().find(|s| s.name == name)
    }

    pub fn block(&self, id: u32) -> Option<PsoBlock> {
        self.blocks.get((id as usize).checked_sub(1)?).copied()
    }

    /// The root struct.
    pub fn root(&self) -> Option<PStruct<'_, 'a>> {
        let b = self.block(self.root_id)?;
        self.at(b.name, b.offset as usize)
    }

    /// A struct of a type at an offset into the data section.
    pub fn at(&self, name: u32, offset: usize) -> Option<PStruct<'_, 'a>> {
        let info = self.struct_info(name)?;
        (offset + info.size as usize <= self.data.len()).then_some(PStruct {
            pso: self,
            info,
            offset,
        })
    }

    /// Resolves a packed pointer (block id in the low 12 bits, offset in the next 20) to an
    /// offset into the data section.
    pub fn resolve(&self, ptr: u32) -> Option<usize> {
        let b = self.block(ptr & 0xFFF)?;
        Some(b.offset as usize + ((ptr >> 12) & 0xF_FFFF) as usize)
    }
}

/// A struct in a PSO file, read by field name.
#[derive(Debug, Clone, Copy)]
pub struct PStruct<'p, 'a> {
    pub pso: &'p Pso<'a>,
    pub info: &'p PsoStructInfo,
    pub offset: usize,
}

impl<'p, 'a> PStruct<'p, 'a> {
    pub fn name(&self) -> u32 {
        self.info.name
    }

    pub fn field(&self, name: &str) -> Option<PsoField> {
        self.info.field(joaat(name.as_bytes()))
    }

    fn at(&self, f: PsoField) -> usize {
        self.offset + f.offset as usize
    }

    pub fn u8(&self, name: &str) -> Option<u8> {
        let f = self.field(name)?;
        self.pso.data.get(self.at(f)).copied()
    }

    pub fn u16(&self, name: &str) -> Option<u16> {
        be16(self.pso.data, self.at(self.field(name)?))
    }

    pub fn u32(&self, name: &str) -> Option<u32> {
        be32(self.pso.data, self.at(self.field(name)?))
    }

    pub fn f32(&self, name: &str) -> Option<f32> {
        self.u32(name).map(f32::from_bits)
    }

    pub fn bool(&self, name: &str) -> Option<bool> {
        self.u8(name).map(|b| b != 0)
    }

    pub fn vec3(&self, name: &str) -> Option<[f32; 3]> {
        let at = self.at(self.field(name)?);
        let r = |i: usize| be32(self.pso.data, at + i * 4).map(f32::from_bits);
        Some([r(0)?, r(1)?, r(2)?])
    }

    /// A string field: an inline char array, a pointer to one, or a hash.
    pub fn string(&self, name: &str) -> Option<&'a str> {
        let f = self.field(name)?;
        let at = self.at(f);
        let d = self.pso.data;
        let bytes = match f.sub {
            // Inline: the length is in the high half of the reference.
            0 => d.get(at..at + (f.reference >> 16) as usize)?,
            // Pointer to a NUL-terminated string.
            2 | 3 => {
                let start = self.pso.resolve(be32(d, at)?)?;
                let len = be16(d, at + 8).map_or(0, |n| n as usize);
                let end = if len > 0 { start + len } else { d.len() };
                d.get(start..end)?
            }
            _ => return None,
        };
        let end = bytes.iter().position(|&c| c == 0).unwrap_or(bytes.len());
        std::str::from_utf8(&bytes[..end]).ok()
    }

    /// A hash field (a string stored as its hash).
    pub fn hash(&self, name: &str) -> Option<u32> {
        self.u32(name)
    }

    /// A nested struct.
    pub fn sub(&self, name: &str) -> Option<PStruct<'p, 'a>> {
        let f = self.field(name)?;
        self.pso.at(f.reference, self.at(f))
    }

    /// The element description of an array field.
    fn array_elem(&self, f: PsoField) -> Option<PsoField> {
        let i = (f.reference & 0xFFFF) as usize;
        self.info.fields.get(i).copied().filter(|e| e.name == ARRAYINFO)
    }

    /// An array field: the offset of its first element and its count.
    fn array_raw(&self, name: &str) -> Option<(PsoField, usize, usize)> {
        let f = self.field(name)?;
        if f.ty != ty::ARRAY {
            return None;
        }
        let at = self.at(f);
        let ptr = be32(self.pso.data, at)?;
        let count = be16(self.pso.data, at + 8)? as usize;
        if count == 0 || ptr == 0 {
            return Some((self.array_elem(f)?, 0, 0));
        }
        Some((self.array_elem(f)?, self.pso.resolve(ptr)?, count))
    }

    /// The structs of an array of structs.
    pub fn structs(&self, name: &str) -> Vec<PStruct<'p, 'a>> {
        let Some((elem, start, count)) = self.array_raw(name) else { return Vec::new() };
        if elem.ty != ty::STRUCT {
            return Vec::new();
        }
        let Some(info) = self.pso.struct_info(elem.reference) else { return Vec::new() };
        (0..count).filter_map(|i| self.pso.at(info.name, start + i * info.size as usize)).collect()
    }

    /// The structs an array of struct pointers points at, each of the type its block holds.
    pub fn struct_ptrs(&self, name: &str) -> Vec<PStruct<'p, 'a>> {
        let Some((_, start, count)) = self.array_raw(name) else { return Vec::new() };
        (0..count)
            .filter_map(|i| {
                let ptr = be32(self.pso.data, start + i * 8)?;
                let b = self.pso.block(ptr & 0xFFF)?;
                self.pso.at(b.name, self.pso.resolve(ptr)?)
            })
            .collect()
    }

    /// The values of an array of bytes (or booleans).
    pub fn u8s(&self, name: &str) -> Vec<u8> {
        let Some((_, start, count)) = self.array_raw(name) else { return Vec::new() };
        self.pso.data.get(start..start + count).map_or_else(Vec::new, <[u8]>::to_vec)
    }

    /// An array of strings, as name hashes (lowercase Jenkins): inline or pointed-to strings are
    /// hashed, hash strings given as stored.
    pub fn string_hashes(&self, name: &str) -> Vec<u32> {
        let Some((elem, start, count)) = self.array_raw(name) else { return Vec::new() };
        let d = self.pso.data;
        let lower = |b: &[u8]| {
            let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            athanor_crypto::hash::joaat_lower(&b[..end])
        };
        match (elem.ty, elem.sub) {
            (ty::STRING, 0) => {
                let len = (elem.reference >> 16) as usize;
                (0..count)
                    .filter_map(|i| d.get(start + i * len..start + (i + 1) * len))
                    .map(lower)
                    .collect()
            }
            (ty::STRING, 2 | 3) => (0..count)
                .filter_map(|i| {
                    let at = start + i * 16;
                    let s = self.pso.resolve(be32(d, at)?)?;
                    Some(lower(d.get(s..)?))
                })
                .collect(),
            _ => (0..count).filter_map(|i| be32(d, start + i * 4)).collect(),
        }
    }

    /// The values of an array of 32-bit values (hashes, ints, floats as bits).
    pub fn u32s(&self, name: &str) -> Vec<u32> {
        let Some((_, start, count)) = self.array_raw(name) else { return Vec::new() };
        (0..count).filter_map(|i| be32(self.pso.data, start + i * 4)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = id.to_vec();
        v.extend(((body.len() + 8) as u32).to_be_bytes());
        v.extend(body);
        v
    }

    #[test]
    fn reads_root_array_and_inline_strings() {
        let root = joaat(b"CPackFileMetaData");
        let item = joaat(b"CHDTxdAssetBinding");
        // Data: header (8), root struct at 16 (16-byte array), items at 32 (2 × 132).
        let mut data = vec![0u8; 8];
        data.resize(16, 0);
        let ptr: u32 = 2; // block 2, offset 0
        data.extend(ptr.to_be_bytes());
        data.extend([0; 4]);
        data.extend(2u16.to_be_bytes());
        data.extend(2u16.to_be_bytes());
        data.extend([0; 4]);
        for (t, h) in [("v_31a_worklight", "v_31a_worklight+hidr"), ("ch1_01", "ch1_01+hi")] {
            let mut rec = vec![0u8; 132];
            rec[4..4 + t.len()].copy_from_slice(t.as_bytes());
            rec[68..68 + h.len()].copy_from_slice(h.as_bytes());
            data.extend(rec);
        }
        let psin = section(b"PSIN", &data[8..]);
        let mut pmap = Vec::new();
        pmap.extend(1u32.to_be_bytes());
        pmap.extend(2u16.to_be_bytes());
        pmap.extend(0x7070u16.to_be_bytes());
        for (n, off, len) in [(root, 16u32, 16u32), (item, 32, 264)] {
            pmap.extend(n.to_be_bytes());
            pmap.extend(off.to_be_bytes());
            pmap.extend(0u32.to_be_bytes());
            pmap.extend(len.to_be_bytes());
        }
        let pmap = section(b"PMAP", &pmap);
        // Schema: two structs.
        let mut s1 = Vec::new();
        s1.extend(2u32.to_be_bytes());
        s1.extend(16u32.to_be_bytes());
        s1.extend(0u32.to_be_bytes());
        for (n, t, o, r) in
            [(ARRAYINFO, ty::STRUCT, 0u16, item), (joaat(b"HDTxdBindingArray"), ty::ARRAY, 0, 0)]
        {
            s1.extend(n.to_be_bytes());
            s1.extend([t, 0]);
            s1.extend(o.to_be_bytes());
            s1.extend(r.to_be_bytes());
        }
        let mut s2 = Vec::new();
        s2.extend(2u32.to_be_bytes());
        s2.extend(132u32.to_be_bytes());
        s2.extend(0u32.to_be_bytes());
        for (n, o) in [(joaat(b"targetAsset"), 4u16), (joaat(b"HDTxd"), 68)] {
            s2.extend(n.to_be_bytes());
            s2.extend([ty::STRING, 0]);
            s2.extend(o.to_be_bytes());
            s2.extend((64u32 << 16).to_be_bytes());
        }
        let idx_len = 12 + 16;
        let mut psch = Vec::new();
        psch.extend(2u32.to_be_bytes());
        psch.extend(root.to_be_bytes());
        psch.extend((idx_len as u32).to_be_bytes());
        psch.extend(item.to_be_bytes());
        psch.extend(((idx_len + s1.len()) as u32).to_be_bytes());
        psch.extend(s1);
        psch.extend(s2);
        let psch = section(b"PSCH", &psch);
        let file = [psin, pmap, psch].concat();

        let p = Pso::parse(&file).unwrap();
        let r = p.root().unwrap();
        let items = r.structs("HDTxdBindingArray");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].string("targetAsset"), Some("v_31a_worklight"));
        assert_eq!(items[1].string("HDTxd"), Some("ch1_01+hi"));
    }
}
