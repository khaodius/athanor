//! Paged resources: the system and graphics page blocks every `RSC7` file inflates to, and
//! typed reads through the virtual pointers that link the blocks.
//!
//! A pointer is `0x5000_0000 + offset` into the system pages or `0x6000_0000 + offset` into the
//! graphics pages. Blocks are read in place: a view is a resource plus a byte offset, and a field
//! read is a bounds-checked little-endian load. A read out of range yields zero rather than a
//! panic, because modded files routinely carry broken pointers and one bad block must not take
//! down a whole map.

use std::borrow::Cow;

use athanor_rpf::{PageFlags, RSC7_MAGIC, deflate, inflate, resource_header};

pub const SYSTEM_BASE: u64 = 0x5000_0000;
pub const GRAPHICS_BASE: u64 = 0x6000_0000;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not an RSC7 resource")]
    NotResource,
    #[error("resource data does not inflate")]
    Inflate,
    #[error("resource version {found} where {expected} was expected")]
    Version { found: u32, expected: u32 },
    #[error("resource is too small for its root block")]
    Truncated,
}

/// The inflated pages of one resource. Owns or borrows them; views borrow from it.
#[derive(Debug, Clone)]
pub struct Resource<'a> {
    data: Cow<'a, [u8]>,
    system_len: usize,
    pub version: u32,
    pub system_flags: PageFlags,
    pub graphics_flags: PageFlags,
}

impl<'a> Resource<'a> {
    /// Pages already inflated, as `Archive::read` returns them.
    pub fn from_pages(data: Cow<'a, [u8]>, system: PageFlags, graphics: PageFlags) -> Self {
        let system_len = (system.size() as usize).min(data.len());
        let version = (system.version() << 4) | graphics.version();
        Self { data, system_len, version, system_flags: system, graphics_flags: graphics }
    }

    /// A standalone `.ydr`/`.ytd`/... file: the 16-byte header, then deflated pages.
    pub fn from_file(file: &[u8]) -> Result<Resource<'static>, Error> {
        if file.len() < 16 || u32::from_le_bytes(file[0..4].try_into().unwrap()) != RSC7_MAGIC {
            return Err(Error::NotResource);
        }
        let system = PageFlags(u32::from_le_bytes(file[8..12].try_into().unwrap()));
        let graphics = PageFlags(u32::from_le_bytes(file[12..16].try_into().unwrap()));
        let total = system.size() as usize + graphics.size() as usize;
        let data = inflate(&file[16..], total).ok_or(Error::Inflate)?;
        let version = u32::from_le_bytes(file[4..8].try_into().unwrap());
        let mut r = Resource::from_pages(Cow::Owned(data), system, graphics);
        r.version = version;
        Ok(r)
    }

    /// The pages, for patching fields in place before [`to_file`](Self::to_file).
    pub fn pages_mut(&mut self) -> &mut [u8] {
        self.data.to_mut()
    }

    /// Byte offset of `bytes` (a slice borrowed from these pages) from the start of the pages.
    pub fn offset_of(&self, bytes: &[u8]) -> Option<usize> {
        let base = self.data.as_ptr() as usize;
        let p = bytes.as_ptr() as usize;
        (p >= base && p + bytes.len() <= base + self.data.len()).then(|| p - base)
    }

    /// The resource as a standalone `RSC7` file, with the same page layout.
    pub fn to_file(&self, level: i32) -> Vec<u8> {
        let mut out = resource_header(self.system_flags, self.graphics_flags).to_vec();
        out.extend_from_slice(&deflate(&self.data, level));
        out
    }

    pub fn expect_version(&self, expected: u32) -> Result<(), Error> {
        if self.version != expected {
            return Err(Error::Version { found: self.version, expected });
        }
        Ok(())
    }

    #[inline]
    pub fn system(&self) -> &[u8] {
        &self.data[..self.system_len]
    }

    #[inline]
    pub fn graphics(&self) -> &[u8] {
        &self.data[self.system_len..]
    }

    /// The root block, at the start of the system pages.
    #[inline]
    pub fn root(&self) -> Block<'_> {
        Block { res: self, seg: Seg::System, off: 0 }
    }

    /// The block a pointer refers to, or `None` for a null or out-of-range pointer.
    #[inline]
    pub fn at(&self, ptr: u64) -> Option<Block<'_>> {
        let (seg, off) = match ptr & 0xF000_0000 {
            SYSTEM_BASE => (Seg::System, (ptr & 0x0FFF_FFFF) as usize),
            GRAPHICS_BASE => (Seg::Graphics, (ptr & 0x0FFF_FFFF) as usize),
            _ => return None,
        };
        let b = Block { res: self, seg, off };
        (off < b.seg_bytes().len()).then_some(b)
    }

    /// `len` bytes at a pointer, cut short at the end of its page block.
    #[inline]
    pub fn bytes(&self, ptr: u64, len: usize) -> Option<&[u8]> {
        let b = self.at(ptr)?;
        let s = &b.seg_bytes()[b.off..];
        Some(&s[..len.min(s.len())])
    }

    /// A NUL-terminated string at a pointer.
    pub fn str_at(&self, ptr: u64) -> Option<&str> {
        std::str::from_utf8(self.cstr_at(ptr)?).ok()
    }

    /// The bytes of the zero-terminated string at `ptr`, whatever their encoding (names made in
    /// Latin-1 tools are not UTF-8).
    pub fn cstr_at(&self, ptr: u64) -> Option<&[u8]> {
        let b = self.at(ptr)?;
        let s = &b.seg_bytes()[b.off..];
        let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        Some(&s[..n])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seg {
    System,
    Graphics,
}

/// A position inside a resource. Copy, two words plus a tag; field reads never panic.
#[derive(Clone, Copy)]
pub struct Block<'r> {
    res: &'r Resource<'r>,
    seg: Seg,
    off: usize,
}

