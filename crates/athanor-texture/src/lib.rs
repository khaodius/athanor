//! Texture editing for GTA V legacy files, as plain functions over bytes so the app, the command
//! line and the FiveM tools share one implementation.
//!
//! - [`Tex`] is an owned texture with its whole mip chain, read out of a `.ytd` or a drawable's
//!   embedded dictionary with [`read_textures`].
//! - Its methods replace, resize, convert and regenerate mips; [`codec`] decodes and encodes the
//!   pixels of every legacy format (BC1 to BC7 through Intel's ISPC kernels).
//! - [`ytd::write`] builds a texture dictionary from a list; [`rewrite_textures`] edits the
//!   textures of a `.ytd`, `.ydr`, `.ydd` or `.yft` in place and lays the graphics pages out again,
//!   so a file whose textures shrink gets smaller on disk and in memory.
//! - [`image`] reads and writes DDS and PNG files for import and export.

pub mod codec;
pub mod embedded;
pub mod image;
pub mod ytd;

use athanor_formats::texture::{Format, Texture};

pub use codec::{Quality, decode, encode, format_by_name};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{} textures cannot be decoded or encoded here", .0.name())]
    Format(Format),
    #[error("the pixel data is shorter than the texture's size says")]
    Truncated,
    #[error("not a resource file: {0}")]
    Resource(#[from] athanor_formats::res::Error),
    #[error("{0}")]
    Build(#[from] athanor_formats::builder::BuildError),
    #[error("{0}")]
    Image(String),
    #[error("{0}")]
    Unsupported(String),
}

/// An owned texture: its header fields and the whole mip chain, largest first.
#[derive(Debug, Clone)]
pub struct Tex {
    /// The name; for a name stored in another encoding than UTF-8, its lossy form, with the
    /// stored bytes in [`raw_name`](Self::raw_name).
    pub name: String,
    /// The name's bytes as stored, when they are not UTF-8 (`None` otherwise). Written back as
    /// they are while [`name`](Self::name) is unchanged, so the texture keeps its name and hash.
    pub raw_name: Option<Vec<u8>>,
    /// The name hash the dictionary stored for it, kept with [`raw_name`](Self::raw_name).
    pub hash: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub levels: u32,
    pub format: Format,
    /// `UsageData`: the usage in the low five bits and the usage flags above them.
    pub usage: u32,
    /// `ExtraFlags`.
    pub flags: u32,
    /// The 16-bit field at 0x32 CodeWalker's XML calls `Unk32`.
    pub unk32: u16,
    pub vft: u32,
    /// The stride the header this was read from had, with the width and format it was for.
    pub src_stride: Option<(u16, u32, Format)>,
    pub data: Vec<u8>,
}

/// Equal by what a texture is; where its stride convention came from does not count.
impl PartialEq for Tex {
    fn eq(&self, o: &Self) -> bool {
        self.name == o.name
            && (self.width, self.height, self.depth, self.levels)
                == (o.width, o.height, o.depth, o.levels)
            && self.format == o.format
            && (self.usage, self.flags, self.unk32, self.vft) == (o.usage, o.flags, o.unk32, o.vft)
            && self.stride() == o.stride()
            && self.data == o.data
    }
}

impl Eq for Tex {}

impl Tex {
    /// A copy of a texture read in place.
    pub fn from_view(t: &Texture<'_>) -> Self {
        let b = t.block();
        let raw = t.name_bytes();
        let utf8 = std::str::from_utf8(raw).is_ok();
        Self {
            name: t.name_lossy().into_owned(),
            raw_name: (!utf8).then(|| raw.to_vec()),
            hash: None,
            width: t.width(),
            height: t.height(),
            depth: t.depth(),
            levels: t.levels(),
            format: t.format(),
            usage: t.usage(),
            flags: b.u32(0x48),
            unk32: b.u16(0x32),
            vft: b.u32(0),
            src_stride: Some((b.u16(0x56), t.width(), t.format())),
            data: t.data().to_vec(),
        }
    }

    /// A texture from RGBA8 pixels, encoded to `format` with a full mip chain when `mips`.
    pub fn from_rgba(
        name: &str,
        w: u32,
        h: u32,
        rgba: &[u8],
        format: Format,
        mips: bool,
        q: Quality,
    ) -> Result<Self, Error> {
        let mut t = Self {
            name: name.to_string(),
            raw_name: None,
            hash: None,
            width: w,
            height: h,
            depth: 1,
            levels: 1,
            format,
            usage: 0,
            flags: 0,
            unk32: 0,
            vft: 0,
            src_stride: None,
            data: Vec::new(),
        };
        t.data = if mips {
            let chain = mip_chain(rgba, w, h, max_levels(format, w, h));
            t.levels = chain.len() as u32;
            encode_chain(&chain, format, q)?
        } else {
            codec::encode(rgba, w, h, format, q)?
        };
        Ok(t)
    }

    /// The name's bytes to store: the original bytes while the name is unchanged, else UTF-8.
    pub fn name_bytes(&self) -> &[u8] {
        match &self.raw_name {
            Some(r) if String::from_utf8_lossy(r) == self.name => r,
            _ => self.name.as_bytes(),
        }
    }

    /// The dictionary hash to store: the original while the name is unchanged, else computed.
    pub fn name_hash(&self) -> u32 {
        match (self.hash, &self.raw_name) {
            (Some(h), Some(r)) if String::from_utf8_lossy(r) == self.name => h,
            _ => athanor_crypto::hash::joaat_lower(self.name_bytes()),
        }
    }

    /// The header's stride. A texture read from a file keeps the convention its header had,
    /// scaled with its width while its format stays: the game's own files store half the
    /// width for ATI2 where CodeWalker's importer stores the width, and both are in use.
    /// Anything else gets the game's: bytes per row of pixels at the format's bits per pixel,
    /// four for DXT1, ATI1 and ATI2, never the pitch of a row of 4x4 blocks.
    pub fn stride(&self) -> u32 {
        if let Some((s, w, f)) = self.src_stride
            && f == self.format
            && s != 0
            && w != 0
        {
            let n = s as u64 * self.width as u64;
            if n.is_multiple_of(w as u64) {
                return (n / w as u64) as u32;
            }
        }
        let bits = match self.format {
            Format::Ati2 => 4,
            f => f.bits_per_pixel(),
        };
        (self.width as usize * bits).div_ceil(8) as u32
    }

    /// Each mip's width, height, offset and length in [`data`](Self::data).
    pub fn mips(&self) -> Vec<(u32, u32, usize, usize)> {
        let mut off = 0;
        (0..self.levels)
            .map(|i| {
                let (w, h) = ((self.width >> i).max(1), (self.height >> i).max(1));
                let len = self.format.mip_size(w, h).1 * self.depth.max(1) as usize;
                let m = (w, h, off, len);
                off += len;
                m
            })
            .collect()
    }

    /// Bytes the mip chain should take.
    pub fn data_len(&self) -> usize {
        self.mips().iter().map(|m| m.3).sum()
    }

    /// A mip as RGBA8.
    pub fn rgba(&self, level: u32) -> Result<(u32, u32, Vec<u8>), Error> {
        let &(w, h, off, len) = self.mips().get(level as usize).ok_or(Error::Truncated)?;
        let bytes = self.data.get(off..off + len).ok_or(Error::Truncated)?;
        Ok((w, h, codec::decode(self.format, w, h, bytes)?))
    }

    /// Whether the top mip has any pixel that is not opaque. Formats without alpha say no.
    pub fn has_alpha(&self) -> Result<bool, Error> {
        if matches!(self.format, Format::X8R8G8B8 | Format::L8 | Format::Ati1 | Format::Ati2) {
            return Ok(false);
        }
        Ok(codec::has_alpha(&self.rgba(0)?.2))
    }

    /// Drops the `n` largest mips, halving the size each time. Pure slicing: the next mip is
    /// already there, so nothing is decoded and no quality is lost beyond the resolution. At
    /// least one level always stays.
    pub fn drop_top_mips(&mut self, n: u32) {
        let n = n.min(self.levels.saturating_sub(1));
        if n == 0 {
            return;
        }
        let skip: usize = self.mips().iter().take(n as usize).map(|m| m.3).sum();
        self.data.drain(..skip.min(self.data.len()));
        self.width = (self.width >> n).max(1);
        self.height = (self.height >> n).max(1);
        self.levels -= n;
    }

    /// Replaces the mips below the top one with a full chain made from it, in the same format.
    pub fn generate_mips(&mut self) -> Result<(), Error> {
        self.generate_mips_q(Quality::Normal)
    }

    pub fn generate_mips_q(&mut self, q: Quality) -> Result<(), Error> {
        let (w, h, top) = self.rgba(0)?;
        let levels = max_levels(self.format, w, h);
        let chain = mip_chain(&top, w, h, levels);
        // The top mip keeps its exact encoded bytes.
        let top_len = self.mips()[0].3;
        let mut data = self.data[..top_len].to_vec();
        data.extend(encode_chain(&chain[1..], self.format, q)?);
        self.data = data;
        self.levels = chain.len() as u32;
        Ok(())
    }

    /// Re-encodes every mip in another format, keeping the chain as it is.
    pub fn convert(&mut self, f: Format) -> Result<(), Error> {
        self.convert_q(f, Quality::Normal)
    }

    pub fn convert_q(&mut self, f: Format, q: Quality) -> Result<(), Error> {
        if f == self.format {
            return Ok(());
        }
        use rayon::prelude::*;
        let mips = self.mips();
        let parts: Result<Vec<Vec<u8>>, Error> = mips
            .par_iter()
            .map(|&(w, h, off, len)| {
                let bytes = self.data.get(off..off + len).ok_or(Error::Truncated)?;
                codec::encode(&codec::decode(self.format, w, h, bytes)?, w, h, f, q)
            })
            .collect();
        self.data = parts?.concat();
        self.format = f;
        Ok(())
    }

    /// Scales to `w` x `h` from the top mip and makes a new chain with as many levels as the old
    /// one had (one stays one).
    pub fn resize(&mut self, w: u32, h: u32) -> Result<(), Error> {
        self.resize_q(w, h, Quality::Normal)
    }

    pub fn resize_q(&mut self, w: u32, h: u32, q: Quality) -> Result<(), Error> {
        let (w, h) = (w.max(1), h.max(1));
        let (sw, sh, top) = self.rgba(0)?;
        let scaled = resize_rgba(&top, sw, sh, w, h, Filter::Smooth);
        let levels = if self.levels > 1 { max_levels(self.format, w, h) } else { 1 };
        let chain = mip_chain(&scaled, w, h, levels);
        self.data = encode_chain(&chain, self.format, q)?;
        self.width = w;
        self.height = h;
        self.levels = levels;
        Ok(())
    }

    /// Replaces the pixels with an image, keeping the name and usage. The image's own format
    /// and mips are kept as they are.
    pub fn replace_with(&mut self, img: Tex) {
        let keep = (std::mem::take(&mut self.name), self.usage, self.flags, self.unk32, self.vft);
        let stride = self.src_stride;
        *self = img;
        (self.name, self.usage, self.flags, self.unk32, self.vft) = keep;
        self.src_stride = stride;
    }
}

/// The compressed format that suits a texture: BC3 when it has soft alpha, BC1 otherwise (BC1
/// keeps cut-out alpha), and BC5 or BC4 for two- or one-channel formats.
pub fn best_compressed(t: &Tex) -> Format {
    match t.format {
        Format::Ati1 | Format::L8 | Format::A8 => Format::Ati1,
        Format::Ati2 => Format::Ati2,
        Format::Dxt1 => Format::Dxt1,
        _ => match t.rgba(0) {
            Ok((_, _, px)) if codec::has_soft_alpha(&px) => Format::Dxt5,
            Ok(_) => Format::Dxt1,
            Err(_) => Format::Dxt5,
        },
    }
}

/// Mip levels down to the smallest side of 4 for block formats and 1 otherwise, as the game's
/// own textures stop.
pub fn max_levels(f: Format, w: u32, h: u32) -> u32 {
    let floor = if f.block_bytes().is_some() { 4 } else { 1 };
    let mut n = 1;
    let (mut w, mut h) = (w, h);
    while w.min(h) / 2 >= floor && w > 1 && h > 1 {
        w /= 2;
        h /= 2;
        n += 1;
    }
    n
}

/// How [`resize_rgba`] filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// Area average, for mips.
    Box,
    /// Catmull-Rom, for arbitrary scaling.
    Smooth,
}

