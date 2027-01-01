//! Installing `.oiv` packages: into the `mods` folder (the game's own files stay as they are;
//! a mod loader such as OpenIV.asi loads `mods\<path>` in place of `<path>`), or into the game
//! folder itself. Every file written or deleted goes through a [`Journal`] so the install can
//! be undone.
//!
//! Each top-level archive is read once (from `mods` when a copy is there, else from the game),
//! every command inside it is applied to its tree, nested archives included, and it is
//! written once, packed. Paths are checked so a package cannot reach outside the game folder.

use std::path::{Path, PathBuf};

use athanor_crypto::Keys;
use athanor_rpf::{Archive, File, Tree};

use crate::journal::{Journal, Record, full};
use crate::oiv::{Command, Package, decode_text};
use crate::text;
use crate::xml::{self, XmlCmd};
use crate::zip::Zip;

/// Where an install writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// `<game>\mods`: the game's files stay untouched.
    Mods,
    /// The game folder itself.
    Game,
}

impl Destination {
    pub fn label(self) -> &'static str {
        match self {
            Destination::Mods => "mods",
            Destination::Game => "game",
        }
    }
}

/// One planned or done step, for the preview and the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Add, Replace, Delete, Edit XML, Edit text, Create archive, Copy archive, Skip.
    pub what: &'static str,
    /// Where, `\` separated from the game folder, archives included.
    pub path: String,
    pub detail: String,
}

/// What an install did.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub steps: Vec<Step>,
    pub notes: Vec<String>,
    pub journal: Option<PathBuf>,
}

/// A path from a package, checked: relative, no `..`, no drive, `\` separated.
pub fn safe_rel(p: &str) -> Result<String, String> {
    let t = p.trim();
    if t.contains(':') || t.starts_with("\\\\") {
        return Err(format!("\"{p}\" is not a path inside the game folder"));
    }
    let parts: Vec<&str> =
        t.split(['\\', '/']).map(str::trim).filter(|s| !s.is_empty() && *s != ".").collect();
    if parts.is_empty() {
        return Err("an empty path".into());
    }
    if parts.contains(&"..") {
        return Err(format!("\"{p}\" leaves the game folder"));
    }
    Ok(parts.join("\\"))
}

fn join(a: &str, b: &str) -> String {
    if a.is_empty() { b.to_owned() } else { format!("{a}\\{b}") }
}

fn split_last(path: &str) -> (&str, &str) {
    match path.rfind('\\') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path),
    }
}

/// Whether a path relative to the game folder is inside `mods`.
pub fn in_mods(rel: &str) -> bool {
    rel.split(['\\', '/']).find(|s| !s.is_empty()).is_some_and(|s| s.eq_ignore_ascii_case("mods"))
}

/// Bytes of a file on disk, mapped on Windows.
enum Bytes {
    #[cfg(windows)]
    Map(athanor_rpf::Mapping),
    #[cfg(not(windows))]
    Vec(Vec<u8>),
}

impl Bytes {
    fn read(p: &Path) -> std::io::Result<Self> {
        #[cfg(windows)]
        {
            athanor_rpf::Mapping::open(p).map(Bytes::Map)
        }
        #[cfg(not(windows))]
        {
            std::fs::read(p).map(Bytes::Vec)
        }
    }

    fn get(&self) -> &[u8] {
        match self {
            #[cfg(windows)]
            Bytes::Map(m) => m.bytes(),
            #[cfg(not(windows))]
            Bytes::Vec(v) => v,
        }
    }
}

/// Runs a package.
pub struct Installer<'p, 'z> {
    pub game: PathBuf,
    pub keys: Option<&'p Keys>,
    pub dest: Destination,
    pkg: &'p Package,
    zip: &'p Zip<'z>,
    /// Only plan: nothing is read from archives or written.
    dry: bool,
    journal: Option<Journal>,
    report: Report,
    progress: Option<&'p (dyn Fn(&str) + Sync)>,
}

impl<'p, 'z> Installer<'p, 'z> {
    pub fn new(
        game: &Path,
        keys: Option<&'p Keys>,
        dest: Destination,
        pkg: &'p Package,
        zip: &'p Zip<'z>,
    ) -> Self {
        Self {
            game: game.to_path_buf(),
            keys,
            dest,
            pkg,
            zip,
            dry: false,
            journal: None,
            report: Report::default(),
            progress: None,
        }
    }

