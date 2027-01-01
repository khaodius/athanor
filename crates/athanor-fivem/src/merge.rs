//! Several resources merged into one new resource, as the server would have streamed them.
//!
//! The sources are taken in the workspace's load order. Their `stream/` folders are combined
//! into the new resource's, each source's files under `stream/<source>/` (the game streams a
//! file by its name, whatever folder it is in). Where two sources stream one name, only the
//! copy of the source started last is kept: the copy the game used. Their manifests'
//! `data_file`, `files` and `dependencies` entries are combined in load order, with each path
//! rewritten to where the file now lies; files outside `stream/` are kept under
//! `data/<source>/`, and only the files a manifest refers to are copied.
//!
//! What cannot merge cleanly is reported, not guessed at: escrowed resources (their files are
//! bound to the resource's name, so they are left out), scripts (left out unless asked for,
//! and then carried with a warning, since a script can depend on its resource's name), level
//! meta replacements, exports and other directives, names also streamed by resources outside
//! the merge whose winner moves when the merged resource takes the last source's place, and
//! files one source streams twice.
//!
//! Nothing is written to the sources. [`plan`] works out everything in memory (the dry run);
//! [`write`] builds the resource in a hidden folder beside its destination, copying in
//! parallel, and moves it into place only once complete.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::Severity;
use crate::glob::{self, norm};
use crate::lua::quote;
use crate::manifest::{self, Item, Manifest};
use crate::workspace::{Workspace, skipped_dir};

/// The record a merged resource keeps of what it was made from; marks a folder a merge may
/// replace.
pub const RECORD_FILE: &str = ".athanor-merge.toml";
/// Its name before the app was Athanor: a merge holding it is read and replaced the same.
const OLD_RECORD_FILE: &str = ".rcodewalker-merge.toml";

fn record_path(dir: &Path) -> PathBuf {
    crate::existing_or_new(dir, RECORD_FILE, OLD_RECORD_FILE)
}

/// The category folder merged resources go into by default, inside the workspace.
pub const DEFAULT_CATEGORY: &str = "[merged]";

/// The file FiveM's asset escrow leaves in an escrowed resource.
pub const ESCROW_FILE: &str = ".fxap";

/// How to merge.
#[derive(Debug, Clone)]
pub struct Options {
    /// The new resource's name: its folder's name.
    pub name: String,
    /// The folder it is made in. `None` is [`DEFAULT_CATEGORY`] in the workspace.
    pub parent: Option<PathBuf>,
    /// Carry the sources' scripts (client, server, shared, ui_page) too.
    pub scripts: bool,
    /// Replace an earlier merge of the same name (a folder holding [`RECORD_FILE`]).
    pub replace: bool,
    /// Keep dependencies no resource in the workspace provides (the server then refuses to
    /// start the merged resource); by default they are dropped and reported.
    pub keep_missing_deps: bool,
}

/// One resource taking part.
#[derive(Debug, Clone)]
pub struct Source {
    pub name: String,
    /// `[category]/name`.
    pub label: String,
    pub root: PathBuf,
    /// Its place in the workspace's load order.
    pub order: usize,
    pub enabled: bool,
    /// The folder its files go under in the merged resource.
    pub dir: String,
    /// Escrowed: left out.
    pub escrowed: bool,
    /// Why it is left out of the merge (escrowed, no manifest, scripts that cannot share a
    /// resource), when it is.
    pub left_out: Option<String>,
    /// Streamed files it has, and how many of them are kept (not overridden by a later source).
    pub streamed: usize,
    pub kept: usize,
    /// Files outside `stream/` nothing in its manifest refers to, not copied.
    pub unreferenced: usize,
}

/// A file to copy.
#[derive(Debug, Clone)]
pub struct FileCopy {
    pub from: PathBuf,
    /// Relative to the merged resource, `/` separated, case as in the source.
    pub to: String,
    pub size: u64,
    /// Index into [`Plan::sources`].
    pub source: usize,
    /// The bytes to write instead of copying: a script rewritten to share the resource.
    pub content: Option<std::sync::Arc<Vec<u8>>>,
}

/// A name more than one source streams.
#[derive(Debug, Clone)]
pub struct Override {
    /// The streamed name, lowercase.
    pub name: String,
    /// The source whose copy is kept (index into [`Plan::sources`]) and its file.
    pub winner: (usize, PathBuf),
    /// The others, in load order.
    pub losers: Vec<(usize, PathBuf)>,
    /// Every copy holds the same bytes, so nothing is lost.
    pub identical: bool,
}

/// A kept name a resource outside the merge also streams.
#[derive(Debug, Clone)]
pub struct Outside {
    pub name: String,
    /// The resource (index into the workspace) and whether it is started after the last source,
    /// so it wins over the merged resource where that takes the last source's place.
    pub resource: usize,
    /// Its `[category]/name`.
    pub label: String,
    pub after: bool,
    /// Whether which copy wins changes: before the merge the outside resource won (it started
    /// after the source that streamed the name) and now it loses, or the other way round.
    pub changes: bool,
}

/// Something about the merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub severity: Severity,
    /// The source it is about (index into [`Plan::sources`]).
    pub source: Option<usize>,
    pub message: String,
}

/// The whole merge, worked out without writing anything.
#[derive(Debug, Clone)]
pub struct Plan {
    pub name: String,
    pub dest: PathBuf,
    /// Whether an earlier merge at `dest` is replaced.
    pub replaces: bool,
    /// In load order, escrowed ones included (and marked).
    pub sources: Vec<Source>,
    pub copies: Vec<FileCopy>,
    pub overrides: Vec<Override>,
    pub outside: Vec<Outside>,
    pub notes: Vec<Note>,
    pub manifest: String,
}

impl Plan {
    /// Bytes to copy.
    pub fn bytes(&self) -> u64 {
        self.copies.iter().map(|c| c.size).sum()
    }

    /// Streamed copies left out because a later source streams the same name.
    pub fn dropped(&self) -> usize {
        self.overrides.iter().map(|o| o.losers.len()).sum()
    }

    pub fn count(&self, s: Severity) -> usize {
        self.notes.iter().filter(|n| n.severity == s).count()
    }

    /// The server config lines the merge calls for: the sources to stop, the merged resource
    /// to start in the last source's place.
    pub fn config_lines(&self) -> String {
        let mut s = String::from("# Stop starting these (remove their ensure lines):\n");
        for src in self.sources.iter().filter(|s| s.left_out.is_none()) {
            s.push_str(&format!("#   ensure {}\n", src.name));
        }
        let kept: Vec<&Source> = self.sources.iter().filter(|s| s.left_out.is_some()).collect();
        if !kept.is_empty() {
            s.push_str(
                "# Keep these left out of the merge on the server, each started on its own,\n\
                 # before the merged resource (it may depend on them):\n",
            );
            for src in kept {
                s.push_str(&format!("ensure {}\n", src.name));
            }
        }
        s.push_str(&format!(
            "# and start the merged resource where the last merged one started:\nensure {}\n",
            self.name
        ));
        s
    }
}

/// What [`write`] did.
#[derive(Debug, Clone, Copy, Default)]
pub struct Written {
    pub files: usize,
    pub bytes: u64,
}

/// The record kept in the merged resource.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    /// The sources merged, in load order.
    pub sources: Vec<String>,
    /// Their folders when merged.
    pub roots: Vec<String>,
}

/// Whether a resource name is one the server accepts and a folder can hold.
pub fn valid_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("give the merged resource a name".into());
    }
    if name.len() > 64 {
        return Err("a resource name has at most 64 characters".into());
    }
    if let Some(c) =
        name.chars().find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
    {
        return Err(format!(
            "'{c}' is not allowed in a resource name: use letters, digits, '_', '-' and '.'"
        ));
    }
    if name.starts_with('.') {
        return Err("a resource name cannot start with '.' (hidden folders are skipped)".into());
    }
    Ok(())
}

/// Whether `dir` is a resource [`write`] made.
pub fn is_merge(dir: &Path) -> bool {
    record_path(dir).is_file()
}

/// Reads the record of a merged resource.
pub fn record(dir: &Path) -> Option<Record> {
    toml::from_str(&std::fs::read_to_string(record_path(dir)).ok()?).ok()
}

/// The path written as a manifest has it, with `\` turned to `/` and a leading `./` or `/`
/// dropped; case kept, as a Linux server needs it.
fn tidy(p: &str) -> String {
    let mut s = p.replace('\\', "/");
    while let Some(r) = s.strip_prefix("./").or_else(|| s.strip_prefix('/')) {
        s = r.to_string();
    }
    s
}

/// The part of `p` after a leading `stream/` (any case).
fn after_stream(p: &str) -> Option<&str> {
    (p.len() > 7 && p[..7].eq_ignore_ascii_case("stream/")).then(|| &p[7..])
}

/// `rel` with its original case, from the item's path.
fn original_rel(root: &Path, i: &Item) -> String {
    i.path
        .strip_prefix(root)
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| i.rel.clone())
}

