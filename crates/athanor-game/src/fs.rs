//! Every archive of the game, opened once, and every file in them indexed by name.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use athanor_crypto::Keys;
use athanor_crypto::hash::joaat_lower;
use athanor_formats::Resource;
use athanor_rpf::{Archive, Entry, EntryKind};
use rayon::prelude::*;

use crate::hasher::HashMap;

/// File types the world needs, by extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum FileKind {
    Ydr,
    Ydd,
    Yft,
    Ytd,
    Ybn,
    Ymap,
    Ytyp,
    Ynd,
    Ynv,
    Ycd,
    Ymt,
    Ymf,
    Ypt,
    Awc,
    Rel,
    Meta,
    Xml,
    Dat,
    Other,
}

impl FileKind {
    pub fn from_ext(ext: &[u8]) -> Self {
        let mut e = [0u8; 4];
        if ext.len() > 4 {
            return Self::Other;
        }
        for (d, s) in e.iter_mut().zip(ext) {
            *d = s.to_ascii_lowercase();
        }
        match &e[..ext.len()] {
            b"ydr" => Self::Ydr,
            b"ydd" => Self::Ydd,
            b"yft" => Self::Yft,
            b"ytd" => Self::Ytd,
            b"ybn" => Self::Ybn,
            b"ymap" => Self::Ymap,
            b"ytyp" => Self::Ytyp,
            b"ynd" => Self::Ynd,
            b"ynv" => Self::Ynv,
            b"ycd" => Self::Ycd,
            b"ymt" => Self::Ymt,
            b"ymf" => Self::Ymf,
            b"ypt" => Self::Ypt,
            b"awc" => Self::Awc,
            b"rel" => Self::Rel,
            b"meta" => Self::Meta,
            b"xml" => Self::Xml,
            b"dat" => Self::Dat,
            _ => Self::Other,
        }
    }
}

/// A file inside one of the game's archives, or a loose file on disk (archive
/// [`FileRef::LOOSE`], entry its index among the loose files).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileRef {
    pub archive: u32,
    pub entry: u32,
}

impl FileRef {
    /// The archive number of loose files, which a project brings in over the game's.
    pub const LOOSE: u32 = u32::MAX;

    pub fn is_loose(self) -> bool {
        self.archive == Self::LOOSE
    }
}

/// A loose file over the game's, as a project brings in. Read from disk each time it is used:
/// a project can hold thousands of files and gigabytes, of which the camera needs a few at a
/// time, and the file stays free to be saved over.
struct LooseFile {
    name: String,
    path: PathBuf,
}

/// Whether a file's first bytes mark it as encrypted by FiveM's asset escrow (`FXAP`), which
/// nothing but the FiveM client can read.
pub fn is_escrowed(head: &[u8]) -> bool {
    head.starts_with(b"FXAP")
}

/// The loose files in force, by name and type as the game's are indexed.
#[derive(Default)]
struct LooseSet {
    files: Vec<LooseFile>,
    by_key: HashMap<u64, u32>,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("{0} is not a GTA V folder (no GTA5.exe)")]
    NotGame(PathBuf),
    #[error("listing {path}: {source}")]
    List { path: PathBuf, source: std::io::Error },
}

/// What opening the game found.
#[derive(Debug, Default, Clone)]
pub struct LoadReport {
    pub archives: usize,
    pub files: usize,
    /// Archives that could not be opened, with why.
    pub failed: Vec<(String, String)>,
}

struct Slot {
    archive: Archive<'static>,
    /// Path from the game folder, `\`-separated, archives included.
    path: String,
    /// Load order: higher replaces lower.
    priority: u32,
}

/// The game's archives and an index of their files.
pub struct GameFs {
    root: PathBuf,
    keys: Keys,
    slots: Vec<Slot>,
    /// `(name hash << 8 | kind)` to the file that wins in load order.
    files: HashMap<u64, FileRef>,
    /// File names without extension by hash: most archetypes are named after their model.
    names: HashMap<u32, Box<str>>,
    /// Every copy of the metadata files that many archives carry under one name (`_manifest.ymf`,
    /// `gtxd.ymt`, `gtxd.meta`), in load order, lowest first.
    copies: HashMap<u64, Vec<FileRef>>,
    /// DLC pack names in `dlclist.xml` order, oldest first.
    pub dlc: Vec<String>,
    pub report: LoadReport,
    /// Loose files that override the game's of the same name and type.
    loose: std::sync::RwLock<std::sync::Arc<LooseSet>>,
    has_loose: std::sync::atomic::AtomicBool,
}

