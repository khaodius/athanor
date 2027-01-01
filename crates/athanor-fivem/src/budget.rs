//! Streaming budget checks: resources whose memory the client warns about or fails on.
//!
//! The 16 MiB a resource's physical (graphics) or virtual (system) pages may take before the
//! client logs "Oversized assets can and WILL lead to streaming issues" is read from each
//! file's 16-byte header alone, so a whole server is checked without inflating anything.
//! Textures, when asked for, are read from `.ytd` files and the dictionaries embedded in
//! `.ydr`, `.ydd` and `.yft` files: sides that are not powers of two, a single mip where
//! the game expects a chain, and block-compressed sizes not a multiple of four.

use std::path::{Path, PathBuf};

use athanor_rpf::{PageFlags, RSC7_MAGIC};
use rayon::prelude::*;

use crate::Severity;
use crate::workspace::Workspace;

/// The budget the client warns past: 16 MiB.
pub const DEFAULT_LIMIT: u64 = 16 << 20;

/// What to check.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Bytes of graphics pages past which a file is oversized.
    pub physical: u64,
    /// Bytes of system pages past which a file is oversized.
    pub virtual_: u64,
    /// Read every texture (slower: inflates the files).
    pub textures: bool,
    /// A side past which a texture is worth a note.
    pub max_side: u32,
    /// Check each file's page map and texture pointers as the game reads them on load (inflates
    /// the files, as `textures` does; both share one read).
    pub audit: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            physical: DEFAULT_LIMIT,
            virtual_: DEFAULT_LIMIT,
            textures: true,
            max_side: 4096,
            audit: true,
        }
    }
}

/// What a finding is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Oversized,
    Duplicate,
    NotPowerOfTwo,
    NoMips,
    BadBlockSize,
    LargeTexture,
    Unreadable,
    Broken,
}

impl Kind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Oversized => "oversized",
            Self::Duplicate => "duplicate name",
            Self::NotPowerOfTwo => "not power of two",
            Self::NoMips => "no mips",
            Self::BadBlockSize => "bad block size",
            Self::LargeTexture => "large texture",
            Self::Unreadable => "unreadable",
            Self::Broken => "broken resource",
        }
    }
    /// What the finding does in game and how to fix it.
    pub const fn detail(self) -> &'static str {
        match self {
            Self::Oversized => {
                "The client keeps every streamed asset in fixed memory pools; a file past 16 MiB of physical (video: texture pixels, some vertex data) or virtual (system: geometry, collision) memory is logged as oversized and can fail to stream; with several near it, textures load late, stay blurry, flicker to low detail or vanish, and players with less video memory crash. Physical overages are fixed by Shrink: uncompressed textures are block-compressed, sides over 2048 come down, then the largest textures are halved together until the file is under 16 MiB; tint palettes (_pal) and tiny textures are never touched, names and texture counts never change, the rewritten file is parsed and every pointer checked before it replaces the original, and the original is kept in athanor-backup beside the resources folder. Virtual overages are geometry or collision: split the model or simplify it in a modelling tool."
            }
            Self::Duplicate => {
                "Two resources stream a file of the same name: the game uses only the one started last, so the other's edit never shows, and which wins depends on the start order. Fix: remove the copy you do not want, rename one, or reorder the resources on the Workspace tab."
            }
            Self::NotPowerOfTwo => {
                "GPUs store textures in power-of-two blocks; other sizes waste memory and their mips blur unevenly, and some drivers show them black. Fix: resize to the nearest power of two (512, 1024, 2048) when re-exporting."
            }
            Self::NoMips => {
                "Without a mip chain the full-size texture is drawn even far away: it shimmers and sparkles at range, costs bandwidth every frame and streams in at full size. Fix: Generate mips (keeps the format), or re-export with mipmaps on."
            }
            Self::BadBlockSize => {
                "Block-compressed (DXT/BC) textures are stored in 4x4 blocks; other sizes read past their data and show garbage or crash some drivers. Sides under 4 (the 2x2 textures in the game's own LOD files) are fine. Fix: Fix textures resizes to a power of two."
            }
            Self::LargeTexture => {
                "Not an error: a texture this large takes a big share of the streaming budget for detail rarely seen up close. Fix if the file is near budget: drop a mip level."
            }
            Self::Unreadable => {
                "The file is empty, or not a resource the game can read: escrowed by FiveM's asset escrow (only the FiveM client can decrypt it), corrupt, or a different file renamed. Escrowed files are fine in game; anything else should be re-exported."
            }
            Self::Broken => {
                "The file reads, but not as the game loads it. Every resource keeps a page map table the loader fills with one address per page; a file declaring more pages than the table has slots has the data after the table overwritten on load, and the client fails with \"Invalid fixup, address is neither virtual nor physical\" or crashes later while driving near it. A texture whose header, name or pixels lie past the declared pages fails the same way. Fix: Restore the original from athanor-backup if the file was rewritten, then shrink it again with a build that keeps the page count; otherwise re-export it."
            }
        }
    }
}