    /// Calls `f` with a line before each step.
    pub fn on_progress(mut self, f: &'p (dyn Fn(&str) + Sync)) -> Self {
        self.progress = Some(f);
        self
    }

    fn say(&self, s: &str) {
        if let Some(f) = self.progress {
            f(s);
        }
    }

    fn step(&mut self, what: &'static str, path: &str, detail: impl Into<String>) {
        self.report.steps.push(Step { what, path: path.to_owned(), detail: detail.into() });
    }

    /// Lists what the package will do, reading nothing but the package.
    pub fn plan(mut self) -> Result<Report, String> {
        self.dry = true;
        self.check_sources()?;
        let cmds = self.pkg.commands.clone();
        for c in &cmds {
            self.top(c)?;
        }
        Ok(self.report)
    }

    /// Installs, keeping a journal to undo it. On an error, what was done so far is undone.
    pub fn install(mut self, source: &str) -> Result<Report, String> {
        self.check_sources()?;
        let record = Record {
            name: self.pkg.title(),
            version: self.pkg.metadata.version.clone(),
            package_id: self.pkg.id.clone(),
            source: source.to_owned(),
            installed_at: 0,
            destination: self.dest.label().into(),
            files: Vec::new(),
            notes: Vec::new(),
        };
        let j =
            Journal::begin(&self.game, record).map_err(|e| format!("Starting the journal: {e}"))?;
        self.report.journal = Some(j.dir.clone());
        self.journal = Some(j);
        let cmds = self.pkg.commands.clone();
        for c in &cmds {
            if let Err(e) = self.top(c) {
                let dir = self.journal.take().map(|j| {
                    let _ = j.save();
                    j.dir
                });
                if let Some(dir) = dir {
                    let _ = crate::journal::undo(&self.game, &dir);
                }
                return Err(format!("{e}. Nothing was left changed."));
            }
        }
        let mut j = self.journal.take().unwrap();
        j.record.notes = self.report.notes.clone();
        j.finish().map_err(|e| format!("Saving the journal: {e}"))?;
        Ok(self.report)
    }

    fn check_sources(&self) -> Result<(), String> {
        for s in self.pkg.sources() {
            self.content(s)?;
        }
        Ok(())
    }

