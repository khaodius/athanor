//! `ath xml`: files to CodeWalker XML and back, as CodeWalker's Export XML and Import XML do.
//! Textures travel as `.dds` files in a folder named after the file, beside the XML.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use athanor_formats::meta::Meta;
use athanor_formats::meta_write::Schema;
use athanor_rpf::Mapping;
use clap::{Args, Subcommand};
use rayon::prelude::*;

use crate::vfs::{self, Ctx};

#[derive(Debug, Subcommand)]
pub enum XmlCommand {
    /// Export files to XML: .ymap, .ytyp, .ymt and other meta, .ytd, .ybn, .ydr, .ydd, .yft, .ynd,
    /// PSO and RBF files. Takes loose files and archive paths.
    Export(ExportArgs),
    /// Import XML files back to binary: `foo.ymap.xml` becomes `foo.ymap`, reading textures
    /// from the `foo` folder beside it.
    Import(ImportArgs),
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    #[arg(required = true)]
    pub paths: Vec<String>,
    /// Folder to write to. Defaults to beside a loose file, or the current folder.
    #[arg(short, long, value_name = "FOLDER")]
    pub out: Option<PathBuf>,
    /// Look hash names up in the game's file and archetype names too (slower to start).
    #[arg(long)]
    pub names: bool,
}

#[derive(Debug, Args)]
pub struct ImportArgs {
    #[arg(required = true)]
    pub files: Vec<PathBuf>,
    /// Folder to write to. Defaults to beside each XML file.
    #[arg(short, long, value_name = "FOLDER")]
    pub out: Option<PathBuf>,
    /// Meta files whose structure infos to use for types CodeWalker's built-in list lacks.
    #[arg(long, value_name = "FILE", value_delimiter = ',')]
    pub schema_from: Vec<String>,
}

pub fn run(ctx: &Ctx, c: XmlCommand) -> Result<()> {
    match c {
        XmlCommand::Export(a) => export(ctx, &a),
        XmlCommand::Import(a) => import(ctx, &a),
    }
}

/// A file's bytes as a standalone file (an `RSC7` file for resources), from disk or an archive.
pub(crate) fn read_raw(ctx: &Ctx, path: &str) -> Result<(Vec<u8>, String)> {
    let p = Path::new(path);
    if p.is_file() {
        let bytes = std::fs::read(p).with_context(|| format!("reading {path}"))?;
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return Ok((bytes, name));
    }
    let split = vfs::split(ctx, path)?;
    let map =
        Mapping::open(&split.disk).with_context(|| format!("opening {}", split.disk.display()))?;
    let disk_name =
        split.disk.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let root = ctx.parse(map.bytes(), &disk_name)?;
    let (arena, e) = vfs::resolve(ctx, root, &split.inner, false)?;
    let a = arena.last().unwrap();
    let data: Cow<'_, [u8]> = ctx.read(a, &e, true)?;
    Ok((data.into_owned(), a.entry_name(&e).into_owned()))
}

fn export(ctx: &Ctx, a: &ExportArgs) -> Result<()> {
    if a.names {
        add_game_names(ctx);
    }
    let results: Vec<Result<PathBuf>> = a
        .paths
        .par_iter()
        .map(|path| {
            let (data, name) = read_raw(ctx, path)?;
            let dir = match (&a.out, Path::new(path).is_file()) {
                (Some(o), _) => o.clone(),
                (None, true) => Path::new(path).parent().unwrap_or(Path::new(".")).to_path_buf(),
                (None, false) => PathBuf::from("."),
            };
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            let tex = dir.join(Path::new(&name).file_stem().unwrap_or_default());
            let (xml, out) = athanor_xml::export(&name, &data, Some(&tex))
                .with_context(|| format!("exporting {path}"))?;
            let out = dir.join(out);
            std::fs::write(&out, xml).with_context(|| format!("writing {}", out.display()))?;
            Ok(out)
        })
        .collect();
    report(ctx, results, "exported")
}

fn import(ctx: &Ctx, a: &ImportArgs) -> Result<()> {
    let mut schema = Schema::default();
    for s in &a.schema_from {
        let (data, _) = read_raw(ctx, s)?;
        let res = athanor_formats::Resource::from_file(&data)
            .with_context(|| format!("{s} is not a meta file"))?;
        schema.absorb(&Meta::new(&res));
    }
    let schema = (!a.schema_from.is_empty()).then_some(&schema);
    let results: Vec<Result<PathBuf>> = a
        .files
        .par_iter()
        .map(|f| {
            if let Some(o) = &a.out {
                std::fs::create_dir_all(o).with_context(|| format!("creating {}", o.display()))?;
            }
            athanor_xml::import_file(f, a.out.as_deref(), schema)
                .with_context(|| format!("importing {}", f.display()))
        })
        .collect();
    report(ctx, results, "imported")
}

fn report(ctx: &Ctx, results: Vec<Result<PathBuf>>, verb: &str) -> Result<()> {
    let mut failed = 0;
    for r in results {
        match r {
            Ok(p) => {
                if !ctx.quiet {
                    println!("{}", p.display());
                }
            }
            Err(e) => {
                failed += 1;
                eprintln!("error: {e:#}");
            }
        }
    }
    if failed > 0 {
        bail!("{failed} file(s) not {verb}");
    }
    Ok(())
}

/// Adds every file name in the game's archives to the XML name lookup, so hashes of models,
/// textures and dictionaries export as names, as CodeWalker's name index does.
fn add_game_names(ctx: &Ctx) {
    let Ok(game) = ctx.game_dir() else { return };
    let Ok(archives) = vfs::game_archives(&game, true) else { return };
    let names: Vec<String> = archives
        .par_iter()
        .flat_map_iter(|p| {
            let mut v = Vec::new();
            if let Ok(map) = Mapping::open(p) {
                let disk =
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if let Ok(root) = ctx.parse(map.bytes(), &disk) {
                    let dir = root.root();
                    let mut arena = vec![root];
                    let mut path = String::new();
                    let _ = vfs::visit(
                        ctx,
                        &mut arena,
                        0,
                        dir,
                        &mut path,
                        true,
                        &mut |_, _, name, e| {
                            if e.is_dir() {
                                return;
                            }
                            let leaf = name.rsplit(['\\', '/']).next().unwrap_or(name);
                            let stem = leaf.split('.').next().unwrap_or(leaf);
                            if !stem.is_empty() {
                                v.push(stem.to_string());
                            }
                        },
                    );
                }
            }
            v
        })
        .collect();
    athanor_xml::names::add_names(names);
}
