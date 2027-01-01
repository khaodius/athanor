//! The open project, shared by the world view's toolbar and the Project page, and the Project
//! page itself.

pub mod file;
pub mod meta;
pub mod resource;
pub mod session;
pub mod view;
pub mod ytyp;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use athanor_crypto::hash::joaat;
use athanor_formats::map_write::{ArchetypeFields, REQUIRED_TYPES};
use athanor_formats::meta_write::Schema;
use athanor_world::Assets;
use gpui::{AppContext, Context, Entity, EventEmitter, PathPromptOptions};

use crate::state::AppState;
use file::{FileKind, ProjectFile};
use resource::Resource;
use ytyp::YtypDoc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectEvent {
    Changed,
    /// The Project page should come forward.
    Show,
    /// An archetype was made and its document should open.
    OpenArchetype {
        ytyp: u64,
        archetype: u64,
    },
    /// An item should be shown and scrolled to in the explorer, its resource opened.
    Reveal(usize),
}

pub struct ProjectState {
    pub(crate) state: Entity<AppState>,
    pub project: Option<ProjectFile>,
    /// The item picked in the explorer.
    pub selected: Option<usize>,
    pub message: Option<String>,
    /// The project's ytyp files that are read, by item.
    pub ytyps: HashMap<usize, YtypDoc>,
    /// Ytyp files that could not be read, by item, with why.
    pub ytyp_errors: HashMap<usize, String>,
    /// Ytyp files being read, by stored path.
    loading: HashSet<String>,
    /// Names typed or read, to show hashes by.
    names: HashMap<u32, String>,
    /// The game, once it is open: for names and the structure infos new files need.
    pub assets: Option<Assets>,
    /// Structure infos gathered from the game's files.
    schema: Option<Arc<Schema>>,
    /// Each item's FiveM resource, by item, and the items by lowercase full path.
    item_res: Vec<Option<Arc<Resource>>>,
    by_path: HashMap<String, usize>,
    /// The item list `item_res` was made for: its length, or stale after an item moved.
    res_for: Option<usize>,
    /// What is open, kept for the next start.
    session: session::Session,
}

/// Keeps `map`'s keys pointing at the same items after item `removed` is gone.
fn reindex<T>(map: &mut HashMap<usize, T>, removed: usize) {
    let old = std::mem::take(map);
    for (k, v) in old {
        match k.cmp(&removed) {
            std::cmp::Ordering::Less => {
                map.insert(k, v);
            }
            std::cmp::Ordering::Greater => {
                map.insert(k - 1, v);
            }
            std::cmp::Ordering::Equal => {}
        }
    }
}

impl EventEmitter<ProjectEvent> for ProjectState {}

use athanor_settings::documents_dir as documents;

impl ProjectState {
    pub fn new(state: Entity<AppState>) -> Self {
        Self {
            state,
            project: None,
            selected: None,
            message: None,
            ytyps: HashMap::new(),
            ytyp_errors: HashMap::new(),
            loading: HashSet::new(),
            names: HashMap::new(),
            assets: None,
            schema: None,
            item_res: Vec::new(),
            by_path: HashMap::new(),
            res_for: None,
            session: session::Session::default(),
        }
    }

    /// Opens what was open when the app last closed: the project file, then the folders and
    /// files added to it, read again.
    pub fn restore(&mut self, cx: &mut Context<Self>) {
        let s = session::Session::load();
        if s == session::Session::default() {
            return;
        }
        log::info!(
            target: "athanor::project",
            "reopening the last session: {} folders, {} files{}",
            s.folders.len(),
            s.files.len(),
            if s.project.is_some() { ", a project file" } else { "" }
        );
        if let Some(p) = s.project.as_ref().filter(|p| p.is_file()) {
            self.open_project_at(p, cx);
        }
        self.session = s.clone();
        for d in s.folders.iter().filter(|d| d.is_dir()) {
            self.add_folder_at(d.clone(), cx);
        }
        let files: Vec<PathBuf> = s.files.into_iter().filter(|f| f.is_file()).collect();
        if !files.is_empty() {
            cx.spawn(async move |this, cx| {
                let found = cx.background_executor().spawn(async move { readable(files) }).await;
                let _ = this.update(cx, |this, cx| this.add_found(found, cx));
            })
            .detach();
        }
    }

