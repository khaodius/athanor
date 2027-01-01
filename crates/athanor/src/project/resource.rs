//! FiveM resources: the folder holding an `fxmanifest.lua` (or the older `__resource.lua`)
//! that a file sits in, and the `[category]` folders above it. A folder such as `[MLO]` holds
//! dozens of resources, each with its own `stream` folder, so the project explorer groups by
//! resource and the editor names the resource and file an entity comes from.
//!
//! Every folder's answer is kept for the session: a project of thousands of files in a few
//! hundred folders stats each folder once, and looking a file up again is a hash lookup.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

/// The manifests FiveM reads, newest first.
pub const MANIFESTS: [&str; 2] = ["fxmanifest.lua", "__resource.lua"];

/// A resource folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// The folder's name, which is the resource's name in FiveM.
    pub name: String,
    /// The folder.
    pub root: PathBuf,
    /// The `[category]` folders above it, outermost first, joined with `/`; empty for none.
    pub category: String,
    /// The manifest found: `fxmanifest.lua` or `__resource.lua`.
    pub manifest: &'static str,
    /// A hash of the folder, which never is 0: the explorer's key for the resource.
    pub key: u64,
}

impl Resource {
    /// `[category]/name`, as the server's resources folder shows it.
    pub fn label(&self) -> String {
        if self.category.is_empty() {
            self.name.clone()
        } else {
            format!("{}/{}", self.category, self.name)
        }
    }

    /// A file's path inside the resource, such as `stream\\shell\\foo.ymap`; the full path
    /// when it is not inside.
    pub fn inner(&self, path: &Path) -> String {
        path.strip_prefix(&self.root).map_or_else(
            |_| path.display().to_string(),
            |p| p.display().to_string().replace('/', "\\"),
        )
    }
}

/// How far up from a file a manifest is looked for: FiveM resources nest
/// `resource\\stream\\[sub]\\...` a few folders deep at most.
const MAX_UP: usize = 12;

#[derive(Default)]
struct Cache {
    /// A folder's manifest, or none, as found on disk or by a walk.
    manifest: HashMap<PathBuf, Option<&'static str>>,
    /// The resource a folder's files belong to.
    owner: HashMap<PathBuf, Option<Arc<Resource>>>,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The manifest a folder holds.
fn manifest_in(dir: &Path) -> Option<&'static str> {
    MANIFESTS.into_iter().find(|m| dir.join(m).is_file())
}

/// Whether a folder name is a FiveM category: `[name]`.
fn is_category(name: &str) -> bool {
    name.len() > 2 && name.starts_with('[') && name.ends_with(']')
}

/// The name of a manifest file, when `name` is one.
pub fn manifest_name(name: &str) -> Option<&'static str> {
    MANIFESTS.into_iter().find(|m| name.eq_ignore_ascii_case(m))
}

/// A folder's key: its lowercase path hashed, never 0.
fn key_of(root: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    root.to_string_lossy().to_ascii_lowercase().hash(&mut h);
    h.finish().max(1)
}

