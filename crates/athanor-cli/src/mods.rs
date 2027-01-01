//! `ath oiv`, `ath asi`, `ath gxt2` and `ath awc`: OpenIV's package installer and ASI
//! manager, game text tables and audio banks from the command line.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use athanor_formats::awc::{Awc, chunk};
use athanor_formats::gxt2::{Gxt2, parse_label};
use athanor_mods::zip::Zip;
use athanor_mods::{Destination, Installer, Package, asi, journal};
use clap::Subcommand;

use crate::vfs::Ctx;
use crate::xml::read_raw;

#[derive(Debug, Subcommand)]
pub enum OivCommand {
    /// Show a package: its name, author, description and every step it takes.
    Info { package: PathBuf },
    /// Install a package. Into the mods folder unless --game-folder.
    Install {
        package: PathBuf,
        /// Write into the game folder itself instead of the mods folder.
        #[arg(long)]
        game_folder: bool,
        /// Only list the steps.
        #[arg(long)]
        dry_run: bool,
    },
    /// List the installs that can be undone, newest first.
    #[command(alias = "ls")]
    List,
    /// Undo an install (its number from `ath oiv list`, or its name). Installs made after it
    /// over the same files are undone too.
    Undo { install: String },
    /// Keep an install's changes but drop its undo journal and the files it kept.
    Forget { install: String },
}

