//! Meta: the reflected data format of `.ymap`, `.ytyp` and many `.ymt` files when stored as
//! resources (version 2).
//!
//! A meta resource describes its own types: structure infos (name, size, fields with offsets and
//! types), enum infos, and data blocks each holding an array of one structure type. Pointers
//! between structures are packed `u32`s: the low 12 bits a one-based block id, the next 20 bits a
//! byte offset in that block. Arrays are `{ pointer, u16 count, u16 capacity }` like resources.
//!
//! Known structures are read at fixed offsets ([`MStruct`] accessors); the infos drive generic
//! walks such as XML export.

use crate::res::{Block, Resource};

pub const META_VERSION: u32 = 2;

/// Data types of structure fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FieldType {
    Boolean,
    SignedByte,
    UnsignedByte,
    SignedShort,
    UnsignedShort,
    SignedInt,
    UnsignedInt,
    Float,
    FloatXyz,
    FloatXyzw,
    ByteEnum,
    IntEnum,
    ShortFlags,
    IntFlags1,
    IntFlags2,
    Hash,
    Array,
    ArrayOfChars,
    ArrayOfBytes,
    DataBlockPointer,
    CharPointer,
    StructurePointer,
    Structure,
    Unknown(u8),
}

impl FieldType {
    pub const fn from_code(c: u8) -> Self {
        match c {
            0x01 => Self::Boolean,
            0x10 => Self::SignedByte,
            0x11 => Self::UnsignedByte,
            0x12 => Self::SignedShort,
            0x13 => Self::UnsignedShort,
            0x14 => Self::SignedInt,
            0x15 => Self::UnsignedInt,
            0x21 => Self::Float,
            0x33 => Self::FloatXyz,
            0x34 => Self::FloatXyzw,
            0x60 => Self::ByteEnum,
            0x62 => Self::IntEnum,
            0x64 => Self::ShortFlags,
            0x63 => Self::IntFlags1,
            0x65 => Self::IntFlags2,
            0x4A => Self::Hash,
            0x52 => Self::Array,
            0x40 => Self::ArrayOfChars,
            0x50 => Self::ArrayOfBytes,
            0x59 => Self::DataBlockPointer,
            0x44 => Self::CharPointer,
            0x07 => Self::StructurePointer,
            0x05 => Self::Structure,
            c => Self::Unknown(c),
        }
    }
}

/// One field of a structure info.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub name: u32,
    pub offset: u32,
    pub ty: FieldType,
    /// For arrays: the element type code. For char/byte arrays: their length.
    pub sub: u8,
    /// For arrays: index of the field describing the element.
    pub ref_index: i16,
    /// Struct or enum name hash this field refers to.
    pub ref_key: u32,
}

/// A structure info.
#[derive(Clone, Copy, Debug)]
pub struct StructInfo<'r>(Block<'r>);

impl<'r> StructInfo<'r> {
    pub fn name(&self) -> u32 {
        self.0.u32(0)
    }

    pub fn key(&self) -> u32 {
        self.0.u32(4)
    }

    pub fn size(&self) -> u32 {
        self.0.u32(0x18)
    }

    /// The word after the key, which the game keeps per structure (often `0x400`).
    pub fn unknown(&self) -> u32 {
        self.0.u32(8)
    }

    pub fn fields(&self) -> impl ExactSizeIterator<Item = Field> + use<'r> {
        let n = self.0.i16(0x1E).max(0) as usize;
        let arr = self.0.deref(0x10);
        let n = if arr.is_some() { n } else { 0 };
        (0..n).map(move |i| {
            let f = arr.unwrap().offset(i * 16);
            Field {
                name: f.u32(0),
                offset: f.u32(4),
                ty: FieldType::from_code(f.u8(8)),
                sub: f.u8(9),
                ref_index: f.i16(10),
                ref_key: f.u32(12),
            }
        })
    }
}

/// An enum info: `(name hash, value)` pairs.
#[derive(Clone, Copy, Debug)]
pub struct EnumInfo<'r>(Block<'r>);

impl<'r> EnumInfo<'r> {
    pub fn name(&self) -> u32 {
        self.0.u32(0)
    }

    pub fn key(&self) -> u32 {
        self.0.u32(4)
    }

    pub fn entries(&self) -> impl ExactSizeIterator<Item = (u32, i32)> + use<'r> {
        let n = self.0.i32(0x10).max(0) as usize;
        let arr = self.0.deref(0x08);
        let n = if arr.is_some() { n } else { 0 };
        (0..n).map(move |i| (arr.unwrap().u32(i * 8), arr.unwrap().i32(i * 8 + 4)))
    }
}

/// A meta document over a resource.
#[derive(Clone, Copy, Debug)]
pub struct Meta<'r>(Block<'r>);

impl<'r> Meta<'r> {
    pub fn new(res: &'r Resource<'r>) -> Self {
        Self(res.root())
    }

