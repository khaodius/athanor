//! `ath texture`: the textures of a `.ytd`, or those embedded in a `.ydr`, `.ydd` or `.yft`,
//! listed, exported, replaced, added, removed, resized, converted and given new mips, as
//! CodeWalker's texture dictionary editor does, written back to the file.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use athanor_formats::texture::Format;
use athanor_texture::{Quality, Tex, image};
use clap::{Args, Subcommand};

use crate::vfs::Ctx;
use crate::xml::read_raw;

#[derive(Debug, Subcommand)]
pub enum TextureCommand {
    /// List the textures: name, size, format, mips, usage and bytes.
    #[command(alias = "ls")]
    List {
        /// A loose file or an archive path.
        path: String,
    },
    /// Export textures as .dds (or .png with --png).
    Export {
        path: String,
        #[arg(short, long, default_value = ".")]
        out: PathBuf,
        /// Only these textures (names, case ignored).
        #[arg(short, long, value_delimiter = ',')]
        names: Vec<String>,
        /// PNG of the top mip instead of DDS.
        #[arg(long)]
        png: bool,
    },
    /// Replace a texture's pixels with a .dds or .png, keeping its name and usage. A PNG is
    /// encoded to the texture's own format with a full mip chain unless --format says other.
    Replace {
        #[command(flatten)]
        file: FileArgs,
        /// The texture to replace.
        name: String,
        /// A .dds or .png file.
        image: PathBuf,
        #[arg(long)]
        format: Option<String>,
        #[command(flatten)]
        enc: EncArgs,
    },
    /// Add textures to a .ytd from .dds or .png files, named after the files. A texture of the
    /// same name is replaced.
    Add {
        #[command(flatten)]
        file: FileArgs,
        #[arg(required = true)]
        images: Vec<PathBuf>,
        /// Format for PNGs: DXT1, DXT5, BC7, ... Defaults to DXT5 with soft alpha, DXT1 without.
        #[arg(long)]
        format: Option<String>,
        #[command(flatten)]
        enc: EncArgs,
    },
    /// Remove textures from a .ytd.
    #[command(alias = "rm")]
    Remove {
        #[command(flatten)]
        file: FileArgs,
        #[arg(required = true)]
        names: Vec<String>,
    },
    /// Resize textures and make their mips again. Give a size, a scale or a largest side.
    Resize {
        #[command(flatten)]
        file: FileArgs,
        #[command(flatten)]
        sel: Select,
        /// New size, WxH.
        #[arg(long, value_name = "WxH", conflicts_with_all = ["scale", "max"])]
        size: Option<String>,
        /// Scale, such as 0.5.
        #[arg(long, conflicts_with = "max")]
        scale: Option<f32>,
        /// Shrink so neither side is larger than this; smaller textures are left alone.
        #[arg(long)]
        max: Option<u32>,
        #[command(flatten)]
        enc: EncArgs,
    },
    /// Convert textures to another format: DXT1, DXT3, DXT5, ATI1, ATI2, BC7, A8R8G8B8, ...
    /// `auto` picks DXT1 or DXT5 by alpha.
    Format {
        #[command(flatten)]
        file: FileArgs,
        #[command(flatten)]
        sel: Select,
        to: String,
        #[command(flatten)]
        enc: EncArgs,
    },
    /// Make each texture's mip chain again from its top level, in its own format.
    Mips {
        #[command(flatten)]
        file: FileArgs,
        #[command(flatten)]
        sel: Select,
        /// Only textures with a single level.
        #[arg(long)]
        missing: bool,
        #[command(flatten)]
        enc: EncArgs,
    },
    /// Drop the largest mips, halving the size each time with no re-encoding.
    DropMips {
        #[command(flatten)]
        file: FileArgs,
        #[command(flatten)]
        sel: Select,
        /// How many levels to drop.
        #[arg(short = 'n', long, default_value_t = 1)]
        levels: u32,
        /// Only textures with a side larger than this.
        #[arg(long)]
        above: Option<u32>,
    },
}

#[derive(Debug, Args)]
pub struct FileArgs {
    /// A loose .ytd, .ydr, .ydd or .yft.
    pub file: PathBuf,
    /// Write here instead of over the file.
    #[arg(short, long)]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct Select {
    /// Only these textures (names, case ignored). All when none.
    #[arg(short, long, value_delimiter = ',')]
    pub names: Vec<String>,
}

#[derive(Debug, Args)]
pub struct EncArgs {
    /// Encoder effort: fast, normal or best.
    #[arg(long, default_value = "normal")]
    pub quality: String,
    /// Keep a single level instead of making mips.
    #[arg(long)]
    pub no_mips: bool,
}

