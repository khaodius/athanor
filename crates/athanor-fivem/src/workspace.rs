//! A server's `resources` folder opened as a workspace: its resources found under `[category]`
//! folders, each enabled or disabled and placed in a load order, and the assets two or more
//! resources stream under one name, where the one started last wins.
//!
//! The order starts from the server's own config when one is beside the folder (`ensure`,
//! `start` and `exec` lines, `ensure [category]` included), else the order FiveM starts a
//! category in. Changes are kept in `.athanor-workspace.toml` in the folder, and the
//! active workspace filters and orders the files the world loads ([`apply`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::manifest::MANIFESTS;

/// The file a workspace's choices are kept in, inside its folder.
pub const STATE_FILE: &str = ".athanor-workspace.toml";
/// Its name before the app was Athanor. A folder that has one keeps it.
const OLD_STATE_FILE: &str = ".rcodewalker-workspace.toml";

/// The saved order and switches of the workspace at `root`, or where they would be saved.
fn state_path(root: &Path) -> PathBuf {
    crate::existing_or_new(root, STATE_FILE, OLD_STATE_FILE)
}

/// Forgets the saved order and switches of the workspace at `root`.
pub fn clear_state(root: &Path) -> std::io::Result<()> {
    for f in [STATE_FILE, OLD_STATE_FILE].map(|n| root.join(n)) {
        if f.is_file() {
            std::fs::remove_file(f)?;
        }
    }
    Ok(())
}

/// A file a resource streams.
#[derive(Debug, Clone)]
pub struct Asset {
    /// The file name, lowercase: what the game streams it as.
    pub name: String,
    /// The lowercase extension.
    pub kind: String,
    pub path: PathBuf,
    pub size: u64,
}

/// One resource.
#[derive(Debug, Clone)]
pub struct Resource {
    /// The folder's name, which is the resource's name.
    pub name: String,
    /// The `[category]` folders above it, outermost first, joined with `/`.
    pub category: String,
    pub root: PathBuf,
    /// `fxmanifest.lua` or `__resource.lua`.
    pub manifest: &'static str,
    /// The streamable files under `stream/`, by name.
    pub assets: Vec<Asset>,
    pub enabled: bool,
}

impl Resource {
    /// `[category]/name`.
    pub fn label(&self) -> String {
        if self.category.is_empty() {
            self.name.clone()
        } else {
            format!("{}/{}", self.category, self.name)
        }
    }

    /// Bytes streamed.
    pub fn stream_size(&self) -> u64 {
        self.assets.iter().map(|a| a.size).sum()
    }
}

/// Where the starting order came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderSource {
    /// The workspace's own saved order.
    Saved,
    /// The server's config file.
    Config(PathBuf),
    /// The order FiveM starts a category in, folder names sorted.
    Folders,
}

/// The choices kept between sessions.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct State {
    /// Resource names in load order.
    #[serde(default)]
    pub order: Vec<String>,
    /// Resource names switched off.
    #[serde(default)]
    pub disabled: Vec<String>,
}

/// Several resources streaming one asset name.
#[derive(Debug, Clone)]
pub struct Conflict {
    pub name: String,
    pub kind: String,
    /// Resource indices (into [`Workspace::resources`]) and paths, in load order: the last wins.
    pub providers: Vec<(usize, PathBuf)>,
}

impl Conflict {
    /// The resource whose copy the game uses.
    pub fn winner(&self) -> usize {
        self.providers.last().map_or(0, |p| p.0)
    }
}

/// A `resources` folder and what it holds.
#[derive(Debug, Clone)]
pub struct Workspace {
    pub root: PathBuf,
    /// In load order.
    pub resources: Vec<Resource>,
    pub source: OrderSource,
}

fn is_category(name: &str) -> bool {
    name.len() > 2 && name.starts_with('[') && name.ends_with(']')
}

fn manifest_in(dir: &Path) -> Option<&'static str> {
    MANIFESTS.into_iter().find(|m| dir.join(m).is_file())
}

