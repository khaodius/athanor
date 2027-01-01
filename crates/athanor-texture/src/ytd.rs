//! Writing texture dictionaries (`.ytd`), laid out as CodeWalker's `TextureDictionary` writes
//! them: the dictionary, its sorted hash list and pointer list, each texture's header and name in
//! system memory and its pixels in graphics memory.

use athanor_formats::builder::{BlockId, Builder};
use athanor_formats::res::Resource;
use athanor_formats::texture::YTD_VERSION;

use crate::{Error, Tex};

/// The fields of a dictionary's header that are kept from the file it was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DictHeader {
    pub vft: u32,
    pub unk18: u32,
}

impl Default for DictHeader {
    fn default() -> Self {
        Self { vft: 0, unk18: 1 }
    }
}

impl DictHeader {
    pub fn of(res: &Resource<'_>) -> Self {
        let r = res.root();
        Self { vft: r.u32(0), unk18: r.u32(0x18) }
    }
}

/// A `.ytd` holding these textures, sorted by name hash as the game looks them up.
pub fn write(textures: &[Tex]) -> Result<Vec<u8>, Error> {
    write_with(textures, DictHeader::default())
}

pub fn write_with(textures: &[Tex], head: DictHeader) -> Result<Vec<u8>, Error> {
    let mut b = Builder::new();
    let root = b.system(vec![0u8; 0x40]);
    {
        let d = b.data_mut(root);
        d[0..4].copy_from_slice(&head.vft.to_le_bytes());
        d[4..8].copy_from_slice(&1u32.to_le_bytes());
        d[0x18..0x1C].copy_from_slice(&head.unk18.to_le_bytes());
    }
    add_dictionary(&mut b, root, 0x20, textures)?;
    Ok(b.build(YTD_VERSION, true)?)
}

/// Adds a dictionary's lists and textures, with the lists' headers at `at` and `at + 0x10` of
/// `owner` (a dictionary block). Shared with drawables' embedded dictionaries. Returns each
/// texture's block by name hash, in the dictionary's (sorted) order.
pub fn add_dictionary(
    b: &mut Builder,
    owner: BlockId,
    at: usize,
    textures: &[Tex],
) -> Result<Vec<(u32, BlockId)>, Error> {
    let mut order: Vec<(u32, &Tex)> = textures.iter().map(|t| (t.name_hash(), t)).collect();
    order.sort_by_key(|(h, _)| *h);
    let n = order.len();
    if n > u16::MAX as usize {
        return Err(Error::Unsupported("a dictionary holds at most 65535 textures".into()));
    }
    let hashes = b.system(order.iter().flat_map(|(h, _)| h.to_le_bytes()).collect());
    let ptrs = b.system(vec![0u8; n * 8]);
    {
        let d = b.data_mut(owner);
        for o in [at, at + 0x10] {
            d[o + 8..o + 10].copy_from_slice(&(n as u16).to_le_bytes());
            d[o + 10..o + 12].copy_from_slice(&(n as u16).to_le_bytes());
        }
    }
    if n > 0 {
        b.ptr(owner, at, hashes, 0);
        b.ptr(owner, at + 0x10, ptrs, 0);
    }
    let mut out = Vec::with_capacity(n);
    for (i, (h, t)) in order.iter().enumerate() {
        let tb = add_texture(b, t)?;
        b.ptr(ptrs, i * 8, tb, 0);
        out.push((*h, tb));
    }
    Ok(out)
}

/// A texture's 0x90-byte header, name and pixels.
pub fn add_texture(b: &mut Builder, t: &Tex) -> Result<BlockId, Error> {
    if t.data.len() < t.data_len() {
        return Err(Error::Truncated);
    }
    let w16 = |v: u32, what: &str| {
        u16::try_from(v).map_err(|_| Error::Unsupported(format!("{what} {v} is too large")))
    };
    let mut h = vec![0u8; 0x90];
    header_into(&mut h, t, w16(t.width, "width")?, w16(t.height, "height")?);
    let hb = b.system(h);
    let mut nb = t.name_bytes().to_vec();
    nb.push(0);
    let name = b.system(nb);
    b.ptr(hb, 0x28, name, 0);
    let px = b.graphics(t.data[..t.data_len()].to_vec());
    b.ptr(hb, 0x70, px, 0);
    Ok(hb)
}

/// Fills the fields of a texture header that describe its pixels, leaving pointers alone.
pub fn header_into(h: &mut [u8], t: &Tex, w: u16, hgt: u16) {
    h[0..4].copy_from_slice(&t.vft.to_le_bytes());
    h[4..8].copy_from_slice(&1u32.to_le_bytes());
    h[0x30..0x32].copy_from_slice(&1u16.to_le_bytes());
    h[0x32..0x34].copy_from_slice(&t.unk32.to_le_bytes());
    h[0x40..0x44].copy_from_slice(&t.usage.to_le_bytes());
    h[0x48..0x4C].copy_from_slice(&t.flags.to_le_bytes());
    pixel_fields(h, t, w, hgt);
}

/// Width, height, depth, stride, format and levels.
pub fn pixel_fields(h: &mut [u8], t: &Tex, w: u16, hgt: u16) {
    h[0x50..0x52].copy_from_slice(&w.to_le_bytes());
    h[0x52..0x54].copy_from_slice(&hgt.to_le_bytes());
    h[0x54..0x56].copy_from_slice(&(t.depth.max(1) as u16).to_le_bytes());
    h[0x56..0x58].copy_from_slice(&(t.stride() as u16).to_le_bytes());
    h[0x58..0x5C].copy_from_slice(&t.format.code().to_le_bytes());
    h[0x5D] = t.levels as u8;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::sample;
    use athanor_formats::texture::{Format, TextureDictionary};

    #[test]
    fn writes_and_reads_back() {
        let list = vec![
            sample("zeta", 64, 64, Format::Dxt1),
            sample("Alpha", 128, 32, Format::Bc7),
            sample("mid", 8, 8, Format::A8R8G8B8),
        ];
        let file = write(&list).unwrap();
        let res = Resource::from_file(&file).unwrap();
        assert_eq!(res.version, YTD_VERSION);
        let d = TextureDictionary::from_ytd(&res);
        assert_eq!(d.len(), 3);
        let hashes: Vec<u32> = d.hashes().collect();
        assert!(hashes.windows(2).all(|w| w[0] < w[1]));
        for t in &list {
            let v = d.get(t.name_hash()).expect("found by hash");
            assert_eq!(Tex::from_view(&v), *t);
        }
        // Round trip through the rewrite path changes nothing.
        let again = crate::rewrite_textures(&file, "ytd", |_, _| {}).unwrap();
        let r2 = Resource::from_file(&again).unwrap();
        assert_eq!(r2.system(), res.system());
        assert_eq!(r2.graphics(), res.graphics());
    }
}
