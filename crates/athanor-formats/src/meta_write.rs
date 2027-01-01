//! Writing meta resources: data blocks of structures, the structure and enum infos that
//! describe them, and the paged `RSC7` file around them, as CodeWalker's `MetaBuilder` and its
//! resource builder lay them out.
//!
//! Infos are not made up: a [`Schema`] collects them from the game's own files, and a written
//! file carries the infos of every structure it holds and every structure or enum those refer
//! to. [`MetaWriter::copy_struct`] copies a structure out of a parsed file with everything it
//! points to, which is how files are rebuilt with some parts replaced.

use std::collections::BTreeMap;

use athanor_rpf::{PageFlags, deflate, resource_header};

use crate::meta::{Field, FieldType, Meta};

/// Block type names for data that is not a structure, as the game names them.
pub const HASH: u32 = 0x4A;
pub const STRING: u32 = 0x10;
pub const POINTER: u32 = 0x7;
pub const UINT: u32 = 0x15;
pub const FLOAT: u32 = 0x21;
pub const BYTE: u32 = 0x11;
/// The name of an info entry that describes an array's elements.
const ARRAY_INFO: u32 = 0x100;
/// Blocks take new items until they reach this size; arrays are never split.
const MAX_BLOCK: usize = 0x4000;
const SYSTEM_BASE: u64 = 0x5000_0000;
const META_VFT: u32 = 0x405B_C808;

#[derive(Debug, Clone, PartialEq)]
pub struct StructDef {
    pub name: u32,
    pub key: u32,
    pub unknown: u32,
    pub size: u32,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDef {
    pub name: u32,
    pub key: u32,
    pub entries: Vec<(u32, i32)>,
}

/// Structure and enum infos by name.
#[derive(Debug, Clone, Default)]
pub struct Schema {
    pub structs: BTreeMap<u32, StructDef>,
    pub enums: BTreeMap<u32, EnumDef>,
}

impl Schema {
    /// Takes every info a file holds that is not known yet.
    pub fn absorb(&mut self, m: &Meta<'_>) {
        for s in m.struct_infos() {
            self.structs.entry(s.name()).or_insert_with(|| StructDef {
                name: s.name(),
                key: s.key(),
                unknown: s.unknown(),
                size: s.size(),
                fields: s.fields().collect(),
            });
        }
        for e in m.enum_infos() {
            self.enums.entry(e.name()).or_insert_with(|| EnumDef {
                name: e.name(),
                key: e.key(),
                entries: e.entries().collect(),
            });
        }
    }

    pub fn has(&self, name: u32) -> bool {
        self.structs.contains_key(&name)
    }