/// Resource folders under `dir`, in the order FiveM scans them: a folder's resources by name
/// (folded to upper case, as NTFS sorts), then its categories' contents, breadth first.
fn discover(root: &Path) -> Vec<(PathBuf, String, &'static str)> {
    let mut out = Vec::new();
    if let Some(m) = manifest_in(root) {
        out.push((root.to_path_buf(), String::new(), m));
        return out;
    }
    let mut level = vec![(root.to_path_buf(), String::new())];
    let mut depth = 0;
    while !level.is_empty() && depth < 16 {
        let mut next = Vec::new();
        let mut here = Vec::new();
        for (dir, cat) in &level {
            let Ok(rd) = std::fs::read_dir(dir) else { continue };
            let mut entries: Vec<(String, PathBuf)> = rd
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .filter(|e| !skipped_dir(&e.file_name().to_string_lossy()))
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .collect();
            entries.sort_by_cached_key(|(n, _)| n.to_uppercase());
            for (name, p) in entries {
                if let Some(m) = manifest_in(&p) {
                    here.push((p, cat.clone(), m));
                } else if is_category(&name) {
                    let c = if cat.is_empty() { name } else { format!("{cat}/{name}") };
                    next.push((p, c));
                }
            }
        }
        out.extend(here);
        level = next;
        depth += 1;
    }
    out
}

/// Folders never walked: hidden ones (`.git`, `.rcw-backup` from earlier versions) and the
/// tool's own backups, so originals kept there are never streamed, checked or rewritten again.
pub fn skipped_dir(name: &str) -> bool {
    name.starts_with('.')
        || [crate::compress::BACKUP_DIR, crate::compress::OLD_BACKUP_DIR]
            .iter()
            .any(|d| name.eq_ignore_ascii_case(d))
}

/// The streamable files under a resource's `stream/` folder.
fn stream_assets(root: &Path) -> Vec<Asset> {
    let mut out = Vec::new();
    let Some(stream) = std::fs::read_dir(root).ok().and_then(|rd| {
        rd.flatten().find(|e| e.file_name().eq_ignore_ascii_case("stream")).map(|e| e.path())
    }) else {
        return out;
    };
    let mut stack = vec![stream];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                if !skipped_dir(&e.file_name().to_string_lossy()) {
                    stack.push(e.path());
                }
                continue;
            }
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            let kind = crate::ext_of(&name);
            if !crate::is_streamed(&kind) {
                continue;
            }
            let size = e.metadata().map_or(0, |m| m.len());
            out.push(Asset { name, kind, path: e.path(), size });
        }
    }
    out.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The resources a server config starts, in order, following `exec` lines (relative to the
/// config's folder, as the server reads them), with categories as `[name]`.
pub fn config_order(cfg: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    read_cfg(cfg, &mut out, &mut seen, 0);
    out
}

fn read_cfg(cfg: &Path, out: &mut Vec<String>, seen: &mut HashSet<PathBuf>, depth: u32) {
    if depth > 8 || !seen.insert(cfg.to_path_buf()) {
        return;
    }
    let Ok(text) = std::fs::read_to_string(cfg) else { return };
    let base = cfg.parent().unwrap_or(Path::new("."));
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").split('#').next().unwrap_or("").trim();
        let mut words = line.split_whitespace();
        let (Some(cmd), Some(arg)) = (words.next(), words.next()) else { continue };
        let arg = arg.trim_matches('"');
        match cmd.to_ascii_lowercase().as_str() {
            "ensure" | "start" | "restart" => {
                if !out.iter().any(|o: &String| o.eq_ignore_ascii_case(arg)) {
                    out.push(arg.to_string());
                }
            }
            "stop" => out.retain(|o| !o.eq_ignore_ascii_case(arg)),
            "exec" => read_cfg(&base.join(arg), out, seen, depth + 1),
            _ => {}
        }
    }
}

/// The server config next to a `resources` folder: in it, or in the folder above.
pub fn find_config(root: &Path) -> Option<PathBuf> {
    [root.join("server.cfg"), root.parent().map(|p| p.join("server.cfg")).unwrap_or_default()]
        .into_iter()
        .find(|p| p.is_file())
}