    fn clear_files(&mut self) {
        self.ytyps.clear();
        self.ytyp_errors.clear();
        self.loading.clear();
        self.res_for = None;
    }

    /// Finds each item's resource again when the list changed. Folders are looked up once a
    /// session, so this is hash lookups for a project already seen.
    fn refresh_resources(&mut self) {
        let n = self.project.as_ref().map_or(0, |p| p.items.len());
        if self.res_for == Some(n) {
            return;
        }
        self.res_for = Some(n);
        let Some(p) = self.project.as_ref() else {
            self.item_res.clear();
            self.by_path.clear();
            return;
        };
        let full: Vec<PathBuf> = p.items.iter().map(|i| p.full_path(i)).collect();
        // Archetypes are mostly named after their model files, as CodeWalker's JenkIndex
        // knows them from file names: a resource's own models name its ytyp's archetypes,
        // texture dictionaries and drawable dictionaries.
        for f in &full {
            if let Some(stem) =
                f.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('.').next())
                && !stem.is_empty()
            {
                let stem = stem.to_ascii_lowercase();
                let h = joaat(stem.as_bytes());
                self.names.entry(h).or_insert(stem);
            }
        }
        self.item_res = resource::of_all(full.iter().map(PathBuf::as_path));
        self.by_path = full
            .iter()
            .enumerate()
            .map(|(i, f)| (f.to_string_lossy().to_ascii_lowercase(), i))
            .collect();
    }

    /// An item's FiveM resource.
    pub fn resource(&self, ix: usize) -> Option<&Arc<Resource>> {
        self.item_res.get(ix)?.as_ref()
    }

    /// The item of a file, by its full path.
    pub fn item_at(&self, path: &Path) -> Option<usize> {
        self.by_path.get(&path.to_string_lossy().to_ascii_lowercase()).copied()
    }

    /// Brings the Project page forward on the item of `path`, its resource opened.
    pub fn reveal(&mut self, path: &Path, cx: &mut Context<Self>) {
        match self.item_at(path) {
            Some(ix) => {
                self.selected = Some(ix);
                cx.emit(ProjectEvent::Show);
                cx.emit(ProjectEvent::Reveal(ix));
                cx.notify();
            }
            None => self.say(format!("{} is not in the project", path.display()), cx),
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_resources();
        let path = self.project.as_ref().and_then(|p| p.path.clone());
        if self.session.project != path {
            self.session.project = path;
            self.session.store();
        }
        // Where saves put the game's files they write. A project with no file of its own
        // (folders added to a new project) saves into what was added: the one resource its
        // files are in, else the one folder added. Left at the default folder, the edited
        // collision and map files were written beside nothing the server runs, and uploading
        // the resource took none of them along.
        let dir =
            self.project.as_ref().and_then(|p| p.folder().map(Path::to_path_buf)).or_else(|| {
                let mut roots: Vec<&Path> =
                    self.item_res.iter().flatten().map(|r| r.root.as_path()).collect();
                roots.sort_unstable();
                roots.dedup();
                match (roots.as_slice(), self.session.folders.as_slice()) {
                    ([one], _) => Some(one.to_path_buf()),
                    (_, [one]) => Some(one.clone()),
                    _ => None,
                }
            });
        self.state.update(cx, |s, _| s.project_dir = dir);
        cx.emit(ProjectEvent::Changed);
        cx.notify();
    }

    pub fn say(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.message = Some(text.into());
        cx.notify();
    }

    pub fn show(&mut self, cx: &mut Context<Self>) {
        cx.emit(ProjectEvent::Show);
    }

    pub fn title(&self) -> String {
        match &self.project {
            Some(p) if p.has_changes() => format!("{}*", p.name),
            Some(p) => p.name.clone(),
            None => "No project".into(),
        }
    }

    pub fn new_project(&mut self, cx: &mut Context<Self>) {
        self.session = session::Session::default();
        self.session.store();
        self.project = Some(ProjectFile::default());
        self.selected = None;
        self.clear_files();
        self.say("New project. Save it to choose where its files go.", cx);
        self.changed(cx);
    }

    /// Adds a new file of `kind`, starting a project first if none is open.
    pub fn new_file(&mut self, kind: FileKind, cx: &mut Context<Self>) {
        if self.project.is_none() {
            self.project = Some(ProjectFile::default());
        }
        let Some(p) = self.project.as_mut() else { return };
        let name = p.add_new(kind);
        let ix = p.items.len() - 1;
        self.selected = Some(ix);
        if kind == FileKind::Ytyp {
            self.ytyps.insert(ix, YtypDoc::new(&name));
        }
        self.say(format!("Added {name}. It is written when the project is saved."), cx);
        self.changed(cx);
    }

    pub fn open_project(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open project".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = rx.await else { return };
            let Some(path) = paths.pop() else { return };
            let _ = this.update(cx, |this, cx| this.open_project_at(&path, cx));
        })
        .detach();
    }

    pub fn open_project_at(&mut self, path: &Path, cx: &mut Context<Self>) {
        match ProjectFile::load(path) {
            Ok(p) => {
                resource::forget();
                // A project opened replaces what was open with it.
                self.session =
                    session::Session { project: Some(path.to_path_buf()), ..Default::default() };
                self.session.store();
                let n = p.items.len();
                self.say(
                    format!("Opened {} with {n} file{}", p.name, if n == 1 { "" } else { "s" }),
                    cx,
                );
                self.project = Some(p);
                self.selected = None;
                self.clear_files();
                self.load_ytyps(cx);
                self.changed(cx);
            }
            Err(e) => self.say(format!("Could not open the project: {e}"), cx),
        }
    }

    pub fn open_files(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add to project".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let _ = this.update(cx, |this, _| {
                if paths.iter().fold(false, |c, p| this.session.add_file(p) | c) {
                    this.session.store();
                }
            });
            let found = cx.background_executor().spawn(async move { readable(paths) }).await;
            let _ = this.update(cx, |this, cx| this.add_found(found, cx));
        })
        .detach();
    }

    pub fn open_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add folder to project".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut dirs))) = rx.await else { return };
            let Some(dir) = dirs.pop() else { return };
            let _ = this.update(cx, |this, cx| {
                if this.session.add_folder(&dir) {
                    this.session.store();
                }
                this.add_folder_at(dir, cx);
            });
        })
        .detach();
    }

    /// Reads a folder's files into the project, off the UI thread.
    pub fn add_folder_at(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.say(format!("Reading {}…", dir.display()), cx);
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    let t = std::time::Instant::now();
                    let mut out = Vec::new();
                    let mut dirs = Vec::new();
                    walk(&dir, &mut out, &mut dirs, 0);
                    let walked = t.elapsed();
                    let mut found = readable(out);
                    log::info!(
                        target: "athanor::project",
                        "folder {}: {} files in {} folders found in {:.0} ms, escrow checked in {:.0} ms",
                        dir.display(),
                        found.files.len(),
                        dirs.len(),
                        walked.as_secs_f64() * 1000.,
                        (t.elapsed() - walked).as_secs_f64() * 1000.
                    );
                    found.dirs = dirs;
                    found
                })
                .await;
            let _ = this.update(cx, |this, cx| this.add_found(found, cx));
        })
        .detach();
    }

    fn add_found(&mut self, found: Found, cx: &mut Context<Self>) {
        let mut t = std::time::Instant::now();
        let lap = |what: &str, t: &mut std::time::Instant| {
            log::info!(
                target: "athanor::project",
                "add folder: {what} in {:.0} ms on the UI thread",
                t.elapsed().as_secs_f64() * 1000.
            );
            *t = std::time::Instant::now();
        };
        if self.project.is_none() {
            self.project = Some(ProjectFile::default());
        }
        resource::learn(found.dirs);
        let Some(p) = self.project.as_mut() else { return };
        let (added, skipped) = p.add_files(&found.files);
        lap("files added", &mut t);
        let mut msg = format!("Added {added} file{}", if added == 1 { "" } else { "s" });
        if skipped > 0 {
            msg += &format!("; {skipped} skipped as unknown kinds or already in the project");
        }
        if found.escrowed > 0 {
            msg += &format!(
                "; {} escrowed file{} left out (FiveM encrypts them, so they cannot be read)",
                found.escrowed,
                if found.escrowed == 1 { "" } else { "s" }
            );
        }
        self.refresh_resources();
        lap("resources found", &mut t);
        let resources: HashSet<&Path> =
            self.item_res.iter().flatten().map(|r| r.root.as_path()).collect();
        if !resources.is_empty() {
            msg += &format!(
                " across {} FiveM resource{}",
                resources.len(),
                if resources.len() == 1 { "" } else { "s" }
            );
        }
        self.say(msg, cx);
        self.load_ytyps(cx);
        lap("ytyp reads started", &mut t);
        self.changed(cx);
        lap("project views updated", &mut t);
    }

    /// Saves the project, asking where the first time.
    pub fn save_project(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.project.as_mut() else {
            self.say("No project is open", cx);
            return;
        };
        if p.path.is_none() {
            self.save_project_as(cx);
            return;
        }
        match p.save(None) {
            Ok(path) => self.say(format!("Saved {}", path.display()), cx),
            Err(e) => self.say(format!("Save failed: {e}"), cx),
        }
        self.changed(cx);
    }

    pub fn save_project_as(&mut self, cx: &mut Context<Self>) {
        self.save_project_as_then(false, cx);
    }

    /// Asks where to save the project and saves it, then its ytyp files when `then_items`.
    fn save_project_as_then(&mut self, then_items: bool, cx: &mut Context<Self>) {
        let Some(p) = self.project.as_ref() else { return };
        let dir = p.folder().map_or_else(documents, Path::to_path_buf);
        let _ = std::fs::create_dir_all(&dir);
        let name = format!("{}.cwproj", p.name);
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                let Some(p) = this.project.as_mut() else { return };
                if p.path.is_none()
                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                {
                    p.name = stem.to_string();
                }
                let ok = match p.save(Some(&path)) {
                    Ok(path) => {
                        this.say(format!("Saved {}", path.display()), cx);
                        true
                    }
                    Err(e) => {
                        this.say(format!("Save failed: {e}"), cx);
                        false
                    }
                };
                this.changed(cx);
                if ok && then_items {
                    this.save_ytyps(cx);
                }
            });
        })
        .detach();
    }

    pub fn close_project(&mut self, cx: &mut Context<Self>) {
        // Closed by hand: the next start opens nothing.
        self.session = session::Session::default();
        self.session.store();
        self.project = None;
        self.selected = None;
        self.message = None;
        self.clear_files();
        self.changed(cx);
    }

    /// Takes files the world view wrote into the project, adding the ones it lacks.
    /// Takes in the files a world save wrote and keeps them for the next start: a project
    /// with a file of its own is saved again (the world's save finishes after the project file
    /// was written, so the new files were missing from it); otherwise the files go into the
    /// session, as files added by hand do, since a save outside the project's folders (the
    /// default project folder) was left where nothing opened it again.
    pub fn add_saved(&mut self, files: &[PathBuf], cx: &mut Context<Self>) {
        if files.is_empty() {
            return;
        }
        let p = self.project.get_or_insert_with(ProjectFile::default);
        let added = files.iter().filter(|f| p.add_file(f)).count();
        let s = if files.len() == 1 { "" } else { "s" };
        if p.path.is_some() {
            if added == 0 && !p.dirty {
                return;
            }
            match p.save(None) {
                Ok(path) => self.say(
                    format!(
                        "Added {added} saved file{s} to the project and saved {}",
                        path.display()
                    ),
                    cx,
                ),
                Err(e) => self.say(format!("The project file was not saved: {e}"), cx),
            }
        } else {
            let mut kept = false;
            for f in files {
                kept |= self.session.add_file(f);
            }
            if kept {
                self.session.store();
            }
            if added > 0 {
                self.say(
                    format!("Added {added} saved file{s} to the project; they open again at the next start"),
                    cx,
                );
            }
        }
        self.changed(cx);
    }

    pub fn remove_selected(&mut self, cx: &mut Context<Self>) {
        if let (Some(p), Some(i)) = (self.project.as_mut(), self.selected) {
            p.remove(i);
            self.res_for = None;
            reindex(&mut self.ytyps, i);
            reindex(&mut self.ytyp_errors, i);
            self.selected = None;
            self.changed(cx);
        }
    }

    pub fn rename(&mut self, name: String, cx: &mut Context<Self>) {
        if let Some(p) = self.project.as_mut()
            && !name.trim().is_empty()
            && p.name != name
        {
            p.name = name.trim().to_string();
            p.dirty = true;
            self.changed(cx);
        }
    }
}

