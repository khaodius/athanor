//! `ath navmesh` and `ath scenario`: nav mesh cells (`.ynv`) shown, checked, converted to and
//! from CodeWalker's XML and rebuilt; scenario regions (`.ymt`) shown, checked, moved and
//! written again, as CodeWalker's project window saves them.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use athanor_formats::Resource;
use athanor_formats::meta::Meta;
use athanor_formats::meta_write::Schema;
use athanor_formats::navmesh::{self as nav, NavMesh};
use athanor_world::scenarios::{self as sc, ScenarioRegion, ScenarioTypes};
use clap::Subcommand;

use crate::vfs::Ctx;

#[derive(Debug, Subcommand)]
pub enum NavCommand {
    /// A cell's area, box, polygon, point and portal counts, and the cells it links to.
    Show {
        /// A .ynv: a loose file or an archive path.
        path: String,
        #[arg(long)]
        json: bool,
    },
    /// Report what the game would trip on: corners outside the box, sides leading to
    /// polygons past a cell's end, portals to missing polygons. Exits with 1 when anything is
    /// found.
    Check { path: String },
    /// Write a cell as CodeWalker's XML.
    ExportXml {
        path: String,
        /// The XML file; the cell's name with .xml when not given.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Build a .ynv from CodeWalker's XML.
    ImportXml {
        xml: PathBuf,
        /// The .ynv file; named as the game names the cell, beside the XML, when not given.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Write a cell again as CodeWalker's builder lays one out (joined corners, sector tree
    /// and polygon boxes rebuilt, the box's height fitted to what it holds).
    Rebuild {
        file: PathBuf,
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// The cell holding a world position: its area id and file name.
    Cell {
        #[arg(allow_hyphen_values = true)]
        x: f32,
        #[arg(allow_hyphen_values = true)]
        y: f32,
    },
}

#[derive(Debug, Subcommand)]
pub enum ScenarioCommand {
    /// A region's points by type, clusters, chains and box.
    Show {
        /// A scenario .ymt: a loose file or an archive path.
        path: String,
        /// Every point, node and edge, not just the totals.
        #[arg(short, long)]
        all: bool,
        /// Open the game to name scenario types and model sets.
        #[arg(long)]
        names: bool,
        #[arg(long)]
        json: bool,
    },
    /// Report what the game would trip on: hours past 24, edges to missing nodes, empty
    /// chains, cluster points outside their sphere, too many names for a look-up. Exits with
    /// 1 when anything is found.
    Check { path: String },
    /// Move every point, chain node and cluster of a region by an offset.
    Move {
        file: PathBuf,
        /// X, Y and Z in metres, comma separated.
        #[arg(long, value_delimiter = ',', allow_hyphen_values = true, num_args = 3)]
        by: Vec<f32>,
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Do not open the game for structure infos and scenario types.
        #[arg(long)]
        no_game: bool,
    },
    /// Write a region again as the editor saves it: look-ups rebuilt from the points, points
    /// sorted into the accel grid, chain flags set from the edges.
    Rebuild {
        file: PathBuf,
        #[arg(short, long)]
        out: Option<PathBuf>,
        #[arg(long)]
        no_game: bool,
    },
}

pub fn run_nav(ctx: &Ctx, c: NavCommand) -> Result<()> {
    match c {
        NavCommand::Show { path, json } => nav_show(ctx, &path, json),
        NavCommand::Check { path } => nav_check(ctx, &path),
        NavCommand::ExportXml { path, out } => {
            let (m, name) = load_nav(ctx, &path)?;
            let out = out.unwrap_or_else(|| PathBuf::from(format!("{name}.xml")));
            std::fs::write(&out, athanor_world::navmesh::to_xml(&m))
                .with_context(|| format!("writing {}", out.display()))?;
            println!("wrote {}", out.display());
            Ok(())
        }
        NavCommand::ImportXml { xml, out } => {
            let text = std::fs::read_to_string(&xml)
                .with_context(|| format!("reading {}", xml.display()))?;
            let mut m = athanor_world::navmesh::from_xml(&text)
                .map_err(|e| anyhow::anyhow!("{}: {e}", xml.display()))?;
            let out = out.unwrap_or_else(|| {
                let name = if m.is_vehicle() {
                    xml.with_extension("ynv")
                        .file_name()
                        .map_or_else(|| "vehicle.ynv".into(), |n| n.to_string_lossy().into_owned())
                } else {
                    nav::file_name(m.area)
                };
                xml.with_file_name(name)
            });
            write_nav(&mut m, &out)
        }
        NavCommand::Rebuild { file, out } => {
            let (mut m, _) = load_nav(ctx, &file.to_string_lossy())?;
            write_nav(&mut m, out.as_deref().unwrap_or(&file))
        }
        NavCommand::Cell { x, y } => {
            let (cx, cy) = nav::cell_at(x, y);
            let a = nav::area_of(cx, cy);
            let m = nav::cell_min(a);
            println!(
                "area {a} (cell {cx}, {cy}): {}  x {}..{}  y {}..{}",
                nav::file_name(a),
                m[0],
                m[0] + nav::CELL_SIZE,
                m[1],
                m[1] + nav::CELL_SIZE
            );
            Ok(())
        }
    }
}

fn load_nav(ctx: &Ctx, path: &str) -> Result<(NavMesh, String)> {
    let (res, name) = crate::formats::load(ctx, path)?;
    let stem = name.trim_end_matches(".ynv").to_string();
    Ok((NavMesh::from_ynv(&res), stem))
}

fn write_nav(m: &mut NavMesh, out: &Path) -> Result<()> {
    m.update_content_flags();
    if m.out_of_box() > 0 {
        m.fit_height();
    }
    let out_box = m.out_of_box();
    std::fs::write(out, m.write_ynv()).with_context(|| format!("writing {}", out.display()))?;
    println!(
        "wrote {}: {} polygons, {} points, {} portals",
        out.display(),
        m.polys.len(),
        m.points.len(),
        m.portals.len()
    );
    if out_box > 0 {
        eprintln!(
            "warning: {out_box} corners, points or portal ends lie outside the cell's 150 m \
             square and were pulled to its edge; split polygons that cross a cell edge"
        );
    }
    Ok(())
}

/// The cells a mesh's sides lead into, with how many sides lead to each.
fn linked_cells(m: &NavMesh) -> BTreeMap<u16, usize> {
    let mut out = BTreeMap::new();
    for e in &m.edges {
        if e.area[0] != nav::NONE && u32::from(e.area[0]) != m.area {
            *out.entry(e.area[0]).or_default() += 1;
        }
    }
    out
}

fn nav_show(ctx: &Ctx, path: &str, as_json: bool) -> Result<()> {
    let (m, name) = load_nav(ctx, path)?;
    let links = linked_cells(&m);
    let mut kinds: BTreeMap<u8, usize> = BTreeMap::new();
    for p in &m.portals {
        *kinds.entry(p.kind).or_default() += 1;
    }
    let mut o = String::new();
    if as_json {
        let links: Vec<String> = links.iter().map(|(a, n)| format!("[{a},{n}]")).collect();
        let _ = writeln!(
            o,
            "{{\"name\":\"{name}\",\"area\":{},\"vehicle\":{},\"content_flags\":{},\"version\":{},\"min\":{:?},\"max\":{:?},\"vertices\":{},\"polygons\":{},\"points\":{},\"portals\":{},\"linked_cells\":[{}]}}",
            m.area,
            m.is_vehicle(),
            m.content_flags,
            m.version,
            m.min,
            m.max,
            m.vertices.len(),
            m.polys.len(),
            m.points.len(),
            m.portals.len(),
            links.join(",")
        );
    } else {
        let _ = writeln!(o, "{name}");
        if m.is_vehicle() {
            let _ = writeln!(o, "  vehicle nav mesh");
        } else {
            let _ = writeln!(o, "  area      {} (cell {}, {})", m.area, m.area % 100, m.area / 100);
        }
        let _ = writeln!(o, "  flags     {:#x}  version {}", m.content_flags, m.version);
        let _ = writeln!(o, "  box       {:?} .. {:?}", m.min, m.max);
        let _ = writeln!(o, "  vertices  {}", m.vertices.len());
        let _ = writeln!(o, "  polygons  {}", m.polys.len());
        let _ = writeln!(o, "  points    {}", m.points.len());
        let _ = writeln!(o, "  portals   {}", m.portals.len());
        for (k, n) in &kinds {
            let _ = writeln!(o, "    type {k}: {n}");
        }
        for (a, n) in &links {
            let _ = writeln!(o, "  links to  {} ({} sides)", nav::file_name(u32::from(*a)), n);
        }
    }
    io::stdout().write_all(o.as_bytes())?;
    Ok(())
}

fn nav_check(ctx: &Ctx, path: &str) -> Result<()> {
    let (m, name) = load_nav(ctx, path)?;
    let mut found = Vec::new();
    let out = m.out_of_box();
    if out > 0 {
        found.push(format!("{out} corners, points or portal ends lie outside the box"));
    }
    for (i, p) in m.polys.iter().enumerate() {
        if p.index_count < 3 {
            found.push(format!("polygon {i} has {} corners", p.index_count));
        }
        if m.poly_range(p).end > m.indices.len() {
            found.push(format!("polygon {i}'s corners run past the corner list"));
        }
    }
    let area = m.area as u16;
    for (k, e) in m.edges.iter().enumerate() {
        if e.area[0] == area && e.poly[0] != nav::NONE && e.poly[0] as usize >= m.polys.len() {
            found.push(format!("side {k} leads to polygon {} past the end", e.poly[0]));
        }
    }
    for (i, p) in m.portals.iter().enumerate() {
        let n = m.polys.len() as u16;
        if p.poly_from >= n || p.poly_to >= n {
            found.push(format!(
                "portal {i} joins polygons {} and {}, past the end ({n})",
                p.poly_from, p.poly_to
            ));
        }
    }
    report(&name, found)
}

fn report(name: &str, found: Vec<String>) -> Result<()> {
    let mut o = io::stdout().lock();
    if found.is_empty() {
        writeln!(o, "{name}: no problems found")?;
        return Ok(o.flush()?);
    }
    for f in &found {
        writeln!(o, "{name}: {f}")?;
    }
    o.flush()?;
    std::process::exit(1);
}

pub fn run_scenario(ctx: &Ctx, c: ScenarioCommand) -> Result<()> {
    match c {
        ScenarioCommand::Show { path, all, names, json } => sc_show(ctx, &path, all, names, json),
        ScenarioCommand::Check { path } => sc_check(ctx, &path),
        ScenarioCommand::Move { file, by, out, no_game } => {
            let [x, y, z] = by[..] else { bail!("--by takes three numbers: x,y,z") };
            sc_rewrite(ctx, &file, out.as_deref(), no_game, |r| {
                let add = |p: &mut [f32; 3]| {
                    p[0] += x;
                    p[1] += y;
                    p[2] += z;
                };
                r.points.iter_mut().for_each(|p| add(&mut p.position));
                r.nodes.iter_mut().for_each(|n| add(&mut n.position));
                for c in &mut r.clusters {
                    let mut p = [c.sphere[0], c.sphere[1], c.sphere[2]];
                    add(&mut p);
                    c.sphere[..3].copy_from_slice(&p);
                }
                r.update_bounds();
            })
        }
        ScenarioCommand::Rebuild { file, out, no_game } => {
            sc_rewrite(ctx, &file, out.as_deref(), no_game, ScenarioRegion::update_chain_flags)
        }
    }
}

fn load_region(ctx: &Ctx, path: &str) -> Result<(Resource<'static>, ScenarioRegion)> {
    let (res, name) = crate::formats::load(ctx, path)?;
    let r = sc::parse_region(&res, name, None)
        .with_context(|| format!("{path} is not a scenario region (CScenarioPointRegion)"))?;
    Ok((res, r))
}

fn sc_show(ctx: &Ctx, path: &str, all: bool, names: bool, as_json: bool) -> Result<()> {
    let (_, r) = load_region(ctx, path)?;
    let mut lookup: athanor_game::HashMap<u32, String> = Default::default();
    if names {
        let fs = athanor_game::GameFs::open(&ctx.game_dir()?, ctx.keys()?.clone(), false)?;
        let t = ScenarioTypes::load(&fs);
        for n in t.types.iter().map(|t| &t.0).chain(&t.ped_sets).chain(&t.vehicle_sets) {
            lookup.insert(athanor_crypto::hash::joaat_lower(n.as_bytes()), n.clone());
        }
    }
    lookup.insert(sc::NONE_HASH, "none".into());
    let h = |v: u32| lookup.get(&v).cloned().unwrap_or_else(|| format!("{v:#010x}"));
    let mut by_type: BTreeMap<String, usize> = BTreeMap::new();
    for p in &r.points {
        *by_type.entry(h(p.kind)).or_default() += 1;
    }
    let own = r.points.iter().filter(|p| p.cluster.is_none()).count();
    let mut o = String::new();
    if as_json {
        let types: Vec<String> = by_type.iter().map(|(k, n)| format!("[{},{n}]", js(k))).collect();
        let _ = write!(
            o,
            "{{\"file\":{},\"version\":{},\"min\":{:?},\"max\":{:?},\"points\":{own},\"clusters\":{},\"cluster_points\":{},\"nodes\":{},\"edges\":{},\"chains\":{},\"types\":[{}]",
            js(&r.file),
            r.version,
            r.min,
            r.max,
            r.clusters.len(),
            r.points.len() - own,
            r.nodes.len(),
            r.edges.len(),
            r.chains.len(),
            types.join(",")
        );
        if all {
            let pts: Vec<String> = r
                .points
                .iter()
                .map(|p| {
                    format!(
                        "{{\"position\":{:?},\"heading\":{},\"type\":{},\"model_set\":{},\"hours\":[{},{}],\"flags\":{},\"cluster\":{}}}",
                        p.position,
                        p.heading,
                        js(&h(p.kind)),
                        js(&h(p.model_set)),
                        p.start_hour,
                        p.end_hour,
                        p.flags,
                        p.cluster.map_or_else(|| "null".into(), |c| c.to_string())
                    )
                })
                .collect();
            let _ = write!(o, ",\"point_list\":[{}]", pts.join(","));
        }
        o.push_str("}\n");
    } else {
        let _ = writeln!(o, "{} (version {})", r.file, r.version);
        let _ = writeln!(o, "  box       {:?} .. {:?}", r.min, r.max);
        let _ = writeln!(o, "  points    {own}");
        let _ = writeln!(o, "  clusters  {} ({} points)", r.clusters.len(), r.points.len() - own);
        let _ = writeln!(
            o,
            "  chains    {} ({} nodes, {} edges)",
            r.chains.len(),
            r.nodes.len(),
            r.edges.len()
        );
        for (k, n) in &by_type {
            let _ = writeln!(o, "    {k:<48} {n}");
        }
        if all {
            for (i, p) in r.points.iter().enumerate() {
                let _ = writeln!(
                    o,
                    "  point {i:>4} {:>10.3} {:>10.3} {:>8.3}  {:>6.1}°  {}  set {}  {:02}-{:02}h  flags {:#x}{}",
                    p.position[0],
                    p.position[1],
                    p.position[2],
                    p.heading.to_degrees(),
                    h(p.kind),
                    h(p.model_set),
                    p.start_hour,
                    p.end_hour,
                    p.flags,
                    p.cluster.map_or_else(String::new, |c| format!("  cluster {c}"))
                );
            }
            for (i, e) in r.edges.iter().enumerate() {
                let name = |names: &[&str], v: u8| {
                    names.get(v as usize).map_or_else(|| v.to_string(), |s| s.to_string())
                };
                let _ = writeln!(
                    o,
                    "  edge  {i:>4} node {} -> {}  {}  {}  {}",
                    e.from,
                    e.to,
                    name(&sc::EDGE_ACTIONS, e.action),
                    name(&sc::NAV_MODES, e.nav_mode),
                    name(&sc::NAV_SPEEDS, e.nav_speed)
                );
            }
        }
    }
    io::stdout().write_all(o.as_bytes())?;
    Ok(())
}

fn js(s: &str) -> String {
    let mut v = Vec::new();
    let _ = crate::json::string(&mut v, s);
    String::from_utf8(v).unwrap_or_default()
}

fn sc_check(ctx: &Ctx, path: &str) -> Result<()> {
    let (_, r) = load_region(ctx, path)?;
    let mut found = Vec::new();
    for (i, p) in r.points.iter().enumerate() {
        if p.start_hour > 24 || p.end_hour > 24 {
            found.push(format!("point {i}: hours {}-{} run past 24", p.start_hour, p.end_hour));
        }
        if let Some(c) = p.cluster {
            match r.clusters.get(c as usize) {
                None => found.push(format!("point {i}: cluster {c} does not exist")),
                Some(cl) => {
                    let d = (0..3).map(|k| (p.position[k] - cl.sphere[k]).powi(2)).sum::<f32>();
                    if d.sqrt() > cl.sphere[3] + 0.01 {
                        found.push(format!(
                            "point {i}: {:.1} m from cluster {c}'s centre, outside its {:.1} m \
                             sphere",
                            d.sqrt(),
                            cl.sphere[3]
                        ));
                    }
                }
            }
        }
    }
    let n = r.nodes.len() as u16;
    for (i, e) in r.edges.iter().enumerate() {
        if e.from >= n || e.to >= n {
            found.push(format!("edge {i}: node {} -> {} past the end ({n})", e.from, e.to));
        }
    }
    for (i, c) in r.chains.iter().enumerate() {
        if c.edges.is_empty() {
            found.push(format!("chain {i} has no edges"));
        }
        for &e in &c.edges {
            if e as usize >= r.edges.len() {
                found.push(format!("chain {i}: edge {e} past the end ({})", r.edges.len()));
            }
        }
    }
    for (i, nd) in r.nodes.iter().enumerate() {
        if !r.points.iter().any(|p| (0..3).all(|k| (p.position[k] - nd.position[k]).abs() < 0.01)) {
            found.push(format!(
                "node {i}: no scenario point at its place (CodeWalker keeps one under each node)"
            ));
        }
    }
    // The look-ups are indexed by a byte; more names than that cannot be written.
    let count = |f: fn(&sc::ScenarioPoint) -> u32| {
        let mut v: Vec<u32> = r.points.iter().map(f).collect();
        v.sort_unstable();
        v.dedup();
        v.len()
    };
    for (what, n) in [
        ("scenario types", count(|p| p.kind)),
        ("model sets", count(|p| p.model_set)),
        ("interiors", count(|p| p.interior)),
        ("required maps", count(|p| p.required_map)),
    ] {
        if n > 255 {
            found.push(format!("{n} different {what}: a region holds 255 at most; split it"));
        }
    }
    report(&r.file, found)
}

/// Reads a loose region, changes it, and writes it whole.
fn sc_rewrite(
    ctx: &Ctx,
    file: &Path,
    out: Option<&Path>,
    no_game: bool,
    f: impl FnOnce(&mut ScenarioRegion),
) -> Result<()> {
    let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let res = Resource::from_file(&bytes)?;
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut schema = Schema::default();
    schema.absorb(&Meta::new(&res));
    let mut types = None;
    if !no_game {
        let fs = athanor_game::GameFs::open(&ctx.game_dir()?, ctx.keys()?.clone(), false)?;
        sc::gather_schema(&fs, &mut schema, Some(&res));
        types = Some(ScenarioTypes::load(&fs));
    } else if !sc::schema_ready(&schema) {
        bail!(
            "{} lacks some structure infos a region needs (chains or clusters it does not use); \
             run without --no-game so they are taken from the game's regions",
            file.display()
        );
    }
    let mut r = sc::parse_region(&res, name, types.as_ref())
        .with_context(|| format!("{} is not a scenario region", file.display()))?;
    f(&mut r);
    let data = r.write(Some(&res), &schema, types.as_ref()).map_err(|e| anyhow::anyhow!(e))?;
    let out = out.unwrap_or(file);
    std::fs::write(out, data).with_context(|| format!("writing {}", out.display()))?;
    println!(
        "wrote {}: {} points, {} clusters, {} chains",
        out.display(),
        r.points.len(),
        r.clusters.len(),
        r.chains.len()
    );
    if types.as_ref().is_none_or(|t| !t.is_loaded()) {
        eprintln!(
            "warning: scenarios.meta was not read, so vehicle model sets were kept as the file \
             had them"
        );
    }
    Ok(())
}