impl Workspace {
    /// Reads a `resources` folder: its resources and their streamed files, in parallel, and the
    /// order and switches saved for it, or the server config's.
    pub fn open(root: &Path) -> Self {
        let found = discover(root);
        let resources: Vec<Resource> = found
            .into_par_iter()
            .map(|(p, category, manifest)| Resource {
                name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                category,
                assets: stream_assets(&p),
                root: p,
                manifest,
                enabled: true,
            })
            .collect();
        let mut ws = Self { root: root.to_path_buf(), resources, source: OrderSource::Folders };
        if let Some(s) = ws.load_state() {
            ws.apply_state(&s);
            ws.source = OrderSource::Saved;
        } else if let Some(cfg) = find_config(root) {
            let order = config_order(&cfg);
            if ws.apply_config(&order) {
                ws.source = OrderSource::Config(cfg);
            }
        }
        ws
    }

    fn load_state(&self) -> Option<State> {
        let text = std::fs::read_to_string(state_path(&self.root)).ok()?;
        toml::from_str(&text).ok()
    }

    /// The order and switches as they stand.
    pub fn state(&self) -> State {
        State {
            order: self.resources.iter().map(|r| r.name.clone()).collect(),
            disabled: self
                .resources
                .iter()
                .filter(|r| !r.enabled)
                .map(|r| r.name.clone())
                .collect(),
        }
    }

    /// Writes the order and switches into the folder.
    pub fn save(&self) -> std::io::Result<()> {
        let text = toml::to_string_pretty(&self.state()).map_err(std::io::Error::other)?;
        std::fs::write(state_path(&self.root), text)
    }

    /// Orders and switches resources as `s` says; resources it does not name keep their place
    /// after the named ones.
    pub fn apply_state(&mut self, s: &State) {
        let rank: HashMap<String, usize> =
            s.order.iter().enumerate().map(|(i, n)| (n.to_ascii_lowercase(), i)).collect();
        let off: HashSet<String> = s.disabled.iter().map(|n| n.to_ascii_lowercase()).collect();
        let mut v: Vec<(usize, usize, Resource)> = std::mem::take(&mut self.resources)
            .into_iter()
            .enumerate()
            .map(|(i, mut r)| {
                let k = r.name.to_ascii_lowercase();
                r.enabled = !off.contains(&k);
                (rank.get(&k).copied().unwrap_or(usize::MAX), i, r)
            })
            .collect();
        v.sort_by_key(|(r, i, _)| (*r, *i));
        self.resources = v.into_iter().map(|t| t.2).collect();
    }

    /// Orders by a server config's start lines; resources it never starts are switched off.
    /// `false` (and nothing changed) when the config starts none of this folder's resources.
    pub fn apply_config(&mut self, order: &[String]) -> bool {
        let mut names = Vec::new();
        for o in order {
            if is_category(o) {
                let cat = o.to_ascii_lowercase();
                for r in &self.resources {
                    let in_cat = r.category.to_ascii_lowercase().split('/').any(|c| c == cat);
                    if in_cat && !names.iter().any(|n: &String| n.eq_ignore_ascii_case(&r.name)) {
                        names.push(r.name.clone());
                    }
                }
            } else if self.resources.iter().any(|r| r.name.eq_ignore_ascii_case(o)) {
                names.push(o.clone());
            }
        }
        if names.is_empty() {
            return false;
        }
        let disabled = self
            .resources
            .iter()
            .filter(|r| !names.iter().any(|n| n.eq_ignore_ascii_case(&r.name)))
            .map(|r| r.name.clone())
            .collect();
        self.apply_state(&State { order: names, disabled });
        true
    }

    /// Moves a resource from one place in the order to another.
    pub fn move_resource(&mut self, from: usize, to: usize) {
        if from < self.resources.len() && to < self.resources.len() && from != to {
            let r = self.resources.remove(from);
            self.resources.insert(to, r);
        }
    }

    pub fn find(&self, name: &str) -> Option<usize> {
        self.resources.iter().position(|r| r.name.eq_ignore_ascii_case(name))
    }

    /// Every asset name more than one enabled resource streams (or one resource streams
    /// twice), sorted by kind and name, with its providers in load order.
    pub fn conflicts(&self) -> Vec<Conflict> {
        let mut by: HashMap<&str, Vec<(usize, &Asset)>> = HashMap::new();
        for (i, r) in self.resources.iter().enumerate().filter(|(_, r)| r.enabled) {
            for a in &r.assets {
                by.entry(a.name.as_str()).or_default().push((i, a));
            }
        }
        let mut v: Vec<Conflict> = by
            .into_iter()
            .filter(|(_, p)| p.len() > 1)
            .map(|(n, p)| Conflict {
                name: n.to_string(),
                kind: p[0].1.kind.clone(),
                providers: p.into_iter().map(|(i, a)| (i, a.path.clone())).collect(),
            })
            .collect();
        v.sort_unstable_by(|a, b| (&a.kind, &a.name).cmp(&(&b.kind, &b.name)));
        v
    }

