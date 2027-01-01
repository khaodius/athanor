//! `ath interior`: the interiors (MLO archetypes) of a `.ytyp`: their rooms, portals and entity
//! sets listed and checked, room bounds fitted to their entities, and entities in no room put
//! into the room they stand in.

use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use athanor_crypto::hash::joaat;
use athanor_formats::Resource;
use athanor_formats::map::MapTypes;
use athanor_formats::map_write::{YtypChanges, write_ytyp};
use athanor_formats::meta::Meta;
use athanor_formats::meta_write::Schema;
use athanor_formats::mlo::{MloContents, Place};
use clap::{Args, Subcommand};

use crate::json;
use crate::vfs::Ctx;

#[derive(Debug, Subcommand)]
pub enum InteriorCommand {
    /// List each interior's rooms, portals and entity sets.
    Show {
        /// A .ytyp: a loose file or an archive path.
        path: String,
        /// Only this interior archetype.
        #[arg(short, long)]
        archetype: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Report what the game would trip on: references past the lists' ends, portals to rooms
    /// that do not exist, entities in no room. Exits with 1 when anything is found.
    Check {
        path: String,
        #[arg(short, long)]
        archetype: Option<String>,
    },
    /// Fit each room's bounds around its entities and the interior's around its rooms, as the
    /// editor's Fit room bounds does. Model bounds come from the game and the --types files.
    FitBounds(EditArgs),
    /// Put each entity in no room or portal into the room its position is in (the smallest
    /// room holding it, else the limbo), and set every room's portal count.
    Attach(EditArgs),
}

#[derive(Debug, Args)]
pub struct EditArgs {
    /// A loose .ytyp file.
    pub file: PathBuf,
    /// Only this interior archetype.
    #[arg(short, long)]
    pub archetype: Option<String>,
    /// Write here instead of over the file.
    #[arg(short, long)]
    pub out: Option<PathBuf>,
    /// More .ytyp files whose archetypes' bounds to use (a resource's own props).
    #[arg(long, value_delimiter = ',')]
    pub types: Vec<PathBuf>,
    /// Do not open the game for model bounds; only this file's and --types archetypes.
    #[arg(long)]
    pub no_game: bool,
}

pub fn run(ctx: &Ctx, c: InteriorCommand) -> Result<()> {
    match c {
        InteriorCommand::Show { path, archetype, json } => show(ctx, &path, archetype, json),
        InteriorCommand::Check { path, archetype } => check(ctx, &path, archetype),
        InteriorCommand::FitBounds(a) => edit(ctx, &a, true),
        InteriorCommand::Attach(a) => edit(ctx, &a, false),
    }
}

/// A JSON string literal.
fn js(s: &str) -> String {
    let mut v = Vec::new();
    let _ = json::string(&mut v, s);
    String::from_utf8(v).unwrap_or_default()
}

/// An archetype name or hash, as typed.
fn wanted(a: &Option<String>) -> Option<u32> {
    a.as_ref().map(|s| {
        let s = s.trim();
        s.strip_prefix("0x")
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .unwrap_or_else(|| joaat(s.to_ascii_lowercase().as_bytes()))
    })
}

fn interiors(res: &Resource<'_>, only: Option<u32>) -> Result<Vec<(usize, u32, MloContents)>> {
    let t = MapTypes::from_ytyp(res).context("not a .ytyp: its root is not CMapTypes")?;
    let v: Vec<_> = t
        .archetypes()
        .enumerate()
        .filter(|(_, a)| only.is_none_or(|n| n == a.name()))
        .filter_map(|(i, a)| a.mlo().map(|m| (i, a.name(), MloContents::read(&m))))
        .collect();
    if v.is_empty() {
        bail!("no interior archetypes{}", if only.is_some() { " of that name" } else { "" });
    }
    Ok(v)
}

fn show(ctx: &Ctx, path: &str, archetype: Option<String>, as_json: bool) -> Result<()> {
    let (res, _) = crate::formats::load(ctx, path)?;
    let mut out = String::new();
    for (_, name, c) in interiors(&res, wanted(&archetype))? {
        if as_json {
            let rooms: Vec<String> = c
                .rooms
                .iter()
                .map(|r| {
                    format!(
                        "{{\"name\":{},\"bb_min\":{:?},\"bb_max\":{:?},\"timecycle\":{},\"flags\":{},\"portals\":{},\"entities\":{:?}}}",
                        js(&r.name),
                        r.bb_min,
                        r.bb_max,
                        r.timecycle,
                        r.flags,
                        r.portal_count,
                        r.attached
                    )
                })
                .collect();
            let portals: Vec<String> = c
                .portals
                .iter()
                .map(|p| {
                    format!(
                        "{{\"from\":{},\"to\":{},\"flags\":{},\"corners\":{:?},\"entities\":{:?}}}",
                        p.room_from, p.room_to, p.flags, p.corners, p.attached
                    )
                })
                .collect();
            let sets: Vec<String> = c
                .sets
                .iter()
                .map(|s| {
                    format!(
                        "{{\"name\":{},\"entities\":{},\"locations\":{:?}}}",
                        s.name,
                        s.entities.len(),
                        s.locations
                    )
                })
                .collect();
            let problems: Vec<String> = c.problems().iter().map(|p| js(p)).collect();
            let _ = writeln!(
                out,
                "{{\"archetype\":{name},\"entities\":{},\"rooms\":[{}],\"portals\":[{}],\"entity_sets\":[{}],\"problems\":[{}]}}",
                c.entities.len(),
                rooms.join(","),
                portals.join(","),
                sets.join(","),
                problems.join(",")
            );
            continue;
        }
        let _ = writeln!(
            out,
            "interior {name:#010x}: {} entities, {} rooms, {} portals, {} entity sets",
            c.child_count(),
            c.rooms.len(),
            c.portals.len(),
            c.sets.len()
        );
        for (i, r) in c.rooms.iter().enumerate() {
            let _ = writeln!(
                out,
                "  room {i:>3} {:<24} {:>4} entities {:>2} portals  ({:.2}, {:.2}, {:.2}) to ({:.2}, {:.2}, {:.2})  timecycle {:#010x} flags {}",
                r.name,
                r.attached.len(),
                r.portal_count,
                r.bb_min[0],
                r.bb_min[1],
                r.bb_min[2],
                r.bb_max[0],
                r.bb_max[1],
                r.bb_max[2],
                r.timecycle,
                r.flags
            );
        }
        for (i, p) in c.portals.iter().enumerate() {
            let m = p.centre();
            let _ = writeln!(
                out,
                "  portal {i:>3} room {} to {}  {} corners around ({:.2}, {:.2}, {:.2})  {} entities  flags {}",
                p.room_from,
                p.room_to,
                p.corners.len(),
                m[0],
                m[1],
                m[2],
                p.attached.len(),
                p.flags
            );
        }
        for (i, s) in c.sets.iter().enumerate() {
            let _ = writeln!(out, "  set {i:>3} {:#010x} {} entities", s.name, s.entities.len());
        }
        for p in c.problems() {
            let _ = writeln!(out, "  problem: {p}");
        }
    }
    let mut o = io::stdout().lock();
    o.write_all(out.as_bytes())?;
    Ok(o.flush()?)
}

fn check(ctx: &Ctx, path: &str, archetype: Option<String>) -> Result<()> {
    let (res, _) = crate::formats::load(ctx, path)?;
    let mut found = 0;
    let mut o = io::stdout().lock();
    for (_, name, c) in interiors(&res, wanted(&archetype))? {
        for p in c.problems() {
            found += 1;
            writeln!(o, "{name:#010x}: {p}")?;
        }
    }
    if found > 0 {
        o.flush()?;
        std::process::exit(1);
    }
    writeln!(o, "no problems found")?;
    Ok(o.flush()?)
}

/// Archetype bounds: the game's, then the given files', then this file's own.
fn bounds_table(
    ctx: &Ctx,
    a: &EditArgs,
    own: &Resource<'_>,
) -> Result<(athanor_game::HashMap<u32, ([f32; 3], [f32; 3])>, Schema)> {
    let mut table = athanor_game::HashMap::default();
    let mut schema = Schema::default();
    if !a.no_game {
        let fs = athanor_game::GameFs::open(&ctx.game_dir()?, ctx.keys()?.clone(), false)?;
        let world = athanor_game::WorldIndex::build(&fs);
        for (h, info) in &world.archetypes {
            table.insert(*h, (info.aabb.min, info.aabb.max));
        }
        // Structure infos for rooms, portals and sets, should this file lack one.
        for (_, f) in fs.files_of(athanor_game::FileKind::Ytyp).take(2000) {
            if let Some(r) = fs.resource(f) {
                schema.absorb(&Meta::new(&r));
            }
            if athanor_formats::mlo::MLO_TYPES.iter().all(|n| schema.has(*n)) {
                break;
            }
        }
    }
    let mut add = |res: &Resource<'_>| {
        if let Some(t) = MapTypes::from_ytyp(res) {
            for a in t.archetypes() {
                let b = a.aabb();
                table.insert(a.name(), (b.min, b.max));
            }
        }
    };
    for p in &a.types {
        let bytes = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
        add(&Resource::from_file(&bytes)?);
    }
    add(own);
    Ok((table, schema))
}

