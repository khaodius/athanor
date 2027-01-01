//! The explorer's index of the whole game: every folder on disk, every archive, every archive
//! inside an archive and every entry, flattened into one array of 40-byte nodes.
//!
//! Archives are parsed straight from their mappings, top-level files in parallel. Nodes are laid
//! out depth-first, so a folder's children are one contiguous run and every name sits in the name
//! pool in node order. Searching is then one SIMD substring scan over the pool (names are
//! separated by NUL, which no needle holds) and a binary search from each hit back to its node.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use athanor_crypto::Keys;
use athanor_rpf::{Archive, Entry, EntryKind, Mapping};
use rayon::prelude::*;

/// No archive: the node is on disk.
pub const DISK: u32 = u32::MAX;
const MAX_DEPTH: u32 = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// A folder on disk.
    DiskFolder,
    /// A file on disk that is not an archive.
    DiskFile,
    /// An `.rpf`, on disk or inside another archive. Its children are its root's.
    Archive,
    /// A directory inside an archive.
    Folder,
    /// A plain file inside an archive, maybe deflated and encrypted.
    Binary,
    /// A paged resource inside an archive.
    Resource,
    /// An archive that would not open: its name stays, it has no children.
    Broken,
}

impl Kind {
    #[inline]
    pub fn is_container(self) -> bool {
        matches!(self, Self::DiskFolder | Self::Archive | Self::Folder)
    }
}

/// One entry. `first`/`count` index `children` for containers.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct Node {
    pub name_off: u32,
    pub name_len: u16,
    pub kind: Kind,
    _pad: u8,
    pub parent: u32,
    pub first: u32,
    pub count: u32,
    /// The archive holding this entry, or [`DISK`]. For an [`Kind::Archive`] node this is the
    /// archive it is stored in; [`Index::opened_archive`] gives the one it opens.
    pub archive: u32,
    /// The entry's index in its archive.
    pub entry: u32,
    /// Decoded size.
    pub size: u64,
}

const _: () = assert!(std::mem::size_of::<Node>() == 40);

/// One parsed archive and the node that opened it.
struct Opened {
    archive: Archive<'static>,
    node: u32,
}

/// Progress of a build, read by the window while it runs.
#[derive(Debug, Default)]
pub struct Progress {
    pub archives_total: AtomicU32,
    pub archives_done: AtomicU32,
    pub entries: AtomicU32,
    pub cancel: AtomicBool,
}

pub struct Index {
    // Fields drop in order: archives borrow the mappings, so they go first.
    archives: Vec<Opened>,
    /// For each node of kind Archive, the archive id it opens; `DISK` otherwise. Kept apart from
    /// the node so nodes stay 40 bytes.
    opens: Vec<u32>,
    nodes: Vec<Node>,
    children: Vec<u32>,
    /// Names, each followed by a NUL.
    names: Vec<u8>,
    /// The same, ASCII-lowercased, at the same offsets.
    lower: Vec<u8>,
    _mappings: Vec<Mapping>,
    pub root_path: PathBuf,
    pub keys: Option<Arc<Keys>>,
    /// Archives that would not open, with why.
    pub errors: Vec<String>,
    pub build_ms: u64,
}

// SAFETY: the archives borrow only the mappings, which are read-only views owned by the same
// value; nothing is mutated after the build.
unsafe impl Sync for Index {}
// SAFETY: as above.
unsafe impl Send for Index {}

/// A subtree built by one worker, merged into the index afterwards.
#[derive(Default)]
struct Part {
    nodes: Vec<Node>,
    /// Child lists, as local node ids.
    children: Vec<u32>,
    names: Vec<u8>,
    archives: Vec<Opened>,
    errors: Vec<String>,
}

#[inline]
fn push_node(
    nodes: &mut Vec<Node>,
    names: &mut Vec<u8>,
    name: &[u8],
    kind: Kind,
    parent: u32,
    archive: u32,
    entry: u32,
    size: u64,
) -> u32 {
    let id = nodes.len() as u32;
    let name = &name[..name.len().min(u16::MAX as usize)];
    nodes.push(Node {
        name_off: names.len() as u32,
        name_len: name.len() as u16,
        kind,
        _pad: 0,
        parent,
        first: 0,
        count: 0,
        archive,
        entry,
        size,
    });
    names.extend_from_slice(name);
    names.push(0);
    id
}

