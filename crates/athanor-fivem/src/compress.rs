//! Bringing oversized files under the streaming budget, and fixing textures the budget check
//! flags.
//!
//! FiveM warns "uses N MiB of physical memory" when a streamed file's RSC7 header reports more
//! than 16 MiB of graphics pages, and such files can fail to stream. Graphics pages are mostly
//! texture pixels, so physical overages are fixed here by editing textures; virtual (system)
//! overages are geometry and collision, and are only reported.
//!
//! The policy, per texture of an oversized file:
//!
//! 1. Tint palettes (names ending `_pal`, 256x4 lookup tables on map props) and anything with a
//!    side under 16 pixels are never touched: re-encoding them corrupts prop tints.
//! 2. Uncompressed 32-bit textures of 128 pixels or more are block-compressed (BC1 when every
//!    pixel is opaque, BC3 otherwise), floored to powers of two, with a full mip chain.
//! 3. Sides over 2048 come down to 2048: by dropping top mips when the texture has them (pure
//!    slicing, nothing re-encoded), by resizing in the same format otherwise (BC7 stays BC7).
//! 4. If the file is still over, a common ceiling comes down: every texture at the largest side
//!    is halved before any smaller one is touched, textures not yet halved before ones that
//!    were, specular maps before diffuse and normal maps last, never below
//!    [`Options::min_side`] unless nothing else fits.
//! 5. The file is rewritten in memory, parsed again, checked to hold the same textures by name
//!    with palettes byte for byte, and its header read back; while page rounding leaves it at or
//!    over the budget, the ceiling comes down further.
//!
//! Formats the codec does not know are left alone. Names and texture counts never change.

use std::path::{Path, PathBuf};

use athanor_formats::Resource;
use athanor_formats::texture::Format;

/// One texture as the planner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TexSize {
    /// The drawable a texture belongs to, in a drawable dictionary.
    pub owner: Option<String>,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub levels: u32,
    pub format: Format,
}

impl TexSize {
    /// Bytes of the mip chain from level `skip` down.
    pub fn bytes_from(&self, skip: u32) -> u64 {
        (skip..self.levels)
            .map(|i| {
                self.format.mip_size((self.width >> i).max(1), (self.height >> i).max(1)).1 as u64
            })
            .sum()
    }

    pub fn bytes(&self) -> u64 {
        self.bytes_from(0)
    }

    /// The graphics memory the texture takes once paged: a resource block must fit in one page
    /// and pages are powers of two, so a 1.33 MiB mip chain takes a 2 MiB page. Small blocks
    /// share pages and count as their size.
    pub fn footprint(&self) -> u64 {
        footprint(self.bytes())
    }

    /// `512x512 DXT5, 10 mips`.
    pub fn describe(&self) -> String {
        format!(
            "{}x{} {}, {} mip{}",
            self.width,
            self.height,
            self.format.name(),
            self.levels,
            if self.levels == 1 { "" } else { "s" }
        )
    }

    fn who(&self) -> String {
        match &self.owner {
            Some(o) => format!("{o}/{}", self.name),
            None => self.name.clone(),
        }
    }
}

/// The textures stored in a resource file (not references to a `.ytd`), with their owners:
/// a `.ytd`'s own, each drawable's in a `.ydr` or `.ydd`, and in a `.yft` the main drawable's,
/// the extra and cloth drawables' and the physics LOD children's.
pub fn read_sizes(file: &[u8], ext: &str) -> Result<Vec<TexSize>, String> {
    let res = Resource::from_file(file).map_err(|e| e.to_string())?;
    if !matches!(ext, "ytd" | "ydr" | "ydd" | "yft") {
        return Err(format!(".{ext} files hold no textures"));
    }
    Ok(athanor_texture::embedded::dictionaries(&res, ext)
        .into_iter()
        .flat_map(|(owner, d)| {
            d.textures()
                .filter(|t| t.has_data())
                .map(|t| TexSize {
                    owner: owner.clone(),
                    name: t.name_lossy().into_owned(),
                    width: t.width(),
                    height: t.height(),
                    levels: t.levels(),
                    format: t.format(),
                })
                .collect::<Vec<_>>()
        })
        .collect())
}

/// Why a texture is left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// A `_pal` tint palette.
    Palette,
    /// A side under 16 pixels.
    Tiny,
    /// A format the codec cannot re-encode.
    Format,
}

impl Skip {
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Palette => "tint palette, kept byte for byte (re-encoding corrupts prop tints)",
            Self::Tiny => "side under 16 pixels, kept as it is",
            Self::Format => "format the encoder does not handle, kept as it is",
        }
    }
}

/// Whether a texture may be edited at all.
pub fn skip(t: &TexSize) -> Option<Skip> {
    if t.name.to_ascii_lowercase().ends_with("_pal") {
        Some(Skip::Palette)
    } else if t.width.min(t.height) < 16 {
        Some(Skip::Tiny)
    } else if !matches!(
        t.format,
        Format::A8R8G8B8
            | Format::X8R8G8B8
            | Format::A8B8G8R8
            | Format::Dxt1
            | Format::Dxt3
            | Format::Dxt5
            | Format::Ati1
            | Format::Ati2
            | Format::Bc7
    ) {
        Some(Skip::Format)
    } else {
        None
    }
}

fn is_32bpp(f: Format) -> bool {
    matches!(f, Format::A8R8G8B8 | Format::X8R8G8B8 | Format::A8B8G8R8)
}

/// Specular maps lose detail first, normal maps last.
fn role(t: &TexSize) -> u8 {
    let n = t.name.to_ascii_lowercase();
    let ends = |s: &[&str]| s.iter().any(|x| n.ends_with(x));
    if ends(&["_s", "_spec", "_sp", "_specular"]) {
        2
    } else if t.format == Format::Ati2 || ends(&["_n", "_nm", "_nrm", "_normal"]) {
        0
    } else {
        1
    }
}

/// An edit to one texture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextureEdit {
    /// Drop this many top mips: each halves the sides.
    DropMips(u32),
    /// Build a full mip chain, keeping the format.
    GenerateMips,
    /// Resize to these sides, in the same format; mips are rebuilt with it.
    Resize(u32, u32),
    /// Block-compress an uncompressed texture: BC1 when every pixel is opaque, BC3 otherwise.
    Compress,
}