#[inline]
fn key(hash: u32, kind: FileKind) -> u64 {
    ((hash as u64) << 8) | kind as u64
}

/// Maps a file for the life of the process. Game archives are opened once and read until exit,
/// so the mapping is leaked rather than tracked.
fn map_file(path: &Path) -> std::io::Result<&'static [u8]> {
    #[cfg(windows)]
    {
        let m = Box::leak(Box::new(athanor_rpf::Mapping::open(path)?));
        Ok(m.bytes())
    }
    #[cfg(not(windows))]
    {
        Ok(Box::leak(std::fs::read(path)?.into_boxed_slice()))
    }
}

fn split_name(name: &[u8]) -> (&[u8], &[u8]) {
    match name.iter().rposition(|&c| c == b'.') {
        Some(d) => (&name[..d], &name[d + 1..]),
        None => (name, &[]),
    }
}

/// The DLC pack an archive belongs to, from its path: `...\dlcpacks\mpheist\dlc.rpf\...` and
/// the update's `...\update.rpf\dlc_patch\mpheist\...` are both `mpheist`; the base game's
/// archives belong to none.
fn pack_of(path_lower: &str) -> Option<&str> {
    ["dlcpacks\\", "dlc_patch\\"].iter().find_map(|m| {
        let i = path_lower.rfind(m)? + m.len();
        path_lower[i..].split('\\').next().filter(|n| !n.is_empty())
    })
}

/// Map archives a later one replaces as a whole, as the game mounts a DLC's map archive over
/// the base one at the same path under `levels\gta5\` (CodeWalker's active map archives). The
/// replaced archive's map files are left out entirely, so map files the DLC renamed or dropped
/// do not stay behind as duplicates.
///
/// A DLC's `content.xml` map change sets invalidate map archives (`filesToInvalidate`), and the
/// game runs them after every pack is mounted, so an invalidated path loses the base game's
/// archive and every patch mounted over it (the `overlay` archives of the patch packs, which
/// CodeWalker removes with the path), however they rank. Archives that are whole sets of
/// their own (not `overlay`), such as the heists pack's district `*_metadata.rpf` holding the
/// `hei_` map files, or each pack's full `lodlights.rpf`, still compete by rank. Ranking the
/// patch packs' copies of the originals above the heists pack left the original district
/// files drawn, and a FiveM resource's `hei_` replacement then matched nothing and drew over
/// them.
///
/// Each replaced archive gives the one in its place, `None` where the path is left empty.
fn replaced_map_archives(slots: &[Slot], keys: &Keys) -> Vec<Option<Option<usize>>> {
    let tail = |p: &str| -> Option<String> {
        let l = p.to_ascii_lowercase();
        if !l.ends_with(".rpf") {
            return None;
        }
        let i = l.find("levels\\gta5\\")?;
        Some(l[i..].to_string())
    };
    let hash = |t: &str| joaat_lower(t.as_bytes()) as u64 | ((t.len() as u64) << 32);
    let lower: Vec<String> = slots.iter().map(|s| s.path.to_ascii_lowercase()).collect();
    let tails: Vec<Option<u64>> = slots.iter().map(|s| tail(&s.path).map(|t| hash(&t))).collect();
    let pack_hash = |i: usize| pack_of(&lower[i]).map(|n| joaat_lower(n.as_bytes()));
    // Invalidated map archive paths; and by path tail and pack, the archives each pack's map
    // change sets enable, those it mounts, and those it mounts as overlays.
    // The update archive holding the packs' patched files: the highest ranked `update.rpf`.
    let update = (0..slots.len())
        .filter(|&i| lower[i].ends_with("update.rpf") && pack_of(&lower[i]).is_none())
        .max_by_key(|&i| (slots[i].priority, i));
    let mut invalid: crate::hasher::HashSet<u64> = Default::default();
    let mut enabled: std::collections::HashSet<(u64, u32)> = Default::default();
    let mut listed: std::collections::HashSet<(u64, u32)> = Default::default();
    let mut overlay: std::collections::HashSet<(u64, u32)> = Default::default();
    for (i, s) in slots.iter().enumerate() {
        if !lower[i].ends_with("dlc.rpf") {
            continue;
        }
        let Some(name) = pack_of(&lower[i]) else { continue };
        let pack = joaat_lower(name.as_bytes());
        // The update's patched copy when there is one, as the game and CodeWalker read it: a
        // pack's own may not list what its patch mounts (the 2025 pack's lodlights).
        let patched = update.and_then(|u| {
            let a = &slots[u].archive;
            a.lookup(&format!("dlc_patch\\{name}\\content.xml")).map(|e| (a, e))
        });
        let Some((a, e)) =
            patched.or_else(|| s.archive.lookup("content.xml").map(|e| (&s.archive, e)))
        else {
            continue;
        };
        let Ok(xml) = a.read(&e, Some(keys)) else { continue };
        for path in map_change_files(&xml, "filesToInvalidate") {
            if let Some(t) = tail(&path.replace('/', "\\")) {
                invalid.insert(hash(&t));
            }
        }
        for path in map_change_files(&xml, "filesToEnable") {
            if let Some(t) = tail(&path.replace('/', "\\")) {
                enabled.insert((hash(&t), pack));
            }
        }
        for (path, is_overlay) in data_files(&xml) {
            if let Some(t) = tail(&path.replace('/', "\\")) {
                listed.insert((hash(&t), pack));
                if is_overlay {
                    overlay.insert((hash(&t), pack));
                }
            }
        }
    }
    let dropped: Vec<bool> = tails
        .iter()
        .enumerate()
        .map(|(i, t)| {
            t.is_some_and(|t| {
                invalid.contains(&t)
                    && pack_hash(i).is_none_or(|p| {
                        // A pack's change set enables its own archive after invalidating the
                        // path (the heists pack's port, mounted as an overlay); an archive its
                        // pack never mounts counts as a patch of the path.
                        !enabled.contains(&(t, p))
                            && (overlay.contains(&(t, p)) || !listed.contains(&(t, p)))
                    })
            })
        })
        .collect();
    // The archive each remaining path takes: the highest ranked, the latest of equals.
    let mut best: HashMap<u64, (u32, usize)> = HashMap::default();
    for (i, (s, t)) in slots.iter().zip(&tails).enumerate() {
        let Some(t) = *t else { continue };
        if dropped[i] {
            continue;
        }
        let e = best.entry(t).or_insert((s.priority, i));
        if s.priority > e.0 || (s.priority == e.0 && i > e.1) {
            *e = (s.priority, i);
        }
    }
    tails
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let w = best.get(&(*t)?).map(|&(_, w)| w);
            (dropped[i] || w.is_some_and(|w| w != i)).then_some(w)
        })
        .collect()
}

