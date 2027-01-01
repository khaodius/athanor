//! `fxmanifest.lua`: reading, validating and generating it.
//!
//! Validation checks what the server and client would trip over: a `data_file` naming nothing,
//! a `data_file` the clients never download because no `files` entry covers it, meta and audio
//! files lying in the resource with no `data_file` to load them, streamable assets outside
//! `stream/` (FiveM streams only that folder), `files` patterns matching nothing, and the
//! manifest's own header. Generation writes a fresh manifest from what the resource holds, or
//! adds what is missing to the one there, leaving its scripts and comments as they are.

use std::path::{Path, PathBuf};

use crate::glob::{self, norm};
use crate::lua::{self, Directive, quote};

/// The manifests FiveM reads, newest first.
pub const MANIFESTS: [&str; 2] = ["fxmanifest.lua", "__resource.lua"];

/// `fx_version` values FiveM accepts, oldest first.
pub const FX_VERSIONS: [&str; 4] = ["adamant", "bodacious", "cerulean", "pebble"];

/// How serious a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// One finding about a resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub severity: Severity,
    pub message: String,
    /// The file it is about, relative to the resource, `/` separated.
    pub path: Option<String>,
    /// The manifest line it is about.
    pub line: Option<u32>,
    /// What it does in game and how to fix it.
    pub detail: String,
}

impl Issue {
    fn new(severity: Severity, message: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { severity, message: message.into(), path: None, line: None, detail: detail.into() }
    }
    fn at(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }
    fn line(mut self, line: u32) -> Self {
        self.line = Some(line);
        self
    }
}

/// One file of a resource.
#[derive(Debug, Clone)]
pub struct Item {
    /// Relative to the resource, lowercase, `/` separated.
    pub rel: String,
    pub path: PathBuf,
    pub size: u64,
}

/// Every file in a resource, sorted by relative path. Hidden folders (`.git`) are skipped.
pub fn list(root: &Path) -> Vec<Item> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                let rel =
                    p.strip_prefix(root).map(|r| norm(&r.to_string_lossy())).unwrap_or_default();
                let size = e.metadata().map_or(0, |m| m.len());
                out.push(Item { rel, path: p, size });
            }
        }
    }
    out.sort_unstable_by(|a, b| a.rel.cmp(&b.rel));
    out
}

/// A `data_file` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataFile {
    pub kind: String,
    pub path: String,
    pub line: u32,
}

/// A manifest as read.
#[derive(Debug, Clone)]
pub struct Manifest {
    /// `fxmanifest.lua` or `__resource.lua`.
    pub file: &'static str,
    pub text: String,
    pub directives: Vec<Directive>,
}

impl Manifest {
    /// The manifest of the resource at `root`, if it has one.
    pub fn read(root: &Path) -> Option<Self> {
        MANIFESTS.into_iter().find_map(|m| {
            let bytes = std::fs::read(root.join(m)).ok()?;
            Some(Self::parse(m, String::from_utf8_lossy(&bytes).into_owned()))
        })
    }

    pub fn parse(file: &'static str, text: String) -> Self {
        let directives = lua::parse(&text);
        Self { file, text, directives }
    }

