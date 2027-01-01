//! `ath lod`: LOD and SLOD map files, proxy meshes and occluders for custom maps, and a check
//! of LOD links as the game follows them.

use std::collections::HashMap;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use athanor_crypto::hash::joaat;
use athanor_formats::map::MapData;
use athanor_formats::res::Resource;
use athanor_game::{FileKind, GameFs, WorldIndex};
use athanor_lod::generate::{
    OccluderKind, Settings, SourceMap, gather_schema, generate, required_types,
};
use athanor_lod::hierarchy::{LevelSpec, Options};
use athanor_lod::occlude::OccluderOptions;
use athanor_lod::source::GameModels;
use clap::{Args, Subcommand, ValueEnum};

use crate::json;
use crate::vfs::Ctx;

#[derive(Debug, Subcommand)]
pub enum LodCommand {
    /// Build LOD and SLOD map files over a map's HD entities, with proxy meshes for those
    /// without a LOD model of their own, and optionally occluders. Writes the new files and
    /// the source map files, relinked, to the output folder; the inputs are not changed.
    Generate(GenerateArgs),
    /// Make occluders from the solid parts of large entities and add them to their map files.
    Occluders(OccluderArgs),
    /// Check LOD links across map files as the game follows them: parents past the end of a
    /// file, levels out of order, wrong child counts, draw distance gaps.
    Check {
        /// Map files, or folders searched for them.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        /// One JSON object per issue.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct Inputs {
    /// Map files, or folders searched for them.
    #[arg(required = true)]
    pub inputs: Vec<PathBuf>,
    /// Folders of project files (.ytyp, .ydr, .ydd, .yft, .ytd) loaded over the game's, as a
    /// FiveM resource's stream folder. The inputs' own folders are always loaded.
    #[arg(long = "with", value_name = "FOLDER")]
    pub with: Vec<PathBuf>,
    /// Where the files go.
    #[arg(short, long, value_name = "FOLDER")]
    pub out: PathBuf,
    /// Only entities within this sphere: X,Y,Z,RADIUS.
    #[arg(long, value_name = "X,Y,Z,R", value_delimiter = ',', allow_hyphen_values = true)]
    pub within: Vec<f32>,
    /// Only entities whose archetype name matches one of these globs (*, ?).
    #[arg(long, value_name = "GLOB")]
    pub archetype: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    Boxes,
    Meshes,
}

#[derive(Debug, Args)]
pub struct OccluderFlags {
    /// Voxel size in metres; smaller follows shapes closer and takes longer.
    #[arg(long, default_value_t = 0.5)]
    pub voxel: f32,
    /// Most occluders per entity.
    #[arg(long, default_value_t = 6)]
    pub max_boxes: usize,
    /// Smallest occluder side, in metres.
    #[arg(long, default_value_t = 2.)]
    pub min_size: f32,
    /// Smallest occluder volume, in cubic metres.
    #[arg(long, default_value_t = 40.)]
    pub min_volume: f32,
}

impl OccluderFlags {
    fn options(&self) -> OccluderOptions {
        OccluderOptions {
            voxel: self.voxel,
            min_size: [self.min_size; 3],
            min_volume: self.min_volume,
            max_boxes: self.max_boxes,
            ..Default::default()
        }
    }
}

#[derive(Debug, Args)]
pub struct GenerateArgs {
    #[command(flatten)]
    pub inputs: Inputs,
    /// What the new files are named after: NAME_lod.ymap, NAME_slod1.ymap, NAME_lod.ytyp.
    /// Defaults to the first input's name.
    #[arg(short, long)]
    pub name: Option<String>,
    /// Levels above HD: 1 is LOD only, up to 4 (LOD, SLOD1, SLOD2, SLOD3).
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=4))]
    pub levels: u8,
    /// Cell size each level groups by, in metres, comma separated from LOD up.
    #[arg(long, value_delimiter = ',', value_name = "M")]
    pub cell: Vec<f32>,
    /// Draw distance of each level, in metres, comma separated from LOD up.
    #[arg(long, value_delimiter = ',', value_name = "M")]
    pub lod_dist: Vec<f32>,
    /// Most children per parent.
    #[arg(long, default_value_t = 32)]
    pub max_children: usize,
    /// Set every linked HD entity's draw distance to this, instead of keeping its own.
    #[arg(long, value_name = "M")]
    pub hd_lod_dist: Option<f32>,
    /// Link only entities with a LOD model of their own; make no proxies.
    #[arg(long)]
    pub no_proxies: bool,
    /// Do not look for LOD models named NAME_lod or lod_NAME.
    #[arg(long)]
    pub no_match: bool,
    /// A file of "hd_archetype lod_archetype" lines naming LOD models.
    #[arg(long, value_name = "FILE")]
    pub lod_map: Option<PathBuf>,
    /// Share of triangles each proxy level keeps, comma separated from LOD up.
    #[arg(long, value_delimiter = ',', value_name = "R")]
    pub ratio: Vec<f32>,
    /// Most triangles per proxy.
    #[arg(long, default_value_t = 30_000)]
    pub max_triangles: usize,
    /// Do not write OBJ copies of the proxies (the .ydr files are always written).
    #[arg(long)]
    pub no_obj: bool,
    /// Also make occluders, as boxes or meshes.
    #[arg(long, value_enum, num_args = 0..=1, default_missing_value = "boxes")]
    pub occluders: Option<Kind>,
    #[command(flatten)]
    pub occluder: OccluderFlags,
}