impl EncArgs {
    fn quality(&self) -> Result<Quality> {
        Ok(match self.quality.to_ascii_lowercase().as_str() {
            "fast" => Quality::Fast,
            "normal" => Quality::Normal,
            "best" | "slow" => Quality::Best,
            q => bail!("unknown quality {q}: fast, normal or best"),
        })
    }
}

impl Select {
    fn has(&self, t: &Tex) -> bool {
        self.names.is_empty() || self.names.iter().any(|n| n.eq_ignore_ascii_case(&t.name))
    }
}

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

fn format_arg(s: &str) -> Result<Format> {
    athanor_texture::format_by_name(s).with_context(|| format!("unknown format {s}"))
}

pub fn run(ctx: &Ctx, c: TextureCommand) -> Result<()> {
    match c {
        TextureCommand::List { path } => list(ctx, &path),
        TextureCommand::Export { path, out, names, png } => export(ctx, &path, &out, &names, png),
        TextureCommand::Replace { file, name, image: img, format, enc } => {
            let q = enc.quality()?;
            let f = format.as_deref().map(format_arg).transpose()?;
            let bytes =
                std::fs::read(&img).with_context(|| format!("reading {}", img.display()))?;
            let mut found = false;
            let mut err = None;
            edit(ctx, &file, |_, t| {
                if !t.name.eq_ignore_ascii_case(&name) || err.is_some() {
                    return;
                }
                found = true;
                let r = (|| -> Result<Tex> {
                    let want = if bytes.starts_with(b"DDS ") { f } else { f.or(Some(t.format)) };
                    let mut new = image::import(&t.name, &bytes, want, q)?;
                    if enc.no_mips {
                        new.levels = 1;
                        new.data.truncate(new.data_len());
                    }
                    Ok(new)
                })();
                match r {
                    Ok(new) => t.replace_with(new),
                    Err(e) => err = Some(e),
                }
            })?;
            if let Some(e) = err {
                return Err(e);
            }
            if !found {
                bail!("no texture named {name}");
            }
            Ok(())
        }
        TextureCommand::Add { file, images, format, enc } => {
            if ext_of(&file.file) != "ytd" {
                bail!(
                    "textures can be added only to a .ytd; embedded dictionaries keep their list"
                );
            }
            let q = enc.quality()?;
            let f = format.as_deref().map(format_arg).transpose()?;
            let (data, _) = read_raw(ctx, &file.file.to_string_lossy())?;
            let mut list: Vec<Tex> =
                athanor_texture::read_textures(&data, "ytd")?.into_iter().map(|(_, t)| t).collect();
            for p in &images {
                let name = p.file_stem().and_then(|s| s.to_str()).unwrap_or("texture").to_string();
                let bytes = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
                let mut t = image::import(&name, &bytes, f, q)?;
                if enc.no_mips {
                    t.levels = 1;
                    t.data.truncate(t.data_len());
                }
                match list.iter_mut().find(|x| x.name.eq_ignore_ascii_case(&name)) {
                    Some(old) => old.replace_with(t),
                    None => list.push(t),
                }
            }
            write_out(ctx, &file, &athanor_texture::ytd::write(&list)?)
        }
        TextureCommand::Remove { file, names } => {
            if ext_of(&file.file) != "ytd" {
                bail!("textures can be removed only from a .ytd");
            }
            let (data, _) = read_raw(ctx, &file.file.to_string_lossy())?;
            let mut list: Vec<Tex> =
                athanor_texture::read_textures(&data, "ytd")?.into_iter().map(|(_, t)| t).collect();
            let before = list.len();
            list.retain(|t| !names.iter().any(|n| n.eq_ignore_ascii_case(&t.name)));
            if list.len() == before {
                bail!("none of those textures are in {}", file.file.display());
            }
            write_out(ctx, &file, &athanor_texture::ytd::write(&list)?)
        }
        TextureCommand::Resize { file, sel, size, scale, max, enc } => {
            let q = enc.quality()?;
            let size = size
                .map(|s| -> Result<(u32, u32)> {
                    let (w, h) = s.split_once(['x', 'X']).context("size is WxH")?;
                    Ok((w.trim().parse()?, h.trim().parse()?))
                })
                .transpose()?;
            if size.is_none() && scale.is_none() && max.is_none() {
                bail!("give --size, --scale or --max");
            }
            try_edit(ctx, &file, |_, t| {
                if !sel.has(t) {
                    return Ok(());
                }
                let (w, h) = match (size, scale, max) {
                    (Some(s), _, _) => s,
                    (_, Some(k), _) => (
                        ((t.width as f32 * k).round() as u32).max(1),
                        ((t.height as f32 * k).round() as u32).max(1),
                    ),
                    (_, _, Some(m)) => {
                        let big = t.width.max(t.height);
                        if big <= m {
                            return Ok(());
                        }
                        let k = m as f32 / big as f32;
                        (
                            ((t.width as f32 * k).round() as u32).max(1),
                            ((t.height as f32 * k).round() as u32).max(1),
                        )
                    }
                    _ => return Ok(()),
                };
                t.resize_q(w, h, q)?;
                if enc.no_mips {
                    t.levels = 1;
                    t.data.truncate(t.data_len());
                }
                Ok(())
            })
        }
        TextureCommand::Format { file, sel, to, enc } => {
            let q = enc.quality()?;
            let auto = to.eq_ignore_ascii_case("auto");
            let f = if auto { None } else { Some(format_arg(&to)?) };
            try_edit(ctx, &file, |_, t| {
                if sel.has(t) {
                    let f = f.unwrap_or_else(|| athanor_texture::best_compressed(t));
                    t.convert_q(f, q)?;
                }
                Ok(())
            })
        }
        TextureCommand::Mips { file, sel, missing, enc } => {
            let q = enc.quality()?;
            try_edit(ctx, &file, |_, t| {
                if sel.has(t) && (!missing || t.levels <= 1) {
                    t.generate_mips_q(q)?;
                }
                Ok(())
            })
        }
        TextureCommand::DropMips { file, sel, levels, above } => try_edit(ctx, &file, |_, t| {
            if sel.has(t) && above.is_none_or(|a| t.width.max(t.height) > a) {
                t.drop_top_mips(levels);
            }
            Ok(())
        }),
    }
}