/// Records what a walk saw: each folder and the manifest it holds, so the files found under
/// it are placed without touching the disk again.
pub fn learn(dirs: impl IntoIterator<Item = (PathBuf, Option<&'static str>)>) {
    let mut c = cache();
    for (d, m) in dirs {
        c.manifest.insert(d, m);
    }
    // A folder's owner can change when a manifest is learned above it.
    c.owner.clear();
}

/// Drops everything known, so manifests added or removed since are seen.
pub fn forget() {
    let mut c = cache();
    c.manifest.clear();
    c.owner.clear();
}

/// The resource a file belongs to.
pub fn of(path: &Path) -> Option<Arc<Resource>> {
    let dir = path.parent()?;
    if let Some(r) = cache().owner.get(dir) {
        return r.clone();
    }
    // Found outside the lock: a folder's first lookup stats the disk.
    let mut chain = Vec::new();
    let mut found = None;
    for d in dir.ancestors().take(MAX_UP) {
        let known = cache().manifest.get(d).copied();
        let m = match known {
            Some(m) => m,
            None => {
                let m = manifest_in(d);
                cache().manifest.insert(d.to_path_buf(), m);
                m
            }
        };
        chain.push(d);
        if let Some(m) = m {
            found = Some((d, m));
            break;
        }
    }
    let res = found.map(|(root, manifest)| {
        let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut cats: Vec<String> = root
            .ancestors()
            .skip(1)
            .map_while(|a| a.file_name().map(|n| n.to_string_lossy().into_owned()))
            .take_while(|n| is_category(n))
            .collect();
        cats.reverse();
        Arc::new(Resource {
            name,
            root: root.to_path_buf(),
            category: cats.join("/"),
            manifest,
            key: key_of(root),
        })
    });
    let mut c = cache();
    // Every folder between the file and the resource shares its answer. Without one, only the
    // file's own folder is kept, as a manifest may still be learned above it.
    if res.is_some() {
        for d in chain {
            c.owner.insert(d.to_path_buf(), res.clone());
        }
    } else {
        c.owner.insert(dir.to_path_buf(), None);
    }
    res
}

/// The resources of many files, in order, sharing one result per resource.
pub fn of_all<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<Option<Arc<Resource>>> {
    paths.into_iter().map(of).collect()
}

/// The manifest the editor writes for a resource it makes: a map resource for today's server.
const NEW_MANIFEST: &str = "fx_version 'cerulean'\ngame 'gta5'\n\nthis_is_a_map 'yes'\n";

/// The resource made for edits saved into a folder that holds other resources.
pub const EDITS_RESOURCE: &str = "edited_maps";

/// Whether a manifest's text has a `this_is_a_map` line that is not commented out.
fn says_map(text: &str) -> bool {
    text.lines().any(|l| {
        let l = l.trim_start();
        !l.starts_with("--") && l.starts_with("this_is_a_map")
    })
}

/// The resources directly in `dir` or one `[category]` level down.
fn resources_in(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return found };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        if manifest_in(&p).is_some() {
            found.push(p);
        } else if p.file_name().is_some_and(|n| is_category(&n.to_string_lossy()))
            && let Ok(sub) = std::fs::read_dir(&p)
        {
            found.extend(sub.flatten().map(|e| e.path()).filter(|q| manifest_in(q).is_some()));
        }
    }
    found
}

/// Where a save into `dir` puts the game's files it writes, so the server streams them with
/// no moving by hand: the `stream` folder of the resource `dir` is in, or of the one resource
/// it holds; else `dir` becomes a resource itself, or, when it is a `[category]` or holds
/// several, a new one in it for the edits. The resource made has its manifest.
pub fn stream_target(dir: &Path) -> PathBuf {
    let root = match of(&dir.join("_")) {
        Some(r) => {
            // Already under the resource's stream folder: keep the folder chosen.
            if dir.strip_prefix(r.root.join("stream")).is_ok() {
                return dir.to_path_buf();
            }
            r.root.clone()
        }
        None => {
            let inside = resources_in(dir);
            let category = dir.file_name().is_some_and(|n| is_category(&n.to_string_lossy()));
            match inside.as_slice() {
                [one] => one.clone(),
                [] if !category => dir.to_path_buf(),
                _ => dir.join(EDITS_RESOURCE),
            }
        }
    };
    root.join("stream")
}

