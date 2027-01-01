//! The `ath` command line, shared with the `athanor` app so both take the same commands.

mod actors;
mod edit;
mod fivem;
mod formats;
pub mod game;
pub mod glob;
mod graphics;
mod interior;
mod json;
mod lod;
mod mods;
mod navscenario;
mod props;
mod texture;
mod timecycle;
mod update;
pub mod vfs;
mod xml;

use std::ffi::OsString;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use athanor_rpf::{Archive, Entry, EntryKind, Mapping};
use clap::{Args, Parser, Subcommand, ValueEnum};
use rayon::prelude::*;

use crate::game::KeyOptions;
use crate::glob::Glob;
use crate::vfs::Ctx;

#[derive(Debug, Parser)]
#[command(
    name = "ath",
    version,
    about = "GTA V (legacy) archives, keys and hashes from the command line",
    long_about = "Paths run from the file system into archives and archives inside archives, \
                  with \\ or /: `update\\update.rpf\\x64\\dlcpacks\\mpheist\\dlc.rpf\\x64`. A \
                  relative path is tried as given, then under the game folder."
)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Args, Clone, Default)]
pub struct Global {
    /// The GTA V folder. Defaults to ATHANOR_GAME_DIR, then the folder the installer recorded.
    #[arg(long, global = true, value_name = "FOLDER")]
    pub game: Option<PathBuf>,
    /// Read keys from this executable instead of the game folder's GTA5.exe.
    #[arg(long, global = true, value_name = "FILE")]
    pub exe: Option<PathBuf>,
    /// A magic.dat to use instead of the built-in one.
    #[arg(long, global = true, value_name = "FILE")]
    pub magic: Option<PathBuf>,
    /// Neither read nor write the local key cache.
    #[arg(long, global = true)]
    pub no_cache: bool,
    /// Worker threads (default: one per core).
    #[arg(short = 'j', long, global = true, value_name = "N")]
    pub threads: Option<usize>,
    /// Print only results and errors.
    #[arg(short, long, global = true)]
    pub quiet: bool,
}