fn entry_kind(a: &Archive<'_>, e: &Entry) -> Kind {
    match e.kind {
        EntryKind::Directory { .. } => Kind::Folder,
        EntryKind::Binary { .. } if a.is_archive(e) => Kind::Archive,
        EntryKind::Binary { .. } => Kind::Binary,
        EntryKind::Resource { .. } => Kind::Resource,
    }
}

/// Lays out `dir`'s children in archive `ai` under `parent`, then descends, so each folder's
/// children are one contiguous run. Nested archives are opened on the way.
fn add_archive_children(
    part: &mut Part,
    ai: u32,
    dir: Entry,
    parent: u32,
    keys: Option<&Keys>,
    progress: &Progress,
    depth: u32,
) {
    if depth > MAX_DEPTH || progress.cancel.load(Ordering::Relaxed) {
        return;
    }
    let mut nested: Vec<(Entry, Kind, u32)> = Vec::new();
    let first = part.children.len() as u32;
    {
        // Disjoint fields: the archive is read while nodes and names grow.
        let a = &part.archives[ai as usize].archive;
        for c in a.children(&dir) {
            if c.index == dir.index {
                continue;
            }
            let k = entry_kind(a, &c);
            let size = match c.kind {
                EntryKind::Binary { uncompressed, size, .. } => {
                    if uncompressed != 0 {
                        uncompressed as u64
                    } else {
                        size as u64
                    }
                }
                _ => c.data_size(),
            };
            let id = push_node(
                &mut part.nodes,
                &mut part.names,
                a.name_bytes(&c),
                k,
                parent,
                ai,
                c.index,
                size,
            );
            part.children.push(id);
            if matches!(k, Kind::Folder | Kind::Archive) {
                nested.push((c, k, id));
            }
        }
    }
    let count = part.children.len() as u32 - first;
    part.nodes[parent as usize].first = first;
    part.nodes[parent as usize].count = count;
    progress.entries.fetch_add(count, Ordering::Relaxed);

    for (c, k, id) in nested {
        if k == Kind::Folder {
            add_archive_children(part, ai, c, id, keys, progress, depth + 1);
            continue;
        }
        match part.archives[ai as usize].archive.open_child(&c, keys) {
            Ok(child) => {
                let cid = part.archives.len() as u32;
                let root = child.root();
                part.archives.push(Opened { archive: child, node: id });
                progress.archives_done.fetch_add(1, Ordering::Relaxed);
                add_archive_children(part, cid, root, id, keys, progress, depth + 1);
            }
            Err(e) => {
                let n = part.nodes[id as usize];
                part.nodes[id as usize].kind = Kind::Broken;
                let name =
                    &part.names[n.name_off as usize..(n.name_off + n.name_len as u32) as usize];
                part.errors.push(format!("{}: {e}", String::from_utf8_lossy(name)));
            }
        }
    }
}

/// Parses one archive file on disk into a part rooted at node 0.
fn build_file(
    path: &Path,
    name: &str,
    keys: Option<&Keys>,
    progress: &Progress,
) -> (Part, Option<Mapping>) {
    let mut part = Part::default();
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    push_node(
        &mut part.nodes,
        &mut part.names,
        name.as_bytes(),
        Kind::Archive,
        u32::MAX,
        DISK,
        0,
        size,
    );
    let map = match Mapping::open(path) {
        Ok(m) => m,
        Err(e) => {
            part.nodes[0].kind = Kind::Broken;
            part.errors.push(format!("{}: {e}", path.display()));
            return (part, None);
        }
    };
    // SAFETY: the mapping is moved into the index next to the archives that borrow it, and the
    // index drops the archives first. The view's address does not move with the `Mapping`.
    let bytes: &'static [u8] = unsafe { std::mem::transmute::<&[u8], &'static [u8]>(map.bytes()) };
    match Archive::parse(bytes, name, keys) {
        Ok(a) => {
            let root = a.root();
            part.archives.push(Opened { archive: a, node: 0 });
            progress.archives_done.fetch_add(1, Ordering::Relaxed);
            add_archive_children(&mut part, 0, root, 0, keys, progress, 0);
        }
        Err(e) => {
            part.nodes[0].kind = Kind::Broken;
            part.errors.push(format!("{}: {e}", path.display()));
        }
    }
    (part, Some(map))
}

