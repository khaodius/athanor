//! The explorer's edit mode: importing files, making folders and archives, renaming, deleting
//! and defragmenting, in archives or in folders on disk.
//!
//! An edit runs in two steps. [`prepare`] reads the archive from a mapping of its own, edits
//! its tree and writes the new archive beside the old one, while the explorer still shows the
//! index. [`Commit::apply`] then swaps the new file in, or makes the change on disk. The index
//! maps every archive, and Windows refuses to replace a mapped file, so the explorer drops its
//! index between the two steps and builds it again after.

use std::path::{Path, PathBuf};
use std::time::Duration;

use athanor_crypto::Keys;
use athanor_rpf::{Archive, Encryption, File, Mapping, Tree};

use crate::explorer::index::Kind;

/// Where an edit happens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A folder on disk.
    Disk(PathBuf),
    /// Inside an archive file on disk.
    Archive {
        /// The archive file.
        file: PathBuf,
        /// Archives inside it on the way, each as its path in the archive before it.
        nested: Vec<String>,
        /// The folder inside the innermost archive, `\` separated; empty for its root.
        inner: String,
    },
}

impl Target {
    /// The file on disk the edit rewrites, when it rewrites one.
    pub fn archive_file(&self) -> Option<&Path> {
        match self {
            Target::Archive { file, .. } => Some(file),
            Target::Disk(_) => None,
        }
    }
}

/// Finds where a container is on disk from its ancestors below the game folder, each as its
/// name and kind, the container last. `None` for anything that cannot hold entries, such as an
/// archive that did not open.
pub fn locate(root: &Path, chain: &[(String, Kind)]) -> Option<Target> {
    let mut disk = root.to_path_buf();
    let mut archive: Option<(PathBuf, Vec<String>)> = None;
    let mut inner: Vec<&str> = Vec::new();
    for (name, kind) in chain {
        match (kind, &mut archive) {
            (Kind::DiskFolder, None) => disk.push(name),
            (Kind::Archive, None) => {
                disk.push(name);
                archive = Some((disk.clone(), Vec::new()));
            }
            (Kind::Archive, Some((_, nested))) => {
                inner.push(name);
                nested.push(inner.join("\\"));
                inner.clear();
            }
            (Kind::Folder, Some(_)) => inner.push(name),
            _ => return None,
        }
    }
    Some(match archive {
        Some((file, nested)) => Target::Archive { file, nested, inner: inner.join("\\") },
        None => Target::Disk(disk),
    })
}

/// Whether a path relative to the game folder is under its `mods` folder.
pub fn in_mods(rel: &str) -> bool {
    rel.split(['\\', '/']).find(|s| !s.is_empty()).is_some_and(|s| s.eq_ignore_ascii_case("mods"))
}

/// The same path under the `mods` folder, as a mod loader looks for it.
pub fn mods_path(rel: &str) -> String {
    let rel = rel.trim_start_matches(['\\', '/']);
    if rel.is_empty() { "mods".into() } else { format!("mods\\{rel}") }
}

/// Characters Windows and the game refuse in a name.
const BAD: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];

/// Checks one name for a file or folder, trimmed.
pub fn check_name(name: &str) -> Result<&str, String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("Enter a name.".into());
    }
    if n == "." || n == ".." || n.ends_with('.') {
        return Err(format!("\"{n}\" cannot be a name."));
    }
    if let Some(c) = n.chars().find(|c| BAD.contains(c) || c.is_control()) {
        return Err(if c.is_control() {
            "A name cannot hold control characters.".into()
        } else {
            format!("A name cannot hold {c}")
        });
    }
    Ok(n)
}

/// Checks a folder path to make, whose parts are `\` or `/` separated as CodeWalker allows.
pub fn check_folder_path(path: &str) -> Result<Vec<String>, String> {
    let parts: Vec<&str> =
        path.split(['\\', '/']).map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Err("Enter a name.".into());
    }
    parts.into_iter().map(|p| check_name(p).map(str::to_owned)).collect()
}

/// An archive name, checked, with `.rpf` added when it has none.
pub fn archive_name(name: &str) -> Result<String, String> {
    let n = check_name(name)?;
    Ok(if n.to_ascii_lowercase().ends_with(".rpf") { n.to_owned() } else { format!("{n}.rpf") })
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_owned() } else { format!("{dir}\\{name}") }
}