    fn named<'a>(&'a self, names: &'a [&'a str]) -> impl Iterator<Item = &'a Directive> + 'a {
        self.directives.iter().filter(move |d| names.contains(&d.name.as_str()))
    }

    pub fn fx_version(&self) -> Option<&str> {
        self.named(&["fx_version"]).find_map(Directive::first)
    }

    pub fn games(&self) -> Vec<&str> {
        self.named(&["game", "games"]).flat_map(|d| d.strings(0)).collect()
    }

    /// Whether `this_is_a_map 'yes'` is set.
    pub fn is_map(&self) -> bool {
        self.named(&["this_is_a_map"])
            .any(|d| d.first().is_some_and(|v| v.eq_ignore_ascii_case("yes")))
    }

    /// The `data_file` entries, one per path (a table gives several).
    pub fn data_files(&self) -> Vec<DataFile> {
        self.named(&["data_file"])
            .flat_map(|d| {
                let kind = d.first().unwrap_or("").to_string();
                d.strings(1)
                    .map(move |p| DataFile {
                        kind: kind.clone(),
                        path: p.to_string(),
                        line: d.line,
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The `file`/`files` patterns, with their lines.
    pub fn files(&self) -> Vec<(String, u32)> {
        self.named(&["file", "files"])
            .flat_map(|d| d.strings(0).map(|s| (s.to_string(), d.line)).collect::<Vec<_>>())
            .collect()
    }

    /// Whether any `files` pattern covers the relative path `rel`.
    pub fn ships(&self, rel: &str) -> bool {
        self.files().iter().any(|(p, _)| glob::matches(&norm(p), rel))
    }
}

/// The `data_file` type a file is loaded as, by its name: what a generated manifest declares
/// for it and what validation expects to find. `None` for files that need no entry.
pub fn data_kind(rel: &str) -> Option<&'static str> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let in_stream = rel.starts_with("stream/") || rel.contains("/stream/");
    let pat = |p: &str| glob::matches(p, name);
    Some(match () {
        _ if name.ends_with(".dat151.rel") => "AUDIO_GAMEDATA",
        _ if name.ends_with(".dat54.rel") => "AUDIO_SOUNDDATA",
        _ if name.ends_with(".dat10.rel") => "AUDIO_SYNTHDATA",
        _ if name.ends_with(".dat15.rel") => "AUDIO_DYNAMIXDATA",
        _ if name.ends_with(".dat16.rel") => "AUDIO_SPEECHDATA",
        _ if in_stream => return None,
        _ if pat("*handling*.meta") => "HANDLING_FILE",
        _ if pat("carcols*.meta") => "CARCOLS_FILE",
        _ if pat("carvariations*.meta") => "VEHICLE_VARIATION_FILE",
        _ if pat("vehiclelayouts*.meta") => "VEHICLE_LAYOUTS_FILE",
        _ if pat("vehicles*.meta") => "VEHICLE_METADATA_FILE",
        _ if pat("dlctext*.meta") => "DLCTEXT_FILE",
        _ if pat("pedpersonality*.meta") => "PED_PERSONALITY_FILE",
        _ if pat("peds*.meta") => "PED_METADATA_FILE",
        _ if pat("pedalternatevariations*.meta") => "ALTERNATE_VARIATIONS_FILE",
        _ if pat("shop_vehicle*.meta") => "VEHICLE_SHOP_DLC_FILE",
        _ if pat("vfxvehicleinfo*.meta") => "VFXVEHICLEINFO_FILE",
        _ if pat("weaponanimations*.meta") => "WEAPON_ANIMATIONS_FILE",
        _ if pat("weaponarchetypes*.meta") => "WEAPON_METADATA_FILE",
        _ if pat("weaponcomponents*.meta") => "WEAPONCOMPONENTSINFO_FILE",
        _ if pat("loadouts*.meta") => "LOADOUTS_FILE",
        _ if pat("pickups*.meta") => "DLC_WEAPON_PICKUPS",
        _ if pat("explosion*.meta") => "EXPLOSION_INFO_FILE",
        _ if pat("weapon*.meta") => "WEAPONINFO_FILE",
        _ if pat("contentunlocks*.meta") => "CONTENT_UNLOCKING_META_FILE",
        _ if pat("interiorproxies*.meta") => "INTERIOR_PROXY_ORDER_FILE",
        _ if pat("timecycle_mods*.xml") || pat("*timecyclemods*.xml") => "TIMECYCLEMOD_FILE",
        _ if pat("*.ytyp") => "DLC_ITYP_REQUEST",
        _ => return None,
    })
}

/// The `data_file` type a resource's file is loaded as: by what it holds when it is a data
/// table this crate reads (so `data/mycar.meta` holding handling is a `HANDLING_FILE`, and a
/// file named `weapons_x.meta` holding components is not a `WEAPONINFO_FILE`), else by its
/// name as [`data_kind`].
pub fn data_kind_of(item: &Item) -> Option<&'static str> {
    let by_name = data_kind(&item.rel);
    let in_stream = item.rel.starts_with("stream/") || item.rel.contains("/stream/");
    if in_stream || !(item.rel.ends_with(".meta") || item.rel.ends_with(".xml")) {
        return by_name;
    }
    if by_name.is_some_and(|k| k.starts_with("AUDIO_") || k == "DLC_ITYP_REQUEST") {
        return by_name;
    }
    match sniffed(item) {
        Some(t) => Some(t.data_kind()),
        None => by_name,
    }
}

/// The data table a file holds, read from its first bytes.
fn sniffed(item: &Item) -> Option<crate::addon::Table> {
    use std::io::Read;
    let mut f = std::fs::File::open(&item.path).ok()?;
    let mut buf = [0u8; 4096];
    let n = f.read(&mut buf).ok()?;
    let head = &buf[..n];
    let text = String::from_utf8_lossy(head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head));
    crate::addon::Table::of_root(crate::xml::root_name(&text)?)
}

/// The order data files of these types are loaded in, as the game's own DLC packs list them:
/// a vehicle's layouts before the vehicles that use them, handling before vehicles, kits and
/// variations after; weapon components and archetypes before the weapons that use them.
pub fn load_rank(kind: &str) -> u8 {
    match kind.to_ascii_uppercase().as_str() {
        "DLC_ITYP_REQUEST" => 0,
        "VEHICLE_LAYOUTS_FILE" => 1,
        "HANDLING_FILE" => 2,
        "VEHICLE_METADATA_FILE" => 3,
        "CARCOLS_FILE" => 4,
        "VEHICLE_VARIATION_FILE" => 5,
        "WEAPONCOMPONENTSINFO_FILE" => 6,
        "WEAPON_METADATA_FILE" => 7,
        "WEAPON_ANIMATIONS_FILE" => 8,
        "WEAPONINFO_FILE" => 9,
        "LOADOUTS_FILE" | "DLC_WEAPON_PICKUPS" => 10,
        _ => 11,
    }
}

fn is_audio_data(kind: &str) -> bool {
    kind.starts_with("AUDIO_") && kind.ends_with("DATA")
}

/// The path a `data_file` names for a file: audio data drops the `NNN.rel` its file has
/// (`x_game.dat151.rel` is named `x_game.dat`), a wave pack is its folder.
fn data_path(kind: &str, rel: &str) -> String {
    if is_audio_data(kind)
        && let Some(i) = rel.rfind(".dat")
    {
        return rel[..i + 4].to_string();
    }
    rel.to_string()
}

/// The resource's files a `data_file` entry refers to.
pub(crate) fn resolve<'a>(kind: &str, path: &str, items: &'a [Item]) -> Vec<&'a Item> {
    let p = norm(path);
    if kind == "AUDIO_WAVEPACK" {
        let dir = format!("{}/", p.trim_end_matches('/'));
        return items.iter().filter(|i| i.rel.starts_with(&dir)).collect();
    }
    if kind == "DLC_ITYP_REQUEST" {
        // Requested by name from the streaming system: any `.ytyp` of that name will do.
        let name = p.rsplit('/').next().unwrap_or(&p);
        let name = if name.ends_with(".ytyp") { name.to_string() } else { format!("{name}.ytyp") };
        let exact: Vec<_> = items.iter().filter(|i| i.rel == p).collect();
        if !exact.is_empty() {
            return exact;
        }
        return items.iter().filter(|i| i.rel.rsplit('/').next() == Some(name.as_str())).collect();
    }
    items
        .iter()
        .filter(|i| {
            if glob::is_glob(&p) {
                glob::matches(&p, &i.rel)
            } else if is_audio_data(kind) {
                i.rel == p
                    || i.rel.strip_prefix(p.as_str()).is_some_and(|rest| {
                        let digits = rest.trim_end_matches(".rel");
                        rest.ends_with(".rel")
                            && !digits.is_empty()
                            && digits.bytes().all(|b| b.is_ascii_digit())
                    })
            } else {
                i.rel == p
            }
        })
        .collect()
}

