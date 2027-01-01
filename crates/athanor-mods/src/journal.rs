//! What an install changed, kept so it can be undone: each file it wrote or deleted, with the
//! file that was there before moved aside (a rename, so even a large archive costs nothing).
//!
//! Journals live in `<game>\.athanor\installs\<id>\`: `install.toml` and the moved files.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileChange {
    /// Path relative to the game folder.
    pub path: String,
    /// The file moved aside in the journal folder, or empty when there was none.
    #[serde(default)]
    pub backup: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Record {
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub package_id: String,
    #[serde(default)]
    pub source: String,
    /// Seconds since 1970.
    pub installed_at: u64,
    /// `mods` or `game`.
    pub destination: String,
    pub files: Vec<FileChange>,
    #[serde(default)]
    pub notes: Vec<String>,
}

/// An install's journal, written as it goes.
pub struct Journal {
    pub dir: PathBuf,
    pub record: Record,
    root: PathBuf,
    next: u32,
}

fn stamp() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn slug(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c.to_ascii_lowercase() } else { '_' })
        .collect();
    let s = s.trim_matches('_');
    if s.is_empty() { "package".into() } else { s.chars().take(40).collect() }
}

/// The folder in the game folder that holds the journals, and its name before the app was Athanor.
pub(crate) const HOME: &str = ".athanor";
pub(crate) const OLD_HOME: &str = ".rcw";

pub fn journals_dir(game: &Path) -> PathBuf {
    // A game folder with installs journaled under the old name keeps them, so each can be undone.
    let old = game.join(OLD_HOME).join("installs");
    if old.is_dir() { old } else { game.join(HOME).join("installs") }
}

/// A path relative to the game folder, `\\` or `/` separated, on disk.
pub fn full(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    p.extend(rel.split(['\\', '/']).filter(|s| !s.is_empty() && *s != "."));
    p
}

impl Journal {
    pub fn begin(game: &Path, mut record: Record) -> std::io::Result<Self> {
        record.installed_at = stamp();
        let base = journals_dir(game);
        let mut dir = base.join(format!("{}-{}", record.installed_at, slug(&record.name)));
        let mut n = 1;
        while dir.exists() {
            n += 1;
            dir = base.join(format!("{}-{}-{n}", record.installed_at, slug(&record.name)));
        }
        std::fs::create_dir_all(&dir)?;
        let j = Self { dir, record, root: game.to_path_buf(), next: 0 };
        j.save()?;
        Ok(j)
    }

    pub fn save(&self) -> std::io::Result<()> {
        let text = toml::to_string_pretty(&self.record)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        std::fs::write(self.dir.join("install.toml"), text)
    }

    fn seen(&self, rel: &str) -> bool {
        self.record.files.iter().any(|f| f.path.eq_ignore_ascii_case(rel))
    }

    /// Moves what is at `rel` aside, the first time this install touches it.
    fn keep(&mut self, rel: &str) -> std::io::Result<()> {
        if self.seen(rel) {
            return Ok(());
        }
        let full = full(&self.root, rel);
        let mut backup = String::new();
        if full.symlink_metadata().is_ok() {
            self.next += 1;
            backup = format!("{:04}.bak", self.next);
            std::fs::rename(&full, self.dir.join(&backup))?;
        }
        self.record.files.push(FileChange { path: rel.to_owned(), backup });
        self.save()
    }

    /// Writes `bytes` at `rel`, keeping what was there.
    pub fn write(&mut self, rel: &str, bytes: &[u8]) -> std::io::Result<()> {
        let full = full(&self.root, rel);
        if let Some(p) = full.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut tmp = full.as_os_str().to_owned();
        tmp.push(".athanor-tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, bytes).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        if let Err(e) = self.keep(rel) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if full.exists() {
            std::fs::remove_file(&full)?;
        }
        std::fs::rename(&tmp, &full)
    }

    /// Deletes `rel`, keeping it in the journal.
    pub fn delete(&mut self, rel: &str) -> std::io::Result<()> {
        let was_seen = self.seen(rel);
        self.keep(rel)?;
        if was_seen {
            let full = full(&self.root, rel);
            if full.exists() {
                std::fs::remove_file(full)?;
            }
        }
        Ok(())
    }

    pub fn finish(self) -> std::io::Result<Record> {
        self.save()?;
        Ok(self.record)
    }
}

/// An install found on disk.
#[derive(Debug, Clone)]
pub struct Installed {
    pub dir: PathBuf,
    pub record: Record,
}

/// Every install that can be undone, newest first.
pub fn list(game: &Path) -> Vec<Installed> {
    let Ok(rd) = std::fs::read_dir(journals_dir(game)) else { return Vec::new() };
    let mut v: Vec<Installed> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let dir = e.path();
            let text = std::fs::read_to_string(dir.join("install.toml")).ok()?;
            let record: Record = toml::from_str(&text).ok()?;
            Some(Installed { dir, record })
        })
        .collect();
    v.sort_by(|a, b| {
        b.record.installed_at.cmp(&a.record.installed_at).then_with(|| b.dir.cmp(&a.dir))
    });
    v
}

/// Undoes an install: each file goes back to what it was, in reverse order. Installs made
/// after it that touched the same files are undone first, so nothing is lost; returns the
/// names of every install undone.
pub fn undo(game: &Path, dir: &Path) -> Result<Vec<String>, String> {
    let all = list(game);
    let Some(pos) = all.iter().position(|i| i.dir == dir) else {
        return Err(format!("{} is not an install journal", dir.display()));
    };
    let target = &all[pos];
    let touched: Vec<String> =
        target.record.files.iter().map(|f| f.path.to_ascii_lowercase()).collect();
    // Later installs come first in `all`.
    let mut order: Vec<&Installed> = Vec::new();
    let mut paths = touched.clone();
    for later in all[..pos].iter().rev() {
        if later.record.files.iter().any(|f| paths.contains(&f.path.to_ascii_lowercase())) {
            order.push(later);
            paths.extend(later.record.files.iter().map(|f| f.path.to_ascii_lowercase()));
        }
    }
    order.reverse();
    order.push(target);
    let mut done = Vec::new();
    for i in order {
        undo_one(game, i)?;
        done.push(i.record.name.clone());
    }
    Ok(done)
}

fn undo_one(game: &Path, i: &Installed) -> Result<(), String> {
    for f in i.record.files.iter().rev() {
        let full = full(game, &f.path);
        if full.exists() {
            std::fs::remove_file(&full).map_err(|e| format!("{}: {e}", full.display()))?;
        }
        if !f.backup.is_empty() {
            let b = i.dir.join(&f.backup);
            if b.exists() {
                if let Some(p) = full.parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                std::fs::rename(&b, &full).map_err(|e| format!("{}: {e}", full.display()))?;
            }
        }
    }
    std::fs::remove_dir_all(&i.dir).map_err(|e| format!("{}: {e}", i.dir.display()))
}

/// Forgets an install: its journal and the files it kept are deleted, the changes stay.
pub fn forget(dir: &Path) -> std::io::Result<()> {
    std::fs::remove_dir_all(dir)
}