/// A disk folder as found by the walk: its files and subfolders, sorted.
struct DiskDir {
    name: String,
    dirs: Vec<DiskDir>,
    /// (name, path, size, is archive)
    files: Vec<(String, PathBuf, u64, bool)>,
}

fn walk_disk(path: &Path, name: String, mods: bool, top: bool) -> DiskDir {
    let mut d = DiskDir { name, dirs: Vec::new(), files: Vec::new() };
    let Ok(rd) = std::fs::read_dir(path) else { return d };
    let mut ents: Vec<_> = rd.flatten().collect();
    ents.sort_by_key(|e| e.file_name().to_ascii_lowercase());
    for e in ents {
        let Ok(ft) = e.file_type() else { continue };
        let n = e.file_name().to_string_lossy().into_owned();
        let p = e.path();
        if ft.is_dir() {
            if top && !mods && n.eq_ignore_ascii_case("mods") {
                continue;
            }
            d.dirs.push(walk_disk(&p, n, mods, false));
        } else {
            let size = e.metadata().map_or(0, |m| m.len());
            let rpf = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("rpf"));
            d.files.push((n, p, size, rpf));
        }
    }
    d
}

fn count_archives(d: &DiskDir) -> u32 {
    d.files.iter().filter(|f| f.3).count() as u32 + d.dirs.iter().map(count_archives).sum::<u32>()
}

fn collect_archives<'d>(d: &'d DiskDir, out: &mut Vec<&'d (String, PathBuf, u64, bool)>) {
    out.extend(d.files.iter().filter(|f| f.3));
    for s in &d.dirs {
        collect_archives(s, out);
    }
}

impl Index {
    /// Indexes everything under `root`. Archives parse on every core; keys are used for the
    /// encrypted ones. A cancelled build returns what it has.
    pub fn build(root: &Path, keys: Option<Arc<Keys>>, mods: bool, progress: &Progress) -> Self {
        let started = std::time::Instant::now();
        let top_name = root
            .file_name()
            .map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
        let tree = walk_disk(root, top_name, mods, true);
        progress.archives_total.store(count_archives(&tree), Ordering::Relaxed);

        let mut files = Vec::new();
        collect_archives(&tree, &mut files);
        let k = keys.as_deref();
        let mut parts: Vec<(Part, Option<Mapping>)> = files
            .par_iter()
            .map(|(name, path, _, _)| build_file(path, name, k, progress))
            .collect();
        // Parts come back in walk order; hand them out by path as the merge reaches each file.
        let mut by_path: std::collections::HashMap<&Path, usize> =
            files.iter().enumerate().map(|(i, f)| (f.1.as_path(), i)).collect();

        let mut ix = Index {
            archives: Vec::new(),
            opens: Vec::new(),
            nodes: Vec::with_capacity(parts.iter().map(|p| p.0.nodes.len()).sum::<usize>() + 4096),
            children: Vec::new(),
            names: Vec::new(),
            lower: Vec::new(),
            _mappings: Vec::with_capacity(parts.len()),
            root_path: root.to_path_buf(),
            keys,
            errors: Vec::new(),
            build_ms: 0,
        };
        let root_id = ix.push(tree.name.as_bytes(), Kind::DiskFolder, u32::MAX, DISK, 0, 0);
        ix.merge_disk(&tree, root_id, &mut parts, &mut by_path);
        ix.opens.resize(ix.nodes.len(), DISK);
        for (i, o) in ix.archives.iter().enumerate() {
            ix.opens[o.node as usize] = i as u32;
        }
        ix.lower = ix.names.to_ascii_lowercase();
        ix.build_ms = started.elapsed().as_millis() as u64;
        ix
    }

