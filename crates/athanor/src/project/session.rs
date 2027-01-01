//! What the Project page had open, kept in `session.txt` beside the settings so the next start
//! (a new build included) opens it again: the project file, and the folders and files added
//! to it, which are read again so files added to them since are picked up.

use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Session {
    pub project: Option<PathBuf>,
    pub folders: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
}

fn file() -> Option<PathBuf> {
    athanor_settings::Paths::detect().map(|p| p.config_dir.join("session.txt"))
}

fn push(list: &mut Vec<PathBuf>, p: &Path) -> bool {
    if list.iter().any(|q| q.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
        return false;
    }
    list.push(p.to_path_buf());
    true
}

impl Session {
    /// One `kind<TAB>path` line each.
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for l in text.lines() {
            let Some((k, v)) = l.split_once('\t') else { continue };
            let p = PathBuf::from(v.trim_end());
            match k {
                "project" => s.project = Some(p),
                "folder" => {
                    push(&mut s.folders, &p);
                }
                "file" => {
                    push(&mut s.files, &p);
                }
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let mut t = String::new();
        let mut line = |k: &str, p: &Path| {
            t.push_str(k);
            t.push('\t');
            t.push_str(&p.to_string_lossy());
            t.push('\n');
        };
        if let Some(p) = &self.project {
            line("project", p);
        }
        for p in &self.folders {
            line("folder", p);
        }
        for p in &self.files {
            line("file", p);
        }
        t
    }

    pub fn load() -> Self {
        file()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .map_or_else(Self::default, |t| Self::parse(&t))
    }

    pub fn store(&self) {
        let Some(f) = file() else { return };
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Err(e) = std::fs::write(&f, self.to_text()) {
            log::warn!("could not keep the open project in {}: {e}", f.display());
        }
    }

    pub fn add_folder(&mut self, p: &Path) -> bool {
        push(&mut self.folders, p)
    }

    pub fn add_file(&mut self, p: &Path) -> bool {
        // A file under a folder kept is read with it.
        if self.folders.iter().any(|f| p.starts_with(f)) {
            return false;
        }
        push(&mut self.files, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let mut s = Session { project: Some("C:\\p\\x.cwproj".into()), ..Default::default() };
        assert!(s.add_folder(Path::new("C:\\server\\[MLO]")));
        assert!(!s.add_folder(Path::new("c:\\SERVER\\[mlo]")));
        assert!(s.add_file(Path::new("C:\\loose\\a.ymap")));
        assert_eq!(Session::parse(&s.to_text()), s);
    }
}