/// The windows CodeWalker opens, by the same names its own command line takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Mode {
    World,
    Menu,
    Explorer,
    Project,
    Vehicles,
    Peds,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::World => "World",
            Self::Menu => "Menu",
            Self::Explorer => "Explorer",
            Self::Project => "Project",
            Self::Vehicles => "Vehicles",
            Self::Peds => "Peds",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Open the world viewer (the default with no command).
    World,
    /// Open the menu of tools.
    Menu,
    /// Open the archive explorer, optionally at a path.
    Explorer { path: Option<String> },
    /// Open the project window, optionally with a project file.
    Project { file: Option<PathBuf> },
    /// Open the vehicle viewer.
    Vehicles,
    /// Open the ped viewer.
    Peds,

    /// The world view's renderer, ray tracing, DLSS and frame generation: shown, and set.
    Graphics(graphics::GraphicsArgs),

    /// Look for a new version of Athanor and install it.
    Update(update::UpdateArgs),

    /// List what is inside an archive or a folder in one.
    #[command(alias = "list")]
    Ls(LsArgs),
    /// Show an archive's header and counts.
    Info { path: String },
    /// Extract files from an archive.
    #[command(alias = "x")]
    Extract(ExtractArgs),
    /// Write one file's contents to standard output.
    Cat {
        path: String,
        /// Decoded contents: a resource's inflated pages instead of an RSC7 file.
        #[arg(long)]
        decoded: bool,
    },
    /// Search every archive in the game folder by name or path.
    Find(FindArgs),
    /// Extract and check the keys from GTA5.exe, and cache them.
    Keys {
        /// Ignore the cache and scan the executable again.
        #[arg(long)]
        rescan: bool,
    },
    /// Summarize a resource file: textures, models and LODs, collisions, map entities or
    /// archetypes. Takes an archive path or a loose file.
    Inspect { path: String },
    /// Export the textures of a .ytd, .ydr, .ydd or .yft as .dds files.
    Textures {
        path: String,
        /// Folder to write to.
        #[arg(short, long, default_value = ".")]
        output: PathBuf,
    },
    /// Open every archive, index every file, and read every archetype and map header.
    Index,
    /// List the static collision files the world viewer has at a place, with a FiveM resource or
    /// map folder over the game when given.
    #[command(allow_negative_numbers = true)]
    Collision {
        x: f32,
        y: f32,
        /// Metres around the place.
        #[arg(short, long, default_value_t = 0.)]
        radius: f32,
        /// A folder whose map files are loaded over the game's.
        #[arg(short, long)]
        project: Option<PathBuf>,
    },
    /// Make an empty archive.
    New {
        file: PathBuf,
        /// Encrypt the table with AES (the default is OPEN, unencrypted).
        #[arg(long)]
        aes: bool,
    },
    /// Make an archive from a folder's files and subfolders.
    Pack {
        folder: PathBuf,
        file: PathBuf,
        #[arg(long)]
        aes: bool,
    },
    /// Add files or folders to a folder in an archive, replacing files of the same name.
    Add {
        /// The archive, or a folder in it (made if missing).
        target: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Delete files or folders from archives.
    #[command(alias = "del")]
    Rm {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Rename a file or folder in an archive.
    #[command(alias = "mv")]
    Rename { path: String, new_name: String },
    /// Make a folder in an archive, and any missing parents.
    Mkdir { path: String },
    /// Rewrite an archive packed, with no gaps between files.
    Defrag { file: PathBuf },
    /// Jenkins (joaat) hashes, as the game names things.
    Hash {
        #[arg(required = true)]
        text: Vec<String>,
        /// Hash as typed; the game lowercases names first.
        #[arg(long)]
        keep_case: bool,
    },
    /// FiveM resources: workspaces, manifests, streaming budgets, conflicts and map mods.
    #[command(subcommand)]
    Fivem(fivem::FivemCommand),
    /// Timecycle modifiers and weather keyframes: list, show, export, check, edit, and pack
    /// modifier files as a FiveM resource.
    #[command(subcommand, alias = "tc")]
    Timecycle(timecycle::TimecycleCommand),
    /// Interiors (MLO archetypes) in a .ytyp: rooms, portals and entity sets listed and
    /// checked, room bounds fitted, entities in no room put into the room they stand in.
    #[command(subcommand, alias = "mlo")]
    Interior(interior::InteriorCommand),
    /// LOD and SLOD map files, proxy meshes and occluders for custom maps; LOD link checks.
    #[command(subcommand)]
    Lod(lod::LodCommand),
    /// CodeWalker XML: export files to XML and import XML back, textures as .dds beside it.
    #[command(subcommand)]
    Xml(xml::XmlCommand),
    /// Edit the textures of a .ytd, or those embedded in a .ydr, .ydd or .yft: list, export,
    /// replace, add, remove, resize, convert format, make mips, drop mips.
    #[command(subcommand, alias = "tex")]
    Texture(texture::TextureCommand),
    /// Nav mesh cells (.ynv): shown, checked, converted to and from CodeWalker's XML, rebuilt,
    /// and the cell at a world position.
    #[command(subcommand, alias = "ynv")]
    Navmesh(navscenario::NavCommand),
    /// Scenario regions (.ymt): points, clusters and chains shown and checked, regions moved
    /// and written again as the editor saves them.
    #[command(subcommand, alias = "scenarios")]
    Scenario(navscenario::ScenarioCommand),
    /// Placeable archetypes: a fuzzy search over every prop and model, and pictures of them.
    #[command(subcommand)]
    Props(props::PropsCommand),
    /// Peds and vehicles of the game, its DLC and FiveM resources: list them, show a ped's
    /// variations or a vehicle's kits, extras, liveries and colours, list a dictionary's clips,
    /// and check addon models.
    #[command(subcommand)]
    Actors(actors::ActorsCommand),
    /// OpenIV packages (.oiv): show, install into the mods folder (or the game folder), list
    /// and undo installs.
    #[command(subcommand)]
    Oiv(mods::OivCommand),
    /// ASI plugins and loaders: list, enable, disable, add and remove, with what keeps mods
    /// from loading.
    #[command(subcommand)]
    Asi(mods::AsiCommand),
    /// Game text tables (.gxt2): dump, look up, build from text and set strings.
    #[command(subcommand)]
    Gxt2(mods::Gxt2Command),
    /// Audio banks (.awc): list streams and export them as .wav.
    #[command(subcommand)]
    Awc(mods::AwcCommand),
}

#[derive(Debug, Args)]
pub struct LsArgs {
    /// An archive, or a folder or archive inside one.
    pub path: String,
    /// Everything below, archives inside archives included.
    #[arg(short, long)]
    pub recursive: bool,
    /// Kind, sizes and flags.
    #[arg(short, long)]
    pub long: bool,
    /// One JSON object per line.
    #[arg(long)]
    pub json: bool,
    /// Only names (or paths, with a separator) matching this glob: *, ** and ?.
    #[arg(short, long, value_name = "GLOB")]
    pub glob: Option<String>,
}

#[derive(Debug, Args)]
pub struct ExtractArgs {
    /// An archive, or a folder or file inside one.
    pub path: String,
    /// Where files go. Defaults to the current folder.
    #[arg(short, long, value_name = "FOLDER")]
    pub out: Option<PathBuf>,
    /// Only files matching these globs.
    #[arg(short, long, value_name = "GLOB")]
    pub glob: Vec<String>,
    /// Write resources decoded (inflated pages, no RSC7 header) instead of as RSC7 files.
    #[arg(long)]
    pub decoded: bool,
    /// Extract the contents of archives inside, each into a folder of its name, instead of
    /// writing the inner .rpf files.
    #[arg(long)]
    pub expand: bool,
    /// Every file straight into the output folder, without the archive's folders.
    #[arg(long)]
    pub flat: bool,
    /// Leave files that already exist.
    #[arg(long)]
    pub skip_existing: bool,
}

#[derive(Debug, Args)]
pub struct FindArgs {
    /// A glob on names, or on paths when it has a separator: *, ** and ?.
    pub glob: String,
    /// Also search the mods folder.
    #[arg(long)]
    pub mods: bool,
    /// Kind and sizes.
    #[arg(short, long)]
    pub long: bool,
    /// One JSON object per line.
    #[arg(long)]
    pub json: bool,
}

/// What the app binary should do with its arguments.
pub enum Outcome {
    Gui(Mode, Option<String>),
    Done(ExitCode),
}

/// Parses and runs a command; GUI modes are handed back to the caller.
pub fn run(args: impl IntoIterator<Item = OsString>) -> Outcome {
    let cli = match Cli::try_parse_from(args) {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            return Outcome::Done(if e.use_stderr() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            });
        }
    };
    if let Some(n) = cli.global.threads {
        let _ = rayon::ThreadPoolBuilder::new().num_threads(n.max(1)).build_global();
    }
    let gui = |m: Mode, arg: Option<String>| Outcome::Gui(m, arg);
    let command = match cli.command {
        None | Some(Command::World) => return gui(Mode::World, None),
        Some(Command::Menu) => return gui(Mode::Menu, None),
        Some(Command::Explorer { path }) => return gui(Mode::Explorer, path),
        Some(Command::Project { file }) => {
            return gui(Mode::Project, file.map(|f| f.to_string_lossy().into_owned()));
        }
        Some(Command::Vehicles) => return gui(Mode::Vehicles, None),
        Some(Command::Peds) => return gui(Mode::Peds, None),
        Some(c) => c,
    };
    let g = &cli.global;
    let ctx = Ctx::new(
        g.game.clone(),
        KeyOptions {
            exe: g.exe.clone(),
            magic: g.magic.clone(),
            no_cache: g.no_cache,
            rescan: false,
        },
        g.quiet,
    );
    let r = match command {
        Command::Graphics(a) => graphics::run(&a, g.quiet),
        Command::Update(a) => update::run(&a, g.quiet),
        Command::Ls(a) => ls(&ctx, &a),
        Command::Info { path } => info(&ctx, &path),
        Command::Extract(a) => extract(&ctx, &a),
        Command::Cat { path, decoded } => cat(&ctx, &path, decoded),
        Command::Find(a) => find(&ctx, &a),
        Command::Keys { rescan } => keys(&ctx, rescan),
        Command::Hash { text, keep_case } => hash(&text, keep_case),
        Command::Inspect { path } => formats::inspect(&ctx, &path),
        Command::Textures { path, output } => formats::textures(&ctx, &path, &output),
        Command::Index => formats::index(&ctx),
        Command::Collision { x, y, radius, project } => {
            formats::collision(&ctx, [x, y], radius, project.as_deref())
        }
        Command::New { file, aes } => edit::new(&file, aes, &ctx),
        Command::Pack { folder, file, aes } => edit::pack(&folder, &file, aes, &ctx),
        Command::Add { target, files } => edit::add(&ctx, &target, &files),
        Command::Rm { paths } => edit::remove(&ctx, &paths),
        Command::Rename { path, new_name } => edit::rename(&ctx, &path, &new_name),
        Command::Mkdir { path } => edit::mkdir(&ctx, &path),
        Command::Defrag { file } => edit::defrag(&ctx, &file),
        Command::Fivem(c) => fivem::run(&ctx, c),
        Command::Timecycle(c) => timecycle::run(&ctx, c),
        Command::Props(c) => props::run(&ctx, c),
        Command::Actors(c) => actors::run(&ctx, c),
        Command::Interior(c) => interior::run(&ctx, c),
        Command::Lod(c) => lod::run(&ctx, c),
        Command::Xml(c) => xml::run(&ctx, c),
        Command::Texture(c) => texture::run(&ctx, c),
        Command::Navmesh(c) => navscenario::run_nav(&ctx, c),
        Command::Scenario(c) => navscenario::run_scenario(&ctx, c),
        Command::Oiv(c) => mods::run_oiv(&ctx, c),
        Command::Asi(c) => mods::run_asi(&ctx, c),
        Command::Gxt2(c) => mods::run_gxt2(&ctx, c),
        Command::Awc(c) => mods::run_awc(&ctx, c),
        _ => unreachable!("GUI modes return above"),
    };
    Outcome::Done(match r {
        Ok(()) => ExitCode::SUCCESS,
        // A closed pipe (`ath ls ... | head`) is not an error.
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    })
}