/// One finding; [`Kind::detail`] explains it.
#[derive(Debug, Clone)]
pub struct Finding {
    pub severity: Severity,
    pub kind: Kind,
    /// Index into the workspace's resources.
    pub resource: usize,
    pub path: PathBuf,
    /// The texture, for texture findings.
    pub texture: Option<String>,
    pub message: String,
}

/// A resource file's system (virtual) and graphics (physical) page sizes, from its header.
pub fn page_sizes(path: &Path) -> Option<(u64, u64)> {
    use std::io::Read;
    let mut h = [0u8; 16];
    std::fs::File::open(path).ok()?.read_exact(&mut h).ok()?;
    page_sizes_of(&h)
}

/// [`page_sizes`] of a header already read.
pub fn page_sizes_of(h: &[u8]) -> Option<(u64, u64)> {
    let w = |i: usize| u32::from_le_bytes(h.get(i..i + 4)?.try_into().ok()?).into();
    let magic: Option<u32> = w(0);
    if magic? != RSC7_MAGIC {
        return None;
    }
    let (s, g): (u32, u32) = (w(8)?, w(12)?);
    Some((PageFlags(s).size() as u64, PageFlags(g).size() as u64))
}

fn mib(b: u64) -> f64 {
    b as f64 / (1024. * 1024.)
}

/// A file's texture findings, by the rules the fixer follows: tint palettes, textures with a
/// side under 16 pixels and formats the encoder does not handle are never reported (the fixer
/// leaves them as they are, and the game's own files are full of them); sides under 4 are fine
/// in block formats (the game ships 2x2 DXT textures); and a texture whose mips would push the
/// file over `limit` is a note, not a warning, since the fixer leaves it full size without
/// them.
fn textures(
    bytes: &[u8],
    kind: &str,
    max_side: u32,
    limit: u64,
) -> Result<Vec<(Severity, Kind, String, String)>, String> {
    use crate::compress::{TexSize, footprint_of, read_sizes, skip};
    let phys = page_sizes_of(bytes).map_or(0, |s| s.1);
    let list = read_sizes(bytes, kind)?;
    let mut out = Vec::new();
    // Mips that fit, smallest growth first, as the fixer adds them.
    let mut missing: Vec<(u64, &TexSize)> = list
        .iter()
        .filter(|t| skip(t).is_none() && t.levels <= 1 && t.width.max(t.height) > 64)
        .map(|t| {
            let with = TexSize {
                levels: athanor_texture::max_levels(t.format, t.width, t.height),
                ..t.clone()
            };
            (with.footprint().saturating_sub(t.footprint()), t)
        })
        .collect();
    missing.sort_by_key(|m| m.0);
    let mut room = limit.saturating_sub(phys.max(footprint_of(&list)));
    for (grow, t) in missing {
        let (w, h) = (t.width, t.height);
        if grow < room {
            room -= grow;
            out.push((
                Severity::Warning,
                Kind::NoMips,
                t.name.clone(),
                format!("{w}x{h} has no mips: shimmers at range and streams in at full size"),
            ));
        } else {
            out.push((
                Severity::Info,
                Kind::NoMips,
                t.name.clone(),
                format!(
                    "{w}x{h} has no mips, and adding them would push the file over {} MiB: kept \
                     full size without them",
                    limit >> 20
                ),
            ));
        }
    }
    for t in &list {
        if skip(t).is_some() {
            continue;
        }
        let (w, h) = (t.width, t.height);
        if !w.is_power_of_two() || !h.is_power_of_two() {
            out.push((
                Severity::Warning,
                Kind::NotPowerOfTwo,
                t.name.clone(),
                format!("{w}x{h} is not a power of two: the GPU pads it and mips blur unevenly"),
            ));
        }
        if t.format.block_bytes().is_some() && w.min(h) >= 4 && (w % 4 != 0 || h % 4 != 0) {
            out.push((
                Severity::Error,
                Kind::BadBlockSize,
                t.name.clone(),
                format!("{w}x{h} {} is not a multiple of 4", t.format.name()),
            ));
        }
        if w.max(h) > max_side {
            out.push((
                Severity::Info,
                Kind::LargeTexture,
                t.name.clone(),
                format!("{w}x{h} {}, {:.1} MiB", t.format.name(), mib(t.bytes())),
            ));
        }
    }
    Ok(out)
}