/// The original's name for a map file one of the multiplayer map packs renamed; `None` for any
/// other name.
pub fn renamed_from(stem: &str) -> Option<String> {
    let core = map_core_name(stem.as_bytes());
    (core.len() != stem.len()).then(|| String::from_utf8_lossy(&core).into_owned())
}

/// A map file's name without the prefix the multiplayer map packs rename their copies with:
/// `hei_ch2_09b_3` (heists), `apa_ch2_09b_3` (apartments) and `lr_cs4_10_1` (lowriders)
/// replace `ch2_09b_3` and `cs4_10_1`.
fn map_core_name(stem: &[u8]) -> Vec<u8> {
    let l = stem.to_ascii_lowercase();
    // Collision's `hi@` and `ma@` kinds keep their mark.
    let kind = if l.starts_with(b"hi@") || l.starts_with(b"ma@") { 3 } else { 0 };
    let (mark, rest) = l.split_at(kind);
    let core =
        [&b"hei_"[..], b"apa_", b"lr_"].iter().find_map(|p| rest.strip_prefix(*p)).unwrap_or(rest);
    [mark, core].concat()
}

/// The core names of an archive's collision files.
fn collision_names(a: &Archive<'static>) -> crate::HashSet<Vec<u8>> {
    let mut out = crate::HashSet::default();
    a.walk(|_, e| {
        let (stem, ext) = split_name(a.name_bytes(e));
        if !e.is_dir() && ext.eq_ignore_ascii_case(b"ybn") {
            out.insert(map_core_name(stem));
        }
    });
    out
}

/// The archives a DLC's `content.xml` mounts (its data file items' file names, as written),
/// each with whether it is an overlay of the game's (`<overlay value="true"/>`).
fn data_files(xml: &[u8]) -> Vec<(String, bool)> {
    let s = String::from_utf8_lossy(xml);
    let mut out = Vec::new();
    for item in s.split("<filename>").skip(1) {
        let Some(end) = item.find("</filename>") else { continue };
        let rest = &item[end..];
        let rest = &rest[..rest.find("</Item>").unwrap_or(rest.len())];
        let compact: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
        let overlay = compact.to_ascii_lowercase().contains("<overlayvalue=\"true\"");
        out.push((item[..end].trim().to_string(), overlay));
    }
    out
}