/// Makes each resource the saved files are in ready to start: a manifest written where there
/// is none, and `this_is_a_map 'yes'` added where map files were saved and it is missing, so
/// the server reloads its map store when the resource starts. Returns what was done.
pub fn prepare(saved: &[PathBuf]) -> Vec<String> {
    let mut notes = Vec::new();
    let mut seen: std::collections::HashSet<PathBuf> = Default::default();
    for f in saved {
        let is_map = f.extension().is_some_and(|e| e.eq_ignore_ascii_case("ymap"));
        // A file in a `stream` folder with no manifest above belongs to the folder holding it.
        let root = match of(f) {
            Some(r) => r.root.clone(),
            None => {
                let Some(stream) = f
                    .ancestors()
                    .find(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("stream")))
                else {
                    continue;
                };
                let Some(root) = stream.parent() else { continue };
                root.to_path_buf()
            }
        };
        if !seen.insert(root.clone()) && !is_map {
            continue;
        }
        let name = root.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        match manifest_in(&root) {
            None => {
                if std::fs::write(root.join("fxmanifest.lua"), NEW_MANIFEST).is_ok() {
                    notes.push(format!("Made {name} a resource with its fxmanifest.lua"));
                    forget();
                }
            }
            Some(m) if is_map => {
                let path = root.join(m);
                let Ok(text) = std::fs::read_to_string(&path) else { continue };
                if says_map(&text) {
                    continue;
                }
                let sep = if text.ends_with('\n') || text.is_empty() { "" } else { "\n" };
                let new = format!("{text}{sep}\nthis_is_a_map 'yes'\n");
                if std::fs::write(&path, new).is_ok() {
                    notes.push(format!("Added this_is_a_map 'yes' to {name}'s {m}"));
                }
            }
            Some(_) => {}
        }
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_resource_and_its_categories() {
        let base = std::env::temp_dir().join(format!("athanor-res-{}", std::process::id()));
        let res = base.join("[MLO]").join("[houses]").join("nice_house");
        let stream = res.join("stream").join("shell");
        std::fs::create_dir_all(&stream).unwrap();
        std::fs::write(res.join("fxmanifest.lua"), b"fx_version 'cerulean'").unwrap();
        let file = stream.join("nice_house.ymap");
        let r = of(&file).expect("a resource");
        assert_eq!(r.name, "nice_house");
        assert_eq!(r.category, "[MLO]/[houses]");
        assert_eq!(r.label(), "[MLO]/[houses]/nice_house");
        assert_eq!(r.manifest, "fxmanifest.lua");
        assert_eq!(r.inner(&file), "stream\\shell\\nice_house.ymap");
        // The file's folder now answers from the cache, as do its parents.
        assert!(Arc::ptr_eq(&r, &of(&stream.join("other.ytyp")).unwrap()));
        assert!(of(&base.join("loose.ymap")).is_none());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn categories_need_brackets() {
        assert!(is_category("[MLO]"));
        assert!(!is_category("[]"));
        assert!(!is_category("MLO"));
        assert_eq!(manifest_name("FXManifest.lua"), Some("fxmanifest.lua"));
    }

    #[test]
    fn saves_land_in_a_stream_folder_with_a_manifest() {
        let base = std::env::temp_dir().join(format!("athanor-ready-{}", std::process::id()));
        // A plain folder becomes the resource.
        let plain = base.join("project");
        std::fs::create_dir_all(&plain).unwrap();
        forget();
        assert_eq!(stream_target(&plain), plain.join("stream"));
        // A category of several gets a resource of its own for the edits.
        let cat = base.join("[MLO]");
        for r in ["a", "b"] {
            std::fs::create_dir_all(cat.join(r)).unwrap();
            std::fs::write(cat.join(r).join("fxmanifest.lua"), "fx_version 'cerulean'\n").unwrap();
        }
        forget();
        assert_eq!(stream_target(&cat), cat.join(EDITS_RESOURCE).join("stream"));
        // Inside a resource: its stream folder.
        assert_eq!(stream_target(&cat.join("a")), cat.join("a").join("stream"));

        let saved =
            [cat.join("a").join("stream").join("x.ymap"), plain.join("stream").join("y.ymap")];
        let notes = prepare(&saved);
        assert_eq!(notes.len(), 2, "{notes:?}");
        let m = std::fs::read_to_string(cat.join("a").join("fxmanifest.lua")).unwrap();
        assert!(says_map(&m));
        assert!(plain.join("fxmanifest.lua").is_file());
        // Once is enough.
        forget();
        assert!(prepare(&saved).is_empty());
        assert!(!says_map("-- this_is_a_map 'yes'"));
        std::fs::remove_dir_all(&base).ok();
    }
}