/// What a header scan of every enabled resource's resource files found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeaderSummary {
    /// `.ytd`, `.ydr`, `.ydd`, `.yft` and `.ybn` files read.
    pub files: usize,
    /// Zero-length files, skipped.
    pub empty: usize,
    /// Files whose magic is not RSC7 (escrowed or corrupt), skipped.
    pub escrowed: usize,
    /// Files past the physical (graphics) and virtual (system) budgets.
    pub over_physical: usize,
    pub over_virtual: usize,
}

/// Reads 16 bytes of every enabled resource's `.ytd`, `.ydr`, `.ydd`, `.yft` and `.ybn` and
/// counts what is over `limit`, empty or escrowed.
pub fn header_summary(ws: &Workspace, limit: u64) -> HeaderSummary {
    let files: Vec<&crate::workspace::Asset> = ws
        .resources
        .iter()
        .filter(|r| r.enabled)
        .flat_map(|r| r.assets.iter())
        .filter(|a| matches!(a.kind.as_str(), "ytd" | "ydr" | "ydd" | "yft" | "ybn"))
        .collect();
    files
        .par_iter()
        .map(|a| {
            let mut s = HeaderSummary { files: 1, ..Default::default() };
            if a.size == 0 {
                s.empty = 1;
            } else if let Some((v, p)) = page_sizes(&a.path) {
                s.over_physical = (p > limit) as usize;
                s.over_virtual = (v > limit) as usize;
            } else {
                s.escrowed = 1;
            }
            s
        })
        .reduce(HeaderSummary::default, |a, b| HeaderSummary {
            files: a.files + b.files,
            empty: a.empty + b.empty,
            escrowed: a.escrowed + b.escrowed,
            over_physical: a.over_physical + b.over_physical,
            over_virtual: a.over_virtual + b.over_virtual,
        })
}

