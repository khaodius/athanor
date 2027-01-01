//! The explorer view: the folder tree on the left, the file list on the right and the preview
//! under it, over the index of the whole game. Both lists draw only the rows on screen.

mod editing;
mod places;
mod xml;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use athanor_cli::game::{KeyOptions, load_keys, resolve_game_dir};
use athanor_settings::{ExplorerView as ViewKind, ExtractForm, Settings, SizeUnits, SortColumn};
use athanor_theme::{Theme, theme};
use gpui::{
    AnyElement, App, AppContext, ClickEvent, ClipboardItem, Context, Entity, ExternalPaths,
    FocusHandle, Focusable, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    PathPromptOptions, Pixels, Point, Render, ScrollStrategy, SharedString, Subscription, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use crate::actions::*;
use crate::explorer::extract;
use crate::explorer::index::{DISK, Index, Kind, Progress};
use crate::explorer::preview::{Mode, Preview, type_label};
use crate::explorer::viewers;
use crate::explorer::viewers::gxt2_view::SaveFile;
use crate::state::{AppState, StateEvent};
use crate::ui::icons::{Icon, icon};
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::widgets::{
    ButtonStyle, MenuItem, Tooltip, button, context_menu, empty_state, field, human_size,
    icon_button, thousands,
};
use editing::{Editing, NameAsk};

enum Status {
    /// Nothing built yet.
    Idle,
    Building {
        progress: Arc<Progress>,
        started: Instant,
    },
    Ready,
    Failed(String),
}

struct Extracting {
    progress: Arc<extract::Progress>,
    target: PathBuf,
    started: Instant,
}

/// What the last extract did, shown until the next one.
struct Extracted {
    target: PathBuf,
    files: u64,
    bytes: u64,
    errors: Vec<String>,
    ms: u128,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Splitter {
    Tree,
    Preview,
}

pub struct ExplorerView {
    state: Entity<AppState>,
    index: Option<Arc<Index>>,
    status: Status,
    build_task: Option<Task<()>>,
    tick_task: Option<Task<()>>,
    /// A path to show once the index is ready: from the command line or the last session.
    pending_path: Option<String>,

    current: u32,
    history: Vec<u32>,
    history_pos: usize,

    /// Bit per node: whether a tree folder is open.
    expanded: Vec<u64>,
    tree_rows: Vec<(u32, u16)>,
    tree_scroll: UniformListScrollHandle,

    rows: Vec<u32>,
    /// Search results are on screen instead of the folder.
    searching: bool,
    search_scope: bool,
    search: Entity<TextInput>,
    search_task: Option<Task<()>>,
    search_ms: Option<u128>,
    /// Bit per row.
    selected: Vec<u64>,
    selected_count: usize,
    anchor: Option<usize>,
    cursor: Option<usize>,
    list_scroll: UniformListScrollHandle,
    list_focus: FocusHandle,

    preview: Entity<Preview>,
    menu: Option<(Point<Pixels>, Option<usize>)>,
    extracting: Option<Extracting>,
    extracted: Option<Extracted>,
    extract_task: Option<Task<()>>,
    drag: Option<(Splitter, f32, f32)>,

    /// Edits are allowed: CodeWalker's edit mode.
    edit_mode: bool,
    /// The person agreed to edit files in the game folder, for this session.
    game_edits_ok: bool,
    editing: Option<Editing>,
    /// The last edit's result: whether it worked, and what it did or why it failed.
    edit_note: Option<(bool, String)>,
    edit_task: Option<Task<()>>,
    edit_menu: bool,
    name_ask: Option<NameAsk>,
    name_input: Entity<TextInput>,
    name_error: Option<String>,
    name_sub: Option<Subscription>,
    /// Where the cursor was before a delete, to select what took its place.
    delete_cursor: Option<usize>,
    /// A file a viewer asked to save, run on the next frame (it needs the window).
    pending_save: Option<SaveFile>,
    /// Which entries a mods folder replaces or adds.
    marks: places::ModMarks,
    _subs: Vec<Subscription>,
}

#[inline]
fn bit(v: &[u64], i: usize) -> bool {
    v.get(i >> 6).is_some_and(|w| w >> (i & 63) & 1 == 1)
}

#[inline]
fn set_bit(v: &mut [u64], i: usize, on: bool) {
    if let Some(w) = v.get_mut(i >> 6) {
        if on {
            *w |= 1 << (i & 63);
        } else {
            *w &= !(1 << (i & 63));
        }
    }
}

/// A size as the settings ask for it.
fn size_text(n: u64, units: SizeUnits) -> String {
    match units {
        SizeUnits::Auto => human_size(n),
        SizeUnits::Bytes => thousands(n),
        SizeUnits::Kib => format!("{} KiB", thousands(n.div_ceil(1024))),
    }
}

fn node_icon(ix: &Index, id: u32) -> Icon {
    match ix.node(id).kind {
        Kind::DiskFolder | Kind::Folder => Icon::Folder,
        Kind::Archive | Kind::Broken => Icon::Archive,
        Kind::Resource => match ix.ext(id) {
            b"ymap" | b"ynd" | b"ynv" => Icon::Map,
            b"ydr" | b"ydd" | b"yft" => Icon::Cube,
            b"ytd" => Icon::Grid,
            _ => Icon::Hex,
        },
        Kind::Binary | Kind::DiskFile => match ix.ext(id) {
            b"xml" | b"meta" | b"txt" | b"ini" | b"dat" | b"ide" | b"ipl" | b"log" => {
                Icon::FileText
            }
            _ => Icon::File,
        },
    }
}

/// Sorts `rows` by the explorer's settings. Names compare by their lowercased bytes.
fn sort_rows(ix: &Index, rows: &mut [u32], s: &Settings) {
    let e = &s.explorer;
    let folders_first = e.folders_first;
    let desc = e.sort_descending;
    let key = |id: u32| -> (bool, u64) {
        let n = ix.node(id);
        let folder = n.kind.is_container();
        let v = match e.sort {
            SortColumn::Size => n.size,
            SortColumn::Stored => ix.stored_size(id),
            _ => 0,
        };
        (!folder, v)
    };
    let sort = e.sort;
    rows.sort_unstable_by(|&a, &b| {
        let (fa, va) = key(a);
        let (fb, vb) = key(b);
        if folders_first && fa != fb {
            return fa.cmp(&fb);
        }
        let o = match sort {
            SortColumn::Name => ix.lower_name(a).cmp(ix.lower_name(b)),
            SortColumn::Kind => type_label(ix, a)
                .cmp(type_label(ix, b))
                .then_with(|| ix.lower_name(a).cmp(ix.lower_name(b))),
            SortColumn::Size | SortColumn::Stored => {
                va.cmp(&vb).then_with(|| ix.lower_name(a).cmp(ix.lower_name(b)))
            }
        };
        if desc { o.reverse() } else { o }
    });
}

impl ExplorerView {
    pub fn new(state: Entity<AppState>, path: Option<String>, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| TextInput::new("Search every archive  (*.ymap, levels\\gta5 hei_)", cx));
        let preview = cx.new(Preview::new);
        let mut subs = vec![cx.subscribe(&search, |this, input, e, cx| match e {
            InputEvent::Changed => this.schedule_search(cx),
            InputEvent::Submit => this.run_search_now(cx),
            InputEvent::Cancel => {
                input.update(cx, |i, cx| i.clear(cx));
                this.end_search(cx);
            }
        })];
        subs.push(cx.subscribe(&state, |this, _, e, cx| match e {
            StateEvent::Reload => this.reload(cx),
            StateEvent::Settings => {
                this.resort(cx);
                this.rebuild_tree(cx);
                cx.notify();
            }
            StateEvent::ShowModel => {}
        }));
        subs.push(cx.subscribe(&preview, |this, _, e: &SaveFile, cx| {
            this.pending_save = Some(e.clone());
            cx.notify();
        }));
        let start = state.read(cx).settings.explorer.index_at_start;
        let edit_mode = state.read(cx).settings.explorer.edit_mode_at_start;
        let name_input = cx.new(|cx| TextInput::new("Name", cx));
        let pending = path.or_else(|| state.read(cx).settings.explorer.last_path.clone());
        let mut this = Self {
            state,
            index: None,
            status: Status::Idle,
            build_task: None,
            tick_task: None,
            pending_path: pending,
            current: 0,
            history: Vec::new(),
            history_pos: 0,
            expanded: Vec::new(),
            tree_rows: Vec::new(),
            tree_scroll: UniformListScrollHandle::new(),
            rows: Vec::new(),
            searching: false,
            search_scope: false,
            search,
            search_task: None,
            search_ms: None,
            selected: Vec::new(),
            selected_count: 0,
            anchor: None,
            cursor: None,
            list_scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle(),
            preview,
            menu: None,
            extracting: None,
            extracted: None,
            extract_task: None,
            drag: None,
            edit_mode,
            game_edits_ok: false,
            editing: None,
            edit_note: None,
            edit_task: None,
            edit_menu: false,
            name_ask: None,
            name_input,
            name_error: None,
            name_sub: None,
            delete_cursor: None,
            pending_save: None,
            marks: Default::default(),
            _subs: subs,
        };
        if start {
            this.reload(cx);
        }
        this
    }

    /// Starts indexing if nothing has been built, as when the view is first shown.
    pub fn ensure_started(&mut self, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Idle) {
            self.reload(cx);
        }
    }

    /// One line for the status bar.
    pub fn status_line(&self) -> String {
        if let Some(e) = &self.editing {
            return format!("{}… {:.1} s", e.what, e.started.elapsed().as_secs_f32());
        }
        if let Some(x) = &self.extracting {
            let p = &x.progress;
            return format!(
                "Extracting {} of {} files, {}",
                thousands(p.done.load(Ordering::Relaxed)),
                thousands(p.total.load(Ordering::Relaxed)),
                human_size(p.bytes.load(Ordering::Relaxed))
            );
        }
        match &self.status {
            Status::Idle => "The game is not indexed yet".into(),
            Status::Building { progress, started } => format!(
                "Indexing: {} of {} archives, {} entries, {:.1} s",
                thousands(progress.archives_done.load(Ordering::Relaxed) as u64),
                thousands(progress.archives_total.load(Ordering::Relaxed) as u64),
                thousands(progress.entries.load(Ordering::Relaxed) as u64),
                started.elapsed().as_secs_f32()
            ),
            Status::Failed(e) => e.clone(),
            Status::Ready => {
                let Some(ix) = &self.index else { return String::new() };
                let what = if self.searching {
                    format!(
                        "{} found{}",
                        thousands(self.rows.len() as u64),
                        self.search_ms.map_or(String::new(), |ms| format!(" in {ms} ms"))
                    )
                } else {
                    format!("{} items", thousands(self.rows.len() as u64))
                };
                let sel = if self.selected_count > 0 {
                    format!(" · {} selected", thousands(self.selected_count as u64))
                } else {
                    String::new()
                };
                format!(
                    "{what}{sel} · {} entries in {} archives",
                    thousands(ix.len() as u64),
                    thousands(ix.archive_count() as u64)
                )
            }
        }
    }

    /// Loads keys and indexes the game again, off the main thread.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        // An edit drops the index and builds it again itself.
        if self.editing.is_some() {
            return;
        }
        if let Some(Status::Building { progress, .. }) = Some(&self.status) {
            progress.cancel.store(true, Ordering::Relaxed);
        }
        if self.pending_path.is_none()
            && let Some(ix) = &self.index
            && self.current != 0
        {
            self.pending_path = Some(ix.path(self.current));
        }
        let settings = self.state.read(cx).settings.clone();
        let progress = Arc::new(Progress::default());
        self.status = Status::Building { progress: progress.clone(), started: Instant::now() };
        let work = progress.clone();
        let job = cx.background_executor().spawn(async move {
            let game = resolve_game_dir(settings.game.folder.as_deref())
                .map_err(|e| format!("{e:#}. Set the game folder in Settings, Game."))?;
            let opts = KeyOptions {
                exe: settings.game.exe.clone(),
                magic: settings.game.magic.clone(),
                no_cache: settings.game.no_key_cache,
                rescan: false,
            };
            let (keys, line) = match load_keys(Some(&game), &opts) {
                Ok((k, how)) => (Some(Arc::new(k)), how),
                Err(e) => (None, format!("No keys: {e:#}. Encrypted archives will not open.")),
            };
            let ix = Index::build(&game, keys, settings.game.mods, &work);
            Ok((ix, line))
        });
        self.build_task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| this.finish_build(r, cx));
        }));
        self.start_ticking(cx);
        cx.notify();
    }

    /// Lets go of every archive, so files can be replaced; [`Self::reload`] builds it again.
    pub fn release_index(&mut self, cx: &mut Context<Self>) {
        if let Some(ix) = &self.index
            && self.current != 0
            && self.pending_path.is_none()
        {
            self.pending_path = Some(ix.path(self.current));
        }
        self.index = None;
        self.marks = Default::default();
        self.rows.clear();
        self.tree_rows.clear();
        self.selected.clear();
        self.selected_count = 0;
        self.status = Status::Idle;
        self.preview.update(cx, |p, cx| p.clear(cx));
        cx.notify();
    }

    /// The game folder: the index's, or the one the settings find.
    fn game_root(&self, cx: &App) -> Option<PathBuf> {
        if let Some(ix) = &self.index {
            return Some(ix.root_path.clone());
        }
        resolve_game_dir(self.settings(cx).game.folder.as_deref()).ok()
    }

    /// Opens the Mods window: packages and ASI plugins.
    pub fn open_mods(&mut self, cx: &mut Context<Self>) {
        let Some(game) = self.game_root(cx) else {
            self.edit_note = Some((false, "Set the game folder in Settings, Game, first.".into()));
            cx.notify();
            return;
        };
        let keys = self.index.as_ref().and_then(|ix| ix.keys.clone());
        let me = cx.entity().downgrade();
        crate::explorer::mods_window::open(game, keys, Some(me), cx);
    }

    /// Writes bytes a viewer edited over their entry, through edit mode: the file goes into its
    /// folder as an import, replacing the old one.
    fn save_file(&mut self, s: SaveFile, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.index.clone() else { return };
        if !self.edit_mode {
            self.edit_note = Some((
                false,
                format!("Turn on edit mode to save {}; the edits are kept until then.", s.what),
            ));
            cx.notify();
            return;
        }
        let name = ix.name(s.node).into_owned();
        let dir = std::env::temp_dir().join(format!("athanor-save-{}", std::process::id()));
        let file = dir.join(&name);
        if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, &*s.bytes))
        {
            self.edit_note = Some((false, format!("{}: {e}", file.display())));
            cx.notify();
            return;
        }
        self.navigate(s.node, true, cx);
        self.run_op(crate::explorer::edit::Op::Import(vec![file]), window, cx);
    }

    /// Repaints a few times a second while something runs, for its progress.
    fn start_ticking(&mut self, cx: &mut Context<Self>) {
        self.tick_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                let go = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        matches!(this.status, Status::Building { .. })
                            || this.extracting.is_some()
                            || this.editing.is_some()
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        }));
    }

    fn finish_build(&mut self, r: Result<(Index, String), String>, cx: &mut Context<Self>) {
        match r {
            Ok((ix, keys_line)) => {
                let summary = format!(
                    "{} entries in {} archives in {} ms{}",
                    thousands(ix.len() as u64),
                    thousands(ix.archive_count() as u64),
                    ix.build_ms,
                    if ix.errors.is_empty() {
                        String::new()
                    } else {
                        format!(", {} would not open", ix.errors.len())
                    }
                );
                self.state.update(cx, |s, cx| {
                    s.keys_status = Some(keys_line);
                    s.index_status = Some(summary);
                    cx.notify();
                });
                let n = ix.len();
                self.marks = places::ModMarks::build(&ix);
                self.index = Some(Arc::new(ix));
                self.expanded = vec![0; n.div_ceil(64)];
                set_bit(&mut self.expanded, 0, true);
                self.status = Status::Ready;
                self.history.clear();
                self.history_pos = 0;
                self.preview.update(cx, |p, cx| p.clear(cx));
                let target = self
                    .pending_path
                    .take()
                    .and_then(|p| self.index.as_ref().and_then(|ix| ix.lookup(&p)))
                    .unwrap_or(0);
                self.navigate(target, true, cx);
                if self.searching {
                    self.run_search_now(cx);
                }
            }
            Err(e) => {
                self.state.update(cx, |s, cx| {
                    s.index_status = Some(e.clone());
                    cx.notify();
                });
                self.status = Status::Failed(e);
            }
        }
        cx.notify();
    }

    fn settings<'a>(&self, cx: &'a App) -> &'a Settings {
        &self.state.read(cx).settings
    }

    /// Shows the folder `id`. A file shows its folder with the file selected.
    pub fn navigate(&mut self, id: u32, record: bool, cx: &mut Context<Self>) {
        let Some(ix) = self.index.clone() else { return };
        let n = *ix.node(id);
        let (folder, select) = if n.kind.is_container() {
            (id, None)
        } else {
            (n.parent.min(ix.len() as u32 - 1), Some(id))
        };
        if record
            && (self.history.get(self.history_pos.wrapping_sub(1)) != Some(&folder)
                || self.history.is_empty())
        {
            self.history.truncate(self.history_pos);
            self.history.push(folder);
            self.history_pos = self.history.len();
        }
        self.current = folder;
        if self.searching {
            self.searching = false;
            self.search_ms = None;
            self.search.update(cx, |i, cx| i.clear(cx));
        }
        for a in ix.ancestry(folder) {
            set_bit(&mut self.expanded, a as usize, true);
        }
        self.rebuild_tree(cx);
        if let Some(pos) = self.tree_rows.iter().position(|r| r.0 == folder) {
            self.tree_scroll.scroll_to_item(pos, ScrollStrategy::Center);
        }
        self.load_rows(ix.children(folder).to_vec(), cx);
        if let Some(sel) = select
            && let Some(i) = self.rows.iter().position(|&r| r == sel)
        {
            self.select_only(i, cx);
        }
        let path = ix.path(folder);
        self.remember(path.clone(), cx);
        self.state
            .update(cx, |s, cx| s.update_quietly(cx, |st| st.explorer.last_path = Some(path)));
        cx.notify();
    }

    fn load_rows(&mut self, mut rows: Vec<u32>, cx: &mut Context<Self>) {
        if let Some(ix) = &self.index
            && !self.searching
        {
            sort_rows(ix, &mut rows, self.settings(cx));
        }
        self.rows = rows;
        self.selected = vec![0; self.rows.len().div_ceil(64)];
        self.selected_count = 0;
        self.anchor = None;
        self.cursor = None;
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn resort(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = self.index.clone() else { return };
        if self.searching {
            return;
        }
        let picked: Vec<u32> = self.selected_nodes();
        let cursor = self.cursor.and_then(|c| self.rows.get(c).copied());
        let mut rows = std::mem::take(&mut self.rows);
        sort_rows(&ix, &mut rows, self.settings(cx));
        self.rows = rows;
        self.selected = vec![0; self.rows.len().div_ceil(64)];
        self.selected_count = 0;
        for (i, r) in self.rows.iter().enumerate() {
            if picked.contains(r) {
                set_bit(&mut self.selected, i, true);
                self.selected_count += 1;
            }
        }
        self.cursor = cursor.and_then(|c| self.rows.iter().position(|&r| r == c));
    }

    fn rebuild_tree(&mut self, cx: &App) {
        let nested = self.settings(cx).explorer.nested_as_folders;
        let Some(ix) = &self.index else {
            self.tree_rows.clear();
            return;
        };
        let mut rows = Vec::with_capacity(self.tree_rows.len().max(64));
        let mut stack: Vec<(u32, u16)> = vec![(0, 0)];
        while let Some((id, depth)) = stack.pop() {
            rows.push((id, depth));
            if !bit(&self.expanded, id as usize) {
                continue;
            }
            let kids = ix.children(id);
            for &c in kids.iter().rev() {
                let n = ix.node(c);
                if !n.kind.is_container() {
                    continue;
                }
                if !nested && n.kind == Kind::Archive && n.archive != DISK {
                    continue;
                }
                stack.push((c, depth + 1));
            }
        }
        self.tree_rows = rows;
    }

    fn toggle(&mut self, id: u32, cx: &mut Context<Self>) {
        let on = !bit(&self.expanded, id as usize);
        set_bit(&mut self.expanded, id as usize, on);
        self.rebuild_tree(cx);
        cx.notify();
    }

    fn go_up(&mut self, cx: &mut Context<Self>) {
        if self.searching {
            self.end_search(cx);
            return;
        }
        let Some(ix) = &self.index else { return };
        let p = ix.node(self.current).parent;
        if p != u32::MAX {
            let from = self.current;
            self.navigate(p, true, cx);
            if let Some(i) = self.rows.iter().position(|&r| r == from) {
                self.select_only(i, cx);
            }
        }
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        if self.history_pos > 1 {
            self.history_pos -= 1;
            let id = self.history[self.history_pos - 1];
            self.navigate(id, false, cx);
        }
    }

    fn go_forward(&mut self, cx: &mut Context<Self>) {
        if self.history_pos < self.history.len() {
            self.history_pos += 1;
            let id = self.history[self.history_pos - 1];
            self.navigate(id, false, cx);
        }
    }

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        self.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(140)).await;
            let _ = this.update(cx, |this, cx| this.run_search_now(cx));
        }));
    }

    fn run_search_now(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).text().trim().to_owned();
        if text.is_empty() {
            self.end_search(cx);
            return;
        }
        let Some(ix) = self.index.clone() else { return };
        let e = &self.settings(cx).explorer;
        let (case, full) = (e.search_case_sensitive, e.search_full_path);
        let scope = self.search_scope.then_some(self.current);
        let job = cx.background_executor().spawn(async move {
            let t = Instant::now();
            let hits = ix.search(&text, case, full, scope);
            (hits, t.elapsed().as_millis())
        });
        self.search_task = Some(cx.spawn(async move |this, cx| {
            let (hits, ms) = job.await;
            let _ = this.update(cx, |this, cx| {
                this.searching = true;
                this.search_ms = Some(ms);
                this.load_rows(hits, cx);
                cx.notify();
            });
        }));
    }

    fn end_search(&mut self, cx: &mut Context<Self>) {
        self.search_task = None;
        if self.searching {
            self.searching = false;
            self.search_ms = None;
            let cur = self.current;
            self.navigate(cur, false, cx);
        }
    }

    fn selected_nodes(&self) -> Vec<u32> {
        let mut v = Vec::with_capacity(self.selected_count);
        for (w, &word) in self.selected.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let b = m.trailing_zeros() as usize;
                if let Some(&r) = self.rows.get(w * 64 + b) {
                    v.push(r);
                }
                m &= m - 1;
            }
        }
        v
    }

    fn clear_selection(&mut self) {
        self.selected.fill(0);
        self.selected_count = 0;
    }

    fn select_only(&mut self, i: usize, cx: &mut Context<Self>) {
        self.clear_selection();
        set_bit(&mut self.selected, i, true);
        self.selected_count = 1;
        self.anchor = Some(i);
        self.cursor = Some(i);
        self.list_scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        self.show_preview_of(i, cx);
    }

    fn select_range(&mut self, to: usize, cx: &mut Context<Self>) {
        let from = self.anchor.unwrap_or(to);
        self.clear_selection();
        let (a, b) = if from <= to { (from, to) } else { (to, from) };
        for i in a..=b {
            set_bit(&mut self.selected, i, true);
        }
        self.selected_count = b - a + 1;
        self.cursor = Some(to);
        self.list_scroll.scroll_to_item(to, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn show_preview_of(&mut self, i: usize, cx: &mut Context<Self>) {
        let (Some(ix), Some(&id)) = (self.index.clone(), self.rows.get(i)) else { return };
        if self.settings(cx).explorer.preview_height > 0.0 {
            self.preview.update(cx, |p, cx| p.show(ix, id, cx));
        }
        cx.notify();
    }

    fn click_row(&mut self, i: usize, e: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.list_focus, cx);
        self.menu = None;
        let m = e.modifiers();
        let clicks = match e {
            ClickEvent::Mouse(m) => m.up.click_count,
            _ => 1,
        };
        if clicks >= 2 {
            self.open_row(i, cx);
            return;
        }
        if m.shift {
            self.select_range(i, cx);
        } else if m.control {
            let on = !bit(&self.selected, i);
            set_bit(&mut self.selected, i, on);
            if on {
                self.selected_count += 1;
            } else {
                self.selected_count -= 1;
            }
            self.anchor = Some(i);
            self.cursor = Some(i);
            cx.notify();
        } else {
            self.select_only(i, cx);
        }
    }

    fn open_row(&mut self, i: usize, cx: &mut Context<Self>) {
        let (Some(ix), Some(&id)) = (self.index.clone(), self.rows.get(i)) else { return };
        if ix.node(id).kind.is_container() {
            self.navigate(id, true, cx);
        } else if viewers::window::opens(ix.ext(id)) {
            // Textures and models open in a viewer window, as CodeWalker's forms do.
            viewers::window::open_node(ix, id, cx);
        } else {
            if self.settings(cx).explorer.preview_height <= 0.0 {
                self.state.update(cx, |s, cx| {
                    s.update_quietly(cx, |st| st.explorer.preview_height = 300.0)
                });
            }
            self.preview.update(cx, |p, cx| p.show(ix, id, cx));
            if self.searching {
                self.navigate(id, true, cx);
            }
            cx.notify();
        }
    }

    fn move_cursor(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() as isize - 1;
        let to = match self.cursor {
            Some(c) => (c as isize + delta).clamp(0, last),
            None if delta < 0 => last,
            None => 0,
        } as usize;
        if extend {
            if self.anchor.is_none() {
                self.anchor = self.cursor.or(Some(to));
            }
            self.select_range(to, cx);
        } else {
            self.select_only(to, cx);
        }
    }

    fn copy_path(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = &self.index else { return };
        let mut picked = self.selected_nodes();
        if picked.is_empty() {
            picked.push(self.current);
        }
        let text: Vec<String> = picked.iter().map(|&id| ix.full_path(id)).collect();
        cx.write_to_clipboard(ClipboardItem::new_string(text.join("\r\n")));
    }

    /// Extracts the selection, or the folder on screen when nothing is selected, to the folder
    /// the settings name or one the person picks.
    fn extract(&mut self, form: Option<ExtractForm>, cx: &mut Context<Self>) {
        if self.extracting.is_some() || self.editing.is_some() || self.index.is_none() {
            return;
        }
        let mut picked = self.selected_nodes();
        if picked.is_empty() {
            picked.push(self.current);
        }
        let e = self.settings(cx).explorer.clone();
        let opts = extract::Options {
            standalone: form.unwrap_or(e.extract_form) == ExtractForm::Standalone,
            expand_archives: e.nested_as_folders,
            keep_paths: e.extract_keep_paths,
        };
        match e.extract_folder.clone() {
            Some(dir) => self.start_extract(picked, dir, opts, cx),
            None => {
                let rx = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some("Extract here".into()),
                });
                cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(mut dirs))) = rx.await else { return };
                    let Some(dir) = dirs.pop() else { return };
                    let _ = this.update(cx, |this, cx| this.start_extract(picked, dir, opts, cx));
                })
                .detach();
            }
        }
    }

    fn start_extract(
        &mut self,
        picked: Vec<u32>,
        target: PathBuf,
        opts: extract::Options,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.index.clone() else { return };
        let progress = Arc::new(extract::Progress::default());
        self.extracting = Some(Extracting {
            progress: progress.clone(),
            target: target.clone(),
            started: Instant::now(),
        });
        self.extracted = None;
        let dir = target.clone();
        let work = progress.clone();
        let job = cx
            .background_executor()
            .spawn(async move { extract::run(&ix, &picked, &dir, opts, &work) });
        self.extract_task = Some(cx.spawn(async move |this, cx| {
            let errors = job.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(x) = this.extracting.take() {
                    this.extracted = Some(Extracted {
                        target: x.target,
                        files: x.progress.done.load(Ordering::Relaxed)
                            - x.progress.failed.load(Ordering::Relaxed),
                        bytes: x.progress.bytes.load(Ordering::Relaxed),
                        errors,
                        ms: x.started.elapsed().as_millis(),
                    });
                }
                cx.notify();
            });
        }));
        if self.tick_task.is_none() || !matches!(self.status, Status::Building { .. }) {
            self.start_ticking(cx);
        }
        cx.notify();
    }

    fn open_menu(&mut self, at: Point<Pixels>, row: Option<usize>, cx: &mut Context<Self>) {
        if let Some(i) = row
            && !bit(&self.selected, i)
        {
            self.select_only(i, cx);
        }
        self.menu = Some((at, row));
        cx.notify();
    }

    fn menu_items(&self, row: Option<usize>, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let w = cx.entity().downgrade();
        let act = |f: fn(&mut Self, &mut Context<Self>)| {
            let w = w.clone();
            move |_: &mut Window, cx: &mut App| {
                w.update(cx, f).ok();
            }
        };
        let any = self.selected_count > 0;
        let mut items = Vec::new();
        if let Some(i) = row {
            let is_container = self
                .index
                .as_ref()
                .zip(self.rows.get(i))
                .is_some_and(|(ix, &id)| ix.node(id).kind.is_container());
            let w2 = w.clone();
            let viewer = self
                .index
                .as_ref()
                .zip(self.rows.get(i))
                .filter(|(ix, id)| viewers::window::opens(ix.ext(**id)))
                .map(|(ix, &id)| (ix.clone(), id));
            if let Some((ix, id)) = viewer {
                items.push(MenuItem::new("Open in viewer", move |_, cx| {
                    viewers::window::open_node(ix.clone(), id, cx);
                }));
                let w2 = w2.clone();
                items.push(MenuItem::new("Preview", move |_, cx| {
                    w2.update(cx, |this, cx| this.show_preview_of(i, cx)).ok();
                }));
            } else {
                items.push(MenuItem::new(
                    if is_container { "Open" } else { "Preview" },
                    move |_, cx| {
                        w2.update(cx, |this, cx| this.open_row(i, cx)).ok();
                    },
                ));
            }
            if self.searching {
                let w3 = w.clone();
                items.push(MenuItem::new("Show in its folder", move |_, cx| {
                    w3.update(cx, |this, cx| {
                        if let Some(&id) = this.rows.get(i) {
                            this.navigate(id, true, cx);
                        }
                    })
                    .ok();
                }));
            }
            if let Some(&id) = self.rows.get(i) {
                if let Some(other) = self.counterpart(id) {
                    let w4 = w.clone();
                    let label =
                        if self.in_mods(id) { "Show the original" } else { "Show the mods copy" };
                    items.push(MenuItem::new(label, move |_, cx| {
                        w4.update(cx, |this, cx| this.navigate(other, true, cx)).ok();
                    }));
                }
                if is_container {
                    let fav =
                        self.index.as_ref().is_some_and(|ix| self.is_favorite(&ix.path(id), cx));
                    let w5 = w.clone();
                    items.push(MenuItem::new(
                        if fav { "Remove from favorites" } else { "Add to favorites" },
                        move |_, cx| {
                            w5.update(cx, |this, cx| this.toggle_favorite(id, cx)).ok();
                        },
                    ));
                }
            }
            items.push(MenuItem::separator());
        }
        if self.edit_mode {
            items.extend(self.edit_items(true, cx));
            items.push(MenuItem::separator());
        }
        items.push(
            MenuItem::new(
                if any { "Extract the selection…" } else { "Extract this folder…" },
                act(|this, cx| this.extract(None, cx)),
            )
            .detail("Ctrl+E"),
        );
        items.push(MenuItem::new(
            "Extract standalone",
            act(|this, cx| this.extract(Some(ExtractForm::Standalone), cx)),
        ));
        items.push(MenuItem::new(
            "Extract decoded",
            act(|this, cx| this.extract(Some(ExtractForm::Decoded), cx)),
        ));
        items.push(MenuItem {
            enabled: any,
            ..MenuItem::new("Export XML…", act(|this, cx| this.export_xml(cx)))
        });
        items.push(MenuItem::separator());
        items.push(
            MenuItem::new("Copy path", act(|this, cx| this.copy_path(cx))).detail("Ctrl+Shift+C"),
        );
        items.push(MenuItem::new(
            "Copy name",
            act(|this, cx| {
                let Some(ix) = &this.index else { return };
                let names: Vec<String> =
                    this.selected_nodes().iter().map(|&id| ix.name(id).into_owned()).collect();
                cx.write_to_clipboard(ClipboardItem::new_string(names.join("\r\n")));
            }),
        ));
        items.push(MenuItem::separator());
        items.push(MenuItem::new("Show as hex", act(|this, cx| this.show_mode(Mode::Hex, cx))));
        items.push(MenuItem::new("Show as text", act(|this, cx| this.show_mode(Mode::Text, cx))));
        items.push(MenuItem::new("Details", act(|this, cx| this.show_mode(Mode::Details, cx))));
        items.push(MenuItem::separator());
        items.push(
            MenuItem::new("Select all", act(|this, cx| this.select_all(cx))).detail("Ctrl+A"),
        );
        items
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let n = self.rows.len();
        self.selected.fill(u64::MAX);
        if let Some(last) = self.selected.last_mut()
            && !n.is_multiple_of(64)
        {
            *last = (1u64 << (n % 64)) - 1;
        }
        self.selected_count = n;
        cx.notify();
    }

    fn show_mode(&mut self, m: Mode, cx: &mut Context<Self>) {
        if self.settings(cx).explorer.preview_height <= 0.0 {
            self.state
                .update(cx, |s, cx| s.update_quietly(cx, |st| st.explorer.preview_height = 300.0));
        }
        if let Some(c) = self.cursor {
            self.show_preview_of(c, cx);
        }
        self.preview.update(cx, |p, cx| p.set_mode(m, cx));
        cx.notify();
    }

    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        let h = self.settings(cx).explorer.preview_height;
        self.state.update(cx, |s, cx| {
            s.update_quietly(cx, |st| {
                st.explorer.preview_height = if h > 0.0 { 0.0 } else { 300.0 }
            })
        });
        if h <= 0.0
            && let Some(c) = self.cursor
        {
            self.show_preview_of(c, cx);
        }
        cx.notify();
    }

    fn set_sort(&mut self, col: SortColumn, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.update_settings(cx, |st| {
                if st.explorer.sort == col {
                    st.explorer.sort_descending = !st.explorer.sort_descending;
                } else {
                    st.explorer.sort = col;
                    st.explorer.sort_descending = false;
                }
            })
        });
    }

    fn tree_row(&self, i: usize, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(ix) = &self.index else { return div().into_any_element() };
        let (id, depth) = self.tree_rows[i];
        let open = bit(&self.expanded, id as usize);
        let has_kids = ix.has_subfolders(id);
        let on = id == self.current && !self.searching;
        let n = ix.node(id);
        let name: SharedString =
            if id == 0 { "Game folder".into() } else { ix.name(id).into_owned().into() };
        div()
            .id(("tree", i))
            .h(t.list_row)
            .mx(px(4.))
            .pl(px(4. + depth as f32 * 14.))
            .pr(px(8.))
            .flex()
            .items_center()
            .gap(px(4.))
            .rounded(t.radius_small)
            .text_size(t.ui_size)
            .text_color(if on { t.text } else { t.text_muted })
            .when(on, |el| el.bg(t.selected))
            .when(!on, |el| el.hover(|s| s.bg(t.hover).text_color(t.text)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                let clicks = match e {
                    ClickEvent::Mouse(m) => m.up.click_count,
                    _ => 1,
                };
                if clicks >= 2 {
                    this.toggle(id, cx);
                } else {
                    this.navigate(id, true, cx);
                }
            }))
            .child(
                div()
                    .id(("tree-arrow", i))
                    .size(px(14.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(has_kids, |el| {
                        el.child(
                            icon(if open { Icon::ChevronDown } else { Icon::ChevronRight })
                                .size(px(11.))
                                .text_color(t.text_faint),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle(id, cx);
                        }))
                    }),
            )
            .child(icon(node_icon(ix, id)).size(px(13.)).text_color(if on {
                t.accent
            } else {
                t.text_faint
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(name),
            )
            .when(t.tree_counts && n.count > 0, |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_size(t.small_size)
                        .text_color(t.text_faint)
                        .child(thousands(n.count as u64)),
                )
            })
            .into_any_element()
    }

    fn list_row(&self, i: usize, t: &Theme, details: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(ix) = &self.index else { return div().into_any_element() };
        let id = self.rows[i];
        let n = ix.node(id);
        let on = bit(&self.selected, i);
        let cursor = self.cursor == Some(i);
        let units = self.settings(cx).explorer.size_units;
        let cell = |w: Option<f32>, right: bool| {
            let el = div()
                .h_full()
                .px(px(8.))
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap();
            let el = match w {
                Some(w) => el.w(px(w)).flex_none(),
                None => el.flex_1().min_w_0(),
            };
            el.when(right, |el| el.justify_end())
                .when(t.grid_lines, |el| el.border_r_1().border_color(t.grid_line))
        };
        let name: SharedString = ix.name(id).into_owned().into();
        let mut row =
            div()
                .id(("row", i))
                .h(t.row_height)
                .w_full()
                .flex()
                .items_center()
                .text_color(t.text)
                .when(t.zebra && i % 2 == 1, |el| el.bg(t.surface_alt))
                .when(cursor && !on, |el| el.bg(t.selected_row))
                .when(on, |el| el.bg(t.selected))
                .when(!on, |el| el.hover(|s| s.bg(t.hover)))
                .when(t.grid_lines, |el| el.border_b_1().border_color(t.grid_line))
                .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                    this.click_row(i, e, window, cx)
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        this.open_menu(e.position, Some(i), cx)
                    }),
                )
                .child(
                    cell(None, false)
                        .gap(px(6.))
                        .child(icon(node_icon(ix, id)).size(px(13.)).text_color(match n.kind {
                            Kind::DiskFolder | Kind::Folder | Kind::Archive => t.accent,
                            Kind::Broken => t.danger,
                            _ => t.text_faint,
                        }))
                        .child(div().min_w_0().overflow_hidden().text_ellipsis().child(name))
                        .children(self.mod_tag(id, t, cx)),
                );
        if !details {
            return row.into_any_element();
        }
        if self.searching {
            let parent = ix.path(n.parent);
            row = row.child(
                cell(Some(280.), false)
                    .text_color(t.text_muted)
                    .child(div().min_w_0().overflow_hidden().text_ellipsis().child(parent)),
            );
        }
        let size = if n.kind.is_container() && n.kind != Kind::Archive {
            format!("{} items", thousands(n.count as u64))
        } else {
            size_text(n.size, units)
        };
        let stored = if n.kind.is_container() && n.kind != Kind::Archive {
            String::new()
        } else {
            size_text(ix.stored_size(id), units)
        };
        let mut flags = String::new();
        if ix.is_compressed(id) {
            flags.push('C');
        }
        if ix.is_encrypted(id) {
            flags.push('E');
        }
        row.child(cell(Some(150.), false).text_color(t.text_muted).child(type_label(ix, id)))
            .child(cell(Some(96.), true).text_color(t.text_muted).child(size))
            .child(cell(Some(96.), true).text_color(t.text_faint).child(stored))
            .child(cell(Some(44.), false).text_color(t.text_faint).child(flags))
            .into_any_element()
    }

    fn header(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let e = &self.settings(cx).explorer;
        let (sort, desc) = (e.sort, e.sort_descending);
        let col = |id: &'static str,
                   label: &'static str,
                   w: Option<f32>,
                   right: bool,
                   which: Option<SortColumn>,
                   cx: &mut Context<Self>| {
            let active = which == Some(sort) && !self.searching;
            let el = div()
                .id(id)
                .h_full()
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(4.))
                .overflow_hidden()
                .whitespace_nowrap()
                .when(right, |el| el.justify_end())
                .when(t.grid_lines, |el| el.border_r_1().border_color(t.grid_line))
                .text_color(if active { t.text } else { t.text_muted })
                .child(t.header_text(label))
                .when(active, |el| {
                    el.child(
                        icon(if desc { Icon::ChevronDown } else { Icon::ArrowUp })
                            .size(px(10.))
                            .text_color(t.text_faint),
                    )
                });
            let el = match w {
                Some(w) => el.w(px(w)).flex_none(),
                None => el.flex_1().min_w_0(),
            };
            match which {
                Some(c) => el
                    .cursor_pointer()
                    .hover(|s| s.text_color(t.text))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_sort(c, cx)))
                    .into_any_element(),
                None => el.into_any_element(),
            }
        };
        let mut h = div()
            .flex_none()
            .h(t.row_height)
            .flex()
            .bg(t.grid_header)
            .border_b_1()
            .border_color(t.border)
            .text_size(t.small_size)
            .font_weight(t.header_weight())
            .child(col("h-name", "Name", None, false, Some(SortColumn::Name), cx));
        if self.settings(cx).explorer.view == ViewKind::Details {
            if self.searching {
                h = h.child(col("h-folder", "Folder", Some(280.), false, None, cx));
            }
            h = h
                .child(col("h-type", "Type", Some(150.), false, Some(SortColumn::Kind), cx))
                .child(col("h-size", "Size", Some(96.), true, Some(SortColumn::Size), cx))
                .child(col("h-stored", "Stored", Some(96.), true, Some(SortColumn::Stored), cx))
                .child(col("h-flags", "", Some(44.), false, None, cx));
        }
        h.into_any_element()
    }

    fn breadcrumbs(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut bar = div()
            .flex_1()
            .min_w_0()
            .h(t.s(26.))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(2.))
            .overflow_hidden()
            .rounded(t.radius_small)
            .bg(t.input)
            .border_1()
            .border_color(t.border_strong)
            .text_size(t.ui_size);
        let Some(ix) = &self.index else {
            return bar.child(div().text_color(t.text_faint).child("No index")).into_any_element();
        };
        if self.searching {
            return bar
                .child(icon(Icon::Search).size(px(12.)).text_color(t.text_faint))
                .child(div().pl(px(4.)).text_color(t.text_muted).child(if self.search_scope {
                    format!(
                        "Results in {}",
                        if self.current == 0 {
                            "the game folder".into()
                        } else {
                            ix.path(self.current)
                        }
                    )
                } else {
                    "Results in every archive".into()
                }))
                .into_any_element();
        }
        let chain = ix.ancestry(self.current);
        let skip = chain.len().saturating_sub(8);
        if skip > 0 {
            bar = bar.child(div().px(px(4.)).text_color(t.text_faint).child("…"));
        }
        for (k, &id) in chain.iter().enumerate().skip(skip) {
            let last = k + 1 == chain.len();
            let name: SharedString =
                if id == 0 { "Game".into() } else { ix.name(id).into_owned().into() };
            if k > skip || skip > 0 {
                bar = bar.child(icon(Icon::ChevronRight).size(px(10.)).text_color(t.text_faint));
            }
            bar = bar.child(
                div()
                    .id(("crumb", k))
                    .px(px(4.))
                    .rounded(t.radius_small)
                    .whitespace_nowrap()
                    .text_color(if last { t.text } else { t.text_muted })
                    .cursor_pointer()
                    .hover(|s| s.bg(t.hover).text_color(t.text))
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(id, true, cx)))
                    .child(name),
            );
        }
        bar.into_any_element()
    }

    fn toolbar(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let can_back = self.history_pos > 1;
        let can_fwd = self.history_pos < self.history.len();
        let nav = |id: &'static str, which: Icon, enabled: bool, tip: &'static str| {
            icon_button(id, which, t)
                .when(!enabled, |el| el.opacity(0.4))
                .tooltip(move |_, cx| Tooltip::view(tip, cx))
        };
        let scope_on = self.search_scope;
        div()
            .flex_none()
            .h(t.s(40.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(4.))
            .bg(t.base)
            .border_b_1()
            .border_color(t.border)
            .child(
                nav("ex-back", Icon::ArrowLeft, can_back, "Back")
                    .on_click(cx.listener(|this, _, _, cx| this.go_back(cx))),
            )
            .child(
                nav("ex-fwd", Icon::ArrowRight, can_fwd, "Forward")
                    .on_click(cx.listener(|this, _, _, cx| this.go_forward(cx))),
            )
            .child(
                nav("ex-up", Icon::ArrowUp, self.current != 0 || self.searching, "Up one folder")
                    .on_click(cx.listener(|this, _, _, cx| this.go_up(cx))),
            )
            .child(div().w(px(4.)))
            .child(self.breadcrumbs(t, cx))
            .child(div().w(px(6.)))
            .child(
                div()
                    .w(px(320.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div().flex_1().child(
                            field(&self.search, t, window, cx)
                                .child(icon(Icon::Search).size(px(12.)).text_color(t.text_faint)),
                        ),
                    )
                    .child(
                        icon_button("ex-scope", Icon::Filter, t)
                            .when(scope_on, |el| el.bg(t.accent_soft).text_color(t.accent))
                            .tooltip(|_, cx| Tooltip::view("Search only the folder on screen", cx))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.search_scope = !this.search_scope;
                                this.run_search_now(cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(div().w(px(6.)))
            .child(self.edit_button(t, cx))
            .child(
                button("ex-mods", "Mods", ButtonStyle::Secondary, t)
                    .child(icon(Icon::Package).size(px(13.)).text_color(t.text_muted))
                    .tooltip(|_, cx| {
                        Tooltip::view(
                            "Install .oiv packages, undo installs, manage ASI plugins",
                            cx,
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.open_mods(cx))),
            )
            .child(
                button("ex-extract", "Extract", ButtonStyle::Primary, t)
                    .child(icon(Icon::Download).size(px(13.)).text_color(t.accent_text))
                    .on_click(cx.listener(|this, _, _, cx| this.extract(None, cx))),
            )
            .child(
                icon_button("ex-preview", Icon::Columns, t)
                    .tooltip(|_, cx| Tooltip::view("Show or hide the preview", cx))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_preview(cx))),
            )
            .child(
                icon_button("ex-reload", Icon::Refresh, t)
                    .tooltip(|_, cx| Tooltip::view("Load keys and index the game again", cx))
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .into_any_element()
    }

    /// The edit mode toggle, drawn in the warning color while on, and the Edit menu.
    fn edit_button(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let on = self.edit_mode;
        let toggle = div()
            .id("ex-edit-mode")
            .flex_none()
            .h(t.s(26.))
            .px(t.s(10.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded_l(t.radius_small)
            .border_1()
            .text_size(t.ui_size)
            .cursor_pointer()
            .when(on, |el| {
                el.bg(t.warning.alpha(0.2))
                    .border_color(t.warning)
                    .text_color(t.text)
                    .hover(|s| s.bg(t.warning.alpha(0.3)))
            })
            .when(!on, |el| {
                el.bg(t.input)
                    .border_color(t.border_strong)
                    .text_color(t.text_muted)
                    .hover(|s| s.bg(t.hover).text_color(t.text))
            })
            .child(icon(Icon::Pencil).size(px(13.)).text_color(if on {
                t.warning
            } else {
                t.text_faint
            }))
            .child(if on { "Editing" } else { "Edit mode" })
            .tooltip(move |_, cx| {
                Tooltip::view(
                    if on {
                        "Edit mode is on: changes are written to the archives. Click to leave it."
                    } else {
                        "Turn on edit mode to import, rename and delete files in archives"
                    },
                    cx,
                )
            })
            .on_click(cx.listener(|this, _, window, cx| this.toggle_edit_mode(window, cx)));
        let open = self.edit_menu;
        let mut more = div()
            .id("ex-edit-menu")
            .relative()
            .flex_none()
            .h(t.s(26.))
            .w(t.s(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_r(t.radius_small)
            .border_1()
            .border_l_0()
            .border_color(if on { t.warning } else { t.border_strong })
            .bg(if on { t.warning.alpha(0.2) } else { t.input })
            .when(open, |el| el.bg(t.hover))
            .cursor_pointer()
            .hover(|s| s.bg(t.hover))
            .child(icon(Icon::ChevronDown).size(px(11.)).text_color(t.text_muted))
            .when(!open, |el| el.tooltip(|_, cx| Tooltip::view("Edit commands", cx)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.edit_menu = !this.edit_menu;
                cx.notify();
            }));
        if open {
            let w = cx.entity().downgrade();
            more = more.child(crate::ui::widgets::menu(
                "ex-edit-menu-list",
                self.edit_items(false, cx),
                240.,
                move |_, cx| {
                    w.update(cx, |this, cx| {
                        this.edit_menu = false;
                        cx.notify();
                    })
                    .ok();
                },
                t,
            ));
        }
        div().flex_none().flex().child(toggle).child(more).into_any_element()
    }

    fn extract_strip(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(x) = &self.extracting {
            let p = &x.progress;
            let (done, total) =
                (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed).max(1));
            let frac = done as f32 / total as f32;
            let cancel = p.clone();
            return Some(
                div()
                    .flex_none()
                    .h(t.s(32.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .bg(t.sidebar)
                    .border_t_1()
                    .border_color(t.border)
                    .text_size(t.small_size)
                    .child(
                        div()
                            .text_color(t.text_muted)
                            .child(format!("Extracting to {}", x.target.display())),
                    )
                    .child(
                        div().w(px(160.)).h(px(4.)).rounded_full().bg(t.border_strong).child(
                            div().h_full().rounded_full().bg(t.accent).w(gpui::relative(frac)),
                        ),
                    )
                    .child(div().text_color(t.text_faint).child(format!(
                        "{} / {}",
                        thousands(done),
                        thousands(total)
                    )))
                    .child(div().flex_1())
                    .child(
                        button("ex-cancel", "Cancel", ButtonStyle::Ghost, t)
                            .on_click(move |_, _, _| cancel.cancel.store(true, Ordering::Relaxed)),
                    )
                    .into_any_element(),
            );
        }
        let x = self.extracted.as_ref()?;
        let target = x.target.clone();
        let first_error = x.errors.first().cloned();
        Some(
            div()
                .flex_none()
                .h(t.s(32.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(10.))
                .bg(t.sidebar)
                .border_t_1()
                .border_color(t.border)
                .text_size(t.small_size)
                .child(
                    icon(if x.errors.is_empty() { Icon::Check } else { Icon::Info })
                        .size(px(13.))
                        .text_color(if x.errors.is_empty() { t.success } else { t.warning }),
                )
                .child(div().text_color(t.text_muted).child(format!(
                    "Extracted {} files, {} in {:.1} s{}",
                    thousands(x.files),
                    human_size(x.bytes),
                    x.ms as f32 / 1000.0,
                    if x.errors.is_empty() {
                        String::new()
                    } else {
                        format!(", {} failed", x.errors.len())
                    }
                )))
                .children(first_error.map(|e| {
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(t.danger)
                        .child(e)
                }))
                .child(div().flex_1())
                .child(
                    button("ex-open", "Open folder", ButtonStyle::Secondary, t)
                        .on_click(move |_, _, cx| cx.open_with_system(&target)),
                )
                .child(icon_button("ex-dismiss", Icon::Close, t).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.extracted = None;
                        cx.notify();
                    },
                )))
                .into_any_element(),
        )
    }

    fn splitter(&self, which: Splitter, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let vertical = which == Splitter::Tree;
        let start = {
            let e = &self.settings(cx).explorer;
            if vertical { e.tree_width } else { e.preview_height }
        };
        div()
            .id(if vertical { "split-tree" } else { "split-preview" })
            .flex_none()
            .when(vertical, |el| el.w(px(5.)).h_full().cursor_col_resize().ml(px(-3.)))
            .when(!vertical, |el| el.h(px(5.)).w_full().cursor_row_resize().mt(px(-3.)))
            .hover(|s| s.bg(t.accent_soft))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    let at =
                        if vertical { f32::from(e.position.x) } else { f32::from(e.position.y) };
                    this.drag = Some((which, at, start));
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }

    fn on_drag_move(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((which, from, start)) = self.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let v = match which {
            Splitter::Tree => start + (f32::from(e.position.x) - from),
            Splitter::Preview => start - (f32::from(e.position.y) - from),
        };
        self.state.update(cx, |s, cx| {
            s.update_quietly(cx, |st| match which {
                Splitter::Tree => st.explorer.tree_width = v.round(),
                Splitter::Preview => st.explorer.preview_height = v.round().max(80.0),
            })
        });
        cx.notify();
    }
}

impl Focusable for ExplorerView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Render for ExplorerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        if let Some(save) = self.pending_save.take() {
            let me = cx.entity();
            window.defer(cx, move |window, cx| {
                me.update(cx, |this, cx| this.save_file(save, window, cx));
            });
        }
        let e = self.settings(cx).explorer.clone();
        let toolbar = self.toolbar(&t, window, cx);

        let body: AnyElement = match &self.status {
            Status::Idle => empty_state(
                "The game is not indexed yet",
                Some("Index it to browse and search every archive.".into()),
                &t,
            )
            .child(
                div().pt(px(10.)).child(
                    button("ex-index", "Index the game", ButtonStyle::Primary, &t)
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                ),
            )
            .into_any_element(),
            Status::Failed(err) => {
                empty_state("The game could not be indexed", Some(err.clone().into()), &t)
                    .child(
                        div().pt(px(10.)).child(
                            button("ex-retry", "Try again", ButtonStyle::Primary, &t)
                                .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                        ),
                    )
                    .into_any_element()
            }
            Status::Building { progress, .. } => {
                let done = progress.archives_done.load(Ordering::Relaxed);
                let total = progress.archives_total.load(Ordering::Relaxed).max(1);
                empty_state(
                    "Indexing the game…",
                    Some(
                        format!(
                            "{} archives read, {} entries",
                            thousands(done as u64),
                            thousands(progress.entries.load(Ordering::Relaxed) as u64)
                        )
                        .into(),
                    ),
                    &t,
                )
                .child(
                    div()
                        .mt(px(10.))
                        .w(px(240.))
                        .h(px(4.))
                        .rounded_full()
                        .bg(t.border_strong)
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(t.accent)
                                .w(gpui::relative((done as f32 / total as f32).min(1.0))),
                        ),
                )
                .into_any_element()
            }
            Status::Ready => {
                let tt = t.clone();
                let tree = uniform_list(
                    "ex-tree",
                    self.tree_rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|i| this.tree_row(i, &tt, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.tree_scroll)
                .size_full()
                .py(px(4.));
                let details = e.view == ViewKind::Details;
                let tl = t.clone();
                let list = uniform_list(
                    "ex-list",
                    self.rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|i| this.list_row(i, &tl, details, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.list_scroll)
                .size_full()
                .font_family(t.list_font.clone())
                .text_size(t.mono_size);
                let empty = self.rows.is_empty().then(|| {
                    if self.searching {
                        empty_state(
                            "Nothing matches",
                            Some("Try fewer letters, or a pattern like *.ytyp.".into()),
                            &t,
                        )
                    } else {
                        empty_state("This folder is empty", None, &t)
                    }
                });
                let header = self.header(&t, cx);
                let list_area =
                    div()
                        .id("ex-list-area")
                        .key_context("ExplorerList")
                        .track_focus(&self.list_focus)
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .bg(t.surface)
                        .on_action(
                            cx.listener(|this, _: &ListUp, _, cx| this.move_cursor(-1, false, cx)),
                        )
                        .on_action(
                            cx.listener(|this, _: &ListDown, _, cx| this.move_cursor(1, false, cx)),
                        )
                        .on_action(cx.listener(|this, _: &ListSelectUp, _, cx| {
                            this.move_cursor(-1, true, cx)
                        }))
                        .on_action(cx.listener(|this, _: &ListSelectDown, _, cx| {
                            this.move_cursor(1, true, cx)
                        }))
                        .on_action(cx.listener(|this, _: &ListPageUp, _, cx| {
                            this.move_cursor(-20, false, cx)
                        }))
                        .on_action(cx.listener(|this, _: &ListPageDown, _, cx| {
                            this.move_cursor(20, false, cx)
                        }))
                        .on_action(cx.listener(|this, _: &ListHome, _, cx| {
                            this.move_cursor(isize::MIN / 2, false, cx)
                        }))
                        .on_action(cx.listener(|this, _: &ListEnd, _, cx| {
                            this.move_cursor(isize::MAX / 2, false, cx)
                        }))
                        .on_action(cx.listener(|this, _: &ListOpen, _, cx| {
                            if let Some(c) = this.cursor {
                                this.open_row(c, cx);
                            }
                        }))
                        .on_action(cx.listener(|this, _: &ExplorerDelete, window, cx| {
                            this.delete_selected(window, cx)
                        }))
                        .on_action(cx.listener(|this, _: &ExplorerRename, window, cx| {
                            this.rename_selected(window, cx)
                        }))
                        .on_drop(cx.listener(|this, p: &ExternalPaths, window, cx| {
                            this.drop_paths(p, window, cx)
                        }))
                        .when(self.edit_mode, |el| {
                            let accent = t.accent;
                            el.drag_over::<ExternalPaths>(move |s, _, _, _| {
                                s.border_2().border_color(accent)
                            })
                        })
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                this.open_menu(e.position, None, cx)
                            }),
                        )
                        .child(header)
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .relative()
                                .child(list)
                                .children(empty.map(|e| div().absolute().inset_0().child(e))),
                        );
                let preview_h = e.preview_height;
                let right =
                    div().flex_1().min_w_0().h_full().flex().flex_col().child(list_area).when(
                        preview_h > 0.0,
                        |el| {
                            el.child(div().flex_none().h(px(1.)).bg(t.border))
                                .child(self.splitter(Splitter::Preview, &t, cx))
                                .child(
                                    div().flex_none().h(px(preview_h)).child(self.preview.clone()),
                                )
                        },
                    );
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .flex_none()
                            .w(px(e.tree_width))
                            .h_full()
                            .bg(t.sidebar)
                            .border_r_1()
                            .border_color(t.border)
                            .text_size(t.ui_size)
                            .flex()
                            .flex_col()
                            .children(self.places(&t, cx))
                            .child(div().flex_1().min_h_0().child(tree)),
                    )
                    .child(self.splitter(Splitter::Tree, &t, cx))
                    .child(right)
                    .into_any_element()
            }
        };
        let menu = self.menu.map(|(at, row)| {
            let items = self.menu_items(row, cx);
            let w = cx.entity().downgrade();
            context_menu(
                "ex-menu",
                items,
                at,
                move |_, cx| {
                    w.update(cx, |this, cx| {
                        this.menu = None;
                        cx.notify();
                    })
                    .ok();
                },
                &t,
            )
        });
        let strip = self.extract_strip(&t, cx);
        let edit_strips = self.edit_strips(&t, window, cx);
        let edit_status = self.edit_status(&t, cx);
        let location = self.location_line(&t, cx);
        div()
            .id("explorer")
            .key_context("Explorer")
            .size_full()
            .flex()
            .flex_col()
            .bg(t.surface)
            .on_action(cx.listener(|this, _: &ExplorerSearch, window, cx| {
                let h = this.search.read(cx).focus_handle(cx);
                window.focus(&h, cx);
                this.search.update(cx, |i, cx| i.select_everything(cx));
            }))
            .on_action(cx.listener(|this, _: &ExplorerUp, _, cx| this.go_up(cx)))
            .on_action(cx.listener(|this, _: &ExplorerBack, _, cx| this.go_back(cx)))
            .on_action(cx.listener(|this, _: &ExplorerForward, _, cx| this.go_forward(cx)))
            .on_action(cx.listener(|this, _: &ExplorerRefresh, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &ExplorerExtract, _, cx| this.extract(None, cx)))
            .on_action(cx.listener(|this, _: &ExplorerCopyPath, _, cx| this.copy_path(cx)))
            .on_action(cx.listener(|this, _: &ExplorerSelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &ExplorerHex, _, cx| this.show_mode(Mode::Hex, cx)))
            .on_action(cx.listener(|this, _: &ExplorerText, _, cx| this.show_mode(Mode::Text, cx)))
            .on_action(
                cx.listener(|this, _: &ExplorerInfo, _, cx| this.show_mode(Mode::Details, cx)),
            )
            .on_action(cx.listener(|this, _: &ExplorerPreview, _, cx| this.toggle_preview(cx)))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| this.on_drag_move(e, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.drag = None))
            .child(toolbar)
            .children(edit_strips)
            .children(location)
            .child(body)
            .children(edit_status)
            .children(strip)
            .children(menu)
    }
}
