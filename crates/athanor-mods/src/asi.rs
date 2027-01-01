//! ASI mods and the loaders around them, beside `GTA5.exe`:
//!
//! - an ASI loader: a stand-in for a system DLL (`dinput8.dll`, `version.dll`, …) that loads
//!   every `*.asi` in the game folder when the game starts;
//! - Script Hook V (`ScriptHookV.dll`), which most script mods need;
//! - `OpenIV.asi`, the mod loader that makes the game read `mods\<path>` over `<path>`;
//! - the `.asi` plugins themselves.
//!
//! A disabled plugin is moved to `disabled-asi` in the game folder, where other tools look
//! for it too, and moved back to enable it.

use std::path::{Path, PathBuf};

use crate::journal::{HOME, OLD_HOME};

pub const DISABLED_DIR: &str = "disabled-asi";

/// DLL names ASI loaders take, none of which the game ships.
const LOADER_NAMES: &[&str] = &[
    "dinput8.dll",
    "xinput1_3.dll",
    "xinput1_4.dll",
    "xinput9_1_0.dll",
    "version.dll",
    "dsound.dll",
    "winmm.dll",
    "d3d9.dll",
    "wininet.dll",
    "winhttp.dll",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    pub name: String,
    pub enabled: bool,
    pub size: u64,
    pub path: PathBuf,
    /// Seconds since 1970 of its last change.
    pub modified: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    /// The loader's file name and what it says it is.
    pub loader: Option<(String, String)>,
    pub script_hook: Option<PathBuf>,
    /// `OpenIV.asi` in the game folder and enabled.
    pub mod_loader: bool,
    /// Files in the `mods` folder.
    pub mods_files: u64,
    pub plugins: Vec<Plugin>,
}

impl Status {
    /// What will keep mods from loading, in plain words.
    pub fn problems(&self) -> Vec<String> {
        let mut p = Vec::new();
        let enabled = self.plugins.iter().filter(|m| m.enabled).count();
        if self.loader.is_none() && enabled > 0 {
            p.push(format!(
                "{enabled} ASI plugin{} enabled but no ASI loader (such as dinput8.dll from Script Hook V) is in the game folder, so none will load.",
                if enabled == 1 { " is" } else { "s are" }
            ));
        }
        if self.mods_files > 0 && !self.mod_loader {
            p.push(
                "The mods folder holds files, but OpenIV.asi is not enabled: the game reads its own files instead.".into(),
            );
        }
        if self.mod_loader && self.loader.is_none() {
            p.push("OpenIV.asi needs an ASI loader to run.".into());
        }
        let needs_hook =
            self.plugins.iter().any(|m| m.enabled && !m.name.eq_ignore_ascii_case("OpenIV.asi"));
        if needs_hook && self.script_hook.is_none() {
            p.push(
                "Script Hook V (ScriptHookV.dll) is missing: most ASI script mods need it.".into(),
            );
        }
        p
    }
}

fn modified(md: &std::fs::Metadata) -> u64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// What a loader DLL says it is, from strings inside it.
fn describe_loader(name: &str, bytes: &[u8]) -> String {
    let find = |s: &[u8]| memchr::memmem::find(bytes, s).is_some();
    if find(b"Ultimate ASI Loader") || find(b"U\0l\0t\0i\0m\0a\0t\0e\0 \0A\0S\0I\0") {
        "Ultimate ASI Loader".into()
    } else if find(b"Loading *.asi plugins") || find(b"ScriptHookV") || find(b"Alexander Blade") {
        "ASI loader from Script Hook V".into()
    } else if find(b".asi") || find(b".\0a\0s\0i\0") {
        format!("ASI loader ({name})")
    } else {
        format!("{name}, which may be an ASI loader")
    }
}