fn open_map(p: &Path) -> Result<Mapping> {
    Mapping::open(p).with_context(|| format!("opening {}", p.display()))
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn kind_label(a: &Archive, e: &Entry) -> &'static str {
    match e.kind {
        EntryKind::Directory { .. } => "dir",
        EntryKind::Binary { .. } if a.is_archive(e) => "rpf",
        EntryKind::Binary { .. } => "file",
        EntryKind::Resource { .. } => "resource",
    }
}

fn stored_size(a: &Archive, e: &Entry) -> u64 {
    match e.kind {
        EntryKind::Directory { .. } => 0,
        EntryKind::Binary { size, uncompressed, .. } => {
            (if size == 0 { uncompressed } else { size }) as u64
        }
        EntryKind::Resource { .. } => a.resource_size(e).unwrap_or(0) as u64,
    }
}

fn write_entry(
    out: &mut impl Write,
    a: &Archive,
    path: &str,
    e: &Entry,
    long: bool,
    json: bool,
) -> io::Result<()> {
    if json {
        out.write_all(b"{\"path\":")?;
        json::string(out, path)?;
        write!(
            out,
            ",\"kind\":\"{}\",\"size\":{},\"stored\":{},\"encrypted\":{}",
            kind_label(a, e),
            e.data_size(),
            stored_size(a, e),
            a.is_encrypted(e)
        )?;
        if let EntryKind::Resource { system, graphics, .. } = e.kind {
            write!(
                out,
                ",\"version\":{},\"system\":{},\"graphics\":{}",
                (system.version() << 4) | graphics.version(),
                system.size(),
                graphics.size()
            )?;
        }
        return out.write_all(b"}\n");
    }
    if long {
        let flag = if a.is_encrypted(e) { 'E' } else { '-' };
        write!(
            out,
            "{:<8} {flag} {:>12} {:>12}  ",
            kind_label(a, e),
            e.data_size(),
            stored_size(a, e)
        )?;
    }
    out.write_all(path.as_bytes())?;
    if e.is_dir() {
        out.write_all(b"\\")?;
    }
    out.write_all(b"\n")
}

