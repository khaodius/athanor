//! The Project page: CodeWalker's project window, with its menus, toolbar, the project explorer
//! on the left and the open documents on the right, drawn as deltos draws its panels.

use std::collections::{HashMap, HashSet};

use std::path::PathBuf;
use std::sync::Arc;

use athanor_formats::map::ArchetypeKind;
use athanor_theme::Theme;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, IntoElement, Render, ScrollStrategy,
    SharedString, Stateful, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use super::file::FileKind;
use super::resource::Resource;
use super::ytyp::{self, ArchField};
use super::{ProjectEvent, ProjectState};
use crate::explorer::viewers::Source;
use crate::explorer::viewers::model_window::ModelWindow;
use crate::explorer::viewers::textures::TexturesView;
use crate::ui::form::{caption, hint, info_line, labelled, select, tabs, tool, tool_separator};
use crate::ui::icons::{Icon, icon};
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::viewport::{ViewportEvent, ViewportView};
use crate::ui::widgets::{ButtonStyle, MenuItem, Tooltip, button, field, menu};

/// The document the right side shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Doc {
    Welcome,
    Project,
    Item(usize),
    /// An archetype of an open ytyp, by the file's and its own ids.
    Archetype {
        ytyp: u64,
        archetype: u64,
    },
}

/// A row of the project explorer.
#[derive(Debug, Clone, Copy)]
enum TreeRow {
    Root,
    /// A FiveM resource: one of its items (for its name), its key, how many files it has,
    /// and whether it is open.
    Resource(usize, u64, usize, bool),
    /// The files in no resource, when others are: their count and whether they are open.
    Loose(usize, bool),
    /// A kind's group: its resource's key (0 for none), its count, whether it is open, and
    /// its depth.
    Group(u64, FileKind, usize, bool, u8),
    /// A project item, by index, and its depth.
    Item(usize, u8),
    /// An archetype: its ytyp's item, the ytyp's id and its own, and its depth.
    Arch(usize, u64, u64, u8),
}

/// The key of the files in no resource.
const LOOSE: u64 = 0;

/// The explorer tree's padding above its first row.
const TREE_PAD: f32 = 4.;
/// The most folder lines the explorer keeps at its top while scrolling.
const STICKY_MAX: usize = 6;

impl TreeRow {
    fn depth(self) -> u8 {
        match self {
            TreeRow::Root => 0,
            TreeRow::Resource(..) | TreeRow::Loose(..) => 1,
            TreeRow::Group(.., d) | TreeRow::Item(_, d) | TreeRow::Arch(.., d) => d,
        }
    }
}

/// The explorer's rows with, for each, the row it sits in and the last row inside it, so the
/// folders holding the top row are found without a walk back up the list.
struct Tree {
    rows: Vec<TreeRow>,
    /// The row each sits in, or `u32::MAX` at the top.
    parent: Vec<u32>,
    /// The last row inside each; itself when it holds none.
    end: Vec<u32>,
}

impl Tree {
    fn new(rows: Vec<TreeRow>) -> Self {
        let n = rows.len();
        let mut parent = vec![u32::MAX; n];
        let mut end: Vec<u32> = (0..n as u32).collect();
        let mut stack: Vec<u32> = Vec::with_capacity(8);
        for (i, row) in rows.iter().enumerate() {
            let d = row.depth();
            while let Some(&top) = stack.last() {
                if rows[top as usize].depth() < d {
                    break;
                }
                end[top as usize] = i as u32 - 1;
                stack.pop();
            }
            if let Some(&top) = stack.last() {
                parent[i] = top;
            }
            stack.push(i as u32);
        }
        for top in stack {
            end[top as usize] = n as u32 - 1;
        }
        Self { rows, parent, end }
    }

    /// The folders holding row `i`, outermost first, leaving out the project itself.
    fn chain(&self, i: usize, out: &mut Vec<u32>) {
        out.clear();
        let mut p = self.parent[i];
        while p != u32::MAX {
            if self.rows[p as usize].depth() > 0 {
                out.push(p);
            }
            p = self.parent[p as usize];
        }
        out.reverse();
    }

    /// The folder lines kept at the top of the tree, as VS Code's sticky scroll keeps them:
    /// each line is the folder holding the row it covers, and a line is pushed up as its
    /// folder's last row scrolls past. Each comes with its line's top in the list's viewport.
    fn sticky(&self, scroll: f32, h: f32) -> Vec<(u32, f32)> {
        let n = self.rows.len();
        let mut lines: Vec<(u32, f32)> = Vec::new();
        if n == 0 || h <= 0. {
            return lines;
        }
        let mut chain = Vec::with_capacity(8);
        for level in 0..STICKY_MAX {
            let slot = level as f32 * h;
            let under = ((scroll + slot - TREE_PAD) / h).floor().max(0.) as usize;
            if under >= n {
                break;
            }
            self.chain(under, &mut chain);
            let Some(&folder) = chain.get(level) else { break };
            if chain[..level].iter().zip(&lines).any(|(a, b)| *a != b.0) {
                break;
            }
            // Still in its own place on screen.
            if TREE_PAD + folder as f32 * h - scroll >= slot {
                break;
            }
            let last_bottom = TREE_PAD + (self.end[folder as usize] + 1) as f32 * h - scroll;
            lines.push((folder, slot.min(last_bottom - h)));
        }
        lines
    }
}

/// A project file's model or texture viewer, made when its document first shows, as the
/// explorer opens them.
enum Viewer {
    Loading,
    Ready(gpui::AnyView),
    Failed(String),
}

/// Whether a kind of file opens in a viewer: models and texture dictionaries.
fn viewable(kind: FileKind) -> bool {
    matches!(kind, FileKind::Ydr | FileKind::Ydd | FileKind::Yft | FileKind::Ytd)
}

/// What the world view is editing, as the explorer shows it.
#[derive(Debug, Clone, Default, PartialEq)]
struct Editing {
    /// The archetype or item kind.
    what: String,
    /// The map file's name.
    file: String,
    /// The map file on disk, when it is a project's.
    path: Option<PathBuf>,
}

