//! Building paged resources from blocks: system blocks that point at each other and at graphics
//! blocks, laid out in pages of five sizes the way CodeWalker's `ResourceBuilder.AssignPositions2`
//! packs them, so a large texture or vertex buffer gets a page of its own size instead of every
//! page growing to fit it. The pointer fields are filled in once every block has its place.
//!
//! ```ignore
//! let mut b = Builder::new();
//! let root = b.system(root_bytes);          // the first system block is the root
//! let name = b.system(b"name\0".to_vec());
//! let pix = b.graphics(pixels);
//! b.ptr(root, 0x28, name, 0);
//! b.ptr(root, 0x70, pix, 0);
//! let file = b.build(13, true);
//! ```

use athanor_rpf::{PageFlags, deflate, resource_header};

use crate::res::{GRAPHICS_BASE, SYSTEM_BASE};

const ALIGN: usize = 16;
/// Bytes the root's `ResourcePagesInfo` takes while pages are laid out: room for 128 pages.
pub const PAGES_INFO: usize = 16 + 8 * 128;

/// A block added to a [`Builder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId {
    graphics: bool,
    index: u32,
}

impl BlockId {
    pub fn is_graphics(self) -> bool {
        self.graphics
    }
}

#[derive(Debug, Clone, Copy)]
struct Reloc {
    from: BlockId,
    at: usize,
    to: BlockId,
    offset: u64,
}

/// Blocks and the pointers between them, built into an `RSC7` file.
#[derive(Debug, Default)]
pub struct Builder {
    sys: Vec<Vec<u8>>,
    gfx: Vec<Vec<u8>>,
    relocs: Vec<Reloc>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BuildError {
    #[error("a block of {0} bytes does not fit the largest page")]
    TooLarge(usize),
    #[error("the blocks need more than 128 pages")]
    TooManyPages,
    #[error("there is no root block")]
    NoRoot,
}

/// Where each block went and the page flags of one memory kind.
#[derive(Debug, Clone)]
pub struct Layout {
    pub flags: PageFlags,
    pub pages: u32,
    pub size: usize,
    pub pos: Vec<usize>,
}

impl Builder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a block of system memory. The first one is the root, written at the start.
    pub fn system(&mut self, data: Vec<u8>) -> BlockId {
        self.sys.push(data);
        BlockId { graphics: false, index: self.sys.len() as u32 - 1 }
    }

    /// Adds a block of graphics memory: pixels, vertices or indices.
    pub fn graphics(&mut self, data: Vec<u8>) -> BlockId {
        self.gfx.push(data);
        BlockId { graphics: true, index: self.gfx.len() as u32 - 1 }
    }

    /// A NUL-terminated string block.
    pub fn string(&mut self, s: &str) -> BlockId {
        let mut v = Vec::with_capacity(s.len() + 1);
        v.extend_from_slice(s.as_bytes());
        v.push(0);
        self.system(v)
    }

    /// The bytes of a block, to fill in fields after adding it.
    pub fn data_mut(&mut self, id: BlockId) -> &mut Vec<u8> {
        if id.graphics {
            &mut self.gfx[id.index as usize]
        } else {
            &mut self.sys[id.index as usize]
        }
    }

    /// The pointer at byte `at` of `from` will hold the address of byte `offset` of `to`.
    pub fn ptr(&mut self, from: BlockId, at: usize, to: BlockId, offset: u64) {
        debug_assert!(!from.graphics, "graphics memory holds no pointers");
        self.relocs.push(Reloc { from, at, to, offset });
    }

    /// Like [`ptr`](Self::ptr) for an optional target; a missing one leaves the field null.
    pub fn ptr_opt(&mut self, from: BlockId, at: usize, to: Option<BlockId>) {
        if let Some(to) = to {
            self.ptr(from, at, to, 0);
        }
    }

    /// Lays out the blocks and writes the file. With `file_base`, the root starts with a
    /// `ResourceFileBase` whose pages info is added and filled in, as every standalone resource
    /// has. `version` is the resource version (13 for a `.ytd`, 165 for a `.ydr`, and so on).
    pub fn build(mut self, version: u32, file_base: bool) -> Result<Vec<u8>, BuildError> {
        let (system, graphics, sf, gf) = self.build_pages(version, file_base)?;
        let mut out = resource_header(sf, gf).to_vec();
        out[4..8].copy_from_slice(&version.to_le_bytes());
        let mut all = system;
        all.extend_from_slice(&graphics);
        out.extend(deflate(&all, 9));
        Ok(out)
    }