/// The folders holding `.awc` files outside `stream/`: wave packs.
fn wave_packs(items: &[Item]) -> Vec<String> {
    let mut v: Vec<String> = items
        .iter()
        .filter(|i| i.rel.ends_with(".awc") && !i.rel.starts_with("stream/"))
        .filter_map(|i| i.rel.rsplit_once('/').map(|(d, _)| d.to_string()))
        .collect();
    v.dedup();
    v.sort_unstable();
    v.dedup();
    v
}

/// Checks a resource's manifest against its files.
pub fn validate(root: &Path) -> Vec<Issue> {
    let items = list(root);
    let Some(m) = Manifest::read(root) else {
        return vec![Issue::new(
            Severity::Error,
            "No fxmanifest.lua or __resource.lua",
            "FiveM only starts folders with a manifest, so nothing in this one streams or runs. \
             Fix: generate one (Preview a fresh manifest, or ath fivem manifest --generate --write).",
        )];
    };
    validate_with(&m, &items)
}

/// [`validate`] over a manifest and listing already read.
pub fn validate_with(m: &Manifest, items: &[Item]) -> Vec<Issue> {
    use Severity::{Error, Info, Warning};
    let mut out = Vec::new();
    let mf = m.file;
    if mf == "__resource.lua" {
        out.push(
            Issue::new(
                Warning,
                "__resource.lua is the old manifest name",
                "The server still reads it but logs a deprecation warning, and newer features \
                 (lua54, escrow, game-specific builds) need fxmanifest.lua. Fix: rename it to \
                 fxmanifest.lua and add fx_version 'cerulean' and game 'gta5' at the top.",
            )
            .at(mf),
        );
    }
    if mf == "fxmanifest.lua" {
        match m.fx_version() {
            None => out.push(
                Issue::new(
                    Error,
                    "No fx_version line",
                    "The server refuses to start a resource whose fxmanifest.lua has no \
                     fx_version, so none of its maps or files load. Fix: add fx_version \
                     'cerulean' as the first line (Add what is missing does this).",
                )
                .at(mf),
            ),
            Some(v) if !FX_VERSIONS.contains(&v) => out.push(
                Issue::new(
                    Error,
                    format!("Unknown fx_version '{v}'"),
                    format!(
                        "The server does not know this version and will not start the resource. \
                         Fix: use one of {} (cerulean for current servers).",
                        FX_VERSIONS.join(", ")
                    ),
                )
                .at(mf),
            ),
            _ => {}
        }
        if m.games().is_empty() {
            out.push(
                Issue::new(
                    Warning,
                    "No game line",
                    "Without game 'gta5' the server warns on start and RedM servers would try \
                     to load it too. Fix: add game 'gta5' under fx_version.",
                )
                .at(mf),
            );
        }
    }

    let streamed_maps =
        items.iter().any(|i| i.rel.starts_with("stream/") && i.rel.ends_with(".ymap"));
    if streamed_maps && !m.is_map() {
        out.push(
            Issue::new(
                Warning,
                "Streams .ymap files without this_is_a_map 'yes'",
                "Without it the client does not rebuild its map store when the resource starts \
                 or restarts, so edited maps can show the old buildings, missing collisions or \
                 floating props until a reconnect. Fix: add this_is_a_map 'yes'.",
            )
            .at(mf),
        );
    }

    // data_file entries: each must name something, and clients must download it.
    let dfs = m.data_files();
    let mut seen = std::collections::HashSet::new();
    let mut loaded = std::collections::HashSet::new();
    for d in &dfs {
        if !seen.insert((d.kind.to_ascii_uppercase(), norm(&d.path))) {
            out.push(
                Issue::new(
                    Warning,
                    format!("{} '{}' is declared twice", d.kind, d.path),
                    "The file is loaded twice: for handling, carcols and audio data the second \
                     load can duplicate entries or log errors. Fix: delete the repeated line.",
                )
                .at(mf)
                .line(d.line),
            );
        }
        let hits = resolve(&d.kind, &d.path, items);
        if hits.is_empty() {
            out.push(
                Issue::new(
                    Error,
                    format!("data_file {} '{}' matches no file", d.kind, d.path),
                    "The client looks for this file and fails to load it: vehicles fall back to \
                     default handling or colours, sounds are silent, archetypes are missing. \
                     Fix: correct the path (it is relative to the resource; audio data drops \
                     the .151.rel/.54.rel part) or remove the line.",
                )
                .at(mf)
                .line(d.line),
            );
            continue;
        }
        for h in &hits {
            loaded.insert(h.rel.as_str());
            if let Some(t) = sniffed(h)
                && !t.data_kind().eq_ignore_ascii_case(&d.kind)
            {
                out.push(
                    Issue::new(
                        Error,
                        format!("{} is loaded as {} but holds {}", h.rel, d.kind, t.label()),
                        format!(
                            "The game reads the file with the wrong loader, which finds nothing it \
                             knows in it: its {} are never loaded (vehicles missing, default \
                             handling, invisible weapons). Fix: change the line to data_file '{}' \
                             '{}'.",
                            t.label(),
                            t.data_kind(),
                            d.path
                        ),
                    )
                    .at(h.rel.clone())
                    .line(d.line),
                );
            }
            let needs_files = d.kind != "DLC_ITYP_REQUEST" && !h.rel.starts_with("stream/");
            if needs_files && !m.ships(&h.rel) {
                out.push(
                    Issue::new(
                        Error,
                        format!("{} is loaded as {} but never sent to players", h.rel, d.kind),
                        "data_file only tells the client to load the file; only files listed in \
                         files { } are downloaded. Players never get it, so it works for nobody. \
                         Fix: add it to files { } (Add what is missing does this).",
                    )
                    .at(h.rel.clone())
                    .line(d.line),
                );
            }
        }
    }

    // Load order: a type listed after the data that refers to it.
    for (i, d) in dfs.iter().enumerate() {
        let k = d.kind.to_ascii_uppercase();
        let users: &[&str] = match k.as_str() {
            "VEHICLE_LAYOUTS_FILE" => &["VEHICLE_METADATA_FILE"],
            "WEAPONCOMPONENTSINFO_FILE" | "WEAPON_METADATA_FILE" => &["WEAPONINFO_FILE"],
            _ => continue,
        };
        let Some(prev) =
            dfs[..i].iter().find(|p| users.iter().any(|u| p.kind.eq_ignore_ascii_case(u)))
        else {
            continue;
        };
        out.push(
            Issue::new(
                Warning,
                format!("{} '{}' is listed after {} '{}'", d.kind, d.path, prev.kind, prev.path),
                format!(
                    "Data files load in the order the manifest lists them, and {} refers to \
                     entries {} defines: read first, its vehicles fall back to default seat \
                     layouts, or its weapons lose components and models. Fix: move the {} line \
                     above the {} line (Preview a fresh manifest lists them in order).",
                    prev.kind, d.kind, d.kind, prev.kind
                ),
            )
            .at(mf)
            .line(d.line),
        );
    }

    // files patterns matching nothing.
    for (p, line) in m.files() {
        let n = norm(&p);
        if !items.iter().any(|i| glob::matches(&n, &i.rel)) {
            out.push(
                Issue::new(
                    Warning,
                    format!("files entry '{p}' matches no file"),
                    "Harmless to players, but usually a typo or a moved file: whatever it meant \
                     to ship is not shipped. Fix: correct the path or remove it.",
                )
                .at(mf)
                .line(line),
            );
        }
    }

    // Files that should be loaded and are not.
    for i in items {
        let Some(kind) = data_kind_of(i) else { continue };
        if loaded.contains(i.rel.as_str()) {
            continue;
        }
        if kind == "DLC_ITYP_REQUEST" {
            out.push(
                Issue::new(
                    Warning,
                    format!("{} is outside stream/ and nothing loads it", i.rel),
                    "Its archetypes are never registered, so map entities using them are \
                     invisible or have no collision. Fix: move it into stream/.",
                )
                .at(i.rel.clone()),
            );
        } else {
            out.push(
                Issue::new(
                    Warning,
                    format!("{} is never loaded (it looks like a {kind})", i.rel),
                    format!(
                        "It sits in the resource but no data_file names it, so the game never \
                         reads it: its handling, colours, sounds or text do nothing. Fix: add \
                         files {{ '{0}' }} and data_file '{kind}' '{0}' (Add what is missing \
                         does this), or delete the file if it is a leftover.",
                        i.rel
                    ),
                )
                .at(i.rel.clone()),
            );
        }
    }
    for w in wave_packs(items) {
        let declared = dfs
            .iter()
            .any(|d| d.kind == "AUDIO_WAVEPACK" && norm(&d.path).trim_end_matches('/') == w);
        if !declared {
            out.push(
                Issue::new(
                    Warning,
                    format!("{w}/ holds .awc sounds that never load"),
                    format!(
                        "Sound banks need data_file 'AUDIO_WAVEPACK' '{w}' and their .awc files in \
                         files {{ }}; without them the vehicle or prop is silent or uses stock \
                         sounds. Fix: Add what is missing."
                    ),
                )
                .at(w),
            );
        }
    }

    // Streamable assets outside stream/, which FiveM never streams.
    for i in items {
        let ext = crate::ext_of(&i.rel);
        if crate::is_streamed(&ext)
            && !i.rel.starts_with("stream/")
            && !loaded.contains(i.rel.as_str())
            && ext != "ytyp"
        {
            out.push(
                Issue::new(
                    Warning,
                    format!("{} is outside stream/, so it never streams", i.rel),
                    "FiveM streams only files under the resource's stream folder: this model, \
                     texture or map is not used in game (packs often leave originals or backups \
                     beside their edits). Fix: move it into stream/ if it is meant to load, or \
                     delete it.",
                )
                .at(i.rel.clone()),
            );
        }
    }
    if !items.iter().any(|i| i.rel.starts_with("stream/")) && dfs.is_empty() && m.files().is_empty()
    {
        let scripts = m.directives.iter().any(|d| d.name.contains("script"));
        if !scripts {
            out.push(
                Issue::new(
                    Info,
                    "The resource streams nothing and runs no scripts",
                    "It starts but does nothing; often an empty or broken download.",
                )
                .at(mf),
            );
        }
    }
    out.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.line.cmp(&b.line)));
    out
}

