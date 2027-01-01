//! Everything the ped and vehicle viewers list and load, gathered once: the data tables from
//! the game (base, update, DLC packs) and from a FiveM resources folder, each ped's variation
//! file and component files, and every clip dictionary.
//!
//! FiveM resources come after the game, in the workspace's load order, so an addon's
//! `vehicles.meta` adds models and its streamed files override the game's of the same name, as
//! the FiveM client streams them. Ped component files are found as the game keeps them (a
//! folder named after the ped) and as FiveM streams them (`pedname^uppr_000_u.ydd`).

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use athanor_crypto::hash::joaat_lower;
use athanor_formats::Resource;
use athanor_game::{FileKind, FileRef, GameFs};

use crate::meta::Tables;

/// Where a file is: in the game's archives, or on disk in a FiveM resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loc {
    Game(FileRef),
    Disk(PathBuf),
}

/// A ped's own files.
#[derive(Debug, Clone, Default)]
pub struct PedFiles {
    /// The variation file (`<ped>.ymt`).
    pub ymt: Option<Loc>,
    /// Component and prop drawables, textures and cloth, by name hash of the file stem.
    pub ydd: HashMap<u32, Loc>,
    pub ytd: HashMap<u32, Loc>,
    pub yld: HashMap<u32, Loc>,
    /// Where they came from, for the viewer.
    pub source: String,
}

/// A note on what building the catalog found, for the viewer's log.
#[derive(Debug, Clone)]
pub struct Note {
    pub warning: bool,
    pub text: String,
}

#[derive(Default)]
pub struct Catalog {
    pub tables: Tables,
    /// By ped name hash: the ped's files; props under the name `<ped>_p`.
    pub peds: HashMap<u32, PedFiles>,
    /// FiveM streamed files by name hash and type, the winner of the load order.
    pub streamed: HashMap<(u32, FileKind), PathBuf>,
    /// Every clip dictionary's name, sorted.
    pub clip_dicts: Vec<String>,
    pub notes: Vec<Note>,
    /// The FiveM resources folder read, if any.
    pub fivem_root: Option<PathBuf>,
}

const TABLES: [&str; 7] = [
    "vehicles.meta",
    "carcols.ymt",
    "carcols.meta",
    "carvariations.ymt",
    "carvariations.meta",
    "peds.ymt",
    "peds.meta",
];

fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(d) => (&name[..d], &name[d + 1..]),
        None => (name, ""),
    }
}

