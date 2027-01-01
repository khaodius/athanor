//! Texture dictionaries embedded in drawables (`.ydr`, `.ydd`, `.yft`), and rewriting their
//! pixels without rebuilding the drawable.
//!
//! The system pages are kept byte for byte apart from the edited texture headers. The graphics
//! pages are cut into regions at every graphics pointer the system pages hold (vertex buffers,
//! index buffers, pixels), sized by what the drawable's geometry says where it knows and up to
//! the next region otherwise, and packed again with the edited pixels in place of the old. Every
//! graphics pointer is then moved to its region's new address, so a texture that shrinks takes
//! its pages with it.

use std::collections::{BTreeMap, BTreeSet};

use athanor_formats::builder::assign;
use athanor_formats::drawable::{Drawable, DrawableDictionary, Lod};
use athanor_formats::fragment::Fragment;
use athanor_formats::res::{GRAPHICS_BASE, Resource};
use athanor_formats::texture::TextureDictionary;
use athanor_rpf::{PageFlags, deflate, resource_header};

use crate::{Error, Tex};

/// The dictionaries a file holds, each with the drawable it belongs to in a `.ydd`.
pub fn dictionaries<'r>(
    res: &'r Resource<'r>,
    ext: &str,
) -> Vec<(Option<String>, TextureDictionary<'r>)> {
    let embedded = |d: Drawable<'r>| d.shader_group().and_then(|s| s.texture_dictionary());
    let mut v = Vec::new();
    match ext.to_ascii_lowercase().as_str() {
        "ytd" => v.push((None, TextureDictionary::from_ytd(res))),
        "ydr" => v.extend(embedded(Drawable::from_ydr(res)).map(|d| (None, d))),
        "ydd" => {
            for (h, d) in DrawableDictionary::from_ydd(res).entries() {
                let owner =
                    if d.name().is_empty() { format!("{h:08X}") } else { d.name().to_string() };
                v.extend(embedded(d).map(|t| (Some(owner), t)));
            }
        }
        "yft" => {
            let f = Fragment::from_yft(res);
            for t in drawables_of_fragment(&f).into_iter().filter_map(embedded) {
                if !v.iter().any(|(_, o)| o.block().ptr() == t.block().ptr()) {
                    v.push((None, t));
                }
            }
        }
        _ => {}
    }
    v
}

fn drawables_of_fragment<'r>(f: &Fragment<'r>) -> Vec<Drawable<'r>> {
    let mut v: Vec<Drawable<'r>> = Vec::new();
    v.extend(f.drawable().map(|d| d.drawable()));
    v.extend(f.extra_drawables().map(|(_, d)| d.drawable()));
    v.extend(f.cloth_drawable().map(|d| d.drawable()));
    for i in 0..3 {
        if let Some(lod) = f.physics_lod(i) {
            for c in lod.children() {
                v.extend(c.drawable().map(|d| d.drawable()));
                v.extend(c.damaged_drawable().map(|d| d.drawable()));
            }
        }
    }
    v
}

fn drawables_of<'r>(res: &'r Resource<'r>, ext: &str) -> Vec<Drawable<'r>> {
    match ext {
        "ydr" => vec![Drawable::from_ydr(res)],
        "ydd" => DrawableDictionary::from_ydd(res).entries().map(|(_, d)| d).collect(),
        "yft" => drawables_of_fragment(&Fragment::from_yft(res)),
        _ => Vec::new(),
    }
}