impl ProjectState {
    /// A hash's name: one typed or read in the project, else a file name in the game.
    pub fn name_of(&self, hash: u32) -> Option<String> {
        self.names
            .get(&hash)
            .cloned()
            .or_else(|| self.assets.as_ref()?.fs.name_of(hash).map(str::to_string))
    }

    pub fn learn_name(&mut self, hash: u32, name: String) {
        if hash != 0 && !name.is_empty() {
            self.names.insert(hash, name);
        }
    }

    /// The item and file of an open ytyp.
    pub fn ytyp(&self, id: u64) -> Option<(usize, &YtypDoc)> {
        self.ytyps.iter().find(|(_, d)| d.id == id).map(|(i, d)| (*i, d))
    }

    fn ytyp_ix(&self, id: u64) -> Option<usize> {
        self.ytyp(id).map(|(i, _)| i)
    }

    /// Marks a ytyp's item as saved or not by its archetypes.
    fn sync_dirty(&mut self, ix: usize) {
        let dirty = self.ytyps.get(&ix).is_some_and(YtypDoc::has_changes);
        if let Some(item) = self.project.as_mut().and_then(|p| p.items.get_mut(ix)) {
            item.dirty = dirty;
        }
    }

    /// Reads the project's ytyp files that are not read yet, in the background.
    fn load_ytyps(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.project.as_ref() else { return };
        let todo: Vec<(String, PathBuf)> = p
            .items
            .iter()
            .enumerate()
            .filter(|(i, it)| {
                it.kind == FileKind::Ytyp
                    && !self.ytyps.contains_key(i)
                    && !self.ytyp_errors.contains_key(i)
                    && !self.loading.contains(&it.stored)
            })
            .map(|(_, it)| (it.stored.clone(), p.full_path(it)))
            .collect();
        if todo.is_empty() {
            return;
        }
        self.loading.extend(todo.iter().map(|(s, _)| s.clone()));
        // All of them in one background job, read in parallel, and applied in one update: a
        // folder of hundreds of ytyp files would otherwise redraw and resync the project once
        // per file.
        cx.spawn(async move |this, cx| {
            let read: Vec<(String, Result<YtypDoc, String>)> = cx
                .background_executor()
                .spawn(async move {
                    use rayon::prelude::*;
                    todo.into_par_iter()
                        .map(|(stored, path)| {
                            let r = std::fs::read(&path)
                                .map_err(|e| format!("{}: {e}", path.display()))
                                .and_then(|b| {
                                    if athanor_game::is_escrowed(&b) {
                                        return Err(format!(
                                            "{}: escrowed by FiveM, so it cannot be read",
                                            path.display()
                                        ));
                                    }
                                    YtypDoc::read(b).map_err(|e| format!("{}: {e}", path.display()))
                                });
                            (stored, r)
                        })
                        .collect()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(p) = this.project.as_ref() else { return };
                let at: HashMap<&str, usize> = p
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| i.kind == FileKind::Ytyp)
                    .map(|(ix, i)| (i.stored.as_str(), ix))
                    .collect();
                let mut ok = Vec::new();
                let mut bad = Vec::new();
                let mut done = Vec::with_capacity(read.len());
                for (stored, r) in read {
                    if let Some(&ix) = at.get(stored.as_str()) {
                        match r {
                            Ok(doc) => ok.push((ix, doc)),
                            Err(e) => bad.push((ix, e)),
                        }
                    }
                    done.push(stored);
                }
                for s in &done {
                    this.loading.remove(s);
                }
                let failed = bad.len();
                let first = bad.first().map(|(_, e)| e.clone());
                this.ytyps.extend(ok);
                this.ytyp_errors.extend(bad);
                match (failed, first) {
                    (1, Some(e)) => this.say(format!("Could not read the ytyp: {e}"), cx),
                    (n, Some(e)) if n > 1 => {
                        this.say(format!("Could not read {n} ytyp files, such as {e}"), cx)
                    }
                    _ => {}
                }
                this.changed(cx);
            });
        })
        .detach();
    }

    /// Sets an archetype's fields.
    pub fn set_archetype(
        &mut self,
        ytyp: u64,
        archetype: u64,
        f: ArchetypeFields,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.ytyp_ix(ytyp) else { return };
        if self.ytyps.get_mut(&ix).is_some_and(|d| d.set(archetype, f)) {
            self.sync_dirty(ix);
            self.changed(cx);
        }
    }

    /// The ytyp new archetypes go into: `ytyp`, else a new file.
    fn target_ytyp(&mut self, ytyp: Option<u64>, cx: &mut Context<Self>) -> Option<usize> {
        if let Some(ix) = ytyp.and_then(|id| self.ytyp_ix(id)) {
            return Some(ix);
        }
        self.new_file(FileKind::Ytyp, cx);
        self.project.as_ref().map(|p| p.items.len() - 1)
    }

    /// Adds an archetype: a copy of `copy`, or CodeWalker's new one.
    pub fn add_archetype(
        &mut self,
        ytyp: Option<u64>,
        copy: Option<ArchetypeFields>,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.target_ytyp(ytyp, cx) else { return };
        let fields = copy.unwrap_or_else(|| {
            let name = "prop_alien_egg_01";
            let hash = joaat(name.as_bytes());
            self.learn_name(hash, name.into());
            ArchetypeFields::new(hash)
        });
        let Some(doc) = self.ytyps.get_mut(&ix) else { return };
        let (id, arch) = (doc.id, doc.add(fields));
        self.sync_dirty(ix);
        self.say("Added an archetype", cx);
        self.changed(cx);
        cx.emit(ProjectEvent::OpenArchetype { ytyp: id, archetype: arch });
    }

    pub fn delete_archetype(&mut self, ytyp: u64, archetype: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.ytyp_ix(ytyp) else { return };
        if self.ytyps.get_mut(&ix).is_some_and(|d| d.remove(archetype)) {
            self.sync_dirty(ix);
            self.say("Deleted the archetype", cx);
            self.changed(cx);
        }
    }

    /// CodeWalker's "New archetypes from YDR": asks for `.ydr` files and adds an archetype for
    /// each.
    pub fn archetypes_from_ydrs(&mut self, ytyp: Option<u64>, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("New archetypes from YDR".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let paths: Vec<PathBuf> = paths
                .into_iter()
                .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ydr")))
                .collect();
            if paths.is_empty() {
                let _ = this.update(cx, |this, cx| this.say("No .ydr files were picked", cx));
                return;
            }
            let (made, failed) =
                cx.background_executor().spawn(async move { ytyp::from_ydrs(&paths) }).await;
            let _ = this.update(cx, |this, cx| {
                let Some(ix) = this.target_ytyp(ytyp, cx) else { return };
                let n = made.len();
                let mut last = None;
                for (name, f) in made {
                    this.learn_name(f.name, name);
                    if let Some(doc) = this.ytyps.get_mut(&ix) {
                        last = Some((doc.id, doc.add(f)));
                    }
                }
                this.sync_dirty(ix);
                let mut msg = format!("Added {n} archetype{}", if n == 1 { "" } else { "s" });
                if !failed.is_empty() {
                    msg += &format!("; could not read {}", failed.join("; "));
                }
                this.say(msg, cx);
                this.changed(cx);
                if let Some((ytyp, archetype)) = last {
                    cx.emit(ProjectEvent::OpenArchetype { ytyp, archetype });
                }
            });
        })
        .detach();
    }

    /// Saves a ytyp to its file, asking where when it has none yet.
    pub fn save_ytyp(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(p) = self.project.as_ref() else { return };
        let Some(item) = p.items.get(ix) else { return };
        if !p.has_location(item) {
            self.save_ytyp_as(ix, cx);
            return;
        }
        let path = p.full_path(item);
        self.write_ytyp(ix, path, false, cx);
    }

    pub fn save_ytyp_as(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(p) = self.project.as_ref() else { return };
        let Some(item) = p.items.get(ix) else { return };
        let Some(id) = self.ytyps.get(&ix).map(|d| d.id) else {
            self.say("The ytyp is not read yet", cx);
            return;
        };
        let full = p.full_path(item);
        let dir = match full.parent() {
            Some(d) if p.has_location(item) => d.to_path_buf(),
            _ => p.folder().map_or_else(documents, Path::to_path_buf),
        };
        let _ = std::fs::create_dir_all(&dir);
        let name = full.file_name().map(|n| n.to_string_lossy().into_owned());
        let rx = cx.prompt_for_new_path(&dir, name.as_deref());
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                if let Some(ix) = this.ytyp_ix(id) {
                    this.write_ytyp(ix, path, true, cx);
                }
            });
        })
        .detach();
    }

    /// Saves every ytyp with changes.
    fn save_ytyps(&mut self, cx: &mut Context<Self>) {
        let dirty: Vec<usize> =
            self.ytyps.iter().filter(|(_, d)| d.has_changes()).map(|(i, _)| *i).collect();
        for ix in dirty {
            self.save_ytyp(ix, cx);
        }
    }

    /// Saves the project and every ytyp with changes, asking where the project goes first if
    /// it has no file yet.
    pub fn save_all(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.project.as_ref() else {
            self.say("No project is open", cx);
            return;
        };
        if p.path.is_none() {
            self.save_project_as_then(true, cx);
            return;
        }
        self.save_project(cx);
        self.save_ytyps(cx);
    }

    /// Writes a ytyp to `path` in the background; `moved` makes `path` the item's file.
    fn write_ytyp(&mut self, ix: usize, path: PathBuf, moved: bool, cx: &mut Context<Self>) {
        let Some(doc) = self.ytyps.get_mut(&ix) else {
            let why = self.ytyp_errors.get(&ix).cloned();
            self.say(
                why.map_or("The ytyp is not read yet".into(), |e| format!("Not saved: {e}")),
                cx,
            );
            return;
        };
        if doc.saving {
            return;
        }
        doc.saving = true;
        let snap = doc.snapshot();
        let cached = self.schema.clone();
        let assets = self.assets.clone();
        self.say("Saving…", cx);
        let done = snap.clone();
        cx.spawn(async move |this, cx| {
            let target = path.clone();
            let (written, fresh) = cx
                .background_executor()
                .spawn(async move {
                    let mut fresh = None;
                    let mut schema = cached.as_deref().cloned().unwrap_or_default();
                    if !ytyp::covered(&snap, &schema)
                        && let Some(a) = assets
                    {
                        let mut p = athanor_world::Project::default();
                        if let Some(s) = p.schema(&a, &REQUIRED_TYPES) {
                            schema = s.clone();
                            fresh = Some(Arc::new(schema.clone()));
                        }
                    }
                    (ytyp::write(&snap, &schema, &target), fresh)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if fresh.is_some() {
                    this.schema = fresh;
                }
                let Some(ix) = this.ytyp_ix(done.doc) else { return };
                if let Some(doc) = this.ytyps.get_mut(&ix) {
                    doc.saving = false;
                }
                match written {
                    Ok(bytes) => {
                        if let Some(doc) = this.ytyps.get_mut(&ix) {
                            doc.saved(&done, Arc::new(bytes));
                        }
                        if moved && let Some(p) = this.project.as_mut() {
                            p.set_item_path(ix, &path);
                            this.res_for = None;
                        }
                        this.sync_dirty(ix);
                        this.say(format!("Saved {}", path.display()), cx);
                    }
                    Err(e) => this.say(format!("Could not save {}: {e}", path.display()), cx),
                }
                this.changed(cx);
            });
        })
        .detach();
    }
}