/// The edits for one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Owner, texture name and edit.
    pub edits: Vec<(Option<String>, String, TextureEdit)>,
    /// Each edited texture before and after, as the planner estimates it.
    pub changes: Vec<(TexSize, TexSize)>,
    /// Textures left alone, and why.
    pub skipped: Vec<(TexSize, Skip)>,
    /// Texture bytes before and after.
    pub before: u64,
    pub after: u64,
    /// Whether the plan reaches the budget asked for.
    pub fits: bool,
}

impl Plan {
    /// One line per edited texture: `name: 4096x4096 DXT5, 13 mips -> 2048x2048 DXT5, 12 mips`.
    pub fn describe(&self) -> Vec<String> {
        self.changes
            .iter()
            .map(|(a, b)| format!("{}: {} -> {}", a.who(), a.describe(), b.describe()))
            .collect()
    }
}

/// How far the planner may go.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// The longest side a texture keeps at least while the budget can be met without going lower.
    pub min_side: u32,
    /// The shortest side ever, when nothing else fits.
    pub floor_side: u32,
    /// The longest side any texture keeps.
    pub max_side: u32,
    /// Uncompressed textures this long or longer are block-compressed.
    pub compress_side: u32,
    /// The share of the budget aimed for, leaving room for page rounding.
    pub margin: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            min_side: 512,
            floor_side: 64,
            max_side: 2048,
            compress_side: 128,
            margin: 15. / 16.,
        }
    }
}

/// What the planner decides for one texture.
#[derive(Debug, Clone, Copy)]
struct State {
    /// Sides before halving: the original's, floored to powers of two when it is re-encoded.
    w: u32,
    h: u32,
    /// Halvings.
    k: u32,
    format: Format,
    compress: bool,
    /// A full mip chain is built.
    mips: bool,
}

impl State {
    fn new(t: &TexSize) -> Self {
        Self { w: t.width, h: t.height, k: 0, format: t.format, compress: false, mips: false }
    }

    /// Whether halving `k` times can be done by dropping mips (no re-encoding).
    fn drops(&self, t: &TexSize) -> bool {
        !self.compress
            && !self.mips
            && (self.w, self.h) == (t.width, t.height)
            && self.w.is_power_of_two()
            && self.h.is_power_of_two()
            && t.levels > self.k
    }

    fn size(&self, t: &TexSize) -> TexSize {
        let (w, h) = ((self.w >> self.k).max(4), (self.h >> self.k).max(4));
        let levels = if self.mips || (self.k > 0 && !self.drops(t) && t.levels > 1) {
            athanor_texture::max_levels(self.format, w, h)
        } else if self.drops(t) {
            t.levels - self.k
        } else {
            t.levels
        };
        TexSize { width: w, height: h, levels, format: self.format, ..t.clone() }
    }

    fn edits(&self, t: &TexSize) -> Vec<TextureEdit> {
        let mut v = Vec::new();
        let resized = self.k > 0 || (self.w, self.h) != (t.width, t.height);
        if resized && self.drops(t) {
            v.push(TextureEdit::DropMips(self.k));
        } else if resized {
            v.push(TextureEdit::Resize((self.w >> self.k).max(4), (self.h >> self.k).max(4)));
        }
        if self.mips {
            v.push(TextureEdit::GenerateMips);
        }
        if self.compress {
            v.push(TextureEdit::Compress);
        }
        v
    }
}

fn footprint(b: u64) -> u64 {
    if b >= 64 << 10 { b.next_power_of_two() } else { b }
}

/// The paged size of a file's textures, which is what its physical size follows: the blocks
/// packed into pages as the writer packs them, small ones sharing a page with larger ones.
pub fn footprint_of(textures: &[TexSize]) -> u64 {
    paged(textures.iter().map(TexSize::bytes))
}

/// The graphics pages blocks of these lengths take, by the writer's own packing.
fn paged(lens: impl Iterator<Item = u64>) -> u64 {
    let lens: Vec<usize> = lens.map(|b| b as usize).collect();
    match athanor_formats::builder::assign(&lens, false, 128) {
        Ok(l) => l.size as u64,
        Err(_) => lens.iter().map(|&b| footprint(b as u64)).sum(),
    }
}

fn floor_pow2(v: u32) -> u32 {
    if v.is_power_of_two() { v } else { (v.next_power_of_two() / 2).max(4) }
}

/// The edits that bring `physical` graphics bytes (textures plus whatever else the pages hold)
/// under `limit`, following the policy in the module notes. Sizes are counted as paged
/// ([`TexSize::footprint`]), so halving the texture that frees a whole page wins over one that
/// only shrinks inside its page.
pub fn shrink_plan(textures: &[TexSize], physical: u64, limit: u64, o: &Options) -> Plan {
    let before: u64 = footprint_of(textures);
    // What has to go, counted in paged texture memory: the pages also hold geometry, and small
    // textures share pages, so the textures' footprint is only compared with itself.
    let need = physical.saturating_sub((limit as f64 * o.margin) as u64);
    let target = before.saturating_sub(need);
    let mut st: Vec<State> = textures.iter().map(State::new).collect();
    let mut skipped = Vec::new();
    let mut open = vec![true; textures.len()];
    for (i, t) in textures.iter().enumerate() {
        if let Some(s) = skip(t) {
            skipped.push((t.clone(), s));
            open[i] = false;
            continue;
        }
        let s = &mut st[i];
        // Uncompressed 32-bit: compress, powers of two, full mips.
        if is_32bpp(t.format) && t.width.max(t.height) >= o.compress_side {
            s.w = floor_pow2(t.width);
            s.h = floor_pow2(t.height);
            s.format = Format::Dxt5;
            s.compress = true;
            s.mips = true;
        }
        // Nothing past the longest side.
        while (s.w >> s.k).max(s.h >> s.k) > o.max_side {
            s.k += 1;
        }
    }
    let total =
        |st: &[State]| -> u64 { paged(textures.iter().zip(st).map(|(t, s)| s.size(t).bytes())) };
    let mut after = total(&st);
    // A common ceiling comes down until the file fits.
    for floor in [o.min_side, o.floor_side] {
        while after > target {
            let pick = (0..textures.len())
                .filter(|&i| open[i])
                .filter(|&i| {
                    let s = &st[i];
                    (s.w >> (s.k + 1)).max(s.h >> (s.k + 1)) >= floor
                        && (s.w >> (s.k + 1)).min(s.h >> (s.k + 1)) >= 4
                })
                .max_by_key(|&i| {
                    let s = &st[i];
                    let t = &textures[i];
                    let now = s.size(t).footprint();
                    let next = State { k: s.k + 1, ..*s }.size(t).footprint();
                    (
                        (s.w >> s.k).max(s.h >> s.k),
                        std::cmp::Reverse(s.k),
                        role(t),
                        now - next,
                        std::cmp::Reverse(i),
                    )
                });
            let Some(i) = pick else { break };
            st[i].k += 1;
            after = total(&st);
        }
    }
    let mut edits = Vec::new();
    let mut changes = Vec::new();
    for (t, s) in textures.iter().zip(&st) {
        let e = s.edits(t);
        if e.is_empty() {
            continue;
        }
        changes.push((t.clone(), s.size(t)));
        edits.extend(e.into_iter().map(|e| (t.owner.clone(), t.name.clone(), e)));
    }
    Plan { edits, changes, skipped, before, after, fits: after <= target }
}

