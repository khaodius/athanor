//! CodeWalker project files (`.cwproj`): a name and the files of each kind, stored relative
//! to the project file. The XML is the same CodeWalker writes, so a project opens in either.

use std::path::{Component, Path, PathBuf};

/// The kinds of file a project holds, in CodeWalker's order, with the element that lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FileKind {
    Ymap,
    Ytyp,
    Ybn,
    Ynd,
    Ynv,
    Trains,
    Scenario,
    AudioRel,
    Ydr,
    Ydd,
    Yft,
    Ytd,
    /// A resource's data file (`vehicles.meta`, `handling.meta`, `weapons.meta`...): not a
    /// kind CodeWalker lists, so its element is one CodeWalker skips when it reads the project.
    Meta,
}

impl FileKind {
    pub const ALL: [Self; 13] = [
        Self::Ymap,
        Self::Ytyp,
        Self::Ybn,
        Self::Ynd,
        Self::Ynv,
        Self::Trains,
        Self::Scenario,
        Self::AudioRel,
        Self::Ydr,
        Self::Ydd,
        Self::Yft,
        Self::Ytd,
        Self::Meta,
    ];

    /// The element in the project file.
    pub const fn element(self) -> &'static str {
        match self {
            Self::Ymap => "YmapFilenames",
            Self::Ytyp => "YtypFilenames",
            Self::Ybn => "YbnFilenames",
            Self::Ynd => "YndFilenames",
            Self::Ynv => "YnvFilenames",
            Self::Trains => "TrainsFilenames",
            Self::Scenario => "ScenarioFilenames",
            Self::AudioRel => "AudioRelFilenames",
            Self::Ydr => "YdrFilenames",
            Self::Ydd => "YddFilenames",
            Self::Yft => "YftFilenames",
            Self::Ytd => "YtdFilenames",
            Self::Meta => "MetaFilenames",
        }
    }

    /// The group's name in the project explorer.
    pub const fn group(self) -> &'static str {
        match self {
            Self::Ymap => "Ymap Files",
            Self::Ytyp => "Ytyp Files",
            Self::Ybn => "Ybn Files",
            Self::Ynd => "Ynd Files",
            Self::Ynv => "Ynv Files",
            Self::Trains => "Trains Files",
            Self::Scenario => "Scenario Files",
            Self::AudioRel => "Audio Rel Files",
            Self::Ydr => "Ydr Files",
            Self::Ydd => "Ydd Files",
            Self::Yft => "Yft Files",
            Self::Ytd => "Ytd Files",
            Self::Meta => "Data Files",
        }
    }

    /// The kind for a file name, by extension. Train tracks are `.dat` files named
    /// `trains*.dat`; other `.dat` files are audio data.
    pub fn of(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        let ext = name.rsplit('.').next()?;
        Some(match ext {
            "ymap" => Self::Ymap,
            "ytyp" => Self::Ytyp,
            "ybn" => Self::Ybn,
            "ynd" => Self::Ynd,
            "ynv" => Self::Ynv,
            "ymt" => Self::Scenario,
            "rel" => Self::AudioRel,
            "dat" if name.starts_with("trains") => Self::Trains,
            "dat" => Self::AudioRel,
            "ydr" => Self::Ydr,
            "ydd" => Self::Ydd,
            "yft" => Self::Yft,
            "ytd" => Self::Ytd,
            "meta" => Self::Meta,
            _ => return None,
        })
    }

    /// The extension a new file of this kind gets.
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Ymap => "ymap",
            Self::Ytyp => "ytyp",
            Self::Ybn => "ybn",
            Self::Ynd => "ynd",
            Self::Ynv => "ynv",
            Self::Trains => "dat",
            Self::Scenario => "ymt",
            Self::AudioRel => "dat151.rel",
            Self::Ydr => "ydr",
            Self::Ydd => "ydd",
            Self::Yft => "yft",
            Self::Ytd => "ytd",
            Self::Meta => "meta",
        }
    }
}