    /// A content file of the package. Sources are relative to its `content` folder.
    fn content(&self, source: &str) -> Result<std::borrow::Cow<'z, [u8]>, String> {
        let s = source.trim().trim_start_matches(['\\', '/']);
        self.zip
            .read(&format!("content/{s}"))
            .or_else(|_| self.zip.read(s))
            .map_err(|_| format!("the package lacks its content file {source}"))
    }

    /// Where a game path is written: under `mods`, unless already there or installing into
    /// the game folder.
    fn dest_rel(&self, rel: &str) -> String {
        if self.dest == Destination::Mods && !in_mods(rel) {
            format!("mods\\{rel}")
        } else {
            rel.to_owned()
        }
    }

    /// The current bytes of a game path: the `mods` copy when there is one.
    fn current(&self, rel: &str) -> Option<PathBuf> {
        let d = full(&self.game, &self.dest_rel(rel));
        if d.is_file() {
            return Some(d);
        }
        let g = full(&self.game, rel);
        g.is_file().then_some(g)
    }

    fn write(&mut self, rel: &str, bytes: &[u8]) -> Result<(), String> {
        if self.dry {
            return Ok(());
        }
        self.journal
            .as_mut()
            .ok_or("no journal")?
            .write(rel, bytes)
            .map_err(|e| format!("Writing {rel}: {e}"))
    }

    fn top(&mut self, c: &Command) -> Result<(), String> {
        match c {
            Command::Add { source, target } => {
                let rel = safe_rel(target)?;
                let to = self.dest_rel(&rel);
                let exists = self.current(&rel).is_some();
                self.say(&format!("Adding {rel}"));
                self.step(if exists { "Replace" } else { "Add" }, &to, source.as_str());
                if !self.dry {
                    let data = self.content(source)?;
                    self.write(&to, &data)?;
                }
            }
            Command::Delete { target } => {
                let rel = safe_rel(target)?;
                let to = self.dest_rel(&rel);
                if self.dest == Destination::Mods && !full(&self.game, &to).exists() {
                    self.step("Skip", &rel, "not in the mods folder; game files are left alone");
                    return Ok(());
                }
                self.step("Delete", &to, "");
                if !self.dry {
                    self.journal
                        .as_mut()
                        .ok_or("no journal")?
                        .delete(&to)
                        .map_err(|e| format!("Deleting {to}: {e}"))?;
                }
            }
            Command::Archive { path, create, kind, commands } => {
                if !kind.eq_ignore_ascii_case("rpf7") {
                    return Err(format!("{path}: archives of type {kind} are not GTA V archives"));
                }
                let rel = safe_rel(path)?;
                let to = self.dest_rel(&rel);
                let from = self.current(&rel);
                self.say(&format!("Opening {rel}"));
                match &from {
                    Some(f) if full(&self.game, &to) != *f => {
                        self.step("Copy archive", &to, "copied from the game, then edited")
                    }
                    Some(_) => {}
                    None if *create => self.step("Create archive", &to, "new archive"),
                    None => {
                        return Err(format!(
                            "{rel} is not in the game, and the package does not make it"
                        ));
                    }
                }
                if self.dry {
                    let mut t = Tree::new();
                    return self.in_tree(&mut t, &to, commands);
                }
                let bytes = match &from {
                    Some(f) => {
                        Some(Bytes::read(f).map_err(|e| format!("Reading {}: {e}", f.display()))?)
                    }
                    None => None,
                };
                let name = split_last(&rel).1.to_owned();
                let keys = self.keys;
                let out = {
                    let archive = match &bytes {
                        Some(b) => Some(
                            Archive::parse(b.get(), &name, keys)
                                .map_err(|e| format!("{rel}: {e}"))?,
                        ),
                        None => None,
                    };
                    let mut tree = match &archive {
                        Some(a) => {
                            Tree::from_archive(a, keys).map_err(|e| format!("{rel}: {e}"))?
                        }
                        None => Tree::new(),
                    };
                    self.in_tree(&mut tree, &to, commands)?;
                    self.say(&format!("Writing {to}"));
                    tree.write(keys).map_err(|e| format!("{rel}: {e}"))?
                };
                // The mapping must be gone before the file is replaced.
                drop(bytes);
                self.write(&to, &out)?;
            }
            Command::Xml { path, commands } | Command::Pso { path, commands } => {
                let pso = matches!(c, Command::Pso { .. });
                let rel = safe_rel(path)?;
                let to = self.dest_rel(&rel);
                self.step(
                    if pso { "Edit PSO" } else { "Edit XML" },
                    &to,
                    format!("{} edits", commands.len()),
                );
                if self.dry {
                    return Ok(());
                }
                let from = self.current(&rel).ok_or_else(|| format!("{rel} is not in the game"))?;
                let data = std::fs::read(&from).map_err(|e| format!("Reading {rel}: {e}"))?;
                let out = edit_xml_bytes(split_last(&rel).1, &data, commands, pso)?;
                self.write(&to, &out)?;
            }
            Command::Text { path, create, commands } => {
                let rel = safe_rel(path)?;
                let to = self.dest_rel(&rel);
                self.step("Edit text", &to, format!("{} edits", commands.len()));
                if self.dry {
                    return Ok(());
                }
                let data = match self.current(&rel) {
                    Some(f) => std::fs::read(&f).map_err(|e| format!("Reading {rel}: {e}"))?,
                    None if *create => Vec::new(),
                    None => return Err(format!("{rel} is not in the game")),
                };
                let (out, notes) = text::apply(&decode_text(&data), commands);
                self.report.notes.extend(notes.into_iter().map(|n| format!("{rel}: {n}")));
                self.write(&to, out.as_bytes())?;
            }
            Command::Defragment { .. } => {}
        }
        Ok(())
    }

    /// Runs commands inside an archive's tree. `at` names the archive for the report.
    fn in_tree(&mut self, tree: &mut Tree<'_>, at: &str, cmds: &[Command]) -> Result<(), String> {
        let keys = self.keys;
        for c in cmds {
            match c {
                Command::Add { source, target } => {
                    let rel = safe_rel(target)?;
                    let (t, inner) = descend(tree, &rel, keys, self.dry)?;
                    let (dir, name) = split_last(&inner);
                    let exists = t.file(&inner).is_some();
                    self.step(
                        if exists { "Replace" } else { "Add" },
                        &join(at, &rel),
                        source.as_str(),
                    );
                    if !self.dry {
                        let data = self.content(source)?.into_owned();
                        if t.dir(&inner).is_some() {
                            return Err(format!("{}: a folder is in the way", join(at, &rel)));
                        }
                        t.add(dir, File::from_contents(name, data))
                            .map_err(|e| format!("{}: {e}", join(at, &rel)))?;
                    }
                }
                Command::Delete { target } => {
                    let rel = safe_rel(target)?;
                    self.step("Delete", &join(at, &rel), "");
                    if !self.dry {
                        let (t, inner) = descend(tree, &rel, keys, false)?;
                        if t.file(&inner).is_none() && t.dir(&inner).is_none() {
                            self.report
                                .notes
                                .push(format!("{}: not there to delete", join(at, &rel)));
                        } else {
                            t.delete(&inner).map_err(|e| format!("{}: {e}", join(at, &rel)))?;
                        }
                    }
                }
                Command::Archive { path, create, commands, .. } => {
                    let rel = safe_rel(path)?;
                    let here = join(at, &rel);
                    if self.dry {
                        let how = if *create { "opened, or made when missing" } else { "opened" };
                        self.step("Open archive", &here, how);
                        self.in_tree(&mut Tree::new(), &here, commands)?;
                        continue;
                    }
                    let (t, inner) = descend(tree, &rel, keys, false)?;
                    if t.file(&inner).is_none() {
                        if !*create {
                            return Err(format!(
                                "{here} is not there, and the package does not make it"
                            ));
                        }
                        let empty = Tree::new().write(None).map_err(|e| e.to_string())?;
                        let (dir, name) = split_last(&inner);
                        t.add(dir, File::from_contents(name, empty))
                            .map_err(|e| format!("{here}: {e}"))?;
                        self.step("Create archive", &here, "new archive");
                    }
                    let sub = t.open_archive(&inner, keys).map_err(|e| format!("{here}: {e}"))?;
                    self.in_tree(sub, &here, commands)?;
                }
                Command::Xml { path, commands } | Command::Pso { path, commands } => {
                    let pso = matches!(c, Command::Pso { .. });
                    let rel = safe_rel(path)?;
                    let here = join(at, &rel);
                    self.step(
                        if pso { "Edit PSO" } else { "Edit XML" },
                        &here,
                        format!("{} edits", commands.len()),
                    );
                    if self.dry {
                        continue;
                    }
                    let (t, inner) = descend(tree, &rel, keys, false)?;
                    let f = t.file(&inner).ok_or_else(|| format!("{here} is not there"))?;
                    let data =
                        f.data.contents(keys).map_err(|e| format!("{here}: {e}"))?.into_owned();
                    let (dir, name) = split_last(&inner);
                    let out = edit_xml_bytes(name, &data, commands, pso)
                        .map_err(|e| format!("{here}: {e}"))?;
                    t.add(dir, File::from_contents(name, out))
                        .map_err(|e| format!("{here}: {e}"))?;
                }
                Command::Text { path, create, commands } => {
                    let rel = safe_rel(path)?;
                    let here = join(at, &rel);
                    self.step("Edit text", &here, format!("{} edits", commands.len()));
                    if self.dry {
                        continue;
                    }
                    let (t, inner) = descend(tree, &rel, keys, false)?;
                    let data = match t.file(&inner) {
                        Some(f) => {
                            f.data.contents(keys).map_err(|e| format!("{here}: {e}"))?.into_owned()
                        }
                        None if *create => Vec::new(),
                        None => return Err(format!("{here} is not there")),
                    };
                    let (out, notes) = text::apply(&decode_text(&data), commands);
                    self.report.notes.extend(notes.into_iter().map(|n| format!("{here}: {n}")));
                    let (dir, name) = split_last(&inner);
                    t.add(dir, File::from_contents(name, out.into_bytes()))
                        .map_err(|e| format!("{here}: {e}"))?;
                }
                Command::Defragment { .. } => {}
            }
        }
        Ok(())
    }
}