    fn push(
        &mut self,
        name: &[u8],
        kind: Kind,
        parent: u32,
        archive: u32,
        entry: u32,
        size: u64,
    ) -> u32 {
        push_node(&mut self.nodes, &mut self.names, name, kind, parent, archive, entry, size)
    }

    fn merge_disk(
        &mut self,
        d: &DiskDir,
        id: u32,
        parts: &mut [(Part, Option<Mapping>)],
        by_path: &mut std::collections::HashMap<&Path, usize>,
    ) {
        let first = self.children.len() as u32;
        let n = d.dirs.len() + d.files.len();
        self.children.resize(self.children.len() + n, 0);
        let mut slot = first as usize;
        let mut dir_ids = Vec::with_capacity(d.dirs.len());
        for s in &d.dirs {
            let c = self.push(s.name.as_bytes(), Kind::DiskFolder, id, DISK, 0, 0);
            self.children[slot] = c;
            slot += 1;
            dir_ids.push(c);
        }
        let mut archive_slots = Vec::new();
        for (name, path, size, rpf) in &d.files {
            if *rpf {
                // Placed when merged below, so its subtree follows it.
                archive_slots.push((slot, path.as_path()));
            } else {
                let c = self.push(name.as_bytes(), Kind::DiskFile, id, DISK, 0, *size);
                self.children[slot] = c;
            }
            slot += 1;
        }
        self.nodes[id as usize].first = first;
        self.nodes[id as usize].count = n as u32;
        for (slot, path) in archive_slots {
            let Some(pi) = by_path.remove(path) else { continue };
            let (part, map) = std::mem::take(&mut parts[pi]);
            let c = self.merge_part(part, id);
            self.children[slot] = c;
            if let Some(m) = map {
                self._mappings.push(m);
            }
        }
        for (s, c) in d.dirs.iter().zip(dir_ids) {
            self.merge_disk(s, c, parts, by_path);
        }
    }

    /// Appends a worker's part, renumbering its nodes, children, names and archives.
    fn merge_part(&mut self, part: Part, parent: u32) -> u32 {
        let node_base = self.nodes.len() as u32;
        let child_base = self.children.len() as u32;
        let name_base = self.names.len() as u32;
        let arch_base = self.archives.len() as u32;
        self.nodes.reserve(part.nodes.len());
        for (i, mut n) in part.nodes.into_iter().enumerate() {
            n.name_off += name_base;
            n.parent = if i == 0 { parent } else { n.parent + node_base };
            if n.count > 0 {
                n.first += child_base;
            }
            if n.archive != DISK {
                n.archive += arch_base;
            }
            self.nodes.push(n);
        }
        self.children.extend(part.children.into_iter().map(|c| c + node_base));
        self.names.extend_from_slice(&part.names);
        self.archives.extend(part.archives.into_iter().map(|mut o| {
            o.node += node_base;
            o
        }));
        self.errors.extend(part.errors);
        node_base
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub fn node(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }

    #[inline]
    pub fn archive_count(&self) -> usize {
        self.archives.len()
    }

    #[inline]
    pub fn name_bytes(&self, id: u32) -> &[u8] {
        let n = &self.nodes[id as usize];
        &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]
    }