pub(crate) fn rewrite(
    file: &[u8],
    ext: &str,
    mut f: impl FnMut(Option<&str>, &mut Tex),
) -> Result<Vec<u8>, Error> {
    let ext = ext.to_ascii_lowercase();
    if !matches!(ext.as_str(), "ydr" | "ydd" | "yft") {
        return Err(Error::Unsupported(format!(".{ext} files hold no texture dictionary")));
    }
    let res = Resource::from_file(file)?;
    let sys_len = res.system().len();
    let gfx = res.graphics();
    let gfx_len = gfx.len();
    let mut sys = res.system().to_vec();

    // Known graphics blocks: start -> length, and the words of the system pages that are known
    // to hold a graphics pointer (buffer data and texture pixels).
    let mut known: BTreeMap<usize, usize> = BTreeMap::new();
    let mut fields: BTreeSet<usize> = BTreeSet::new();
    let gfx_off = |s: &[u8]| res.offset_of(s).and_then(|o| o.checked_sub(sys_len));
    for d in drawables_of(&res, &ext) {
        for lod in Lod::ALL {
            for m in d.models(lod) {
                for g in m.geometries() {
                    fields.extend(g.data_pointer_fields());
                    for s in [g.vertices(), g.indices()] {
                        if let Some(o) = gfx_off(s).filter(|_| !s.is_empty()) {
                            let e = known.entry(o).or_insert(0);
                            *e = (*e).max(s.len());
                        }
                    }
                }
            }
        }
    }

    // Edited textures: header offset in system memory, old pixel offset and length, new texture.
    let mut edits: Vec<(usize, usize, usize, Tex)> = Vec::new();
    for (owner, dict) in dictionaries(&res, &ext) {
        for t in dict.textures() {
            let old = Tex::from_view(&t);
            let mut new = old.clone();
            f(owner.as_deref(), &mut new);
            let hdr = (t.block().ptr() & 0x0FFF_FFFF) as usize;
            let px = t.block().u64(0x70);
            let px_off = (px & 0xF000_0000 == GRAPHICS_BASE).then_some((px & 0x0FFF_FFFF) as usize);
            if t.block().ptr() >> 28 == 5 {
                fields.insert(hdr + 0x70);
            }
            if let Some(o) = px_off {
                let e = known.entry(o).or_insert(0);
                *e = (*e).max(old.data_len());
            }
            if new == old {
                continue;
            }
            if new.name != old.name {
                return Err(Error::Unsupported(format!(
                    "{}: textures embedded in a drawable cannot be renamed",
                    old.name
                )));
            }
            if new.data.len() < new.data_len() {
                return Err(Error::Truncated);
            }
            // Pixels kept anywhere else (system memory, or nowhere for a reference to a .ytd)
            // are not laid out here: new header fields over the old pixels would draw garbage.
            let Some(o) = px_off.filter(|&o| o < gfx_len) else {
                return Err(Error::Unsupported(format!(
                    "{}: its pixels are not in graphics memory",
                    old.name
                )));
            };
            edits.push((hdr, o, old.data_len(), new));
        }
    }

    // Every graphics pointer in the system pages, by where it lies. Only the words known to be
    // pointers are moved: a name hash followed by zero padding reads as a graphics address
    // too, and moving it would change the hash. A word that looks like a pointer to a block
    // (every writer aligns blocks to 16 bytes) and is not one of the known fields is a pointer
    // this layout knows nothing about, so the file is refused rather than guessed at.
    let mut pointers: Vec<(usize, usize)> = Vec::new();
    for at in (0..sys.len().saturating_sub(7)).step_by(8) {
        let v = u64::from_le_bytes(sys[at..at + 8].try_into().unwrap());
        if v & !0x0FFF_FFFF != GRAPHICS_BASE || ((v & 0x0FFF_FFFF) as usize) >= gfx_len {
            continue;
        }
        let o = (v & 0x0FFF_FFFF) as usize;
        if fields.contains(&at) {
            pointers.push((at, o));
        } else if o.is_multiple_of(16) {
            return Err(Error::Unsupported(format!(
                "the word at 0x{at:X} points into graphics memory ({v:#X}) and belongs to no \
                 texture or buffer read here, so the pages cannot be laid out again safely"
            )));
        }
    }

    // Regions: known blocks merged where they overlap, then any target outside them, which runs
    // up to the next region.
    let mut regions: Vec<(usize, usize)> = Vec::new();
    for (&s, &l) in &known {
        let e = (s + l).min(gfx_len);
        match regions.last_mut() {
            Some(last) if s < last.1 => last.1 = last.1.max(e),
            _ => regions.push((s, e)),
        }
    }
    let inside = |regions: &[(usize, usize)], o: usize| {
        let i = regions.partition_point(|r| r.0 <= o);
        i > 0 && o < regions[i - 1].1
    };
    let mut loose: Vec<usize> =
        pointers.iter().map(|p| p.1).filter(|&o| !inside(&regions, o)).collect();
    loose.sort_unstable();
    loose.dedup();
    // Highest first, so each runs up to the one after it and no further: two in a row would
    // otherwise both run to the next known block, and the second's bytes be stored twice.
    for o in loose.into_iter().rev() {
        let next = regions.iter().map(|r| r.0).filter(|&s| s > o).min().unwrap_or(gfx_len);
        let i = regions.partition_point(|r| r.0 < o);
        regions.insert(i, (o, next));
    }

    // Region contents, with edited pixels swapped in. A texture whose pixels are a region of
    // their own takes the new length; one whose region also holds other blocks (they overlap,
    // or share pages with data nothing describes) has its new pixels written in place, so every
    // other pointer into that region still lands on what it pointed at.
    let mut contents: Vec<Vec<u8>> = regions.iter().map(|&(s, e)| gfx[s..e].to_vec()).collect();
    let mut owned = vec![0usize; regions.len()];
    for (_, o, _, _) in &edits {
        owned[regions.partition_point(|r| r.0 <= *o) - 1] += 1;
    }
    let starts: Vec<usize> = pointers.iter().map(|p| p.1).collect();
    for (_, o, old_len, t) in &edits {
        let o = *o;
        let i = regions.partition_point(|r| r.0 <= o) - 1;
        let (rs, re) = regions[i];
        let new = &t.data[..t.data_len()];
        // Alone in its region: its own pointer is the only one into it.
        let alone = rs == o
            && re - rs == *old_len
            && starts.iter().filter(|&&p| p >= rs && p < re).count() == 1;
        if alone && owned[i] == 1 {
            contents[i] = new.to_vec();
        } else if new.len() <= *old_len && o - rs + old_len <= contents[i].len() {
            contents[i][o - rs..o - rs + new.len()].copy_from_slice(new);
        } else {
            return Err(Error::Unsupported(format!(
                "{}: its pixels share memory with other data and the new ones are larger",
                t.name
            )));
        }
    }

    // The root's pages info has one slot a page, which the game fills when it loads the file;
    // it was written for the pages the file had, and what follows it is other data. More
    // graphics pages than before would have the game write past the slots, so the new layout
    // takes larger pages rather than more of them.
    let sys_pages = res.system_flags.page_count();
    let had = res.graphics_flags.page_count();
    let room = if had == 0 { 128u32.saturating_sub(sys_pages) } else { had };
    let lens: Vec<usize> = contents.iter().map(Vec::len).collect();
    let layout = assign(&lens, false, room)?;
    let mut new_gfx = vec![0u8; layout.size];
    for (i, c) in contents.iter().enumerate() {
        new_gfx[layout.pos[i]..layout.pos[i] + c.len()].copy_from_slice(c);
    }
    for &(at, old) in &pointers {
        let i = regions.partition_point(|r| r.0 <= old) - 1;
        let within = old - regions[i].0;
        if within > contents[i].len() {
            return Err(Error::Unsupported(format!(
                "a graphics pointer at 0x{at:X} would land past its data after the rewrite"
            )));
        }
        let new = GRAPHICS_BASE + (layout.pos[i] + within) as u64;
        sys[at..at + 8].copy_from_slice(&new.to_le_bytes());
    }
    for (hdr, _, _, t) in &edits {
        let h = &mut sys[*hdr..*hdr + 0x90];
        let w16 = |v: u32| {
            u16::try_from(v).map_err(|_| Error::Unsupported(format!("size {v} is too large")))
        };
        crate::ytd::pixel_fields(h, t, w16(t.width)?, w16(t.height)?);
        h[0x40..0x44].copy_from_slice(&t.usage.to_le_bytes());
        h[0x48..0x4C].copy_from_slice(&t.flags.to_le_bytes());
        h[0x32..0x34].copy_from_slice(&t.unk32.to_le_bytes());
    }
    // The pages info's graphics page count.
    let info = u64::from_le_bytes(sys[8..16].try_into().unwrap());
    if info & 0xF000_0000 == athanor_formats::res::SYSTEM_BASE {
        let o = (info & 0x0FFF_FFFF) as usize;
        if o + 10 <= sys.len() {
            sys[o + 9] = layout.pages as u8;
        }
    }

    let gf = PageFlags(layout.flags.0 | (res.graphics_flags.version() << 28));
    let mut out = resource_header(res.system_flags, gf).to_vec();
    out[4..8].copy_from_slice(&res.version.to_le_bytes());
    sys.extend_from_slice(&new_gfx);
    out.extend(deflate(&sys, 9));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::sample;
    use athanor_formats::builder::Builder;
    use athanor_formats::texture::Format;

    /// A minimal drawable: a shader group with an embedded dictionary of the textures and one
    /// model with one geometry, whose vertex and index data lie in graphics memory. The
    /// geometry's second vertex buffer and the first one's second data pointer hold two more
    /// graphics blocks, which nothing sizes.
    fn drawable_file(texs: &[Tex]) -> Vec<u8> {
        let mut b = Builder::new();
        let root = b.system(vec![0u8; 0xD0]);
        let sg = b.system(vec![0u8; 0x40]);
        let dict = b.system(vec![0u8; 0x40]);
        crate::ytd::add_dictionary(&mut b, dict, 0x20, texs).unwrap();
        b.ptr(root, 0x10, sg, 0);
        b.ptr(sg, 0x8, dict, 0);
        let models = b.system(vec![0u8; 0x10]);
        let model_ptrs = b.system(vec![0u8; 8]);
        let model = b.system(vec![0u8; 0x30]);
        let geom_ptrs = b.system(vec![0u8; 8]);
        let geom = b.system(vec![0u8; 0x98]);
        let (vb, vb2, ib) =
            (b.system(vec![0u8; 0x80]), b.system(vec![0u8; 0x80]), b.system(vec![0u8; 0x60]));
        let words =
            |n: u32, k: u32| (0..n).flat_map(|i| (i * k).to_le_bytes()).collect::<Vec<u8>>();
        let verts = b.graphics(words(300, 1));
        let idx = b.graphics((0..90u16).flat_map(|i| i.to_le_bytes()).collect());
        let spare = b.graphics(words(100, 3));
        let spare2 = b.graphics(words(100, 5));
        b.data_mut(models)[8..10].copy_from_slice(&1u16.to_le_bytes());
        b.data_mut(model)[0x10..0x12].copy_from_slice(&1u16.to_le_bytes());
        b.data_mut(vb)[0x08..0x0A].copy_from_slice(&4u16.to_le_bytes());
        b.data_mut(vb)[0x18..0x1C].copy_from_slice(&300u32.to_le_bytes());
        b.data_mut(ib)[0x08..0x0C].copy_from_slice(&90u32.to_le_bytes());
        b.ptr(root, 0x50, models, 0);
        b.ptr(models, 0, model_ptrs, 0);
        b.ptr(model_ptrs, 0, model, 0);
        b.ptr(model, 0x08, geom_ptrs, 0);
        b.ptr(geom_ptrs, 0, geom, 0);
        b.ptr(geom, 0x18, vb, 0);
        b.ptr(geom, 0x20, vb2, 0);
        b.ptr(geom, 0x38, ib, 0);
        b.ptr(vb, 0x10, verts, 0);
        b.ptr(vb, 0x20, spare, 0);
        b.ptr(vb2, 0x10, spare2, 0);
        b.ptr(ib, 0x10, idx, 0);
        b.build(165, true).unwrap()
    }

    fn two() -> Vec<Tex> {
        vec![sample("big", 256, 256, Format::A8R8G8B8), sample("small", 16, 16, Format::Dxt1)]
    }

    fn geometry<'r>(res: &'r Resource<'r>) -> athanor_formats::drawable::Geometry<'r> {
        let d = Drawable::from_ydr(res);
        d.models(Lod::High).next().unwrap().geometries().next().unwrap()
    }

    /// The offset in the system pages of the first run of `n` zero bytes at an 8-byte boundary
    /// past the root, where a test can plant a word.
    fn free_word(res: &Resource<'_>) -> usize {
        let sys = res.system();
        let used = sys.iter().rposition(|&b| b != 0).unwrap();
        used.div_ceil(16) * 16 + 16
    }

    #[test]
    fn leaves_words_that_only_look_like_pointers() {
        let mut res = Resource::from_file(&drawable_file(&two())).unwrap();
        let at = free_word(&res);
        // A name hash followed by padding: a graphics address by its bits, at no block's start.
        let hash = GRAPHICS_BASE + 0x1235;
        res.pages_mut()[at..at + 8].copy_from_slice(&hash.to_le_bytes());
        let file = res.to_file(9);
        let out = rewrite(&file, "ydr", |_, t| {
            if t.name == "big" {
                t.drop_top_mips(2);
            }
        })
        .unwrap();
        let res = Resource::from_file(&out).unwrap();
        assert_eq!(u64::from_le_bytes(res.system()[at..at + 8].try_into().unwrap()), hash);
        assert_eq!(geometry(&res).vertices()[1196..1200], 299u32.to_le_bytes());
    }

    #[test]
    fn refuses_a_graphics_pointer_it_cannot_place() {
        let mut res = Resource::from_file(&drawable_file(&two())).unwrap();
        let at = free_word(&res);
        res.pages_mut()[at..at + 8].copy_from_slice(&(GRAPHICS_BASE + 0x40).to_le_bytes());
        let file = res.to_file(9);
        let r = rewrite(&file, "ydr", |_, t| t.drop_top_mips(1));
        assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");
    }

    #[test]
    fn refuses_to_edit_pixels_kept_in_system_memory() {
        let mut res = Resource::from_file(&drawable_file(&two())).unwrap();
        let hdr = {
            let d = &dictionaries(&res, "ydr")[0].1;
            let t = d.textures().find(|t| t.name() == "small").unwrap();
            (t.block().ptr() & 0x0FFF_FFFF) as usize
        };
        let px = athanor_formats::res::SYSTEM_BASE + 0x100;
        res.pages_mut()[hdr + 0x70..hdr + 0x78].copy_from_slice(&px.to_le_bytes());
        let file = res.to_file(9);
        let r = rewrite(&file, "ydr", |_, t| t.drop_top_mips(1));
        assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");
        // Untouched, the file still goes through.
        rewrite(&file, "ydr", |_, _| {}).unwrap();
    }

    #[test]
    fn stores_unsized_blocks_once() {
        let file = drawable_file(&two());
        let out = rewrite(&file, "ydr", |_, t| {
            if t.name == "small" {
                t.drop_top_mips(1);
            }
        })
        .unwrap();
        let (a, b) = (Resource::from_file(&file).unwrap(), Resource::from_file(&out).unwrap());
        assert!(b.graphics().len() <= a.graphics().len());
        // Each of the two unsized blocks is still what its pointer finds, and the bytes
        // written are no more than the blocks hold.
        let g = geometry(&b);
        let vb = g.block().deref(0x18).unwrap();
        let vb2 = g.block().deref(0x20).unwrap();
        let read = |p: u64| b.bytes(p, 400).unwrap().to_vec();
        let words = |k: u32| (0..100u32).flat_map(|i| (i * k).to_le_bytes()).collect::<Vec<u8>>();
        assert_eq!(read(vb.u64(0x20)), words(3));
        assert_eq!(read(vb2.u64(0x10)), words(5));
        let used = b.graphics().iter().filter(|&&x| x != 0).count();
        let was = a.graphics().iter().filter(|&&x| x != 0).count();
        assert!(used <= was, "{used} bytes where the original had {was}");
    }

    #[test]
    fn shrinks_embedded_textures_and_keeps_other_graphics() {
        let texs = two();
        let file = drawable_file(&texs);
        let before = Resource::from_file(&file).unwrap().graphics().len();
        let out = rewrite(&file, "ydr", |_, t| {
            if t.name == "big" {
                t.drop_top_mips(2);
                t.convert(Format::Dxt1).unwrap();
            }
        })
        .unwrap();
        let res = Resource::from_file(&out).unwrap();
        assert!(res.graphics().len() < before / 4, "{} -> {}", before, res.graphics().len());
        let read = crate::read_textures(&out, "ydr").unwrap();
        let big = read.iter().find(|(_, t)| t.name == "big").unwrap();
        assert_eq!((big.1.width, big.1.format), (64, Format::Dxt1));
        let small = read.iter().find(|(_, t)| t.name == "small").unwrap();
        assert_eq!(small.1, texs[1]);
        // The buffers moved with their data.
        let g = geometry(&res);
        assert_eq!(g.vertices()[1196..1200], 299u32.to_le_bytes());
        assert_eq!(g.indices()[178..180], 89u16.to_le_bytes());
        let info = res.at(res.root().u64(8)).unwrap();
        assert_eq!(info.u8(9) as u32, res.graphics_flags.page_count());
    }

    #[test]
    fn keeps_pointers_into_shared_pixels_inside_the_pages() {
        let mut file = drawable_file(&two());
        // Point the small texture's pixels into the middle of the big one's, as packed
        // dictionaries sometimes share memory.
        let mut res = Resource::from_file(&file).unwrap();
        let (hdr, px) = {
            let d = &dictionaries(&res, "ydr")[0].1;
            let big = d.textures().find(|t| t.name() == "big").unwrap();
            let small = d.textures().find(|t| t.name() == "small").unwrap();
            ((small.block().ptr() & 0x0FFF_FFFF) as usize, big.block().u64(0x70) + 0x30000)
        };
        res.pages_mut()[hdr + 0x70..hdr + 0x78].copy_from_slice(&px.to_le_bytes());
        file = res.to_file(9);
        let out = rewrite(&file, "ydr", |_, t| {
            if t.name == "big" {
                t.drop_top_mips(1);
            }
        })
        .unwrap();
        let res = Resource::from_file(&out).unwrap();
        let gfx = res.graphics_flags.size() as u64;
        let d = &dictionaries(&res, "ydr")[0].1;
        for t in d.textures() {
            let p = t.block().u64(0x70);
            assert_eq!(p >> 28, 6);
            assert!((p & 0x0FFF_FFFF) + t.data_len() as u64 <= gfx, "{} past the pages", t.name());
        }
    }
}