/// Scales RGBA8 pixels with SIMD convolution.
pub fn resize_rgba(rgba: &[u8], sw: u32, sh: u32, w: u32, h: u32, filter: Filter) -> Vec<u8> {
    use fast_image_resize::images::Image;
    use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
    if (sw, sh) == (w, h) {
        return rgba.to_vec();
    }
    let n = (sw * sh * 4) as usize;
    let src = Image::from_vec_u8(sw, sh, rgba[..n].to_vec(), PixelType::U8x4);
    let Ok(src) = src else { return vec![0; (w * h * 4) as usize] };
    let mut dst = Image::new(w, h, PixelType::U8x4);
    let ft = match filter {
        Filter::Box => FilterType::Box,
        Filter::Smooth => FilterType::CatmullRom,
    };
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(ft)).use_alpha(false);
    if Resizer::new().resize(&src, &mut dst, &opts).is_err() {
        return vec![0; (w * h * 4) as usize];
    }
    dst.into_vec()
}

/// A mip chain of `levels` from a top image: each level scaled straight from the top with an area
/// average, all levels at once.
pub fn mip_chain(top: &[u8], w: u32, h: u32, levels: u32) -> Vec<(u32, u32, Vec<u8>)> {
    use rayon::prelude::*;
    (0..levels.max(1))
        .into_par_iter()
        .map(|i| {
            let (mw, mh) = ((w >> i).max(1), (h >> i).max(1));
            let px = if i == 0 {
                top[..(w * h * 4) as usize].to_vec()
            } else {
                resize_rgba(top, w, h, mw, mh, Filter::Box)
            };
            (mw, mh, px)
        })
        .collect()
}

