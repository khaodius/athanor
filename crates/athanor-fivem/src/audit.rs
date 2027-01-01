//! A read-only audit of a resource file against what the game does with it on load, without
//! needing the file it came from: the page map table every resource root points to at 0x8
//! must have a slot for every page the header declares (the loader writes one pointer per
//! page into it and overwrites whatever follows when it is short), its stored page counts
//! must match the header's, and every texture's header, name and pixels must lie inside the
//! declared pages (a pointer past them is the client's "Invalid fixup, address is neither
//! virtual nor physical").

use athanor_formats::res::{GRAPHICS_BASE, Resource, SYSTEM_BASE};
use athanor_rpf::PageFlags;

use crate::Severity;

/// What the audit found wrong with one file: how bad, and a sentence naming the part at fault.
pub type Problems = Vec<(Severity, String)>;

/// Page sizes in file order, largest first, as the flags declare them.
pub fn pages(f: PageFlags) -> Vec<usize> {
    let unit = 0x200usize << (f.0 & 0xF);
    // (bit, width, multiple of the base page)
    const CLASSES: [(u32, u32, usize); 9] = [
        (4, 1, 256),
        (5, 2, 128),
        (7, 4, 64),
        (11, 6, 32),
        (17, 7, 16),
        (24, 1, 8),
        (25, 1, 4),
        (26, 1, 2),
        (27, 1, 1),
    ];
    let mut v = Vec::with_capacity(f.page_count() as usize);
    for (bit, width, m) in CLASSES {
        let n = (f.0 >> bit) & ((1 << width) - 1);
        v.extend(std::iter::repeat_n(unit * m, n as usize));
    }
    v
}

/// The page map table's slots, its stored system and graphics counts, and where it lies, or
/// `None` when the root holds no page map.
pub fn page_table(res: &Resource<'_>) -> Option<(usize, u8, u8, usize)> {
    let sys = res.system();
    let word = |at: usize| sys.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    let p = word(8)?;
    if p & !0x0FFF_FFFF != SYSTEM_BASE {
        return None;
    }
    let at = (p & 0x0FFF_FFFF) as usize;
    let (s, g) = (*sys.get(at + 8)?, *sys.get(at + 9)?);
    // The table runs from 0x10 to the next block: the nearest thing any system pointer
    // targets past it, or the end of the page it lies in.
    let mut end = 0;
    for size in pages(res.system_flags) {
        end += size;
        if end > at {
            break;
        }
    }
    let end = end.min(sys.len());
    let mut next = end;
    for w in (0..sys.len().saturating_sub(7)).step_by(8) {
        let v = word(w).unwrap();
        if v & !0x0FFF_FFFF == SYSTEM_BASE {
            let o = (v & 0x0FFF_FFFF) as usize;
            if o > at && o < next {
                next = o;
            }
        }
    }
    let slots = next.saturating_sub(at + 0x10) / 8;
    Some((slots, s, g, at))
}

/// Audits a resource file as stored on disk (`ext` lowercase, without the dot).
pub fn audit(file: &[u8], ext: &str) -> Result<Problems, String> {
    let res = Resource::from_file(file).map_err(|e| e.to_string())?;
    Ok(audit_resource(&res, ext))
}