impl Catalog {
    /// Reads the tables and indexes the files of the game (when open) and of a FiveM resources
    /// folder (when given).
    pub fn build(fs: Option<&GameFs>, fivem: Option<&Path>) -> Self {
        let mut c = Catalog::default();
        // Per folder name hash: its files by stem hash and type.
        let mut folders: HashMap<u32, HashMap<(u32, FileKind), Loc>> = HashMap::new();
        let mut ymts: HashMap<u32, (Loc, String)> = HashMap::new();
        if let Some(fs) = fs {
            let mut table_files: Vec<(FileRef, String)> = Vec::new();
            fs.walk_files(|f, path| {
                let lower = path.to_ascii_lowercase();
                let (dir, name) = match lower.rfind('\\') {
                    Some(i) => (&lower[..i], &lower[i + 1..]),
                    None => ("", &lower[..]),
                };
                if TABLES.contains(&name) {
                    table_files
                        .push((f, fs.archive_path(f.archive as usize).to_string() + "\\" + path));
                    return;
                }
                let (stem, ext) = split(name);
                let kind = FileKind::from_ext(ext.as_bytes());
                match kind {
                    FileKind::Ymt => {
                        ymts.insert(joaat_lower(stem.as_bytes()), (Loc::Game(f), dir.to_string()));
                    }
                    _ if matches!(kind, FileKind::Ydd | FileKind::Ytd) || ext == "yld" => {
                        let folder = dir.rsplit('\\').next().unwrap_or("");
                        if !folder.is_empty() && !folder.ends_with(".rpf") {
                            folders
                                .entry(joaat_lower(folder.as_bytes()))
                                .or_default()
                                .insert((joaat_lower(stem.as_bytes()), kind), Loc::Game(f));
                        }
                    }
                    _ => {}
                }
            });
            for (f, path) in table_files {
                let Some(bytes) = fs.read(f) else {
                    c.note(true, format!("Could not read {path}"));
                    continue;
                };
                if c.tables.add_file(&bytes, &path).is_none() {
                    c.note(true, format!("{path} is not a table this viewer reads"));
                }
            }
            let mut names: Vec<String> = fs
                .files_of(FileKind::Ycd)
                .filter_map(|(h, _)| fs.name_of(h).map(str::to_ascii_lowercase))
                .collect();
            names.sort_unstable();
            names.dedup();
            c.clip_dicts = names;
            c.note(
                false,
                format!(
                    "Game: {} peds, {} vehicles, {} mod kits, {} colours, {} clip dictionaries",
                    c.tables.peds.len(),
                    c.tables.vehicles.len(),
                    c.tables.kits.len(),
                    c.tables.colours.len(),
                    c.clip_dicts.len()
                ),
            );
        }
        if let Some(root) = fivem {
            c.add_fivem(root, &mut folders, &mut ymts);
        }
        // Each ped's files: its variation file, the folder named after it, and props.
        let ped_names: Vec<(String, String)> = c
            .tables
            .peds
            .iter()
            .map(|(p, _)| (p.name.to_ascii_lowercase(), p.props_name.to_ascii_lowercase()))
            .collect();
        for (name, props) in ped_names {
            let h = joaat_lower(name.as_bytes());
            let mut pf = PedFiles::default();
            if let Some((loc, dir)) = ymts.get(&h) {
                pf.ymt = Some(loc.clone());
                pf.source = dir.clone();
            }
            let props =
                if props.is_empty() || props == "null" { format!("{name}_p") } else { props };
            for folder in [h, joaat_lower(props.as_bytes())] {
                if let Some(files) = folders.get(&folder) {
                    for ((stem, kind), loc) in files {
                        let map = match kind {
                            FileKind::Ydd => &mut pf.ydd,
                            FileKind::Ytd => &mut pf.ytd,
                            _ => &mut pf.yld,
                        };
                        map.insert(*stem, loc.clone());
                    }
                }
            }
            c.peds.insert(h, pf);
        }
        let missing = c.peds.values().filter(|p| p.ymt.is_none()).count();
        if missing > 0 {
            c.note(
                false,
                format!(
                    "{missing} peds have no variation file (.ymt); they show their base model only"
                ),
            );
        }
        c
    }

    fn note(&mut self, warning: bool, text: String) {
        if warning {
            log::warn!("{text}");
        }
        self.notes.push(Note { warning, text });
    }