/// Reads the state of the game folder.
pub fn scan(game: &Path) -> Status {
    let mut s = Status::default();
    if let Ok(rd) = std::fs::read_dir(game) {
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            let Ok(md) = e.metadata() else { continue };
            if !md.is_file() {
                continue;
            }
            if LOADER_NAMES.contains(&lower.as_str()) && s.loader.is_none() {
                let head = std::fs::read(e.path()).unwrap_or_default();
                s.loader = Some((name.clone(), describe_loader(&name, &head)));
            } else if lower == "scripthookv.dll" {
                s.script_hook = Some(e.path());
            } else if lower.ends_with(".asi") {
                if lower == "openiv.asi" {
                    s.mod_loader = true;
                }
                s.plugins.push(Plugin {
                    name,
                    enabled: true,
                    size: md.len(),
                    path: e.path(),
                    modified: modified(&md),
                });
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(game.join(DISABLED_DIR)) {
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(md) = e.metadata() else { continue };
            if md.is_file() && name.to_ascii_lowercase().ends_with(".asi") {
                s.plugins.push(Plugin {
                    name,
                    enabled: false,
                    size: md.len(),
                    path: e.path(),
                    modified: modified(&md),
                });
            }
        }
    }
    s.plugins.sort_by_key(|p| p.name.to_ascii_lowercase());
    s.mods_files = count_files(&game.join("mods"), 0);
    s
}

fn count_files(dir: &Path, depth: u32) -> u64 {
    if depth > 24 {
        return 0;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for e in rd.filter_map(|e| e.ok()) {
        match e.file_type() {
            Ok(t) if t.is_dir() => {
                // Journals are not mods.
                if depth == 0 && [HOME, OLD_HOME].iter().any(|n| e.file_name() == *n) {
                    continue;
                }
                n += count_files(&e.path(), depth + 1);
            }
            Ok(t) if t.is_file() => n += 1,
            _ => {}
        }
    }
    n
}

fn check_plugin_name(name: &str) -> Result<(), String> {
    if name.contains(['\\', '/', ':']) || !name.to_ascii_lowercase().ends_with(".asi") {
        return Err(format!("{name} is not an .asi file name"));
    }
    Ok(())
}

/// Enables or disables a plugin by moving it between the game folder and `disabled-asi`.
pub fn set_enabled(game: &Path, name: &str, on: bool) -> Result<(), String> {
    check_plugin_name(name)?;
    let (live, off) = (game.join(name), game.join(DISABLED_DIR).join(name));
    let (from, to) = if on { (off, live) } else { (live, off) };
    if !from.is_file() {
        return Err(format!("{name} is not {}", if on { "disabled" } else { "enabled" }));
    }
    if to.exists() {
        return Err(format!("{} is already there", to.display()));
    }
    if let Some(p) = to.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    std::fs::rename(&from, &to).map_err(|e| format!("{name}: {e}"))
}

/// Copies a plugin (or a loader DLL) into the game folder.
pub fn add(game: &Path, file: &Path) -> Result<String, String> {
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{} has no file name", file.display()))?
        .to_owned();
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".asi") && !lower.ends_with(".dll") {
        return Err(format!("{name} is neither an .asi plugin nor a .dll"));
    }
    let to = game.join(&name);
    if to.exists() {
        return Err(format!("{name} is already in the game folder"));
    }
    std::fs::copy(file, &to).map_err(|e| format!("{name}: {e}"))?;
    Ok(name)
}

/// Deletes a plugin, enabled or not.
pub fn remove(game: &Path, name: &str) -> Result<(), String> {
    check_plugin_name(name)?;
    for p in [game.join(name), game.join(DISABLED_DIR).join(name)] {
        if p.is_file() {
            return std::fs::remove_file(&p).map_err(|e| format!("{name}: {e}"));
        }
    }
    Err(format!("{name} is not in the game folder"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_toggle_remove() {
        let g = std::env::temp_dir().join(format!("athanor-asi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&g);
        std::fs::create_dir_all(g.join("mods").join("x64")).unwrap();
        std::fs::write(g.join("mods").join("x64").join("a.rpf"), b"x").unwrap();
        std::fs::write(g.join("TrainerV.asi"), b"MZ").unwrap();
        let s = scan(&g);
        assert_eq!(s.plugins.len(), 1);
        assert_eq!(s.mods_files, 1);
        assert_eq!(s.problems().len(), 3, "{:?}", s.problems());

        std::fs::write(g.join("dinput8.dll"), b"MZ..LOADER: Loading *.asi plugins").unwrap();
        std::fs::write(g.join("ScriptHookV.dll"), b"MZ").unwrap();
        std::fs::write(g.join("OpenIV.asi"), b"MZ").unwrap();
        let s = scan(&g);
        assert_eq!(s.loader.as_ref().unwrap().1, "ASI loader from Script Hook V");
        assert!(s.mod_loader && s.script_hook.is_some());
        assert!(s.problems().is_empty(), "{:?}", s.problems());

        set_enabled(&g, "OpenIV.asi", false).unwrap();
        let s = scan(&g);
        assert!(!s.mod_loader);
        assert!(s.plugins.iter().any(|p| p.name == "OpenIV.asi" && !p.enabled));
        assert_eq!(s.problems().len(), 1);
        assert!(set_enabled(&g, "OpenIV.asi", false).is_err());
        set_enabled(&g, "OpenIV.asi", true).unwrap();
        assert!(scan(&g).mod_loader);
        remove(&g, "TrainerV.asi").unwrap();
        assert!(remove(&g, "..\\x.asi").is_err());
        assert_eq!(scan(&g).plugins.len(), 1);
        let _ = std::fs::remove_dir_all(&g);
    }
}