impl std::fmt::Debug for Block<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Block({:?}+{:#x})", self.seg, self.off)
    }
}

macro_rules! field {
    ($name:ident, $t:ty) => {
        #[inline(always)]
        pub fn $name(&self, at: usize) -> $t {
            const N: usize = std::mem::size_of::<$t>();
            match self.seg_bytes().get(self.off + at..self.off + at + N) {
                Some(b) => <$t>::from_le_bytes(b.try_into().unwrap()),
                None => <$t>::default(),
            }
        }
    };
}

impl<'r> Block<'r> {
    #[inline(always)]
    fn seg_bytes(&self) -> &'r [u8] {
        match self.seg {
            Seg::System => self.res.system(),
            Seg::Graphics => self.res.graphics(),
        }
    }

    #[inline]
    pub fn resource(&self) -> &'r Resource<'r> {
        self.res
    }

    /// The block's own virtual pointer.
    #[inline]
    pub fn ptr(&self) -> u64 {
        let base = if self.seg == Seg::System { SYSTEM_BASE } else { GRAPHICS_BASE };
        base + self.off as u64
    }

    /// The bytes from this block to the end of its page block.
    #[inline]
    pub fn tail(&self) -> &'r [u8] {
        &self.seg_bytes()[self.off.min(self.seg_bytes().len())..]
    }

    /// `len` bytes from `at`, cut short at the end of the page block.
    #[inline]
    pub fn slice(&self, at: usize, len: usize) -> &'r [u8] {
        let t = self.tail();
        let s = at.min(t.len());
        &t[s..(s + len).min(t.len())]
    }

    #[inline]
    pub fn offset(&self, by: usize) -> Block<'r> {
        Block { res: self.res, seg: self.seg, off: self.off + by }
    }

    field!(u8, u8);
    field!(u16, u16);
    field!(u32, u32);
    field!(u64, u64);
    field!(i16, i16);
    field!(i32, i32);
    field!(f32, f32);

    #[inline]
    pub fn vec3(&self, at: usize) -> [f32; 3] {
        [self.f32(at), self.f32(at + 4), self.f32(at + 8)]
    }

    #[inline]
    pub fn vec4(&self, at: usize) -> [f32; 4] {
        [self.f32(at), self.f32(at + 4), self.f32(at + 8), self.f32(at + 12)]
    }

    /// The block the pointer stored at `at` refers to.
    #[inline]
    pub fn deref(&self, at: usize) -> Option<Block<'r>> {
        self.res.at(self.u64(at))
    }

    /// The string the pointer stored at `at` refers to.
    #[inline]
    pub fn str(&self, at: usize) -> Option<&'r str> {
        self.res.str_at(self.u64(at))
    }

    /// The raw bytes of the zero-terminated string a pointer at `at` points to.
    pub fn cstr(&self, at: usize) -> Option<&'r [u8]> {
        self.res.cstr_at(self.u64(at))
    }

    /// A `{ u64 pointer, u16 count, u16 capacity }` list header at `at`: the array and its count.
    #[inline]
    pub fn list(&self, at: usize) -> (Option<Block<'r>>, usize) {
        (self.deref(at), self.u16(at + 8) as usize)
    }

    /// A list of pointers at `at`, resolved; null and broken entries are skipped.
    pub fn ptr_list(&self, at: usize) -> impl Iterator<Item = Block<'r>> + use<'r> {
        let (arr, n) = self.list(at);
        let res = self.res;
        (0..if arr.is_some() { n } else { 0 }).filter_map(move |i| res.at(arr.unwrap().u64(i * 8)))
    }

    /// A list of `u32` at `at`.
    pub fn u32_list(&self, at: usize) -> impl ExactSizeIterator<Item = u32> + use<'r> {
        let (arr, n) = self.list(at);
        let n = if arr.is_some() { n } else { 0 };
        (0..n).map(move |i| arr.unwrap().u32(i * 4))
    }

    /// A list of fixed-size structs at `at`, as blocks.
    pub fn struct_list(
        &self,
        at: usize,
        stride: usize,
    ) -> impl ExactSizeIterator<Item = Block<'r>> + use<'r> {
        let (arr, n) = self.list(at);
        let n = if arr.is_some() { n } else { 0 };
        (0..n).map(move |i| arr.unwrap().offset(i * stride))
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    use super::*;

    /// A resource from hand-written system and graphics pages.
    pub fn resource(system: Vec<u8>, graphics: Vec<u8>) -> Resource<'static> {
        let system_len = system.len();
        let mut data = system;
        data.extend_from_slice(&graphics);
        Resource {
            data: Cow::Owned(data),
            system_len,
            version: 0,
            system_flags: PageFlags(0),
            graphics_flags: PageFlags(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::resource;
    use super::*;

    #[test]
    fn pointers_and_bounds() {
        let mut sys = vec![0u8; 64];
        sys[0..8].copy_from_slice(&(SYSTEM_BASE + 32).to_le_bytes());
        sys[8..10].copy_from_slice(&2u16.to_le_bytes());
        sys[32..36].copy_from_slice(&7u32.to_le_bytes());
        sys[36..40].copy_from_slice(&9u32.to_le_bytes());
        sys[48..52].copy_from_slice(b"abc\0");
        let r = resource(sys, vec![1, 2, 3]);
        let root = r.root();
        assert_eq!(root.u32_list(0).collect::<Vec<_>>(), [7, 9]);
        assert_eq!(r.str_at(SYSTEM_BASE + 48), Some("abc"));
        assert_eq!(r.bytes(GRAPHICS_BASE + 1, 10), Some(&[2u8, 3][..]));
        assert!(r.at(SYSTEM_BASE + 64).is_none());
        assert!(r.at(0).is_none());
        assert_eq!(root.u64(60), 0, "a read past the end is zero");
    }
}
