//! Writing paged resources: blocks laid out in equal system pages, each block inside one page,
//! and the `RSC7` file around them, as CodeWalker's resource builder does in its plainest form.

use athanor_rpf::{PageFlags, deflate, resource_header};

/// Where system memory starts in a resource's virtual addresses.
pub const SYSTEM_BASE: u64 = 0x5000_0000;

/// Bytes a `ResourcePagesInfo` block takes, sized for the most pages a file can have.
pub const PAGES_INFO: usize = 16 + 8 * 128;

/// Blocks placed in pages.
#[derive(Debug, Clone)]
pub struct Paged {
    pub page: usize,
    pub pages: usize,
    /// Each block's offset in system memory; 0 for empty blocks.
    pub pos: Vec<usize>,
}

impl Paged {
    /// A block's virtual address.
    pub fn va(&self, block: usize) -> u64 {
        SYSTEM_BASE + self.pos[block] as u64
    }

    /// The system memory, zeroed, to write the blocks into.
    pub fn memory(&self) -> Vec<u8> {
        vec![0u8; self.pages * self.page]
    }
}

/// Places blocks of these lengths in order, 16-byte aligned, none crossing a page: pages of
/// 8 KiB or the largest block's power of two, doubled until fewer than 128 are needed.
pub fn lay_out(lens: &[usize]) -> Paged {
    let largest = lens.iter().copied().max().unwrap_or(0);
    let mut page = 0x2000usize;
    while page < largest {
        page *= 2;
    }
    loop {
        let mut pos = Vec::with_capacity(lens.len());
        let (mut count, mut cur) = (0usize, 0usize);
        for &len in lens {
            if len == 0 {
                pos.push(0);
                continue;
            }
            if count * page < cur + len {
                count += 1;
                cur = page * (count - 1);
            }
            pos.push(cur);
            cur = (cur + len).div_ceil(16) * 16;
        }
        if count < 128 {
            return Paged { page, pages: count.max(1), pos };
        }
        page *= 2;
    }
}

/// The `RSC7` file of a resource with only system memory, of `version`.
pub fn rsc7(system: &[u8], paged: &Paged, version: u32) -> Vec<u8> {
    let flags = crate::meta_write::page_flags(paged.pages as u32, paged.page as u32, version >> 4);
    let graphics = PageFlags((version & 0xF) << 28);
    let mut out = resource_header(PageFlags(flags), graphics).to_vec();
    out.extend(deflate(system, 9));
    out
}

/// Writes a `ResourceFileBase` header at the start of `d`: its table word, 1, and the pages
/// info's address, and fills the pages info block at `info` with the page count.
pub fn file_base(d: &mut [u8], vft: u32, paged: &Paged, info: usize) {
    d[0..4].copy_from_slice(&vft.to_le_bytes());
    d[4..8].copy_from_slice(&1u32.to_le_bytes());
    d[8..16].copy_from_slice(&(SYSTEM_BASE + paged.pos[info] as u64).to_le_bytes());
    d[paged.pos[info] + 8] = paged.pages as u8;
}