    /// As [`build`](Self::build), returning the inflated system and graphics memory and their
    /// page flags instead of a file.
    pub fn build_pages(
        &mut self,
        version: u32,
        file_base: bool,
    ) -> Result<(Vec<u8>, Vec<u8>, PageFlags, PageFlags), BuildError> {
        if self.sys.is_empty() {
            return Err(BuildError::NoRoot);
        }
        let info = file_base.then(|| self.system(vec![0u8; PAGES_INFO]));
        let sys_lens: Vec<usize> = self.sys.iter().map(Vec::len).collect();
        let gfx_lens: Vec<usize> = self.gfx.iter().map(Vec::len).collect();
        let sl = assign(&sys_lens, true, 128)?;
        let gl = assign(&gfx_lens, false, 128 - sl.pages)?;
        let sf = PageFlags(sl.flags.0 | ((version >> 4) & 0xF) << 28);
        let gf = PageFlags(gl.flags.0 | (version & 0xF) << 28);
        let mut system = vec![0u8; sf.size() as usize];
        let mut graphics = vec![0u8; gf.size() as usize];
        let va = |id: BlockId| -> u64 {
            if id.graphics {
                GRAPHICS_BASE + gl.pos[id.index as usize] as u64
            } else {
                SYSTEM_BASE + sl.pos[id.index as usize] as u64
            }
        };
        for r in &self.relocs {
            let target = va(r.to) + r.offset;
            let d = &mut self.sys[r.from.index as usize];
            if r.at + 8 <= d.len() {
                d[r.at..r.at + 8].copy_from_slice(&target.to_le_bytes());
            }
        }
        if let Some(info) = info {
            let root = &mut self.sys[0];
            if root.len() >= 16 {
                root[8..16].copy_from_slice(&va(info).to_le_bytes());
            }
            let d = &mut self.sys[info.index as usize];
            d[8] = sl.pages as u8;
            d[9] = gl.pages as u8;
            d.truncate(16 + 8 * (sl.pages + gl.pages) as usize);
        }
        for (i, d) in self.sys.iter().enumerate() {
            system[sl.pos[i]..sl.pos[i] + d.len()].copy_from_slice(d);
        }
        for (i, d) in self.gfx.iter().enumerate() {
            graphics[gl.pos[i]..gl.pos[i] + d.len()].copy_from_slice(d);
        }
        Ok((system, graphics, sf, gf))
    }
}