fn ls(ctx: &Ctx, args: &LsArgs) -> Result<()> {
    let split = vfs::split(ctx, &args.path)?;
    let map = open_map(&split.disk)?;
    let root = ctx.parse(map.bytes(), &file_name(&split.disk))?;
    let (mut arena, dir) = vfs::resolve(ctx, root, &split.inner, true)?;
    let glob = args.glob.as_deref().map(Glob::new);
    let stdout = io::stdout();
    let mut out = BufWriter::with_capacity(1 << 16, stdout.lock());
    let ai = arena.len() - 1;
    let a = &arena[ai];
    if !dir.is_dir() {
        // A single file.
        let name = a.entry_name(&dir).into_owned();
        write_entry(&mut out, a, &name, &dir, args.long, args.json)?;
        return Ok(out.flush()?);
    }
    if !args.recursive {
        for e in a.children(&dir) {
            let name = a.entry_name(&e);
            if glob.as_ref().is_none_or(|g| g.matches(&name)) {
                write_entry(&mut out, a, &name, &e, args.long, args.json)?;
            }
        }
        return Ok(out.flush()?);
    }
    let mut err: io::Result<()> = Ok(());
    let mut path = String::with_capacity(256);
    vfs::visit(ctx, &mut arena, ai, dir, &mut path, true, &mut |arena, ai, p, e| {
        if err.is_ok() && glob.as_ref().is_none_or(|g| g.matches(p)) {
            err = write_entry(&mut out, &arena[ai], p, e, args.long, args.json);
        }
    })?;
    err?;
    Ok(out.flush()?)
}