/// What a manifest needs for a resource's files: the `files` patterns and `data_file` entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needs {
    pub files: Vec<String>,
    pub data_files: Vec<(String, String)>,
    pub is_map: bool,
}

/// The `files` and `data_file` entries the resource's files call for.
pub fn needs(items: &[Item]) -> Needs {
    let mut n = Needs {
        is_map: items.iter().any(|i| i.rel.starts_with("stream/") && i.rel.ends_with(".ymap")),
        ..Default::default()
    };
    for i in items {
        let Some(kind) = data_kind_of(i) else { continue };
        if kind == "DLC_ITYP_REQUEST" {
            // Belongs in stream/; declared there it needs no files entry.
            n.data_files.push((kind.into(), i.rel.clone()));
            continue;
        }
        n.files.push(i.rel.clone());
        let p = data_path(kind, &i.rel);
        if !n.data_files.iter().any(|(k, q)| k == kind && *q == p) {
            n.data_files.push((kind.into(), p));
        }
    }
    // Streamed ytyps are loaded by name: one entry each keeps the archetypes registered
    // before the maps that place them.
    for i in items.iter().filter(|i| i.rel.starts_with("stream/") && i.rel.ends_with(".ytyp")) {
        n.data_files.push(("DLC_ITYP_REQUEST".into(), i.rel.clone()));
    }
    for w in wave_packs(items) {
        n.files.push(format!("{w}/*.awc"));
        n.data_files.push(("AUDIO_WAVEPACK".into(), w));
    }
    // Audio name tables ship with their data.
    for i in items.iter().filter(|i| i.rel.ends_with(".nametable") && !i.rel.starts_with("stream/"))
    {
        n.files.push(i.rel.clone());
    }
    n.files.sort_unstable();
    n.files.dedup();
    n.data_files.sort_by_key(|(k, _)| load_rank(k));
    n
}