/// What to do.
#[derive(Debug, Clone)]
pub enum Op {
    /// Adds files from disk as they are, and folders with everything in them.
    Import(Vec<PathBuf>),
    /// Makes a folder, with any parents its `\` separated name needs.
    NewFolder(String),
    /// Makes an empty archive.
    NewArchive(String),
    Delete(Vec<String>),
    Rename {
        from: String,
        to: String,
    },
    /// Packs the archive; the target names it, with nothing inside.
    Defragment,
    /// Copies an archive on disk to its place under `mods`.
    CopyToMods {
        to: PathBuf,
    },
}

/// The step that changes what is on disk, run while nothing maps the files.
#[derive(Debug)]
pub enum Commit {
    /// Moves a new archive over the old one.
    Replace { tmp: PathBuf, file: PathBuf },
    /// Changes a folder on disk.
    Disk { dir: PathBuf, op: Op },
}

/// What [`prepare`] leaves to do, and the line that says what it did.
pub struct Prepared {
    pub commit: Commit,
    pub summary: String,
}

fn tmp_path(file: &Path) -> PathBuf {
    let mut s = file.as_os_str().to_owned();
    s.push(".athanor-tmp");
    PathBuf::from(s)
}

fn display_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Adds a local file, or a folder's files under a folder of its name. Returns the files added.
fn add_local(tree: &mut Tree, dir: &str, local: &Path, depth: u32) -> Result<usize, String> {
    if depth > 32 {
        return Err(format!("{}: folders nest too deep", local.display()));
    }
    let name = display_name(local);
    check_name(&name).map_err(|e| format!("{}: {e}", local.display()))?;
    if local.is_dir() {
        let sub = join(dir, &name);
        if tree.file(&sub).is_some() {
            return Err(format!("A file named {name} is already in the way."));
        }
        tree.create_dir(&sub).map_err(|e| e.to_string())?;
        let mut kids: Vec<PathBuf> = std::fs::read_dir(local)
            .map_err(|e| format!("{}: {e}", local.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        kids.sort();
        let mut n = 0;
        for k in kids {
            n += add_local(tree, &sub, &k, depth + 1)?;
        }
        return Ok(n);
    }
    let bytes = std::fs::read(local).map_err(|e| format!("{}: {e}", local.display()))?;
    if tree.dir(&join(dir, &name)).is_some() {
        return Err(format!("A folder named {name} is already in the way."));
    }
    tree.add(dir, File::from_contents(&name, bytes)).map_err(|e| e.to_string())?;
    Ok(1)
}

/// Applies `op` to the folder `inner` of a tree. Returns what it did.
fn apply_to_tree(tree: &mut Tree, inner: &str, op: &Op) -> Result<String, String> {
    if tree.dir(inner).is_none() {
        return Err(format!("The folder {inner} is no longer in the archive."));
    }
    let err = |e: athanor_rpf::WriteError| e.to_string();
    match op {
        Op::Import(paths) => {
            let mut n = 0;
            for p in paths {
                n += add_local(tree, inner, p, 0)?;
            }
            Ok(format!("Imported {n} file{}", if n == 1 { "" } else { "s" }))
        }
        Op::NewFolder(path) => {
            let parts = check_folder_path(path)?;
            let full = join(inner, &parts.join("\\"));
            if tree.dir(&full).is_some() {
                return Err(format!("A folder named {} already exists.", parts.join("\\")));
            }
            tree.create_dir(&full).map_err(err)?;
            Ok(format!("Made the folder {}", parts.join("\\")))
        }
        Op::NewArchive(name) => {
            let name = archive_name(name)?;
            let full = join(inner, &name);
            if tree.file(&full).is_some() || tree.dir(&full).is_some() {
                return Err(format!("{name} already exists."));
            }
            let bytes = Tree::new().write(None).map_err(err)?;
            tree.add(inner, File::from_contents(&name, bytes)).map_err(err)?;
            Ok(format!("Made the archive {name}"))
        }
        Op::Delete(names) => {
            for n in names {
                tree.delete(&join(inner, n)).map_err(err)?;
            }
            Ok(format!("Deleted {} item{}", names.len(), if names.len() == 1 { "" } else { "s" }))
        }
        Op::Rename { from, to } => {
            let to = check_name(to)?;
            tree.rename(&join(inner, from), to).map_err(err)?;
            Ok(format!("Renamed {from} to {to}"))
        }
        Op::Defragment => Ok("Defragmented".into()),
        Op::CopyToMods { .. } => Err("Only an archive on disk can be copied.".into()),
    }
}

/// Reads the archive in `bytes`, opens the archives along `nested`, applies `op` in `inner`
/// and writes the whole archive again, packed.
pub fn edit_bytes(
    bytes: &[u8],
    name: &str,
    nested: &[String],
    inner: &str,
    op: &Op,
    keys: Option<&Keys>,
) -> Result<(Vec<u8>, String), String> {
    let a = Archive::parse(bytes, name, keys).map_err(|e| format!("{name}: {e}"))?;
    let mut tree = Tree::from_archive(&a, keys).map_err(|e| format!("{name}: {e}"))?;
    let mut t = &mut tree;
    for p in nested {
        t = t.open_archive(p, keys).map_err(|e| format!("{p}: {e}"))?;
    }
    let summary = apply_to_tree(t, inner, op)?;
    if tree.encryption == Encryption::Aes && keys.is_none() {
        return Err(format!("{name} is AES encrypted and the game keys are not loaded."));
    }
    let out = tree.write(keys).map_err(|e| format!("{name}: {e}"))?;
    Ok((out, summary))
}

fn write_tmp(file: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let tmp = tmp_path(file);
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Writing {}: {e}", tmp.display()));
    }
    Ok(tmp)
}

/// Does the reading and writing of an edit that can happen while the index is up.
pub fn prepare(target: &Target, op: &Op, keys: Option<&Keys>) -> Result<Prepared, String> {
    match (target, op) {
        (Target::Archive { file, nested, inner }, Op::CopyToMods { to }) => {
            if !nested.is_empty() || !inner.is_empty() {
                return Err("Only an archive on disk can be copied.".into());
            }
            if to.symlink_metadata().is_ok() {
                return Err(format!(
                    "{} is already in the mods folder. Edit that copy, or delete it first.",
                    display_name(to)
                ));
            }
            if let Some(dir) = to.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            let tmp = tmp_path(to);
            if let Err(e) = std::fs::copy(file, &tmp) {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("Copying {}: {e}", file.display()));
            }
            Ok(Prepared {
                commit: Commit::Replace { tmp, file: to.clone() },
                summary: format!(
                    "Copied {} to the mods folder; this is the copy, ready to edit",
                    display_name(file)
                ),
            })
        }
        (Target::Archive { file, nested, inner }, op) => {
            let name = display_name(file);
            let before = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
            let (bytes, summary) = {
                let map = Mapping::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
                edit_bytes(map.bytes(), &name, nested, inner, op, keys)?
            };
            let summary = if matches!(op, Op::Defragment) {
                let sizes = format!(
                    "{} to {}",
                    crate::ui::widgets::human_size(before),
                    crate::ui::widgets::human_size(bytes.len() as u64)
                );
                match nested.last() {
                    Some(n) => format!(
                        "Defragmented {} in {name}, which went from {sizes}",
                        n.rsplit('\\').next().unwrap_or(n)
                    ),
                    None => format!("Defragmented {name}: {sizes}"),
                }
            } else {
                format!("{summary} in {name}")
            };
            let tmp = write_tmp(file, &bytes)?;
            Ok(Prepared { commit: Commit::Replace { tmp, file: file.clone() }, summary })
        }
        (Target::Disk(dir), op) => {
            let summary = check_disk(dir, op)?;
            Ok(Prepared { commit: Commit::Disk { dir: dir.clone(), op: op.clone() }, summary })
        }
    }
}