    #[inline]
    pub fn name(&self, id: u32) -> Cow<'_, str> {
        String::from_utf8_lossy(self.name_bytes(id))
    }

    #[inline]
    pub fn lower_name(&self, id: u32) -> &[u8] {
        let n = &self.nodes[id as usize];
        &self.lower[n.name_off as usize..n.name_off as usize + n.name_len as usize]
    }

    /// The extension, lowercased, without the dot.
    pub fn ext(&self, id: u32) -> &[u8] {
        let n = self.lower_name(id);
        match memchr::memrchr(b'.', n) {
            Some(i) if i + 1 < n.len() => &n[i + 1..],
            _ => &[],
        }
    }

    #[inline]
    pub fn children(&self, id: u32) -> &[u32] {
        let n = &self.nodes[id as usize];
        if n.kind.is_container() || n.count > 0 {
            &self.children[n.first as usize..(n.first + n.count) as usize]
        } else {
            &[]
        }
    }

    /// Whether `id` has a container among its children, for the tree's disclosure arrows.
    pub fn has_subfolders(&self, id: u32) -> bool {
        self.children(id).iter().any(|&c| self.nodes[c as usize].kind.is_container())
    }

    /// Total entries under a container, counted on demand.
    pub fn descendants(&self, id: u32) -> u64 {
        let mut total = 0u64;
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            let kids = self.children(n);
            total += kids.len() as u64;
            stack.extend(kids.iter().copied().filter(|&c| self.nodes[c as usize].count > 0));
        }
        total
    }

    /// The node's path from the game folder, `\` separated, without the root's own name.
    pub fn path(&self, id: u32) -> String {
        let mut parts = Vec::new();
        let mut cur = id;
        while cur != 0 && cur != u32::MAX {
            parts.push(cur);
            cur = self.nodes[cur as usize].parent;
        }
        let mut s = String::with_capacity(parts.len() * 16);
        for (i, p) in parts.iter().rev().enumerate() {
            if i > 0 {
                s.push('\\');
            }
            s.push_str(&self.name(*p));
        }
        s
    }

    /// The node's path on disk, for files and folders outside archives, or the path of the
    /// disk archive that holds it followed by the path inside.
    pub fn full_path(&self, id: u32) -> String {
        let rel = self.path(id);
        if rel.is_empty() {
            self.root_path.display().to_string()
        } else {
            format!("{}\\{rel}", self.root_path.display())
        }
    }

    /// The ancestors of `id` from the root down, `id` included.
    pub fn ancestry(&self, id: u32) -> Vec<u32> {
        let mut v = Vec::new();
        let mut cur = id;
        while cur != u32::MAX {
            v.push(cur);
            cur = self.nodes[cur as usize].parent;
        }
        v.reverse();
        v
    }

    /// Finds a node by a path relative to the game folder (or absolute under it), ignoring
    /// case, `\` or `/` separated.
    pub fn lookup(&self, path: &str) -> Option<u32> {
        let root = self.root_path.to_string_lossy();
        let rel = path
            .get(..root.len())
            .filter(|h| h.eq_ignore_ascii_case(&root))
            .map_or(path, |_| &path[root.len()..]);
        let mut cur = 0u32;
        for part in rel.split(['\\', '/']).filter(|p| !p.is_empty()) {
            let want = part.as_bytes();
            cur = *self
                .children(cur)
                .iter()
                .find(|&&c| self.lower_name(c).eq_ignore_ascii_case(want))?;
        }
        Some(cur)
    }

    /// The archive a node is read from and its entry there.
    fn located(&self, id: u32) -> Option<(&Archive<'static>, Entry)> {
        let n = &self.nodes[id as usize];
        if n.archive == DISK {
            return None;
        }
        let a = &self.archives[n.archive as usize].archive;
        Some((a, a.entry(n.entry)))
    }

    /// The page sizes of a resource entry, which say how to read the pages [`read`](Self::read)
    /// returns for it.
    pub fn resource_pages(
        &self,
        id: u32,
    ) -> Option<(athanor_rpf::PageFlags, athanor_rpf::PageFlags)> {
        match self.located(id)?.1.kind {
            EntryKind::Resource { system, graphics, .. } => Some((system, graphics)),
            _ => None,
        }
    }

    /// The archive a container node opens, if it is one.
    pub fn opened_archive(&self, id: u32) -> Option<&Archive<'static>> {
        let o = *self.opens.get(id as usize)?;
        (o != DISK).then(|| &self.archives[o as usize].archive)
    }

    /// The decoded entry, with no copy when it is stored plain.
    pub fn read(&self, id: u32, standalone: bool) -> Result<Cow<'static, [u8]>, String> {
        let n = &self.nodes[id as usize];
        match n.kind {
            Kind::DiskFile | Kind::Broken if n.archive == DISK => {
                std::fs::read(self.full_path(id)).map(Cow::Owned).map_err(|e| e.to_string())
            }
            Kind::DiskFolder | Kind::Folder => Err("a folder has no contents".into()),
            Kind::Archive if n.archive == DISK => {
                std::fs::read(self.full_path(id)).map(Cow::Owned).map_err(|e| e.to_string())
            }
            _ => {
                let (a, e) = self.located(id).ok_or("not in an archive")?;
                let keys = self.keys.as_deref();
                let r = if standalone { a.read_file(&e, keys) } else { a.read(&e, keys) };
                r.map_err(|e| e.to_string())
            }
        }
    }

    /// Facts about an entry for the details pane.
    pub fn details(&self, id: u32) -> Vec<(&'static str, String)> {
        let n = &self.nodes[id as usize];
        let mut v = vec![
            ("Name", self.name(id).into_owned()),
            ("Path", self.path(id)),
            (
                "Kind",
                match n.kind {
                    Kind::DiskFolder => "Folder on disk",
                    Kind::DiskFile => "File on disk",
                    Kind::Archive => "RPF7 archive",
                    Kind::Folder => "Folder in an archive",
                    Kind::Binary => "File",
                    Kind::Resource => "Resource (RSC7)",
                    Kind::Broken => "Archive that did not open",
                }
                .into(),
            ),
        ];
        if n.kind.is_container() {
            v.push(("Entries", format!("{} here, {} in all", n.count, self.descendants(id))));
        }
        if let Some(a) = self.opened_archive(id) {
            v.push(("Encryption", a.encryption().label().into()));
            v.push(("Table entries", a.entry_count().to_string()));
            let s = a.stats();
            v.push((
                "Contents",
                format!(
                    "{} folders, {} files, {} resources, {} archives, {} encrypted",
                    s.directories, s.binaries, s.resources, s.archives, s.encrypted
                ),
            ));
        }
        if let Some((a, e)) = self.located(id) {
            v.push(("Entry", format!("#{} in {}", e.index, a.name())));
            match e.kind {
                EntryKind::Binary { offset, size, uncompressed, encrypted } => {
                    v.push(("Offset", format!("0x{:X}", offset as u64 * athanor_rpf::BLOCK)));
                    v.push(("Size", uncompressed.to_string()));
                    v.push((
                        "Stored",
                        if size == 0 { "uncompressed".into() } else { format!("{size} deflated") },
                    ));
                    v.push(("Encrypted", if encrypted { "yes" } else { "no" }.into()));
                }
                EntryKind::Resource { offset, system, graphics, .. } => {
                    v.push(("Offset", format!("0x{:X}", offset as u64 * athanor_rpf::BLOCK)));
                    if let Ok(s) = a.resource_size(&e) {
                        v.push(("Stored", s.to_string()));
                    }
                    v.push(("Version", ((system.version() << 4) | graphics.version()).to_string()));
                    v.push((
                        "System pages",
                        format!(
                            "{} in {} pages (0x{:08X})",
                            system.size(),
                            system.page_count(),
                            system.0
                        ),
                    ));
                    v.push((
                        "Graphics pages",
                        format!(
                            "{} in {} pages (0x{:08X})",
                            graphics.size(),
                            graphics.page_count(),
                            graphics.0
                        ),
                    ));
                    v.push(("Encrypted", if a.is_encrypted(&e) { "yes" } else { "no" }.into()));
                }
                EntryKind::Directory { first, count } => {
                    v.push(("Children", format!("{count} from #{first}")));
                }
            }
        } else if !n.kind.is_container() || n.kind == Kind::Archive {
            v.push(("Size", n.size.to_string()));
            v.push(("On disk", self.full_path(id)));
        }
        v
    }

    /// The stored size of an entry: compressed bytes, or the decoded size when stored plain.
    pub fn stored_size(&self, id: u32) -> u64 {
        match self.located(id) {
            Some((a, e)) => match e.kind {
                EntryKind::Binary { size, uncompressed, .. } => {
                    if size == 0 {
                        uncompressed as u64
                    } else {
                        size as u64
                    }
                }
                EntryKind::Resource { .. } => a.resource_size(&e).map_or(0, |s| s as u64),
                EntryKind::Directory { .. } => 0,
            },
            None => self.nodes[id as usize].size,
        }
    }

    /// Whether the entry is stored encrypted.
    pub fn is_encrypted(&self, id: u32) -> bool {
        self.located(id).is_some_and(|(a, e)| a.is_encrypted(&e))
    }

    /// Whether the entry is stored deflated.
    pub fn is_compressed(&self, id: u32) -> bool {
        self.located(id).is_some_and(|(_, e)| match e.kind {
            EntryKind::Binary { size, .. } => size != 0,
            EntryKind::Resource { .. } => true,
            EntryKind::Directory { .. } => false,
        })
    }

    /// Every node whose name (or, with `full_path`, whose path) holds `needle`, under `scope`
    /// when given. A needle with `*` or `?` is a glob. Results are in tree order.
    pub fn search(
        &self,
        needle: &str,
        case_sensitive: bool,
        full_path: bool,
        scope: Option<u32>,
    ) -> Vec<u32> {
        let needle = needle.trim();
        if needle.is_empty() {
            return Vec::new();
        }
        let in_scope = |id: u32| -> bool {
            let Some(s) = scope.filter(|&s| s != 0) else { return true };
            let mut cur = id;
            while cur != u32::MAX {
                if cur == s {
                    return true;
                }
                cur = self.nodes[cur as usize].parent;
            }
            false
        };
        if needle.contains(['*', '?']) {
            let g = athanor_cli::glob::Glob::new(needle);
            let whole = needle.contains(['\\', '/']);
            let mut hits: Vec<u32> = (1..self.nodes.len() as u32)
                .into_par_iter()
                .filter(|&id| {
                    let ok =
                        if whole { g.matches(&self.path(id)) } else { g.matches(&self.name(id)) };
                    ok && in_scope(id)
                })
                .collect();
            hits.par_sort_unstable();
            return hits;
        }
        let parts: Vec<Vec<u8>> = needle
            .split(['\\', '/'])
            .filter(|p| !p.is_empty())
            .map(|p| {
                if case_sensitive {
                    p.as_bytes().to_vec()
                } else {
                    p.to_ascii_lowercase().into_bytes()
                }
            })
            .collect();
        let Some(last) = parts.last() else { return Vec::new() };
        let pool = if case_sensitive { &self.names } else { &self.lower };
        // One pass over the pool for the last part, in parallel chunks. Chunks overlap by the
        // needle's length so a hit across a cut is still seen, then hits dedupe to nodes.
        let finder = memchr::memmem::Finder::new(last.as_slice());
        let chunk = (pool.len() / rayon::current_num_threads().max(1)).max(1 << 20);
        let starts: Vec<usize> = (0..pool.len()).step_by(chunk).collect();
        let mut hits: Vec<u32> = starts
            .par_iter()
            .flat_map_iter(|&s| {
                let end = (s + chunk + last.len()).min(pool.len());
                let hay = &pool[s..end];
                let mut out = Vec::new();
                let mut prev = u32::MAX;
                for at in finder.find_iter(hay) {
                    let off = (s + at) as u32;
                    if at >= chunk {
                        break;
                    }
                    // The node whose name starts at or before the hit.
                    let id = match self.nodes.binary_search_by_key(&off, |n| n.name_off) {
                        Ok(i) => i,
                        Err(i) => i - 1,
                    } as u32;
                    if id != prev {
                        out.push(id);
                        prev = id;
                    }
                }
                out
            })
            .collect();
        hits.dedup();
        let need_parents = full_path && parts.len() > 1;
        let lower_of = |id: u32| -> &[u8] {
            let n = &self.nodes[id as usize];
            &pool[n.name_off as usize..n.name_off as usize + n.name_len as usize]
        };
        hits.retain(|&id| {
            if id == 0 || !in_scope(id) {
                return false;
            }
            if !need_parents {
                return true;
            }
            // Earlier parts must match ancestors in order, nearest last.
            let mut want = parts.len() - 1;
            let mut cur = self.nodes[id as usize].parent;
            while want > 0 && cur != u32::MAX && cur != 0 {
                if memchr::memmem::find(lower_of(cur), &parts[want - 1]).is_some() {
                    want -= 1;
                }
                cur = self.nodes[cur as usize].parent;
            }
            want == 0
        });
        hits
    }
}

