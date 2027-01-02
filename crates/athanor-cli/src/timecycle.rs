//! `ath timecycle`: the game's timecycle modifiers and weather keyframes, listed, exported,
//! checked and edited, and modifier files packed as a FiveM resource.

use std::collections::HashSet;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use athanor_formats::timecycle::{
    Keyframes, Modifier, fmt_f32, parse_modifiers, variable_names, write_modifiers,
};
use athanor_game::timecycle::TimecycleFiles;
use clap::{Args, Subcommand};

use crate::glob::Glob;
use crate::json;
use crate::vfs::Ctx;

#[derive(Debug, Subcommand)]
pub enum TimecycleCommand {
    /// List the game's timecycle modifiers (the base game's, the update's and DLC packs').
    Mods {
        /// Only names matching this glob (* and ?), any case.
        #[arg(short, long)]
        filter: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show one modifier's variables, from the game or from a modifier file.
    Show {
        name: String,
        /// Read this timecycle_mods file instead of the game's.
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// List the weather types, their keyframe files and weather.xml values.
    Weathers {
        #[arg(long)]
        json: bool,
    },
    /// Show a weather's keyframes: every variable, one value per time sample.
    Keyframes {
        weather: String,
        /// GLOBAL or URBAN.
        #[arg(short, long, default_value = "GLOBAL")]
        region: String,
        /// Only variables matching this glob.
        #[arg(short, long)]
        filter: Option<String>,
    },
    /// Write game modifiers to one timecycle_mods file, to edit or ship.
    Export(ExportArgs),
    /// Write the game's timecycle files (time.xml, weather.xml, every w_*.xml and the
    /// modifier files) to a folder.
    Extract {
        #[arg(short, long, default_value = ".")]
        out: PathBuf,
    },
    /// Set (or add) a variable of a modifier in a timecycle_mods file, making the modifier
    /// when missing. One value sets both of its values.
    Set { file: PathBuf, modifier: String, var: String, value1: f32, value2: Option<f32> },
    /// Remove variables, or with no variables the whole modifier, from a timecycle_mods file.
    Unset { file: PathBuf, modifier: String, vars: Vec<String> },
    /// Check timecycle_mods and w_*.xml files: syntax, duplicate names, numMods, unknown
    /// variables (against the game's) and keyframe counts.
    Check {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Skip the checks that need the game.
        #[arg(long)]
        offline: bool,
    },
    /// Make (or update) a FiveM resource from timecycle_mods files: copies them in and writes
    /// fxmanifest.lua with their TIMECYCLEMOD_FILE entries.
    Fivem {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// The resource folder.
        #[arg(short, long)]
        out: PathBuf,
    },
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    /// Modifier names or globs.
    #[arg(required = true)]
    pub names: Vec<String>,
    #[arg(short, long)]
    pub out: PathBuf,
}

fn open(ctx: &Ctx) -> Result<TimecycleFiles> {
    let game = ctx.game_dir()?;
    let keys = ctx.keys()?.clone();
    let fs = athanor_game::GameFs::open(&game, keys, false)?;
    let tc = TimecycleFiles::load(&fs);
    if !ctx.quiet {
        for (f, e) in &tc.errors {
            eprintln!("warning: {f} did not parse: {e}");
        }
    }
    Ok(tc)
}

fn glob(s: &Option<String>) -> Option<Glob> {
    s.as_deref().map(|g| Glob::new(&g.to_ascii_lowercase()))
}

fn read_mods_file(path: &Path) -> Result<Vec<Modifier>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse_modifiers(&text)
        .with_context(|| format!("{} is not a timecycle_mods file", path.display()))
}

fn write_file(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

pub fn run(ctx: &Ctx, c: TimecycleCommand) -> Result<()> {
    let mut o = BufWriter::new(io::stdout().lock());
    match c {
        TimecycleCommand::Mods { filter, json } => {
            let tc = open(ctx)?;
            let g = glob(&filter);
            for m in &tc.modifiers {
                if g.as_ref().is_some_and(|g| !g.matches(&m.modifier.name.to_ascii_lowercase())) {
                    continue;
                }
                if json {
                    o.write_all(b"{\"name\":")?;
                    json::string(&mut o, &m.modifier.name)?;
                    write!(
                        o,
                        ",\"hash\":{},\"vars\":{},\"source\":",
                        m.modifier.hash(),
                        m.modifier.vars.len()
                    )?;
                    json::string(&mut o, &m.source)?;
                    o.write_all(b"}\n")?;
                } else {
                    writeln!(
                        o,
                        "{:<40} {:>3} vars  0x{:08X}  {}",
                        m.modifier.name,
                        m.modifier.vars.len(),
                        m.modifier.hash(),
                        m.source
                    )?;
                }
            }
        }
        TimecycleCommand::Show { name, file, json } => {
            let mods = match &file {
                Some(f) => read_mods_file(f)?,
                None => open(ctx)?.modifiers.into_iter().map(|m| m.modifier).collect(),
            };
            let Some(m) = mods.iter().find(|m| m.name.eq_ignore_ascii_case(&name)) else {
                bail!("no modifier named {name}");
            };
            if json {
                o.write_all(b"{\"name\":")?;
                json::string(&mut o, &m.name)?;
                write!(o, ",\"userFlags\":{},\"vars\":[", m.user_flags)?;
                for (i, v) in m.vars.iter().enumerate() {
                    if i > 0 {
                        o.write_all(b",")?;
                    }
                    o.write_all(b"{\"name\":")?;
                    json::string(&mut o, &v.name)?;
                    write!(
                        o,
                        ",\"value1\":{},\"value2\":{}}}",
                        fmt_f32(v.value1),
                        fmt_f32(v.value2)
                    )?;
                }
                o.write_all(b"]}\n")?;
            } else {
                writeln!(o, "{}  (userFlags {}, hash 0x{:08X})", m.name, m.user_flags, m.hash())?;
                for v in &m.vars {
                    writeln!(
                        o,
                        "  {:<48} {:>10} {:>10}",
                        v.name,
                        fmt_f32(v.value1),
                        fmt_f32(v.value2)
                    )?;
                }
            }
        }
        TimecycleCommand::Weathers { json } => {
            let tc = open(ctx)?;
            let Some(w) = &tc.weather else { bail!("weather.xml was not found") };
            for t in w.types() {
                if json {
                    o.write_all(b"{\"name\":")?;
                    json::string(&mut o, &t.name)?;
                    o.write_all(b",\"timecycle\":")?;
                    json::string(&mut o, t.timecycle_file())?;
                    o.write_all(b",\"values\":{")?;
                    for (i, (k, v)) in t.values.iter().enumerate() {
                        if i > 0 {
                            o.write_all(b",")?;
                        }
                        json::string(&mut o, k)?;
                        write!(o, ":{}", fmt_f32(*v))?;
                    }
                    o.write_all(b"}}\n")?;
                } else {
                    let pick = |k| t.value(k).map_or("-".into(), fmt_f32);
                    writeln!(
                        o,
                        "{:<12} {:<20} sun {:<5} cloud {:<5} rain {:<5} snow {:<5} lightning {:<5} wind {:<9} fog {:<5}",
                        t.name,
                        t.timecycle_file(),
                        pick("Sun"),
                        pick("Cloud"),
                        pick("Rain"),
                        pick("Snow"),
                        pick("Lightning"),
                        format!("{}-{}", pick("WindMin"), pick("WindMax")),
                        pick("Fog"),
                    )?;
                }
            }
        }
        TimecycleCommand::Keyframes { weather, region, filter } => {
            let tc = open(ctx)?;
            let Some(w) = &tc.weather else { bail!("weather.xml was not found") };
            let Some(t) = w.types().into_iter().find(|t| t.name.eq_ignore_ascii_case(&weather))
            else {
                bail!("no weather type named {weather}");
            };
            let Some(k) = tc.keyframes(t.timecycle_file()) else {
                bail!("{} was not found", t.timecycle_file());
            };
            let Some(r) = k.region(&region) else { bail!("{} has no regions", t.timecycle_file()) };
            let g = glob(&filter);
            for v in r.vars() {
                if g.as_ref().is_some_and(|g| !g.matches(&v.name.to_ascii_lowercase())) {
                    continue;
                }
                write!(o, "{:<48}", v.name)?;
                for x in &v.values {
                    write!(o, " {:>8}", fmt_f32(*x))?;
                }
                writeln!(o)?;
            }
        }
        TimecycleCommand::Export(a) => {
            let tc = open(ctx)?;
            let globs: Vec<Glob> =
                a.names.iter().map(|n| Glob::new(&n.to_ascii_lowercase())).collect();
            let picked: Vec<&Modifier> = tc
                .modifiers
                .iter()
                .map(|m| &m.modifier)
                .filter(|m| globs.iter().any(|g| g.matches(&m.name.to_ascii_lowercase())))
                .collect();
            if picked.is_empty() {
                bail!("no modifiers matched");
            }
            write_file(&a.out, &write_modifiers(picked.iter().copied()))?;
            if !ctx.quiet {
                eprintln!("{} modifiers written to {}", picked.len(), a.out.display());
            }
        }
        TimecycleCommand::Extract { out } => {
            let game = ctx.game_dir()?;
            let fs = athanor_game::GameFs::open(&game, ctx.keys()?.clone(), false)?;
            let mut names = vec!["time.xml".to_string(), "weather.xml".to_string()];
            names.extend(athanor_game::timecycle::modifier_files(&fs));
            let tc = TimecycleFiles::load(&fs);
            names.extend(tc.keyframes.iter().map(|(f, _)| f.clone()));
            let mut n = 0;
            for name in names {
                let Some(text) = athanor_game::timecycle::read_text(&fs, &name) else { continue };
                write_file(&out.join(&name), &text)?;
                n += 1;
            }
            if !ctx.quiet {
                eprintln!("{n} files written to {}", out.display());
            }
        }
        TimecycleCommand::Set { file, modifier, var, value1, value2 } => {
            let mut mods = if file.exists() { read_mods_file(&file)? } else { Vec::new() };
            let i = match mods.iter().position(|m| m.name.eq_ignore_ascii_case(&modifier)) {
                Some(i) => i,
                None => {
                    mods.push(Modifier::new(&modifier));
                    mods.len() - 1
                }
            };
            mods[i].set(&var, value1, value2.unwrap_or(value1));
            write_file(&file, &write_modifiers(&mods))?;
        }
        TimecycleCommand::Unset { file, modifier, vars } => {
            let mut mods = read_mods_file(&file)?;
            let Some(i) = mods.iter().position(|m| m.name.eq_ignore_ascii_case(&modifier)) else {
                bail!("no modifier named {modifier} in {}", file.display());
            };
            if vars.is_empty() {
                mods.remove(i);
            } else {
                for v in &vars {
                    if !mods[i].remove(v) && !ctx.quiet {
                        eprintln!("warning: {modifier} has no variable {v}");
                    }
                }
            }
            write_file(&file, &write_modifiers(&mods))?;
        }
        TimecycleCommand::Check { files, offline } => {
            let game = if offline { None } else { Some(open(ctx)?) };
            let mut issues = 0usize;
            for f in &files {
                for line in check_file(f, game.as_ref())? {
                    issues += 1;
                    writeln!(o, "{}: {line}", f.display())?;
                }
            }
            o.flush()?;
            if issues > 0 {
                bail!("{issues} issues");
            }
            if !ctx.quiet {
                eprintln!("no issues in {} files", files.len());
            }
        }
        TimecycleCommand::Fivem { files, out } => {
            std::fs::create_dir_all(&out)?;
            for f in &files {
                let mods = read_mods_file(f)?;
                let name = f
                    .file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                // FiveM declares the file by its name: one that does not read as a modifier
                // file would get no TIMECYCLEMOD_FILE entry.
                let name = if athanor_fivem::manifest::data_kind(&name) == Some("TIMECYCLEMOD_FILE")
                {
                    name
                } else {
                    format!("timecycle_mods_{}", name.trim_end_matches(".xml").to_owned() + ".xml")
                };
                write_file(&out.join(&name), &write_modifiers(&mods))?;
            }
            let items = athanor_fivem::manifest::list(&out);
            let manifest = match athanor_fivem::manifest::Manifest::read(&out) {
                Some(m) => athanor_fivem::manifest::complete(&m, &items),
                None => Some(athanor_fivem::manifest::generate(&items)),
            };
            if let Some(text) = manifest {
                write_file(&out.join("fxmanifest.lua"), &text)?;
            }
            if !ctx.quiet {
                eprintln!("resource written to {}", out.display());
            }
        }
    }
    Ok(o.flush()?)
}

/// What is wrong with a timecycle file, one line each.
pub fn check_file(path: &Path, game: Option<&TimecycleFiles>) -> Result<Vec<String>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut out = Vec::new();
    let known: HashSet<String> = game
        .map(|g| {
            let mut s: HashSet<String> = variable_names(g.keyframes.iter().map(|(_, k)| k))
                .into_iter()
                .map(|v| v.to_ascii_lowercase())
                .collect();
            for m in &g.modifiers {
                s.extend(m.modifier.vars.iter().map(|v| v.name.to_ascii_lowercase()));
            }
            s
        })
        .unwrap_or_default();
    let doc = match athanor_formats::xml::parse(&text) {
        Ok(d) => d,
        Err(e) => {
            out.push(format!("does not parse: {e}"));
            return Ok(out);
        }
    };
    match doc.name.as_str() {
        "timecycle_modifier_data" => {
            let mut names = HashSet::new();
            for n in doc.children_named("modifier") {
                let Some(name) = n.attr("name") else {
                    out.push("a modifier has no name attribute".into());
                    continue;
                };
                if !names.insert(name.to_ascii_lowercase()) {
                    out.push(format!("{name}: defined twice, the last one wins"));
                }
                if let Some(c) = n.attr("numMods").and_then(|c| c.trim().parse::<usize>().ok())
                    && c != n.children.len()
                {
                    out.push(format!(
                        "{name}: numMods says {c} but it has {} variables",
                        n.children.len()
                    ));
                }
                for v in &n.children {
                    let vals: Vec<&str> = v.text.split_ascii_whitespace().collect();
                    if vals.len() != 2 {
                        out.push(format!("{name}.{}: {} values, expected 2", v.name, vals.len()));
                    }
                    if vals.iter().any(|x| x.parse::<f32>().map_or(true, |f| !f.is_finite())) {
                        out.push(format!("{name}.{}: a value is not a number", v.name));
                    }
                    if !known.is_empty() && !known.contains(&v.name.to_ascii_lowercase()) {
                        out.push(format!("{name}.{}: not a variable the game knows", v.name));
                    }
                }
            }
        }
        "timecycle_keyframe_data" => {
            let k = Keyframes::parse(&text)?;
            let samples = game
                .and_then(|g| g.time_xml.as_deref())
                .and_then(|t| athanor_formats::xml::parse(t).ok())
                .map(|t| t.children_named("sample").count())
                .filter(|&n| n > 0)
                .unwrap_or(13);
            if k.regions.is_empty() {
                out.push("no regions".into());
            }
            for r in &k.regions {
                for v in r.vars() {
                    if v.values.len() != samples {
                        out.push(format!(
                            "{}.{}: {} values, expected {samples} (one per time sample)",
                            r.name,
                            v.name,
                            v.values.len()
                        ));
                    }
                    if !known.is_empty() && !known.contains(&v.name.to_ascii_lowercase()) {
                        out.push(format!("{}.{}: not a variable the game knows", r.name, v.name));
                    }
                }
            }
        }
        other => out.push(format!("<{other}> is not a timecycle file's root")),
    }
    Ok(out)
}