    pub fn size_of(&self, name: u32) -> Option<usize> {
        self.structs.get(&name).map(|s| s.size as usize)
    }
}

pub const fn type_code(t: FieldType) -> u8 {
    match t {
        FieldType::Boolean => 0x01,
        FieldType::SignedByte => 0x10,
        FieldType::UnsignedByte => 0x11,
        FieldType::SignedShort => 0x12,
        FieldType::UnsignedShort => 0x13,
        FieldType::SignedInt => 0x14,
        FieldType::UnsignedInt => 0x15,
        FieldType::Float => 0x21,
        FieldType::FloatXyz => 0x33,
        FieldType::FloatXyzw => 0x34,
        FieldType::ByteEnum => 0x60,
        FieldType::IntEnum => 0x62,
        FieldType::ShortFlags => 0x64,
        FieldType::IntFlags1 => 0x63,
        FieldType::IntFlags2 => 0x65,
        FieldType::Hash => 0x4A,
        FieldType::Array => 0x52,
        FieldType::ArrayOfChars => 0x40,
        FieldType::ArrayOfBytes => 0x50,
        FieldType::DataBlockPointer => 0x59,
        FieldType::CharPointer => 0x44,
        FieldType::StructurePointer => 0x07,
        FieldType::Structure => 0x05,
        FieldType::Unknown(c) => c,
    }
}

/// Bytes one array element of a primitive type takes.
fn primitive_size(t: FieldType) -> usize {
    match t {
        FieldType::Boolean
        | FieldType::SignedByte
        | FieldType::UnsignedByte
        | FieldType::ByteEnum => 1,
        FieldType::SignedShort | FieldType::UnsignedShort | FieldType::ShortFlags => 2,
        FieldType::FloatXyz | FieldType::FloatXyzw => 16,
        FieldType::StructurePointer => 8,
        _ => 4,
    }
}

/// A packed meta pointer: one-based block id and byte offset.
#[inline]
pub const fn pointer(block: usize, offset: usize) -> u32 {
    ((block as u32 + 1) & 0xFFF) | (((offset as u32) & 0xF_FFFF) << 12)
}

#[inline]
fn wr32(d: &mut [u8], at: usize, v: u32) {
    if let Some(b) = d.get_mut(at..at + 4) {
        b.copy_from_slice(&v.to_le_bytes());
    }
}

#[inline]
fn rd32(d: &[u8], at: usize) -> u32 {
    d.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}

/// Writes an array header `{ pointer, 0, count, capacity, 0 }` at `at`.
pub fn write_array(d: &mut [u8], at: usize, ptr: u32, count: usize) {
    let Some(b) = d.get_mut(at..at + 16) else { return };
    b.fill(0);
    if count == 0 {
        return;
    }
    b[0..4].copy_from_slice(&ptr.to_le_bytes());
    b[8..10].copy_from_slice(&(count as u16).to_le_bytes());
    b[10..12].copy_from_slice(&(count as u16).to_le_bytes());
}

/// Data blocks being built.
#[derive(Debug, Default)]
pub struct MetaWriter {
    blocks: Vec<(u32, Vec<u8>)>,
    root: usize,
}

impl MetaWriter {
    /// A writer whose first block holds the root structure, filled in by
    /// [`set_root`](Self::set_root).
    pub fn new(root_type: u32, root_size: usize) -> Self {
        Self { blocks: vec![(root_type, vec![0u8; root_size.div_ceil(16) * 16])], root: 0 }
    }

    pub fn set_root(&mut self, bytes: &[u8]) {
        let r = &mut self.blocks[self.root].1;
        let n = bytes.len().min(r.len());
        r[..n].copy_from_slice(&bytes[..n]);
    }

    fn block_for(&mut self, ty: u32, len: usize) -> usize {
        let fits = |(i, b): &(usize, &(u32, Vec<u8>))| {
            *i != self.root && b.0 == ty && (b.1.is_empty() || b.1.len() + len <= MAX_BLOCK)
        };
        match self.blocks.iter().enumerate().find(fits) {
            Some((i, _)) => i,
            None => {
                self.blocks.push((ty, Vec::new()));
                self.blocks.len() - 1
            }
        }
    }

    /// Adds bytes (one structure, or an array's elements together) to a block of type `ty`,
    /// padded to 16 so the next item is aligned. Returns the pointer to them.
    pub fn add(&mut self, ty: u32, data: &[u8]) -> u32 {
        let len = data.len().div_ceil(16).max(1) * 16;
        let b = self.block_for(ty, len);
        let block = &mut self.blocks[b].1;
        let at = block.len();
        block.extend_from_slice(data);
        block.resize(at + len, 0);
        pointer(b, at)
    }

    /// Adds data in a block of its own (a `DataBlockPointer` target).
    pub fn add_block(&mut self, ty: u32, data: &[u8]) -> u32 {
        self.blocks.push((ty, data.to_vec()));
        pointer(self.blocks.len() - 1, 0)
    }

    /// Adds a NUL-terminated string.
    pub fn add_string(&mut self, s: &str) -> u32 {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        let b = self.block_for(STRING, v.len());
        let block = &mut self.blocks[b].1;
        let at = block.len();
        block.extend_from_slice(&v);
        pointer(b, at)
    }

    /// Adds an array of structure pointers.
    pub fn add_pointers(&mut self, ptrs: &[u32]) -> u32 {
        let mut v = Vec::with_capacity(ptrs.len() * 8);
        for p in ptrs {
            v.extend_from_slice(&p.to_le_bytes());
            v.extend_from_slice(&[0; 4]);
        }
        self.add(POINTER, &v)
    }

