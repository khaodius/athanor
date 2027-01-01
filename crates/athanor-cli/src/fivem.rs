//! `ath fivem`: FiveM resource tooling over a server's `resources` folder.

use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use athanor_fivem::workspace::{OrderSource, Workspace};
use athanor_fivem::{Severity, addon, budget, compress, coords, manifest, mapmod, scan};
use clap::{Args, Subcommand};

use crate::json;
use crate::vfs::Ctx;

#[derive(Debug, Subcommand)]
pub enum FivemCommand {
    /// List a resources folder's resources in load order: on or off, category, streamed files.
    Resources {
        dir: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Switch resources on or off and change the load order; kept in the folder.
    Set(SetArgs),
    /// Asset names streamed by more than one resource, and which one wins.
    Conflicts {
        dir: PathBuf,
        /// Only these kinds: ymap, ytyp, ytd, ydr, ...
        #[arg(short, long, value_delimiter = ',')]
        kind: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Validate a resource's fxmanifest.lua, or every resource's with --all; fix or generate it.
    Manifest(ManifestArgs),
    /// Oversized ytd/ydr/ydd/yft files, duplicate names, and textures without mips or not a
    /// power of two.
    Budget(BudgetArgs),
    /// Same ymap name in two resources, archetypes defined twice, and stacked entities.
    Scan(ScanArgs),
    /// Vehicle and weapon packs: list what each resource adds and check the links between
    /// vehicles.meta, handling, carcols, carvariations, weapons.meta, weaponcomponents and
    /// weaponarchetypes and the streamed models (mod kit and siren id clashes, missing models,
    /// handling, variations and weapon archetypes, duplicates).
    Addons(AddonArgs),
    /// Write a copy of a map file without some of its entities (and the occlusion over them),
    /// to stream in place of the game's.
    Remove(RemoveArgs),
    /// List a map file's interior instances, or set one's group, floor and entity sets.
    Mlo(MloArgs),
    /// Write an interiorproxies.meta for the interiors the resources define.
    Proxies {
        dir: PathBuf,
        /// The first proxy index.
        #[arg(long, default_value_t = 2000)]
        start: u32,
        /// Write here instead of printing.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// A position (and heading) as vector3/vector4 Lua.
    Coords(CoordsArgs),
    /// Merge several resources into one new resource, as the server streamed them: same-name
    /// files keep the copy of the resource started last; data_file, files and dependencies
    /// entries are combined in load order. The sources are never changed.
    Merge(MergeArgs),
}

#[derive(Debug, Args)]
pub struct MergeArgs {
    /// The resources folder (the workspace whose load order decides).
    pub dir: PathBuf,
    /// The merged resource's name.
    pub name: String,
    /// Resources to merge, by name.
    #[arg(short, long, value_delimiter = ',')]
    pub resources: Vec<String>,
    /// Every resource in these [category] folders.
    #[arg(short, long, value_delimiter = ',')]
    pub category: Vec<String>,
    /// Every resource whose name matches these patterns (* and ?).
    #[arg(short = 'm', long = "match", value_delimiter = ',')]
    pub patterns: Vec<String>,
    /// Leave these out of what the other options pick.
    #[arg(short = 'x', long, value_delimiter = ',')]
    pub exclude: Vec<String>,
    /// The folder to make it in; [merged] inside the resources folder by default.
    #[arg(short, long)]
    pub out: Option<PathBuf>,
    /// Carry the sources' client, server and shared scripts and ui_page too.
    #[arg(long)]
    pub scripts: bool,
    /// Replace an earlier merge of the same name.
    #[arg(long)]
    pub replace: bool,
    /// Keep dependencies no resource in the workspace provides (dropped and reported by
    /// default, as the server refuses to start a resource whose dependency is missing).
    #[arg(long)]
    pub keep_missing_deps: bool,
    /// Work everything out and report it, writing nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// After writing: switch the sources off in the workspace and start the merged resource in
    /// the last source's place (saved in the workspace file; the sources' folders stay as
    /// they are).
    #[arg(long)]
    pub adopt: bool,
    /// Print the merged fxmanifest.lua.
    #[arg(long)]
    pub manifest: bool,
    /// List every overridden name and every name shared with resources outside the merge.
    #[arg(short, long)]
    pub verbose: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SetArgs {
    pub dir: PathBuf,
    #[arg(long, value_delimiter = ',')]
    pub enable: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    pub disable: Vec<String>,
    /// NAME:POSITION, counting from 1, to move a resource.
    #[arg(long = "move", value_name = "NAME:POS")]
    pub moves: Vec<String>,
    /// Forget the saved order and switches (back to server.cfg or folder order).
    #[arg(long)]
    pub reset: bool,
}

#[derive(Debug, Args)]
pub struct ManifestArgs {
    /// A resource folder, or a resources folder with --all.
    pub path: PathBuf,
    /// Every resource under the folder.
    #[arg(long)]
    pub all: bool,
    /// Add what is missing to the manifest (files and data_file entries, header lines).
    #[arg(long)]
    pub fix: bool,
    /// Print a fresh manifest generated from the files.
    #[arg(long)]
    pub generate: bool,
    /// Write the fresh manifest over fxmanifest.lua (the old one is kept as .bak).
    #[arg(long, requires = "generate")]
    pub write: bool,
    /// Leave out notes; show only warnings and errors.
    #[arg(long)]
    pub problems: bool,
}

#[derive(Debug, Args)]
pub struct BudgetArgs {
    pub dir: PathBuf,
    /// Physical and virtual budget in MiB.
    #[arg(long, default_value_t = 16)]
    pub limit_mib: u64,
    /// Headers only: skip reading textures.
    #[arg(long)]
    pub no_textures: bool,
    /// Skip checking each file's page map and texture pointers as the game loads them.
    #[arg(long)]
    pub no_audit: bool,
    /// Show which textures to shrink, and how far, to bring each oversized file under budget.
    #[arg(long)]
    pub plan: bool,
    /// Shrink every file over the physical budget until it is strictly under: block-compress
    /// uncompressed textures, bring sides over 2048 down, then halve the largest textures
    /// together. Palettes (_pal) and tiny textures are never touched. Each original is kept in
    /// athanor-backup beside the resources folder. Virtual overages are only reported.
    #[arg(long)]
    pub fix: bool,
    /// Resize textures that are not powers of two and give mip-less textures a mip chain.
    /// Each original is kept in athanor-backup beside the resources folder.
    #[arg(long)]
    pub fix_textures: bool,
    /// With --fix-textures, also block-compress uncompressed textures of 256 pixels or more.
    #[arg(long)]
    pub compress: bool,
    /// Encoder quality for --fix and --fix-textures: fast, normal or best.
    #[arg(long, default_value = "normal")]
    pub quality: String,
    /// With --fix or --fix-textures: do everything in memory and print the per-texture report
    /// without writing.
    #[arg(long)]
    pub dry_run: bool,
    /// Put every original kept by --fix or --fix-textures back in place.
    #[arg(long)]
    pub restore: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ScanArgs {
    pub dir: PathBuf,
    /// Metres within which two entities of one archetype are stacked.
    #[arg(long, default_value_t = 0.05)]
    pub distance: f32,
    /// Degrees within which their rotations match.
    #[arg(long, default_value_t = 2.)]
    pub angle: f32,
    /// Delete stacked copies inside one file, keeping the first (the file is kept as .bak).
    #[arg(long)]
    pub fix: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AddonArgs {
    pub dir: PathBuf,
    /// Open the game so its own models, textures and handlings are not reported missing.
    #[arg(long)]
    pub game: bool,
    /// Only vehicles or only weapons.
    #[arg(long, value_parser = ["vehicles", "weapons"])]
    pub only: Option<String>,
    /// List every vehicle and weapon each resource defines.
    #[arg(long)]
    pub list: bool,
    /// Leave out notes (info findings).
    #[arg(long)]
    pub problems: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RemoveArgs {
    /// The map file: loose, or a path into the game's archives.
    pub ymap: String,
    /// Entity indices to remove.
    #[arg(short, long, value_delimiter = ',', required = true)]
    pub index: Vec<usize>,
    /// Metres about each removed entity in which occluders are dropped.
    #[arg(long, default_value_t = 5.)]
    pub radius: f32,
    /// Leave occluders alone.
    #[arg(long)]
    pub keep_occlusion: bool,
    /// Where to write; defaults to the file's name in the current folder.
    #[arg(short, long)]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct MloArgs {
    pub ymap: String,
    /// The interior instance's entity index, to change it.
    #[arg(long)]
    pub entity: Option<usize>,
    #[arg(long)]
    pub group: Option<u32>,
    #[arg(long)]
    pub floor: Option<u32>,
    /// Default entity sets, by name or 0x hash; empty for none.
    #[arg(long, value_delimiter = ',', num_args = 0..)]
    pub sets: Option<Vec<String>>,
    #[arg(short, long)]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct CoordsArgs {
    #[arg(allow_negative_numbers = true)]
    pub x: f32,
    #[arg(allow_negative_numbers = true)]
    pub y: f32,
    #[arg(allow_negative_numbers = true)]
    pub z: f32,
    #[arg(allow_negative_numbers = true, default_value_t = 0.)]
    pub heading: f32,
    /// vector3, vector4, heading, table, args or json; all of them when left out.
    #[arg(short, long)]
    pub form: Option<String>,
    #[arg(short, long, default_value_t = 2)]
    pub decimals: usize,
}

pub fn run(ctx: &Ctx, c: FivemCommand) -> Result<()> {
    let out = &mut BufWriter::new(io::stdout().lock());
    let quiet = ctx.quiet;
    match c {
        FivemCommand::Resources { dir, json } => resources(out, &open(&dir)?, json),
        FivemCommand::Set(a) => set(out, &a),
        FivemCommand::Conflicts { dir, kind, json } => conflicts(out, &open(&dir)?, &kind, json),
        FivemCommand::Manifest(a) => manifests(out, &a, quiet),
        FivemCommand::Budget(a) => budget_cmd(out, &a, quiet),
        FivemCommand::Scan(a) => scan_cmd(out, &a, quiet),
        FivemCommand::Addons(a) => addons_cmd(ctx, out, &a, quiet),
        FivemCommand::Remove(a) => remove(ctx, out, &a),
        FivemCommand::Mlo(a) => mlo(ctx, out, &a),
        FivemCommand::Proxies { dir, start, out: file } => {
            let ws = open(&dir)?;
            let names = scan::workspace_names(&ws);
            let list: Vec<String> =
                mapmod::workspace_interiors(&ws, &names).into_iter().map(|p| p.0).collect();
            let xml = mapmod::proxies_meta(&list, start);
            match file {
                Some(f) => {
                    std::fs::write(&f, xml).with_context(|| format!("writing {}", f.display()))?;
                    writeln!(out, "{} interiors written to {}", list.len(), f.display())?;
                    writeln!(
                        out,
                        "Load it with: data_file 'INTERIOR_PROXY_ORDER_FILE' '{}'",
                        f.file_name().unwrap_or_default().to_string_lossy()
                    )?;
                }
                None => out.write_all(xml.as_bytes())?,
            }
            Ok(())
        }
        FivemCommand::Merge(a) => merge_cmd(out, &a, quiet),
        FivemCommand::Coords(a) => {
            let p = [a.x, a.y, a.z];
            match &a.form {
                Some(f) => {
                    let form =
                        coords::Form::parse(f).with_context(|| format!("unknown form {f}"))?;
                    writeln!(out, "{}", coords::format(form, p, a.heading, a.decimals))?;
                }
                None => {
                    for form in coords::Form::ALL {
                        writeln!(
                            out,
                            "{:<9} {}",
                            form.label(),
                            coords::format(form, p, a.heading, a.decimals)
                        )?;
                    }
                }
            }
            Ok(())
        }
    }?;
    out.flush()?;
    Ok(())
}

fn open(dir: &Path) -> Result<Workspace> {
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    let ws = Workspace::open(dir);
    if ws.resources.is_empty() {
        bail!(
            "no resources under {}: a resource is a folder holding fxmanifest.lua (or \
             __resource.lua), with its streamed files in stream/; pass the server's resources \
             folder, a [category] folder or one resource",
            dir.display()
        );
    }
    Ok(ws)
}

/// The workspace indices `a` picks, in load order.
fn merge_pick(ws: &Workspace, a: &MergeArgs) -> Result<Vec<usize>> {
    use athanor_fivem::glob;
    let mut v = Vec::new();
    for n in &a.resources {
        v.push(ws.find(n).with_context(|| format!("no resource named {n}"))?);
    }
    for c in &a.category {
        let c = c.trim_matches(['[', ']']).to_ascii_lowercase();
        let before = v.len();
        for (i, r) in ws.resources.iter().enumerate() {
            let cats = r.category.to_ascii_lowercase();
            if cats.split('/').any(|x| x.trim_matches(['[', ']']) == c) {
                v.push(i);
            }
        }
        if v.len() == before {
            bail!("no resources in a [{c}] folder");
        }
    }
    for p in &a.patterns {
        let p = p.to_ascii_lowercase();
        let before = v.len();
        for (i, r) in ws.resources.iter().enumerate() {
            if glob::matches(&p, &r.name.to_ascii_lowercase()) {
                v.push(i);
            }
        }
        if v.len() == before {
            bail!("no resource name matches {p}");
        }
    }
    let ex: Vec<String> = a.exclude.iter().map(|x| x.to_ascii_lowercase()).collect();
    v.retain(|&i| {
        let n = ws.resources[i].name.to_ascii_lowercase();
        !ex.iter().any(|x| glob::matches(x, &n))
    });
    v.sort_unstable();
    v.dedup();
    Ok(v)
}

fn merge_cmd(out: &mut impl Write, a: &MergeArgs, quiet: bool) -> Result<()> {
    use athanor_fivem::merge;
    let ws = open(&a.dir)?;
    let picked = merge_pick(&ws, a)?;
    if picked.len() < 2 {
        bail!(
            "pick at least two resources: --resources a,b, --category mlo, --match 'gabz_*' \
             (see ath fivem resources {} for names)",
            a.dir.display()
        );
    }
    let opts = merge::Options {
        name: a.name.clone(),
        parent: a.out.clone(),
        scripts: a.scripts,
        replace: a.replace,
        keep_missing_deps: a.keep_missing_deps,
    };
    let plan = merge::plan(&ws, &picked, &opts).map_err(anyhow::Error::msg)?;
    let written = if a.dry_run {
        None
    } else {
        Some(merge::write(&plan).with_context(|| format!("writing {}", plan.dest.display()))?)
    };
    let adopted = match (&written, a.adopt) {
        (Some(_), true) => Some(merge::adopt(&a.dir, &plan).context("updating the workspace")?),
        _ => None,
    };
    if a.json {
        return merge_json(out, &ws, &plan, written.is_some());
    }
    writeln!(
        out,
        "{} {} into {}",
        if a.dry_run { "Would merge" } else { "Merged" },
        plural(plan.sources.iter().filter(|s| s.left_out.is_none()).count(), "resource"),
        plan.dest.display()
    )?;
    for (k, s) in plan.sources.iter().enumerate() {
        let state = if let Some(why) = &s.left_out {
            format!(
                "left out ({})",
                if s.escrowed {
                    "escrowed"
                } else if why.len() > 60 {
                    "see below"
                } else {
                    why
                }
            )
        } else {
            format!("{} of {} streamed files kept", s.kept, s.streamed)
        };
        writeln!(out, "{:>4}. {:<48} #{:<4} {state}", k + 1, s.label, s.order + 1)?;
    }
    let identical = plan.overrides.iter().filter(|o| o.identical).count();
    writeln!(
        out,
        "{} files, {}; {} overridden names ({identical} identical copies)",
        thousands(plan.copies.len()),
        mib(plan.bytes()),
        thousands(plan.overrides.len()),
    )?;
    if a.verbose {
        for o in &plan.overrides {
            let losers: Vec<&str> =
                o.losers.iter().map(|(k, _)| plan.sources[*k].name.as_str()).collect();
            writeln!(
                out,
                "  {:<40} {} wins over {}{}",
                o.name,
                plan.sources[o.winner.0].name,
                losers.join(", "),
                if o.identical { " (identical)" } else { "" }
            )?;
        }
    }
    if !plan.outside.is_empty() {
        let changes = plan.outside.iter().filter(|o| o.changes).count();
        writeln!(
            out,
            "{} names also streamed by resources outside the merge ({changes} change winner)",
            thousands(plan.outside.len())
        )?;
        for o in plan.outside.iter().filter(|o| a.verbose || o.changes) {
            let r = &ws.resources[o.resource];
            writeln!(
                out,
                "  {:<40} {} ({}){}",
                o.name,
                r.label(),
                if o.after { "starts after: it wins" } else { "starts before: merged wins" },
                if o.changes { ", winner changes" } else { "" }
            )?;
        }
    }
    for n in &plan.notes {
        if quiet && n.severity == Severity::Info {
            continue;
        }
        writeln!(out, "{}: {}", n.severity.label(), n.message)?;
    }
    if a.manifest {
        writeln!(out, "\n{}", plan.manifest)?;
    }
    if let Some(w) = written {
        writeln!(out, "Wrote {} files, {}", thousands(w.files), mib(w.bytes))?;
        if adopted.is_some() {
            writeln!(
                out,
                "Workspace: sources switched off, {} starts in the last source's place",
                plan.name
            )?;
        }
    }
    writeln!(out, "\nserver.cfg:\n{}", plan.config_lines())?;
    Ok(())
}

fn merge_json(
    out: &mut impl Write,
    ws: &Workspace,
    plan: &athanor_fivem::merge::Plan,
    written: bool,
) -> Result<()> {
    write!(out, "{{\"name\":")?;
    json::string(out, &plan.name)?;
    write!(out, ",\"dest\":")?;
    json::string(out, &plan.dest.to_string_lossy())?;
    write!(
        out,
        ",\"written\":{written},\"files\":{},\"bytes\":{},\"sources\":[",
        plan.copies.len(),
        plan.bytes()
    )?;
    for (k, s) in plan.sources.iter().enumerate() {
        if k > 0 {
            write!(out, ",")?;
        }
        write!(out, "{{\"name\":")?;
        json::string(out, &s.name)?;
        write!(
            out,
            ",\"order\":{},\"escrowed\":{},\"streamed\":{},\"kept\":{},\"left_out\":",
            s.order + 1,
            s.escrowed,
            s.streamed,
            s.kept
        )?;
        match &s.left_out {
            Some(w) => json::string(out, w)?,
            None => write!(out, "null")?,
        }
        write!(out, "}}")?;
    }
    write!(out, "],\"overrides\":[")?;
    for (k, o) in plan.overrides.iter().enumerate() {
        if k > 0 {
            write!(out, ",")?;
        }
        write!(out, "{{\"name\":")?;
        json::string(out, &o.name)?;
        write!(out, ",\"winner\":")?;
        json::string(out, &plan.sources[o.winner.0].name)?;
        write!(out, ",\"identical\":{}}}", o.identical)?;
    }
    write!(out, "],\"outside\":[")?;
    for (k, o) in plan.outside.iter().enumerate() {
        if k > 0 {
            write!(out, ",")?;
        }
        write!(out, "{{\"name\":")?;
        json::string(out, &o.name)?;
        write!(out, ",\"resource\":")?;
        json::string(out, &ws.resources[o.resource].name)?;
        write!(out, ",\"after\":{},\"changes\":{}}}", o.after, o.changes)?;
    }
    write!(out, "],\"notes\":[")?;
    for (k, n) in plan.notes.iter().enumerate() {
        if k > 0 {
            write!(out, ",")?;
        }
        write!(out, "{{\"severity\":\"{}\",\"message\":", n.severity.label())?;
        json::string(out, &n.message)?;
        write!(out, "}}")?;
    }
    write!(out, "],\"manifest\":")?;
    json::string(out, &plan.manifest)?;
    writeln!(out, "}}")?;
    Ok(())
}

fn plural(n: usize, one: &str) -> String {
    format!("{} {one}{}", thousands(n), if n == 1 { "" } else { "s" })
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut o = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            o.push(',');
        }
        o.push(c);
    }
    o
}

fn mib(b: u64) -> String {
    format!("{:.1} MiB", b as f64 / 1048576.)
}

fn resources(out: &mut impl Write, ws: &Workspace, as_json: bool) -> Result<()> {
    if !as_json {
        let src = match &ws.source {
            OrderSource::Saved => "saved workspace order".to_string(),
            OrderSource::Config(p) => format!("order from {}", p.display()),
            OrderSource::Folders => "folder order (no server.cfg found)".to_string(),
        };
        writeln!(out, "{} resources, {src}", ws.resources.len())?;
    }
    for (i, r) in ws.resources.iter().enumerate() {
        if as_json {
            write!(out, "{{\"order\":{},\"name\":", i + 1)?;
            json::string(out, &r.name)?;
            write!(out, ",\"category\":")?;
            json::string(out, &r.category)?;
            write!(
                out,
                ",\"enabled\":{},\"assets\":{},\"bytes\":{},\"path\":",
                r.enabled,
                r.assets.len(),
                r.stream_size()
            )?;
            json::string(out, &r.root.to_string_lossy())?;
            writeln!(out, "}}")?;
        } else {
            writeln!(
                out,
                "{:>4} {} {:<48} {:>6} files {:>11}",
                i + 1,
                if r.enabled { "on " } else { "off" },
                r.label(),
                r.assets.len(),
                mib(r.stream_size())
            )?;
        }
    }
    Ok(())
}

fn set(out: &mut impl Write, a: &SetArgs) -> Result<()> {
    if a.reset {
        athanor_fivem::workspace::clear_state(&a.dir)?;
    }
    let mut ws = open(&a.dir)?;
    for (names, on) in [(&a.enable, true), (&a.disable, false)] {
        for n in names {
            let i = ws.find(n).with_context(|| format!("no resource named {n}"))?;
            ws.resources[i].enabled = on;
        }
    }
    for m in &a.moves {
        let (n, pos) =
            m.rsplit_once(':').with_context(|| format!("{m}: expected NAME:POSITION"))?;
        let pos: usize = pos.parse().with_context(|| format!("{m}: bad position"))?;
        let i = ws.find(n).with_context(|| format!("no resource named {n}"))?;
        ws.move_resource(i, pos.clamp(1, ws.resources.len()) - 1);
    }
    if !a.reset || !a.enable.is_empty() || !a.disable.is_empty() || !a.moves.is_empty() {
        ws.save().context("saving the workspace")?;
    }
    resources(out, &ws, false)
}

fn conflicts(out: &mut impl Write, ws: &Workspace, kinds: &[String], as_json: bool) -> Result<()> {
    let list: Vec<_> = ws
        .conflicts()
        .into_iter()
        .filter(|c| kinds.is_empty() || kinds.iter().any(|k| k.eq_ignore_ascii_case(&c.kind)))
        .collect();
    for c in &list {
        let names: Vec<&str> =
            c.providers.iter().map(|(i, _)| ws.resources[*i].name.as_str()).collect();
        if as_json {
            write!(out, "{{\"name\":")?;
            json::string(out, &c.name)?;
            write!(out, ",\"winner\":")?;
            json::string(out, &ws.resources[c.winner()].name)?;
            write!(out, ",\"resources\":[")?;
            for (k, n) in names.iter().enumerate() {
                if k > 0 {
                    write!(out, ",")?;
                }
                json::string(out, n)?;
            }
            writeln!(out, "]}}")?;
        } else {
            writeln!(
                out,
                "{:<40} {} wins over {}",
                c.name,
                ws.resources[c.winner()].name,
                names[..names.len() - 1].join(", ")
            )?;
        }
    }
    if !as_json {
        writeln!(out, "{} names streamed more than once", list.len())?;
    }
    Ok(())
}

/// An explanation, indented and wrapped at 96 columns.
fn wrap(out: &mut impl Write, text: &str) -> io::Result<()> {
    let mut line = String::from("    ");
    for w in text.split_whitespace() {
        if line.len() + w.len() > 96 && line.len() > 4 {
            writeln!(out, "{line}")?;
            line = String::from("    ");
        }
        if line.len() > 4 {
            line.push(' ');
        }
        line.push_str(w);
    }
    if line.len() > 4 {
        writeln!(out, "{line}")?;
    }
    Ok(())
}

fn print_issues(
    out: &mut impl Write,
    label: &str,
    issues: &[athanor_fivem::Issue],
    problems: bool,
    brief: bool,
) -> Result<usize> {
    let mut errors = 0;
    for i in issues {
        if problems && i.severity == Severity::Info {
            continue;
        }
        errors += (i.severity == Severity::Error) as usize;
        let line = i.line.map(|l| format!(":{l}")).unwrap_or_default();
        writeln!(out, "{label}{line}: {}: {}", i.severity.label(), i.message)?;
        if !brief {
            wrap(out, &i.detail)?;
        }
    }
    Ok(errors)
}

fn manifests(out: &mut impl Write, a: &ManifestArgs, quiet: bool) -> Result<()> {
    let roots: Vec<PathBuf> = if a.all {
        Workspace::open(&a.path).resources.into_iter().map(|r| r.root).collect()
    } else {
        vec![a.path.clone()]
    };
    let mut errors = 0;
    for root in &roots {
        let label = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let items = manifest::list(root);
        if a.generate {
            let text = manifest::generate(&items);
            if a.write {
                let f = root.join("fxmanifest.lua");
                if f.is_file() {
                    std::fs::copy(&f, root.join("fxmanifest.lua.bak"))?;
                }
                std::fs::write(&f, &text)?;
                writeln!(out, "{label}: wrote fxmanifest.lua")?;
            } else {
                if roots.len() > 1 {
                    writeln!(out, "-- {label}")?;
                }
                out.write_all(text.as_bytes())?;
            }
            continue;
        }
        let Some(m) = manifest::Manifest::read(root) else {
            writeln!(out, "{label}: error: no fxmanifest.lua")?;
            errors += 1;
            continue;
        };
        if a.fix {
            match manifest::complete(&m, &items) {
                Some(text) => {
                    std::fs::write(root.join(m.file), text)?;
                    writeln!(out, "{label}: completed {}", m.file)?;
                }
                None if !quiet => writeln!(out, "{label}: nothing to add")?,
                None => {}
            }
        }
        let m = manifest::Manifest::read(root).unwrap_or(m);
        let issues = manifest::validate_with(&m, &items);
        errors += print_issues(out, &label, &issues, a.problems, quiet)?;
        if issues.is_empty() && !quiet && !a.all {
            writeln!(out, "{label}: no problems")?;
        }
    }
    if errors > 0 {
        bail!("{errors} manifest error{}", if errors == 1 { "" } else { "s" });
    }
    Ok(())
}

/// What shrinking one oversized file would do, worked out in memory.
fn plan_lines(out: &mut impl Write, path: &Path, limit: u64) -> Result<()> {
    let o = compress::shrink_file(
        path,
        limit,
        &compress::Options::default(),
        athanor_texture::Quality::Fast,
        true,
    )
    .map_err(anyhow::Error::msg)?;
    writeln!(
        out,
        "    plan: graphics {} -> {}{}",
        mib(o.before.0),
        mib(o.after.0),
        if o.fits { "" } else { " (cannot fit: split the file)" }
    )?;
    for d in &o.lines {
        writeln!(out, "      {d}")?;
    }
    Ok(())
}

fn quality(s: &str) -> Result<athanor_texture::Quality> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "fast" => athanor_texture::Quality::Fast,
        "normal" => athanor_texture::Quality::Normal,
        "best" => athanor_texture::Quality::Best,
        _ => bail!("quality is fast, normal or best, not {s}"),
    })
}

/// One file's result from --fix or --fix-textures.
fn outcome_lines(
    out: &mut impl Write,
    path: &Path,
    o: &compress::Outcome,
    dupes: &std::collections::HashMap<String, String>,
    quiet: bool,
) -> Result<()> {
    if o.lines.is_empty() && o.warnings.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "{}: physical {} -> {}, virtual {} -> {}{}{}",
        path.display(),
        mib(o.before.0),
        mib(o.after.0),
        mib(o.before.1),
        mib(o.after.1),
        if o.fits { "" } else { " (still over)" },
        if o.dry { " [dry run, nothing written]" } else { "" }
    )?;
    if !quiet {
        for l in &o.lines {
            writeln!(out, "    {l}")?;
        }
        let tiny = o.skipped.iter().filter(|s| s.contains("under 16 pixels")).count();
        for l in o.skipped.iter().filter(|s| !s.contains("under 16 pixels")) {
            writeln!(out, "    skipped {l}")?;
        }
        if tiny > 0 {
            writeln!(
                out,
                "    skipped {tiny} texture{} with a side under 16 pixels",
                if tiny == 1 { "" } else { "s" }
            )?;
        }
    }
    for w in &o.warnings {
        writeln!(out, "    warning: {w}")?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if let Some(d) = dupes.get(&name) {
        writeln!(out, "    warning: {d}")?;
    }
    if let Some(b) = &o.backup {
        writeln!(out, "    original kept as {}", b.display())?;
    }
    Ok(())
}

/// --fix, --fix-textures and --restore over every enabled resource's streamed files.
fn budget_fix(out: &mut impl Write, ws: &Workspace, a: &BudgetArgs, quiet: bool) -> Result<()> {
    use rayon::prelude::*;
    const TEXTURED: [&str; 4] = ["ytd", "ydr", "ydd", "yft"];
    let files: Vec<PathBuf> = ws
        .resources
        .iter()
        .filter(|r| r.enabled)
        .flat_map(|r| r.assets.iter().map(|x| x.path.clone()))
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| TEXTURED.iter().any(|t| e.eq_ignore_ascii_case(t)))
        })
        .collect();
    if a.restore {
        // Every original kept for any file under the folder, enabled or not, wherever this or
        // an earlier version kept it.
        let done = compress::restore_all(&a.dir).map_err(anyhow::Error::msg)?;
        for p in &done {
            writeln!(out, "restored {}", p.display())?;
        }
        let n = done.len();
        writeln!(out, "{n} file{} restored", if n == 1 { "" } else { "s" })?;
        return Ok(());
    }
    let q = quality(&a.quality)?;
    let limit = a.limit_mib << 20;
    let dry = a.dry_run;
    let mut failed = 0;
    // A name streamed by several resources: only the last started is used in game.
    let dupes: std::collections::HashMap<String, String> = ws
        .conflicts()
        .into_iter()
        .map(|c| {
            let names: Vec<&str> =
                c.providers.iter().map(|(i, _)| ws.resources[*i].name.as_str()).collect();
            let w = &ws.resources[c.winner()].name;
            (
                c.name.to_lowercase(),
                format!(
                    "{} is also streamed by {}; {w} starts last and wins, so only that copy \
                     matters in game",
                    c.name,
                    names.join(", ")
                ),
            )
        })
        .collect();
    if a.fix_textures {
        let done: Vec<_> = files
            .par_iter()
            .map(|p| (p, compress::fix_file(p, a.compress, limit, q, dry)))
            .collect();
        writeln!(out, "== fix textures")?;
        for (p, r) in done {
            match r {
                Ok(o) => outcome_lines(out, p, &o, &dupes, quiet)?,
                Err(e) => {
                    failed += 1;
                    writeln!(out, "error: {}: {e}", p.display())?;
                }
            }
        }
    }
    if a.fix {
        let over: Vec<&PathBuf> = files
            .iter()
            .filter(|p| budget::page_sizes(p).is_some_and(|(_, g)| g > limit))
            .collect();
        for p in &files {
            if let Some((v, _)) = budget::page_sizes(p).filter(|(v, _)| *v > limit) {
                writeln!(
                    out,
                    "{}: virtual {} is geometry or collision, not reduced automatically \
                     (decimating map models breaks them): split the model or simplify it",
                    p.display(),
                    mib(v)
                )?;
            }
        }
        writeln!(
            out,
            "== shrink {} oversized file{}",
            over.len(),
            if over.len() == 1 { "" } else { "s" }
        )?;
        let o = compress::Options::default();
        let done: Vec<_> =
            over.par_iter().map(|p| (*p, compress::shrink_file(p, limit, &o, q, dry))).collect();
        for (p, r) in done {
            match r {
                Ok(o) => {
                    failed += (o.after.0 >= limit) as usize;
                    outcome_lines(out, p, &o, &dupes, quiet)?;
                }
                Err(e) => {
                    failed += 1;
                    writeln!(out, "error: {}: {e}", p.display())?;
                }
            }
        }
    }
    if failed > 0 {
        bail!("{failed} file{} could not be fixed", if failed == 1 { "" } else { "s" });
    }
    Ok(())
}