    /// The enabled resources' streamed files, in load order.
    pub fn streamed_paths(&self) -> Vec<PathBuf> {
        self.resources
            .iter()
            .filter(|r| r.enabled)
            .flat_map(|r| r.assets.iter().map(|a| a.path.clone()))
            .collect()
    }
}

/// The order and switches the world loads by: each resource folder's rank and whether it is on.
#[derive(Debug, Default)]
struct Filter {
    root: PathBuf,
    /// The folder as opened.
    shown: PathBuf,
    roots: HashMap<PathBuf, (usize, bool)>,
    generation: u64,
}

static ACTIVE: RwLock<Option<Arc<Filter>>> = RwLock::new(None);
/// Workspaces closed by hand, which are not opened again from their saved file.
static DISMISSED: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Makes `ws` the workspace the world's files are filtered and ordered by, or none (closing
/// the one active, which then stays closed until opened again). Returns a number that changes
/// with each call, so a caller can tell a reload is due.
pub fn set_active(ws: Option<&Workspace>) -> u64 {
    let mut g = ACTIVE.write().unwrap_or_else(|e| e.into_inner());
    let generation = g.as_ref().map_or(0, |f| f.generation) + 1;
    let mut dismissed = DISMISSED.write().unwrap_or_else(|e| e.into_inner());
    match ws {
        Some(w) => dismissed.retain(|d| *d != key(&w.root)),
        None => dismissed.extend(g.as_ref().map(|f| f.root.clone())),
    }
    *g = ws.map(|w| {
        Arc::new(Filter {
            root: key(&w.root),
            shown: w.root.clone(),
            roots: w
                .resources
                .iter()
                .enumerate()
                .map(|(i, r)| (key(&r.root), (i, r.enabled)))
                .collect(),
            generation,
        })
    });
    generation
}

/// The folders of the active workspace's enabled resources.
pub(crate) fn enabled_roots() -> Vec<PathBuf> {
    let g = ACTIVE.read().unwrap_or_else(|e| e.into_inner());
    g.as_ref()
        .map(|f| f.roots.iter().filter(|(_, (_, on))| *on).map(|(r, _)| r.clone()).collect())
        .unwrap_or_default()
}

/// The folder of the active workspace.
pub fn active_root() -> Option<PathBuf> {
    let g = ACTIVE.read().unwrap_or_else(|e| e.into_inner());
    g.as_ref().map(|f| f.shown.clone())
}

fn key(p: &Path) -> PathBuf {
    let s = p.to_string_lossy().to_ascii_lowercase();
    PathBuf::from(if cfg!(windows) { s.replace('/', "\\") } else { s })
}

/// A saved workspace above any of `paths` (its folder holds [`STATE_FILE`]), made active, so
/// the switches and order chosen in an earlier session hold before the page is opened.
fn find_saved(paths: &[PathBuf]) -> Option<Arc<Filter>> {
    let mut seen: HashSet<&Path> = HashSet::new();
    let dismissed = DISMISSED.read().unwrap_or_else(|e| e.into_inner()).clone();
    for p in paths {
        for a in p.ancestors().skip(1) {
            if !seen.insert(a) {
                break;
            }
            if state_path(a).is_file() && !dismissed.contains(&key(a)) {
                let ws = Workspace::open(a);
                set_active(Some(&ws));
                return ACTIVE.read().unwrap_or_else(|e| e.into_inner()).clone();
            }
        }
    }
    None
}