/// The directive kinds, as a merge treats them.
enum Role {
    /// Header lines the merged manifest writes once.
    Header,
    Map,
    DataFile,
    Files,
    Dependencies,
    Script(&'static str),
    Lua54,
    UiPage,
    /// Left out, with this much said about it.
    Dropped(Severity, &'static str),
}

fn role(name: &str) -> Role {
    match name.to_ascii_lowercase().as_str() {
        "fx_version"
        | "game"
        | "games"
        | "author"
        | "description"
        | "version"
        | "name"
        | "repository"
        | "rdr3_warning"
        | "use_experimental_fxv2_oal"
        | "use_fxv2_oal" => Role::Header,
        "this_is_a_map" => Role::Map,
        "data_file" => Role::DataFile,
        "file" | "files" => Role::Files,
        "dependency" | "dependencies" => Role::Dependencies,
        "client_script" | "client_scripts" => Role::Script("client_scripts"),
        "server_script" | "server_scripts" => Role::Script("server_scripts"),
        "shared_script" | "shared_scripts" => Role::Script("shared_scripts"),
        "lua54" => Role::Lua54,
        "ui_page" => Role::UiPage,
        "replace_level_meta" | "before_level_meta" | "after_level_meta" => Role::Dropped(
            Severity::Error,
            "replaces the game's level meta, which only one resource can do and which names files of its own: keep this resource apart",
        ),
        "export" | "exports" | "server_export" | "server_exports" | "provide" => Role::Dropped(
            Severity::Warning,
            "other resources reach these through the resource's name, which the merge changes",
        ),
        "loadscreen" | "loadscreen_manual_shutdown" => {
            Role::Dropped(Severity::Warning, "a loading screen belongs in a resource of its own")
        }
        _ => Role::Dropped(Severity::Info, "not a directive a merge knows how to carry"),
    }
}

/// The names a manifest's `provide` lines stand in for, lowercase.
fn provides(m: &Manifest) -> impl Iterator<Item = String> + '_ {
    m.directives
        .iter()
        .filter(|d| d.name.eq_ignore_ascii_case("provide"))
        .flat_map(|d| d.strings(0).map(str::to_ascii_lowercase))
}

/// Files kept in `stream/` that are not assets: scripts, pages and notes some packs leave
/// there. They are copied only when a manifest names them, and two of one name (every pack's
/// `main.lua`) do not override each other.
fn not_streamed(rel: &str) -> bool {
    matches!(
        crate::ext_of(rel).as_str(),
        "lua"
            | "js"
            | "json"
            | "html"
            | "htm"
            | "css"
            | "txt"
            | "md"
            | "cfg"
            | "dll"
            | "ts"
            | "map"
            | "pdf"
            | "url"
            | "ini"
            | "log"
    )
}

/// Globals every framework script sets the same way; two sources setting them is no conflict.
const SHARED_GLOBALS: [&str; 12] = [
    "esx",
    "qbcore",
    "qbx",
    "vrp",
    "vrpclient",
    "tunnel",
    "proxy",
    "lib",
    "playerdata",
    "playerjob",
    "isloggedin",
    "framework",
];

/// With scripts carried, how each source's scripts are rewritten to share the merged
/// resource ([`crate::luafix`]): Lua globals an earlier source's scripts define too are
/// renamed for the later one, and files and exports reached through its own name are pointed
/// at its folder and the merged name. Sources are taken in start order, so a shared library
/// keeps its names. Left out, with the reason: a second `ui_page` (a resource has one), and
/// scripts that load their own files by a path built at run time.
fn script_fixes(
    reads: &[Read],
    sources: &mut [Source],
    notes: &mut Vec<Note>,
    merged: &str,
) -> Vec<crate::luafix::Fix> {
    use crate::luafix::{self, Fix};
    let mut fixes = vec![Fix::default(); sources.len()];
    let mut taken: HashMap<String, String> = HashMap::new();
    let mut page: Option<String> = None;
    for k in 0..sources.len() {
        if sources[k].left_out.is_some() {
            continue;
        }
        let rd = &reads[k];
        let Some(m) = rd.manifest.as_ref() else { continue };
        let mut patterns = Vec::new();
        let mut has_page = false;
        let mut has_exports = false;
        for d in &m.directives {
            match role(&d.name) {
                Role::Script(_) => patterns
                    .extend(d.strings(0).filter(|p| !p.starts_with('@')).map(|p| norm(&tidy(p)))),
                Role::UiPage => has_page = true,
                _ => {}
            }
            has_exports |= matches!(
                d.name.to_ascii_lowercase().as_str(),
                "export" | "exports" | "server_export" | "server_exports"
            );
        }
        if patterns.is_empty() && !has_page {
            continue;
        }
        let texts: Vec<String> = rd
            .items
            .iter()
            .filter(|i| i.rel.ends_with(".lua"))
            .filter(|i| patterns.iter().any(|p| glob::matches(p, &i.rel)))
            .filter_map(|i| std::fs::read(&i.path).ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .collect();
        let me = sources[k].name.to_ascii_lowercase();
        let mut globals: HashSet<String> = HashSet::new();
        for t in &texts {
            globals.extend(luafix::globals(t));
        }
        let suffix: String = sources[k]
            .dir
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let mut renamed = Vec::new();
        for g in &globals {
            if SHARED_GLOBALS.contains(&g.to_ascii_lowercase().as_str()) {
                continue;
            }
            if let Some(o) = taken.get(g) {
                let to = format!("{g}_{suffix}");
                renamed.push(format!("{g} (also {o}'s) to {to}"));
                fixes[k].renames.insert(g.clone(), to);
            }
        }
        // Exports are called through the resource's name (`exports['name']:fn()`), which the
        // merge takes away from every caller.
        has_exports |= texts.iter().any(|t| {
            let l = t.to_ascii_lowercase();
            l.contains("exports('") || l.contains("exports(\"") || l.contains("exports (")
        });
        let own = texts.iter().any(|t| {
            let l = t.to_ascii_lowercase();
            l.contains("loadresourcefile")
                || l.contains("saveresourcefile")
                || l.contains(&format!("'{me}'"))
                || l.contains(&format!("\"{me}\""))
        });
        if own {
            fixes[k].own = me.clone();
        }
        fixes[k].merged = merged.to_string();
        fixes[k].prefix = format!("data/{}/", sources[k].dir);
        let mut why = Vec::new();
        if has_exports {
            why.push(format!(
                "it registers exports, which other resources call as exports['{}'], a name the merge takes away",
                sources[k].name
            ));
        }
        if has_page && let Some(first) = &page {
            why.push(format!("it has its own ui_page and {first} already has the merged resource's one (a resource has one page)"));
        }
        if !fixes[k].is_noop() {
            for t in &texts {
                if let Err(e) = luafix::rewrite(t, &fixes[k]) {
                    why.push(format!(
                        "its scripts use {e}, which cannot be moved under the merged resource"
                    ));
                    break;
                }
            }
        }
        if why.is_empty() {
            for g in globals {
                if !fixes[k].renames.contains_key(&g) {
                    taken.entry(g).or_insert_with(|| sources[k].name.clone());
                }
            }
            if has_page {
                page = Some(sources[k].name.clone());
            }
            renamed.sort_unstable();
            if !renamed.is_empty() {
                notes.push(Note {
                    severity: Severity::Info,
                    source: Some(k),
                    message: format!(
                        "{}: script globals renamed so merged scripts do not share them: {}",
                        sources[k].label,
                        renamed.join(", ")
                    ),
                });
            }
            if own {
                notes.push(Note {
                    severity: Severity::Info,
                    source: Some(k),
                    message: format!(
                        "{}: scripts' own resource files and name pointed at data/{}/ and {merged}",
                        sources[k].label, sources[k].dir
                    ),
                });
            }
            continue;
        }
        fixes[k] = Fix::default();
        notes.push(Note {
            severity: Severity::Error,
            source: Some(k),
            message: format!(
                "{} is left out: {}; keep it as its own resource",
                sources[k].label,
                why.join("; ")
            ),
        });
        sources[k].left_out = Some(why.join("; "));
    }
    fixes
}

/// Whether a file is a streamed asset (streamed by name from stream/), as opposed to data a
/// manifest line loads by path.
fn is_asset(rel: &str) -> bool {
    let e = crate::ext_of(rel);
    crate::is_streamed(&e) || e == "ymf"
}

/// The picked resources in the order the server starts them: load order, with each one's
/// dependencies among them started before it. Also the names started early that way.
fn start_order(
    ws: &Workspace,
    idx: Vec<usize>,
    reads: Vec<Read>,
) -> (Vec<usize>, Vec<Read>, Vec<String>) {
    let n = idx.len();
    let pos: HashMap<String, usize> = idx
        .iter()
        .enumerate()
        .map(|(k, &i)| (ws.resources[i].name.to_ascii_lowercase(), k))
        .collect();
    let deps: Vec<Vec<usize>> = reads
        .iter()
        .map(|rd| {
            let Some(m) = rd.manifest.as_ref() else { return Vec::new() };
            m.directives
                .iter()
                .filter(|d| matches!(role(&d.name), Role::Dependencies))
                .flat_map(|d| d.strings(0))
                .filter_map(|p| pos.get(&p.to_ascii_lowercase()).copied())
                .filter(|&k| !reads[k].escrowed && reads[k].manifest.is_some())
                .collect()
        })
        .collect();
    fn start(k: usize, deps: &[Vec<usize>], started: &mut [bool], order: &mut Vec<usize>) {
        if started[k] {
            return;
        }
        started[k] = true;
        for &d in &deps[k] {
            start(d, deps, started, order);
        }
        order.push(k);
    }
    let mut started = vec![false; n];
    let mut order = Vec::with_capacity(n);
    for k in 0..n {
        start(k, &deps, &mut started, &mut order);
    }
    let mut early = Vec::new();
    for (at, &k) in order.iter().enumerate() {
        if order[..at].iter().any(|&o| o > k) {
            early.push(ws.resources[idx[k]].name.clone());
        }
    }
    let mut slots: Vec<Option<Read>> = reads.into_iter().map(Some).collect();
    let reads = order.iter().map(|&k| slots[k].take().expect("each once")).collect();
    let idx = order.iter().map(|&k| idx[k]).collect();
    (idx, reads, early)
}

/// A Lua script of a source whose scripts are rewritten, as rewritten.
fn rewritten(fix: &crate::luafix::Fix, it: &Item) -> Option<std::sync::Arc<Vec<u8>>> {
    if fix.is_noop() || !it.rel.ends_with(".lua") {
        return None;
    }
    let text = String::from_utf8_lossy(&std::fs::read(&it.path).ok()?).into_owned();
    crate::luafix::rewrite(&text, fix).ok().map(|t| std::sync::Arc::new(t.into_bytes()))
}

/// Every string a script in the workspace holds that could be a resource name (quoted on
/// its own, `exports.name`), with the resources whose scripts hold it, lowercase. A resource
/// named that way is looked up by its name somewhere: `GetResourceState('x')`,
/// `exports['x']`, or a table of names a library walks (`Config.Interiors = { ['x'] = ... }`).
fn named_by_scripts(ws: &Workspace) -> HashMap<String, Vec<String>> {
    let found: Vec<(String, String)> = ws
        .resources
        .par_iter()
        .flat_map_iter(|r| {
            let mut seen = HashSet::new();
            // Scripts only: a manifest names resources too (dependencies), which is no lookup.
            let scripts = manifest::list(&r.root).into_iter().filter(|i| {
                i.rel.ends_with(".lua") && !manifest::MANIFESTS.contains(&i.rel.as_str())
            });
            for it in scripts {
                let Ok(b) = std::fs::read(&it.path) else { continue };
                names_in(&String::from_utf8_lossy(&b).to_ascii_lowercase(), &mut seen);
            }
            let me = r.name.clone();
            seen.into_iter().map(move |n| (n, me.clone()))
        })
        .collect();
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for (n, by) in found {
        map.entry(n).or_default().push(by);
    }
    map
}

/// The strings in a lowercase Lua text shaped like resource names, and `exports.name` names.
fn names_in(l: &str, out: &mut HashSet<String>) {
    let b = l.as_bytes();
    let ok = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.');
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"') => {
                let mut j = i + 1;
                while j < b.len() && ok(b[j]) {
                    j += 1;
                }
                if j < b.len() && b[j] == q && j > i + 1 && j - i <= 65 {
                    out.insert(l[i + 1..j].to_string());
                    i = j + 1;
                    continue;
                }
                // Not a name: step over the string.
                while j < b.len() && b[j] != q && b[j] != b'\n' {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                i = j + 1;
            }
            b'e' if l[i..].starts_with("exports.") => {
                let s = i + 8;
                let e = s + b[s..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
                    .count();
                if e > s {
                    out.insert(l[s..e].to_string());
                }
                i = e.max(i + 1);
            }
            _ => i += 1,
        }
    }
}

/// What one source contributes, read in parallel.
struct Read {
    escrowed: bool,
    manifest: Option<Manifest>,
    items: Vec<Item>,
}

fn read_source(root: &Path) -> Read {
    let escrowed = root.join(ESCROW_FILE).is_file();
    let items: Vec<Item> = manifest::list(root)
        .into_iter()
        .filter(|i| {
            let mut segs = i.rel.split('/');
            segs.next_back();
            !segs.any(skipped_dir)
        })
        .collect();
    Read { escrowed, manifest: Manifest::read(root), items }
}

/// Works out the merge of the workspace's resources at `picked` (indices, any order) into one.
pub fn plan(ws: &Workspace, picked: &[usize], opts: &Options) -> Result<Plan, String> {
    valid_name(&opts.name)?;
    let mut idx: Vec<usize> = picked.iter().copied().filter(|&i| i < ws.resources.len()).collect();
    idx.sort_unstable();
    idx.dedup();
    if idx.len() < 2 {
        return Err("pick at least two resources to merge".into());
    }
    let parent = opts.parent.clone().unwrap_or_else(|| ws.root.join(DEFAULT_CATEGORY));
    let dest = parent.join(&opts.name);
    let replaces = dest.exists();
    if replaces && !(opts.replace && is_merge(&dest)) {
        return Err(if is_merge(&dest) {
            format!("{} is an earlier merge: allow replacing it to merge again", dest.display())
        } else {
            format!("{} already exists and is not a merge: choose another name", dest.display())
        });
    }
    let dest_key = norm(&dest.to_string_lossy());
    if let Some(r) = ws.resources.iter().find(|r| {
        r.name.eq_ignore_ascii_case(&opts.name) && norm(&r.root.to_string_lossy()) != dest_key
    }) {
        return Err(format!(
            "{} is already a resource's name; the server starts one resource per name",
            r.label()
        ));
    }
    // The destination and earlier merges are never sources (a pattern like `*` picks them).
    let mut skipped_merges = Vec::new();
    idx.retain(|&i| {
        let r = &ws.resources[i];
        let out = norm(&r.root.to_string_lossy()) == dest_key || is_merge(&r.root);
        if out {
            skipped_merges.push(r.label());
        }
        !out
    });
    if idx.len() < 2 {
        return Err(
            "pick at least two resources to merge (earlier merges are not merged again)".into()
        );
    }

    let reads: Vec<Read> = idx.par_iter().map(|&i| read_source(&ws.resources[i].root)).collect();
    // The order the server starts them in: each in load order, but a resource another picked
    // one depends on is started first, as the server starts a resource's dependencies before
    // it (a shared library before the maps that use it).
    let (idx, reads, moved_up) = start_order(ws, idx, reads);

    let mut notes = Vec::new();
    let mut used_dirs: HashSet<String> = HashSet::new();
    let mut sources: Vec<Source> = idx
        .iter()
        .zip(&reads)
        .enumerate()
        .map(|(k, (&i, rd))| {
            let r = &ws.resources[i];
            let mut dir = r.name.clone();
            let mut n = 2;
            while !used_dirs.insert(dir.to_ascii_lowercase()) {
                dir = format!("{}_{n}", r.name);
                n += 1;
            }
            if rd.escrowed {
                notes.push(Note {
                    severity: Severity::Error,
                    source: Some(k),
                    message: format!(
                        "{} is escrowed: its files only decrypt under its own name, so it is left out; keep it as its own resource",
                        r.label()
                    ),
                });
            } else if rd.manifest.is_none() {
                notes.push(Note {
                    severity: Severity::Error,
                    source: Some(k),
                    message: format!("{} has no readable manifest; left out", r.label()),
                });
            }
            if !r.enabled {
                notes.push(Note {
                    severity: Severity::Info,
                    source: Some(k),
                    message: format!(
                        "{} is switched off in the workspace but merged at its place in the order",
                        r.label()
                    ),
                });
            }
            Source {
                name: r.name.clone(),
                label: r.label(),
                root: r.root.clone(),
                order: i,
                enabled: r.enabled,
                dir,
                escrowed: rd.escrowed,
                left_out: if rd.escrowed {
                    Some("escrowed".into())
                } else if rd.manifest.is_none() {
                    Some("no manifest".into())
                } else {
                    None
                },
                streamed: 0,
                kept: 0,
                unreferenced: 0,
            }
        })
        .collect();
    // A resource another one checks or calls by name (GetResourceState, GetResourceMetadata,
    // exports) has to keep its name: a map library enables its fixes only for maps running
    // under theirs.
    let named = named_by_scripts(ws);
    for (k, src) in sources.iter_mut().enumerate() {
        if src.left_out.is_some() {
            continue;
        }
        let Some(by) = named.get(&src.name.to_ascii_lowercase()) else { continue };
        let by: Vec<&str> =
            by.iter().filter(|b| !b.eq_ignore_ascii_case(&src.name)).map(String::as_str).collect();
        if by.is_empty() {
            continue;
        }
        let why = format!(
            "the scripts of {} name it (GetResourceState, exports, a table of resource names), so it has to keep its own name",
            by.iter().take(4).copied().collect::<Vec<_>>().join(", ")
        );
        notes.push(Note {
            severity: Severity::Warning,
            source: Some(k),
            message: format!("{} is left out: {why}; keep it as its own resource", src.label),
        });
        src.left_out = Some(why);
    }
    let fixes: Vec<crate::luafix::Fix> = if opts.scripts {
        script_fixes(&reads, &mut sources, &mut notes, &opts.name)
    } else {
        // Without its scripts a resource does not work as it did (entity sets, doors,
        // elevators, settings), so one that has any is left out to run on its own.
        for (k, src) in sources.iter_mut().enumerate() {
            let Some(m) = reads[k].manifest.as_ref().filter(|_| src.left_out.is_none()) else {
                continue;
            };
            let mut kinds: Vec<&str> = m
                .directives
                .iter()
                .filter(|d| matches!(role(&d.name), Role::Script(_) | Role::UiPage))
                .map(|d| d.name.as_str())
                .collect();
            if kinds.is_empty() {
                continue;
            }
            kinds.sort_unstable();
            kinds.dedup();
            let why = format!(
                "it has scripts ({}), which a merge without scripts would drop",
                kinds.join(", ")
            );
            notes.push(Note {
                severity: Severity::Warning,
                source: Some(k),
                message: format!(
                    "{} is left out: {why}; run it as its own resource, or merge with scripts carried",
                    src.label
                ),
            });
            src.left_out = Some(why);
        }
        vec![Default::default(); sources.len()]
    };
    for label in &skipped_merges {
        notes.push(Note {
            severity: Severity::Info,
            source: None,
            message: format!(
                "{label} is a merge itself (or the destination) and is not taken as a source"
            ),
        });
    }
    for name in &moved_up {
        notes.push(Note {
            severity: Severity::Info,
            source: None,
            message: format!(
                "{name} is merged ahead of the picked resources that depend on it, as the server starts a dependency first"
            ),
        });
    }
    let ok: Vec<bool> = sources.iter().map(|s| s.left_out.is_none()).collect();
    let live = |k: usize| ok[k];
    if (0..sources.len()).filter(|&k| live(k)).count() < 2 {
        return Err(
            "fewer than two of the picked resources can be merged (escrowed, without a manifest, or with scripts that cannot share a resource)"
                .into(),
        );
    }

    // Files under stream/ a manifest names by path (`files` lines, and `data_file` lines other
    // than archetype requests: audio data and wave packs, meta files): loaded from that path,
    // not streamed by name, so each keeps one path of its own in the merge, which its copy and
    // every line naming it share, and never overrides or is overridden.
    //
    // Those that are not streamed assets (audio data, wave packs, timecycle and other meta)
    // are moved out of stream/ to `data/<source>/`, where the game does not also try to
    // stream them by name; a line naming any streamed asset keeps its files in stream/.
    let (pinned, moved): (Vec<HashSet<usize>>, Vec<HashSet<usize>>) = reads
        .iter()
        .enumerate()
        .map(|(k, rd)| {
            let mut set = HashSet::new();
            let mut out = HashSet::new();
            let mut stay = HashSet::new();
            let Some(m) = rd.manifest.as_ref().filter(|_| live(k)) else { return (set, out) };
            let pos: HashMap<&str, usize> =
                rd.items.iter().enumerate().map(|(n, i)| (i.rel.as_str(), n)).collect();
            let mut add = |hits: Vec<&Item>| {
                let hits: Vec<&Item> =
                    hits.into_iter().filter(|h| h.rel.starts_with("stream/")).collect();
                let all_data = hits.iter().all(|h| !is_asset(&h.rel));
                for h in hits {
                    if let Some(&n) = pos.get(h.rel.as_str()) {
                        set.insert(n);
                        if all_data {
                            out.insert(n);
                        } else {
                            stay.insert(n);
                        }
                    }
                }
            };
            for d in &m.directives {
                match role(&d.name) {
                    Role::Files => {
                        for p in d.strings(0) {
                            let pat = norm(&tidy(p));
                            add(rd.items.iter().filter(|i| glob::matches(&pat, &i.rel)).collect());
                        }
                    }
                    Role::DataFile => {
                        let kind = d.first().unwrap_or("");
                        if kind.eq_ignore_ascii_case("DLC_ITYP_REQUEST") {
                            continue;
                        }
                        for p in d.strings(1) {
                            add(manifest::resolve(kind, &tidy(p), &rd.items));
                        }
                    }
                    _ => {}
                }
            }
            out.retain(|n| !stay.contains(n));
            (set, out)
        })
        .unzip();

    // How many sources ship each map manifest name.
    let mut ymf_count: HashMap<&str, usize> = HashMap::new();
    for rd in reads.iter().enumerate().filter(|(k, _)| live(*k)).map(|(_, r)| r) {
        let mut seen = HashSet::new();
        for it in
            rd.items.iter().filter(|i| i.rel.starts_with("stream/") && i.rel.ends_with(".ymf"))
        {
            let name = it.rel.rsplit('/').next().unwrap_or(&it.rel);
            if seen.insert(name) {
                *ymf_count.entry(name).or_default() += 1;
            }
        }
    }

    // Streamed files: by name, the last source's copy wins; within one source, the last path.
    let mut by_name: HashMap<&str, Vec<(usize, &Item)>> = HashMap::new();
    let mut copies: Vec<FileCopy> = Vec::new();
    // Where each map manifest goes: a manifest line naming one by path follows it.
    let mut ymf_to: HashMap<(usize, &str), String> = HashMap::new();
    for (k, rd) in reads.iter().enumerate().filter(|(k, _)| live(*k)) {
        let mut mine: HashMap<&str, &Item> = HashMap::new();
        for (n, it) in rd.items.iter().enumerate() {
            if !it.rel.starts_with("stream/") || not_streamed(&it.rel) {
                continue;
            }
            // A map manifest is streamed by name even where a manifest line names it by path,
            // so it is never kept at its path as other named files are.
            if pinned[k].contains(&n) && !it.rel.ends_with(".ymf") {
                let to = format!(
                    "{}/{}/{}",
                    if moved[k].contains(&n) { "data" } else { "stream" },
                    sources[k].dir,
                    &original_rel(&sources[k].root, it)[7..]
                );
                copies.push(FileCopy {
                    from: it.path.clone(),
                    to,
                    size: it.size,
                    source: k,
                    content: None,
                });
                continue;
            }
            let name = it.rel.rsplit('/').next().unwrap_or(&it.rel);
            if name.ends_with(".ymf") {
                // A map's manifest belongs to its own map files: every pack's
                // `_manifest.ymf`, or two of one name, would collapse into one. Each keeps its
                // own, under a name of its own.
                let orig = original_rel(&sources[k].root, it);
                let (folder, file) = orig[7..].rsplit_once('/').unwrap_or(("", &orig[7..]));
                let stem = &file[..file.len() - 4];
                let rename = name == "_manifest.ymf" || ymf_count.get(name).is_some_and(|&c| c > 1);
                let file = if rename {
                    format!("{stem}_{}.ymf", sources[k].dir)
                } else {
                    file.to_string()
                };
                let to = if folder.is_empty() {
                    format!("stream/{}/{file}", sources[k].dir)
                } else {
                    format!("stream/{}/{folder}/{file}", sources[k].dir)
                };
                sources[k].streamed += 1;
                sources[k].kept += 1;
                ymf_to.insert((k, it.rel.as_str()), to.clone());
                copies.push(FileCopy {
                    from: it.path.clone(),
                    to,
                    size: it.size,
                    source: k,
                    content: None,
                });
                continue;
            }
            sources[k].streamed += 1;
            if let Some(prev) = mine.insert(name, it) {
                notes.push(Note {
                    severity: Severity::Warning,
                    source: Some(k),
                    message: format!(
                        "{} streams {name} twice ({} and {}); the merge keeps {}",
                        sources[k].label, prev.rel, it.rel, it.rel
                    ),
                });
            }
        }
        for (name, it) in mine {
            by_name.entry(name).or_default().push((k, it));
        }
    }
    // The kept copy of each name: its source and where it now lies.
    let mut kept: HashMap<String, String> = HashMap::new();
    let mut overrides = Vec::new();
    let mut names: Vec<&str> = by_name.keys().copied().collect();
    names.sort_unstable();
    for name in &names {
        let prov = &by_name[name];
        let (wk, wi) = *prov.last().expect("one provider at least");
        let rest = original_rel(&sources[wk].root, wi);
        let to = format!("stream/{}/{}", sources[wk].dir, after_stream(&rest).unwrap_or(&rest));
        sources[wk].kept += 1;
        kept.insert(name.to_string(), to.clone());
        copies.push(FileCopy {
            from: wi.path.clone(),
            to,
            size: wi.size,
            source: wk,
            content: None,
        });
        if prov.len() > 1 {
            overrides.push(Override {
                name: name.to_string(),
                winner: (wk, wi.path.clone()),
                losers: prov[..prov.len() - 1].iter().map(|(k, i)| (*k, i.path.clone())).collect(),
                identical: false,
            });
        }
    }
    // Same bytes in every copy: nothing is lost by the override.
    overrides.par_iter_mut().for_each(|o| {
        let Ok(w) = std::fs::metadata(&o.winner.1) else { return };
        if o.losers.iter().any(|(_, p)| std::fs::metadata(p).map_or(true, |m| m.len() != w.len())) {
            return;
        }
        let Ok(wb) = std::fs::read(&o.winner.1) else { return };
        o.identical = o.losers.iter().all(|(_, p)| std::fs::read(p).is_ok_and(|b| b == wb));
    });

    // Names also streamed by resources outside the merge.
    let picked_set: HashSet<usize> = idx.iter().copied().collect();
    let last = (0..sources.len()).filter(|&k| live(k)).map(|k| sources[k].order).max().unwrap_or(0);
    let mut others: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, r) in ws.resources.iter().enumerate() {
        // An earlier merge being replaced is not outside it.
        if r.enabled && !picked_set.contains(&i) && norm(&r.root.to_string_lossy()) != dest_key {
            for a in &r.assets {
                others.entry(a.name.as_str()).or_default().push(i);
            }
        }
    }
    let mut outside = Vec::new();
    for name in &names {
        let Some(os) = others.get(name) else { continue };
        let src_order = sources[by_name[name].last().expect("one").0].order;
        for &o in os {
            let before = o > src_order;
            let after = o > last;
            outside.push(Outside {
                name: name.to_string(),
                resource: o,
                label: ws.resources[o].label(),
                after,
                changes: before != after,
            });
        }
    }
    let changed = outside.iter().filter(|o| o.changes).count();
    if changed > 0 {
        notes.push(Note {
            severity: Severity::Warning,
            source: None,
            message: format!(
                "{changed} streamed names are shared with resources outside the merge started between the sources: with the merged resource in the last source's place, which copy wins changes for them (see the outside list)"
            ),
        });
    }