fn budget_cmd(out: &mut impl Write, a: &BudgetArgs, quiet: bool) -> Result<()> {
    if a.restore {
        // Every original kept for any file under the folder, resource or not, wherever this
        // or an earlier version kept it.
        if !a.dir.is_dir() {
            bail!("{} is not a folder", a.dir.display());
        }
        let done = compress::restore_all(&a.dir).map_err(anyhow::Error::msg)?;
        for p in &done {
            writeln!(out, "restored {}", p.display())?;
        }
        let n = done.len();
        writeln!(out, "{n} file{} restored", if n == 1 { "" } else { "s" })?;
        return Ok(());
    }
    let ws = open(&a.dir)?;
    let limits = budget::Limits {
        physical: a.limit_mib << 20,
        virtual_: a.limit_mib << 20,
        textures: !a.no_textures,
        audit: !a.no_audit,
        ..Default::default()
    };
    if a.fix || a.fix_textures || a.restore {
        budget_fix(out, &ws, a, quiet)?;
        if a.restore || a.dry_run {
            return Ok(());
        }
        writeln!(out, "\n== check after fixing")?;
    }
    let mut found = budget::check(&ws, &limits);
    found.sort_by_key(|f| (std::cmp::Reverse(f.severity), f.kind));
    let mut errors = 0;
    let mut last = None;
    for f in &found {
        errors += (f.severity == Severity::Error) as usize;
        let r = &ws.resources[f.resource].name;
        if a.json {
            write!(
                out,
                "{{\"severity\":\"{}\",\"kind\":\"{}\",\"resource\":",
                f.severity.label(),
                f.kind.label()
            )?;
            json::string(out, r)?;
            write!(out, ",\"path\":")?;
            json::string(out, &f.path.to_string_lossy())?;
            if let Some(t) = &f.texture {
                write!(out, ",\"texture\":")?;
                json::string(out, t)?;
            }
            write!(out, ",\"message\":")?;
            json::string(out, &f.message)?;
            writeln!(out, "}}")?;
        } else {
            if last != Some(f.kind) {
                last = Some(f.kind);
                let n = found.iter().filter(|x| x.kind == f.kind).count();
                writeln!(out, "\n== {} ({n})", f.kind.label())?;
                if !quiet {
                    wrap(out, f.kind.detail())?;
                }
            }
            let tex = f.texture.as_deref().map(|t| format!(" [{t}]")).unwrap_or_default();
            writeln!(out, "{}: {r}{tex}: {}", f.severity.label(), f.message)?;
            if a.plan && f.kind == budget::Kind::Oversized {
                plan_lines(out, &f.path, limits.physical)?;
            }
        }
    }
    if !a.json {
        let h = budget::header_summary(&ws, limits.physical);
        writeln!(
            out,
            "\n{} resource files: {} over physical, {} over virtual, {} empty and {} escrowed \
             (skipped)",
            h.files, h.over_physical, h.over_virtual, h.empty, h.escrowed
        )?;
        writeln!(out, "{} findings, {errors} over budget or broken", found.len())?;
    }
    if errors > 0 {
        bail!("{errors} streaming budget error{}", if errors == 1 { "" } else { "s" });
    }
    Ok(())
}