fn edit(ctx: &Ctx, a: &EditArgs, fit: bool) -> Result<()> {
    let bytes = std::fs::read(&a.file).with_context(|| format!("reading {}", a.file.display()))?;
    let res = Resource::from_file(&bytes)?;
    let list = interiors(&res, wanted(&a.archetype))?;
    let (table, mut schema) = if fit {
        bounds_table(ctx, a, &res)?
    } else {
        (athanor_game::HashMap::default(), Schema::default())
    };
    schema.absorb(&Meta::new(&res));
    let mut ch = YtypChanges::default();
    let mut o = io::stdout().lock();
    for (i, name, mut c) in list {
        if fit {
            let rep = c.recompute_bounds(&|h| table.get(&h).copied());
            writeln!(o, "{name:#010x}: {} rooms' bounds fitted", rep.rooms)?;
            if !rep.missing.is_empty() {
                writeln!(
                    o,
                    "  {} archetypes with no known bounds were left out: {}",
                    rep.missing.len(),
                    rep.missing.iter().map(|h| format!("{h:#010x}")).collect::<Vec<_>>().join(", ")
                )?;
            }
        } else {
            let mut placed = vec![false; c.entities.len()];
            for k in c
                .rooms
                .iter()
                .flat_map(|r| &r.attached)
                .chain(c.portals.iter().flat_map(|p| &p.attached))
            {
                if let Some(p) = placed.get_mut(*k as usize) {
                    *p = true;
                }
            }
            let mut n = 0;
            for (k, done) in placed.into_iter().enumerate() {
                if done {
                    continue;
                }
                let Some(r) = c.room_at(c.entities[k].fields.position) else { break };
                c.move_child(k, Place::Room(r)).map_err(anyhow::Error::msg)?;
                n += 1;
            }
            c.update_portal_counts();
            writeln!(o, "{name:#010x}: {n} entities put into rooms")?;
        }
        for p in c.problems() {
            writeln!(o, "  still to fix: {p}")?;
        }
        ch.mlo_edits.push((i, c));
    }
    let out = write_ytyp(Some(&res), &schema, &ch, 0).context("the .ytyp could not be written")?;
    let path: &Path = a.out.as_deref().unwrap_or(&a.file);
    std::fs::write(path, out).with_context(|| format!("writing {}", path.display()))?;
    writeln!(o, "wrote {}", path.display())?;
    Ok(o.flush()?)
}