    // Manifests.
    let mut is_map = false;
    let mut lua54 = false;
    let mut ui_page: Option<String> = None;
    // Each dependency with the source that named it.
    let mut deps: Vec<(String, usize)> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut data_files: Vec<(String, String)> = Vec::new();
    let mut scripts: Vec<(&'static str, Vec<String>)> = Vec::new();
    // What the merged resource itself satisfies: the live sources' names and what they
    // `provide`. An escrowed source stays a resource of its own, so a dependency on it stays.
    let mut merged_names: HashSet<String> = (0..sources.len())
        .filter(|&k| live(k))
        .map(|k| sources[k].name.to_ascii_lowercase())
        .collect();
    for k in (0..sources.len()).filter(|&k| live(k)) {
        merged_names.extend(provides(reads[k].manifest.as_ref().expect("live")));
    }
    let mut data_seen: HashSet<(String, String)> = HashSet::new();
    let mut copied: HashSet<String> = copies.iter().map(|c| c.to.to_ascii_lowercase()).collect();

    for k in (0..sources.len()).filter(|&k| live(k)) {
        let rd = &reads[k];
        let m = rd.manifest.as_ref().expect("live");
        let root = sources[k].root.clone();
        let dir = sources[k].dir.clone();
        let label = sources[k].label.clone();
        let prefix = format!("data/{dir}/");
        // Files outside stream/ this source's manifest refers to.
        let mut wanted: HashSet<usize> = HashSet::new();
        let pos: HashMap<&str, usize> =
            rd.items.iter().enumerate().map(|(n, i)| (i.rel.as_str(), n)).collect();
        // Marks the files a path names for copying (scripts kept in stream/ included);
        // `false` when it names none, and the entry is dropped.
        let mark = |hits: Vec<&Item>, wanted: &mut HashSet<usize>| {
            let any = !hits.is_empty();
            for h in hits {
                if let Some(&n) = pos.get(h.rel.as_str()) {
                    wanted.insert(n);
                }
            }
            any
        };
        let mut missing: Vec<String> = Vec::new();
        // Where this source's files under stream/ that a line names were copied: `data` when
        // every one was moved out of stream/, else `stream`.
        let place = |hits: &[&Item]| -> &'static str {
            let all =
                hits.iter().all(|h| pos.get(h.rel.as_str()).is_some_and(|n| moved[k].contains(n)));
            if all && !hits.is_empty() { "data" } else { "stream" }
        };
        let glob_hits = |pattern: &str| -> Vec<&Item> {
            let p = norm(pattern);
            rd.items.iter().filter(|i| glob::matches(&p, &i.rel)).collect()
        };
        let mut dropped: Vec<String> = Vec::new();
        let mut had_scripts: Vec<String> = Vec::new();
        for d in &m.directives {
            match role(&d.name) {
                Role::Header => {}
                Role::Map => {
                    is_map |= d.first().is_some_and(|v| v.eq_ignore_ascii_case("yes"));
                }
                Role::DataFile => {
                    let kind = d.first().unwrap_or("").to_string();
                    for p in d.strings(1) {
                        let t = tidy(p);
                        let ityp = kind.eq_ignore_ascii_case("DLC_ITYP_REQUEST");
                        let named = manifest::resolve(&kind, &t, &rd.items);
                        if !named.is_empty()
                            && named.iter().all(|h| ymf_to.contains_key(&(k, h.rel.as_str())))
                        {
                            for h in named {
                                let path = ymf_to[&(k, h.rel.as_str())].clone();
                                let key = (kind.to_ascii_uppercase(), path.to_ascii_lowercase());
                                if data_seen.insert(key) {
                                    data_files.push((kind.clone(), path));
                                }
                            }
                            continue;
                        }
                        let path = if let Some(rest) = after_stream(&t) {
                            let name = rest.rsplit('/').next().unwrap_or(rest).to_ascii_lowercase();
                            let found = !manifest::resolve(&kind, &t, &rd.items).is_empty();
                            // Only ever this source's own file: an archetype request by name
                            // takes the kept copy of a name this source streams itself; never
                            // another source's file because the names match.
                            match kept.get(&name) {
                                Some(to) if ityp && found && !glob::is_glob(rest) => to.clone(),
                                _ if found => {
                                    let hits = manifest::resolve(&kind, &t, &rd.items);
                                    format!("{}/{dir}/{rest}", place(&hits))
                                }
                                _ => {
                                    missing.push(format!("data_file {kind} '{t}'"));
                                    continue;
                                }
                            }
                        } else {
                            let hits = manifest::resolve(&kind, &t, &rd.items);
                            if hits.is_empty() && !ityp {
                                missing.push(format!("data_file {kind} '{t}'"));
                                continue;
                            }
                            let in_stream =
                                hits.iter().filter(|h| h.rel.starts_with("stream/")).count();
                            if hits.is_empty() && kind.eq_ignore_ascii_case("DLC_ITYP_REQUEST") {
                                // Requested by name from the streaming system.
                                t.clone()
                            } else if in_stream > 0 && in_stream == hits.len() {
                                // Named without its folder, found in this source's stream/: an
                                // archetype request takes the kept copy of that name; any other
                                // kind this source's own file, at the path it is copied to.
                                let h = hits[0];
                                let name = h.rel.rsplit('/').next().unwrap_or("");
                                match kept.get(name) {
                                    Some(to) if ityp => to.clone(),
                                    _ => format!(
                                        "{}/{dir}/{}",
                                        place(&hits),
                                        &original_rel(&root, h)[7..]
                                    ),
                                }
                            } else {
                                mark(hits, &mut wanted);
                                format!("{prefix}{t}")
                            }
                        };
                        let key = (kind.to_ascii_uppercase(), path.to_ascii_lowercase());
                        if data_seen.insert(key) {
                            data_files.push((kind.clone(), path));
                        }
                    }
                }
                Role::Files => {
                    for p in d.strings(0) {
                        let t = tidy(p);
                        if !glob::is_glob(&t)
                            && let Some(to) = ymf_to.get(&(k, norm(&t).as_str()))
                        {
                            files.push(to.clone());
                            continue;
                        }
                        if let Some(rest) = after_stream(&t) {
                            // Copied to this path with the streamed files.
                            let hits = glob_hits(&t);
                            if hits.is_empty() {
                                missing.push(format!("files '{t}'"));
                            } else {
                                files.push(format!("{}/{dir}/{rest}", place(&hits)));
                            }
                            continue;
                        }
                        if mark(glob_hits(&t), &mut wanted) {
                            files.push(format!("{prefix}{t}"));
                        } else {
                            missing.push(format!("files '{t}'"));
                        }
                    }
                }
                Role::Dependencies => {
                    for p in d.strings(0) {
                        let base = p.trim_start_matches('/');
                        let is_merged = merged_names.contains(&p.to_ascii_lowercase());
                        let known = deps.iter().any(|x| x.0.eq_ignore_ascii_case(p));
                        if !is_merged && !known && !base.is_empty() {
                            deps.push((p.to_string(), k));
                        }
                    }
                }
                Role::Script(kind) if opts.scripts => {
                    let mut list = Vec::new();
                    for p in d.strings(0) {
                        let t = tidy(p);
                        if let Some(rest) = t.strip_prefix('@') {
                            let (res, file) = rest.split_once('/').unwrap_or((rest, ""));
                            let other = (0..sources.len())
                                .find(|&o| live(o) && sources[o].name.eq_ignore_ascii_case(res));
                            let Some(o) = other else {
                                // Another resource's file: still loaded from there.
                                if ws.find(res).is_none() {
                                    notes.push(Note {
                                        severity: Severity::Warning,
                                        source: Some(k),
                                        message: format!(
                                            "{label}: {} '{t}' imports from {res}, which is not a resource in the workspace; the script fails to load unless the server has it",
                                            d.name
                                        ),
                                    });
                                }
                                list.push(t.clone());
                                continue;
                            };
                            // A merged source's file: copied from it, under its folder.
                            let pat = norm(file);
                            let hits: Vec<&Item> = reads[o]
                                .items
                                .iter()
                                .filter(|i| glob::matches(&pat, &i.rel))
                                .collect();
                            if hits.is_empty() {
                                missing.push(format!("{} '{t}'", d.name));
                                continue;
                            }
                            for h in hits {
                                let to = format!(
                                    "data/{}/{}",
                                    sources[o].dir,
                                    original_rel(&sources[o].root, h)
                                );
                                if copied.insert(to.to_ascii_lowercase()) {
                                    copies.push(FileCopy {
                                        from: h.path.clone(),
                                        to,
                                        size: h.size,
                                        source: o,
                                        content: rewritten(&fixes[o], h),
                                    });
                                }
                            }
                            list.push(format!("data/{}/{}", sources[o].dir, file));
                        } else if mark(glob_hits(&t), &mut wanted) {
                            list.push(format!("{prefix}{t}"));
                        } else {
                            missing.push(format!("{} '{t}'", d.name));
                        }
                    }
                    had_scripts.push(d.name.clone());
                    match scripts.iter_mut().find(|(n, _)| *n == kind) {
                        Some((_, v)) => v.extend(list),
                        None => scripts.push((kind, list)),
                    }
                }
                Role::Script(_) => had_scripts.push(d.name.clone()),
                Role::Lua54 if opts.scripts => {
                    lua54 |= d.first().is_some_and(|v| v.eq_ignore_ascii_case("yes"));
                }
                Role::Lua54 => {}
                Role::UiPage if opts.scripts => {
                    let t = tidy(d.first().unwrap_or(""));
                    if !mark(glob_hits(&t), &mut wanted) {
                        missing.push(format!("ui_page '{t}'"));
                    } else if ui_page.is_some() {
                        notes.push(Note {
                            severity: Severity::Warning,
                            source: Some(k),
                            message: format!(
                                "{label}: ui_page '{t}' left out; a resource has one page and an earlier source's is kept"
                            ),
                        });
                    } else {
                        ui_page = Some(format!("{prefix}{t}"));
                    }
                }
                Role::UiPage => had_scripts.push(d.name.clone()),
                Role::Dropped(sev, why) => {
                    dropped.push(d.name.clone());
                    notes.push(Note {
                        severity: sev,
                        source: Some(k),
                        message: format!("{label}: {} (line {}) left out: {why}", d.name, d.line),
                    });
                }
            }
        }
        if !had_scripts.is_empty() {
            had_scripts.sort_unstable();
            had_scripts.dedup();
            notes.push(Note {
                severity: Severity::Warning,
                source: Some(k),
                message: if opts.scripts {
                    format!(
                        "{label}: scripts carried ({}) under {prefix}; a script that uses its resource's name (GetCurrentResourceName, LoadResourceFile, exports, events named after it) needs editing",
                        had_scripts.join(", ")
                    )
                } else {
                    format!(
                        "{label}: scripts left out ({}); merge with scripts carried, or keep a copy of the resource with only its scripts",
                        had_scripts.join(", ")
                    )
                },
            });
        }
        if !missing.is_empty() {
            notes.push(Note {
                severity: Severity::Warning,
                source: Some(k),
                message: format!(
                    "{label}: left out, as they name no file in the original resource either (already broken there): {}",
                    missing.join(", ")
                ),
            });
        }
        // Copy what the manifest refers to (a script kept in stream/ too); count the rest.
        let mut unref = 0;
        for (n, it) in rd.items.iter().enumerate() {
            if manifest::MANIFESTS.contains(&it.rel.as_str()) {
                continue;
            }
            // Scripts that reach their own files by path may load any of them, listed or not.
            let own_files = !fixes[k].own.is_empty() && !it.rel.starts_with("stream/");
            if wanted.contains(&n) || own_files {
                let to = format!("{prefix}{}", original_rel(&root, it));
                if copied.insert(to.to_ascii_lowercase()) {
                    let content = rewritten(&fixes[k], it);
                    let size = content.as_ref().map_or(it.size, |c| c.len() as u64);
                    copies.push(FileCopy { from: it.path.clone(), to, size, source: k, content });
                }
            } else if !it.rel.starts_with("stream/") {
                unref += 1;
            }
        }
        sources[k].unreferenced = unref;
        if unref > 0 {
            notes.push(Note {
                severity: Severity::Info,
                source: Some(k),
                message: format!(
                    "{label}: {unref} files outside stream/ that its manifest never loads are not copied"
                ),
            });
        }
    }
    // Dependencies nothing provides: the server refuses to start a resource over one.
    // Build and server constraints (`/server:`, `/gameBuild:`, `/onesync`) are not resources.
    let unknown: Vec<usize> = (0..deps.len())
        .filter(|&n| !deps[n].0.starts_with('/'))
        .filter(|&n| ws.find(&deps[n].0).is_none())
        .collect();
    if !unknown.is_empty() {
        let provided: HashSet<String> = ws
            .resources
            .par_iter()
            .filter_map(|r| Manifest::read(&r.root))
            .flat_map_iter(|m| provides(&m).collect::<Vec<_>>())
            .collect();
        let mut gone = HashSet::new();
        for &n in &unknown {
            let (dep, k) = &deps[n];
            if provided.contains(&dep.to_ascii_lowercase()) {
                continue;
            }
            notes.push(Note {
                severity: if opts.keep_missing_deps { Severity::Error } else { Severity::Warning },
                source: Some(*k),
                message: if opts.keep_missing_deps {
                    format!(
                        "{}: dependency '{dep}' is not a resource in the workspace and nothing provides it; kept, so the server will refuse to start the merged resource until it is added",
                        sources[*k].label
                    )
                } else {
                    format!(
                        "{}: dependency '{dep}' dropped: no resource in the workspace is named so or provides it, and the server refuses to start a resource whose dependency is missing",
                        sources[*k].label
                    )
                },
            });
            gone.insert(n);
        }
        if !opts.keep_missing_deps {
            let mut n = 0;
            deps.retain(|_| {
                n += 1;
                !gone.contains(&(n - 1))
            });
        }
    }
    // A dependency on a source left out of the merge stays: that resource has to stay on the
    // server and start before the merged one.
    for (dep, k) in &deps {
        if let Some(o) =
            sources.iter().find(|s| s.left_out.is_some() && s.name.eq_ignore_ascii_case(dep))
        {
            notes.push(Note {
                severity: Severity::Warning,
                source: Some(*k),
                message: format!(
                    "{}: depends on {}, which is left out of the merge, so the merged resource depends on it too: keep {} on the server and ensure it before {} (see the server.cfg lines)",
                    sources[*k].label, o.name, o.name, opts.name
                ),
            });
        }
    }
    let deps: Vec<String> = deps.into_iter().map(|d| d.0).collect();
    // Every data_file line checked against what the merged resource will hold: an audio data
    // line whose `.rel` is not there crashes the client's data file mounter, so the merge is
    // refused; every file a line loads is shipped by a `files` line.
    let after: Vec<Item> = copies
        .iter()
        .map(|c| Item { rel: norm(&c.to), path: PathBuf::from(&c.to), size: c.size })
        .collect();
    let mut checked = Vec::with_capacity(data_files.len());
    for (kind, mut path) in std::mem::take(&mut data_files) {
        if kind.eq_ignore_ascii_case("DLC_ITYP_REQUEST") {
            checked.push((kind, path));
            continue;
        }
        let up = kind.to_ascii_uppercase();
        let audio = up.starts_with("AUDIO_") && up.ends_with("DATA");
        // Audio data is named without its version and `.rel`: `x_game.dat`, not
        // `x_game.dat151.rel`.
        if audio
            && let Some(i) = path.to_ascii_lowercase().rfind(".dat")
            && path[i + 4..].to_ascii_lowercase().ends_with(".rel")
            && path[i + 4..path.len() - 4].bytes().all(|b| b.is_ascii_digit())
        {
            path.truncate(i + 4);
        }
        let hits = manifest::resolve(&up, &path, &after);
        if hits.is_empty() {
            notes.push(Note {
                severity: Severity::Error,
                source: None,
                message: format!(
                    "data_file {kind} '{path}' left out: no file for it in the merged resource{}",
                    if audio {
                        " (an audio data line needs its .rel at the path plus a version, such as 151.rel; mounting one without it crashes the client)"
                    } else {
                        ""
                    }
                ),
            });
            continue;
        }
        for h in hits {
            if !files.iter().any(|f| glob::matches(&norm(f), &h.rel)) {
                files.push(h.path.to_string_lossy().into_owned());
            }
        }
        checked.push((kind, path));
    }
    data_files = checked;
    files.sort_unstable_by_key(|f| f.to_ascii_lowercase());
    files.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    // Overridden copies whose content differed: worth knowing what was lost.
    let lost = overrides.iter().filter(|o| !o.identical).count();
    if lost > 0 {
        notes.push(Note {
            severity: Severity::Info,
            source: None,
            message: format!(
                "{lost} streamed names differ between sources; each keeps the copy of the source started last, as the server streamed it"
            ),
        });
    }