fn scan_cmd(out: &mut impl Write, a: &ScanArgs, quiet: bool) -> Result<()> {
    let ws = open(&a.dir)?;
    let found = scan::scan(&ws, &|_| None, &scan::Options { distance: a.distance, angle: a.angle });
    let mut last = None;
    for f in &found {
        if a.json {
            write!(out, "{{\"kind\":\"{}\",\"message\":", f.kind.label())?;
            json::string(out, &f.message)?;
            write!(out, ",\"at\":[")?;
            for (k, l) in f.at.iter().enumerate() {
                if k > 0 {
                    write!(out, ",")?;
                }
                write!(out, "{{\"resource\":")?;
                json::string(out, &ws.resources[l.resource].name)?;
                write!(out, ",\"path\":")?;
                json::string(out, &l.path.to_string_lossy())?;
                if let Some(e) = l.entity {
                    write!(out, ",\"entity\":{e}")?;
                }
                write!(out, "}}")?;
            }
            writeln!(out, "]}}")?;
        } else {
            if last != Some(f.kind) {
                last = Some(f.kind);
                let n = found.iter().filter(|x| x.kind == f.kind).count();
                writeln!(out, "\n== {} ({n})", f.kind.label())?;
                if !quiet {
                    wrap(out, f.kind.detail())?;
                }
            }
            writeln!(out, "{}", f.message)?;
            if f.kind == scan::Kind::StackedEntities {
                for l in &f.at {
                    writeln!(out, "    {} #{}", l.path.display(), l.entity.unwrap_or(0))?;
                }
            }
        }
    }
    if a.fix {
        for (path, del) in scan::in_file_fixes(&found) {
            let bytes = std::fs::read(&path)?;
            let r =
                mapmod::remove_entities(&bytes, &del, &[], false).map_err(anyhow::Error::msg)?;
            let mut bak = path.clone().into_os_string();
            bak.push(".bak");
            std::fs::write(&bak, &bytes)?;
            std::fs::write(&path, &r.bytes)?;
            writeln!(
                out,
                "{}: removed {} stacked entit{}",
                path.display(),
                r.entities,
                if r.entities == 1 { "y" } else { "ies" }
            )?;
        }
    } else if !a.json {
        writeln!(out, "{} findings", found.len())?;
    }
    Ok(())
}