#[derive(Debug, Args)]
pub struct OccluderArgs {
    #[command(flatten)]
    pub inputs: Inputs,
    /// Box occluders (cheapest) or occlusion meshes.
    #[arg(long, value_enum, default_value = "boxes")]
    pub kind: Kind,
    #[command(flatten)]
    pub occluder: OccluderFlags,
}

pub fn run(ctx: &Ctx, c: LodCommand) -> Result<()> {
    match c {
        LodCommand::Generate(a) => run_generate(ctx, a),
        LodCommand::Occluders(a) => {
            let s = Settings {
                lod: None,
                occluders: Some((a.occluder.options(), kind(a.kind))),
                write_obj: false,
                ..Default::default()
            };
            run_with(ctx, &a.inputs, s)
        }
        LodCommand::Check { inputs, json } => check(&inputs, json),
    }
}

fn kind(k: Kind) -> OccluderKind {
    match k {
        Kind::Boxes => OccluderKind::Boxes,
        Kind::Meshes => OccluderKind::Meshes,
    }
}

fn run_generate(ctx: &Ctx, a: GenerateArgs) -> Result<()> {
    let mut levels = Vec::new();
    for l in 0..a.levels as usize {
        let d = LevelSpec::DEFAULTS[l];
        levels.push(LevelSpec {
            cell: a.cell.get(l).copied().unwrap_or(d.cell),
            max_children: a.max_children.max(1),
            lod_dist: a.lod_dist.get(l).copied().unwrap_or(d.lod_dist),
        });
    }
    let mut s = Settings {
        base: a.name.clone().unwrap_or_else(|| {
            let first = files_of(&a.inputs.inputs).ok().and_then(|f| f.into_iter().next());
            first
                .and_then(|f| f.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "custom".into())
        }),
        lod: Some(Options { levels, hd_lod_dist: a.hd_lod_dist, proxies: !a.no_proxies }),
        occluders: a.occluders.map(|k| (a.occluder.options(), kind(k))),
        match_names: !a.no_match,
        write_obj: !a.no_obj,
        ..Default::default()
    };
    for (k, r) in a.ratio.iter().enumerate().take(4) {
        s.proxy.ratio[k] = r.clamp(0.001, 1.);
    }
    s.proxy.max_triangles = a.max_triangles.max(s.proxy.min_triangles);
    if let Some(path) = &a.lod_map {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut w = line
                .split(|c: char| c.is_whitespace() || c == ',' || c == '=')
                .filter(|w| !w.is_empty());
            match (w.next(), w.next()) {
                (Some(hd), Some(lod)) => {
                    s.lod_models.insert(
                        joaat(hd.to_ascii_lowercase().as_bytes()),
                        joaat(lod.to_ascii_lowercase().as_bytes()),
                    );
                }
                _ => bail!("{}:{}: expected \"hd_archetype lod_archetype\"", path.display(), n + 1),
            }
        }
    }
    run_with(ctx, &a.inputs, s)
}