    /// Copies the structure `bytes` of type `ty` out of `src`, with everything it points to,
    /// and returns the copy with its pointers remapped into this writer. Fields `skip` names
    /// are left as they are in `bytes` (the caller fills them).
    pub fn copy_struct(
        &mut self,
        schema: &Schema,
        src: &Meta<'_>,
        ty: u32,
        bytes: &[u8],
        skip: &dyn Fn(u32) -> bool,
    ) -> Vec<u8> {
        let Some(def) = schema.structs.get(&ty) else {
            return bytes.to_vec();
        };
        let size = def.size as usize;
        let mut out = bytes.get(..size).unwrap_or(bytes).to_vec();
        out.resize(size, 0);
        for f in &def.fields {
            if f.name == ARRAY_INFO || skip(f.name) {
                continue;
            }
            let at = f.offset as usize;
            match f.ty {
                FieldType::Structure => {
                    let sub_size = schema.size_of(f.ref_key).unwrap_or(0);
                    let sub = out.get(at..at + sub_size).map(<[u8]>::to_vec).unwrap_or_default();
                    let copied = self.copy_struct(schema, src, f.ref_key, &sub, skip);
                    if let Some(d) = out.get_mut(at..at + copied.len()) {
                        d.copy_from_slice(&copied);
                    }
                }
                FieldType::StructurePointer => {
                    let p = rd32(&out, at);
                    let np = self.copy_pointer(schema, src, p);
                    wr32(&mut out, at, np);
                }
                FieldType::Array => {
                    let elem = def.fields.get(f.ref_index.max(0) as usize).copied();
                    let (ptr, n) = (rd32(&out, at), rd32(&out, at + 8) as usize & 0xFFFF);
                    let np = match elem {
                        Some(e) if n > 0 && ptr != 0 => self.copy_array(schema, src, ptr, n, e),
                        _ => 0,
                    };
                    write_array(&mut out, at, np, if np == 0 { 0 } else { n });
                }
                FieldType::CharPointer => {
                    let (ptr, n) = (rd32(&out, at), rd32(&out, at + 8) as usize & 0xFFFF);
                    let np = src
                        .resolve(ptr)
                        .map(|s| {
                            let raw = s.data.get(..n.min(s.data.len())).unwrap_or(&[]);
                            let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
                            self.add_string(&String::from_utf8_lossy(&raw[..end]))
                        })
                        .unwrap_or(0);
                    write_array(&mut out, at, np, if np == 0 { 0 } else { n });
                }
                FieldType::DataBlockPointer => {
                    // The data runs to the end of its block, which holds nothing else.
                    let p = rd32(&out, at);
                    let np = src.resolve(p).map_or(0, |s| self.add_block(s.name, s.data));
                    wr32(&mut out, at, np);
                }
                _ => {}
            }
        }
        out
    }

    /// Copies the structure a pointer refers to, typed by its block; returns the new pointer.
    fn copy_pointer(&mut self, schema: &Schema, src: &Meta<'_>, p: u32) -> u32 {
        let Some(s) = src.resolve(p) else { return 0 };
        let copied = self.copy_struct(schema, src, s.name, s.data, &|_| false);
        self.add(s.name, &copied)
    }

    fn copy_array(
        &mut self,
        schema: &Schema,
        src: &Meta<'_>,
        ptr: u32,
        n: usize,
        elem: Field,
    ) -> u32 {
        let Some(first) = src.resolve(ptr) else { return 0 };
        match elem.ty {
            FieldType::StructurePointer => {
                let ptrs: Vec<u32> = (0..n)
                    .map(|i| {
                        let p = rd32(first.data, i * 8);
                        self.copy_pointer(schema, src, p)
                    })
                    .collect();
                let mut v = Vec::with_capacity(n * 8);
                for p in ptrs {
                    v.extend_from_slice(&p.to_le_bytes());
                    v.extend_from_slice(&[0; 4]);
                }
                self.add(first.name, &v)
            }
            FieldType::Structure => {
                let stride = schema.size_of(elem.ref_key).unwrap_or(0);
                let mut v = Vec::with_capacity(n * stride);
                for i in 0..n {
                    let at = i * stride;
                    let item = first.data.get(at..at + stride).unwrap_or(&[]);
                    v.extend(self.copy_struct(schema, src, elem.ref_key, item, &|_| false));
                }
                self.add(first.name, &v)
            }
            t => {
                let len = (n * primitive_size(t)).min(first.data.len());
                self.add(first.name, &first.data[..len])
            }
        }
    }