fn addons_cmd(ctx: &Ctx, out: &mut impl Write, a: &AddonArgs, quiet: bool) -> Result<()> {
    let ws = open(&a.dir)?;
    let fs = if a.game {
        Some(athanor_game::GameFs::open(&ctx.game_dir()?, ctx.keys()?.clone(), false)?)
    } else {
        None
    };
    let defs = addon::Defs::read(&ws);
    let lookup = |stem: &str, ext: &str| {
        fs.as_ref().is_some_and(|fs| {
            fs.find(
                athanor_crypto::hash::joaat_lower(stem.as_bytes()),
                athanor_game::FileKind::from_ext(ext.as_bytes()),
            )
            .is_some()
        })
    };
    let game: Option<addon::GameLookup<'_>> = fs.as_ref().map(|_| &lookup as addon::GameLookup<'_>);
    let found = addon::check(&ws, &defs, game);
    let keep = |k: addon::Kind| match a.only.as_deref() {
        Some("vehicles") => !k.is_weapon(),
        Some("weapons") => !k.is_vehicle(),
        _ => true,
    };
    let shown: Vec<&addon::Finding> = found
        .iter()
        .filter(|f| keep(f.kind) && !(a.problems && f.severity == Severity::Info))
        .collect();
    let errors = shown.iter().filter(|f| f.severity == Severity::Error).count();
    if a.json {
        for f in &shown {
            write!(
                out,
                "{{\"severity\":\"{}\",\"kind\":\"{}\",\"message\":",
                f.severity.label(),
                f.kind.label()
            )?;
            json::string(out, &f.message)?;
            write!(out, ",\"at\":[")?;
            for (k, l) in f.at.iter().enumerate() {
                if k > 0 {
                    write!(out, ",")?;
                }
                write!(out, "{{\"resource\":")?;
                json::string(out, &ws.resources[l.resource].name)?;
                write!(out, ",\"path\":")?;
                json::string(out, &l.path.to_string_lossy())?;
                if l.line > 0 {
                    write!(out, ",\"line\":{}", l.line)?;
                }
                write!(out, "}}")?;
            }
            writeln!(out, "]}}")?;
        }
    } else {
        if a.list {
            let vehicles = a.only.as_deref() != Some("weapons");
            let weapons = a.only.as_deref() != Some("vehicles");
            for (ri, r) in ws.resources.iter().enumerate().filter(|(_, r)| r.enabled) {
                let vs: Vec<&addon::VehicleDef> =
                    defs.vehicles.iter().filter(|v| v.at.resource == ri && vehicles).collect();
                let ws_: Vec<&addon::WeaponDef> =
                    defs.weapons.iter().filter(|w| w.at.resource == ri && weapons).collect();
                if vs.is_empty() && ws_.is_empty() {
                    continue;
                }
                writeln!(out, "{}", r.label())?;
                for v in vs {
                    writeln!(
                        out,
                        "  vehicle {:<20} handling {:<16} class {}",
                        v.model, v.handling, v.class
                    )?;
                }
                for w in ws_ {
                    writeln!(
                        out,
                        "  weapon  {:<28} model {:<20} {} components",
                        w.name,
                        w.model,
                        w.components.len()
                    )?;
                }
            }
            writeln!(out)?;
        }
        let mut last = None;
        for f in &shown {
            if last != Some(f.kind) {
                last = Some(f.kind);
                let n = shown.iter().filter(|x| x.kind == f.kind).count();
                writeln!(out, "\n== {} ({n})", f.kind.label())?;
                if !quiet {
                    wrap(out, f.kind.detail())?;
                }
            }
            writeln!(out, "{}: {}", f.severity.label(), f.message)?;
            for l in &f.at {
                if l.line > 0 {
                    writeln!(out, "    {}:{}", l.path.display(), l.line)?;
                } else {
                    writeln!(out, "    {}", l.path.display())?;
                }
            }
        }
        writeln!(
            out,
            "\n{} data files, {} vehicles, {} handlings, {} mod kits, {} weapons, {} components; \
             {} findings, {errors} errors{}",
            defs.files.len(),
            defs.vehicles.len(),
            defs.handling.len(),
            defs.kits.len(),
            defs.weapons.len(),
            defs.components.len(),
            shown.len(),
            if fs.is_none() {
                " (without the game: pass --game to rule out stock models)"
            } else {
                ""
            }
        )?;
    }
    if errors > 0 {
        bail!("{errors} vehicle or weapon pack error{}", if errors == 1 { "" } else { "s" });
    }
    Ok(())
}