/// Fixes for the textures the budget check flags: sides that are not powers of two are
/// resized down to the nearest (mips rebuilt with them), and textures with one level above
/// 64 pixels get a mip chain. With `compress`, uncompressed 32-bit textures of 256 pixels or
/// more are block-compressed too (leave it off for render targets and UI art that needs exact
/// pixels). Palettes and tiny textures are left alone.
pub fn texture_fixes(textures: &[TexSize], compress: bool) -> Plan {
    let mut edits = Vec::new();
    let mut changes = Vec::new();
    let mut skipped = Vec::new();
    let mut after = 0;
    for t in textures {
        if let Some(s) = skip(t) {
            skipped.push((t.clone(), s));
            after += t.bytes();
            continue;
        }
        let (w, h) = (floor_pow2(t.width), floor_pow2(t.height));
        let mut next = t.clone();
        let mut e = Vec::new();
        if (w, h) != (t.width, t.height) {
            e.push(TextureEdit::Resize(w, h));
            next.width = w;
            next.height = h;
            if t.levels > 1 || w.max(h) > 64 {
                next.levels = athanor_texture::max_levels(t.format, w, h);
            }
        } else if t.levels <= 1 && t.width.max(t.height) > 64 {
            e.push(TextureEdit::GenerateMips);
            next.levels = athanor_texture::max_levels(t.format, w, h);
        }
        if compress && is_32bpp(t.format) && next.width.max(next.height) >= 256 {
            e.push(TextureEdit::Compress);
            next.format = Format::Dxt5;
            next.levels = athanor_texture::max_levels(next.format, next.width, next.height);
            if !e.iter().any(|e| matches!(e, TextureEdit::GenerateMips | TextureEdit::Resize(..))) {
                e.insert(0, TextureEdit::GenerateMips);
            }
        }
        after += next.bytes();
        if !e.is_empty() {
            changes.push((t.clone(), next));
            edits.extend(e.into_iter().map(|e| (t.owner.clone(), t.name.clone(), e)));
        }
    }
    Plan {
        edits,
        changes,
        skipped,
        before: textures.iter().map(TexSize::bytes).sum(),
        after,
        fits: true,
    }
}

/// Applies a plan's edits to a file's textures and returns the file rewritten, with one
/// warning per texture an edit could not be made to (that texture is kept as it was).
///
/// The textures to edit are decoded and re-encoded in parallel; each texture's edits run in a
/// fixed order (drop mips, resize, generate mips, compress) so the encoder only ever works on
/// the smaller image.
pub fn apply(
    file: &[u8],
    ext: &str,
    plan: &Plan,
    q: athanor_texture::Quality,
) -> Result<(Vec<u8>, Vec<String>), String> {
    use rayon::prelude::*;
    use std::collections::HashMap;

    if plan.edits.is_empty() {
        return Ok((file.to_vec(), Vec::new()));
    }
    let mut wanted: HashMap<(Option<String>, String), Vec<&TextureEdit>> = HashMap::new();
    for (o, n, e) in &plan.edits {
        wanted.entry((o.clone(), n.clone())).or_default().push(e);
    }
    let mut work: Vec<(Option<String>, athanor_texture::Tex, Vec<&TextureEdit>)> =
        athanor_texture::read_textures(file, ext)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter_map(|(o, t)| {
                let e = wanted.remove(&(o.clone(), t.name.clone()))?;
                Some((o, t, e))
            })
            .collect();
    let warnings: Vec<String> = work
        .par_iter_mut()
        .filter_map(|(o, t, edits)| {
            let before = t.clone();
            let r = edit_one(t, edits, q);
            r.err().map(|e| {
                *t = before;
                let who = o.as_deref().map(|o| format!("{o}/")).unwrap_or_default();
                format!("{who}{}: {e}; kept as it was", t.name)
            })
        })
        .collect();
    let mut done: HashMap<(Option<String>, String), athanor_texture::Tex> =
        work.into_iter().map(|(o, t, _)| ((o, t.name.clone()), t)).collect();
    let out = athanor_texture::rewrite_textures(file, ext, |o, t| {
        if let Some(n) = done.remove(&(o.map(str::to_string), t.name.clone())) {
            *t = n;
        }
    })
    .map_err(|e| e.to_string())?;
    Ok((out, warnings))
}