/// One file in a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectItem {
    pub kind: FileKind,
    /// As stored: relative to the project file, with backslashes.
    pub stored: String,
    /// Edited since it was saved.
    pub dirty: bool,
}

/// A project: what the file stores, and where it lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectFile {
    pub name: String,
    pub version: u32,
    pub items: Vec<ProjectItem>,
    /// The `.cwproj` file; none until the project is first saved.
    pub path: Option<PathBuf>,
    /// The project itself changed since it was saved.
    pub dirty: bool,
}

impl Default for ProjectFile {
    fn default() -> Self {
        Self { name: "New Project".into(), version: 1, items: Vec::new(), path: None, dirty: true }
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The text between `<tag>` and `</tag>`, or none for a missing or empty `<tag />`.
fn element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{tag}>"))? + start;
    Some(&xml[start..end])
}

fn items(xml: &str) -> impl Iterator<Item = String> + '_ {
    xml.split("<Item>")
        .skip(1)
        .filter_map(|s| s.split("</Item>").next())
        .map(|s| unescape(s.trim()))
}

impl ProjectFile {
    /// Reads a project file's text.
    pub fn parse(xml: &str) -> Result<Self, String> {
        let root = element(xml, "CodeWalkerProject")
            .ok_or("not a CodeWalker project: no <CodeWalkerProject>")?;
        let name = element(root, "Name").map(|n| unescape(n.trim())).unwrap_or_default();
        let version = root
            .find("<Version value=\"")
            .and_then(|i| root[i + 16..].split('"').next())
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        let mut out = Vec::new();
        for kind in FileKind::ALL {
            if let Some(list) = element(root, kind.element()) {
                out.extend(items(list).filter(|s| !s.is_empty()).map(|stored| ProjectItem {
                    kind,
                    stored,
                    dirty: false,
                }));
            }
        }
        Ok(Self { name, version, items: out, path: None, dirty: false })
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim_start_matches('\u{feff}');
        let mut p = Self::parse(text).map_err(|e| format!("{}: {e}", path.display()))?;
        p.path = Some(path.to_path_buf());
        Ok(p)
    }

    /// The file's text, as CodeWalker writes it.
    pub fn to_xml(&self) -> String {
        let mut s =
            String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<CodeWalkerProject>\r\n");
        s += &format!("  <Name>{}</Name>\r\n", escape(&self.name));
        s += &format!("  <Version value=\"{}\" />\r\n", self.version);
        for kind in FileKind::ALL {
            let mut list = self.items.iter().filter(|i| i.kind == kind).peekable();
            if list.peek().is_none() {
                s += &format!("  <{} />\r\n", kind.element());
                continue;
            }
            s += &format!("  <{}>\r\n", kind.element());
            for i in list {
                s += &format!("    <Item>{}</Item>\r\n", escape(&i.stored));
            }
            s += &format!("  </{}>\r\n", kind.element());
        }
        s += "</CodeWalkerProject>\r\n";
        s
    }

    /// Writes the project to its path, or to `path` when given, which becomes its path.
    pub fn save(&mut self, path: Option<&Path>) -> Result<PathBuf, String> {
        let target = match (path, &self.path) {
            (Some(p), old) => {
                // Items are stored relative to the project; moving it moves their base.
                if let Some(old) = old.clone() {
                    for item in &mut self.items {
                        let full = resolve(&old, &item.stored);
                        item.stored = relative_to(p, &full);
                    }
                }
                p.to_path_buf()
            }
            (None, Some(p)) => p.clone(),
            (None, None) => return Err("the project has no file yet".into()),
        };
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        athanor_settings::write_atomic(&target, self.to_xml().as_bytes())
            .map_err(|e| format!("{}: {e}", target.display()))?;
        self.path = Some(target.clone());
        self.dirty = false;
        Ok(target)
    }

    /// The folder the project's files are relative to.
    pub fn folder(&self) -> Option<&Path> {
        self.path.as_deref().and_then(Path::parent)
    }

    /// The full path of an item.
    pub fn full_path(&self, item: &ProjectItem) -> PathBuf {
        match &self.path {
            Some(p) => resolve(p, &item.stored),
            None => PathBuf::from(&item.stored),
        }
    }