/// The files a DLC's `content.xml` map change sets list under `tag` (`filesToInvalidate`,
/// `filesToEnable`). The content change sets' own lists are left out: CodeWalker uses only
/// their enabled data files, which [`data_files`] lists.
fn map_change_files(xml: &[u8], tag: &str) -> Vec<String> {
    let s = String::from_utf8_lossy(xml);
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut out = Vec::new();
    for sets in s.split("<mapChangeSetData>").skip(1) {
        let sets = sets.split("</mapChangeSetData>").next().unwrap_or("");
        for block in sets.split(open.as_str()).skip(1) {
            let block = block.split(close.as_str()).next().unwrap_or("");
            for item in block.split("<Item>").skip(1) {
                if let Some(end) = item.find("</Item>") {
                    out.push(item[..end].trim().to_string());
                }
            }
        }
    }
    out
}

/// DLC pack names from a `dlclist.xml`, in order: `dlcpacks:/mpbeach/` gives `mpbeach`.
pub fn parse_dlclist(xml: &[u8]) -> Vec<String> {
    let s = String::from_utf8_lossy(xml);
    let mut out = Vec::new();
    for item in s.split("<Item>").skip(1) {
        let Some(end) = item.find("</Item>") else { continue };
        let v = item[..end].trim().trim_end_matches('/');
        if let Some(name) = v.rsplit(['/', '\\']).next()
            && !name.is_empty()
        {
            out.push(name.to_ascii_lowercase());
        }
    }
    out
}

/// Which archives to load, as CodeWalker's DLC and mods options choose them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOptions {
    /// Include the `mods` folder, which then overrides everything else, as mod loaders do.
    pub mods: bool,
    /// Include DLC packs.
    pub dlc: bool,
    /// The newest DLC pack to load, by name; `None` loads them all.
    pub dlc_level: Option<String>,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self { mods: false, dlc: true, dlc_level: None }
    }
}

/// The DLC pack an archive path or a `dlc_patch` path names, lowercased.
fn dlc_pack(path: &str) -> Option<String> {
    let p = path.to_ascii_lowercase();
    let rest = p.split("dlcpacks\\").nth(1).or_else(|| p.split("dlc_patch\\").nth(1))?;
    rest.split('\\').next().filter(|s| !s.is_empty()).map(str::to_string)
}

impl GameFs {
    /// Opens every archive under `root`. `mods` includes the `mods` folder, which then overrides
    /// everything else, as mod loaders do.
    pub fn open(root: &Path, keys: Keys, mods: bool) -> Result<Self, OpenError> {
        Self::open_with(root, keys, &OpenOptions { mods, ..Default::default() })
    }