/// What a file holds, guessed from its extension, for the Type column.
pub fn describe(ext: &[u8], kind: Kind) -> &'static str {
    match kind {
        Kind::DiskFolder | Kind::Folder => return "Folder",
        Kind::Archive => return "Archive",
        Kind::Broken => return "Archive (unreadable)",
        _ => {}
    }
    match ext {
        b"ydr" => "Drawable",
        b"ydd" => "Drawable dictionary",
        b"yft" => "Fragment",
        b"ytd" => "Texture dictionary",
        b"ybn" => "Collision bounds",
        b"ymap" => "Map data",
        b"ytyp" => "Archetypes",
        b"ynd" => "Path nodes",
        b"ynv" => "Navigation mesh",
        b"ycd" => "Clip dictionary",
        b"yed" => "Expression dictionary",
        b"yld" => "Cloth dictionary",
        b"ypt" => "Particle effects",
        b"ysc" => "Script",
        b"ymt" => "Meta",
        b"ypdb" => "Pose matcher",
        b"yvr" => "Vehicle record",
        b"ywr" => "Waypoint record",
        b"yfd" => "Frame filter dictionary",
        b"awc" => "Audio wave container",
        b"rel" => "Audio data",
        b"gxt2" => "Text table",
        b"meta" | b"xml" => "XML",
        b"dat" => "Data",
        b"txt" | b"log" => "Text",
        b"ini" | b"cfg" => "Settings",
        b"rpf" => "Archive",
        b"exe" => "Program",
        b"dll" => "Library",
        b"cut" => "Cutscene",
        b"ide" | b"ipl" => "Item placement",
        b"pso" => "PSO data",
        b"bik" => "Video",
        b"ttf" | b"otf" => "Font",
        b"png" | b"dds" | b"jpg" | b"jpeg" | b"bmp" | b"tga" => "Image",
        _ if kind == Kind::Resource => "Resource",
        _ => "File",
    }
}