/// The files of `paths` the active workspace keeps (those of disabled resources are left out),
/// in its load order: its resources' files by rank, keeping each resource's own order, then
/// every other file as it was. With no workspace active, a saved one above the files is
/// opened; with none, `paths` come back unchanged.
pub fn apply(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let active = ACTIVE.read().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(f) = active.or_else(|| find_saved(&paths)) else { return paths };
    let mut keyed: Vec<(usize, usize, PathBuf)> = paths
        .into_iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let k = key(&p);
            let hit = k.ancestors().skip(1).find_map(|a| f.roots.get(a));
            match hit {
                Some((_, false)) => None,
                Some((rank, true)) => Some((*rank, i, p)),
                None => Some((usize::MAX, i, p)),
            }
        })
        .collect();
    keyed.sort_unstable_by_key(|(r, i, _)| (*r, *i));
    keyed.into_iter().map(|t| t.2).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(base: &Path, rel: &str, files: &[&str]) {
        let d = base.join(rel);
        std::fs::create_dir_all(d.join("stream")).unwrap();
        std::fs::write(d.join("fxmanifest.lua"), "fx_version 'cerulean'\n").unwrap();
        for f in files {
            std::fs::write(d.join("stream").join(f), b"x").unwrap();
        }
    }

    #[test]
    fn orders_switches_and_finds_overrides() {
        let base = std::env::temp_dir().join(format!("athanor-ws-{}", std::process::id()));
        let res = base.join("resources");
        make(&res, "[MLO]/zz_house", &["shared.ymap", "house.ytyp"]);
        make(&res, "[MLO]/aa_shop", &["shared.ymap", "Shop.ydr"]);
        make(&res, "[MLO]/[sub]/deep", &["shared.ymap"]);
        make(&res, "core", &["core.ytd"]);
        std::fs::create_dir_all(res.join("not_a_category")).unwrap();

        let ws = Workspace::open(&res);
        let names: Vec<&str> = ws.resources.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["core", "aa_shop", "zz_house", "deep"]);
        assert_eq!(ws.source, OrderSource::Folders);
        assert_eq!(ws.resources[3].label(), "[MLO]/[sub]/deep");
        let c = ws.conflicts();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].name, "shared.ymap");
        assert_eq!(ws.resources[c[0].winner()].name, "deep");

        // A server config: its order, and what it never starts is off.
        std::fs::write(base.join("server.cfg"), "exec res.cfg\nensure core\n").unwrap();
        std::fs::write(base.join("res.cfg"), "ensure zz_house # last\nensure aa_shop\n").unwrap();
        let ws = Workspace::open(&res);
        assert!(matches!(ws.source, OrderSource::Config(_)));
        let names: Vec<(&str, bool)> =
            ws.resources.iter().map(|r| (r.name.as_str(), r.enabled)).collect();
        assert_eq!(names, [("zz_house", true), ("aa_shop", true), ("core", true), ("deep", false)]);
        let c = ws.conflicts();
        assert_eq!(ws.resources[c[0].winner()].name, "aa_shop");

        // Saved choices win over the config, and filter the world's files.
        let mut ws = ws;
        ws.move_resource(1, 0);
        ws.resources[1].enabled = false;
        ws.save().unwrap();
        // One saved under the old name is read, and written back to the same file.
        std::fs::rename(res.join(STATE_FILE), res.join(OLD_STATE_FILE)).unwrap();
        Workspace::open(&res).save().unwrap();
        assert!(!res.join(STATE_FILE).exists());
        let ws = Workspace::open(&res);
        assert_eq!(ws.source, OrderSource::Saved);
        assert_eq!(ws.resources[0].name, "aa_shop");
        assert!(!ws.resources[1].enabled);
        set_active(Some(&ws));
        let loose = base.join("loose.ymap");
        let house = res.join("[MLO]/zz_house/stream/shared.ymap");
        let shop = res.join("[MLO]/aa_shop/stream/shared.ymap");
        let core = res.join("core/stream/core.ytd");
        let out = apply(vec![loose.clone(), core.clone(), house, shop.clone()]);
        assert_eq!(out, [shop.clone(), core.clone(), loose.clone()]);
        // Closed by hand, it stays closed; a fresh session finds the saved one by itself.
        set_active(None);
        assert_eq!(apply(vec![core.clone()]), std::slice::from_ref(&core));
        DISMISSED.write().unwrap().clear();
        let out =
            apply(vec![loose.clone(), res.join("[MLO]/zz_house/stream/house.ytyp"), core.clone()]);
        assert_eq!(out, [core, loose]);
        set_active(None);
        clear_state(&res).unwrap();
        assert!(!res.join(OLD_STATE_FILE).exists());
        std::fs::remove_dir_all(&base).ok();
    }
}
