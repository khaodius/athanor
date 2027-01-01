//! `ath props`: the placeable archetypes, searched as the prop browser searches them, and their
//! pictures as .png files.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use athanor_catalog::{Catalog, Entry, Scope, thumb::Thumbnailer};
use athanor_world::Assets;
use clap::{Args, Subcommand, ValueEnum};
use rayon::prelude::*;

use crate::json;
use crate::vfs::Ctx;

#[derive(Debug, Subcommand)]
pub enum PropsCommand {
    /// Search the archetypes by name, best matches first. Words match in any order and may
    /// leave letters out; a hash finds its archetype.
    Find {
        /// What to look for; everything when left out.
        query: Vec<String>,
        #[command(flatten)]
        pick: Pick,
        #[arg(long)]
        json: bool,
    },
    /// Draw pictures of the archetypes a search finds, one .png each.
    Picture {
        #[arg(required = true)]
        query: Vec<String>,
        /// Folder to write to.
        #[arg(short, long, default_value = ".")]
        out: PathBuf,
        /// Pixels a side.
        #[arg(short, long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(16..=2048))]
        size: u32,
        #[command(flatten)]
        pick: Pick,
    },
}

#[derive(Debug, Args)]
pub struct Pick {
    /// Which archetypes to look through.
    #[arg(long, value_enum, default_value_t = In::All)]
    scope: In,
    /// The most to take; 0 for all.
    #[arg(short = 'n', long, default_value_t = 50)]
    limit: usize,
    /// A folder whose .ytyp and model files are loaded over the game's.
    #[arg(short, long)]
    project: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum In {
    All,
    Props,
    /// The project folder's own.
    Project,
}

fn open(ctx: &Ctx, project: Option<&Path>) -> Result<Assets> {
    let fs = Arc::new(athanor_game::GameFs::open(&ctx.game_dir()?, ctx.keys()?.clone(), false)?);
    let mut world = athanor_game::WorldIndex::build(&fs);
    if let Some(root) = project {
        let mut files = Vec::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(d) = dirs.pop() {
            let list = std::fs::read_dir(&d).with_context(|| format!("reading {}", d.display()))?;
            for e in list.flatten() {
                let p = e.path();
                if e.file_type()?.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| {
                    ["ytyp", "ydr", "ydd", "yft", "ytd"].iter().any(|k| x.eq_ignore_ascii_case(k))
                }) {
                    files.push(p);
                }
            }
        }
        files.sort_unstable();
        let ytyps: Vec<_> = fs
            .set_loose(files)
            .into_iter()
            .filter(|&f| fs.kind(f) == athanor_game::FileKind::Ytyp)
            .collect();
        world = world.with_ytyps(&fs, &ytyps);
    }
    Ok(Assets::new(fs, Arc::new(world)))
}

fn search(assets: &Assets, query: &[String], pick: &Pick) -> (Vec<Entry>, usize) {
    let scope = match pick.scope {
        In::All => Scope::All,
        In::Props => Scope::Props,
        In::Project => Scope::Custom,
    };
    let c = Catalog::build(assets, &Default::default());
    let hits = c.search(&query.join(" "), scope);
    let n = if pick.limit == 0 { hits.len() } else { pick.limit };
    (hits.iter().take(n).map(|h| c.entries[h.index as usize].clone()).collect(), hits.len())
}

pub fn run(ctx: &Ctx, c: PropsCommand) -> Result<()> {
    match c {
        PropsCommand::Find { query, pick, json } => {
            let assets = open(ctx, pick.project.as_deref())?;
            let (found, all) = search(&assets, &query, &pick);
            let mut o = io::BufWriter::new(io::stdout().lock());
            for e in &found {
                let [x, y, z] = e.size;
                if json {
                    o.write_all(b"{\"name\":")?;
                    json::string(&mut o, &e.name)?;
                    writeln!(
                        o,
                        ",\"hash\":{},\"size\":[{x:.3},{y:.3},{z:.3}],\"project\":{}}}",
                        e.hash, e.custom
                    )?;
                } else {
                    writeln!(o, "{:<48} {:#010x}  {x:.1} x {y:.1} x {z:.1} m", e.name, e.hash)?;
                }
            }
            o.flush()?;
            if !ctx.quiet {
                eprintln!("{} of {all} matches", found.len());
            }
            Ok(())
        }
        PropsCommand::Picture { query, out, size, pick } => {
            let assets = open(ctx, pick.project.as_deref())?;
            let (found, _) = search(&assets, &query, &pick);
            if found.is_empty() {
                bail!("nothing matches {}", query.join(" "));
            }
            std::fs::create_dir_all(&out).with_context(|| format!("making {}", out.display()))?;
            let draw = Thumbnailer::new(&assets);
            let drawn = AtomicUsize::new(0);
            found.par_iter().try_for_each(|e| -> Result<()> {
                let Some(t) = draw.draw(e.hash, size) else {
                    eprintln!("{}: no model to draw", e.name);
                    return Ok(());
                };
                let file = out.join(format!("{}.png", e.name));
                std::fs::write(&file, athanor_texture::image::png_bytes(t.size, t.size, &t.rgba)?)
                    .with_context(|| format!("writing {}", file.display()))?;
                drawn.fetch_add(1, Ordering::Relaxed);
                Ok(())
            })?;
            if !ctx.quiet {
                eprintln!("{} pictures in {}", drawn.into_inner(), out.display());
            }
            Ok(())
        }
    }
}