/// Checks every enabled resource's streamed files.
pub fn check(ws: &Workspace, limits: &Limits) -> Vec<Finding> {
    let files: Vec<(usize, &crate::workspace::Asset)> = ws
        .resources
        .iter()
        .enumerate()
        .filter(|(_, r)| r.enabled)
        .flat_map(|(i, r)| r.assets.iter().map(move |a| (i, a)))
        .collect();
    let mut out: Vec<Finding> = files
        .par_iter()
        .flat_map_iter(|&(ri, a)| {
            let mut v = Vec::new();
            let finding = |severity, kind, texture, message| Finding {
                severity,
                kind,
                resource: ri,
                path: a.path.clone(),
                texture,
                message,
            };
            if !matches!(a.kind.as_str(), "ytd" | "ydr" | "ydd" | "yft" | "ybn") {
                return v;
            }
            if a.size == 0 {
                v.push(finding(
                    Severity::Warning,
                    Kind::Unreadable,
                    None,
                    format!("{} is empty (0 bytes)", a.name),
                ));
                return v;
            }
            if let Some((virt, phys)) = page_sizes(&a.path) {
                if phys > limits.physical {
                    v.push(finding(
                        Severity::Error,
                        Kind::Oversized,
                        None,
                        format!(
                            "{} uses {:.1} MiB of physical memory (budget {:.0} MiB)",
                            a.name,
                            mib(phys),
                            mib(limits.physical)
                        ),
                    ));
                }
                if virt > limits.virtual_ {
                    v.push(finding(
                        Severity::Error,
                        Kind::Oversized,
                        None,
                        format!(
                            "{} uses {:.1} MiB of virtual memory (budget {:.0} MiB)",
                            a.name,
                            mib(virt),
                            mib(limits.virtual_)
                        ),
                    ));
                }
            } else {
                v.push(finding(
                    Severity::Warning,
                    Kind::Unreadable,
                    None,
                    format!("{} is not an RSC7 resource (escrowed or corrupt)", a.name),
                ));
                return v;
            }
            let tex = limits.textures && a.kind != "ybn";
            if !(tex || limits.audit) {
                return v;
            }
            let bytes = match std::fs::read(&a.path) {
                Ok(b) => b,
                Err(e) => {
                    v.push(finding(
                        Severity::Warning,
                        Kind::Unreadable,
                        None,
                        format!("{}: {e}", a.name),
                    ));
                    return v;
                }
            };
            if limits.audit {
                match crate::audit::audit(&bytes, &a.kind) {
                    Ok(p) => {
                        v.extend(p.into_iter().map(|(s, m)| {
                            finding(s, Kind::Broken, None, format!("{}: {m}", a.name))
                        }))
                    }
                    Err(e) => v.push(finding(
                        Severity::Warning,
                        Kind::Unreadable,
                        None,
                        format!("{}: {e}", a.name),
                    )),
                }
            }
            if tex {
                match textures(&bytes, &a.kind, limits.max_side, limits.physical) {
                    Ok(t) => v.extend(t.into_iter().map(|(s, k, n, m)| finding(s, k, Some(n), m))),
                    Err(e) => v.push(finding(
                        Severity::Warning,
                        Kind::Unreadable,
                        None,
                        format!("{}: {e}", a.name),
                    )),
                }
            }
            v
        })
        .collect();
    for c in ws.conflicts() {
        let names: Vec<&str> =
            c.providers.iter().map(|(i, _)| ws.resources[*i].name.as_str()).collect();
        let w = c.winner();
        out.push(Finding {
            severity: Severity::Warning,
            kind: Kind::Duplicate,
            resource: w,
            path: c.providers.last().map(|p| p.1.clone()).unwrap_or_default(),
            texture: None,
            message: format!(
                "{} is streamed by {}; {} wins",
                c.name,
                names.join(", "),
                ws.resources[w].name
            ),
        });
    }
    out.sort_by(|a, b| {
        b.severity.cmp(&a.severity).then(a.kind.cmp(&b.kind)).then(a.path.cmp(&b.path))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_from_the_header() {
        let mut h = [0u8; 16];
        h[0..4].copy_from_slice(&RSC7_MAGIC.to_le_bytes());
        h[8..12].copy_from_slice(&(1u32 << 17).to_le_bytes());
        // Shift 6 (32 KiB base) times one 256-multiple page: 8 MiB; three of the 128s: 12 MiB.
        h[12..16].copy_from_slice(&(6u32 | (1 << 4) | (3 << 5)).to_le_bytes());
        let (v, p) = page_sizes_of(&h).unwrap();
        assert_eq!(v, 8192);
        assert_eq!(p, (32768 * 256) + 3 * (32768 * 128));
        assert!(p > DEFAULT_LIMIT);
        assert!(page_sizes_of(b"not a resource!!").is_none());
    }
}