    /// The finished `RSC7` file: version 2, the meta header, infos of every structure held or
    /// referred to (as far as `schema` knows them), the blocks and the name.
    pub fn finish(&self, schema: &Schema, name: &str) -> Vec<u8> {
        // The infos to include: the blocks' types and whatever their fields refer to.
        let mut want: Vec<u32> = self.blocks.iter().map(|b| b.0).collect();
        let mut structs: BTreeMap<u32, &StructDef> = BTreeMap::new();
        let mut enums: BTreeMap<u32, &EnumDef> = BTreeMap::new();
        while let Some(n) = want.pop() {
            if let Some(e) = schema.enums.get(&n) {
                enums.insert(n, e);
            }
            let Some(s) = schema.structs.get(&n) else { continue };
            if structs.insert(n, s).is_some() {
                continue;
            }
            want.extend(s.fields.iter().filter(|f| f.ref_key != 0).map(|f| f.ref_key));
        }

        // Layout, in order: header, page info, struct infos, their entries, enum infos, their
        // entries, the block table, each block, the name. Blocks stay inside one page.
        const PAGES_INFO: usize = 16 + 8 * 128;
        let mut items: Vec<usize> = Vec::new();
        items.push(0x70);
        items.push(PAGES_INFO);
        items.push(structs.len() * 32);
        let s_entries: Vec<usize> = structs.values().map(|s| s.fields.len() * 16).collect();
        items.extend(&s_entries);
        items.push(enums.len() * 24);
        let e_entries: Vec<usize> = enums.values().map(|e| e.entries.len() * 8).collect();
        items.extend(&e_entries);
        items.push(self.blocks.len() * 16);
        items.extend(self.blocks.iter().map(|b| b.1.len()));
        items.push(name.len() + 1);

        let largest = items.iter().copied().max().unwrap_or(0);
        let mut page = 0x2000usize;
        while page < largest {
            page *= 2;
        }
        let (pos, pages) = loop {
            let mut pos = Vec::with_capacity(items.len());
            let (mut count, mut cur) = (0usize, 0usize);
            for &len in &items {
                if len == 0 {
                    pos.push(0);
                    continue;
                }
                if count * page < cur + len + 16 {
                    count += 1;
                    cur = page * (count - 1);
                }
                pos.push(cur);
                cur = (cur + len).div_ceil(16) * 16;
            }
            if count < 128 {
                break (pos, count.max(1));
            }
            page *= 2;
        };
        let mut d = vec![0u8; pages * page];
        let va = |p: usize| SYSTEM_BASE + p as u64;
        let put = |d: &mut Vec<u8>, at: usize, b: &[u8]| d[at..at + b.len()].copy_from_slice(b);

        let mut k = 0;
        let mut next = || {
            let p = pos[k];
            k += 1;
            p
        };
        let header = next();
        let pages_info = next();
        let s_table = next();
        let s_entry_pos: Vec<usize> = s_entries.iter().map(|_| next()).collect();
        let e_table = next();
        let e_entry_pos: Vec<usize> = e_entries.iter().map(|_| next()).collect();
        let b_table = next();
        let b_pos: Vec<usize> = self.blocks.iter().map(|_| next()).collect();
        let name_pos = next();

        // The header.
        put(&mut d, header, &META_VFT.to_le_bytes());
        put(&mut d, header + 4, &1u32.to_le_bytes());
        put(&mut d, header + 8, &va(pages_info).to_le_bytes());
        put(&mut d, header + 0x10, &0x5052_4430u32.to_le_bytes());
        put(&mut d, header + 0x14, &0x79u16.to_le_bytes());
        put(&mut d, header + 0x1C, &(self.root as i32 + 1).to_le_bytes());
        let opt = |n: usize, p: usize| if n > 0 { va(p) } else { 0 };
        put(&mut d, header + 0x20, &opt(structs.len(), s_table).to_le_bytes());
        put(&mut d, header + 0x28, &opt(enums.len(), e_table).to_le_bytes());
        put(&mut d, header + 0x30, &opt(self.blocks.len(), b_table).to_le_bytes());
        put(&mut d, header + 0x38, &opt(name.len(), name_pos).to_le_bytes());
        put(&mut d, header + 0x48, &(structs.len() as i16).to_le_bytes());
        put(&mut d, header + 0x4A, &(enums.len() as i16).to_le_bytes());
        put(&mut d, header + 0x4C, &(self.blocks.len() as i16).to_le_bytes());
        d[pages_info + 8] = pages as u8;

        for (i, s) in structs.values().enumerate() {
            let at = s_table + i * 32;
            put(&mut d, at, &s.name.to_le_bytes());
            put(&mut d, at + 4, &s.key.to_le_bytes());
            put(&mut d, at + 8, &s.unknown.to_le_bytes());
            put(&mut d, at + 0x10, &opt(s.fields.len(), s_entry_pos[i]).to_le_bytes());
            put(&mut d, at + 0x18, &s.size.to_le_bytes());
            put(&mut d, at + 0x1E, &(s.fields.len() as i16).to_le_bytes());
            for (j, f) in s.fields.iter().enumerate() {
                let at = s_entry_pos[i] + j * 16;
                put(&mut d, at, &f.name.to_le_bytes());
                put(&mut d, at + 4, &f.offset.to_le_bytes());
                d[at + 8] = type_code(f.ty);
                d[at + 9] = f.sub;
                put(&mut d, at + 10, &f.ref_index.to_le_bytes());
                put(&mut d, at + 12, &f.ref_key.to_le_bytes());
            }
        }
        for (i, e) in enums.values().enumerate() {
            let at = e_table + i * 24;
            put(&mut d, at, &e.name.to_le_bytes());
            put(&mut d, at + 4, &e.key.to_le_bytes());
            put(&mut d, at + 8, &opt(e.entries.len(), e_entry_pos[i]).to_le_bytes());
            put(&mut d, at + 0x10, &(e.entries.len() as i32).to_le_bytes());
            for (j, (n, v)) in e.entries.iter().enumerate() {
                let at = e_entry_pos[i] + j * 8;
                put(&mut d, at, &n.to_le_bytes());
                put(&mut d, at + 4, &v.to_le_bytes());
            }
        }
        for (i, (ty, data)) in self.blocks.iter().enumerate() {
            let at = b_table + i * 16;
            put(&mut d, at, &ty.to_le_bytes());
            put(&mut d, at + 4, &(data.len() as u32).to_le_bytes());
            put(&mut d, at + 8, &opt(data.len(), b_pos[i]).to_le_bytes());
            put(&mut d, b_pos[i], data);
        }
        if !name.is_empty() {
            put(&mut d, name_pos, name.as_bytes());
        }

        // Version 2: the low nibble, which the graphics flags carry.
        let system = PageFlags(page_flags(pages as u32, page as u32, 0));
        let graphics = PageFlags(2 << 28);
        let mut out = resource_header(system, graphics).to_vec();
        out.extend(deflate(&d, 9));
        out
    }
}

/// System page flags for `count` pages of `size` bytes, as CodeWalker encodes them.
pub fn page_flags(count: u32, size: u32, version: u32) -> u32 {
    let mut shift = 0;
    let mut s = size;
    while s > 0x200 {
        shift += 1;
        s >>= 1;
    }
    ((version & 0xF) << 28)
        | ((count & 1) << 27)
        | (((count >> 1) & 1) << 26)
        | (((count >> 2) & 1) << 25)
        | (((count >> 3) & 1) << 24)
        | (((count >> 4) & 0x7F) << 17)
        | (shift & 0xF)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::res::Resource;
    use athanor_crypto::hash::joaat;

    fn field(name: &str, offset: u32, ty: u8, ref_index: i16, ref_key: u32) -> Field {
        Field {
            name: if name.is_empty() { ARRAY_INFO } else { joaat(name.as_bytes()) },
            offset,
            ty: FieldType::from_code(ty),
            sub: 0,
            ref_index,
            ref_key,
        }
    }

    fn schema() -> Schema {
        let (thing, item) = (joaat(b"Thing"), joaat(b"Item"));
        let mut s = Schema::default();
        s.structs.insert(
            thing,
            StructDef {
                name: thing,
                key: 1,
                unknown: 0x400,
                size: 64,
                fields: vec![
                    field("id", 0, 0x15, 0, 0),
                    field("", 0, 0x07, 0, 0),
                    field("items", 16, 0x52, 1, 0),
                    field("", 0, 0x4A, 0, 0),
                    field("hashes", 32, 0x52, 3, 0),
                    field("label", 48, 0x44, 0, 0),
                ],
            },
        );
        s.structs.insert(
            item,
            StructDef {
                name: item,
                key: 2,
                unknown: 0x400,
                size: 16,
                fields: vec![field("value", 0, 0x21, 0, 0)],
            },
        );
        s
    }

    fn sample(s: &Schema) -> Vec<u8> {
        let (thing, item) = (joaat(b"Thing"), joaat(b"Item"));
        let mut w = MetaWriter::new(thing, 64);
        let ptrs: Vec<u32> = (0..3)
            .map(|i| {
                let mut b = [0u8; 16];
                b[..4].copy_from_slice(&(i as f32 + 0.5).to_le_bytes());
                w.add(item, &b)
            })
            .collect();
        let items = w.add_pointers(&ptrs);
        let hashes = w.add(HASH, &[1, 0, 0, 0, 2, 0, 0, 0]);
        let label = w.add_string("hello");
        let mut root = [0u8; 64];
        root[..4].copy_from_slice(&7u32.to_le_bytes());
        write_array(&mut root, 16, items, 3);
        write_array(&mut root, 32, hashes, 2);
        write_array(&mut root, 48, label, 6);
        w.set_root(&root);
        w.finish(s, "test")
    }

    #[test]
    fn writes_a_meta_that_reads_back() {
        let s = schema();
        let file = sample(&s);
        let res = Resource::from_file(&file).unwrap();
        assert_eq!(res.version, 2);
        let m = Meta::new(&res);
        assert_eq!(m.name(), "test");
        assert_eq!(m.struct_infos().len(), 2);
        let root = m.root().unwrap();
        assert_eq!(root.name, joaat(b"Thing"));
        assert_eq!(root.u32(0), 7);
        let values: Vec<f32> = root.struct_ptrs(16).map(|i| i.f32(0)).collect();
        assert_eq!(values, [0.5, 1.5, 2.5]);
        assert_eq!(root.u32s(32).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(root.char_ptr(48), "hello");
        let mut back = Schema::default();
        back.absorb(&m);
        assert_eq!(back.structs, s.structs);
    }

    #[test]
    fn copies_a_structure_with_what_it_points_to() {
        let s = schema();
        let file = sample(&s);
        let res = Resource::from_file(&file).unwrap();
        let m = Meta::new(&res);
        let root = m.root().unwrap();
        let mut w = MetaWriter::new(root.name, 64);
        let copy = w.copy_struct(&s, &m, root.name, root.data, &|_| false);
        w.set_root(&copy);
        let out = w.finish(&s, "copy");
        let res2 = Resource::from_file(&out).unwrap();
        let r2 = Meta::new(&res2).root().unwrap();
        assert_eq!(r2.struct_ptrs(16).map(|i| i.f32(0)).collect::<Vec<_>>(), [0.5, 1.5, 2.5]);
        assert_eq!(r2.u32s(32).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(r2.char_ptr(48), "hello");
    }

    #[test]
    fn page_flags_hold_the_size() {
        let f = PageFlags(page_flags(5, 0x4000, 1));
        assert_eq!(f.size(), 5 * 0x4000);
        assert_eq!(f.version(), 1);
    }
}