/// Follows a path into archives inside `tree` (`x64\dlc.rpf\data\file.meta`): each `.rpf`
/// part with more after it is opened. Returns the innermost tree and the rest of the path.
fn descend<'t, 'a>(
    tree: &'t mut Tree<'a>,
    rel: &str,
    keys: Option<&Keys>,
    dry: bool,
) -> Result<(&'t mut Tree<'a>, String), String> {
    let parts: Vec<&str> = rel.split('\\').collect();
    if dry {
        return Ok((tree, rel.to_owned()));
    }
    for i in 0..parts.len().saturating_sub(1) {
        if parts[i].to_ascii_lowercase().ends_with(".rpf") {
            let here = parts[..=i].join("\\");
            if tree.file(&here).is_some() {
                let sub = tree.open_archive(&here, keys).map_err(|e| format!("{here}: {e}"))?;
                return descend(sub, &parts[i + 1..].join("\\"), keys, dry);
            }
        }
    }
    Ok((tree, rel.to_owned()))
}

/// Runs XML commands on a file: text XML directly; a PSO or binary meta file through its XML
/// form when it can be written back.
pub fn edit_xml_bytes(
    name: &str,
    data: &[u8],
    cmds: &[XmlCmd],
    pso: bool,
) -> Result<Vec<u8>, String> {
    let kind = athanor_xml::Kind::of_file(name, data);
    match kind {
        Some(athanor_xml::Kind::Meta) => {
            let (text, xml_name) =
                athanor_xml::export(name, data, None).map_err(|e| e.to_string())?;
            let edited = run_xml(&text, cmds)?;
            athanor_xml::import(&xml_name, &edited, None, None)
                .map(|(d, _)| d)
                .map_err(|e| e.to_string())
        }
        Some(athanor_xml::Kind::Pso) | Some(athanor_xml::Kind::Rbf) => Err(format!(
            "{name} is a binary {} file, which cannot be written back yet",
            if pso { "PSO" } else { "metadata" }
        )),
        _ => {
            let text = decode_text(data);
            Ok(run_xml(&text, cmds)?.into_bytes())
        }
    }
}