    /// Opens the archives under `root` that the options choose.
    pub fn open_with(root: &Path, keys: Keys, opts: &OpenOptions) -> Result<Self, OpenError> {
        let mods = opts.mods;
        if !root.join("GTA5.exe").is_file() {
            return Err(OpenError::NotGame(root.to_path_buf()));
        }
        let mut disk = Vec::new();
        list_rpfs(root, root, mods, &mut disk)?;
        disk.sort();

        let mut fs = Self {
            root: root.to_path_buf(),
            keys,
            slots: Vec::new(),
            files: HashMap::default(),
            names: HashMap::default(),
            copies: HashMap::default(),
            dlc: Vec::new(),
            report: LoadReport::default(),
            loose: Default::default(),
            has_loose: Default::default(),
        };

        // Open the archives on disk and everything nested in them, in parallel per disk file.
        let failed = Mutex::new(Vec::new());
        let opened: Vec<Vec<(Archive<'static>, String)>> = disk
            .par_iter()
            .map(|p| {
                let rel = p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('/', "\\");
                let name =
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let data = match map_file(p) {
                    Ok(d) => d,
                    Err(e) => {
                        failed.lock().unwrap().push((rel, e.to_string()));
                        return Vec::new();
                    }
                };
                let a = match Archive::parse(data, &name, Some(&fs.keys)) {
                    Ok(a) => a,
                    Err(e) => {
                        failed.lock().unwrap().push((rel, e.to_string()));
                        return Vec::new();
                    }
                };
                let mut out = Vec::new();
                open_nested(a, rel, &fs.keys, &mut out, &failed);
                out
            })
            .collect();

        // Load order from the DLC lists: base < update < patch DLC < DLC packs < mods.
        let mut order: HashMap<u32, u32> = HashMap::default();
        for group in &opened {
            for (a, path) in group {
                if path.to_ascii_lowercase().ends_with("dlclist.xml") {
                    continue;
                }
                if let Some(e) =
                    a.lookup("common\\data\\dlclist.xml").or_else(|| a.lookup("data\\dlclist.xml"))
                    && let Ok(xml) = a.read(&e, Some(&fs.keys))
                {
                    let names = parse_dlclist(&xml);
                    for (i, name) in names.iter().enumerate() {
                        order.entry(joaat_lower(name.as_bytes())).or_insert(i as u32);
                    }
                    if names.len() > fs.dlc.len() {
                        fs.dlc = names;
                    }
                }
            }
        }

        // DLC packs past the chosen level, or all of them when DLC is off, are left out.
        let level = opts
            .dlc_level
            .as_ref()
            .and_then(|l| order.get(&joaat_lower(l.to_ascii_lowercase().as_bytes())).copied());
        let excluded = |pack: &str| {
            !opts.dlc
                || level.is_some_and(|lv| {
                    order.get(&joaat_lower(pack.as_bytes())).is_some_and(|&o| o > lv)
                })
        };
        for group in opened {
            for (archive, path) in group {
                if dlc_pack(&path).is_some_and(|p| excluded(&p)) {
                    continue;
                }
                let priority = priority_of(&path, &order);
                fs.slots.push(Slot { archive, path, priority });
            }
        }
        fs.report.failed = failed.into_inner().unwrap();
        fs.report.archives = fs.slots.len();
        let skip: crate::HashSet<u32> = order
            .keys()
            .copied()
            .filter(|&h| {
                !opts.dlc || level.is_some_and(|lv| order.get(&h).is_some_and(|&o| o > lv))
            })
            .collect();
        fs.index(&skip);
        Ok(fs)
    }

    /// Indexes every file, leaving out `dlc_patch` files of the packs in `skip`.
    fn index(&mut self, skip: &crate::HashSet<u32>) {
        // Collect (priority, slot, entry), sort, and insert in order so later inserts win.
        // Files under `dlc_patch\` in the update archive patch DLC packs, so they rank above them.
        let mut all: Vec<(u32, u32, u32, u32, FileKind)> = Vec::with_capacity(500_000);
        let mut names: HashMap<u32, Box<str>> = HashMap::default();
        let replaced = replaced_map_archives(&self.slots, &self.keys);
        for (si, slot) in self.slots.iter().enumerate() {
            let a = &slot.archive;
            let base = slot.priority;
            let hide_maps = replaced[si].is_some();
            // Collision goes with the maps where the archive in its place has it renamed: the
            // original beside the pack's copy put two versions of a place in one spot.
            let renamed = replaced[si].flatten().map(|w| collision_names(&self.slots[w].archive));
            a.walk(|path, e| {
                if e.is_dir() {
                    return;
                }
                if hide_maps && split_name(a.name_bytes(e)).1.eq_ignore_ascii_case(b"ymap") {
                    return;
                }
                if let Some(r) = &renamed {
                    let (stem, ext) = split_name(a.name_bytes(e));
                    if ext.eq_ignore_ascii_case(b"ybn") && r.contains(&map_core_name(stem)) {
                        return;
                    }
                }
                let patch = path
                    .as_bytes()
                    .get(..10)
                    .is_some_and(|b| b.eq_ignore_ascii_case(b"dlc_patch\\"));
                if patch
                    && !skip.is_empty()
                    && dlc_pack(path).is_some_and(|k| skip.contains(&joaat_lower(k.as_bytes())))
                {
                    return;
                }
                let p = if patch { base.max(3 << 20) } else { base };
                let (stem, ext) = split_name(a.name_bytes(e));
                let hash = joaat_lower(stem);
                names.entry(hash).or_insert_with(|| String::from_utf8_lossy(stem).into());
                all.push((p, si as u32, e.index, hash, FileKind::from_ext(ext)));
            });
        }
        all.sort_unstable_by_key(|t| (t.0, t.1, t.2));
        let mut files = HashMap::default();
        files.reserve(all.len());
        let mut copies: HashMap<u64, Vec<FileRef>> = HashMap::default();
        for (_, archive, entry, hash, kind) in all {
            let f = FileRef { archive, entry };
            if matches!(kind, FileKind::Ymf | FileKind::Ymt | FileKind::Meta | FileKind::Ytyp) {
                copies.entry(key(hash, kind)).or_default().push(f);
            }
            files.insert(key(hash, kind), f);
        }
        self.copies = copies;
        self.report.files = files.len();
        self.files = files;
        self.names = names;
    }

    /// A name for a hash, from the file names in the archives.
    pub fn name_of(&self, hash: u32) -> Option<&str> {
        self.names.get(&hash).map(|s| &**s)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }

    /// The winning file with this name hash (of the name without extension) and type.
    #[inline]
    pub fn find(&self, hash: u32, kind: FileKind) -> Option<FileRef> {
        let k = key(hash, kind);
        if self.has_loose.load(std::sync::atomic::Ordering::Acquire)
            && let Some(&i) = self.loose_set().by_key.get(&k)
        {
            return Some(FileRef { archive: FileRef::LOOSE, entry: i });
        }
        self.files.get(&k).copied()
    }

    fn loose_set(&self) -> std::sync::Arc<LooseSet> {
        self.loose.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn loose_file<R>(&self, f: FileRef, use_: impl FnOnce(&LooseFile) -> R) -> Option<R> {
        self.loose_set().files.get(f.entry as usize).map(use_)
    }

    /// Replaces the loose files: each overrides the game's files of the same name and type, as
    /// CodeWalker's project files do. Returns their references, in the order given; later
    /// files of the same name win.
    pub fn set_loose(&self, files: Vec<PathBuf>) -> Vec<FileRef> {
        let mut set = LooseSet::default();
        set.files.reserve(files.len());
        set.by_key.reserve(files.len());
        let mut refs = Vec::with_capacity(files.len());
        for path in files {
            let name =
                path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (stem, ext) = split_name(name.as_bytes());
            let i = set.files.len() as u32;
            set.by_key.insert(key(joaat_lower(stem), FileKind::from_ext(ext)), i);
            set.files.push(LooseFile { name, path });
            refs.push(FileRef { archive: FileRef::LOOSE, entry: i });
        }
        let any = !set.files.is_empty();
        *self.loose.write().unwrap_or_else(|e| e.into_inner()) = std::sync::Arc::new(set);
        self.has_loose.store(any, std::sync::atomic::Ordering::Release);
        refs
    }

    /// The type of a file, from its name.
    pub fn kind(&self, f: FileRef) -> FileKind {
        let name = self.name(f);
        FileKind::from_ext(split_name(name.as_bytes()).1)
    }

    pub fn find_name(&self, name: &str) -> Option<FileRef> {
        let (stem, ext) = split_name(name.as_bytes());
        self.find(joaat_lower(stem), FileKind::from_ext(ext))
    }

    /// Every indexed file of one type.
    pub fn files_of(&self, kind: FileKind) -> impl Iterator<Item = (u32, FileRef)> + '_ {
        self.files
            .iter()
            .filter(move |(k, _)| (**k & 0xFF) as u8 == kind as u8)
            .map(|(k, f)| ((*k >> 8) as u32, *f))
    }

    /// Every copy of a `.ymf`, `.ymt`, `.meta` or `.ytyp` file with this name, lowest load
    /// order first.
    pub fn copies(&self, hash: u32, kind: FileKind) -> &[FileRef] {
        self.copies.get(&key(hash, kind)).map_or(&[], Vec::as_slice)
    }

    /// The archive entry of a file in an archive; loose files have none.
    pub fn entry(&self, f: FileRef) -> Entry {
        self.slots[f.archive as usize].archive.entry(f.entry)
    }

    pub fn name(&self, f: FileRef) -> Cow<'_, str> {
        if f.is_loose() {
            return Cow::Owned(self.loose_file(f, |l| l.name.clone()).unwrap_or_default());
        }
        let a = &self.slots[f.archive as usize].archive;
        a.entry_name(&a.entry(f.entry))
    }