    fn add_fivem(
        &mut self,
        root: &Path,
        folders: &mut HashMap<u32, HashMap<(u32, FileKind), Loc>>,
        ymts: &mut HashMap<u32, (Loc, String)>,
    ) {
        let ws = athanor_fivem::Workspace::open(root);
        self.fivem_root = Some(root.to_path_buf());
        let (mut veh, mut peds, mut files) = (0usize, 0usize, 0usize);
        for r in ws.resources.iter().filter(|r| r.enabled) {
            let (v0, p0) = (self.tables.vehicles.len(), self.tables.peds.len());
            for a in &r.assets {
                files += 1;
                let (stem, ext) = split(&a.name);
                let kind = FileKind::from_ext(ext.as_bytes());
                // `ped^file`: a file in the ped's folder, as FiveM streams component files.
                if let Some((folder, file)) = stem.split_once('^') {
                    folders
                        .entry(joaat_lower(folder.as_bytes()))
                        .or_default()
                        .insert((joaat_lower(file.as_bytes()), kind), Loc::Disk(a.path.clone()));
                    continue;
                }
                let h = joaat_lower(stem.as_bytes());
                self.streamed.insert((h, kind), a.path.clone());
                if kind == FileKind::Ymt {
                    ymts.insert(h, (Loc::Disk(a.path.clone()), r.label()));
                }
                if kind == FileKind::Ycd && !self.clip_dicts.iter().any(|n| n == stem) {
                    self.clip_dicts.push(stem.to_string());
                }
                if (matches!(kind, FileKind::Ydd | FileKind::Ytd) || ext == "yld")
                    && let Some(folder) = a.path.parent().and_then(|p| p.file_name())
                {
                    let folder = folder.to_string_lossy().to_ascii_lowercase();
                    if folder != "stream" {
                        folders
                            .entry(joaat_lower(folder.as_bytes()))
                            .or_default()
                            .insert((h, kind), Loc::Disk(a.path.clone()));
                    }
                }
            }
            // Data files anywhere in the resource.
            let mut metas = Vec::new();
            find_tables(&r.root, &mut metas, 0);
            for m in metas {
                let Ok(bytes) = std::fs::read(&m) else { continue };
                let label =
                    format!("{} ({})", r.label(), m.strip_prefix(&r.root).unwrap_or(&m).display());
                if self.tables.add_file(&bytes, &label).is_none()
                    && m.extension().is_some_and(|e| e.eq_ignore_ascii_case("meta"))
                {
                    let name = m.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase());
                    if name.as_deref().is_some_and(|n| {
                        n.contains("vehicles")
                            || n.contains("carcols")
                            || n.contains("carvariations")
                            || n.contains("peds")
                    }) {
                        self.note(
                            true,
                            format!(
                                "{label}: could not be read as a vehicle or ped table; check that it is well-formed XML"
                            ),
                        );
                    }
                }
            }
            veh += self.tables.vehicles.len() - v0;
            peds += self.tables.peds.len() - p0;
        }
        self.clip_dicts.sort_unstable();
        self.note(
            false,
            format!(
                "FiveM resources in {}: {} enabled, {veh} vehicles and {peds} peds added, {files} streamed files",
                root.display(),
                ws.resources.iter().filter(|r| r.enabled).count()
            ),
        );
        // Addon vehicles whose model is not streamed by any resource or the game.
        for (v, src) in self.tables.vehicles.iter().rev().take(veh) {
            let h = joaat_lower(v.model.to_ascii_lowercase().as_bytes());
            if !self.streamed.contains_key(&(h, FileKind::Yft)) {
                self.notes.push(Note {
                    warning: true,
                    text: format!(
                        "{src}: vehicle {} has no {}.yft in any enabled resource's stream folder (it may still be a game model)",
                        v.model, v.model
                    ),
                });
            }
        }
    }

    /// A file by name hash and type: a FiveM resource's first, then the game's.
    pub fn find(&self, fs: Option<&GameFs>, hash: u32, kind: FileKind) -> Option<Loc> {
        if let Some(p) = self.streamed.get(&(hash, kind)) {
            return Some(Loc::Disk(p.clone()));
        }
        fs?.find(hash, kind).map(Loc::Game)
    }

    /// A file's bytes. Escrowed (encrypted) FiveM files read as nothing.
    pub fn read(fs: Option<&GameFs>, loc: &Loc) -> Option<Cow<'static, [u8]>> {
        match loc {
            Loc::Game(f) => fs?.read(*f),
            Loc::Disk(p) => {
                let d = std::fs::read(p).ok()?;
                (!athanor_game::is_escrowed(&d)).then_some(Cow::Owned(d))
            }
        }
    }

    /// A resource file's pages.
    pub fn resource(fs: Option<&GameFs>, loc: &Loc) -> Option<Resource<'static>> {
        match loc {
            Loc::Game(f) => fs?.resource(*f),
            Loc::Disk(_) => Resource::from_file(&Self::read(fs, loc)?).ok(),
        }
    }

    /// Why a file cannot be read, for the log: escrow, a bad header, or not found.
    pub fn why_unreadable(fs: Option<&GameFs>, loc: &Loc) -> String {
        match loc {
            Loc::Game(f) => match fs {
                Some(fs) => format!("{} could not be read", fs.path(*f)),
                None => "the game is not open".into(),
            },
            Loc::Disk(p) => match std::fs::read(p) {
                Err(e) => format!("{}: {e}", p.display()),
                Ok(d) if athanor_game::is_escrowed(&d) => format!(
                    "{} is encrypted by FiveM asset escrow; only the FiveM client can read it",
                    p.display()
                ),
                Ok(d) if !d.starts_with(b"RSC7") => format!(
                    "{} is not a resource file (no RSC7 header); it may be compressed by another tool or broken",
                    p.display()
                ),
                Ok(_) => {
                    format!("{} has an unexpected resource version or is damaged", p.display())
                }
            },
        }
    }

    /// A short label for where a file is.
    pub fn describe(fs: Option<&GameFs>, loc: &Loc) -> String {
        match loc {
            Loc::Game(f) => fs.map_or_else(String::new, |fs| fs.path(*f)),
            Loc::Disk(p) => p.display().to_string(),
        }
    }
}

/// `.meta` and `.ymt` files under a resource, outside its stream folder.
fn find_tables(dir: &Path, out: &mut Vec<PathBuf>, depth: u32) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            if n != "stream" && !n.starts_with('.') && n != "node_modules" {
                find_tables(&p, out, depth + 1);
            }
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("meta")) {
            out.push(p);
        }
    }
}