fn encode_chain(chain: &[(u32, u32, Vec<u8>)], f: Format, q: Quality) -> Result<Vec<u8>, Error> {
    use rayon::prelude::*;
    let parts: Result<Vec<Vec<u8>>, Error> =
        chain.par_iter().map(|(w, h, px)| codec::encode(px, *w, *h, f, q)).collect();
    Ok(parts?.concat())
}

/// Every texture a file holds with its pixels, and the drawable each belongs to in a `.ydd`.
/// `ext` is the file's extension without the dot.
pub fn read_textures(file: &[u8], ext: &str) -> Result<Vec<(Option<String>, Tex)>, Error> {
    let res = athanor_formats::Resource::from_file(file)?;
    Ok(embedded::dictionaries(&res, ext)
        .into_iter()
        .flat_map(|(owner, d)| d.textures().map(move |t| (owner.clone(), Tex::from_view(&t))))
        .collect())
}

/// Rewrites the textures of a `.ytd`, `.ydr`, `.ydd` or `.yft`, each passed to `f` with the
/// drawable it belongs to. A `.ytd` is written whole; a drawable keeps its system pages and has
/// its graphics pages laid out again around the edited pixels. Names cannot change in a
/// drawable, since materials refer to textures by name.
pub fn rewrite_textures(
    file: &[u8],
    ext: &str,
    mut f: impl FnMut(Option<&str>, &mut Tex),
) -> Result<Vec<u8>, Error> {
    if ext.eq_ignore_ascii_case("ytd") {
        let res = athanor_formats::Resource::from_file(file)?;
        let head = ytd::DictHeader::of(&res);
        let dict = athanor_formats::texture::TextureDictionary::from_ytd(&res);
        // The hash list runs parallel to the texture list.
        let mut list: Vec<Tex> = dict
            .textures()
            .zip(dict.hashes().map(Some).chain(std::iter::repeat(None)))
            .map(|(t, h)| Tex { hash: h, ..Tex::from_view(&t) })
            .collect();
        for t in &mut list {
            f(None, t);
        }
        return ytd::write_with(&list, head);
    }
    embedded::rewrite(file, ext, f)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample(name: &str, w: u32, h: u32, f: Format) -> Tex {
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                px.extend_from_slice(&[
                    (x * 7) as u8,
                    (y * 5) as u8,
                    90,
                    if x < 2 { 0 } else { 255 },
                ]);
            }
        }
        Tex::from_rgba(name, w, h, &px, f, true, Quality::Fast).unwrap()
    }

    #[test]
    fn stride_follows_the_source() {
        // No source: the game's convention, four bits a pixel for DXT1, ATI1 and ATI2.
        for (f, s) in [
            (Format::Dxt1, 128),
            (Format::Ati1, 128),
            (Format::Ati2, 128),
            (Format::Dxt3, 256),
            (Format::Dxt5, 256),
            (Format::Bc7, 256),
            (Format::A8R8G8B8, 1024),
            (Format::A8, 256),
        ] {
            assert_eq!(sample("a", 256, 64, f).stride(), s, "{f:?}");
        }
        // A source header's convention is kept and follows the width while the format stays.
        let mut t = sample("n", 256, 256, Format::Ati2);
        t.src_stride = Some((256, 256, Format::Ati2));
        assert_eq!(t.stride(), 256);
        t.resize(128, 128).unwrap();
        assert_eq!(t.stride(), 128);
        t.src_stride = Some((128, 256, Format::Ati2));
        assert_eq!(t.stride(), 64);
        t.convert(Format::Dxt5).unwrap();
        assert_eq!(t.stride(), 128);
        // An odd source stride that does not scale falls back to the format's.
        let mut t = sample("o", 128, 128, Format::Dxt1);
        t.src_stride = Some((458, 913, Format::Dxt1));
        assert_eq!(t.stride(), 64);
    }

    #[test]
    fn mips_and_ops() {
        let mut t = sample("a", 64, 32, Format::Dxt5);
        assert_eq!(t.levels, max_levels(Format::Dxt5, 64, 32));
        assert_eq!(t.levels, 4); // 64x32, 32x16, 16x8, 8x4
        assert_eq!(t.data.len(), t.data_len());
        let before = t.data.clone();
        t.drop_top_mips(1);
        assert_eq!((t.width, t.height, t.levels), (32, 16, 3));
        assert_eq!(t.data[..], before[2048..]);
        t.convert(Format::Bc7).unwrap();
        assert_eq!(t.data.len(), t.data_len());
        t.resize(128, 128).unwrap();
        assert_eq!((t.width, t.levels), (128, 6));
        assert_eq!(t.data.len(), t.data_len());
        let mut one = Tex { levels: 1, ..sample("b", 16, 16, Format::A8R8G8B8) };
        one.data.truncate(16 * 16 * 4);
        one.generate_mips().unwrap();
        assert_eq!(one.levels, 5);
        assert_eq!(one.data.len(), one.data_len());
        assert_eq!(best_compressed(&one), Format::Dxt1, "cut-out alpha fits BC1");
    }

    #[test]
    fn keeps_names_that_are_not_utf8() {
        let raw = b"Spec_glass_wei\xDF".to_vec();
        let mut t = sample("x", 64, 64, Format::Dxt5);
        t.name = String::from_utf8_lossy(&raw).into_owned();
        t.raw_name = Some(raw.clone());
        let stored = athanor_crypto::hash::joaat_lower(&raw);
        t.hash = Some(stored);
        let file = ytd::write(&[t, sample("plain", 32, 32, Format::Dxt1)]).unwrap();
        let out = rewrite_textures(&file, "ytd", |_, t| t.drop_top_mips(1)).unwrap();
        let res = athanor_formats::Resource::from_file(&out).unwrap();
        let d = athanor_formats::texture::TextureDictionary::from_ytd(&res);
        let odd = d.textures().find(|t| t.name_bytes() == &raw[..]).expect("name kept");
        assert_eq!(odd.width(), 32);
        assert!(d.hashes().any(|h| h == stored));
        assert!(d.get(stored).is_some(), "found by its stored hash");
    }
}