fn run_xml(text: &str, cmds: &[XmlCmd]) -> Result<String, String> {
    let mut t = text.to_owned();
    for c in cmds {
        t = xml::apply(&t, c).map_err(|e| e.to_string())?;
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zip::Writer;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("athanor-mods-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const ASSEMBLY: &str = r#"<package version="2.1" id="{T}" target="Five">
  <metadata><name>T</name><version><major>1</major><minor>0</minor></version></metadata>
  <content>
    <add source="new.txt">new.txt</add>
    <add source="new.txt">existing.txt</add>
    <archive path="x64\a.rpf" createIfNotExist="False" type="RPF7">
      <add source="new.txt">data\added.txt</add>
      <delete>data\gone.txt</delete>
      <archive path="inner.rpf" createIfNotExist="True" type="RPF7">
        <add source="new.txt">deep\file.txt</add>
      </archive>
      <xml path="data\list.xml">
        <add xpath="/List/Items" append="Last"><Item>new</Item></add>
      </xml>
      <text path="data\lines.txt" createIfNotExist="True">
        <add>appended</add>
      </text>
    </archive>
    <text path="update\loose.dat" createIfNotExist="True"><add>LINE</add></text>
  </content>
</package>"#;

    fn package() -> Vec<u8> {
        let mut w = Writer::new();
        w.add("assembly.xml", ASSEMBLY.as_bytes());
        w.add("content/new.txt", b"hello");
        w.finish()
    }

    fn game(dir: &Path) {
        std::fs::write(dir.join("existing.txt"), b"old").unwrap();
        let mut t = Tree::new();
        t.add("data", File::from_contents("gone.txt", b"bye".to_vec())).unwrap();
        t.add(
            "data",
            File::from_contents(
                "list.xml",
                b"<List>\n  <Items>\n    <Item>a</Item>\n  </Items>\n</List>\n".to_vec(),
            ),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("x64")).unwrap();
        std::fs::write(dir.join("x64").join("a.rpf"), t.write(None).unwrap()).unwrap();
    }

    fn read_in(archive: &[u8], path: &str) -> Option<Vec<u8>> {
        let a = Archive::parse(archive, "a.rpf", None).unwrap();
        let mut t = Tree::from_archive(&a, None).unwrap();
        let (t, inner) = descend(&mut t, path, None, false).ok()?;
        t.file(&inner).map(|f| f.data.contents(None).unwrap().into_owned())
    }

    #[test]
    fn plan_install_undo() {
        let dir = temp("install");
        game(&dir);
        let pkg_bytes = package();
        let zip = Zip::parse(&pkg_bytes).unwrap();
        let pkg = Package::from_zip(&zip).unwrap();

        let plan = Installer::new(&dir, None, Destination::Mods, &pkg, &zip).plan().unwrap();
        let whats: Vec<&str> = plan.steps.iter().map(|s| s.what).collect();
        assert_eq!(
            whats,
            [
                "Add",
                "Replace",
                "Copy archive",
                "Add",
                "Delete",
                "Open archive",
                "Add",
                "Edit XML",
                "Edit text",
                "Edit text"
            ]
        );
        assert!(!dir.join("mods").exists(), "a plan writes nothing");

        let game_rpf = std::fs::read(dir.join("x64").join("a.rpf")).unwrap();
        let r = Installer::new(&dir, None, Destination::Mods, &pkg, &zip).install("t.oiv").unwrap();
        assert!(r.journal.is_some());
        // The game's own files are untouched.
        assert_eq!(std::fs::read(dir.join("existing.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read(dir.join("x64").join("a.rpf")).unwrap(), game_rpf);
        assert_eq!(std::fs::read(dir.join("mods").join("new.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(dir.join("mods").join("existing.txt")).unwrap(), b"hello");
        let m = std::fs::read(dir.join("mods").join("x64").join("a.rpf")).unwrap();
        assert_eq!(read_in(&m, "data\\added.txt").unwrap(), b"hello");
        assert!(read_in(&m, "data\\gone.txt").is_none());
        assert_eq!(read_in(&m, "inner.rpf\\deep\\file.txt").unwrap(), b"hello");
        let list = String::from_utf8(read_in(&m, "data\\list.xml").unwrap()).unwrap();
        assert_eq!(
            list,
            "<List>\n  <Items>\n    <Item>a</Item>\n    <Item>new</Item>\n  </Items>\n</List>\n"
        );
        assert_eq!(read_in(&m, "data\\lines.txt").unwrap(), b"appended\n");
        assert_eq!(
            std::fs::read(dir.join("mods").join("update").join("loose.dat")).unwrap(),
            b"LINE\n"
        );

        // A second install over the first, then undoing the first takes both back.
        let r2 =
            Installer::new(&dir, None, Destination::Mods, &pkg, &zip).install("t.oiv").unwrap();
        let list = crate::journal::list(&dir);
        assert_eq!(list.len(), 2);
        let first = list.iter().find(|i| Some(&i.dir) == r.journal.as_ref()).unwrap();
        let undone = crate::journal::undo(&dir, &first.dir).unwrap();
        assert_eq!(undone.len(), 2);
        assert!(r2.journal.is_some());
        assert!(!dir.join("mods").join("new.txt").exists());
        assert!(!dir.join("mods").join("x64").join("a.rpf").exists());
        assert!(crate::journal::list(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn into_game_folder_and_failures() {
        let dir = temp("game");
        game(&dir);
        let pkg_bytes = package();
        let zip = Zip::parse(&pkg_bytes).unwrap();
        let pkg = Package::from_zip(&zip).unwrap();
        let r = Installer::new(&dir, None, Destination::Game, &pkg, &zip).install("t.oiv").unwrap();
        assert_eq!(std::fs::read(dir.join("existing.txt")).unwrap(), b"hello");
        crate::journal::undo(&dir, r.journal.as_ref().unwrap()).unwrap();
        assert_eq!(std::fs::read(dir.join("existing.txt")).unwrap(), b"old");
        assert!(!dir.join("new.txt").exists());

        // A failing command leaves nothing behind.
        let bad = ASSEMBLY.replace("/List/Items", "/List/Nope");
        let mut w = Writer::new();
        w.add("assembly.xml", bad.as_bytes());
        w.add("content/new.txt", b"hello");
        let z = w.finish();
        let zip = Zip::parse(&z).unwrap();
        let pkg = Package::from_zip(&zip).unwrap();
        let e = Installer::new(&dir, None, Destination::Mods, &pkg, &zip)
            .install("bad.oiv")
            .unwrap_err();
        assert!(e.contains("selects nothing"), "{e}");
        assert!(!dir.join("mods").join("new.txt").exists());
        assert!(crate::journal::list(&dir).is_empty());

        assert!(safe_rel("..\\x").is_err() && safe_rel("C:\\x").is_err());
        assert_eq!(safe_rel("/a//b\\c").unwrap(), "a\\b\\c");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