/// [`audit`] of a resource already inflated.
pub fn audit_resource(res: &Resource<'_>, ext: &str) -> Problems {
    let mut out = Problems::new();
    let (fs, fg) = (res.system_flags.page_count(), res.graphics_flags.page_count());
    if let Some((slots, s, g, at)) = page_table(res) {
        let need = (fs + fg) as usize;
        if need > slots {
            out.push((Severity::Error, format!(
                "the page map at 0x{at:X} has {slots} slots but the header declares {need} pages \
                 ({fs} system, {fg} graphics): on load the game writes the {} extra into the data \
                 that follows and the file breaks, often as \"Invalid fixup\"",
                need - slots
            )));
        }
        if (s as u32, g as u32) != (fs, fg) {
            // A note only: what decides the load is the slot count above.
            out.push((
                Severity::Info,
                format!(
                    "the page map stores {s} system and {g} graphics pages where the header \
                     declares {fs} and {fg}"
                ),
            ));
        }
    }
    let sys = res.system_flags.size() as u64;
    let gfx = res.graphics_flags.size() as u64;
    let in_sys = |v: u64| v & !0x0FFF_FFFF == SYSTEM_BASE && (v & 0x0FFF_FFFF) < sys;
    if !matches!(ext, "ytd" | "ydr" | "ydd" | "yft") {
        return out;
    }
    for (owner, d) in athanor_texture::embedded::dictionaries(res, ext) {
        let who = owner.map(|o| format!("{o}: ")).unwrap_or_default();
        for t in d.textures() {
            let b = t.block();
            let name = t.name_lossy();
            if !in_sys(b.ptr()) {
                out.push((
                    Severity::Error,
                    format!("{who}{name}: its header is past the system pages"),
                ));
                continue;
            }
            let n = b.u64(0x28);
            if n != 0 && !in_sys(n) {
                out.push((
                    Severity::Error,
                    format!("{who}{name}: its name pointer ({n:#X}) is past the system pages"),
                ));
            }
            let px = b.u64(0x70);
            if px == 0 || !t.has_data() {
                // A reference to a texture in a .ytd: a name and no pixels.
                continue;
            }
            let off = px & 0x0FFF_FFFF;
            if px & !0x0FFF_FFFF != GRAPHICS_BASE || off >= gfx {
                out.push((
                    Severity::Error,
                    format!("{who}{name}: its pixel pointer ({px:#X}) is past the graphics pages"),
                ));
                continue;
            }
            // CodeWalker and the tools built on it size a chain as the top mip divided by four
            // a level, which cuts the 2x2 and 1x1 block-format tails short; files they wrote
            // end there, so only a chain past even that size is short of its pixels.
            let top = t.mips().next().map_or(0, |m| m.len as u64);
            let least = (0..t.levels()).map(|i| top >> (2 * i)).sum::<u64>() * t.depth() as u64;
            if off + least > gfx {
                out.push((
                    Severity::Warning,
                    format!(
                        "{who}{name}: its pixels ({px:#X}, {least} bytes) run {} bytes past the \
                         graphics pages ({gfx} bytes): the game draws whatever lies past them",
                        off + least - gfx
                    ),
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_follow_the_flags() {
        // Base 8 KiB (shift 4): one 16x page and two 1x pages.
        let f = PageFlags(4 | (1 << 17) | (1 << 27));
        assert_eq!(pages(f), vec![0x2000 * 16, 0x2000]);
        assert_eq!(pages(f).iter().sum::<usize>(), f.size() as usize);
    }

    /// One 8 KiB system page holding a root at 0, a page map at 0x40 with `slots` slots and a
    /// block the root points to right after it, and `gfx_pages` 8 KiB graphics pages.
    fn with_table(slots: usize, gfx_pages: u32) -> Resource<'static> {
        let page = 0x2000usize;
        let mut d = vec![0u8; page * (1 + gfx_pages as usize)];
        let put = |d: &mut [u8], at: usize, v: u64| d[at..at + 8].copy_from_slice(&v.to_le_bytes());
        put(&mut d, 8, SYSTEM_BASE + 0x40);
        put(&mut d, 0x10, SYSTEM_BASE + 0x50 + 8 * slots as u64);
        d[0x48] = 1;
        d[0x49] = gfx_pages as u8;
        let flags = |n: u32| PageFlags(4 | (n << 17));
        Resource::from_pages(std::borrow::Cow::Owned(d), flags(1), flags(gfx_pages))
    }

    #[test]
    fn a_page_map_with_a_slot_per_page_is_fine() {
        let r = with_table(3, 2);
        assert_eq!(page_table(&r).map(|t| (t.0, t.1, t.2)), Some((3, 1, 2)));
        assert!(audit_resource(&r, "ybn").is_empty(), "{:?}", audit_resource(&r, "ybn"));
    }

    #[test]
    fn more_pages_than_slots_is_reported() {
        let r = with_table(2, 2);
        let p = audit_resource(&r, "ybn");
        assert_eq!(p.len(), 1, "{p:?}");
        assert_eq!(p[0].0, Severity::Error);
        assert!(p[0].1.contains("2 slots") && p[0].1.contains("3 pages"), "{p:?}");
    }

    #[test]
    fn builder_files_pass() {
        let mut b = athanor_formats::builder::Builder::new();
        b.system(vec![0u8; 0x40]);
        b.graphics(vec![1u8; 0x30000]);
        let f = b.build(165, true).unwrap();
        assert_eq!(audit(&f, "ybn").unwrap(), Problems::new());
    }
}