fn list(ctx: &Ctx, path: &str) -> Result<()> {
    let (data, name) = read_raw(ctx, path)?;
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let list = athanor_texture::read_textures(&data, &ext)?;
    println!(
        "{:<32} {:>11} {:<9} {:>4} {:<18} {:>10}",
        "name", "size", "format", "mips", "usage", "bytes"
    );
    let mut total = 0usize;
    for (owner, t) in &list {
        let name = match owner {
            Some(o) => format!("{o}/{}", t.name),
            None => t.name.clone(),
        };
        let usage = athanor_xml::ytd::usage_name(t.usage & 0x1F);
        println!(
            "{name:<32} {:>11} {:<9} {:>4} {usage:<18} {:>10}",
            format!("{}x{}", t.width, t.height),
            t.format.name(),
            t.levels,
            t.data.len()
        );
        total += t.data.len();
    }
    if !ctx.quiet {
        eprintln!("{} textures, {:.2} MiB of pixels", list.len(), total as f64 / 1048576.0);
    }
    Ok(())
}

fn export(ctx: &Ctx, path: &str, out: &Path, names: &[String], png: bool) -> Result<()> {
    let (data, name) = read_raw(ctx, path)?;
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    let mut n = 0;
    for (_, t) in athanor_texture::read_textures(&data, &ext)? {
        if !names.is_empty() && !names.iter().any(|x| x.eq_ignore_ascii_case(&t.name)) {
            continue;
        }
        if t.data.is_empty() {
            continue;
        }
        let (file, bytes) = if png {
            (out.join(format!("{}.png", t.name)), image::to_png(&t, 0)?)
        } else {
            (out.join(format!("{}.dds", t.name)), image::to_dds(&t))
        };
        std::fs::write(&file, bytes).with_context(|| format!("writing {}", file.display()))?;
        n += 1;
    }
    if !ctx.quiet {
        eprintln!("{n} textures written to {}", out.display());
    }
    Ok(())
}

fn edit(ctx: &Ctx, file: &FileArgs, f: impl FnMut(Option<&str>, &mut Tex)) -> Result<()> {
    let (data, _) = read_raw(ctx, &file.file.to_string_lossy())?;
    let out = athanor_texture::rewrite_textures(&data, &ext_of(&file.file), f)?;
    write_out(ctx, file, &out)
}

fn try_edit(
    ctx: &Ctx,
    file: &FileArgs,
    mut f: impl FnMut(Option<&str>, &mut Tex) -> Result<()>,
) -> Result<()> {
    let mut err = None;
    edit(ctx, file, |o, t| {
        if err.is_none()
            && let Err(e) = f(o, t)
        {
            err = Some(e.context(t.name.clone()));
        }
    })?;
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn write_out(ctx: &Ctx, file: &FileArgs, data: &[u8]) -> Result<()> {
    let out = file.out.as_ref().unwrap_or(&file.file);
    let before = std::fs::metadata(&file.file).map(|m| m.len()).unwrap_or(0);
    std::fs::write(out, data).with_context(|| format!("writing {}", out.display()))?;
    if !ctx.quiet
        && let Ok(res) = athanor_formats::Resource::from_file(data)
    {
        eprintln!(
            "{}: {} bytes on disk (was {before}), {:.2} MiB of graphics memory",
            out.display(),
            data.len(),
            res.graphics_flags.size() as f64 / 1048576.0
        );
    }
    Ok(())
}