    // The manifest.
    let mut s = format!(
        "-- {}: merged by Athanor from {} resources, in start order.\n",
        opts.name,
        sources.iter().filter(|x| x.left_out.is_none()).count()
    );
    s.push_str(
        "-- Where several stream one file name, the copy of the one started last is kept.\n",
    );
    for (k, src) in sources.iter().enumerate() {
        if live(k) {
            s.push_str(&format!("--   {}. {}\n", k + 1, src.label));
        } else {
            s.push_str(&format!("--   {}. {} (left out)\n", k + 1, src.label));
        }
    }
    s.push_str("\nfx_version 'cerulean'\ngame 'gta5'\n");
    if lua54 {
        s.push_str("lua54 'yes'\n");
    }
    if is_map || names.iter().any(|n| n.ends_with(".ymap")) {
        s.push_str("this_is_a_map 'yes'\n");
    }
    let list = |head: &str, v: &[String]| {
        let mut o = format!("\n{head} {{\n");
        for x in v {
            o.push_str(&format!("    {},\n", quote(x)));
        }
        o.push_str("}\n");
        o
    };
    if !deps.is_empty() {
        s.push_str(&list("dependencies", &deps));
    }
    // The merged resources' names, so a resource outside the merge that depends on one (a map
    // on a shared library) still starts: the server takes a provided name as the resource.
    let provided: Vec<&Source> =
        (0..sources.len()).filter(|&k| live(k)).map(|k| &sources[k]).collect();
    s.push('\n');
    for src in provided {
        s.push_str(&format!("provide {}\n", quote(&src.name)));
    }
    if !files.is_empty() {
        s.push_str(&list("files", &files));
    }
    if !data_files.is_empty() {
        s.push('\n');
        for (k, p) in &data_files {
            s.push_str(&format!("data_file {} {}\n", quote(k), quote(p)));
        }
    }
    for (head, v) in &scripts {
        if !v.is_empty() {
            s.push_str(&list(head, v));
        }
    }
    if let Some(p) = &ui_page {
        s.push_str(&format!("\nui_page {}\n", quote(p)));
    }