/// An explorer row's line: indent, icon and label, highlighted when selected.
fn tree_line(
    t: &Theme,
    id: SharedString,
    depth: f32,
    which: Icon,
    label: SharedString,
    selected: bool,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(t.list_row)
        .pl(px(8. + depth * 14.))
        .pr(px(8.))
        .mx(px(4.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded(t.radius_small)
        .cursor_pointer()
        .text_size(t.ui_size)
        .when(selected, |el| el.bg(t.selected).text_color(t.text))
        .when(!selected, |el| {
            el.text_color(t.text_muted).hover(|s| s.bg(t.hover).text_color(t.text))
        })
        .child(icon(which).size(px(13.)).text_color(if selected { t.accent } else { t.text_muted }))
        .child(div().min_w_0().truncate().child(label))
}

pub struct ProjectView {
    project: Entity<ProjectState>,
    viewport: Entity<ViewportView>,
    open: Option<&'static str>,
    explorer: bool,
    /// Closed kind groups, by their resource's key and kind.
    collapsed: HashSet<(u64, FileKind)>,
    /// Resources opened or closed by hand; the rest are open when there are few.
    res_open: HashMap<u64, bool>,
    /// Shows only files and resources whose names hold it.
    filter: Entity<TextInput>,
    tree_scroll: UniformListScrollHandle,
    /// The world view's selection, and its project item.
    editing: Option<Editing>,
    /// Viewers of the open model and texture documents, by file.
    viewers: HashMap<PathBuf, Viewer>,
    /// Model and texture documents showing their file's details instead of the viewer.
    details: HashSet<PathBuf>,
    /// Data file pages, read off the UI thread, by file.
    metas: HashMap<PathBuf, super::meta::MetaState>,
    /// The explorer's width being dragged: the pointer's x and the width when it started,
    /// and the width now.
    tree_drag: Option<(f32, f32, f32)>,
    docs: Vec<Doc>,
    current: usize,
    name: Entity<TextInput>,
    /// The new map file's name, applied with Enter.
    map_name: Entity<TextInput>,
    render_map: bool,
    render_items: bool,
    auto_flags: bool,
    auto_extents: bool,
    entity_indexes: bool,
    /// The archetype document's fields, and the archetype they show.
    arch_inputs: HashMap<ArchField, Entity<TextInput>>,
    arch_bound: Option<(u64, u64)>,
    /// Collapsed ytyp files in the explorer, by id.
    collapsed_ytyps: HashSet<u64>,
    /// The project files last given to the world, with whether each was unsaved, to send
    /// them again when the list changes or a file is saved.
    sent_files: Vec<(std::path::PathBuf, bool)>,
    unsent: bool,
    _subs: Vec<gpui::Subscription>,
}

impl ProjectView {
    /// Gives the world the project's files on disk, as CodeWalker renders a project's maps,
    /// archetypes, interiors, models and textures. Sent again when the list changes or a file
    /// is saved, so the world reads the saved bytes.
    fn sync_world_files(&mut self, cx: &mut Context<Self>) {
        let files: Vec<(std::path::PathBuf, bool)> = self
            .project
            .read(cx)
            .project
            .as_ref()
            .map(|p| {
                // Data files are read by the FiveM checks, not drawn.
                p.items
                    .iter()
                    .filter(|i| i.kind != FileKind::Meta)
                    .map(|i| (p.full_path(i), i.dirty))
                    .collect()
            })
            .unwrap_or_default();
        if files == self.sent_files {
            return;
        }
        // Missing files (new ones not saved yet) are left out by the world, off this thread.
        let paths: Vec<_> = files.iter().map(|(p, _)| p.clone()).collect();
        // Before the game opens there is no world yet; the viewport's next change tries again.
        let sent = self.viewport.read(cx).with(|vp| vp.set_project_files(paths)).is_some();
        self.unsent = !sent;
        if sent {
            self.sent_files = files;
        }
    }

    /// Gives the world the project's files again, as an open FiveM workspace's switches or
    /// load order changed which of them load and in what order.
    pub fn resend_world_files(&mut self, cx: &mut Context<Self>) {
        self.sent_files.clear();
        self.sync_world_files(cx);
    }

    pub fn new(
        project: Entity<ProjectState>,
        viewport: Entity<ViewportView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| TextInput::new("Project name", cx));
        let filter = cx.new(|cx| TextInput::new("Filter resources and files", cx));
        let map_name = cx.new(|cx| TextInput::new("new_map", cx));
        let mut arch_inputs = HashMap::new();
        let mut subs = Vec::new();
        for which in ArchField::ALL {
            let input = cx.new(|cx| TextInput::new(which.label(), cx));
            subs.push(cx.subscribe(&input, move |this, _, e: &InputEvent, cx| match e {
                InputEvent::Changed => this.apply_field(which, false, cx),
                InputEvent::Submit => this.apply_field(which, true, cx),
                InputEvent::Cancel => this.sync_inputs(true, cx),
            }));
            arch_inputs.insert(which, input);
        }
        subs.extend([
            cx.observe(&viewport, |this, _, cx| {
                if this.unsent {
                    this.sync_world_files(cx);
                }
            }),
            cx.observe(&project, |this, project, cx| {
                // Close documents whose items are gone.
                let ps = project.read(cx);
                let n = ps.project.as_ref().map_or(0, |p| p.items.len());
                let has = ps.project.is_some();
                this.docs.retain(|d| match d {
                    Doc::Welcome => true,
                    Doc::Project => has,
                    Doc::Item(i) => *i < n,
                    Doc::Archetype { ytyp, archetype } => {
                        ps.ytyp(*ytyp).is_some_and(|(_, d)| d.get(*archetype).is_some())
                    }
                });
                this.current = this.current.min(this.docs.len().saturating_sub(1));
                this.prune_viewers(cx);
                this.sync_world_files(cx);
                this.sync_inputs(false, cx);
                let pname =
                    project.read(cx).project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
                this.name.update(cx, |i, cx| {
                    if i.text() != pname {
                        i.set_text(pname, cx);
                    }
                });
                cx.notify();
            }),
            cx.subscribe(&name, |this, input, e: &InputEvent, cx| {
                if *e == InputEvent::Submit {
                    let text = input.read(cx).text().to_string();
                    this.project.update(cx, |p, cx| p.rename(text, cx));
                }
            }),
            cx.subscribe(&map_name, |this, input, e: &InputEvent, cx| {
                let text = match e {
                    InputEvent::Submit => {
                        let text = input.read(cx).text().to_string();
                        this.viewport.read(cx).with(|vp| vp.set_new_map_name(&text));
                        this.viewport.read(cx).with(|vp| vp.new_map_name())
                    }
                    InputEvent::Cancel => this.viewport.read(cx).with(|vp| vp.new_map_name()),
                    InputEvent::Changed => return,
                };
                let text = text.unwrap_or_default();
                input.update(cx, |i, cx| i.set_text(text, cx));
            }),
            cx.subscribe(&project, |this, _, e: &ProjectEvent, cx| match *e {
                ProjectEvent::OpenArchetype { ytyp, archetype } => {
                    this.show_doc(Doc::Archetype { ytyp, archetype }, cx);
                }
                ProjectEvent::Reveal(ix) => this.reveal(ix, cx),
                _ => {}
            }),
            cx.subscribe(&viewport, |this, _, e: &ViewportEvent, cx| {
                if matches!(e, ViewportEvent::Selection) {
                    this.sync_editing(cx);
                }
            }),
            cx.subscribe(&filter, |_, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Changed | InputEvent::Submit | InputEvent::Cancel) {
                    cx.notify();
                }
            }),
        ]);
        Self {
            project,
            viewport,
            open: None,
            explorer: true,
            collapsed: HashSet::new(),
            res_open: HashMap::new(),
            filter,
            tree_scroll: UniformListScrollHandle::new(),
            editing: None,
            viewers: HashMap::new(),
            details: HashSet::new(),
            metas: HashMap::new(),
            tree_drag: None,
            docs: vec![Doc::Welcome],
            current: 0,
            name,
            map_name,
            render_map: true,
            render_items: true,
            auto_flags: true,
            auto_extents: true,
            entity_indexes: false,
            arch_inputs,
            arch_bound: None,
            sent_files: Vec::new(),
            unsent: false,
            collapsed_ytyps: HashSet::new(),
            _subs: subs,
        }
    }

    fn show_doc(&mut self, doc: Doc, cx: &mut Context<Self>) {
        match self.docs.iter().position(|d| *d == doc) {
            Some(i) => self.current = i,
            None => {
                self.docs.push(doc);
                self.current = self.docs.len() - 1;
            }
        }
        match doc {
            Doc::Item(i) => self.project.update(cx, |p, _| p.selected = Some(i)),
            Doc::Archetype { ytyp, .. } => {
                let ix = self.project.read(cx).ytyp(ytyp).map(|(i, _)| i);
                self.project.update(cx, |p, _| p.selected = ix);
            }
            _ => {}
        }
        self.sync_inputs(false, cx);
        cx.notify();
    }

    /// Takes the world view's selection: what it is, and which project file it is from.
    fn sync_editing(&mut self, cx: &mut Context<Self>) {
        let vp = self.viewport.read(cx);
        let now = match vp.selection() {
            Some(s) => {
                Some(Editing { what: s.archetype_name, file: s.ymap_name, path: s.ymap_path })
            }
            None => vp.item_selection().map(|i| Editing {
                what: i.kind.to_string(),
                file: i.ymap_name,
                path: i.ymap_path,
            }),
        };
        if now != self.editing {
            self.editing = now;
            cx.notify();
        }
    }

    /// The project item the world view is editing.
    fn editing_item(&self, cx: &App) -> Option<usize> {
        let path = self.editing.as_ref()?.path.as_deref()?;
        self.project.read(cx).item_at(path)
    }

    /// Opens an item's resource and kind group, shows it and scrolls to it.
    fn reveal(&mut self, ix: usize, cx: &mut Context<Self>) {
        let (key, kind, filtered) = {
            let ps = self.project.read(cx);
            let Some(item) = ps.project.as_ref().and_then(|p| p.items.get(ix)) else { return };
            let key = ps.resource(ix).map_or(LOOSE, |r| r.key);
            (key, item.kind, !self.filter.read(cx).text().is_empty())
        };
        self.res_open.insert(key, true);
        self.collapsed.remove(&(key, kind));
        self.explorer = true;
        if filtered {
            self.filter.update(cx, |f, cx| f.set_text(String::new(), cx));
        }
        self.show_doc(Doc::Item(ix), cx);
        let rows = self.tree_rows(cx);
        if let Some(pos) = rows.iter().position(|r| matches!(r, TreeRow::Item(i, _) if *i == ix)) {
            self.tree_scroll.scroll_to_item(pos, ScrollStrategy::Center);
        }
    }

    /// The file of an item document, when it is a model or texture dictionary on disk.
    fn viewer_path(&self, doc: Doc, cx: &App) -> Option<PathBuf> {
        let Doc::Item(ix) = doc else { return None };
        let p = self.project.read(cx).project.as_ref()?;
        let item = p.items.get(ix).filter(|i| viewable(i.kind))?;
        Some(p.full_path(item)).filter(|f| f.is_file())
    }

    /// The file of an item document, when it is a data file.
    fn meta_path(&self, doc: Doc, cx: &App) -> Option<PathBuf> {
        let Doc::Item(ix) = doc else { return None };
        let p = self.project.read(cx).project.as_ref()?;
        let item = p.items.get(ix).filter(|i| i.kind == FileKind::Meta)?;
        Some(p.full_path(item))
    }

    /// Reads and checks a data file off the UI thread for its page.
    fn ensure_meta(&mut self, path: PathBuf, ix: usize, cx: &mut Context<Self>) {
        if self.metas.contains_key(&path) {
            return;
        }
        self.metas.insert(path.clone(), super::meta::MetaState::Loading);
        let root = self.project.read(cx).resource(ix).map(|r| r.root.clone());
        let fs = self.viewport.read(cx).assets().map(|a| a.fs.clone());
        cx.spawn(async move |this, cx| {
            let at = path.clone();
            let info = cx
                .background_executor()
                .spawn(async move { super::meta::load(&at, root.as_deref(), fs.as_deref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(slot) = this.metas.get_mut(&path) {
                    *slot = super::meta::MetaState::Ready(Arc::new(info));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Drops the viewers of documents no longer open, freeing their models and textures.
    fn prune_viewers(&mut self, cx: &App) {
        if self.viewers.is_empty() && self.metas.is_empty() {
            return;
        }
        let open: HashSet<PathBuf> =
            self.docs.iter().filter_map(|d| self.viewer_path(*d, cx)).collect();
        self.viewers.retain(|p, _| open.contains(p));
        let metas: HashSet<PathBuf> =
            self.docs.iter().filter_map(|d| self.meta_path(*d, cx)).collect();
        self.metas.retain(|p, _| metas.contains(p));
        self.details.retain(|p| open.contains(p));
    }

    /// Reads a model or texture dictionary off the UI thread and makes its viewer.
    fn ensure_viewer(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        if self.viewers.contains_key(path) {
            return;
        }
        let path = path.to_path_buf();
        self.viewers.insert(path.clone(), Viewer::Loading);
        cx.spawn(async move |this, cx| {
            let at = path.clone();
            let read = cx.background_executor().spawn(async move { std::fs::read(&at) }).await;
            let _ = this.update(cx, |this, cx| {
                // Closed while it was read.
                if !this.viewers.contains_key(&path) {
                    return;
                }
                let v = match read {
                    Err(e) => Viewer::Failed(e.to_string()),
                    Ok(b) if athanor_game::is_escrowed(&b) => {
                        Viewer::Failed("Escrowed by FiveM, so it cannot be read".into())
                    }
                    Ok(b) => {
                        let s = Arc::new(Source::from_path(&path, b));
                        if s.ext == "ytd" {
                            let v = cx.new(|cx| {
                                let mut v = TexturesView::new(cx);
                                v.set_windowed();
                                v.load(s, cx);
                                v
                            });
                            Viewer::Ready(v.into())
                        } else {
                            Viewer::Ready(cx.new(|cx| ModelWindow::new(s, None, cx)).into())
                        }
                    }
                };
                this.viewers.insert(path, v);
                cx.notify();
            });
        })
        .detach();
    }

    /// A model or texture document: Viewer and Details tabs, the viewer filling the space.
    fn viewer_doc(
        &mut self,
        ix: usize,
        path: PathBuf,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let details = self.details.contains(&path);
        if !details {
            self.ensure_viewer(&path, cx);
        }
        let w = cx.entity().downgrade();
        let key = path.clone();
        let strip = tabs(
            "pi-tabs",
            &["Viewer", "Details"],
            usize::from(details),
            move |i, _, cx| {
                let key = key.clone();
                w.update(cx, |this, cx| {
                    if i == 1 {
                        this.details.insert(key);
                    } else {
                        this.details.remove(&key);
                    }
                    cx.notify();
                })
                .ok();
            },
            t,
        )
        .px(px(8.));
        let body = if details {
            div()
                .id("doc-details")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(self.item_doc(ix, t, cx))
                .into_any_element()
        } else {
            match self.viewers.get(&path) {
                Some(Viewer::Ready(v)) => {
                    div().flex_1().min_h_0().child(v.clone()).into_any_element()
                }
                Some(Viewer::Failed(e)) => div()
                    .p(px(16.))
                    .child(hint(format!("Could not open it: {e}"), t))
                    .into_any_element(),
                _ => div().p(px(16.)).child(hint("Reading the file…", t)).into_any_element(),
            }
        };
        div().size_full().flex().flex_col().child(strip).child(body).into_any_element()
    }

    /// The handle on the explorer's right edge that sizes it.
    fn tree_grip(&self, width: f32, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let active = self.tree_drag.is_some();
        let view = cx.entity().downgrade();
        let scale = t.scale.max(0.1);
        div()
            .id("pe-grip")
            .relative()
            .flex_none()
            .w(px(0.))
            .h_full()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-4.))
                    .w(px(7.))
                    .cursor_col_resize()
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(2.))
                            .w(px(3.))
                            .when(active, |el| el.bg(t.accent))
                            .when(!active, |el| el.hover(|s| s.bg(t.accent_soft))),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.tree_drag = Some((f32::from(e.position.x), width, width));
                            cx.notify();
                        }),
                    ),
            )
            .when(active, |el| {
                // Follow the pointer over the whole window, not just over the grip.
                el.child(
                    gpui::canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let moving = view.clone();
                            window.on_mouse_event(move |e: &gpui::MouseMoveEvent, _, _, cx| {
                                moving
                                    .update(cx, |this, cx| {
                                        let Some((x0, w0, _)) = this.tree_drag else { return };
                                        if e.pressed_button != Some(gpui::MouseButton::Left) {
                                            this.end_tree_drag(cx);
                                            return;
                                        }
                                        let w = (w0 + (f32::from(e.position.x) - x0) / scale)
                                            .clamp(160.0, 900.0);
                                        this.tree_drag = Some((x0, w0, w));
                                        cx.notify();
                                    })
                                    .ok();
                            });
                            let releasing = view.clone();
                            window.on_mouse_event(move |e: &gpui::MouseUpEvent, phase, _, cx| {
                                if phase == gpui::DispatchPhase::Capture
                                    && e.button == gpui::MouseButton::Left
                                {
                                    releasing.update(cx, |this, cx| this.end_tree_drag(cx)).ok();
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .into_any_element()
    }

    /// Keeps the dragged width in the settings, so the explorer opens at it next time.
    fn end_tree_drag(&mut self, cx: &mut Context<Self>) {
        if let Some((_, _, w)) = self.tree_drag.take() {
            let state = self.project.read(cx).state.clone();
            state.update(cx, |s, cx| s.update_quietly(cx, |st| st.window.project_tree_width = w));
            cx.notify();
        }
    }

    /// The explorer's width at 100% zoom: as dragged, else as saved.
    fn tree_width(&self, cx: &App) -> f32 {
        self.tree_drag.map_or_else(
            || self.project.read(cx).state.read(cx).settings.window.project_tree_width,
            |(_, _, w)| w,
        )
    }

    fn close_doc(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.docs.len() {
            self.docs.remove(ix);
            if self.current >= ix && self.current > 0 {
                self.current -= 1;
            }
        }
        self.prune_viewers(cx);
        self.sync_inputs(false, cx);
        cx.notify();
    }

    /// The archetype the current document shows.
    fn current_archetype(&self) -> Option<(u64, u64)> {
        match self.docs.get(self.current) {
            Some(Doc::Archetype { ytyp, archetype }) => Some((*ytyp, *archetype)),
            _ => None,
        }
    }

    /// The ytyp the current document or the explorer's selection belongs to.
    fn current_ytyp(&self, cx: &App) -> Option<u64> {
        let ps = self.project.read(cx);
        match self.docs.get(self.current) {
            Some(Doc::Archetype { ytyp, .. }) => Some(*ytyp),
            Some(Doc::Item(i)) if ps.ytyps.contains_key(i) => ps.ytyps.get(i).map(|d| d.id),
            _ => ps.selected.and_then(|i| ps.ytyps.get(&i)).map(|d| d.id),
        }
    }

    /// The item of the current ytyp.
    fn current_ytyp_item(&self, cx: &App) -> Option<usize> {
        let id = self.current_ytyp(cx)?;
        self.project.read(cx).ytyp(id).map(|(i, _)| i)
    }

    /// The fields of the archetype the document shows.
    fn bound_fields(&self, cx: &App) -> Option<athanor_formats::map_write::ArchetypeFields> {
        let (y, a) = self.arch_bound?;
        self.project.read(cx).ytyp(y).and_then(|(_, d)| d.get(a)).map(|e| e.fields)
    }

    /// Fills the archetype fields from the current archetype when it changed, or always when
    /// `force`.
    fn sync_inputs(&mut self, force: bool, cx: &mut Context<Self>) {
        let now = self.current_archetype();
        if now == self.arch_bound && !force {
            return;
        }
        self.arch_bound = now;
        let Some(f) = self.bound_fields(cx) else { return };
        let ps = self.project.read(cx);
        let texts: Vec<(ArchField, String)> =
            ArchField::ALL.iter().map(|k| (*k, k.text(&f, &|h| ps.name_of(h)))).collect();
        for (k, text) in texts {
            if let Some(input) = self.arch_inputs.get(&k) {
                input.update(cx, |i, cx| {
                    if i.text() != text {
                        i.set_text(text, cx);
                    }
                });
            }
        }
    }

    /// Applies a field's text to the archetype. While typing, text that does not read yet is
    /// left; on Enter it is reported and the field is put back.
    fn apply_field(&mut self, which: ArchField, submit: bool, cx: &mut Context<Self>) {
        let Some((y, a)) = self.arch_bound else { return };
        let Some(mut f) = self.bound_fields(cx) else { return };
        let Some(input) = self.arch_inputs.get(&which) else { return };
        let text = input.read(cx).text().to_string();
        let shown = {
            let ps = self.project.read(cx);
            which.text(&f, &|h| ps.name_of(h))
        };
        if text == shown {
            return;
        }
        match which.apply(&mut f, &text) {
            Ok(learned) => self.project.update(cx, |p, cx| {
                if let Some((h, n)) = learned {
                    p.learn_name(h, n);
                }
                p.set_archetype(y, a, f, cx);
            }),
            Err(e) if submit => {
                self.project.update(cx, |p, cx| p.say(format!("{}: {e}", which.label()), cx));
                self.sync_inputs(true, cx);
            }
            Err(_) => {}
        }
    }

    fn set_asset_type(&mut self, t: i32, cx: &mut Context<Self>) {
        let Some((y, a)) = self.arch_bound else { return };
        let Some(mut f) = self.bound_fields(cx) else { return };
        f.asset_type = t;
        self.project.update(cx, |p, cx| p.set_archetype(y, a, f, cx));
    }

    fn add_archetype(&mut self, cx: &mut Context<Self>) {
        self.sync_assets(cx);
        let ytyp = self.current_ytyp(cx);
        // A copy of the archetype being edited, as CodeWalker does.
        let copy = self.current_archetype().and(self.bound_fields(cx));
        self.project.update(cx, |p, cx| p.add_archetype(ytyp, copy, cx));
    }

    fn delete_archetype(&mut self, cx: &mut Context<Self>) {
        if let Some((y, a)) = self.current_archetype() {
            self.project.update(cx, |p, cx| p.delete_archetype(y, a, cx));
        }
    }

    fn archetypes_from_ydrs(&mut self, cx: &mut Context<Self>) {
        let ytyp = self.current_ytyp(cx);
        self.project.update(cx, |p, cx| p.archetypes_from_ydrs(ytyp, cx));
    }

    fn save_current_ytyp(&mut self, as_new: bool, cx: &mut Context<Self>) {
        self.sync_assets(cx);
        let Some(ix) = self.current_ytyp_item(cx) else { return };
        self.project.update(
            cx,
            |p, cx| {
                if as_new { p.save_ytyp_as(ix, cx) } else { p.save_ytyp(ix, cx) }
            },
        );
    }

    fn save_all(&mut self, cx: &mut Context<Self>) {
        self.sync_assets(cx);
        let dir = self
            .project
            .read(cx)
            .project
            .as_ref()
            .and_then(|p| p.folder().map(|f| f.to_path_buf()));
        if let Some(dir) = dir {
            self.viewport.update(cx, |v, cx| v.save(dir, cx));
        }
        self.project.update(cx, |p, cx| p.save_all(cx));
    }

    /// Hands the opened game to the project, for names and structure infos.
    fn sync_assets(&self, cx: &mut App) {
        let now = self.viewport.read(cx).assets();
        let same = match (&now, &self.project.read(cx).assets) {
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(&a.fs, &b.fs),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.project.update(cx, |p, _| p.assets = now);
        }
    }

    fn item(
        &self,
        label: &'static str,
        f: impl Fn(&mut ProjectView, &mut Context<ProjectView>) + 'static,
        cx: &Context<Self>,
    ) -> MenuItem {
        let w = cx.entity().downgrade();
        MenuItem::new(label, move |_: &mut Window, cx: &mut App| {
            w.update(cx, |this, cx| f(this, cx)).ok();
        })
    }

    fn proj(
        &self,
        label: &'static str,
        f: impl Fn(&mut ProjectState, &mut Context<ProjectState>) + 'static,
        cx: &Context<Self>,
    ) -> MenuItem {
        let p = self.project.clone();
        self.item(label, move |_, cx| p.update(cx, |p, cx| f(p, cx)), cx)
    }

    fn off(label: &'static str) -> MenuItem {
        MenuItem { enabled: false, ..MenuItem::new(label, |_, _| {}) }
    }

    fn menu_button(
        &self,
        id: &'static str,
        label: &'static str,
        items: impl FnOnce(&Self, &Context<Self>) -> Vec<MenuItem>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.open == Some(id);
        let mut el = div()
            .id(id)
            .h(t.s(24.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(t.radius_small)
            .text_size(t.ui_size)
            .cursor_pointer()
            .when(open, |el| el.bg(t.selected).text_color(t.text))
            .when(!open, |el| {
                el.text_color(t.text_muted).hover(|s| s.bg(t.hover).text_color(t.text))
            })
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open = if this.open == Some(id) { None } else { Some(id) };
                cx.notify();
            }));
        if open {
            let w = cx.entity().downgrade();
            el = el.child(menu(
                gpui::ElementId::Name(format!("pmenu-{id}").into()),
                items(self, cx),
                220.,
                move |_, cx| {
                    w.update(cx, |this, cx| {
                        this.open = None;
                        cx.notify();
                    })
                    .ok();
                },
                t,
            ));
        }
        el.into_any_element()
    }

    fn tool_menu(
        &self,
        id: &'static str,
        which: Icon,
        tip: &'static str,
        items: impl FnOnce(&Self, &Context<Self>) -> Vec<MenuItem>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.open == Some(id);
        let mut el = tool(id, which, open, true, true, t)
            .when(!open, |el| el.tooltip(move |_, cx| Tooltip::view(tip, cx)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open = if this.open == Some(id) { None } else { Some(id) };
                cx.notify();
            }));
        if open {
            let w = cx.entity().downgrade();
            el = el.child(menu(
                gpui::ElementId::Name(format!("ptool-{id}").into()),
                items(self, cx),
                200.,
                move |_, cx| {
                    w.update(cx, |this, cx| {
                        this.open = None;
                        cx.notify();
                    })
                    .ok();
                },
                t,
            ));
        }
        el.into_any_element()
    }

    fn new_items(&self, cx: &Context<Self>) -> Vec<MenuItem> {
        let mut items = vec![self.proj("New Project", |p, cx| p.new_project(cx), cx)];
        for (label, kind) in [
            ("New Ymap File", FileKind::Ymap),
            ("New Ytyp File", FileKind::Ytyp),
            ("New Ybn File", FileKind::Ybn),
            ("New Ynd File", FileKind::Ynd),
            ("New Ynv File", FileKind::Ynv),
            ("New Trains File", FileKind::Trains),
            ("New Scenario File", FileKind::Scenario),
            ("New Audio Dat File", FileKind::AudioRel),
        ] {
            items.push(self.proj(label, move |p, cx| p.new_file(kind, cx), cx));
        }
        items
    }

    fn open_items(&self, cx: &Context<Self>) -> Vec<MenuItem> {
        vec![
            self.proj("Open Project…", |p, cx| p.open_project(cx), cx),
            self.proj("Open Files…", |p, cx| p.open_files(cx), cx),
            self.proj("Open Folder…", |p, cx| p.open_folder(cx), cx),
        ]
    }

    fn menu_bar(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let has = self.project.read(cx).project.is_some();
        let has_sel = self.project.read(cx).selected.is_some();
        let vp = self.viewport.read(cx);
        let (can_undo, can_redo) = (vp.can_undo(), vp.can_redo());
        let (map, items_on, flags, extents, indexes) = (
            self.render_map,
            self.render_items,
            self.auto_flags,
            self.auto_extents,
            self.entity_indexes,
        );
        let explorer = self.explorer;
        let ytyp_item = self.current_ytyp_item(cx).is_some();
        let has_arch = self.current_archetype().is_some();
        div()
            .flex_none()
            .h(t.s(30.))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(2.))
            .bg(t.base)
            .child(self.menu_button(
                "file",
                "File",
                move |this, cx| {
                    let mut v = this.new_items(cx);
                    v.push(MenuItem::separator());
                    v.extend(this.open_items(cx));
                    v.push(MenuItem::separator());
                    let mut close = this.proj("Close Project", |p, cx| p.close_project(cx), cx);
                    close.enabled = has;
                    v.push(close);
                    v.push(MenuItem::separator());
                    let mut save =
                        this.proj("Save Project", |p, cx| p.save_project(cx), cx).detail("Ctrl+S");
                    save.enabled = has;
                    let mut save_as =
                        this.proj("Save Project As…", |p, cx| p.save_project_as(cx), cx);
                    save_as.enabled = has;
                    v.push(save);
                    v.push(save_as);
                    let mut item =
                        this.item("Save Item", |this, cx| this.save_current_ytyp(false, cx), cx);
                    item.enabled = ytyp_item;
                    let mut item_as =
                        this.item("Save Item As…", |this, cx| this.save_current_ytyp(true, cx), cx);
                    item_as.enabled = ytyp_item;
                    v.push(item);
                    v.push(item_as);
                    let mut all = this.item("Save All", |this, cx| this.save_all(cx), cx);
                    all.enabled = has;
                    v.push(all);
                    v
                },
                t,
                cx,
            ))
            .child(self.menu_button(
                "edit",
                "Edit",
                move |this, cx| {
                    let vp = this.viewport.clone();
                    let vp2 = this.viewport.clone();
                    let mut undo = this
                        .item("Undo", move |_, cx| vp.update(cx, |v, cx| v.undo(1, cx)), cx)
                        .detail("Ctrl+Z");
                    undo.enabled = can_undo;
                    let mut redo = this
                        .item("Redo", move |_, cx| vp2.update(cx, |v, cx| v.redo(1, cx)), cx)
                        .detail("Ctrl+Y");
                    redo.enabled = can_redo;
                    let mut delete =
                        this.proj("Remove Item from Project", |p, cx| p.remove_selected(cx), cx);
                    delete.enabled = has_sel;
                    vec![
                        undo,
                        redo,
                        MenuItem::separator(),
                        Self::off("Cut Item"),
                        Self::off("Copy Item"),
                        Self::off("Paste Item"),
                        Self::off("Clone Item"),
                        delete,
                    ]
                },
                t,
                cx,
            ))
            .child(self.menu_button(
                "view",
                "View",
                move |this, cx| {
                    vec![
                        this.item(
                            "Project Explorer",
                            |this, cx| {
                                this.explorer = !this.explorer;
                                cx.notify();
                            },
                            cx,
                        )
                        .checked(explorer),
                    ]
                },
                t,
                cx,
            ))
            .child(self.menu_button(
                "ytyp",
                "Ytyp",
                move |this, cx| {
                    let mut delete =
                        this.item("Delete Archetype", |this, cx| this.delete_archetype(cx), cx);
                    delete.enabled = has_arch;
                    let mut save =
                        this.item("Save Ytyp", |this, cx| this.save_current_ytyp(false, cx), cx);
                    save.enabled = ytyp_item;
                    let mut save_as =
                        this.item("Save Ytyp As…", |this, cx| this.save_current_ytyp(true, cx), cx);
                    save_as.enabled = ytyp_item;
                    vec![
                        this.proj("New Ytyp File", |p, cx| p.new_file(FileKind::Ytyp, cx), cx),
                        this.proj("Open Ytyp File…", |p, cx| p.open_files(cx), cx),
                        MenuItem::separator(),
                        this.item("New Archetype", |this, cx| this.add_archetype(cx), cx),
                        this.item(
                            "New Archetypes from YDR…",
                            |this, cx| this.archetypes_from_ydrs(cx),
                            cx,
                        ),
                        delete,
                        MenuItem::separator(),
                        save,
                        save_as,
                    ]
                },
                t,
                cx,
            ))
            .child(self.menu_button(
                "tools",
                "Tools",
                |_, _| {
                    vec![
                        Self::off("Manifest Generator…"),
                        Self::off("LOD Lights Generator…"),
                        Self::off("Nav Mesh Generator…"),
                        Self::off("Import Menyoo XML…"),
                    ]
                },
                t,
                cx,
            ))
            .child(self.menu_button(
                "options",
                "Options",
                move |this, cx| {
                    vec![
                        this.item(
                            "Render GTAV Map",
                            |this, cx| {
                                this.render_map ^= true;
                                cx.notify();
                            },
                            cx,
                        )
                        .checked(map),
                        this.item(
                            "Render Project Items",
                            |this, cx| {
                                this.render_items ^= true;
                                cx.notify();
                            },
                            cx,
                        )
                        .checked(items_on),
                        MenuItem::separator(),
                        this.item(
                            "Auto Calculate Ymap Flags",
                            |this, cx| {
                                this.auto_flags ^= true;
                                cx.notify();
                            },
                            cx,
                        )
                        .checked(flags),
                        this.item(
                            "Auto Calculate Ymap Extents",
                            |this, cx| {
                                this.auto_extents ^= true;
                                cx.notify();
                            },
                            cx,
                        )
                        .checked(extents),
                        MenuItem::separator(),
                        this.item(
                            "Display Entity Indexes",
                            |this, cx| {
                                this.entity_indexes ^= true;
                                cx.notify();
                            },
                            cx,
                        )
                        .checked(indexes),
                    ]
                },
                t,
                cx,
            ))
            .child(tool_separator(t))
            .child(self.tool_menu(
                "p-new",
                Icon::FilePlus,
                "New",
                |this, cx| this.new_items(cx),
                t,
                cx,
            ))
            .child(self.tool_menu(
                "p-open",
                Icon::Folder,
                "Open",
                |this, cx| this.open_items(cx),
                t,
                cx,
            ))
            .child(
                tool("p-save", Icon::Save, false, false, has, t)
                    .tooltip(|_, cx| Tooltip::view("Save", cx))
                    .when(has, |el| {
                        // The current ytyp when one is open, else the project, as CodeWalker's
                        // Save saves the current item.
                        el.on_click(cx.listener(|this, _, _, cx| {
                            if this.current_ytyp_item(cx).is_some() {
                                this.save_current_ytyp(false, cx);
                            } else {
                                this.project.update(cx, |p, cx| p.save_project(cx));
                            }
                        }))
                    }),
            )
            .child(
                tool("p-save-all", Icon::SaveAll, false, false, has, t)
                    .tooltip(|_, cx| Tooltip::view("Save All", cx))
                    .when(has, |el| el.on_click(cx.listener(|this, _, _, cx| this.save_all(cx)))),
            )
            .into_any_element()
    }

    /// The explorer's rows, top to bottom: the project, then each FiveM resource with its
    /// kinds, files and the archetypes of open ytyp files, then the files in no resource. With
    /// no resources, the kinds sit under the project as in CodeWalker. Only indices, so it is
    /// cheap for projects of thousands.
    fn tree_rows(&self, cx: &App) -> Vec<TreeRow> {
        let ps = self.project.read(cx);
        let Some(p) = &ps.project else { return Vec::new() };
        let filter = self.filter.read(cx).text().trim().to_ascii_lowercase();
        let filtering = !filter.is_empty();
        // Each resource's files by kind, resources by label, then the files in none.
        type Kinds = [Vec<usize>; FileKind::ALL.len()];
        let mut groups: Vec<(Option<&Arc<Resource>>, Kinds)> = Vec::new();
        let mut at: HashMap<u64, usize> = HashMap::new();
        let mut label_hit: HashMap<u64, bool> = HashMap::new();
        for (ix, item) in p.items.iter().enumerate() {
            let res = ps.resource(ix);
            let key = res.map_or(LOOSE, |r| r.key);
            if filtering {
                let hit = *label_hit.entry(key).or_insert_with(|| {
                    res.is_some_and(|r| r.label().to_ascii_lowercase().contains(&filter))
                });
                let name = item.stored.rsplit(['\\', '/']).next().unwrap_or(&item.stored);
                if !hit && !name.to_ascii_lowercase().contains(&filter) {
                    continue;
                }
            }
            let g = *at.entry(key).or_insert_with(|| {
                groups.push((res, Default::default()));
                groups.len() - 1
            });
            groups[g].1[item.kind as usize].push(ix);
        }
        groups.sort_by_cached_key(|(r, _)| {
            r.map_or((1, String::new()), |r| (0, r.label().to_ascii_lowercase()))
        });
        let resources = groups.iter().filter(|g| g.0.is_some()).count();
        let mut rows = vec![TreeRow::Root];
        for (res, kinds) in &groups {
            let key = res.map_or(LOOSE, |r| r.key);
            let n: usize = kinds.iter().map(Vec::len).sum();
            // Without resources the kinds sit at the top, as CodeWalker shows them.
            let depth = if resources == 0 {
                1
            } else {
                let open = filtering
                    || self.res_open.get(&key).copied().unwrap_or(resources <= 3 || key == LOOSE);
                let first = kinds.iter().flatten().copied().min().unwrap_or(0);
                rows.push(match res {
                    Some(_) => TreeRow::Resource(first, key, n, open),
                    None => TreeRow::Loose(n, open),
                });
                if !open {
                    continue;
                }
                2
            };
            for kind in FileKind::ALL {
                let items = &kinds[kind as usize];
                if items.is_empty() {
                    continue;
                }
                let open = filtering || !self.collapsed.contains(&(key, kind));
                rows.push(TreeRow::Group(key, kind, items.len(), open, depth));
                if !open {
                    continue;
                }
                for &ix in items {
                    rows.push(TreeRow::Item(ix, depth + 1));
                    let Some(y) = ps.ytyps.get(&ix) else { continue };
                    if self.collapsed_ytyps.contains(&y.id) {
                        continue;
                    }
                    rows.extend(
                        y.archetypes.iter().map(|a| TreeRow::Arch(ix, y.id, a.id, depth + 2)),
                    );
                }
            }
        }
        rows
    }

    /// One explorer row, made only while it is on screen.
    fn tree_row(&self, row: TreeRow, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ps = self.project.read(cx);
        let doc = self.docs.get(self.current).copied();
        match row {
            TreeRow::Root => tree_line(
                t,
                "proj-root".into(),
                0.,
                Icon::Collection,
                ps.title().into(),
                doc == Some(Doc::Project),
            )
            .on_click(cx.listener(|this, _, _, cx| this.show_doc(Doc::Project, cx)))
            .into_any_element(),
            TreeRow::Resource(first, key, n, open) => {
                let Some(r) = ps.resource(first) else { return div().into_any_element() };
                let editing = self
                    .editing_item(cx)
                    .is_some_and(|i| ps.resource(i).is_some_and(|e| e.key == key));
                let label = format!("{} ({n})", r.name);
                let mut el = tree_line(
                    t,
                    format!("res-{key:x}").into(),
                    1.,
                    if open { Icon::ChevronDown } else { Icon::ChevronRight },
                    label.into(),
                    false,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.res_open.insert(key, !open);
                    cx.notify();
                }));
                if !r.category.is_empty() {
                    el = el.child(
                        div()
                            .flex_none()
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .child(r.category.clone()),
                    );
                }
                if editing {
                    el = el.child(icon(Icon::Pencil).size(px(11.)).ml_auto().text_color(t.accent));
                }
                el.tooltip({
                    let tip = format!("{}\n{}", r.label(), r.root.display());
                    move |_, cx| Tooltip::view(tip.clone(), cx)
                })
                .into_any_element()
            }
            TreeRow::Loose(n, open) => tree_line(
                t,
                "res-loose".into(),
                1.,
                if open { Icon::ChevronDown } else { Icon::ChevronRight },
                format!("Not in a resource ({n})").into(),
                false,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.res_open.insert(LOOSE, !open);
                cx.notify();
            }))
            .into_any_element(),
            TreeRow::Group(key, kind, n, open, depth) => tree_line(
                t,
                format!("grp-{key:x}-{}", kind.element()).into(),
                f32::from(depth),
                if open { Icon::ChevronDown } else { Icon::ChevronRight },
                format!("{} ({n})", kind.group()).into(),
                false,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.collapsed.remove(&(key, kind)) {
                    this.collapsed.insert((key, kind));
                }
                cx.notify();
            }))
            .into_any_element(),
            TreeRow::Item(ix, depth) => {
                let Some(item) = ps.project.as_ref().and_then(|p| p.items.get(ix)) else {
                    return div().into_any_element();
                };
                let name = item.stored.rsplit(['\\', '/']).next().unwrap_or(&item.stored);
                let label = if item.dirty { format!("{name}*") } else { name.to_string() };
                let ytyp = ps.ytyps.get(&ix);
                let editing = self.editing_item(cx) == Some(ix);
                let mut el = tree_line(
                    t,
                    format!("item-{ix}").into(),
                    f32::from(depth),
                    Icon::File,
                    label.into(),
                    ps.selected == Some(ix),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.show_doc(Doc::Item(ix), cx);
                }));
                if editing {
                    el = el.child(icon(Icon::Pencil).size(px(11.)).ml_auto().text_color(t.accent));
                }
                if let Some(y) = ytyp.filter(|y| !y.archetypes.is_empty()) {
                    let id = y.id;
                    let shut = self.collapsed_ytyps.contains(&id);
                    el = el.child(
                        div()
                            .id(("ytyp-fold", ix))
                            .ml_auto()
                            .flex_none()
                            .rounded(t.radius_small)
                            .hover(|s| s.bg(t.hover))
                            .child(
                                icon(if shut { Icon::ChevronRight } else { Icon::ChevronDown })
                                    .size(px(12.))
                                    .text_color(t.text_faint),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if !this.collapsed_ytyps.remove(&id) {
                                    this.collapsed_ytyps.insert(id);
                                }
                                cx.notify();
                            })),
                    );
                }
                el.into_any_element()
            }
            TreeRow::Arch(ix, ytyp, archetype, depth) => {
                let Some(a) = ps.ytyps.get(&ix).and_then(|y| y.get(archetype)) else {
                    return div().into_any_element();
                };
                let d = Doc::Archetype { ytyp, archetype };
                let name = archetype_label(ps, &a.fields);
                let label = if a.edited || a.source.is_none() { format!("{name}*") } else { name };
                tree_line(
                    t,
                    format!("arch-{archetype}").into(),
                    f32::from(depth),
                    Icon::Cube,
                    label.into(),
                    doc == Some(d),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.show_doc(d, cx)))
                .into_any_element()
            }
        }
    }

    /// A folder line kept at the top of the explorer. Clicking it scrolls to the folder.
    fn sticky_line(
        &self,
        row: TreeRow,
        ix: usize,
        level: usize,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ps = self.project.read(cx);
        let (which, label): (Icon, String) = match row {
            TreeRow::Resource(first, _, n, _) => (
                Icon::ChevronDown,
                ps.resource(first).map_or_else(String::new, |r| format!("{} ({n})", r.name)),
            ),
            TreeRow::Loose(n, _) => (Icon::ChevronDown, format!("Not in a resource ({n})")),
            TreeRow::Group(_, kind, n, ..) => {
                (Icon::ChevronDown, format!("{} ({n})", kind.group()))
            }
            TreeRow::Item(i, _) => (
                Icon::File,
                ps.project
                    .as_ref()
                    .and_then(|p| p.items.get(i))
                    .map(|item| {
                        item.stored.rsplit(['\\', '/']).next().unwrap_or(&item.stored).to_string()
                    })
                    .unwrap_or_default(),
            ),
            TreeRow::Root | TreeRow::Arch(..) => return div().into_any_element(),
        };
        tree_line(
            t,
            SharedString::from(format!("pe-sticky-{level}")),
            f32::from(row.depth()),
            which,
            label.into(),
            false,
        )
        .occlude()
        .tooltip(|_, cx| Tooltip::view("Scroll to this folder", cx))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.tree_scroll.scroll_to_item(ix, ScrollStrategy::Top);
            cx.notify();
        }))
        .into_any_element()
    }

    /// The strip over the explorer naming what the world view is editing: the entity or
    /// item, its FiveM resource and its file inside it. Clicking it shows the file.
    fn editing_strip(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let e = self.editing.as_ref()?;
        let ps = self.project.read(cx);
        let item = e.path.as_deref().and_then(|p| ps.item_at(p));
        let res = item.and_then(|i| ps.resource(i));
        let (place, file) = match (res, &e.path) {
            (Some(r), Some(path)) => (r.label(), r.inner(path)),
            (None, Some(path)) if item.is_some() => {
                ("Project file".into(), path.display().to_string())
            }
            _ if e.file.is_empty() => ("Game".into(), String::new()),
            _ => ("Game files".into(), e.file.clone()),
        };
        let path = e.path.clone().filter(|_| item.is_some());
        let line = |text: String, color| {
            div().min_w_0().truncate().text_size(t.small_size).text_color(color).child(text)
        };
        Some(
            div()
                .id("pe-editing")
                .flex_none()
                .px(px(10.))
                .py(px(6.))
                .flex()
                .flex_col()
                .gap(px(1.))
                .border_b_1()
                .border_color(t.border)
                .bg(t.base)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(Icon::Pencil).size(px(12.)).text_color(t.accent))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(t.ui_size)
                                .text_color(t.text)
                                .child(e.what.clone()),
                        ),
                )
                .child(line(place, t.text_muted))
                .when(!file.is_empty(), |el| el.child(line(file, t.text_faint)))
                .when_some(path, |el, path| {
                    el.cursor_pointer()
                        .hover(|s| s.bg(t.hover))
                        .tooltip(|_, cx| Tooltip::view("Show this file in the project", cx))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.project.update(cx, |p, cx| p.reveal(&path, cx));
                        }))
                })
                .into_any_element(),
        )
    }

    fn explorer(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let has_project = self.project.read(cx).project.is_some();
        let many = self.project.read(cx).project.as_ref().is_some_and(|p| p.items.len() > 8);
        let tree = if has_project {
            // Drawn as a virtual list: a FiveM resources folder brings thousands of files and
            // archetypes, and only the rows on screen are made each frame.
            let tree = std::rc::Rc::new(Tree::new(self.tree_rows(cx)));
            let tt = t.clone();
            let rows = tree.clone();
            let list = uniform_list(
                "pe-tree",
                tree.rows.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range.map(|i| this.tree_row(rows.rows[i], &tt, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.tree_scroll)
            .size_full()
            .py(px(TREE_PAD));
            // The folders the top row is in, laid over the list. Scrolling the list redraws
            // this view, so they follow the scroll as it is now.
            let scroll = (-f32::from(self.tree_scroll.0.borrow().base_handle.offset().y)).max(0.);
            let h = f32::from(t.list_row);
            let lines = tree.sticky(scroll, h);
            let last = lines.len().saturating_sub(1);
            let mut overlay = div().absolute().top_0().left_0().right_0();
            // Drawn deepest first, so a line pushed up slides under the one above it.
            for (level, &(row, y)) in lines.iter().enumerate().rev() {
                let line = self.sticky_line(tree.rows[row as usize], row as usize, level, t, cx);
                overlay = overlay.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(y))
                        .h(t.list_row)
                        .flex()
                        .items_center()
                        .bg(t.sidebar)
                        .when(level == last, |el| el.border_b_1().border_color(t.border))
                        .child(div().flex_1().min_w_0().child(line)),
                );
            }
            div()
                .relative()
                .size_full()
                .child(list)
                .when(!lines.is_empty(), |el| el.child(overlay))
                .into_any_element()
        } else {
            div()
                .px(px(12.))
                .py(px(8.))
                .child(hint("No project is open. Use File, New or Open.", t))
                .into_any_element()
        };
        div()
            .flex_none()
            .w(t.s(self.tree_width(cx)))
            .h_full()
            .flex()
            .flex_col()
            .bg(t.sidebar)
            .border_r_1()
            .border_color(t.border)
            .child(
                div()
                    .flex_none()
                    .h(t.s(30.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(t.border)
                    .text_size(t.small_size)
                    .text_color(t.text_faint)
                    .child(t.header_text("Project Explorer"))
                    .child(tool("pe-close", Icon::Close, false, false, true, t).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.explorer = false;
                            cx.notify();
                        }),
                    )),
            )
            .children(self.editing_strip(t, cx))
            .when(many, |el| {
                el.child(div().flex_none().px(px(6.)).pt(px(6.)).child(field(
                    &self.filter,
                    t,
                    window,
                    cx,
                )))
            })
            .child(div().flex_1().min_h_0().child(tree))
            .into_any_element()
    }

    /// The lip left on the window's edge while the project explorer is closed: a press on it,
    /// or a pull to the right, brings the explorer back.
    fn explorer_lip(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("pe-lip")
            .group("pe-lip")
            .flex_none()
            .w(px(12.))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .bg(t.sidebar)
            .border_r_1()
            .border_color(t.border)
            .cursor_pointer()
            .hover(|s| s.bg(t.hover))
            .tooltip(|_, cx| Tooltip::view("Show the project explorer", cx))
            .child(
                div()
                    .mt(px(8.))
                    .w(px(4.))
                    .h(px(40.))
                    .rounded_full()
                    .bg(t.border)
                    .group_hover("pe-lip", |s| s.bg(t.accent)),
            )
            .child(
                icon(Icon::ChevronRight)
                    .mt(px(4.))
                    .size(px(11.))
                    .text_color(t.text_faint)
                    .group_hover("pe-lip", |s| s.text_color(t.text)),
            )
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.explorer = true;
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    fn welcome(&self, t: &Theme) -> AnyElement {
        div()
            .p(px(24.))
            .max_w(px(640.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().text_size(t.s(16.)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text).child("Welcome to the Project window"))
            .child(div().text_color(t.text_muted).child("This window is the starting point for modding. It holds the files of a map mod: map files, archetype definitions, collisions, paths, nav meshes, train tracks, scenarios, audio data, models and textures."))
            .child(div().text_color(t.text_muted).child("To get started, create a new project or open an existing one from the File menu. Projects are CodeWalker .cwproj files, so either app opens them."))
            .child(div().text_color(t.text_muted).child("Items edited in the world view have their map files added to the project when saved. The selected item's properties are edited on the world view's Selection tab."))
            .into_any_element()
    }

    fn project_doc(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ps = self.project.read(cx);
        let Some(p) = &ps.project else { return div().into_any_element() };
        let counts: Vec<String> = FileKind::ALL
            .iter()
            .filter_map(|k| {
                let n = p.items.iter().filter(|i| i.kind == *k).count();
                (n > 0).then(|| format!("{} {}", n, k.group().to_lowercase()))
            })
            .collect();
        let path =
            p.path.as_ref().map_or_else(|| "Not saved yet".into(), |p| p.display().to_string());
        div()
            .p(px(16.))
            .max_w(px(640.))
            .flex()
            .flex_col()
            .child(caption("Project", t))
            .child(labelled("Name", field(&self.name, t, window, cx), t))
            .child(labelled("New map file", field(&self.map_name, t, window, cx), t))
            .child(hint(
                "The .ymap that new entities and items are saved to. Press Enter to apply; blank is new_map.",
                t,
            ))
            .child(info_line("File", path, t))
            .child(info_line("Version", p.version.to_string(), t))
            .child(info_line(
                "Contents",
                if counts.is_empty() { "No files".into() } else { counts.join(", ") },
                t,
            ))
            .child(
                div()
                    .pt(px(10.))
                    .flex()
                    .gap(px(6.))
                    .child(button("pd-save", "Save Project", ButtonStyle::Primary, t).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.project.update(cx, |p, cx| p.save_project(cx))
                        }),
                    ))
                    .child(button("pd-save-as", "Save As…", ButtonStyle::Secondary, t).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.project.update(cx, |p, cx| p.save_project_as(cx))
                        }),
                    ))
                    .child(button("pd-add", "Add Files…", ButtonStyle::Secondary, t).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.project.update(cx, |p, cx| p.open_files(cx))
                        }),
                    )),
            )
            .into_any_element()
    }

    fn item_doc(&self, ix: usize, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ps = self.project.read(cx);
        let Some(p) = &ps.project else { return div().into_any_element() };
        let Some(item) = p.items.get(ix) else { return div().into_any_element() };
        let full = p.full_path(item);
        let meta = std::fs::metadata(&full).ok();
        let size = meta
            .as_ref()
            .map_or_else(|| "Not on disk yet".into(), |m| crate::ui::widgets::human_size(m.len()));
        let folder = full.parent().map(|f| f.to_path_buf());
        let res = ps.resource(ix).cloned();
        div()
            .p(px(16.))
            .max_w(px(640.))
            .flex()
            .flex_col()
            .child(caption(kind_title(item.kind), t))
            .when_some(res.as_ref(), |el, r| {
                el.child(info_line("Resource", r.name.clone(), t))
                    .when(!r.category.is_empty(), |el| {
                        el.child(info_line("Category", r.category.clone(), t))
                    })
                    .child(info_line("In resource", r.inner(&full), t))
                    .child(info_line("Manifest", r.manifest, t))
            })
            .child(info_line("Stored as", item.stored.clone(), t))
            .child(info_line("Full path", full.display().to_string(), t))
            .child(info_line("Size", size, t))
            .child(info_line("State", if item.dirty { "Unsaved" } else { "Saved" }, t))
            .when(item.kind != FileKind::Ytyp, |el| el.child(hint(editor_note(item.kind), t)))
            .when(item.kind == FileKind::Ytyp, |el| el.child(self.ytyp_section(ix, t, cx)))
            .when(item.kind == FileKind::Meta, |el| {
                let page = match self.metas.get(&full) {
                    Some(super::meta::MetaState::Ready(info)) => {
                        super::meta::section(info, &full, t)
                    }
                    _ => hint("Reading and checking the file…", t).into_any_element(),
                };
                let key = full.clone();
                el.child(page).child(div().pt(px(6.)).child(
                    button("pm-recheck", "Check again", ButtonStyle::Secondary, t).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.metas.remove(&key);
                            cx.notify();
                        }),
                    ),
                ))
            })
            .child(
                div()
                    .pt(px(10.))
                    .flex()
                    .gap(px(6.))
                    .when_some(folder, |el, folder| {
                        el.child(
                            button("pi-show", "Show in folder", ButtonStyle::Secondary, t)
                                .on_click(move |_, _, cx| cx.open_with_system(&folder)),
                        )
                    })
                    .when_some(res.map(|r| r.root.clone()), |el, root| {
                        el.child(
                            button("pi-res", "Open resource folder", ButtonStyle::Secondary, t)
                                .on_click(move |_, _, cx| cx.open_with_system(&root)),
                        )
                    })
                    .child(
                        button("pi-remove", "Remove from Project", ButtonStyle::Danger, t)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.project.update(cx, |p, cx| {
                                    p.selected = Some(ix);
                                    p.remove_selected(cx);
                                });
                            })),
                    ),
            )
            .into_any_element()
    }

    /// The ytyp part of a ytyp item's document, as CodeWalker's ytyp panel.
    fn ytyp_section(&self, ix: usize, t: &Theme, cx: &Context<Self>) -> AnyElement {
        let ps = self.project.read(cx);
        let Some(y) = ps.ytyps.get(&ix) else {
            let text = ps.ytyp_errors.get(&ix).map_or_else(
                || "Reading the file…".to_string(),
                |e| format!("Could not read it: {e}"),
            );
            return div().child(hint(text, t)).into_any_element();
        };
        let name = ytyp::hash_text(y.name, ps.name_of(y.name).as_deref());
        let counts = [ArchetypeKind::Base, ArchetypeKind::Time, ArchetypeKind::Mlo]
            .map(|k| (ytyp::kind_text(k), y.archetypes.iter().filter(|a| a.kind == k).count()));
        let mut list = div().flex().flex_col().py(px(4.));
        for a in y.archetypes.iter().take(200) {
            let d = Doc::Archetype { ytyp: y.id, archetype: a.id };
            list = list.child(
                div()
                    .id(("ytyp-arch", a.id as usize))
                    .h(t.list_row)
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(t.radius_small)
                    .cursor_pointer()
                    .text_size(t.ui_size)
                    .text_color(t.text_muted)
                    .hover(|s| s.bg(t.hover).text_color(t.text))
                    .child(icon(Icon::Cube).size(px(12.)))
                    .child(div().min_w_0().truncate().child(archetype_label(ps, &a.fields)))
                    .on_click(cx.listener(move |this, _, _, cx| this.show_doc(d, cx))),
            );
        }
        let saving = y.saving;
        div()
            .flex()
            .flex_col()
            .child(caption("Ytyp", t))
            .child(info_line("Name", name, t))
            .child(info_line(
                "Archetypes",
                counts
                    .iter()
                    .filter(|(_, n)| *n > 0)
                    .map(|(k, n)| format!("{n} {k}"))
                    .collect::<Vec<_>>()
                    .join(", ")
                    .if_empty("None"),
                t,
            ))
            .when(saving, |el| el.child(hint("Saving…", t)))
            .child(
                div()
                    .pt(px(10.))
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        button("py-add", "New Archetype", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.add_archetype(cx))),
                    )
                    .child(
                        button("py-ydr", "New Archetypes from YDR…", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.archetypes_from_ydrs(cx))),
                    )
                    .child(
                        button("py-save", "Save Ytyp", ButtonStyle::Primary, t).on_click(
                            cx.listener(|this, _, _, cx| this.save_current_ytyp(false, cx)),
                        ),
                    )
                    .child(
                        button("py-save-as", "Save Ytyp As…", ButtonStyle::Secondary, t).on_click(
                            cx.listener(|this, _, _, cx| this.save_current_ytyp(true, cx)),
                        ),
                    ),
            )
            .child(caption("Archetypes", t))
            .child(list)
            .when(y.archetypes.len() > 200, |el| {
                el.child(hint(format!("And {} more in the explorer", y.archetypes.len() - 200), t))
            })
            .into_any_element()
    }

    /// CodeWalker's archetype panel.
    fn archetype_doc(
        &self,
        ytyp_id: u64,
        arch: u64,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ps = self.project.read(cx);
        let Some((ix, y)) = ps.ytyp(ytyp_id) else { return div().into_any_element() };
        let Some(a) = y.get(arch) else { return div().into_any_element() };
        let file = ps
            .project
            .as_ref()
            .and_then(|p| p.items.get(ix))
            .map(|i| i.stored.clone())
            .unwrap_or_default();
        let (kind, asset_type, state) = (
            ytyp::kind_text(a.kind),
            a.fields.asset_type,
            match (a.source, a.edited) {
                (None, _) => "New, unsaved",
                (_, true) => "Edited, unsaved",
                _ => "Saved",
            },
        );
        let input = |k: ArchField| self.arch_inputs.get(&k).cloned();
        let mut body = div()
            .p(px(16.))
            .max_w(px(640.))
            .flex()
            .flex_col()
            .child(caption("Archetype", t))
            .child(info_line("Ytyp", file, t))
            .child(info_line("Type", kind, t))
            .child(info_line("State", state, t));
        let groups: [(&'static str, &[ArchField]); 3] = [
            (
                "Names",
                &[
                    ArchField::Name,
                    ArchField::AssetName,
                    ArchField::TextureDict,
                    ArchField::DrawableDict,
                    ArchField::PhysicsDict,
                    ArchField::ClipDict,
                ],
            ),
            (
                "Properties",
                &[
                    ArchField::LodDist,
                    ArchField::HdTextureDist,
                    ArchField::Flags,
                    ArchField::SpecialAttribute,
                ],
            ),
            (
                "Bounds",
                &[ArchField::BbMin, ArchField::BbMax, ArchField::BsCentre, ArchField::BsRadius],
            ),
        ];
        for (title, fields) in groups {
            body = body.child(caption(title, t));
            for k in fields {
                if let Some(i) = input(*k) {
                    body = body.child(labelled(k.label(), field(&i, t, window, cx), t));
                }
            }
            if title == "Properties" {
                body = body.child(labelled(
                    "Asset type",
                    self.asset_type_select(asset_type, t, cx),
                    t,
                ));
            }
        }
        body.child(hint(
            "Names take text, which is hashed, or a hash as a number (0x for hex). Vectors are three numbers. Changes apply as you type; save the ytyp to write them.",
            t,
        ))
        .child(
            div()
                .pt(px(10.))
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .child(button("pa-save", "Save Ytyp", ButtonStyle::Primary, t).on_click(
                    cx.listener(|this, _, _, cx| this.save_current_ytyp(false, cx)),
                ))
                .child(button("pa-copy", "New Archetype (copy)", ButtonStyle::Secondary, t).on_click(
                    cx.listener(|this, _, _, cx| this.add_archetype(cx)),
                ))
                .child(button("pa-delete", "Delete Archetype", ButtonStyle::Danger, t).on_click(
                    cx.listener(|this, _, _, cx| this.delete_archetype(cx)),
                )),
        )
        .into_any_element()
    }

    fn asset_type_select(&self, current: i32, t: &Theme, cx: &Context<Self>) -> AnyElement {
        let id = "pa-asset-type";
        let open = self.open == Some(id);
        let mut el = select(id, ytyp::asset_type_text(current), t).on_click(cx.listener(
            move |this, _, _, cx| {
                this.open = if this.open == Some(id) { None } else { Some(id) };
                cx.notify();
            },
        ));
        if open {
            let items = ytyp::ASSET_TYPES
                .iter()
                .map(|(v, name)| {
                    let v = *v;
                    self.item(name, move |this, cx| this.set_asset_type(v, cx), cx)
                        .checked(v == current)
                })
                .collect();
            let w = cx.entity().downgrade();
            el = el.child(menu(
                "pa-asset-type-menu",
                items,
                240.,
                move |_, cx| {
                    w.update(cx, |this, cx| {
                        this.open = None;
                        cx.notify();
                    })
                    .ok();
                },
                t,
            ));
        }
        el.into_any_element()
    }

    /// A document's tab: the file or archetype, after its resource's name, since resources
    /// often ship files of one name.
    fn doc_label(&self, doc: Doc, cx: &App) -> String {
        let ps = self.project.read(cx);
        let within = |ix: usize, label: String| match ps.resource(ix) {
            Some(r) => format!("{} \u{203a} {label}", r.name),
            None => label,
        };
        match doc {
            Doc::Welcome => "Welcome".into(),
            Doc::Project => ps.title(),
            Doc::Item(i) => {
                ps.project.as_ref().and_then(|p| p.items.get(i)).map_or_else(String::new, |it| {
                    within(i, it.stored.rsplit(['\\', '/']).next().unwrap_or(&it.stored).into())
                })
            }
            Doc::Archetype { ytyp, archetype } => ps
                .ytyp(ytyp)
                .and_then(|(i, d)| Some((i, d.get(archetype)?)))
                .map_or_else(String::new, |(i, a)| within(i, archetype_label(ps, &a.fields))),
        }
    }
}