fn edit_one(
    t: &mut athanor_texture::Tex,
    edits: &[&TextureEdit],
    q: athanor_texture::Quality,
) -> Result<(), athanor_texture::Error> {
    let has = |f: fn(&TextureEdit) -> bool| edits.iter().any(|e| f(e));
    for e in edits {
        if let TextureEdit::DropMips(n) = e {
            t.drop_top_mips((*n).min(t.levels.saturating_sub(1)));
        }
    }
    let resized = has(|e| matches!(e, TextureEdit::Resize(..)));
    for e in edits {
        if let TextureEdit::Resize(w, h) = e {
            t.resize_q(*w, *h, q)?;
        }
    }
    if has(|e| matches!(e, TextureEdit::GenerateMips))
        || (resized && t.levels <= 1 && t.width.max(t.height) > 64)
    {
        t.generate_mips_q(q)?;
    }
    if has(|e| matches!(e, TextureEdit::Compress)) {
        let f = if t.has_alpha()? { Format::Dxt5 } else { Format::Dxt1 };
        t.convert_q(f, q)?;
    }
    Ok(())
}

/// What [`shrink_file`] or [`fix_file`] did, or would do on a dry run.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// Graphics (physical) and system (virtual) page bytes before and after.
    pub before: (u64, u64),
    pub after: (u64, u64),
    /// Each texture changed, old to new.
    pub lines: Vec<String>,
    /// Textures left alone, and why.
    pub skipped: Vec<String>,
    /// Textures that could not be edited, and overages that are not fixed automatically.
    pub warnings: Vec<String>,
    /// Where the original was kept, when the file changed.
    pub backup: Option<PathBuf>,
    /// Nothing was written.
    pub dry: bool,
    /// Whether the file is now under the budget.
    pub fits: bool,
}

fn ext_lower(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// The folder originals are kept in, outside every resource.
pub const BACKUP_DIR: &str = "athanor-backup";
/// Its name before the app was Athanor. An original kept there stays the one original.
pub const OLD_BACKUP_DIR: &str = "rcodewalker-backup";

/// Where a file's original is kept, outside the resources so the server never streams or
/// syncs it and no walk finds it again: beside the outermost `resources` folder above the
/// file, as `athanor-backup/resources/<same path>`; for a file outside any `resources`
/// folder, beside its resource (the folder holding `stream`); for a loose file, beside it.
/// An original already kept under [`OLD_BACKUP_DIR`] is named there.
pub fn backup_path(path: &Path) -> PathBuf {
    let (new, old) = (backup_in(path, BACKUP_DIR), backup_in(path, OLD_BACKUP_DIR));
    if !new.is_file() && old.is_file() { old } else { new }
}

fn backup_in(path: &Path, backups: &str) -> PathBuf {
    let is = |a: &Path, n: &str| a.file_name().is_some_and(|x| x.eq_ignore_ascii_case(n));
    let anchor = path
        .ancestors()
        .skip(1)
        .filter(|a| is(a, "resources"))
        .last()
        .or_else(|| {
            // The outermost [category] folder, so a category passed on its own keeps its
            // backups outside it.
            path.ancestors()
                .skip(1)
                .filter(|a| {
                    a.file_name().is_some_and(|n| {
                        let n = n.to_string_lossy();
                        n.len() > 2 && n.starts_with('[') && n.ends_with(']')
                    })
                })
                .last()
        })
        .or_else(|| {
            // The folder holding the resource's folder: backups go one above it, outside
            // whatever folder of resources was opened.
            path.ancestors()
                .skip(1)
                .filter(|a| is(a, "stream"))
                .last()
                .and_then(Path::parent)
                .and_then(Path::parent)
        })
        .and_then(Path::parent);
    match anchor {
        Some(root) => root.join(backups).join(path.strip_prefix(root).unwrap_or(path.as_ref())),
        None => {
            let dir = path.parent().unwrap_or(Path::new(""));
            dir.join(backups).join(path.file_name().unwrap_or_default())
        }
    }
}

/// Where earlier versions kept the original: `<resource>/.rcw-backup/<path in the resource>`,
/// at the outermost such folder, and `<file>.bak`.
fn legacy_backups(path: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let stream = path
        .ancestors()
        .skip(1)
        .filter(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("stream")))
        .last();
    if let Some(root) = stream.and_then(Path::parent) {
        v.push(root.join(".rcw-backup").join(path.strip_prefix(root).unwrap_or(path.as_ref())));
    }
    let mut old = path.as_os_str().to_owned();
    old.push(".bak");
    v.push(PathBuf::from(old));
    v
}

/// Checks a rewritten file before it replaces the original: it parses, holds the same textures
/// by owner and name, and the textures that were to be left alone are byte
/// for byte what they were.
fn verify(original: &[u8], new: &[u8], ext: &str) -> Result<(), String> {
    crate::budget::page_sizes_of(new).ok_or("the rewritten file has no RSC7 header")?;
    // A texture dictionary is built again from its textures, so its system pages are new and
    // have no word for word counterpart in the original; a drawable keeps its own.
    if ext == "ytd" {
        check_dictionary(&Resource::from_file(new).map_err(|e| e.to_string())?)?;
    } else {
        check_pointers(original, new)?;
        // A file rewritten in place keeps its pages info, with a slot for each page it had.
        let pages = |f: &[u8]| -> Result<(u32, u32), String> {
            let r = Resource::from_file(f).map_err(|e| e.to_string())?;
            Ok((r.system_flags.page_count(), r.graphics_flags.page_count()))
        };
        let (was, now) = (pages(original)?, pages(new)?);
        if now.0 + now.1 > was.0 + was.1 {
            return Err(format!(
                "the rewritten file takes {} pages where its pages info has room for {}",
                now.0 + now.1,
                was.0 + was.1
            ));
        }
    }
    // Only what the rewrite brought in counts: some files ship textures that share pixels.
    let was = check_pixels(original, ext)?;
    if let Some(p) = check_pixels(new, ext)?.into_iter().find(|p| !was.contains(p)) {
        return Err(p);
    }
    let a = read_sizes(original, ext)?;
    let b = read_sizes(new, ext).map_err(|e| format!("the rewritten file does not parse: {e}"))?;
    // By name, not by place: a dictionary is written sorted by name hash, as the game looks
    // textures up, whatever order its author's tool left them in.
    let keys = |v: &[TexSize]| {
        let mut k: Vec<_> = v.iter().map(|t| (t.owner.clone(), t.name.clone())).collect();
        k.sort();
        k
    };
    if a.len() != b.len() || keys(&a) != keys(&b) {
        return Err(format!(
            "the rewritten file holds {} textures where the original holds {}, or names changed",
            b.len(),
            a.len()
        ));
    }
    if ext == "ytd" {
        // The names as stored, byte for byte, and the hashes the game looks them up by.
        let names = |f: &[u8]| -> Result<(Vec<Vec<u8>>, Vec<u32>), String> {
            let r = Resource::from_file(f).map_err(|e| e.to_string())?;
            let d = athanor_formats::texture::TextureDictionary::from_ytd(&r);
            let mut n: Vec<Vec<u8>> = d.textures().map(|t| t.name_bytes().to_vec()).collect();
            let mut h: Vec<u32> = d.hashes().collect();
            n.sort();
            h.sort_unstable();
            Ok((n, h))
        };
        let (na, ha) = names(original)?;
        let (nb, hb) = names(new)?;
        if na != nb {
            return Err("a texture name changed in the rewritten dictionary".into());
        }
        if ha != hb {
            return Err("a texture's name hash changed in the rewritten dictionary".into());
        }
    }
    let kept = |f: &[u8]| -> Result<Vec<athanor_texture::Tex>, String> {
        let mut v: Vec<athanor_texture::Tex> = athanor_texture::read_textures(f, ext)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|(_, t)| t)
            .filter(|t| t.name.to_ascii_lowercase().ends_with("_pal"))
            .collect();
        v.sort_by(|x, y| x.name.cmp(&y.name));
        Ok(v)
    };
    if kept(original)? != kept(new)? {
        return Err("a tint palette changed in the rewritten file".into());
    }
    Ok(())
}