/// Every project file kind under `dir`, sixteen folders deep at most (FiveM resources nest
/// `[category]\resource\stream\...`), sorted by path so a folder adds in a stable order.
/// `dirs` gets each folder seen and the FiveM manifest it holds, so the files are placed in
/// their resources without reading the folders again.
fn walk(
    dir: &Path,
    out: &mut Vec<PathBuf>,
    dirs: &mut Vec<(PathBuf, Option<&'static str>)>,
    depth: u32,
) {
    let start = out.len();
    walk_into(dir, out, dirs, depth);
    out[start..].sort_unstable();
}

fn walk_into(
    dir: &Path,
    out: &mut Vec<PathBuf>,
    dirs: &mut Vec<(PathBuf, Option<&'static str>)>,
    depth: u32,
) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut manifest = None;
    for e in rd.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() && depth < 16 => walk_into(&p, out, dirs, depth + 1),
            Ok(t) if t.is_file() && FileKind::of(&p).is_some() => out.push(p),
            Ok(t) if t.is_file() => {
                // fxmanifest.lua wins over __resource.lua, as FiveM reads it first.
                if let Some(m) = e.file_name().to_str().and_then(resource::manifest_name)
                    && manifest != Some(resource::MANIFESTS[0])
                {
                    manifest = Some(m);
                }
            }
            _ => {}
        }
    }
    dirs.push((dir.to_path_buf(), manifest));
}