/// An archetype's name as the explorer shows it.
fn archetype_label(ps: &ProjectState, f: &athanor_formats::map_write::ArchetypeFields) -> String {
    match ytyp::hash_text(f.name, ps.name_of(f.name).as_deref()) {
        n if n.is_empty() => "(no name)".into(),
        n => n,
    }
}

trait IfEmpty {
    fn if_empty(self, or: &str) -> String;
}

impl IfEmpty for String {
    fn if_empty(self, or: &str) -> String {
        if self.is_empty() { or.to_string() } else { self }
    }
}

fn kind_title(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Ymap => "Ymap file",
        FileKind::Ytyp => "Ytyp file",
        FileKind::Ybn => "Ybn file",
        FileKind::Ynd => "Ynd file",
        FileKind::Ynv => "Ynv file",
        FileKind::Trains => "Trains file",
        FileKind::Scenario => "Scenario file",
        FileKind::AudioRel => "Audio data file",
        FileKind::Ydr => "Ydr file",
        FileKind::Ydd => "Ydd file",
        FileKind::Yft => "Yft file",
        FileKind::Ytd => "Ytd file",
        FileKind::Meta => "Data file",
    }
}

fn editor_note(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Ymap => {
            "Entities of this map are edited in the world view: select one there and use the Selection tab. Saving writes the map back over this file."
        }
        FileKind::Ydr | FileKind::Ydd | FileKind::Yft | FileKind::Ytd => {
            "The Viewer tab shows the file's models or textures."
        }
        FileKind::Meta => {
            "What the file defines and how it links up with the rest of the workspace is below; edit it in a text editor, and the FiveM page's Vehicles & weapons tab checks every pack at once."
        }
        _ => "An editor for this kind of file comes with its reader in the engine.",
    }
}