#[derive(Debug, Subcommand)]
pub enum AsiCommand {
    /// The ASI loader, Script Hook V, OpenIV.asi, every plugin and what will keep mods from
    /// loading.
    #[command(alias = "ls")]
    List,
    Enable {
        name: String,
    },
    Disable {
        name: String,
    },
    /// Copy an .asi plugin or a loader .dll into the game folder.
    Add {
        file: PathBuf,
    },
    /// Delete a plugin, enabled or disabled.
    Rm {
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum Gxt2Command {
    /// Every string as `0xHASH = text`, as CodeWalker writes it.
    Dump {
        /// A loose file or an archive path.
        path: String,
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// The text of labels (names or 0xHASH).
    Get {
        path: String,
        #[arg(required = true)]
        labels: Vec<String>,
    },
    /// Build a .gxt2 from the text form (`label = text` or `0xHASH = text` lines).
    Build { text: PathBuf, out: PathBuf },
    /// Set (or with an empty text, remove) labels in a loose .gxt2: `LABEL=text`.
    Set {
        file: PathBuf,
        #[arg(required = true)]
        pairs: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AwcCommand {
    /// The streams of an audio bank: id, codec, rate, length, markers.
    Info { path: String },
    /// Export streams as .wav (and MIDI streams as .mid).
    Export {
        path: String,
        #[arg(short, long, default_value = ".")]
        out: PathBuf,
        /// Only streams with these ids (hex, 0x optional).
        #[arg(short, long, value_delimiter = ',')]
        ids: Vec<String>,
    },
}

fn human(n: u64) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MiB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1} KiB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

fn read_package(p: &Path) -> Result<(Vec<u8>, String)> {
    let bytes = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
    Ok((bytes, p.display().to_string()))
}

fn pick(game: &Path, which: &str) -> Result<journal::Installed> {
    let all = journal::list(game);
    if all.is_empty() {
        bail!("nothing has been installed with Athanor in {}", game.display());
    }
    if let Ok(n) = which.parse::<usize>()
        && (1..=all.len()).contains(&n)
    {
        return Ok(all[n - 1].clone());
    }
    let w = which.to_ascii_lowercase();
    let hits: Vec<_> =
        all.iter().filter(|i| i.record.name.to_ascii_lowercase().contains(&w)).collect();
    match hits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!("no install matches \"{which}\"; see ath oiv list"),
        _ => {
            bail!("\"{which}\" matches {} installs; give its number from ath oiv list", hits.len())
        }
    }
}

pub fn run_oiv(ctx: &Ctx, c: OivCommand) -> Result<()> {
    let game = ctx.game_dir()?;
    let out = &mut std::io::stdout().lock();
    match c {
        OivCommand::Info { package } => {
            let (bytes, _) = read_package(&package)?;
            let zip = Zip::parse(&bytes)?;
            let pkg = Package::from_zip(&zip).map_err(|e| anyhow!(e))?;
            let m = &pkg.metadata;
            writeln!(out, "{}", pkg.title())?;
            if !m.author.is_empty() {
                writeln!(
                    out,
                    "by {}{}",
                    m.author,
                    if m.web.is_empty() { String::new() } else { format!(" ({})", m.web) }
                )?;
            }
            writeln!(out, "format {}, for {}", pkg.format_version, pkg.target)?;
            if !m.description.is_empty() {
                writeln!(out, "\n{}\n", m.description.trim())?;
            }
            let plan = Installer::new(&game, None, Destination::Mods, &pkg, &zip)
                .plan()
                .map_err(|e| anyhow!(e))?;
            for s in &plan.steps {
                writeln!(
                    out,
                    "  {:<14} {}{}",
                    s.what,
                    s.path,
                    if s.detail.is_empty() { String::new() } else { format!("  ({})", s.detail) }
                )?;
            }
        }
        OivCommand::Install { package, game_folder, dry_run } => {
            let (bytes, source) = read_package(&package)?;
            let zip = Zip::parse(&bytes)?;
            let pkg = Package::from_zip(&zip).map_err(|e| anyhow!(e))?;
            let dest = if game_folder { Destination::Game } else { Destination::Mods };
            if dry_run {
                let plan =
                    Installer::new(&game, None, dest, &pkg, &zip).plan().map_err(|e| anyhow!(e))?;
                for s in &plan.steps {
                    writeln!(out, "{:<14} {}", s.what, s.path)?;
                }
                return Ok(());
            }
            let keys = ctx.keys().ok();
            let quiet = ctx.quiet;
            let say = move |s: &str| {
                if !quiet {
                    eprintln!("{s}");
                }
            };
            let r = Installer::new(&game, keys, dest, &pkg, &zip)
                .on_progress(&say)
                .install(&source)
                .map_err(|e| anyhow!(e))?;
            writeln!(
                out,
                "Installed {} into the {} folder: {} steps.",
                pkg.title(),
                dest.label(),
                r.steps.len()
            )?;
            for n in &r.notes {
                writeln!(out, "note: {n}")?;
            }
            if dest == Destination::Mods {
                let s = asi::scan(&game);
                for p in s.problems() {
                    writeln!(out, "warning: {p}")?;
                }
            }
        }
        OivCommand::List => {
            let all = journal::list(&game);
            if all.is_empty() && !ctx.quiet {
                eprintln!("Nothing installed with Athanor.");
            }
            for (i, inst) in all.iter().enumerate() {
                writeln!(
                    out,
                    "{:>3}  {}  into {}, {} files  ({})",
                    i + 1,
                    inst.record.name,
                    inst.record.destination,
                    inst.record.files.len(),
                    inst.dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                )?;
            }
        }
        OivCommand::Undo { install } => {
            let i = pick(&game, &install)?;
            let done = journal::undo(&game, &i.dir).map_err(|e| anyhow!(e))?;
            for n in done {
                writeln!(out, "Undid {n}")?;
            }
        }
        OivCommand::Forget { install } => {
            let i = pick(&game, &install)?;
            journal::forget(&i.dir)?;
            writeln!(out, "{} stays installed; its undo journal is gone.", i.record.name)?;
        }
    }
    Ok(out.flush()?)
}

pub fn run_asi(ctx: &Ctx, c: AsiCommand) -> Result<()> {
    let game = ctx.game_dir()?;
    let out = &mut std::io::stdout().lock();
    match c {
        AsiCommand::List => {
            let s = asi::scan(&game);
            match &s.loader {
                Some((f, d)) => writeln!(out, "loader       {f}: {d}")?,
                None => writeln!(out, "loader       none")?,
            }
            writeln!(
                out,
                "script hook  {}",
                if s.script_hook.is_some() { "ScriptHookV.dll" } else { "none" }
            )?;
            writeln!(
                out,
                "mods folder  {} files, {}",
                s.mods_files,
                if s.mod_loader { "loaded by OpenIV.asi" } else { "not loaded (no OpenIV.asi)" }
            )?;
            for p in &s.plugins {
                writeln!(
                    out,
                    "{}  {:<32} {:>10}",
                    if p.enabled { "on " } else { "off" },
                    p.name,
                    human(p.size)
                )?;
            }
            for p in s.problems() {
                writeln!(out, "warning: {p}")?;
            }
        }
        AsiCommand::Enable { name } => {
            asi::set_enabled(&game, &name, true).map_err(|e| anyhow!(e))?
        }
        AsiCommand::Disable { name } => {
            asi::set_enabled(&game, &name, false).map_err(|e| anyhow!(e))?
        }
        AsiCommand::Add { file } => {
            let n = asi::add(&game, &file).map_err(|e| anyhow!(e))?;
            writeln!(out, "Added {n}")?;
        }
        AsiCommand::Rm { name } => asi::remove(&game, &name).map_err(|e| anyhow!(e))?,
    }
    Ok(out.flush()?)
}

pub fn run_gxt2(ctx: &Ctx, c: Gxt2Command) -> Result<()> {
    let out = &mut std::io::stdout().lock();
    match c {
        Gxt2Command::Dump { path, out: file } => {
            let (bytes, _) = read_raw(ctx, &path)?;
            let t = Gxt2::parse(&bytes)?;
            match file {
                Some(f) => std::fs::write(&f, t.to_text())
                    .with_context(|| format!("writing {}", f.display()))?,
                None => out.write_all(t.to_text().as_bytes())?,
            }
        }
        Gxt2Command::Get { path, labels } => {
            let (bytes, _) = read_raw(ctx, &path)?;
            let t = Gxt2::parse(&bytes)?;
            for l in labels {
                let h = parse_label(&l).ok_or_else(|| anyhow!("empty label"))?;
                match t.get(h) {
                    Some(s) => writeln!(out, "{l} = {s}")?,
                    None => writeln!(out, "{l} (0x{h:08X}) is not in the table")?,
                }
            }
        }
        Gxt2Command::Build { text, out: file } => {
            let s = std::fs::read_to_string(&text)
                .with_context(|| format!("reading {}", text.display()))?;
            let t = Gxt2::from_text(&s).map_err(|e| anyhow!("{}: {e}", text.display()))?;
            std::fs::write(&file, t.write())?;
            writeln!(out, "{} strings into {}", t.entries.len(), file.display())?;
        }
        Gxt2Command::Set { file, pairs } => {
            let bytes =
                std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            let mut t = Gxt2::parse(&bytes)?.into_owned();
            for p in pairs {
                let (k, v) =
                    p.split_once('=').ok_or_else(|| anyhow!("{p}: expected LABEL=text"))?;
                let h = parse_label(k).ok_or_else(|| anyhow!("{p}: empty label"))?;
                if v.is_empty() {
                    t.remove(h);
                } else {
                    t.set(h, v.replace("\\n", "\n"));
                }
            }
            std::fs::write(&file, t.write())?;
        }
    }
    Ok(out.flush()?)
}

pub fn run_awc(ctx: &Ctx, c: AwcCommand) -> Result<()> {
    let out = &mut std::io::stdout().lock();
    let open = |path: &str| -> Result<(Vec<u8>, String)> { read_raw(ctx, path) };
    let key = || ctx.keys().ok().and_then(|k| k.awc);
    match c {
        AwcCommand::Info { path } => {
            let (bytes, name) = open(&path)?;
            let k = key();
            let a = Awc::parse(&bytes, k.as_ref())?;
            writeln!(
                out,
                "{name}: {} streams{}{}",
                a.streams.len(),
                if a.is_multichannel() { ", multichannel" } else { "" },
                if a.whole_file_encrypted { ", encrypted" } else { "" }
            )?;
            for s in &a.streams {
                let kinds: Vec<&str> = s.chunks.iter().map(|c| chunk::name(c.kind)).collect();
                let what = if s.midi.is_some() {
                    "MIDI".to_owned()
                } else if s.is_source {
                    "multichannel source".to_owned()
                } else {
                    format!("{} {} Hz, {:.2} s", s.codec.label(), s.sample_rate, s.seconds())
                };
                writeln!(
                    out,
                    "  0x{:08X}  {what}{}  [{}]",
                    s.id,
                    if s.markers > 0 { format!(", {} markers", s.markers) } else { String::new() },
                    kinds.join(", ")
                )?;
            }
        }
        AwcCommand::Export { path, out: dir, ids } => {
            let (bytes, name) = open(&path)?;
            let k = key();
            let a = Awc::parse(&bytes, k.as_ref())?;
            let want: Vec<u32> = ids
                .iter()
                .map(|s| {
                    u32::from_str_radix(
                        s.trim().trim_start_matches("0x").trim_start_matches("0X"),
                        16,
                    )
                })
                .collect::<Result<_, _>>()
                .context("stream ids are hex numbers")?;
            std::fs::create_dir_all(&dir)?;
            let stem = Path::new(&name)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut n = 0;
            for (i, s) in a.streams.iter().enumerate() {
                if !want.is_empty() && !want.contains(&s.id) {
                    continue;
                }
                let (data, ext) = if let Some(m) = a.midi(i) {
                    (m.to_vec(), "mid")
                } else if s.has_audio() {
                    (a.wav(i)?, "wav")
                } else {
                    continue;
                };
                let f = dir.join(format!("{stem}_{:08x}.{ext}", s.id));
                std::fs::write(&f, data).with_context(|| format!("writing {}", f.display()))?;
                n += 1;
            }
            writeln!(out, "{n} files into {}", dir.display())?;
        }
    }
    Ok(out.flush()?)
}