    /// Full path from the game folder.
    pub fn path(&self, f: FileRef) -> String {
        if f.is_loose() {
            return self.loose_file(f, |l| l.path.display().to_string()).unwrap_or_default();
        }
        let s = &self.slots[f.archive as usize];
        format!("{}\\{}", s.path, self.name(f))
    }

    /// The file's decoded bytes.
    pub fn read(&self, f: FileRef) -> Option<Cow<'static, [u8]>> {
        if f.is_loose() {
            let path = self.loose_file(f, |l| l.path.clone())?;
            return std::fs::read(&path).ok().filter(|d| !is_escrowed(d)).map(Cow::Owned);
        }
        let a = &self.slots[f.archive as usize].archive;
        a.read(&a.entry(f.entry), Some(&self.keys)).ok()
    }

    /// A file by its full path from the game folder, archives included, such as
    /// `common.rpf\\data\\levels\\gta5\\water.xml`: the archive with the longest matching
    /// path, then the rest inside it.
    pub fn read_path(&self, path: &str) -> Option<Cow<'static, [u8]>> {
        let lower = path.replace('/', "\\").to_ascii_lowercase();
        let slot = self
            .slots
            .iter()
            .filter(|s| {
                let sp = s.path.to_ascii_lowercase();
                lower.len() > sp.len()
                    && lower.starts_with(&sp)
                    && lower.as_bytes()[sp.len()] == b'\\'
            })
            .max_by_key(|s| s.path.len())?;
        let inner = &path[slot.path.len() + 1..];
        let e = slot.archive.lookup(inner)?;
        slot.archive.read(&e, Some(&self.keys)).ok()
    }

    /// A resource file's inflated pages.
    pub fn resource(&self, f: FileRef) -> Option<Resource<'static>> {
        if f.is_loose() {
            let data = self.read(f)?;
            return Resource::from_file(&data).ok();
        }
        let a = &self.slots[f.archive as usize].archive;
        let e = a.entry(f.entry);
        let EntryKind::Resource { system, graphics, .. } = e.kind else { return None };
        let data = a.read(&e, Some(&self.keys)).ok()?;
        Some(Resource::from_pages(data, system, graphics))
    }

    /// Visits every file of every archive, lowest load order first (so a later visit of the
    /// same path overrides an earlier one), with its path inside its archive (`\`-separated,
    /// folders included). For lookups the name index cannot answer, such as files of one name
    /// in many folders (each ped's component files).
    pub fn walk_files(&self, mut f: impl FnMut(FileRef, &str)) {
        let mut order: Vec<usize> = (0..self.slots.len()).collect();
        order.sort_by_key(|&i| (self.slots[i].priority, i));
        for si in order {
            let a = &self.slots[si].archive;
            a.walk(|path, e| {
                if !e.is_dir() {
                    f(FileRef { archive: si as u32, entry: e.index }, path);
                }
            });
        }
    }

    pub fn archive_count(&self) -> usize {
        self.slots.len()
    }

    pub fn archive_path(&self, i: usize) -> &str {
        &self.slots[i].path
    }
}