/// Map files named, and those in folders named, sorted.
fn files_of(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for i in inputs {
        if i.is_dir() {
            walk(i, &mut |p| {
                if ext_is(p, "ymap") {
                    out.push(p.to_path_buf());
                }
            })?;
        } else if i.is_file() {
            out.push(i.clone());
        } else {
            bail!("{} does not exist", i.display());
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn ext_is(p: &Path, e: &str) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case(e))
}

fn walk(dir: &Path, f: &mut dyn FnMut(&Path)) -> Result<()> {
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let p = e?.path();
        if p.is_dir() {
            walk(&p, f)?;
        } else {
            f(&p);
        }
    }
    Ok(())
}

fn run_with(ctx: &Ctx, inputs: &Inputs, s: Settings) -> Result<()> {
    let t0 = Instant::now();
    if !inputs.within.is_empty() && inputs.within.len() != 4 {
        bail!("--within takes X,Y,Z,RADIUS");
    }
    let files = files_of(&inputs.inputs)?;
    if files.is_empty() {
        bail!("no .ymap files among the inputs");
    }
    // The inputs' folders and the --with folders as project files over the game's.
    let mut folders: Vec<PathBuf> = inputs.with.clone();
    for i in &inputs.inputs {
        folders.push(if i.is_dir() {
            i.clone()
        } else {
            i.parent().map(Path::to_path_buf).unwrap_or_default()
        });
    }
    let mut loose = Vec::new();
    for d in &folders {
        if d.as_os_str().is_empty() || !d.is_dir() {
            continue;
        }
        walk(d, &mut |p| {
            if ["ytyp", "ydr", "ydd", "yft", "ytd"].iter().any(|e| ext_is(p, e)) {
                loose.push(p.to_path_buf());
            }
        })?;
    }
    loose.sort();
    loose.dedup();

    let game = ctx.game_dir()?;
    let keys = ctx.keys()?.clone();
    let fs = GameFs::open(&game, keys, false)?;
    let refs = fs.set_loose(loose.clone());
    let ytyps: Vec<_> = refs.iter().copied().filter(|&r| fs.kind(r) == FileKind::Ytyp).collect();
    let world = WorldIndex::build(&fs).with_ytyps(&fs, &ytyps);
    if !ctx.quiet {
        eprintln!(
            "game and {} project files ({} .ytyp) loaded in {:.1?}; {} archetypes",
            loose.len(),
            ytyps.len(),
            t0.elapsed(),
            world.archetypes.len()
        );
    }

    let bytes: Vec<Vec<u8>> = files
        .iter()
        .map(|f| std::fs::read(f).with_context(|| format!("reading {}", f.display())))
        .collect::<Result<_>>()?;
    let mut maps = Vec::with_capacity(files.len());
    for (f, b) in files.iter().zip(&bytes) {
        let res = Resource::from_file(b)
            .with_context(|| format!("{} is not a resource file", f.display()))?;
        let name = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        maps.push(SourceMap { name, res });
    }

    // Structure infos: the inputs' own, then the game's until every one needed is found.
    let sources: Vec<&Resource<'_>> = maps.iter().map(|m| &m.res).collect();
    let schema = gather_schema(&fs, &world, &sources, &required_types(&s));

    // The selection.
    let globs: Vec<crate::glob::Glob> =
        inputs.archetype.iter().map(|g| crate::glob::Glob::new(g)).collect();
    let within =
        (inputs.within.len() == 4).then(|| (inputs.within[..3].to_vec(), inputs.within[3]));
    let datas: Vec<Option<MapData<'_>>> = maps.iter().map(|m| MapData::from_ymap(&m.res)).collect();
    let select = |m: usize, e: usize| -> bool {
        if within.is_none() && globs.is_empty() {
            return true;
        }
        let Some(ent) = datas[m].as_ref().and_then(|d| d.entities().nth(e)) else { return false };
        if let Some((c, r)) = &within {
            let p = ent.position();
            let d2: f32 = (0..3).map(|k| (p[k] - c[k]).powi(2)).sum();
            if d2 > r * r {
                return false;
            }
        }
        if !globs.is_empty() {
            let name = fs.name_of(ent.archetype()).map(str::to_ascii_lowercase).unwrap_or_default();
            if !globs.iter().any(|g| g.matches(&name)) {
                return false;
            }
        }
        true
    };

    let models = GameModels::new(&fs, &world);
    let names = |h: u32| fs.name_of(h).map(str::to_owned);
    let t1 = Instant::now();
    let g = generate(&maps, &names, &world, &models, &schema, &s, &select)
        .map_err(anyhow::Error::msg)?;

    std::fs::create_dir_all(&inputs.out)
        .with_context(|| format!("creating {}", inputs.out.display()))?;
    for (name, data) in &g.files {
        let path = inputs.out.join(name);
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(&path, data).with_context(|| format!("writing {}", path.display()))?;
    }
    let mut o = io::stdout().lock();
    for n in &g.notes {
        writeln!(o, "{n}")?;
    }
    writeln!(
        o,
        "{} files written to {} in {:.1?}",
        g.files.len(),
        inputs.out.display(),
        t1.elapsed()
    )?;
    Ok(o.flush()?)
}