impl Render for ProjectView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.global::<Theme>().clone();
        self.sync_assets(cx);
        let labels: Vec<String> = self.docs.iter().map(|d| self.doc_label(*d, cx)).collect();
        let current = self.docs.get(self.current).copied().unwrap_or(Doc::Welcome);
        // Models and texture dictionaries fill the space with their viewer, unscrolled.
        let viewer = self.viewer_path(current, cx);
        if let Doc::Item(ix) = current
            && let Some(p) = self.meta_path(current, cx)
        {
            self.ensure_meta(p, ix, cx);
        }
        let full = match (current, viewer) {
            (Doc::Item(i), Some(path)) => Some(self.viewer_doc(i, path, &t, cx)),
            _ => None,
        };
        let doc = match current {
            _ if full.is_some() => div().into_any_element(),
            Doc::Welcome => self.welcome(&t),
            Doc::Project => self.project_doc(&t, window, cx),
            Doc::Item(i) => self.item_doc(i, &t, cx),
            Doc::Archetype { ytyp, archetype } => {
                self.archetype_doc(ytyp, archetype, &t, window, cx)
            }
        };
        let message = self.project.read(cx).message.clone();
        let mut strip = div()
            .flex_none()
            .flex()
            .items_end()
            .gap(px(2.))
            .px(px(6.))
            .bg(t.base)
            .border_b_1()
            .border_color(t.border);
        for (ix, label) in labels.into_iter().enumerate() {
            let active = ix == self.current;
            strip = strip.child(
                div()
                    .id(("doc-tab", ix))
                    .group("doc-tab")
                    .h(t.s(30.))
                    .pl(px(12.))
                    .pr(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(t.ui_size)
                    .cursor_pointer()
                    .border_b_2()
                    .when(active, |el| el.border_color(t.accent).text_color(t.text).bg(t.surface))
                    .when(!active, |el| {
                        el.border_color(gpui::transparent_black())
                            .text_color(t.text_muted)
                            .hover(|s| s.text_color(t.text))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.current = ix;
                        this.sync_inputs(false, cx);
                        cx.notify();
                    }))
                    .child(label)
                    .child(
                        div()
                            .id(("doc-close", ix))
                            .rounded(t.radius_small)
                            .hover(|s| s.bg(t.hover))
                            .child(icon(Icon::Close).size(px(11.)).text_color(t.text_muted))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_doc(ix, cx);
                            })),
                    ),
            );
        }
        div()
            .id("project")
            .size_full()
            .flex()
            .flex_col()
            .bg(t.surface)
            .child(self.menu_bar(&t, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .border_t_1()
                    .border_color(t.border)
                    .when(self.explorer, |el| {
                        let w = self.tree_width(cx);
                        el.child(self.explorer(&t, window, cx)).child(self.tree_grip(w, &t, cx))
                    })
                    .when(!self.explorer, |el| el.child(self.explorer_lip(&t, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(strip)
                            .map(|el| match full {
                                Some(v) => el.child(div().flex_1().min_h_0().child(v)),
                                None => el.child(
                                    div()
                                        .id("doc-body")
                                        .flex_1()
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .child(doc),
                                ),
                            })
                            .when_some(message, |el, m| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .px(px(12.))
                                        .py(px(6.))
                                        .border_t_1()
                                        .border_color(t.border)
                                        .text_size(t.small_size)
                                        .text_color(t.text_muted)
                                        .child(m),
                                )
                            }),
                    ),
            )
    }
}