fn priority_of(path: &str, dlc_order: &HashMap<u32, u32>) -> u32 {
    let p = path.to_ascii_lowercase();
    if p.starts_with("mods\\") {
        return 1 << 30;
    }
    // A pack's archives, and just above them the update's patched copies of them
    // (`update.rpf\dlc_patch\<pack>\..`, CodeWalker's DLC patched paths).
    if let Some(pack) = dlc_pack(&p) {
        let order = dlc_order.get(&joaat_lower(pack.as_bytes())).copied().unwrap_or(1 << 16);
        return (2 << 20) + order * 2 + p.contains("dlc_patch\\") as u32;
    }
    if p.starts_with("update\\") {
        return 1 << 10;
    }
    0
}

fn list_rpfs(root: &Path, dir: &Path, mods: bool, out: &mut Vec<PathBuf>) -> Result<(), OpenError> {
    let rd =
        std::fs::read_dir(dir).map_err(|source| OpenError::List { path: dir.into(), source })?;
    for ent in rd.flatten() {
        let p = ent.path();
        let Ok(ft) = ent.file_type() else { continue };
        if ft.is_dir() {
            if !mods && dir == root && ent.file_name().eq_ignore_ascii_case("mods") {
                continue;
            }
            list_rpfs(root, &p, mods, out)?;
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("rpf")) {
            out.push(p);
        }
    }
    Ok(())
}