/// A map file's RSC7 bytes and name, loose or from the game's archives.
fn ymap_bytes(ctx: &Ctx, path: &str) -> Result<(Vec<u8>, String)> {
    let p = Path::new(path);
    if p.is_file() {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return Ok((std::fs::read(p)?, name));
    }
    let (res, name) = crate::formats::load(ctx, path)?;
    Ok((res.to_file(9), name))
}

fn remove(ctx: &Ctx, out: &mut impl Write, a: &RemoveArgs) -> Result<()> {
    let (bytes, name) = ymap_bytes(ctx, &a.ymap)?;
    let ents = scan::read_entities(&bytes).context("not a map file")?;
    let removed: Vec<mapmod::Bounds> = a
        .index
        .iter()
        .filter_map(|&i| ents.get(i))
        .map(|e| mapmod::Bounds::around(e.1, a.radius))
        .collect();
    let r = mapmod::remove_entities(&bytes, &a.index, &removed, !a.keep_occlusion)
        .map_err(anyhow::Error::msg)?;
    let dest = a.out.clone().unwrap_or_else(|| PathBuf::from(&name));
    std::fs::write(&dest, &r.bytes).with_context(|| format!("writing {}", dest.display()))?;
    writeln!(
        out,
        "{}: removed {} entities, {} box occluders, {} occlusion meshes",
        dest.display(),
        r.entities,
        r.box_occluders,
        r.occlude_models
    )?;
    if !r.lod_parents.is_empty() {
        writeln!(
            out,
            "Their LOD parents (indices {:?} in the parent map file) still draw at range.",
            r.lod_parents
        )?;
    }
    writeln!(out, "Stream it from a resource's stream/ folder to replace the game's {name}.")?;
    Ok(())
}