    notes.sort_by_key(|n| std::cmp::Reverse(n.severity));
    Ok(Plan {
        name: opts.name.clone(),
        dest,
        replaces,
        sources,
        copies,
        overrides,
        outside,
        notes,
        manifest: s,
    })
}

/// Builds the merged resource: everything goes into a hidden folder beside the destination
/// first (hidden folders are never loaded), copied in parallel, and is moved into place once
/// complete, replacing an earlier merge only then. The sources are only read.
pub fn write(plan: &Plan) -> std::io::Result<Written> {
    use std::io::{Error, ErrorKind};
    let parent = plan.dest.parent().ok_or_else(|| Error::other("no parent folder"))?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".{}.athanor-partial", plan.name));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    let mut dirs: Vec<PathBuf> =
        plan.copies.iter().filter_map(|c| Path::new(&c.to).parent().map(|d| tmp.join(d))).collect();
    dirs.push(tmp.clone());
    dirs.sort_unstable();
    dirs.dedup();
    let build = || -> std::io::Result<Written> {
        for d in &dirs {
            std::fs::create_dir_all(d)?;
        }
        let bytes = plan
            .copies
            .par_iter()
            .map(|c| {
                match &c.content {
                    Some(b) => {
                        std::fs::write(tmp.join(&c.to), b.as_slice()).map(|_| b.len() as u64)
                    }
                    None => std::fs::copy(&c.from, tmp.join(&c.to)),
                }
                .map_err(|e| Error::new(e.kind(), format!("copying {}: {e}", c.from.display())))
            })
            .try_reduce(|| 0, |a, b| Ok(a + b))?;
        std::fs::write(tmp.join("fxmanifest.lua"), &plan.manifest)?;
        let rec = Record {
            name: plan.name.clone(),
            sources: plan
                .sources
                .iter()
                .filter(|s| s.left_out.is_none())
                .map(|s| s.name.clone())
                .collect(),
            roots: plan
                .sources
                .iter()
                .filter(|s| s.left_out.is_none())
                .map(|s| s.root.to_string_lossy().into_owned())
                .collect(),
        };
        let text = toml::to_string_pretty(&rec).map_err(Error::other)?;
        std::fs::write(tmp.join(RECORD_FILE), text)?;
        Ok(Written { files: plan.copies.len(), bytes })
    };
    let w = match build() {
        Ok(w) => w,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
    };
    if plan.dest.exists() {
        if !is_merge(&plan.dest) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                format!("{} exists and is not a merge", plan.dest.display()),
            ));
        }
        let old = parent.join(format!(".{}.athanor-old", plan.name));
        if old.exists() {
            std::fs::remove_dir_all(&old)?;
        }
        std::fs::rename(&plan.dest, &old)?;
        if let Err(e) = std::fs::rename(&tmp, &plan.dest) {
            let _ = std::fs::rename(&old, &plan.dest);
            return Err(e);
        }
        let _ = std::fs::remove_dir_all(&old);
    } else {
        std::fs::rename(&tmp, &plan.dest)?;
    }
    Ok(w)
}