/// Whether a file is likely text, from its extension and first bytes.
pub fn looks_like_text(ext: &[u8], head: &[u8]) -> bool {
    if matches!(
        ext,
        b"xml"
            | b"meta"
            | b"txt"
            | b"ini"
            | b"cfg"
            | b"log"
            | b"ide"
            | b"ipl"
            | b"json"
            | b"csv"
            | b"lua"
            | b"sc"
            | b"sch"
            | b"nametable"
            | b"gfx"
            | b"dat"
    ) && !head.starts_with(b"PSIN")
        && !head.starts_with(b"RBF0")
    {
        return !head.iter().take(512).any(|&b| b == 0) || head.starts_with(&[0xFF, 0xFE]);
    }
    let sample = &head[..head.len().min(4096)];
    !sample.is_empty()
        && sample.iter().all(|&b| {
            b == b'\n' || b == b'\r' || b == b'\t' || (0x20..0x7F).contains(&b) || b >= 0x80
        })
}

/// A one-line summary of what binary formats the first bytes say a file is.
pub fn sniff(head: &[u8]) -> Option<&'static str> {
    let m = head.get(..4)?;
    Some(match m {
        b"RSC7" => "RSC7 resource",
        b"RBF0" => "RBF binary meta",
        b"PSIN" => "PSO meta",
        b"RPF7" => "RPF7 archive",
        b"DDS " => "DirectDraw surface",
        b"\x89PNG" => "PNG image",
        b"ADPC" | b"TADA" => "Audio",
        [0x4D, 0x5A, ..] => "Windows executable",
        b"<?xm" => "XML",
        _ => return None,
    })
}