fn info(ctx: &Ctx, path: &str) -> Result<()> {
    let split = vfs::split(ctx, path)?;
    let map = open_map(&split.disk)?;
    let root = ctx.parse(map.bytes(), &file_name(&split.disk))?;
    let (arena, e) = vfs::resolve(ctx, root, &split.inner, true)?;
    let a = arena.last().unwrap();
    let s = a.stats();
    let mut out = io::stdout().lock();
    writeln!(out, "archive      {}", a.name())?;
    writeln!(out, "nesting      {}", arena.len() - 1)?;
    writeln!(out, "size         {} bytes", a.len())?;
    writeln!(out, "encryption   {}", a.encryption().label())?;
    writeln!(out, "entries      {}", a.entry_count())?;
    writeln!(out, "folders      {}", s.directories)?;
    writeln!(
        out,
        "files        {} ({} resources, {} archives)",
        s.binaries + s.resources,
        s.resources,
        s.archives
    )?;
    writeln!(out, "encrypted    {} files", s.encrypted)?;
    if !e.is_dir() {
        writeln!(
            out,
            "entry        {} ({}, {} bytes)",
            a.entry_name(&e),
            kind_label(a, &e),
            e.data_size()
        )?;
    }
    Ok(())
}

struct Job {
    ai: usize,
    entry: Entry,
    out: PathBuf,
}

fn extract(ctx: &Ctx, args: &ExtractArgs) -> Result<()> {
    let started = Instant::now();
    let split = vfs::split(ctx, &args.path)?;
    let map = open_map(&split.disk)?;
    let root = ctx.parse(map.bytes(), &file_name(&split.disk))?;
    let (mut arena, target) = vfs::resolve(ctx, root, &split.inner, true)?;
    let out_dir = args.out.clone().unwrap_or_else(|| PathBuf::from("."));
    let globs: Vec<Glob> = args.glob.iter().map(|g| Glob::new(g)).collect();
    let ai = arena.len() - 1;

    let mut jobs: Vec<Job> = Vec::new();
    let to_path = |rel: &str| -> PathBuf {
        if args.flat {
            out_dir.join(rel.rsplit('\\').next().unwrap_or(rel))
        } else {
            let mut p = out_dir.clone();
            p.extend(rel.split('\\').filter(|s| !s.is_empty() && *s != ".." && *s != "."));
            p
        }
    };
    if target.is_dir() {
        let mut path = String::with_capacity(256);
        vfs::visit(ctx, &mut arena, ai, target, &mut path, args.expand, &mut |arena, ai, p, e| {
            let a = &arena[ai];
            if e.is_dir() || (args.expand && a.is_archive(e)) {
                return;
            }
            if globs.is_empty() || globs.iter().any(|g| g.matches(p)) {
                jobs.push(Job { ai, entry: *e, out: to_path(p) });
            }
        })?;
    } else {
        let name = arena[ai].entry_name(&target).into_owned();
        jobs.push(Job { ai, entry: target, out: out_dir.join(name) });
    }
    if jobs.is_empty() {
        bail!("nothing to extract");
    }

    // Folders first, once each, so workers never race to create them.
    let mut dirs: Vec<&Path> = jobs.iter().filter_map(|j| j.out.parent()).collect();
    dirs.sort_unstable();
    dirs.dedup();
    for d in dirs {
        std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }
    // Keys are loaded before the parallel part if anything needs them.
    if jobs.iter().any(|j| arena[j.ai].is_encrypted(&j.entry)) {
        ctx.keys()?;
    }

    let bytes = AtomicU64::new(0);
    let done = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let raw = !args.decoded;
    jobs.par_iter().for_each(|j| {
        if args.skip_existing && j.out.exists() {
            return;
        }
        let a = &arena[j.ai];
        let r = ctx.read(a, &j.entry, raw).and_then(|data| {
            std::fs::write(&j.out, &data)
                .with_context(|| format!("writing {}", j.out.display()))?;
            Ok(data.len())
        });
        match r {
            Ok(n) => {
                bytes.fetch_add(n as u64, Ordering::Relaxed);
                done.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                failed.fetch_add(1, Ordering::Relaxed);
                eprintln!("{}: {e:#}", j.out.display());
            }
        }
    });
    let (n, b, f) = (done.into_inner(), bytes.into_inner(), failed.into_inner());
    if !ctx.quiet {
        let secs = started.elapsed().as_secs_f64();
        eprintln!(
            "{n} files, {:.1} MiB in {secs:.2} s ({:.0} MiB/s){}",
            b as f64 / 1048576.0,
            b as f64 / 1048576.0 / secs.max(1e-9),
            if f > 0 { format!(", {f} failed") } else { String::new() }
        );
    }
    if f > 0 {
        bail!("{f} files could not be extracted");
    }
    Ok(())
}