    /// Adds a file by its path, if its kind is known and it is not there already. Returns
    /// whether it was added.
    pub fn add_file(&mut self, path: &Path) -> bool {
        let Some(kind) = FileKind::of(path) else { return false };
        let stored = match &self.path {
            Some(p) => relative_to(p, path),
            None => path.display().to_string(),
        };
        if self.items.iter().any(|i| i.kind == kind && i.stored.eq_ignore_ascii_case(&stored)) {
            return false;
        }
        self.items.push(ProjectItem { kind, stored, dirty: false });
        self.dirty = true;
        true
    }

    /// Adds many files at once, skipping unknown kinds and files already in the project.
    /// Returns how many were added and skipped. Linear in the project's size, so adding a
    /// folder of thousands of files to a project of thousands stays instant.
    pub fn add_files(&mut self, paths: &[PathBuf]) -> (usize, usize) {
        use std::collections::HashSet;
        let mut have: HashSet<(FileKind, String)> =
            self.items.iter().map(|i| (i.kind, i.stored.to_ascii_lowercase())).collect();
        let (mut added, mut skipped) = (0, 0);
        self.items.reserve(paths.len());
        for path in paths {
            let Some(kind) = FileKind::of(path) else {
                skipped += 1;
                continue;
            };
            let stored = match &self.path {
                Some(p) => relative_to(p, path),
                None => path.display().to_string(),
            };
            if !have.insert((kind, stored.to_ascii_lowercase())) {
                skipped += 1;
                continue;
            }
            self.items.push(ProjectItem { kind, stored, dirty: false });
            added += 1;
        }
        if added > 0 {
            self.dirty = true;
        }
        (added, skipped)
    }

    /// Adds a new, unsaved file of `kind` with the first free name like `ymap1.ymap`.
    pub fn add_new(&mut self, kind: FileKind) -> String {
        let stem = match kind {
            FileKind::Trains => "trains",
            FileKind::Scenario => "scenario",
            FileKind::AudioRel => "audio",
            FileKind::Ytyp => "types",
            _ => kind.extension(),
        };
        let mut n = 1;
        let name = loop {
            let name = format!("{stem}{n}.{}", kind.extension());
            if !self.items.iter().any(|i| i.stored.eq_ignore_ascii_case(&name)) {
                break name;
            }
            n += 1;
        };
        self.items.push(ProjectItem { kind, stored: name.clone(), dirty: true });
        self.dirty = true;
        name
    }

    /// Moves an item to `path`, as saving it under another name does.
    pub fn set_item_path(&mut self, index: usize, path: &Path) {
        let stored = match &self.path {
            Some(p) => relative_to(p, path),
            None => path.display().to_string(),
        };
        if let Some(item) = self.items.get_mut(index)
            && item.stored != stored
        {
            item.stored = stored;
            self.dirty = true;
        }
    }

    /// Whether an item's path can be written to: absolute, or relative to a saved project.
    pub fn has_location(&self, item: &ProjectItem) -> bool {
        self.path.is_some() || Path::new(&item.stored).is_absolute()
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.items.len() {
            self.items.remove(index);
            self.dirty = true;
        }
    }

    pub fn has_changes(&self) -> bool {
        self.dirty || self.items.iter().any(|i| i.dirty)
    }
}

/// `stored`, relative to the project file `project`, as a full path.
fn resolve(project: &Path, stored: &str) -> PathBuf {
    let rel = PathBuf::from(stored.replace('/', "\\"));
    if rel.is_absolute() {
        return normalize(&rel);
    }
    normalize(&project.parent().unwrap_or(Path::new("")).join(rel))
}