fn open_nested(
    a: Archive<'static>,
    path: String,
    keys: &Keys,
    out: &mut Vec<(Archive<'static>, String)>,
    failed: &Mutex<Vec<(String, String)>>,
) {
    // Each nested archive with its folders inside this one, so map archives can be matched by
    // their `levels\gta5\..` path as the game mounts them.
    let mut children: Vec<(Entry, String)> = Vec::new();
    a.walk(|p, e| {
        if a.is_archive(e) {
            children.push((*e, format!("{path}\\{p}")));
        }
    });
    let mut nested = Vec::new();
    for (e, child_path) in &children {
        let (e, child_path) = (e, child_path.clone());
        match a.open_child(e, Some(keys)) {
            Ok(c) => nested.push((c, child_path)),
            Err(err) => failed.lock().unwrap().push((child_path, err.to_string())),
        }
    }
    out.push((a, path));
    for (c, p) in nested {
        open_nested(c, p, keys, out, failed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dlc_pack_names() {
        assert_eq!(dlc_pack(r"update\x64\dlcpacks\mpBeach\dlc.rpf").as_deref(), Some("mpbeach"));
        assert_eq!(dlc_pack(r"dlc_patch\mpheist\x64\a.ymap").as_deref(), Some("mpheist"));
        assert_eq!(dlc_pack(r"x64a.rpf"), None);
    }

    #[test]
    fn overlays() {
        let xml = b"<dataFiles><Item><filename>dlc_p:/%PLATFORM%/levels/gta5/a.rpf</filename>\
<fileType>RPF_FILE</fileType><overlay value=\"true\" /></Item><Item><filename>dlc_p:/x/levels/gta5/b.rpf\
</filename><overlay value=\"false\"/></Item></dataFiles>";
        assert_eq!(
            data_files(xml),
            vec![
                ("dlc_p:/%PLATFORM%/levels/gta5/a.rpf".to_string(), true),
                ("dlc_p:/x/levels/gta5/b.rpf".to_string(), false)
            ]
        );
    }

    #[test]
    fn packs() {
        assert_eq!(
            pack_of("update\\x64\\dlcpacks\\mpheist\\dlc.rpf\\x64\\levels\\gta5\\a.rpf"),
            Some("mpheist")
        );
        assert_eq!(
            pack_of("update\\update.rpf\\dlc_patch\\mpheist\\x64\\levels\\gta5\\a.rpf"),
            Some("mpheist")
        );
        assert_eq!(pack_of("x64i.rpf\\levels\\gta5\\a.rpf"), None);
    }

    #[test]
    fn renamed_map_copies() {
        for n in ["ch2_09b_3", "HEI_ch2_09b_3", "apa_ch2_09b_3"] {
            assert_eq!(map_core_name(n.as_bytes()), b"ch2_09b_3");
        }
        assert_eq!(map_core_name(b"hi@apa_ch2_09b_3"), b"hi@ch2_09b_3");
        assert_eq!(map_core_name(b"ma@lr_cs4_10_1"), b"ma@cs4_10_1");
        assert_eq!(renamed_from("ch2_09b_3"), None);
        assert_eq!(map_core_name(b"des_stilthouse_rebuild_1"), b"des_stilthouse_rebuild_1");
    }

    #[test]
    fn invalidated() {
        let xml =
            b"<mapChangeSetData><Item><filesToInvalidate><Item>platform:/levels/gta5/a.rpf</Item>\
<Item> platform:/levels/gta5/b.rpf </Item></filesToInvalidate><filesToEnable><Item>x</Item>\
</filesToEnable></Item></mapChangeSetData>";
        assert_eq!(
            map_change_files(xml, "filesToInvalidate"),
            ["platform:/levels/gta5/a.rpf", "platform:/levels/gta5/b.rpf"]
        );
        assert_eq!(map_change_files(xml, "filesToEnable"), ["x"]);
        let content =
            b"<contentChangeSets><Item><filesToEnable><Item>y</Item></filesToEnable></Item>";
        assert!(map_change_files(content, "filesToEnable").is_empty());
    }

    #[test]
    fn dlclist() {
        let xml = b"<SMandatoryPacksData><Paths><Item>platform:/dlcPacks/mpBeach/</Item>\
            <Item>dlcpacks:/mpbusiness/</Item></Paths></SMandatoryPacksData>";
        assert_eq!(parse_dlclist(xml), ["mpbeach", "mpbusiness"]);
    }

    #[test]
    fn kinds() {
        assert_eq!(FileKind::from_ext(b"YDR"), FileKind::Ydr);
        assert_eq!(FileKind::from_ext(b"ymap"), FileKind::Ymap);
        assert_eq!(FileKind::from_ext(b"longer"), FileKind::Other);
    }

    #[test]
    fn load_order() {
        let o = HashMap::default();
        assert!(priority_of("x64a.rpf", &o) < priority_of("update\\update.rpf", &o));
        assert!(
            priority_of("update\\update.rpf", &o)
                < priority_of("update\\x64\\dlcpacks\\mpbeach\\dlc.rpf", &o)
        );
        assert!(
            priority_of("update\\x64\\dlcpacks\\a\\dlc.rpf", &o) < priority_of("mods\\x.rpf", &o)
        );
    }
}
