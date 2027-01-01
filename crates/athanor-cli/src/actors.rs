//! `ath actors`: the peds and vehicles the game, its DLC packs and a FiveM resources folder
//! define, as the ped and vehicle viewers list them: variations, mod kits, extras, liveries,
//! colours and clips, and a check of addon models for what would keep them from showing.

use std::io::{self, BufWriter, Write};
use std::path::PathBuf;

use anyhow::{Result, bail};
use athanor_actors::ped::{anchor_label, clip_list};
use athanor_actors::vehicle::describe_kit;
use athanor_actors::{Catalog, Ped, Vehicle};
use athanor_formats::pedvar::COMPONENT_LABELS;
use athanor_game::GameFs;
use clap::{Args, Subcommand};

use crate::glob::Glob;
use crate::json;
use crate::vfs::Ctx;

#[derive(Debug, Args)]
pub struct Source {
    /// A FiveM resources folder to read addon peds and vehicles from (default: the active
    /// workspace, if one is saved).
    #[arg(long, value_name = "DIR")]
    pub fivem: Option<PathBuf>,
    /// Do not open the game: FiveM resources only.
    #[arg(long)]
    pub no_game: bool,
}

#[derive(Debug, Subcommand)]
pub enum ActorsCommand {
    /// List the peds.
    Peds {
        #[command(flatten)]
        src: Source,
        /// Only names matching this glob (* and ?), any case.
        #[arg(short, long)]
        filter: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List the vehicles.
    Vehicles {
        #[command(flatten)]
        src: Source,
        #[arg(short, long)]
        filter: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show a ped: its files, components with their drawables, alternates and textures, props.
    Ped {
        name: String,
        #[command(flatten)]
        src: Source,
    },
    /// Show a vehicle: its model files, extras, liveries, colour combinations and mod kits.
    Vehicle {
        name: String,
        #[command(flatten)]
        src: Source,
    },
    /// List the clips of a clip dictionary.
    Clips {
        dict: String,
        #[command(flatten)]
        src: Source,
    },
    /// Load every FiveM addon ped and vehicle and report what keeps any from showing:
    /// missing or escrowed files, unreadable tables, missing textures and mod models.
    Check {
        #[command(flatten)]
        src: Source,
        /// Check the game's models too, not only the FiveM resources'.
        #[arg(long)]
        all: bool,
    },
}

struct Opened {
    fs: Option<GameFs>,
    cat: Catalog,
}

fn open(ctx: &Ctx, src: &Source) -> Result<Opened> {
    let fs = if src.no_game {
        None
    } else {
        let game = ctx.game_dir()?;
        Some(GameFs::open(&game, ctx.keys()?.clone(), false)?)
    };
    let fivem = src.fivem.clone().or_else(athanor_fivem::workspace::active_root);
    if let Some(f) = &fivem
        && !f.is_dir()
    {
        bail!("{} is not a folder", f.display());
    }
    if fs.is_none() && fivem.is_none() {
        bail!("nothing to read: --no-game needs --fivem");
    }
    let cat = Catalog::build(fs.as_ref(), fivem.as_deref());
    if !ctx.quiet {
        for n in cat.notes.iter().filter(|n| n.warning) {
            eprintln!("warning: {}", n.text);
        }
    }
    Ok(Opened { fs, cat })
}

fn glob(s: &Option<String>) -> Option<Glob> {
    s.as_deref().map(|g| Glob::new(&g.to_ascii_lowercase()))
}

pub fn run(ctx: &Ctx, c: ActorsCommand) -> Result<()> {
    let out = io::stdout();
    let mut out = BufWriter::new(out.lock());
    match c {
        ActorsCommand::Peds { src, filter, json } => {
            let o = open(ctx, &src)?;
            let g = glob(&filter);
            for (p, source) in &o.cat.tables.peds {
                let name = p.name.to_ascii_lowercase();
                if g.as_ref().is_some_and(|g| !g.matches(&name)) {
                    continue;
                }
                let files = o.cat.peds.get(&athanor_crypto::hash::joaat_lower(name.as_bytes()));
                let ymt = files.is_some_and(|f| f.ymt.is_some());
                let n = files.map_or(0, |f| f.ydd.len());
                if json {
                    out.write_all(b"{\"name\":")?;
                    json::string(&mut out, &p.name)?;
                    out.write_all(b",\"source\":")?;
                    json::string(&mut out, source)?;
                    out.write_all(b",\"type\":")?;
                    json::string(&mut out, &p.ped_type)?;
                    writeln!(out, ",\"variations\":{ymt},\"component_files\":{n}}}")?;
                } else {
                    writeln!(
                        out,
                        "{:<28} {:<12} {:>4} files{}  {source}",
                        p.name,
                        p.ped_type,
                        n,
                        if ymt { "" } else { "  (no .ymt)" }
                    )?;
                }
            }
        }
        ActorsCommand::Vehicles { src, filter, json } => {
            let o = open(ctx, &src)?;
            let g = glob(&filter);
            for (v, source) in &o.cat.tables.vehicles {
                if g.as_ref().is_some_and(|g| !g.matches(&v.model.to_ascii_lowercase())) {
                    continue;
                }
                if json {
                    out.write_all(b"{\"model\":")?;
                    json::string(&mut out, &v.model)?;
                    for (k, val) in [
                        ("make", &v.make_name),
                        ("name", &v.game_name),
                        ("type", &v.kind),
                        ("class", &v.class),
                        ("txd", &v.txd),
                        ("handling", &v.handling),
                        ("source", source),
                    ] {
                        write!(out, ",\"{k}\":")?;
                        json::string(&mut out, val)?;
                    }
                    writeln!(out, "}}")?;
                } else {
                    writeln!(
                        out,
                        "{:<20} {:<12} {:<16} {:<16} {source}",
                        v.model, v.make_name, v.game_name, v.class
                    )?;
                }
            }
        }
        ActorsCommand::Ped { name, src } => {
            let o = open(ctx, &src)?;
            let Some(i) =
                o.cat.tables.peds.iter().position(|(p, _)| p.name.eq_ignore_ascii_case(&name))
            else {
                bail!("no ped named {name}");
            };
            let p = Ped::load(&o.cat, o.fs.as_ref(), i).map_err(anyhow::Error::msg)?;
            writeln!(out, "{}  ({})", p.name(), p.source)?;
            writeln!(
                out,
                "skeleton {} bones; {} drawable, {} texture, {} cloth files; clips {}",
                p.skel.len(),
                p.files.ydd.len(),
                p.files.ytd.len(),
                p.files.yld.len(),
                p.init.clip_dictionary
            )?;
            if let Some(v) = &p.info {
                for (c, comp) in v.components.iter().enumerate() {
                    if comp.drawables.is_empty() {
                        continue;
                    }
                    writeln!(out, "{} ({} drawables)", COMPONENT_LABELS[c], comp.drawables.len())?;
                    for d in &comp.drawables {
                        writeln!(
                            out,
                            "  {:<16} {} textures, {} alternates{}",
                            d.name(c, 0),
                            d.textures.len(),
                            d.alternatives,
                            if d.cloth { ", cloth" } else { "" }
                        )?;
                    }
                }
                for p in &v.props {
                    writeln!(
                        out,
                        "prop {:<14} {:<12} {} textures",
                        p.name(),
                        anchor_label(p.anchor as usize),
                        p.textures.len()
                    )?;
                }
            }
            for n in &p.notes {
                writeln!(out, "{}: {}", if n.warning { "warning" } else { "note" }, n.text)?;
            }
        }
        ActorsCommand::Vehicle { name, src } => {
            let o = open(ctx, &src)?;
            let Some(i) =
                o.cat.tables.vehicles.iter().position(|(v, _)| v.model.eq_ignore_ascii_case(&name))
            else {
                bail!("no vehicle named {name}");
            };
            let v = Vehicle::load(&o.cat, o.fs.as_ref(), i).map_err(anyhow::Error::msg)?;
            let init = &v.init;
            writeln!(out, "{}  {} {}  ({})", v.name(), init.make_name, init.game_name, v.source)?;
            writeln!(
                out,
                "type {}, class {}, txd {}, handling {}, layout {}, high detail model: {}",
                init.kind,
                init.class,
                init.txd,
                init.handling,
                init.layout,
                if v.has_hi { "yes" } else { "no" }
            )?;
            writeln!(out, "{} bones", v.skel.len())?;
            if !v.extras.is_empty() {
                let e: Vec<String> = v.extras.iter().map(|e| e.number.to_string()).collect();
                writeln!(out, "extras {}", e.join(", "))?;
            }
            if !v.liveries.is_empty() {
                let l: Vec<&str> = v.liveries.iter().map(|(n, _)| n.as_str()).collect();
                writeln!(out, "liveries {}", l.join(", "))?;
            }
            if v.conv_roof.is_some() {
                writeln!(out, "convertible roof {} {}", init.conv_roof_dict, init.conv_roof_clip)?;
            }
            let colours = &o.cat.tables.colours;
            let cname = |i: u8| colours.get(i as usize).map_or("?", |c| c.name.as_str());
            for (k, c) in v.colours.iter().enumerate() {
                writeln!(
                    out,
                    "colours {}: {} / {} / pearl {} / wheels {} / trim {} / dash {}",
                    k + 1,
                    cname(c[0]),
                    cname(c[1]),
                    cname(c[2]),
                    cname(c[3]),
                    cname(c[4]),
                    cname(c[5])
                )?;
            }
            for (k, kit) in v.kits.iter().enumerate() {
                writeln!(
                    out,
                    "kit {} {} (id {}): {}",
                    k + 1,
                    kit.label,
                    kit.id,
                    describe_kit(kit)
                )?;
                for slot in v.slots(k) {
                    for &m in &slot.mods {
                        let m = &kit.mods[m];
                        writeln!(out, "  {:<14} {} (0x{:08X})", slot.label, m.label, m.model)?;
                    }
                }
            }
            for n in &v.notes {
                writeln!(out, "{}: {}", if n.warning { "warning" } else { "note" }, n.text)?;
            }
        }
        ActorsCommand::Clips { dict, src } => {
            let o = open(ctx, &src)?;
            for c in clip_list(&o.cat, o.fs.as_ref(), &dict).map_err(anyhow::Error::msg)? {
                writeln!(out, "{:<40} {:>8.3} s", c.short_name(), c.duration)?;
            }
        }
        ActorsCommand::Check { src, all } => {
            let o = open(ctx, &src)?;
            let mut problems = 0usize;
            let addon = |s: &str| all || !s.contains(".rpf");
            for (i, (p, s)) in o.cat.tables.peds.iter().enumerate() {
                if !addon(s) {
                    continue;
                }
                match Ped::load(&o.cat, o.fs.as_ref(), i) {
                    Ok(ped) => {
                        let scene = ped.build(&o.cat, o.fs.as_ref(), &ped.default_selection());
                        for n in ped.notes.iter().chain(&scene.notes).filter(|n| n.warning) {
                            problems += 1;
                            writeln!(out, "ped {}: {}", p.name, n.text)?;
                        }
                    }
                    Err(e) => {
                        problems += 1;
                        writeln!(out, "ped {}: {e}", p.name)?;
                    }
                }
            }
            for (i, (v, s)) in o.cat.tables.vehicles.iter().enumerate() {
                if !addon(s) {
                    continue;
                }
                match Vehicle::load(&o.cat, o.fs.as_ref(), i) {
                    Ok(veh) => {
                        let scene = veh.build(&o.cat, o.fs.as_ref(), &veh.default_selection());
                        for n in veh.notes.iter().chain(&scene.notes).filter(|n| n.warning) {
                            problems += 1;
                            writeln!(out, "vehicle {}: {}", v.model, n.text)?;
                        }
                    }
                    Err(e) => {
                        problems += 1;
                        writeln!(out, "vehicle {}: {e}", v.model)?;
                    }
                }
            }
            out.flush()?;
            if problems > 0 {
                bail!("{problems} problems");
            }
            if !ctx.quiet {
                eprintln!("no problems");
            }
        }
    }
    out.flush()?;
    Ok(())
}