/// Checks a change to a folder on disk before the index is dropped for it.
fn check_disk(dir: &Path, op: &Op) -> Result<String, String> {
    if !dir.is_dir() {
        return Err(format!("{} is no longer a folder.", dir.display()));
    }
    let exists = |n: &str| dir.join(n).symlink_metadata().is_ok();
    Ok(match op {
        Op::Import(paths) => {
            for p in paths {
                check_name(&display_name(p)).map_err(|e| format!("{}: {e}", p.display()))?;
                if dir.join(display_name(p)) == *p {
                    return Err(format!("{} is already here.", display_name(p)));
                }
            }
            format!("Copied {} item{} into {}", paths.len(), plural(paths.len()), display_name(dir))
        }
        Op::NewFolder(path) => {
            let parts = check_folder_path(path)?;
            let rel = parts.join("\\");
            if exists(&rel) {
                return Err(format!("{rel} already exists."));
            }
            format!("Made the folder {rel}")
        }
        Op::NewArchive(name) => {
            let name = archive_name(name)?;
            if exists(&name) {
                return Err(format!("{name} already exists."));
            }
            format!("Made the archive {name}")
        }
        Op::Delete(names) => {
            for n in names {
                check_name(n)?;
            }
            format!("Deleted {} item{}", names.len(), plural(names.len()))
        }
        Op::Rename { from, to } => {
            check_name(from)?;
            let to = check_name(to)?;
            if exists(to) && !from.eq_ignore_ascii_case(to) {
                return Err(format!("{to} already exists."));
            }
            format!("Renamed {from} to {to}")
        }
        Op::Defragment | Op::CopyToMods { .. } => {
            return Err("Pick an archive for that.".into());
        }
    })
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Retries a file operation for a moment, while something that maps the file lets go of it.
fn retry<T>(what: &str, mut f: impl FnMut() -> std::io::Result<T>) -> Result<T, String> {
    let mut last = None;
    for attempt in 0..16 {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("{what}: {e}"));
            }
            Err(e) => last = Some(e),
        }
        if attempt < 15 {
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    Err(format!(
        "{what}: {}. Another program, the game, the world view or the Tools index may still \
         have it open.",
        last.map_or_else(String::new, |e| e.to_string())
    ))
}

