//! Putting a downloaded package in place.
//!
//! - **Installed**: the setup program runs silently. It is given this process's id and waits for
//!   it to end before it touches a file, so nothing is ever closed by force.
//! - **Portable**: every file of the package replaces its namesake. A running program can be
//!   renamed but not overwritten, so the old file moves aside and goes at the next start.
//!
//! Either way another Athanor that is still open keeps running from the files moved aside.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use crate::{Downloaded, Error, Result};

/// How the running copy was installed, which decides the package it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstallKind {
    /// By the setup program, which leaves its uninstaller beside the app.
    Setup,
    /// The `.zip`, unpacked anywhere.
    Portable,
    /// Built with cargo and run from its `target` folder; git updates it, not this.
    Source,
}

/// What the app does once the package is applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    /// The new version is in place: start this program and quit.
    Restart(PathBuf),
    /// The setup program waits for this one to quit, and starts the app itself if asked to.
    Quit,
}

/// The release file for `kind`, as `scripts/release.ps1` names it.
pub fn asset_name(kind: InstallKind, version: &str) -> Option<String> {
    match kind {
        InstallKind::Setup => Some(format!("athanor-{version}-x64-setup.exe")),
        InstallKind::Portable => Some(format!("athanor-{version}-x64-windows.zip")),
        InstallKind::Source => None,
    }
}

fn app_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    exe.parent()
        .map(Path::to_owned)
        .ok_or_else(|| Error::Install("the program has no folder".into()))
}

pub fn detect_install() -> InstallKind {
    app_dir().map_or(InstallKind::Portable, |d| classify(&d))
}

fn classify(dir: &Path) -> InstallKind {
    if dir.join("unins000.exe").is_file() {
        InstallKind::Setup
    } else if dir.ancestors().any(|d| d.join("CACHEDIR.TAG").is_file()) {
        // cargo marks its target folder with this file.
        InstallKind::Source
    } else {
        InstallKind::Portable
    }
}

pub(crate) fn apply(d: &Downloaded, relaunch: bool) -> Result<Applied> {
    match d.install {
        InstallKind::Setup => {
            let mut cmd = Command::new(&d.path);
            cmd.args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]);
            cmd.arg(format!("/WAITPID={}", std::process::id()));
            if relaunch {
                cmd.arg("/RELAUNCH=1");
            }
            cmd.spawn()
                .map_err(|e| Error::Install(format!("the setup program did not start: {e}")))?;
            Ok(Applied::Quit)
        }
        InstallKind::Portable => {
            let dir = app_dir()?;
            unpack(&std::fs::read(&d.path)?, &dir)?;
            let _ = std::fs::remove_dir_all(&d.dir);
            Ok(Applied::Restart(dir.join("athanor.exe")))
        }
        InstallKind::Source => Err(Error::Source(d.version.clone())),
    }
}

/// Replaces the files of `dir` with those of the package, whose files sit in one folder. On a
/// failure the files already replaced go back.
fn unpack(zip: &[u8], dir: &Path) -> Result<()> {
    let bad = |e: &dyn std::fmt::Display| Error::Install(format!("the package is damaged: {e}"));
    let zip = athanor_zip::Zip::parse(zip).map_err(|e| bad(&e))?;
    let mut files = Vec::new();
    for e in zip.entries.iter().filter(|e| !e.is_dir()) {
        let name = e.name.replace('\\', "/");
        let (_, file) = name.split_once('/').ok_or_else(|| bad(&name))?;
        if file.is_empty() || file.contains(['/', ':']) || file.starts_with('.') {
            return Err(bad(&name));
        }
        // Every file is inflated before the first one is replaced.
        files.push((file.to_owned(), zip.read_entry(e).map_err(|e| bad(&e))?));
    }
    if !files.iter().any(|(n, _)| n == "athanor.exe") {
        return Err(bad(&"it has no athanor.exe"));
    }
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::with_capacity(files.len());
    for (name, bytes) in &files {
        let target = dir.join(name);
        let put = move_aside(&target).and_then(|old| {
            done.push((target.clone(), old));
            std::fs::write(&target, bytes)
        });
        if let Err(e) = put {
            for (target, old) in done.iter().rev() {
                let _ = std::fs::remove_file(target);
                if let Some(old) = old {
                    let _ = std::fs::rename(old, target);
                }
            }
            return Err(Error::Install(format!("{}: {e}", target.display())));
        }
    }
    Ok(())
}