/// Files to add, and how many were left out as escrowed.
struct Found {
    files: Vec<PathBuf>,
    escrowed: usize,
    /// Folders a walk saw, with their FiveM manifests.
    dirs: Vec<(PathBuf, Option<&'static str>)>,
}

/// Leaves out files FiveM's asset escrow encrypted, which nothing else can read or edit:
/// their first bytes say so. The headers are read in parallel, so a folder of thousands of
/// files is checked in a moment.
fn readable(paths: Vec<PathBuf>) -> Found {
    use rayon::prelude::*;
    use std::io::Read;
    let keep: Vec<bool> = paths
        .par_iter()
        .map(|p| {
            let mut head = [0u8; 4];
            match std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut head)) {
                Ok(()) => !athanor_game::is_escrowed(&head),
                // Too short or unreadable: let the project show it and say why later.
                Err(_) => true,
            }
        })
        .collect();
    let escrowed = keep.iter().filter(|k| !**k).count();
    let files = paths.into_iter().zip(keep).filter(|(_, k)| *k).map(|(p, _)| p).collect();
    Found { files, escrowed, dirs: Vec::new() }
}

/// Makes the shared project state.
pub fn create(state: Entity<AppState>, cx: &mut gpui::App) -> Entity<ProjectState> {
    cx.new(|cx| {
        let mut p = ProjectState::new(state);
        p.restore(cx);
        p
    })
}