fn hash_arg(s: &str) -> Result<u32> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("hash_")) {
        Some(h) => u32::from_str_radix(h, 16).with_context(|| format!("bad hash {s}")),
        None => Ok(athanor_crypto::hash::joaat_lower(s.as_bytes())),
    }
}

fn mlo(ctx: &Ctx, out: &mut impl Write, a: &MloArgs) -> Result<()> {
    let (bytes, name) = ymap_bytes(ctx, &a.ymap)?;
    let list = mapmod::mlo_instances(&bytes).map_err(anyhow::Error::msg)?;
    let Some(index) = a.entity else {
        for m in &list {
            let sets: Vec<String> = m.default_sets.iter().map(|h| format!("0x{h:08X}")).collect();
            writeln!(
                out,
                "#{:<4} 0x{:08X} at {:.2}, {:.2}, {:.2}  group {} floor {}  sets [{}]",
                m.index,
                m.archetype,
                m.position[0],
                m.position[1],
                m.position[2],
                m.group,
                m.floor,
                sets.join(", ")
            )?;
        }
        writeln!(out, "{} interior instances", list.len())?;
        return Ok(());
    };
    let cur = list
        .iter()
        .find(|m| m.index == index)
        .with_context(|| format!("entity {index} is not an interior instance"))?;
    let sets = match &a.sets {
        Some(v) => {
            v.iter().filter(|s| !s.is_empty()).map(|s| hash_arg(s)).collect::<Result<Vec<_>>>()?
        }
        None => cur.default_sets.clone(),
    };
    let bytes = mapmod::set_mlo_instance(
        &bytes,
        index,
        a.group.unwrap_or(cur.group),
        a.floor.unwrap_or(cur.floor),
        &sets,
    )
    .map_err(anyhow::Error::msg)?;
    let dest = a.out.clone().unwrap_or_else(|| PathBuf::from(&name));
    std::fs::write(&dest, bytes)?;
    writeln!(out, "{}: interior #{index} updated", dest.display())?;
    Ok(())
}