/// After a merge inside the workspace: the workspace read again, the merged resource placed
/// right after the last source and switched on, the sources switched off, and that saved. The
/// sources' folders are not touched; switching them back on undoes it.
pub fn adopt(root: &Path, plan: &Plan) -> std::io::Result<Workspace> {
    let mut ws = Workspace::open(root);
    let key = |p: &Path| norm(&p.to_string_lossy());
    let dest = key(&plan.dest);
    let Some(m) = ws.resources.iter().position(|r| key(&r.root) == dest) else {
        return Err(std::io::Error::other(format!(
            "{} is not inside the workspace {}",
            plan.dest.display(),
            root.display()
        )));
    };
    let srcs: HashSet<String> =
        plan.sources.iter().filter(|s| s.left_out.is_none()).map(|s| key(&s.root)).collect();
    for r in ws.resources.iter_mut() {
        if srcs.contains(&key(&r.root)) {
            r.enabled = false;
        }
    }
    ws.resources[m].enabled = true;
    if let Some(last) = ws.resources.iter().rposition(|r| srcs.contains(&key(&r.root))) {
        let to = if m < last { last } else { last + 1 };
        ws.move_resource(m, to.min(ws.resources.len() - 1));
    }
    ws.save()?;
    Ok(ws)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(base: &Path, rel: &str, manifest: &str, files: &[(&str, &[u8])]) {
        let d = base.join(rel);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("fxmanifest.lua"), manifest).unwrap();
        for (f, b) in files {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b).unwrap();
        }
    }

    #[test]
    fn merges_in_load_order_and_reports() {
        let base = std::env::temp_dir().join(format!("athanor-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("resources");
        res(
            &root,
            "[mlo]/aa_house",
            "fx_version 'cerulean'\ngame 'gta5'\nthis_is_a_map 'yes'\n\
             data_file 'DLC_ITYP_REQUEST' 'stream/house.ytyp'\n\
             files { 'data/interiorproxies.meta' }\n\
             data_file 'INTERIOR_PROXY_ORDER_FILE' 'data/interiorproxies.meta'\n\
             client_script 'client.lua'\ndependency '/gameBuild:2944'\n\
             dependencies { 'nowhere_mapdata', 'cc_other', 'dd_escrow' }\n\
             file 'stream/audio/door_game.dat151.rel'\n\
             data_file 'AUDIO_GAMEDATA' 'stream/audio/door_game.dat'\n\
             data_file 'DLC_ITYP_REQUEST' 'stream/gone.ytyp'\n\
             data_file 'AUDIO_SOUNDDATA' 'stream/audio/door_sounds.dat54.rel'\n\
             data_file 'AUDIO_WAVEPACK' 'stream/audio/sfx/dlc_missing'\n\
             data_file 'AUDIO_WAVEPACK' 'audio/sfx/dlc_gone'\n\
             data_file 'SCENARIO_POINTS_OVERRIDE_PSO_FILE' 'stream/scenario/pala.ymt'\n\
             data_file 'INTERIOR_PROXY_ORDER_FILE' 'stream/interiorproxies.meta'\n\
             data_file 'DLC_ITYP_REQUEST' 'stream/shop.ytyp'\n",
            &[
                ("stream/house.ytyp", b"h"),
                ("stream/Shared.ymap", b"old"),
                ("stream/same.ytd", b"same"),
                ("data/interiorproxies.meta", b"<x/>"),
                ("client.lua", b"print(1)"),
                ("stream/main.lua", b"a"),
                ("stream/audio/door_game.dat151.rel", b"aa"),
                ("stream/audio/door_sounds.dat54.rel", b"s"),
                ("readme.txt", b"hi"),
            ],
        );
        res(
            &root,
            "[mlo]/bb_shop",
            "fx_version 'cerulean'\ngame 'gta5'\ndata_file 'DLC_ITYP_REQUEST' 'stream/sub/shop.ytyp'\ndependency 'aa_house'\n\
             client_scripts { 'stream/main.lua', '@aa_house/client.lua' }\n\
             server_script 'version_check.lua'\n\
             files { 'stream/Audio/*.rel' }\n\
             data_file 'AUDIO_GAMEDATA' 'stream/Audio/door_game.dat'\n",
            &[
                ("stream/sub/shop.ytyp", b"s"),
                ("stream/main.lua", b"b"),
                ("stream/Audio/door_game.dat151.rel", b"bb"),
                ("stream/pala.ymt", b"region"),
                ("stream/interiorproxies.meta", b"<x/>"),
                ("stream/sub/shared.ymap", b"new"),
                ("stream/same.ytd", b"same"),
            ],
        );
        res(&root, "[mlo]/cc_other", "fx_version 'cerulean'\n", &[("stream/shared.ymap", b"o")]);
        res(
            &root,
            "[mlo]/dd_escrow",
            "fx_version 'cerulean'\n",
            &[(".fxap", b"x"), ("stream/e.ydr", b"e")],
        );
        std::fs::write(
            base.join("server.cfg"),
            "ensure aa_house\nensure cc_other\nensure bb_shop\nensure dd_escrow\n",
        )
        .unwrap();
        let ws = Workspace::open(&root);
        let at = |n: &str| ws.find(n).unwrap();
        let picked = [at("bb_shop"), at("dd_escrow"), at("aa_house")];
        let opts = Options {
            name: "mlo_pack".into(),
            parent: None,
            scripts: true,
            replace: false,
            keep_missing_deps: false,
        };
        let p = plan(&ws, &picked, &opts).unwrap();
        assert_eq!(p.sources.len(), 3);
        assert!(p.sources[2].escrowed);
        // shared.ymap: bb_shop starts last, so its copy wins; same.ytd is identical.
        let sh = p.overrides.iter().find(|o| o.name == "shared.ymap").unwrap();
        assert_eq!(p.sources[sh.winner.0].name, "bb_shop");
        assert!(!sh.identical);
        assert!(p.overrides.iter().find(|o| o.name == "same.ytd").unwrap().identical);
        // cc_other sits between them: it won over aa_house's copy before; bb_shop's copy is kept
        // and wins anyway, so nothing changes.
        assert_eq!(p.outside.len(), 1);
        assert!(!p.outside[0].changes && !p.outside[0].after);
        let m = &p.manifest;
        assert!(m.contains("this_is_a_map 'yes'"));
        assert!(m.contains("'stream/aa_house/house.ytyp'"), "{m}");
        assert!(m.contains("'stream/bb_shop/sub/shop.ytyp'"));
        assert!(m.contains("'data/aa_house/data/interiorproxies.meta'"));
        assert!(m.contains("'/gameBuild:2944'"));
        // Satisfied inside the merge: dropped; missing everywhere: dropped and reported; outside
        // the merge (an escrowed source included): kept.
        assert!(!m.contains("    'aa_house',") && !m.contains("nowhere_mapdata"), "{m}");
        assert!(m.contains("'cc_other'") && m.contains("'dd_escrow'"));
        assert!(p.notes.iter().any(|n| n.message.contains("depends on dd_escrow")));
        let cfg = p.config_lines();
        assert!(
            cfg.find("ensure dd_escrow").unwrap() < cfg.find("ensure mlo_pack").unwrap(),
            "{cfg}"
        );
        assert!(p.notes.iter().any(|n| n.message.contains("'nowhere_mapdata' dropped")));
        let keep = Options { keep_missing_deps: true, ..opts.clone() };
        assert!(plan(&ws, &picked, &keep).unwrap().manifest.contains("'nowhere_mapdata'"));
        assert!(m.contains("'data/aa_house/client.lua'"));
        assert!(
            p.notes.iter().any(|n| n.severity == Severity::Error && n.message.contains("escrowed"))
        );
        assert!(p.notes.iter().any(|n| n.message.contains("scripts carried")));
        assert!(!p.copies.iter().any(|c| c.to.contains("readme")));

        // Audio named by path keeps its folder, one per source, and neither overrides the other.
        assert!(m.contains("'data/aa_house/audio/door_game.dat151.rel'"), "{m}");
        assert!(m.contains("'AUDIO_GAMEDATA' 'data/aa_house/audio/door_game.dat'"));
        assert!(m.contains("'data/bb_shop/Audio/*.rel'"));
        assert!(m.contains("'AUDIO_GAMEDATA' 'data/bb_shop/Audio/door_game.dat'"));
        assert!(!p.overrides.iter().any(|o| o.name.contains("door_game")));
        assert!(!m.contains("gone.ytyp"));
        // Wave pack folders that do not exist are left out and reported.
        assert!(!m.contains("dlc_missing") && !m.contains("dlc_gone"));
        assert!(p.notes.iter().any(|n| n.message.contains("'stream/audio/sfx/dlc_missing'")));
        assert!(p.notes.iter().any(|n| n.message.contains("'audio/sfx/dlc_gone'")));
        // A line dead in its own resource never takes another source's file of that name.
        assert!(!m.contains("'SCENARIO_POINTS_OVERRIDE_PSO_FILE'"), "{m}");
        assert!(!m.contains("'INTERIOR_PROXY_ORDER_FILE' 'stream/"));
        assert!(!m.contains("'DLC_ITYP_REQUEST' 'stream/bb_shop/sub/shop.ytyp'\ndata_file 'DLC_ITYP_REQUEST' 'stream/bb_shop/sub/shop.ytyp'"));
        assert_eq!(m.matches("'stream/bb_shop/sub/shop.ytyp'").count(), 1);
        assert!(p.notes.iter().any(|n| n.message.contains("'stream/scenario/pala.ymt'")));
        assert!(p.notes.iter().any(|n| n.message.contains("'stream/interiorproxies.meta'")));
        assert!(p.notes.iter().any(|n| n.message.contains("'stream/shop.ytyp'")));
        // An audio line naming its .rel is named without it, and its file is shipped.
        assert!(m.contains("'AUDIO_SOUNDDATA' 'data/aa_house/audio/door_sounds.dat'\n"), "{m}");
        assert!(m.contains("    'data/aa_house/audio/door_sounds.dat54.rel',"));
        assert!(p.notes.iter().any(|n| n.message.contains("'stream/gone.ytyp'")));
        let w = write(&p).unwrap();
        assert_eq!(w.files, p.copies.len());
        let dest = root.join("[merged]/mlo_pack");
        assert_eq!(std::fs::read(dest.join("stream/bb_shop/sub/shared.ymap")).unwrap(), b"new");
        assert!(!dest.join("stream/aa_house/Shared.ymap").exists());
        assert!(dest.join("data/aa_house/data/interiorproxies.meta").is_file());
        assert_eq!(
            std::fs::read(dest.join("data/aa_house/audio/door_game.dat151.rel")).unwrap(),
            b"aa"
        );
        assert_eq!(
            std::fs::read(dest.join("data/bb_shop/Audio/door_game.dat151.rel")).unwrap(),
            b"bb"
        );
        // The sources are untouched.
        assert!(root.join("[mlo]/aa_house/stream/Shared.ymap").is_file());
        // Again only with replacing allowed; with scripts it carries client.lua.
        assert!(plan(&ws, &picked, &opts).is_err());
        let ws2 = Workspace::open(&root);
        let picked2: Vec<usize> =
            ["aa_house", "bb_shop"].iter().map(|n| ws2.find(n).unwrap()).collect();
        let opts2 = Options { scripts: true, replace: true, ..opts };
        let p2 = plan(&ws2, &picked2, &opts2).unwrap();
        // An earlier merge is never taken as a source.
        let every: Vec<usize> = (0..ws2.resources.len()).collect();
        let pe = plan(&ws2, &every, &opts2).unwrap();
        assert!(!pe.sources.iter().any(|s| s.name == "mlo_pack"));
        assert!(p2.manifest.contains("client_scripts {\n    'data/aa_house/client.lua',"));
        write(&p2).unwrap();
        assert!(dest.join("data/aa_house/client.lua").is_file());
        // Scripts kept in stream/ are copied where the manifest names them, each pack's own;
        // a script naming no file is left out and reported.
        let m2 = &p2.manifest;
        assert!(m2.contains("'data/bb_shop/stream/main.lua'"), "{m2}");
        assert!(m2.contains("'data/aa_house/client.lua'"));
        assert!(!m2.contains("version_check"));
        assert!(p2.notes.iter().any(|n| n.message.contains("server_script 'version_check.lua'")));
        assert_eq!(std::fs::read(dest.join("data/bb_shop/stream/main.lua")).unwrap(), b"b");
        assert!(!dest.join("stream/bb_shop/main.lua").exists());
        assert!(!p2.overrides.iter().any(|o| o.name == "main.lua"));
        assert!(!root.join("[merged]/.mlo_pack.athanor-old").exists());
        // A merge from before the rename is still one.
        let pack = root.join("[merged]/mlo_pack");
        std::fs::rename(pack.join(RECORD_FILE), pack.join(OLD_RECORD_FILE)).unwrap();
        assert!(is_merge(&pack) && record(&pack).is_some());
        // Adopted: placed after bb_shop, the sources off.
        let ws3 = adopt(&root, &p2).unwrap();
        let names: Vec<(&str, bool)> =
            ws3.resources.iter().map(|r| (r.name.as_str(), r.enabled)).collect();
        let pos = |n: &str| names.iter().position(|x| x.0 == n).unwrap();
        assert_eq!(pos("mlo_pack"), pos("bb_shop") + 1);
        assert!(!names[pos("aa_house")].1 && !names[pos("bb_shop")].1 && names[pos("mlo_pack")].1);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn keeps_map_manifests_and_leaves_out_scripts_that_clash() {
        let base = std::env::temp_dir().join(format!("athanor-merge2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("resources");
        let lua = "fx_version 'cerulean'\nclient_script 'cl.lua'\n";
        res(
            &root,
            "a1",
            lua,
            &[("cl.lua", b"Config = {}\nESX = nil\n"), ("stream/_manifest.ymf", b"a")],
        );
        res(
            &root,
            "b2",
            lua,
            &[("cl.lua", b"ESX = nil\nlocal x = 1\n"), ("stream/_manifest.ymf", b"b")],
        );
        res(
            &root,
            "c3",
            lua,
            &[("cl.lua", b"Config = {}\nfunction Foo() end\n"), ("stream/c.ydr", b"c")],
        );
        res(
            &root,
            "d4",
            lua,
            &[("cl.lua", b"local f = LoadResourceFile('d4', 'x.json')\n"), ("stream/d.ydr", b"d")],
        );
        res(
            &root,
            "e5",
            "fx_version 'cerulean'\nui_page 'ui.html'\nclient_script '@ox_lib/init.lua'\n",
            &[("ui.html", b"<p/>")],
        );
        res(&root, "f6", "fx_version 'cerulean'\nui_page 'ui.html'\n", &[("ui.html", b"<p/>")]);
        res(
            &root,
            "g7",
            "fx_version 'cerulean'\nfile 'stream/_manifest.ymf'\n\
             data_file 'CONTENT_UNLOCKING_META_FILE' 'stream/_manifest.ymf'\n",
            &[("stream/g.ydr", b"g"), ("stream/_manifest.ymf", b"g")],
        );
        res(&root, "h8", "fx_version 'cerulean'\n", &[("stream/h.ydr", b"h")]);
        res(
            &root,
            "i9",
            lua,
            &[("cl.lua", b"local f = LoadResourceFile(GetCurrentResourceName(), 'a/' .. n)\n")],
        );
        res(&root, "m12", "fx_version 'cerulean'\n", &[("stream/m.ydr", b"m")]);
        res(&root, "n13", lua, &[("cl.lua", b"local maps = { [\"m12\"] = true }\n")]);
        res(&root, "j10", lua, &[("cl.lua", b"exports('open', function() end)\n")]);
        res(&root, "k11", lua, &[("cl.lua", b"local L0_1\nL0_1 = LoadResourceFile\n")]);
        // A shared library started last by name, which a1 depends on: merged first, so its
        // Config keeps its name and a1's is renamed.
        res(
            &root,
            "zz_lib",
            "fx_version 'cerulean'\nclient_script 'cl.lua'\n",
            &[("cl.lua", b"Config = {}\n"), ("stream/z.ydr", b"z")],
        );
        std::fs::write(
            root.join("a1/fxmanifest.lua"),
            "fx_version 'cerulean'\nclient_script 'cl.lua'\ndependency 'zz_lib'\n",
        )
        .unwrap();
        let ws = Workspace::open(&root);
        let all: Vec<usize> = (0..ws.resources.len()).collect();
        let opts = Options {
            name: "pack".into(),
            parent: None,
            scripts: true,
            replace: false,
            keep_missing_deps: false,
        };
        let p = plan(&ws, &all, &opts).unwrap();
        let out = |n: &str| p.sources.iter().find(|s| s.name == n).unwrap().left_out.clone();
        for n in ["a1", "b2", "c3", "d4", "e5", "zz_lib"] {
            assert!(out(n).is_none(), "{n}: {:?}", out(n));
        }
        assert!(out("f6").unwrap().contains("ui_page"));
        assert!(out("i9").unwrap().contains("built at run time"));
        assert!(out("j10").unwrap().contains("registers exports"));
        assert!(out("m12").unwrap().contains("the scripts of n13 name it"));
        assert!(out("n13").is_none());
        assert!(out("k11").unwrap().contains("another name"));
        assert_eq!(p.sources[0].name, "zz_lib");
        assert!(!p.manifest.contains("dependency 'zz_lib'"));
        assert!(p.manifest.contains("provide 'zz_lib'\nprovide 'a1'\n"), "{}", p.manifest);
        let body = |to: &str| {
            let c = p.copies.iter().find(|c| c.to == to).unwrap();
            String::from_utf8(c.content.as_ref().unwrap().to_vec()).unwrap()
        };
        assert!(p.copies.iter().find(|c| c.to == "data/zz_lib/cl.lua").unwrap().content.is_none());
        assert_eq!(body("data/a1/cl.lua"), "Config_a1 = {}\nESX = nil\n");
        assert_eq!(body("data/c3/cl.lua"), "Config_c3 = {}\nfunction Foo() end\n");
        assert_eq!(
            body("data/d4/cl.lua"),
            "local f = LoadResourceFile('pack', 'data/d4/x.json')\n"
        );
        assert!(p.notes.iter().any(|n| n.message.contains("imports from ox_lib")));
        // Each map manifest kept under a name of its own.
        let tos: Vec<&str> = p.copies.iter().map(|c| c.to.as_str()).collect();
        assert!(tos.contains(&"stream/a1/_manifest_a1.ymf"), "{tos:?}");
        assert!(tos.contains(&"stream/b2/_manifest_b2.ymf"));
        // One a manifest line names by path is renamed too, and the lines follow it.
        assert!(tos.contains(&"stream/g7/_manifest_g7.ymf"));
        let m = &p.manifest;
        assert!(m.contains("'CONTENT_UNLOCKING_META_FILE' 'stream/g7/_manifest_g7.ymf'"), "{m}");
        assert!(m.contains("    'stream/g7/_manifest_g7.ymf',") && !m.contains("_manifest.ymf"));
        assert!(!tos.iter().any(|t| t.starts_with("data/i9")));
        // Without scripts carried, a resource with scripts runs on its own.
        let three = [ws.find("a1").unwrap(), ws.find("g7").unwrap(), ws.find("h8").unwrap()];
        let p = plan(&ws, &three, &Options { scripts: false, ..opts }).unwrap();
        assert!(p.sources[0].left_out.as_ref().unwrap().contains("has scripts"));
        assert!(p.sources[1].left_out.is_none() && p.sources[2].left_out.is_none());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn names() {
        assert!(valid_name("my_mlos-1.0").is_ok());
        assert!(valid_name("").is_err());
        assert!(valid_name("a b").is_err());
        assert!(valid_name(".x").is_err());
    }
}