/// Renames `file` to the first free `<name>.N.old`, and says which; `None` when there is no file.
fn move_aside(file: &Path) -> std::io::Result<Option<PathBuf>> {
    if !file.exists() {
        return Ok(None);
    }
    let mut n = 0;
    loop {
        let mut old = file.as_os_str().to_owned();
        old.push(format!(".{n}.old"));
        let old = PathBuf::from(old);
        // One left by an earlier update may still be running.
        let _ = std::fs::remove_file(&old);
        if !old.exists() {
            return std::fs::rename(file, &old).map(|()| Some(old));
        }
        n += 1;
    }
}

/// Deletes the files earlier updates moved aside, and downloads older than a day: a newer one may
/// belong to another Athanor that has not installed it yet.
pub(crate) fn clean_up() {
    if let Ok(dir) = app_dir()
        && detect_install() != InstallKind::Source
    {
        clean_dir(&dir);
    }
    let Ok(temp) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for e in temp.flatten() {
        let ours = e.file_name().to_string_lossy().starts_with(crate::TEMP_PREFIX);
        let old = || {
            let t = e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            t.elapsed().is_ok_and(|d| d > Duration::from_secs(24 * 60 * 60))
        };
        if ours && old() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn clean_dir(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        // `<name>.<n>.old`, and nothing else that happens to end in .old.
        let moved = name
            .strip_suffix(".old")
            .and_then(|n| n.rsplit_once('.'))
            .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if moved {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("athanor-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = athanor_zip::Writer::new();
        for (n, b) in files {
            w.add(n, b);
        }
        w.finish()
    }

    #[test]
    fn tells_installs_apart() {
        let d = folder("kind");
        let bin = d.join("release");
        std::fs::create_dir_all(&bin).unwrap();
        assert_eq!(classify(&bin), InstallKind::Portable);
        std::fs::write(d.join("CACHEDIR.TAG"), "").unwrap();
        assert_eq!(classify(&bin), InstallKind::Source);
        std::fs::write(bin.join("unins000.exe"), "").unwrap();
        assert_eq!(classify(&bin), InstallKind::Setup);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn replaces_files_and_cleans_up() {
        let d = folder("unpack");
        std::fs::write(d.join("athanor.exe"), "one").unwrap();
        std::fs::write(d.join("notes.old"), "mine").unwrap();
        for v in ["two", "three"] {
            let p =
                package(&[("athanor-2/athanor.exe", v.as_bytes()), ("athanor-2/ath.exe", b"x")]);
            unpack(&p, &d).unwrap();
            assert_eq!(std::fs::read(d.join("athanor.exe")).unwrap(), v.as_bytes());
        }
        assert!(d.join("athanor.exe.0.old").exists());
        clean_dir(&d);
        assert!(!d.join("athanor.exe.0.old").exists());
        assert!(d.join("notes.old").exists() && d.join("ath.exe").exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_bad_package_changes_nothing() {
        let d = folder("bad");
        std::fs::write(d.join("athanor.exe"), "one").unwrap();
        for p in [
            package(&[("a/ath.exe", b"x")]),
            package(&[("a/athanor.exe", b"x"), ("a/../../evil.exe", b"x")]),
            package(&[("athanor.exe", b"x")]),
            b"not a zip".to_vec(),
        ] {
            assert!(unpack(&p, &d).is_err());
            assert_eq!(std::fs::read(d.join("athanor.exe")).unwrap(), b"one");
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn names_packages() {
        assert_eq!(asset_name(InstallKind::Setup, "0.2.0").unwrap(), "athanor-0.2.0-x64-setup.exe");
        assert_eq!(asset_name(InstallKind::Source, "0.2.0"), None);
    }
}