fn files_block(files: &[String]) -> String {
    let mut s = String::from("files {\n");
    for f in files {
        s.push_str("    ");
        s.push_str(&quote(f));
        s.push_str(",\n");
    }
    s.push_str("}\n");
    s
}

/// A fresh manifest for the resource's files.
pub fn generate(items: &[Item]) -> String {
    let n = needs(items);
    let mut s = String::from("fx_version 'cerulean'\ngame 'gta5'\n");
    if n.is_map {
        s.push_str("\nthis_is_a_map 'yes'\n");
    }
    if !n.files.is_empty() {
        s.push('\n');
        s.push_str(&files_block(&n.files));
    }
    if !n.data_files.is_empty() {
        s.push('\n');
        for (k, p) in &n.data_files {
            s.push_str(&format!("data_file {} {}\n", quote(k), quote(p)));
        }
    }
    s
}

/// The manifest with what it lacks added: the header lines, `this_is_a_map`, `files` entries
/// for data files clients would not download, and `data_file` lines for files nothing loads.
/// Everything already there stays as written. `None` when nothing is missing.
pub fn complete(m: &Manifest, items: &[Item]) -> Option<String> {
    let n = needs(items);
    let mut head = String::new();
    if m.file == "fxmanifest.lua" && m.fx_version().is_none() {
        head.push_str("fx_version 'cerulean'\n");
    }
    if m.games().is_empty() {
        head.push_str("game 'gta5'\n");
    }
    let mut tail = String::new();
    if n.is_map && !m.is_map() {
        tail.push_str("this_is_a_map 'yes'\n");
    }
    let have = m.data_files();
    let missing_files: Vec<String> = n
        .files
        .iter()
        .filter(|f| {
            let probe = f.replace("*.awc", "x.awc");
            !m.ships(&probe) && !m.files().iter().any(|(p, _)| norm(p) == **f)
        })
        .cloned()
        .collect();
    if !missing_files.is_empty() {
        tail.push_str(&files_block(&missing_files));
    }
    for (k, p) in &n.data_files {
        let done = have.iter().any(|d| {
            d.kind.eq_ignore_ascii_case(k) && !resolve(&d.kind, &d.path, items).is_empty() && {
                let mine = resolve(k, p, items);
                resolve(&d.kind, &d.path, items).iter().any(|h| mine.iter().any(|x| x.rel == h.rel))
            }
        });
        if !done {
            tail.push_str(&format!("data_file {} {}\n", quote(k), quote(p)));
        }
    }
    if head.is_empty() && tail.is_empty() {
        return None;
    }
    let mut out = head;
    out.push_str(&m.text);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !tail.is_empty() {
        out.push('\n');
        out.push_str(&tail);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(paths: &[&str]) -> Vec<Item> {
        paths.iter().map(|p| Item { rel: p.to_string(), path: PathBuf::from(p), size: 1 }).collect()
    }

    #[test]
    fn finds_what_is_missing_and_broken() {
        let it = items(&[
            "data/handling.meta",
            "data/carcols.meta",
            "audioconfig/car_game.dat151.rel",
            "sfx/dlc_car/car.awc",
            "stream/car.yft",
            "stream/house.ymap",
            "loose.ydr",
        ]);
        let m = Manifest::parse(
            "fxmanifest.lua",
            "fx_version 'cerulean'\ngame 'gta5'\nfiles { 'data/handling.meta' }\n\
             data_file 'HANDLING_FILE' 'data/handling.meta'\n\
             data_file 'CARCOLS_FILE' 'data/carcols.meta'\n\
             data_file 'AUDIO_GAMEDATA' 'audioconfig/car_game.dat'\n\
             data_file 'VEHICLE_METADATA_FILE' 'data/vehicles.meta'\n"
                .into(),
        );
        let v = validate_with(&m, &it);
        let has = |s: &str| v.iter().any(|i| i.message.contains(s));
        assert!(has("data/carcols.meta is loaded as CARCOLS_FILE but never sent"), "{v:#?}");
        assert!(has("audioconfig/car_game.dat151.rel is loaded as AUDIO_GAMEDATA"));
        assert!(has("'data/vehicles.meta' matches no file"));
        assert!(has("sfx/dlc_car/ holds .awc"));
        assert!(v.iter().all(|i| !i.detail.is_empty()));
        assert!(has("loose.ydr is outside stream/"));
        assert!(has("without this_is_a_map"));
        assert!(!has("handling.meta is loaded"));

        let fixed = complete(&m, &it).unwrap();
        let m2 = Manifest::parse("fxmanifest.lua", fixed);
        let v2 = validate_with(&m2, &it);
        assert!(
            v2.iter()
                .all(|i| i.message.contains("vehicles.meta") || i.message.contains("loose.ydr")),
            "{v2:#?}"
        );
        assert!(complete(&m2, &it).is_none());
    }

    #[test]
    fn generates_a_clean_manifest() {
        let it = items(&[
            "data/handling.meta",
            "sfx/dlc_car/car.awc",
            "audioconfig/car_sounds.dat54.rel",
            "stream/a.ytyp",
            "stream/a.ymap",
        ]);
        let text = generate(&it);
        assert!(text.contains("this_is_a_map 'yes'"));
        assert!(text.contains("data_file 'AUDIO_SOUNDDATA' 'audioconfig/car_sounds.dat'"));
        assert!(text.contains("data_file 'AUDIO_WAVEPACK' 'sfx/dlc_car'"));
        assert!(text.contains("'sfx/dlc_car/*.awc',"));
        assert!(text.contains("data_file 'DLC_ITYP_REQUEST' 'stream/a.ytyp'"));
        let m = Manifest::parse("fxmanifest.lua", text);
        assert!(validate_with(&m, &it).is_empty(), "{:#?}", validate_with(&m, &it));
    }

    #[test]
    fn weapon_and_vehicle_files_by_content_and_order() {
        let base = std::env::temp_dir().join(format!("athanor-mf-{}", std::process::id()));
        std::fs::create_dir_all(base.join("meta")).unwrap();
        let w = |rel: &str, text: &str| std::fs::write(base.join(rel), text).unwrap();
        w("meta/weaponcomponents.meta", "<CWeaponComponentInfoBlob/>");
        w("meta/weapons.meta", "<CWeaponInfoBlob/>");
        w("meta/mycar_tune.meta", "<?xml version=\"1.0\"?>\n<CHandlingDataMgr/>");
        w("meta/vehiclelayouts.meta", "<CVehicleMetadataMgr/>");
        w("meta/vehicles.meta", "<CVehicleModelInfo__InitDataList/>");
        let it = list(&base);
        assert_eq!(data_kind("meta/weaponcomponents.meta"), Some("WEAPONCOMPONENTSINFO_FILE"));
        let text = generate(&it);
        let pos = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} missing in {text}"));
        assert!(pos("'HANDLING_FILE' 'meta/mycar_tune.meta'") < pos("VEHICLE_METADATA_FILE"));
        assert!(pos("VEHICLE_LAYOUTS_FILE") < pos("VEHICLE_METADATA_FILE"));
        assert!(pos("WEAPONCOMPONENTSINFO_FILE") < pos("'WEAPONINFO_FILE'"));
        let m = Manifest::parse("fxmanifest.lua", text);
        assert!(validate_with(&m, &it).is_empty(), "{:#?}", validate_with(&m, &it));

        let m = Manifest::parse(
            "fxmanifest.lua",
            "fx_version 'cerulean'\ngame 'gta5'\nfiles { 'meta/*.meta' }\n\
             data_file 'WEAPONINFO_FILE' 'meta/weapons.meta'\n\
             data_file 'WEAPONINFO_FILE' 'meta/weaponcomponents.meta'\n\
             data_file 'VEHICLE_METADATA_FILE' 'meta/vehicles.meta'\n\
             data_file 'VEHICLE_LAYOUTS_FILE' 'meta/vehiclelayouts.meta'\n\
             data_file 'HANDLING_FILE' 'meta/mycar_tune.meta'\n"
                .into(),
        );
        let v = validate_with(&m, &it);
        let has = |s: &str| v.iter().any(|i| i.message.contains(s));
        assert!(
            has("weaponcomponents.meta is loaded as WEAPONINFO_FILE but holds weapon components"),
            "{v:#?}"
        );
        assert!(has("VEHICLE_LAYOUTS_FILE 'meta/vehiclelayouts.meta' is listed after"), "{v:#?}");
        std::fs::remove_dir_all(&base).ok();
    }
}