fn cat(ctx: &Ctx, path: &str, decoded: bool) -> Result<()> {
    let split = vfs::split(ctx, path)?;
    let map = open_map(&split.disk)?;
    let root = ctx.parse(map.bytes(), &file_name(&split.disk))?;
    let (arena, e) = vfs::resolve(ctx, root, &split.inner, false)?;
    let a = arena.last().unwrap();
    if e.is_dir() {
        bail!("{path} is a folder");
    }
    let data = ctx.read(a, &e, !decoded)?;
    let mut out = io::stdout().lock();
    out.write_all(&data)?;
    Ok(out.flush()?)
}

fn find(ctx: &Ctx, args: &FindArgs) -> Result<()> {
    let game = ctx.game_dir()?;
    let glob = Glob::new(&args.glob);
    let files = vfs::game_archives(&game, args.mods)?;
    let stdout = io::stdout();
    let mut out = BufWriter::with_capacity(1 << 16, stdout.lock());
    let mut err: io::Result<()> = Ok(());
    for f in files {
        let rel = f.strip_prefix(&game).unwrap_or(&f).to_string_lossy().into_owned();
        let map = match open_map(&f) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("{e:#}");
                continue;
            }
        };
        let root = match ctx.parse(map.bytes(), &file_name(&f)) {
            Ok(r) => r,
            Err(e) => {
                if !ctx.quiet {
                    eprintln!("{rel}: {e:#}");
                }
                continue;
            }
        };
        let mut arena = vec![root];
        let dir = arena[0].root();
        let mut path = rel.clone();
        vfs::visit(ctx, &mut arena, 0, dir, &mut path, true, &mut |arena, ai, p, e| {
            // Match against the path inside the archive file, not the folders above it.
            let inner = p.get(rel.len() + 1..).unwrap_or(p);
            if err.is_ok() && glob.matches(inner) {
                err = write_entry(&mut out, &arena[ai], p, e, args.long, args.json);
            }
        })?;
        std::mem::replace(&mut err, Ok(()))?;
    }
    Ok(out.flush()?)
}

fn keys(ctx: &Ctx, rescan: bool) -> Result<()> {
    let game = ctx.game_dir().ok();
    let opts = KeyOptions { rescan, ..ctx.key_opts.clone() };
    let started = Instant::now();
    let (k, how) = game::load_keys(game.as_deref(), &opts)?;
    k.verify()?;
    println!("{how}");
    println!(
        "verified in {:.2} s: AES key, 101 NG keys, 272 tables, lookup table{}",
        started.elapsed().as_secs_f64(),
        if k.awc.is_some() { ", audio key" } else { "" }
    );
    Ok(())
}

fn hash(text: &[String], keep_case: bool) -> Result<()> {
    let mut out = io::stdout().lock();
    for t in text {
        let h = if keep_case {
            athanor_crypto::hash::joaat(t.as_bytes())
        } else {
            athanor_crypto::hash::joaat_lower(t.as_bytes())
        };
        writeln!(out, "{h:<10} {:<11} 0x{h:08X}  {t}", h as i32)?;
    }
    Ok(())
}