fn copy_into(src: &Path, dir: &Path, depth: u32) -> Result<usize, String> {
    if depth > 32 {
        return Err(format!("{}: folders nest too deep", src.display()));
    }
    let to = dir.join(display_name(src));
    if src.is_dir() {
        std::fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        let mut n = 0;
        let kids = std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
        for k in kids.flatten() {
            n += copy_into(&k.path(), &to, depth + 1)?;
        }
        return Ok(n);
    }
    let tmp = tmp_path(&to);
    if let Err(e) = std::fs::copy(src, &tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Copying {}: {e}", src.display()));
    }
    replace(&tmp, &to)?;
    Ok(1)
}

fn replace(tmp: &Path, file: &Path) -> Result<(), String> {
    retry(&format!("Replacing {}", file.display()), || std::fs::rename(tmp, file)).inspect_err(
        |_| {
            let _ = std::fs::remove_file(tmp);
        },
    )
}

impl Commit {
    /// Makes the change on disk. Run it while nothing in the app maps the files.
    pub fn apply(self) -> Result<(), String> {
        match self {
            Commit::Replace { tmp, file } => replace(&tmp, &file),
            Commit::Disk { dir, op } => match op {
                Op::Import(paths) => {
                    for p in &paths {
                        copy_into(p, &dir, 0)?;
                    }
                    Ok(())
                }
                Op::NewFolder(path) => {
                    let parts = check_folder_path(&path)?;
                    let p = parts.iter().fold(dir, |d, s| d.join(s));
                    std::fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))
                }
                Op::NewArchive(name) => {
                    let p = dir.join(archive_name(&name)?);
                    let bytes = Tree::new().write(None).map_err(|e| e.to_string())?;
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&p)
                        .and_then(|mut f| std::io::Write::write_all(&mut f, &bytes))
                        .map_err(|e| format!("{}: {e}", p.display()))
                }
                Op::Delete(names) => {
                    for n in &names {
                        let p = dir.join(n);
                        let is_dir = p.symlink_metadata().is_ok_and(|m| m.is_dir());
                        retry(&format!("Deleting {}", p.display()), || {
                            if is_dir {
                                std::fs::remove_dir_all(&p)
                            } else {
                                std::fs::remove_file(&p)
                            }
                        })?;
                    }
                    Ok(())
                }
                Op::Rename { from, to } => {
                    let (a, b) = (dir.join(&from), dir.join(to.trim()));
                    retry(&format!("Renaming {}", a.display()), || std::fs::rename(&a, &b))
                }
                Op::Defragment | Op::CopyToMods { .. } => Ok(()),
            },
        }
    }

    /// Removes what a prepared edit left behind, when it is not applied.
    pub fn discard(self) {
        if let Commit::Replace { tmp, .. } = self {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

/// The names to select once the folder shows again after `op`.
pub fn names_after(op: &Op) -> Vec<String> {
    match op {
        Op::Import(paths) => paths.iter().map(|p| display_name(p)).collect(),
        Op::NewFolder(path) => {
            check_folder_path(path).ok().and_then(|p| p.into_iter().next()).into_iter().collect()
        }
        Op::NewArchive(name) => archive_name(name).ok().into_iter().collect(),
        Op::Rename { to, .. } => vec![to.trim().to_owned()],
        Op::Delete(_) | Op::Defragment | Op::CopyToMods { .. } => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(v: &[(&str, Kind)]) -> Vec<(String, Kind)> {
        v.iter().map(|(n, k)| ((*n).to_owned(), *k)).collect()
    }

    #[test]
    fn locates_disk_and_nested_archives() {
        let root = Path::new("C:\\gta");
        assert_eq!(locate(root, &[]), Some(Target::Disk(root.into())));
        assert_eq!(
            locate(root, &chain(&[("mods", Kind::DiskFolder)])),
            Some(Target::Disk(root.join("mods")))
        );
        assert_eq!(
            locate(
                root,
                &chain(&[
                    ("x64", Kind::DiskFolder),
                    ("a.rpf", Kind::Archive),
                    ("levels", Kind::Folder),
                    ("b.rpf", Kind::Archive),
                    ("sub", Kind::Folder),
                    ("deeper", Kind::Folder),
                ])
            ),
            Some(Target::Archive {
                file: root.join("x64").join("a.rpf"),
                nested: vec!["levels\\b.rpf".into()],
                inner: "sub\\deeper".into(),
            })
        );
        assert_eq!(locate(root, &chain(&[("a.rpf", Kind::Broken)])), None);
        assert_eq!(locate(root, &chain(&[("a.rpf", Kind::Archive), ("f", Kind::Binary)])), None);
    }

    #[test]
    fn names_are_checked() {
        assert_eq!(check_name("  a.ydr "), Ok("a.ydr"));
        assert!(check_name("").is_err());
        assert!(check_name("a/b").is_err());
        assert!(check_name("..").is_err());
        assert!(check_name("a\u{1}").is_err());
        assert_eq!(archive_name("new").as_deref(), Ok("new.rpf"));
        assert_eq!(archive_name("x.RPF").as_deref(), Ok("x.RPF"));
        assert_eq!(check_folder_path("a\\b/c"), Ok(vec!["a".into(), "b".into(), "c".into()]));
        assert!(check_folder_path("\\").is_err());
    }

    #[test]
    fn mods_paths() {
        assert!(in_mods("mods\\x64\\a.rpf"));
        assert!(in_mods("MODS"));
        assert!(!in_mods("x64\\mods\\a.rpf"));
        assert!(!in_mods(""));
        assert_eq!(mods_path("x64\\a.rpf"), "mods\\x64\\a.rpf");
    }

    fn sample() -> Vec<u8> {
        let mut inner = Tree::new();
        inner.add("", File::from_contents("in.txt", b"inner".to_vec())).unwrap();
        let mut t = Tree::new();
        t.add("data", File::from_contents("a.txt", b"hello".to_vec())).unwrap();
        t.add("", File::from_contents("dlc.rpf", inner.write(None).unwrap())).unwrap();
        t.write(None).unwrap()
    }

    fn read(bytes: &[u8]) -> Tree<'_> {
        let a = Archive::parse(bytes, "t.rpf", None).unwrap();
        Tree::from_archive(&a, None).unwrap().to_static()
    }

    #[test]
    fn edits_an_archive_and_one_inside_it() {
        let src = sample();
        let (out, _) =
            edit_bytes(&src, "t.rpf", &[], "data", &Op::NewFolder("x\\y".into()), None).unwrap();
        assert!(read(&out).dir("data\\x\\y").is_some());

        let op = Op::Rename { from: "a.txt".into(), to: "b.txt".into() };
        let (out, _) = edit_bytes(&src, "t.rpf", &[], "data", &op, None).unwrap();
        let t = read(&out);
        assert!(t.file("data\\b.txt").is_some() && t.file("data\\a.txt").is_none());

        let op = Op::NewArchive("more".into());
        let (out, _) = edit_bytes(&src, "t.rpf", &["dlc.rpf".into()], "", &op, None).unwrap();
        let mut t = read(&out);
        assert!(matches!(
            t.file("dlc.rpf").map(|f| &f.data),
            Some(athanor_rpf::Data::Binary { .. })
        ));
        let inner = t.open_archive("dlc.rpf", None).unwrap();
        assert!(inner.file("more.rpf").is_some() && inner.file("in.txt").is_some());

        let op = Op::Delete(vec!["a.txt".into()]);
        let (out, _) = edit_bytes(&src, "t.rpf", &[], "data", &op, None).unwrap();
        assert!(read(&out).file("data\\a.txt").is_none());

        assert!(edit_bytes(&src, "t.rpf", &[], "nope", &Op::Defragment, None).is_err());
        assert!(edit_bytes(b"junk", "t.rpf", &[], "", &Op::Defragment, None).is_err());
        let op = Op::NewArchive("dlc".into());
        assert!(edit_bytes(&src, "t.rpf", &[], "", &op, None).is_err());
    }

    #[test]
    fn names_to_select_after() {
        assert_eq!(names_after(&Op::NewFolder("a\\b".into())), vec!["a".to_owned()]);
        assert_eq!(names_after(&Op::NewArchive("n".into())), vec!["n.rpf".to_owned()]);
        assert!(names_after(&Op::Delete(vec!["a".into()])).is_empty());
    }
}