/// Places blocks in pages: a base size of `0x2000 << shift` and pages of 1, 2, 4, 8 and 16
/// times it, at most 0x7F, 0x3F, 0xF, 3 and 1 of each, largest pages first in memory. Blocks go
/// largest first into the first page that has room, as CodeWalker packs them; with `root` the
/// first block goes first whatever its size. Returns flags without the version nibble.
pub fn assign(lens: &[usize], root: bool, max_pages: u32) -> Result<Layout, BuildError> {
    let present: Vec<usize> = (0..lens.len()).filter(|&i| lens[i] > 0).collect();
    if present.is_empty() {
        return Ok(Layout { flags: PageFlags(0), pages: 0, size: 0, pos: vec![0; lens.len()] });
    }
    let max_block = present.iter().map(|&i| lens[i]).max().unwrap_or(0);
    let min_block = present.iter().map(|&i| lens[i]).min().unwrap_or(0);
    let mut shift = 0u32;
    let mut base = 0x2000usize;
    while (base < min_block || base * 16 < max_block) && shift < 0xF {
        shift += 1;
        base = 0x2000 << shift;
    }
    if base * 16 < max_block {
        return Err(BuildError::TooLarge(max_block));
    }
    let mut order: Vec<usize> = present.clone();
    let first = if root && lens.first().copied().unwrap_or(0) > 0 { Some(0) } else { None };
    order.retain(|&i| Some(i) != first);
    order.sort_by(|&a, &b| lens[b].cmp(&lens[a]).then(a.cmp(&b)));
    if let Some(f) = first {
        order.insert(0, f);
    }
    loop {
        let mut pages: [Vec<usize>; 5] = Default::default();
        let mut place = vec![(0usize, 0usize, 0usize); lens.len()];
        let mut largest = 0usize;
        let mut ls = base;
        while ls < max_block {
            largest += 1;
            ls *= 2;
        }
        for (n, &i) in order.iter().enumerate() {
            let size = lens[i];
            if n == 0 {
                pages[largest].push(size);
                place[i] = (largest, 0, 0);
                continue;
            }
            let (mut psi, mut ps) = (0usize, base);
            while size > ps && psi < largest {
                psi += 1;
                ps *= 2;
            }
            let mut found = false;
            let (mut ti, mut ts) = (psi, ps);
            'search: while ti <= largest {
                for (p, used) in pages[ti].iter_mut().enumerate() {
                    let o = used.div_ceil(ALIGN) * ALIGN;
                    if o + size <= ts {
                        *used = o + size;
                        place[i] = (ti, p, o);
                        found = true;
                        break 'search;
                    }
                }
                ti += 1;
                ts *= 2;
            }
            if !found {
                pages[psi].push(size);
                place[i] = (psi, pages[psi].len() - 1, 0);
            }
        }
        let counts: Vec<u32> = pages.iter().map(|p| p.len() as u32).collect();
        let total: u32 = counts.iter().sum();
        let ok = total <= max_pages
            && counts[0] <= 0x7F
            && counts[1] <= 0x3F
            && counts[2] <= 0xF
            && counts[3] <= 3
            && counts[4] <= 1;
        if ok {
            let mut offs = [0usize; 5];
            let mut off = 0usize;
            for i in (0..5).rev() {
                offs[i] = off;
                off += (base << i) * counts[i] as usize;
            }
            let pos = (0..lens.len())
                .map(|i| {
                    if lens[i] == 0 {
                        return 0;
                    }
                    let (si, pi, o) = place[i];
                    offs[si] + (base << si) * pi + o
                })
                .collect();
            let v = (shift & 0xF)
                | ((counts[4] & 1) << 4)
                | ((counts[3] & 3) << 5)
                | ((counts[2] & 0xF) << 7)
                | ((counts[1] & 0x3F) << 11)
                | ((counts[0] & 0x7F) << 17);
            return Ok(Layout { flags: PageFlags(v), pages: total, size: off, pos });
        }
        if shift >= 0xF {
            return Err(BuildError::TooManyPages);
        }
        shift += 1;
        base = 0x2000 << shift;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::res::Resource;

    #[test]
    fn packs_large_and_small_blocks() {
        let lens = [0x90, 0x40, 0x10, 0x15_5560, 0x2_AAA0, 0x2000];
        let l = assign(&lens, true, 128).unwrap();
        assert_eq!(l.flags.size() as usize, l.size);
        assert!(l.size < 0x15_5560 * 2, "large blocks get a page their own size");
        // No overlaps and every block inside the memory.
        let mut spans: Vec<(usize, usize)> =
            (0..lens.len()).map(|i| (l.pos[i], l.pos[i] + lens[i])).collect();
        spans.sort();
        for w in spans.windows(2) {
            assert!(w[0].1 <= w[1].0);
        }
        assert!(spans.last().unwrap().1 <= l.size);
        assert_eq!(l.pos[0], 0, "the root is first");
    }

    #[test]
    fn builds_a_readable_resource() {
        let mut b = Builder::new();
        let root = b.system(vec![0u8; 0x40]);
        let s = b.string("hello");
        let g = b.graphics(vec![7u8; 0x3000]);
        b.ptr(root, 0x10, s, 0);
        b.ptr(root, 0x18, g, 0);
        let file = b.build(13, true).unwrap();
        let res = Resource::from_file(&file).unwrap();
        assert_eq!(res.version, 13);
        let r = res.root();
        assert_eq!(r.str(0x10), Some("hello"));
        assert_eq!(res.bytes(r.u64(0x18), 0x3000).unwrap(), &[7u8; 0x3000][..]);
        let info = res.at(r.u64(8)).unwrap();
        assert_eq!(info.u8(8) as u32, res.system_flags.page_count());
        assert_eq!(info.u8(9) as u32, res.graphics_flags.page_count());
    }
}
