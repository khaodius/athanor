//! Which of the game's scripted map files (IPLs) a server's scripts load. The game never loads
//! those by itself: story mode's scripts do, and FiveM runs none of them, so on a server only
//! what a resource requests is there.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use athanor_crypto::hash::joaat_lower;
use rayon::prelude::*;

use crate::{lua, manifest::MANIFESTS, workspace};

/// Scripts past this size are data, not code that loads maps.
const MAX_SCRIPT: u64 = 8 << 20;

/// The resources whose scripts run with the files of `paths`: those holding any of them, and
/// the active workspace's enabled ones.
pub fn script_roots(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen: HashSet<&Path> = HashSet::new();
    let mut out = Vec::new();
    for p in paths {
        for a in p.ancestors().skip(1) {
            if !seen.insert(a) {
                break;
            }
            if MANIFESTS.iter().any(|m| a.join(m).is_file()) {
                out.push(a.to_path_buf());
                break;
            }
        }
    }
    let key = |p: &Path| p.to_string_lossy().to_ascii_lowercase().replace('/', "\\");
    let have: HashSet<String> = out.iter().map(|p| key(p)).collect();
    out.extend(workspace::enabled_roots().into_iter().filter(|r| !have.contains(&key(r))));
    out
}

/// The Lua scripts of a resource, outside its `stream` folder and of no resource below it.
fn scripts(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            if t.is_dir() {
                if !workspace::skipped_dir(&name)
                    && name != "node_modules"
                    && !(d == root && name == "stream")
                {
                    stack.push(e.path());
                }
            } else if name.ends_with(".lua")
                && !MANIFESTS.contains(&name.as_str())
                && e.metadata().is_ok_and(|m| m.len() <= MAX_SCRIPT)
            {
                out.push(e.path());
            }
        }
    }
    out
}

/// Whether a script calls the native that loads a map file.
fn requests(text: &str) -> bool {
    memchr::memmem::find(text.as_bytes(), b"RequestIpl").is_some()
}

/// The names one script gives map files to load, hashed: every string but those handed
/// straight to `RemoveIpl` or `IsIplActive`, as scripts keep the names in tables and wrappers.
fn names(text: &str, out: &mut HashSet<u32>) {
    lua::literals(text, |s, call| {
        if !s.is_empty() && s.len() <= 128 && !matches!(call, Some("RemoveIpl" | "IsIplActive")) {
            out.insert(joaat_lower(s.as_bytes()));
        }
    });
}

/// The name hashes of the map files the resources at `roots` may load. A resource where no
/// script calls `RequestIpl` loads none. Names are only looked up among the game's scripted
/// map files, so other strings in the set do no harm.
pub fn requested(roots: &[PathBuf]) -> HashSet<u32> {
    roots
        .par_iter()
        .map(|r| {
            let texts: Vec<String> = scripts(r)
                .iter()
                .filter_map(|p| std::fs::read(p).ok())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .collect();
            let mut out = HashSet::new();
            if texts.iter().any(|t| requests(t)) {
                for t in &texts {
                    names(t, &mut out);
                }
            }
            out
        })
        .reduce(HashSet::new, |mut a, b| {
            a.extend(b);
            a
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_requested_and_removed() {
        let mut out = HashSet::new();
        names(
            "RequestIpl('A_One')\nRemoveIpl(\"two\")\n-- RequestIpl('three')\n\
             local t = { 'four', \"five\" }\nif not IsIplActive('six') then end",
            &mut out,
        );
        let has = |n: &str| out.contains(&joaat_lower(n.as_bytes()));
        assert!(has("a_one") && has("four") && has("five"));
        assert!(!has("two") && !has("three") && !has("six"));
    }

    #[test]
    fn only_resources_that_request() {
        let root = std::env::temp_dir().join(format!("athanor-ipl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (r, text) in [("a", "RequestIpl(names[1])"), ("b", "print('x')")] {
            std::fs::create_dir_all(root.join(r).join("stream")).unwrap();
            std::fs::write(root.join(r).join("fxmanifest.lua"), "game 'gta5'").unwrap();
            std::fs::write(root.join(r).join("main.lua"), text).unwrap();
            std::fs::write(root.join(r).join("list.lua"), format!("names = {{ 'map_{r}' }}"))
                .unwrap();
            std::fs::write(root.join(r).join("stream/m.ymap"), "").unwrap();
        }
        let roots = script_roots(&[root.join("a/stream/m.ymap"), root.join("b/stream/m.ymap")]);
        assert_eq!(roots, [root.join("a"), root.join("b")]);
        let got = requested(&roots);
        assert!(got.contains(&joaat_lower(b"map_a")) && !got.contains(&joaat_lower(b"map_b")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