/// Drops `.` and folds `..` without touching the disk.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// `target` relative to the project file `project`'s folder, with backslashes as CodeWalker
/// stores it. On another drive the full path is kept.
fn relative_to(project: &Path, target: &Path) -> String {
    let base = normalize(project.parent().unwrap_or(Path::new("")));
    let base: Vec<Component> = base.components().collect();
    let tgt = normalize(target);
    let tgt: Vec<Component> = tgt.components().collect();
    let same = |a: &Component, b: &Component| {
        a.as_os_str().to_string_lossy().eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    };
    if base.first().zip(tgt.first()).is_none_or(|(a, b)| !same(a, b)) {
        return target.display().to_string();
    }
    let common = base.iter().zip(&tgt).take_while(|(a, b)| same(a, b)).count();
    let mut parts: Vec<String> = vec!["..".into(); base.len() - common];
    parts.extend(tgt[common..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()));
    parts.join("\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<CodeWalkerProject>\r\n  <Name>Test &amp; more</Name>\r\n  <Version value=\"1\" />\r\n  <YmapFilenames>\r\n    <Item>maps\\a.ymap</Item>\r\n    <Item>b.ymap</Item>\r\n  </YmapFilenames>\r\n  <YtypFilenames />\r\n  <TrainsFilenames>\r\n    <Item>trains10.dat</Item>\r\n  </TrainsFilenames>\r\n</CodeWalkerProject>\r\n";

    #[test]
    fn parses_codewalker_projects() {
        let p = ProjectFile::parse(SAMPLE).unwrap();
        assert_eq!(p.name, "Test & more");
        assert_eq!(p.version, 1);
        assert_eq!(p.items.len(), 3);
        assert_eq!(p.items[0].stored, "maps\\a.ymap");
        assert_eq!(p.items[2].kind, FileKind::Trains);
    }

    #[test]
    fn round_trips() {
        let p = ProjectFile::parse(SAMPLE).unwrap();
        let again = ProjectFile::parse(&p.to_xml()).unwrap();
        assert_eq!(p.items, again.items);
        assert_eq!(p.name, again.name);
        assert!(p.to_xml().contains("<YtypFilenames />"));
    }

    #[test]
    fn kinds_by_name() {
        assert_eq!(FileKind::of(Path::new("x/trains3.dat")), Some(FileKind::Trains));
        assert_eq!(FileKind::of(Path::new("dlc.dat151.rel")), Some(FileKind::AudioRel));
        assert_eq!(FileKind::of(Path::new("a.YMAP")), Some(FileKind::Ymap));
        assert_eq!(FileKind::of(Path::new("a.txt")), None);
    }

    #[test]
    fn new_names_count_up() {
        let mut p = ProjectFile::default();
        assert_eq!(p.add_new(FileKind::Ymap), "ymap1.ymap");
        assert_eq!(p.add_new(FileKind::Ymap), "ymap2.ymap");
        assert_eq!(p.add_new(FileKind::Ytyp), "types1.ytyp");
    }

    #[test]
    fn items_move_with_save_as() {
        let mut p = ProjectFile { path: Some("/p/proj/x.cwproj".into()), ..Default::default() };
        p.add_new(FileKind::Ytyp);
        p.set_item_path(0, Path::new("/p/proj/types/a.ytyp"));
        assert_eq!(p.items[0].stored, "types\\a.ytyp");
        assert!(p.has_location(&p.items[0]));
    }

    #[test]
    fn adds_many_without_duplicates() {
        let mut p = ProjectFile { path: Some("/p/proj/x.cwproj".into()), ..Default::default() };
        let files: Vec<PathBuf> = ["/p/proj/a.ymap", "/p/proj/A.YMAP", "/p/proj/b.ydr", "/p/c.txt"]
            .iter()
            .map(PathBuf::from)
            .collect();
        assert_eq!(p.add_files(&files), (2, 2));
        assert_eq!(p.add_files(&files[..1]), (0, 1));
        assert_eq!(p.items.len(), 2);
    }

    #[test]
    fn relative_paths() {
        let proj = Path::new("/p/proj/x.cwproj");
        assert_eq!(relative_to(proj, Path::new("/p/proj/maps/a.ymap")), "maps\\a.ymap");
        assert_eq!(relative_to(proj, Path::new("/p/other/a.ymap")), "..\\other\\a.ymap");
    }
}