fn check(inputs: &[PathBuf], as_json: bool) -> Result<()> {
    let files = files_of(inputs)?;
    let bytes: Vec<Vec<u8>> = files.iter().map(std::fs::read).collect::<io::Result<_>>()?;
    let res: Vec<(String, Resource<'static>)> = files
        .iter()
        .zip(&bytes)
        .filter_map(|(f, b)| {
            let name = f.file_stem()?.to_string_lossy().into_owned();
            Some((name, Resource::from_file(b).ok()?))
        })
        .collect();
    let named: Vec<athanor_lod::check::Named<'_>> = res
        .iter()
        .filter_map(|(n, r)| {
            Some(athanor_lod::check::Named { name: n.clone(), map: MapData::from_ymap(r)? })
        })
        .collect();
    // Names of the files themselves, so parents read by name.
    let by_hash: HashMap<u32, String> = named
        .iter()
        .map(|n| (joaat(n.name.to_ascii_lowercase().as_bytes()), n.name.clone()))
        .collect();
    let issues = athanor_lod::check::check(&named, &|h| by_hash.get(&h).cloned());
    let mut o = BufWriter::new(io::stdout().lock());
    for i in &issues {
        let sev = match i.severity {
            athanor_lod::check::Severity::Error => "error",
            athanor_lod::check::Severity::Warning => "warning",
        };
        if as_json {
            write!(o, "{{\"severity\":\"{sev}\",\"map\":")?;
            json::string(&mut o, &i.map)?;
            match i.entity {
                Some(e) => write!(o, ",\"entity\":{e}")?,
                None => write!(o, ",\"entity\":null")?,
            }
            write!(o, ",\"text\":")?;
            json::string(&mut o, &i.text)?;
            writeln!(o, "}}")?;
        } else {
            match i.entity {
                Some(e) => writeln!(o, "{sev}: {} entity {e}: {}", i.map, i.text)?,
                None => writeln!(o, "{sev}: {}: {}", i.map, i.text)?,
            }
        }
    }
    if !as_json {
        let errors =
            issues.iter().filter(|i| i.severity == athanor_lod::check::Severity::Error).count();
        writeln!(
            o,
            "{} map files checked: {errors} errors, {} warnings",
            named.len(),
            issues.len() - errors
        )?;
    }
    Ok(o.flush()?)
}