    pub fn name(&self) -> &'r str {
        self.0.str(0x38).unwrap_or("")
    }

    pub fn struct_infos(&self) -> impl ExactSizeIterator<Item = StructInfo<'r>> + use<'r> {
        let n = self.0.i16(0x48).max(0) as usize;
        let arr = self.0.deref(0x20);
        let n = if arr.is_some() { n } else { 0 };
        (0..n).map(move |i| StructInfo(arr.unwrap().offset(i * 32)))
    }

    pub fn enum_infos(&self) -> impl ExactSizeIterator<Item = EnumInfo<'r>> + use<'r> {
        let n = self.0.i16(0x4A).max(0) as usize;
        let arr = self.0.deref(0x28);
        let n = if arr.is_some() { n } else { 0 };
        (0..n).map(move |i| EnumInfo(arr.unwrap().offset(i * 24)))
    }

    pub fn struct_info(&self, name: u32) -> Option<StructInfo<'r>> {
        self.struct_infos().find(|s| s.name() == name)
    }

    pub fn enum_info(&self, name: u32) -> Option<EnumInfo<'r>> {
        self.enum_infos().find(|e| e.name() == name)
    }

    pub fn block_count(&self) -> usize {
        self.0.i16(0x4C).max(0) as usize
    }

    /// Data block `i` (zero-based): its structure name hash and bytes.
    pub fn block(&self, i: usize) -> Option<(u32, &'r [u8])> {
        if i >= self.block_count() {
            return None;
        }
        let b = self.0.deref(0x30)?.offset(i * 16);
        let len = b.u32(4) as usize;
        let data = b.resource().bytes(b.u64(8), len)?;
        Some((b.u32(0), data))
    }

    /// The block index (zero-based) of the root structure.
    pub fn root_block(&self) -> Option<usize> {
        usize::try_from(self.0.i32(0x1C) - 1).ok()
    }

    /// The root structure.
    pub fn root(&self) -> Option<MStruct<'r>> {
        let i = self.0.i32(0x1C) - 1;
        let (name, data) = self.block(usize::try_from(i).ok()?)?;
        Some(MStruct { meta: *self, name, data })
    }

    /// The structure a packed meta pointer refers to.
    pub fn resolve(&self, ptr: u32) -> Option<MStruct<'r>> {
        let block = (ptr & 0xFFF).checked_sub(1)? as usize;
        let offset = ((ptr >> 12) & 0xF_FFFF) as usize;
        let (name, data) = self.block(block)?;
        Some(MStruct { meta: *self, name, data: data.get(offset..)? })
    }
}

/// A structure instance inside a meta data block: its type's name hash and its bytes (to the end
/// of the block).
#[derive(Clone, Copy)]
pub struct MStruct<'r> {
    pub meta: Meta<'r>,
    pub name: u32,
    pub data: &'r [u8],
}

impl std::fmt::Debug for MStruct<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MStruct({:#010x}, {} bytes)", self.name, self.data.len())
    }
}

macro_rules! mfield {
    ($name:ident, $t:ty) => {
        #[inline(always)]
        pub fn $name(&self, at: usize) -> $t {
            const N: usize = std::mem::size_of::<$t>();
            self.data
                .get(at..at + N)
                .map_or(<$t>::default(), |b| <$t>::from_le_bytes(b.try_into().unwrap()))
        }
    };
}

impl<'r> MStruct<'r> {
    mfield!(u8, u8);
    mfield!(i8, i8);
    mfield!(u16, u16);
    mfield!(i16, i16);
    mfield!(u32, u32);
    mfield!(i32, i32);
    mfield!(f32, f32);

    pub fn vec3(&self, at: usize) -> [f32; 3] {
        [self.f32(at), self.f32(at + 4), self.f32(at + 8)]
    }

    pub fn vec4(&self, at: usize) -> [f32; 4] {
        [self.f32(at), self.f32(at + 4), self.f32(at + 8), self.f32(at + 12)]
    }

    /// A structure embedded at `at`, of type `name`.
    pub fn sub(&self, at: usize, name: u32) -> MStruct<'r> {
        MStruct { meta: self.meta, name, data: self.data.get(at..).unwrap_or(&[]) }
    }

    /// The array header at `at`: the first element and the count.
    pub fn array(&self, at: usize) -> (Option<MStruct<'r>>, usize) {
        let n = self.u16(at + 8) as usize;
        if n == 0 {
            return (None, 0);
        }
        (self.meta.resolve(self.u32(at)), n)
    }

    /// An array of structures of `stride` bytes.
    pub fn structs(
        &self,
        at: usize,
        stride: usize,
    ) -> impl ExactSizeIterator<Item = MStruct<'r>> + use<'r> {
        let (first, n) = self.array(at);
        let n = if first.is_some() { n } else { 0 };
        (0..n).map(move |i| {
            let f = first.unwrap();
            MStruct { meta: f.meta, name: f.name, data: f.data.get(i * stride..).unwrap_or(&[]) }
        })
    }

    /// An array of structure pointers, resolved. Each element knows its own type, so arrays of
    /// base types (archetypes, entities) yield the derived structures.
    pub fn struct_ptrs(&self, at: usize) -> impl Iterator<Item = MStruct<'r>> + use<'r> {
        let (first, n) = self.array(at);
        let n = if first.is_some() { n } else { 0 };
        let meta = self.meta;
        (0..n).filter_map(move |i| meta.resolve(first.unwrap().u32(i * 8)))
    }

    /// An array of `u32` (hashes, flags).
    pub fn u32s(&self, at: usize) -> impl ExactSizeIterator<Item = u32> + use<'r> {
        let (first, n) = self.array(at);
        let n = if first.is_some() { n } else { 0 };
        (0..n).map(move |i| first.unwrap().u32(i * 4))
    }

    /// The raw bytes of an array of `elem`-byte items.
    pub fn array_bytes(&self, at: usize, elem: usize) -> &'r [u8] {
        let (first, n) = self.array(at);
        first.map_or(&[], |f| &f.data[..(n * elem).min(f.data.len())])
    }

    /// A `CharPointer` string at `at`.
    pub fn char_ptr(&self, at: usize) -> &'r str {
        let s = self.array_bytes(at, 1);
        let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        std::str::from_utf8(&s[..n]).unwrap_or("")
    }
}