/// Walks every pointer of a rewritten resource, as the game does when it loads it: each word
/// of the system pages that was a pointer in the original must still point inside the new
/// file's system (virtual) or graphics (physical) pages. The game refuses a file that fails this ("Invalid fixup, address is neither
/// virtual nor physical").
pub fn check_pointers(original: &[u8], new: &[u8]) -> Result<(), String> {
    let a = Resource::from_file(original).map_err(|e| e.to_string())?;
    let b =
        Resource::from_file(new).map_err(|e| format!("the rewritten file does not parse: {e}"))?;
    let valid = |r: &Resource<'_>, v: u64| -> Option<bool> {
        match v >> 28 {
            5 => Some((v & 0x0FFF_FFFF) < r.system_flags.size() as u64),
            6 => Some((v & 0x0FFF_FFFF) < r.graphics_flags.size() as u64),
            _ => None,
        }
    };
    let word = |s: &[u8], at: usize| u64::from_le_bytes(s[at..at + 8].try_into().unwrap());
    let (sa, sb) = (a.system(), b.system());
    if sa.len() != sb.len() {
        // Rebuilt whole (a .ytd): walk the dictionary as the game does.
        return check_dictionary(&b);
    }
    for at in (0..sb.len().saturating_sub(7)).step_by(8) {
        let (va, vb) = (word(sa, at), word(sb, at));
        let was = valid(&a, va) == Some(true);
        match valid(&b, vb) {
            Some(false) if was => {
                return Err(format!(
                    "pointer at 0x{at:X} would be refused by the game: {vb:#X} is past the \
                     {} pages",
                    if vb >> 28 == 5 { "system" } else { "graphics" }
                ));
            }
            None if was => {
                return Err(format!(
                    "pointer at 0x{at:X} ({va:#X}) became {vb:#X}, neither system nor graphics"
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The pointers of a texture dictionary rebuilt from scratch: its hash and texture arrays,
/// every texture header and name in the system pages, and every texture's pixels, whole, in
/// the graphics pages.
fn check_dictionary(r: &Resource<'_>) -> Result<(), String> {
    let sys = r.system_flags.size() as u64;
    let gfx = r.graphics_flags.size() as u64;
    let in_sys = |v: u64| v >> 28 == 5 && (v & 0x0FFF_FFFF) < sys;
    let d = athanor_formats::texture::TextureDictionary::from_ytd(r);
    let root = d.block();
    for at in [0x20, 0x30] {
        let v = root.u64(at);
        if v != 0 && !in_sys(v) {
            return Err(format!(
                "dictionary pointer at 0x{at:X} ({v:#X}) is past the system pages"
            ));
        }
    }
    for t in d.textures() {
        let b = t.block();
        if !in_sys(b.ptr()) {
            return Err(format!("{}: its header is past the system pages", t.name()));
        }
        let name = b.u64(0x28);
        if name != 0 && !in_sys(name) {
            return Err(format!("{}: its name pointer is past the system pages", t.name()));
        }
        let px = b.u64(0x70);
        if px >> 28 != 6 || (px & 0x0FFF_FFFF) + t.data_len() as u64 > gfx {
            return Err(format!("{}: its pixels ({px:#X}) are past the graphics pages", t.name()));
        }
    }
    Ok(())
}

/// What is wrong with where a file's texture pixels lie: pixels that are not whole inside one
/// graphics page (the game maps pages one by one, so pixels across a boundary are read from
/// whatever follows), and textures whose pixels overlap. Each is named by texture, so two
/// files' lists compare.
pub fn check_pixels(file: &[u8], ext: &str) -> Result<Vec<String>, String> {
    let mut bad = Vec::new();
    let res = Resource::from_file(file).map_err(|e| e.to_string())?;
    let f = res.graphics_flags.0;
    let base = 0x200u64 << (f & 0xF);
    let counts = [
        ((f >> 4) & 0x1, 256u64),
        ((f >> 5) & 0x3, 128),
        ((f >> 7) & 0xF, 64),
        ((f >> 11) & 0x3F, 32),
        ((f >> 17) & 0x7F, 16),
        ((f >> 24) & 0x1, 8),
        ((f >> 25) & 0x1, 4),
        ((f >> 26) & 0x1, 2),
        ((f >> 27) & 0x1, 1),
    ];
    let mut pages: Vec<(u64, u64)> = Vec::new();
    let mut at = 0u64;
    for (n, units) in counts {
        for _ in 0..n {
            pages.push((at, at + base * units));
            at += base * units;
        }
    }
    let mut blocks: Vec<(u64, u64, String)> = Vec::new();
    for (_, dict) in athanor_texture::embedded::dictionaries(&res, ext) {
        for t in dict.textures() {
            let len = t.data_len() as u64;
            let p = t.block().u64(0x70);
            if len == 0 || p == 0 {
                continue;
            }
            if p >> 28 != 6 {
                bad.push(format!("{}: its pixels are not in graphics memory", t.name()));
                continue;
            }
            let o = p & 0x0FFF_FFFF;
            let i = pages.partition_point(|pg| pg.0 <= o);
            if i == 0 || o + len > pages[i - 1].1 {
                bad.push(format!("{}: its pixels cross a page boundary", t.name()));
                continue;
            }
            blocks.push((o, o + len, t.name().to_string()));
        }
    }
    blocks.sort();
    blocks.dedup_by(|b, a| a.0 == b.0 && a.1 == b.1);
    for w in blocks.windows(2) {
        if w[1].0 < w[0].1 {
            let (x, y) = if w[0].2 <= w[1].2 { (&w[0].2, &w[1].2) } else { (&w[1].2, &w[0].2) };
            bad.push(format!("{x} and {y}: their pixels overlap"));
        }
    }
    Ok(bad)
}

/// Keeps the original at [`backup_path`] (an older backup is kept: it is the real original)
/// and replaces the file through a temporary beside it.
fn write_with_backup(path: &Path, original: &[u8], new: &[u8]) -> Result<PathBuf, String> {
    let bak = backup_path(path);
    if !bak.exists() {
        if let Some(d) = bak.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        std::fs::write(&bak, original).map_err(|e| format!("{}: {e}", bak.display()))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, new).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(bak)
}

fn sizes(b: &[u8]) -> Result<(u64, u64), String> {
    crate::budget::page_sizes_of(b)
        .map(|(v, p)| (p, v))
        .ok_or_else(|| "not an RSC7 resource (escrowed or corrupt)".to_string())
}

fn diff_lines(a: &[TexSize], b: &[TexSize]) -> Vec<String> {
    // Paired by name: a rewritten dictionary may hold its textures in another order.
    let by: std::collections::HashMap<(&Option<String>, &str), &TexSize> =
        b.iter().map(|t| ((&t.owner, t.name.as_str()), t)).collect();
    a.iter()
        .filter_map(|x| by.get(&(&x.owner, x.name.as_str())).map(|y| (x, *y)))
        .filter(|(x, y)| x != y)
        .map(|(x, y)| format!("{}: {} -> {}", x.who(), x.describe(), y.describe()))
        .collect()
}

/// Brings one oversized file strictly under `limit` graphics bytes, following the policy in the
/// module notes, and reports every texture changed. With `dry`, everything is done in memory
/// and nothing is written. The original is kept at [`backup_path`].
pub fn shrink_file(
    path: &Path,
    limit: u64,
    o: &Options,
    q: athanor_texture::Quality,
    dry: bool,
) -> Result<Outcome, String> {
    let ext = ext_lower(path);
    let original = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if original.is_empty() {
        return Err("empty file".into());
    }
    let before = sizes(&original)?;
    let mut out = Outcome { before, after: before, dry, ..Default::default() };
    if before.1 > limit {
        out.warnings.push(format!(
            "{:.1} MiB of virtual memory: geometry or collision, which is not reduced \
             automatically (decimating map models breaks them); split the model or simplify it \
             in a modelling tool",
            before.1 as f64 / 1048576.
        ));
    }
    let first = read_sizes(&original, &ext)?;
    let mut bytes = original.clone();
    // Every pass plans from the original, so the ceiling stays common to all textures; what the
    // pages hold besides texture pixels (geometry, page packing) is learnt from each attempt.
    let mut margin = o.margin;
    if before.0 >= limit {
        let skipped = shrink_plan(&first, before.0, limit, o).skipped;
        out.skipped = skipped.iter().map(|(t, s)| format!("{}: {}", t.who(), s.reason())).collect();
        // Planned from the original's pages; what page packing adds on top of the plan is
        // learnt from each attempt and planned for in the next.
        let mut extra = 0u64;
        for _ in 0..10 {
            let plan = shrink_plan(&first, before.0 + extra, limit, &Options { margin, ..*o });
            let (next, warn) = if plan.edits.is_empty() {
                (original.clone(), Vec::new())
            } else {
                apply(&original, &ext, &plan, q)?
            };
            let phys = sizes(&next)?.0;
            bytes = next;
            out.warnings = warn;
            if phys < limit || (!plan.fits && !plan.edits.is_empty()) {
                break;
            }
            let aim = (limit as f64 * margin) as u64;
            let over = phys.saturating_sub(aim);
            if over > 0 {
                extra += over;
            } else {
                margin *= 0.95;
            }
            if extra > before.0 {
                break;
            }
        }
    }
    verify(&original, &bytes, &ext)?;
    out.after = sizes(&bytes)?;
    out.lines = diff_lines(&first, &read_sizes(&bytes, &ext)?);
    out.fits = out.after.0 < limit && out.after.1 <= limit;
    if out.after.0 >= limit && out.before.0 >= limit {
        out.warnings.push(
            "still over the physical budget with every texture at the smallest allowed size: \
             split the textures into a second .ytd"
                .into(),
        );
    }
    if bytes != original && !dry {
        out.backup = Some(write_with_backup(path, &original, &bytes)?);
    }
    Ok(out)
}

/// Resizes the file's non-power-of-two textures, gives mip-less ones a mip chain and, with
/// `compress`, block-compresses uncompressed ones. With `dry`, nothing is written; the
/// original is kept at [`backup_path`].
///
/// A fix never pushes a file over `limit`: a mip chain adds a third to a texture, and a 1 MiB
/// texture then needs a 2 MiB page, so mips go only where they fit, largest textures left
/// without first (they keep their full resolution, as their author shipped them).
pub fn fix_file(
    path: &Path,
    compress: bool,
    limit: u64,
    q: athanor_texture::Quality,
    dry: bool,
) -> Result<Outcome, String> {
    let ext = ext_lower(path);
    let original = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let before = sizes(&original)?;
    let first = read_sizes(&original, &ext)?;
    let mut plan = texture_fixes(&first, compress);
    let mut out = Outcome { before, after: before, fits: true, dry, ..Default::default() };
    let mut held: Vec<String> = Vec::new();
    let mut bytes = original.clone();
    for _ in 0..12 {
        if plan.edits.is_empty() {
            bytes = original.clone();
            out.warnings.clear();
            break;
        }
        let (next, warn) = apply(&original, &ext, &plan, q)?;
        bytes = next;
        out.warnings = warn;
        if before.0 >= limit || sizes(&bytes)?.0 < limit {
            break;
        }
        // Over: leave the largest remaining texture without its new mips, and try again.
        let grows = |n: &(Option<String>, String)| {
            plan.changes
                .iter()
                .find(|(a, _)| (&a.owner, &a.name) == (&n.0, &n.1))
                .map_or(0, |(a, b)| b.footprint().saturating_sub(a.footprint()))
        };
        let Some(worst) = plan
            .edits
            .iter()
            .filter(|e| e.2 == TextureEdit::GenerateMips)
            .map(|e| (e.0.clone(), e.1.clone()))
            .max_by_key(|n| grows(n))
        else {
            break;
        };
        plan.edits
            .retain(|e| !(e.0 == worst.0 && e.1 == worst.1 && e.2 == TextureEdit::GenerateMips));
        plan.changes.retain(|(a, _)| (&a.owner, &a.name) != (&worst.0, &worst.1));
        held.push(match &worst.0 {
            Some(o) => format!("{o}/{}", worst.1),
            None => worst.1.clone(),
        });
    }
    if !held.is_empty() {
        out.warnings.push(format!(
            "left without mips so the file stays under {} MiB (a mip chain would move each into \
             a page twice its size): {}",
            limit >> 20,
            held.join(", ")
        ));
    }
    verify(&original, &bytes, &ext)?;
    out.after = sizes(&bytes)?;
    out.fits = out.after.0 < limit || before.0 >= limit;
    out.lines = diff_lines(&first, &read_sizes(&bytes, &ext)?);
    if bytes != original && !dry {
        out.backup = Some(write_with_backup(path, &original, &bytes)?);
    }
    Ok(out)
}

/// Undoes [`shrink_file`] or [`fix_file`]: puts the original back from [`backup_path`], or
/// from where earlier versions kept it.
pub fn restore(path: &Path) -> Result<bool, String> {
    for bak in std::iter::once(backup_path(path)).chain(legacy_backups(path)) {
        if bak.is_file() {
            std::fs::copy(&bak, path).map_err(|e| format!("{}: {e}", path.display()))?;
            std::fs::remove_file(&bak).map_err(|e| format!("{}: {e}", bak.display()))?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether [`restore`] has an original to put back.
pub fn has_backup(path: &Path) -> bool {
    std::iter::once(backup_path(path)).chain(legacy_backups(path)).any(|b| b.is_file())
}

/// Every original kept for a file under `dir`, wherever it was kept, as (file, backup).
pub fn backups_under(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() {
                if !crate::workspace::skipped_dir(&e.file_name().to_string_lossy()) {
                    stack.push(p);
                }
            } else if matches!(ext_lower(&p).as_str(), "ytd" | "ydr" | "ydd" | "yft")
                && let Some(b) =
                    std::iter::once(backup_path(&p)).chain(legacy_backups(&p)).find(|b| b.is_file())
            {
                out.push((p, b));
            }
        }
    }
    out.sort();
    out
}

/// Puts back every original kept for a file under `dir`; returns how many.
pub fn restore_all(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut done = Vec::new();
    for (p, _) in backups_under(dir) {
        if restore(&p)? {
            done.push(p);
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tex(name: &str, side: u32, levels: u32, format: Format) -> TexSize {
        TexSize { owner: None, name: name.into(), width: side, height: side, levels, format }
    }

    #[test]
    fn caps_sides_then_lowers_a_common_ceiling() {
        // One 4096 and two 2048 DXT5 with mips, plus a palette.
        let pal = TexSize { height: 4, ..tex("prop_x_pal", 256, 1, Format::A8R8G8B8) };
        let t = [
            tex("piano", 4096, 13, Format::Dxt5),
            tex("stool", 2048, 12, Format::Dxt5),
            tex("stool_n", 2048, 12, Format::Dxt5),
            pal.clone(),
        ];
        let physical = footprint_of(&t);
        let p = shrink_plan(&t, physical, 16 << 20, &Options::default());
        assert!(p.fits, "{p:?}");
        assert!(p.after <= 15 << 20, "{}", p.after);
        // The 4096 comes down to 2048 by dropping a mip; at the 2048 ceiling the textures not
        // yet halved go first, the diffuse before the normal map. Each 2048 DXT5 chain takes an
        // 8 MiB page, so only one of them can stay.
        assert_eq!(
            p.edits,
            vec![
                (None, "piano".into(), TextureEdit::DropMips(1)),
                (None, "stool".into(), TextureEdit::DropMips(1)),
                (None, "stool_n".into(), TextureEdit::DropMips(1)),
            ],
            "{:?}",
            p.describe()
        );
        assert_eq!(p.skipped, vec![(pal, Skip::Palette)]);
        assert_eq!(p.describe()[0], "piano: 4096x4096 DXT5, 13 mips -> 2048x2048 DXT5, 12 mips");
    }

    #[test]
    fn compresses_uncompressed_and_resizes_without_mips() {
        let mut odd = tex("raw", 1000, 1, Format::A8R8G8B8);
        odd.height = 500;
        let t = [odd, tex("bc7", 4096, 1, Format::Bc7)];
        let physical: u64 = t.iter().map(TexSize::bytes).sum();
        let p = shrink_plan(&t, physical, 64 << 20, &Options::default());
        assert_eq!(
            p.edits,
            vec![
                (None, "raw".into(), TextureEdit::Resize(512, 256)),
                (None, "raw".into(), TextureEdit::GenerateMips),
                (None, "raw".into(), TextureEdit::Compress),
                (None, "bc7".into(), TextureEdit::Resize(2048, 2048)),
            ]
        );
        assert_eq!(p.changes[1].1.format, Format::Bc7, "BC7 stays BC7");
    }

    #[test]
    fn goes_below_the_minimum_only_when_it_must() {
        let t: Vec<TexSize> =
            (0..40).map(|i| tex(&format!("t{i}"), 512, 10, Format::Dxt5)).collect();
        let physical = footprint_of(&t);
        let p = shrink_plan(&t, physical, 8 << 20, &Options::default());
        assert!(p.fits);
        assert!(p.edits.iter().all(|e| e.2 == TextureEdit::DropMips(1)));
        let p = shrink_plan(&t, physical, 32 << 20, &Options::default());
        assert!(p.edits.is_empty(), "already fits");
    }

    #[test]
    fn fixes_odd_sizes_and_missing_mips() {
        let mut odd = tex("odd", 1000, 1, Format::Dxt5);
        odd.height = 500;
        let p = texture_fixes(
            &[odd, tex("flat", 1024, 1, Format::Dxt5), tex("fine", 1024, 11, Format::Dxt5)],
            false,
        );
        assert_eq!(
            p.edits,
            vec![
                (None, "odd".into(), TextureEdit::Resize(512, 256)),
                (None, "flat".into(), TextureEdit::GenerateMips)
            ]
        );
    }

    #[test]
    fn backups_go_beside_the_stream_folder() {
        let p = Path::new("srv/resources/[MLO]/house/stream/sub/a.ydr");
        assert_eq!(
            backup_path(p),
            Path::new("srv/athanor-backup/resources/[MLO]/house/stream/sub/a.ydr")
        );
        // A stream folder inside a stream folder still backs up outside both, and outside the
        // folder of resources that was opened.
        let p = Path::new("docs/mods/house/stream/stream/a.ydr");
        assert_eq!(backup_path(p), Path::new("docs/athanor-backup/mods/house/stream/stream/a.ydr"));
        let p = Path::new("docs/[MLO]/house/stream/a.ydr");
        assert_eq!(backup_path(p), Path::new("docs/athanor-backup/[MLO]/house/stream/a.ydr"));
        assert_eq!(backup_path(Path::new("x/a.ytd")), Path::new("x/athanor-backup/a.ytd"));
    }

    fn image(name: &str, w: u32, h: u32, f: Format, mips: bool) -> athanor_texture::Tex {
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                px.extend_from_slice(&[(x * 3) as u8, (y * 5) as u8, (x ^ y) as u8, 255]);
            }
        }
        athanor_texture::Tex::from_rgba(name, w, h, &px, f, mips, athanor_texture::Quality::Fast)
            .unwrap()
    }

    #[test]
    fn shrinks_and_fixes_files_on_disk() {
        let dir =
            std::env::temp_dir().join(format!("athanor-fivem-compress-{}", std::process::id()));
        let stream = dir.join("resources").join("res").join("stream");
        std::fs::create_dir_all(&stream).unwrap();
        // An uncompressed 2048 with mips (about 21 MiB), a BC1 1024 and a palette.
        let ytd = athanor_texture::ytd::write(&[
            image("raw", 2048, 2048, Format::A8R8G8B8, true),
            image("bc1", 1024, 1024, Format::Dxt1, true),
            image("prop_a_pal", 256, 4, Format::A8R8G8B8, false),
        ])
        .unwrap();
        let path = stream.join("big.ytd");
        std::fs::write(&path, &ytd).unwrap();
        let (_, phys) = crate::budget::page_sizes_of(&ytd).unwrap();
        assert!(phys > 16 << 20, "{phys}");
        let q = athanor_texture::Quality::Fast;
        let dry = shrink_file(&path, 16 << 20, &Options::default(), q, true).unwrap();
        assert!(dry.fits && dry.backup.is_none(), "{dry:?}");
        assert_eq!(std::fs::read(&path).unwrap(), ytd, "a dry run writes nothing");
        let o = shrink_file(&path, 16 << 20, &Options::default(), q, false).unwrap();
        assert!(o.fits, "{o:?}");
        assert!(o.warnings.is_empty(), "{:?}", o.warnings);
        assert_eq!(o.lines, vec!["raw: 2048x2048 A8R8G8B8, 12 mips -> 2048x2048 DXT1, 12 mips"]);
        assert_eq!(o.skipped.len(), 1, "{:?}", o.skipped);
        let now = std::fs::read(&path).unwrap();
        assert!(crate::budget::page_sizes_of(&now).unwrap().1 < 16 << 20);
        assert_eq!(
            o.backup.as_deref(),
            Some(dir.join("athanor-backup/resources/res/stream/big.ytd").as_path())
        );
        assert_eq!(std::fs::read(o.backup.unwrap()).unwrap(), ytd);

        // An original kept under the old name is neither kept twice nor lost.
        std::fs::rename(dir.join(BACKUP_DIR), dir.join(OLD_BACKUP_DIR)).unwrap();
        assert!(has_backup(&path));

        // A tighter budget lowers the ceiling as well; the palette stays byte for byte.
        let o = shrink_file(&path, 2 << 20, &Options::default(), q, false).unwrap();
        assert!(o.fits, "{o:?}");
        let tex = read_sizes(&std::fs::read(&path).unwrap(), "ytd").unwrap();
        assert!(tex.iter().all(|t| t.width <= 1024), "{tex:?}");
        assert!(!dir.join(BACKUP_DIR).exists());
        assert!(restore(&path).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), ytd);

        // Odd sizes and missing mips.
        let odd = athanor_texture::ytd::write(&[
            image("odd", 600, 300, Format::Dxt5, false),
            image("flat", 256, 256, Format::Dxt1, false),
        ])
        .unwrap();
        let path = stream.join("odd.ytd");
        std::fs::write(&path, &odd).unwrap();
        let o = fix_file(&path, false, 16 << 20, q, false).unwrap();
        assert!(o.warnings.is_empty(), "{:?}", o.warnings);
        let tex = read_sizes(&std::fs::read(&path).unwrap(), "ytd").unwrap();
        let odd = tex.iter().find(|t| t.name == "odd").unwrap();
        let flat = tex.iter().find(|t| t.name == "flat").unwrap();
        assert_eq!((odd.width, odd.height), (512, 256));
        assert!(odd.levels > 1 && flat.levels > 1);
        std::fs::remove_dir_all(&dir).ok();
    }
}
