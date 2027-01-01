//! The FiveM page: an optional layer over the GTA V tools for server map work.
//!
//! - Workspace: a server's `resources` folder, opened as the project, with each resource
//!   switched on or off and placed in the load order, and the assets several resources stream
//!   under one name with the one that wins. Changes reload the world's project files.
//! - Manifest: a resource's `fxmanifest.lua` checked against its files, completed or written
//!   fresh.
//! - Budget: oversized streamed files, duplicate names, and textures without mips or not a
//!   power of two.
//! - Scan: one ymap name in two resources, archetypes defined twice, stacked entities.
//! - Vehicles & weapons: what each pack adds, and the links between its data files and models
//!   that fail in game (mod kit and siren id clashes, missing models, handling, archetypes).
//! - Map mods: vanilla entities removed by replacement ymaps (with the occlusion over them),
//!   interior instances' entity sets, and the interior proxy order file.
//! - Coordinates: the camera or selection as `vector3`/`vector4` Lua with its heading.
//! - Merge: several resources picked (by hand, by filter or by category) and merged into one
//!   new resource in load order, previewed as a dry run first.
//!
//! The heavy work (reading a folder of thousands of files, inflating textures, reading every
//! map file) runs on the background executor; the page shows what is running.

mod addons;

pub(crate) use addons::{check as check_packs, open_model};

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use athanor_fivem::workspace::{Conflict, OrderSource, Workspace};
use athanor_fivem::{Issue, Severity, budget, compress, coords, manifest, mapmod, merge, scan};
use athanor_theme::{Theme, theme};
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, FocusHandle, Focusable, Hsla, IntoElement,
    PathPromptOptions, Render, SharedString, Task, WeakEntity, Window, div, prelude::*, px,
};

use crate::project::ProjectState;
use crate::project::view::ProjectView;
use crate::state::AppState;
use crate::ui::form::{caption, checkbox, hint, labelled, tabs};
use crate::ui::icons::Icon;
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::viewport::{ViewportEvent, ViewportView, euler_deg};
use crate::ui::widgets::{
    ButtonStyle, Tooltip, button, empty_state, field, human_size, icon_button, segmented, thousands,
};

/// The most rows a list draws; the rest are counted.
const MAX_ROWS: usize = 1500;

/// The resource vanilla map edits are written into, inside the workspace.
const EDITS_RESOURCE: &str = "vanilla_edits";
/// The resource the interior proxy order file is written into.
const PROXY_RESOURCE: &str = "interior_proxies";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Workspace,
    Manifest,
    Budget,
    Scan,
    Addons,
    MapMods,
    Merge,
    Coordinates,
}

impl Tab {
    const ALL: [Tab; 8] = [
        Tab::Workspace,
        Tab::Manifest,
        Tab::Budget,
        Tab::Scan,
        Tab::Addons,
        Tab::MapMods,
        Tab::Merge,
        Tab::Coordinates,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Workspace => "Workspace",
            Self::Manifest => "Manifest",
            Self::Budget => "Budget",
            Self::Scan => "Scan",
            Self::Addons => "Vehicles & weapons",
            Self::MapMods => "Map mods",
            Self::Merge => "Merge",
            Self::Coordinates => "Coordinates",
        }
    }
}

/// Which conflicts the workspace shows.
/// What a texture fix does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fix {
    /// Work out what shrinking would do, in memory.
    Plan,
    /// Bring oversized files under budget.
    Shrink,
    /// Resize odd sides, add mips, optionally compress.
    Textures,
    /// Put the `.bak` originals back.
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KindFilter {
    All,
    Ymap,
    Ytyp,
    Ytd,
    Ydr,
}

impl KindFilter {
    fn keeps(self, kind: &str) -> bool {
        match self {
            Self::All => true,
            Self::Ymap => kind == "ymap",
            Self::Ytyp => kind == "ytyp",
            Self::Ytd => kind == "ytd",
            Self::Ydr => matches!(kind, "ydr" | "ydd" | "yft"),
        }
    }
}

/// A vanilla entity queued for removal.
#[derive(Debug, Clone)]
struct Removal {
    /// The map file's name, without extension.
    ymap: String,
    /// The file on disk when the entity comes from a resource's own map file (an earlier
    /// removal included); the game's file otherwise.
    source: Option<PathBuf>,
    index: usize,
    archetype: String,
    position: [f32; 3],
    bounds: mapmod::Bounds,
}

/// The interior instance being edited.
#[derive(Debug, Clone)]
struct MloEdit {
    ymap: String,
    /// The map file on disk when it is a resource's own; the game's otherwise.
    source: Option<PathBuf>,
    index: usize,
    archetype: String,
    group: u32,
    floor: u32,
    /// Each entity set: hash, name, entity count, on by default.
    sets: Vec<(u32, String, usize, bool)>,
}

pub struct FivemView {
    state: Entity<AppState>,
    project: Entity<ProjectState>,
    project_view: Entity<ProjectView>,
    viewport: Entity<ViewportView>,
    tab: Tab,
    ws: Option<Workspace>,
    /// What runs in the background.
    busy: Option<String>,
    note: Option<String>,
    picked: Option<usize>,
    filter: KindFilter,
    conflicts: Vec<Conflict>,
    issues: Option<(usize, Vec<Issue>)>,
    preview: Option<String>,
    /// Each resource's error and warning counts, after "Check all".
    all_issues: Vec<(usize, usize, usize)>,
    textures: bool,
    budget: Option<Vec<budget::Finding>>,
    /// What shrinking or fixing did to each file, by path.
    outcomes: HashMap<PathBuf, compress::Outcome>,
    /// Block-compress uncompressed textures when fixing textures.
    compress_raw: bool,
    /// Files with an original kept, found with the last check.
    backups: Vec<PathBuf>,
    /// What the quick check on opening found: manifest errors and warnings, oversized files,
    /// names streamed twice.
    summary: Option<(usize, usize, usize, usize)>,
    tolerance: u32,
    scan: Option<Vec<scan::Finding>>,
    /// The last vehicle and weapon pack check.
    addons: Option<Arc<addons::AddonReport>>,
    addon_filter: addons::AddonFilter,
    /// Show info-level findings.
    addon_notes: bool,
    /// Resources opened in the pack list.
    addon_open: HashSet<usize>,
    /// What the quick check found in vehicle and weapon packs: errors and warnings.
    addon_summary: Option<(usize, usize)>,
    removals: Vec<Removal>,
    occlusion: bool,
    mlo: Option<MloEdit>,
    proxies: Vec<(String, usize)>,
    proxy_start: Entity<TextInput>,
    decimals: usize,
    points: Vec<([f32; 3], f32)>,
    /// The resources picked for merging, by lowercase name, so a new order keeps them.
    merge_pick: HashSet<String>,
    merge_filter: Entity<TextInput>,
    merge_name: Entity<TextInput>,
    merge_scripts: bool,
    merge_replace: bool,
    /// Keep dependencies nothing in the workspace provides.
    merge_keep_deps: bool,
    /// Switch the sources off and start the merged resource in their place once written.
    merge_adopt: bool,
    /// The last dry run, or what was written.
    merge_plan: Option<merge::Plan>,
    merge_written: bool,
    task: Option<Task<()>>,
    /// The quick check after opening, apart from `task`, as opening starts it from `task`.
    check_task: Option<Task<()>>,
    focus: FocusHandle,
    _subs: Vec<gpui::Subscription>,
}

/// A listener for a widget callback without a `Context`: runs `f` on the view.
fn on_view<T: 'static>(
    view: WeakEntity<FivemView>,
    f: impl Fn(&mut FivemView, T, &mut Context<FivemView>) + 'static,
) -> impl Fn(T, &mut Window, &mut App) + 'static {
    move |v, _, cx| {
        let _ = view.update(cx, |this, cx| {
            f(this, v, cx);
            cx.notify();
        });
    }
}

fn severity_color(s: Severity, t: &Theme) -> Hsla {
    match s {
        Severity::Error => t.danger,
        Severity::Warning => t.warning,
        Severity::Info => t.text_faint,
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n as u64), if n == 1 { one } else { many })
}

impl FivemView {
    pub fn new(
        state: Entity<AppState>,
        project: Entity<ProjectState>,
        project_view: Entity<ProjectView>,
        viewport: Entity<ViewportView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let proxy_start = cx.new(|cx| {
            let mut i = TextInput::new("2000", cx);
            i.set_text("2000", cx);
            i
        });
        let merge_filter = cx.new(|cx| TextInput::new("Filter: name, [category] or gabz_*", cx));
        let merge_name = cx.new(|cx| TextInput::new("merged_mlos", cx));
        let mut subs = vec![cx.subscribe(&viewport, |this, _, e: &ViewportEvent, cx| {
            if *e == ViewportEvent::Selection && this.tab == Tab::Coordinates {
                cx.notify();
            }
        })];
        for input in [&merge_filter, &merge_name] {
            subs.push(cx.subscribe(input, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Changed) {
                    this.merge_plan = None;
                    cx.notify();
                }
            }));
        }
        Self {
            state,
            project,
            project_view,
            viewport: viewport.clone(),
            tab: Tab::Workspace,
            ws: None,
            busy: None,
            note: None,
            picked: None,
            filter: KindFilter::All,
            conflicts: Vec::new(),
            issues: None,
            preview: None,
            all_issues: Vec::new(),
            textures: true,
            budget: None,
            outcomes: HashMap::new(),
            compress_raw: false,
            backups: Vec::new(),
            summary: None,
            tolerance: 5,
            scan: None,
            addons: None,
            addon_filter: addons::AddonFilter::All,
            addon_notes: false,
            addon_open: HashSet::new(),
            addon_summary: None,
            removals: Vec::new(),
            occlusion: true,
            mlo: None,
            proxies: Vec::new(),
            proxy_start,
            decimals: 2,
            points: Vec::new(),
            merge_pick: HashSet::new(),
            merge_filter,
            merge_name,
            merge_scripts: false,
            merge_replace: false,
            merge_keep_deps: false,
            merge_adopt: true,
            merge_plan: None,
            merge_written: false,
            task: None,
            check_task: None,
            focus: cx.focus_handle(),
            // The coordinates follow the selection; the merge's inputs drop a stale preview.
            _subs: subs,
        }
    }

    /// One line for the status bar.
    pub fn status_line(&self) -> String {
        if let Some(b) = &self.busy {
            return format!("{b}…");
        }
        if let Some(n) = &self.note {
            return n.clone();
        }
        match &self.ws {
            Some(ws) => format!(
                "{}: {} of {} on, {}",
                ws.root.display(),
                ws.resources.iter().filter(|r| r.enabled).count(),
                plural(ws.resources.len(), "resource", "resources"),
                plural(self.conflicts.len(), "name overridden", "names overridden")
            ),
            None => "Open a server's resources folder to work on it as a FiveM workspace".into(),
        }
    }

    fn say(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.note = Some(text.into());
        cx.notify();
    }

    // Workspace.

    fn prompt_open(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open resources folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut dirs))) = rx.await else { return };
            let Some(dir) = dirs.pop() else { return };
            let _ = this.update(cx, |this, cx| this.open(dir, true, cx));
        })
        .detach();
    }

    /// Reads a resources folder in the background; with `add`, brings its files into the
    /// project too, so the world draws them.
    fn open(&mut self, dir: PathBuf, add: bool, cx: &mut Context<Self>) {
        self.busy = Some(format!("Reading {}", dir.display()));
        cx.notify();
        let d = dir.clone();
        let job = cx.background_executor().spawn(async move { Workspace::open(&d) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let ws = job.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                let in_project =
                    this.project.read(cx).project.as_ref().is_some_and(|p| {
                        p.items.iter().any(|i| p.full_path(i).starts_with(&ws.root))
                    });
                let src = match &ws.source {
                    OrderSource::Saved => "the saved order".to_string(),
                    OrderSource::Config(p) => format!("the order in {}", file_name(p)),
                    OrderSource::Folders => "folder order (no server.cfg beside it)".to_string(),
                };
                this.note = Some(format!(
                    "Opened {} in {src}",
                    plural(ws.resources.len(), "resource", "resources")
                ));
                this.set_workspace(ws, cx);
                this.quick_check(cx);
                if add && !in_project {
                    this.project.update(cx, |p, cx| p.add_folder_at(dir, cx));
                }
            });
        }));
    }

    fn set_workspace(&mut self, ws: Workspace, cx: &mut Context<Self>) {
        athanor_fivem::workspace::set_active(Some(&ws));
        self.conflicts = ws.conflicts();
        if self.picked.is_some_and(|p| p >= ws.resources.len()) {
            self.picked = None;
        }
        self.ws = Some(ws);
        self.budget = None;
        self.outcomes.clear();
        self.summary = None;
        self.scan = None;
        self.addons = None;
        self.addon_summary = None;
        self.addon_open.clear();
        self.all_issues.clear();
        if self.ws.as_ref().is_some_and(|w| w.resources.is_empty()) {
            self.note = Some(
                "No resources here: a resource is a folder holding fxmanifest.lua (or __resource.lua), with its streamed files in stream/. Open the server's resources folder, a [category] folder or one resource."
                    .into(),
            );
        }
        self.reload_world(cx);
        cx.notify();
    }

    /// Checks every manifest and every file's size right after opening (headers only, so it
    /// takes moments), and says what it found on this page and over the world view.
    fn quick_check(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.clone() else { return };
        let fs = self.viewport.read(cx).assets().map(|a| a.fs.clone());
        let job = cx.background_executor().spawn(async move {
            let packs = addons::check(&ws, fs.as_deref());
            use rayon::prelude::*;
            let issues: Vec<(usize, usize, usize)> = ws
                .resources
                .par_iter()
                .enumerate()
                .filter(|(_, r)| r.enabled)
                .map(|(i, r)| {
                    let v = manifest::validate(&r.root);
                    let e = v.iter().filter(|x| x.severity == Severity::Error).count();
                    let w = v.iter().filter(|x| x.severity == Severity::Warning).count();
                    (i, e, w)
                })
                .filter(|(_, e, w)| e + w > 0)
                .collect();
            let limits = budget::Limits { textures: false, audit: false, ..Default::default() };
            (issues, budget::check(&ws, &limits), packs)
        });
        self.check_task = Some(cx.spawn(async move |this, cx| {
            let (mut issues, found, packs) = job.await;
            issues.sort_by_key(|x| std::cmp::Reverse((x.1, x.2)));
            let _ = this.update(cx, |this, cx| {
                let errors = issues.iter().map(|x| x.1).sum();
                let warnings = issues.iter().map(|x| x.2).sum();
                let oversized = found.iter().filter(|f| f.kind == budget::Kind::Oversized).count();
                let dupes = found.iter().filter(|f| f.kind == budget::Kind::Duplicate).count();
                this.summary = Some((errors, warnings, oversized, dupes));
                let count = |s| packs.found.iter().filter(|f| f.severity == s).count();
                let pack_errors = count(Severity::Error);
                this.addon_summary = Some((pack_errors, count(Severity::Warning)));
                if this.addons.is_none() {
                    this.addons = Some(Arc::new(packs));
                }
                this.all_issues = issues;
                if this.budget.is_none() {
                    this.budget = Some(found);
                }
                if errors + oversized + pack_errors > 0 {
                    let msg = format!(
                        "FiveM workspace: {}, {}, {}; see the FiveM page",
                        plural(errors, "manifest error", "manifest errors"),
                        plural(oversized, "oversized file", "oversized files"),
                        plural(
                            pack_errors,
                            "vehicle or weapon pack error",
                            "vehicle or weapon pack errors"
                        )
                    );
                    this.viewport.update(cx, |v, cx| v.set_notice(msg, cx));
                }
                cx.notify();
            });
        }));
    }

    /// The quick check's findings as a banner, with buttons to the tabs that hold them.
    fn summary_banner(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (errors, warnings, oversized, dupes) = self.summary?;
        let (pack_errors, pack_warnings) = self.addon_summary.unwrap_or((0, 0));
        if errors + warnings + oversized + dupes + pack_errors + pack_warnings == 0 {
            return Some(
                div()
                    .mx(px(16.))
                    .mb(px(6.))
                    .text_size(t.small_size)
                    .text_color(t.success)
                    .child("Quick check: every manifest loads its files, every file is within budget and every vehicle and weapon pack links up.")
                    .into_any_element(),
            );
        }
        let color = if errors + oversized + pack_errors > 0 { t.danger } else { t.warning };
        Some(
            div()
                .mx(px(16.))
                .mb(px(6.))
                .p(px(8.))
                .rounded(t.radius_small)
                .border_1()
                .border_color(color)
                .bg(t.base)
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().text_size(t.ui_size).text_color(t.text).child(
                    format!(
                        "Quick check found {}, {}, {}, {} and {} in vehicle and weapon packs.",
                        plural(errors, "manifest error", "manifest errors"),
                        plural(warnings, "manifest warning", "manifest warnings"),
                        plural(oversized, "oversized file", "oversized files"),
                        plural(dupes, "name streamed twice", "names streamed twice"),
                        plural(pack_errors + pack_warnings, "problem", "problems")
                    ),
                ))
                .when(errors + warnings > 0, |el| {
                    el.child(button("fm-go-man", "Manifests", ButtonStyle::Secondary, t).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.tab = Tab::Manifest;
                            cx.notify();
                        }),
                    ))
                })
                .when(oversized + dupes > 0, |el| {
                    el.child(button("fm-go-bud", "Budget", ButtonStyle::Secondary, t).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.tab = Tab::Budget;
                            cx.notify();
                        }),
                    ))
                })
                .when(pack_errors + pack_warnings > 0, |el| {
                    el.child(
                        button("fm-go-pack", "Vehicles & weapons", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.show_addons(cx))),
                    )
                })
                .into_any_element(),
        )
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        athanor_fivem::workspace::set_active(None);
        self.ws = None;
        self.conflicts.clear();
        self.picked = None;
        self.issues = None;
        self.preview = None;
        self.reload_world(cx);
        self.say("Workspace closed: every project file loads again", cx);
    }

    fn reload_world(&mut self, cx: &mut Context<Self>) {
        self.project_view.update(cx, |p, cx| p.resend_world_files(cx));
    }

    /// After a switch or a move: keeps it, and reloads what the world draws.
    fn changed(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.ws else { return };
        if let Err(e) = ws.save() {
            self.note = Some(format!("Could not save the workspace: {e}"));
        }
        athanor_fivem::workspace::set_active(Some(ws));
        self.conflicts = ws.conflicts();
        self.reload_world(cx);
        cx.notify();
    }

    fn toggle(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.ws.as_mut().and_then(|w| w.resources.get_mut(i)) {
            r.enabled = !r.enabled;
            self.changed(cx);
        }
    }

    fn set_all(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(ws) = self.ws.as_mut() {
            for r in &mut ws.resources {
                r.enabled = on;
            }
            self.changed(cx);
        }
    }

    fn shift(&mut self, i: usize, by: isize, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.as_mut() else { return };
        let to = i as isize + by;
        if to < 0 || to as usize >= ws.resources.len() {
            return;
        }
        ws.move_resource(i, to as usize);
        if self.picked == Some(i) {
            self.picked = Some(to as usize);
        }
        self.changed(cx);
    }

    fn reset_order(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.ws else { return };
        let root = ws.root.clone();
        let _ = athanor_fivem::workspace::clear_state(&root);
        self.open(root, false, cx);
    }

    fn pick(&mut self, i: usize, cx: &mut Context<Self>) {
        self.picked = Some(i);
        self.preview = None;
        self.check_manifest(cx);
    }

    // Manifest.

    fn picked_root(&self) -> Option<PathBuf> {
        Some(self.ws.as_ref()?.resources.get(self.picked?)?.root.clone())
    }

    fn check_manifest(&mut self, cx: &mut Context<Self>) {
        let (Some(i), Some(root)) = (self.picked, self.picked_root()) else { return };
        self.issues = Some((i, manifest::validate(&root)));
        cx.notify();
    }

    fn complete_manifest(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.picked_root() else { return };
        let items = manifest::list(&root);
        let Some(m) = manifest::Manifest::read(&root) else {
            return self.write_manifest(cx);
        };
        match manifest::complete(&m, &items) {
            Some(text) => match std::fs::write(root.join(m.file), text) {
                Ok(()) => self.note = Some(format!("Added what {} lacked", m.file)),
                Err(e) => self.note = Some(format!("Could not write {}: {e}", m.file)),
            },
            None => self.note = Some(format!("{} lacks nothing it can add", m.file)),
        }
        self.check_manifest(cx);
    }

    fn generate_preview(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.picked_root() else { return };
        self.preview = Some(manifest::generate(&manifest::list(&root)));
        cx.notify();
    }

    /// Writes a fresh manifest, keeping the old one as `.bak`.
    fn write_manifest(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.picked_root() else { return };
        let text =
            self.preview.take().unwrap_or_else(|| manifest::generate(&manifest::list(&root)));
        let f = root.join("fxmanifest.lua");
        if f.is_file() {
            let _ = std::fs::copy(&f, root.join("fxmanifest.lua.bak"));
        }
        self.note = Some(match std::fs::write(&f, text) {
            Ok(()) => "Wrote a fresh fxmanifest.lua (the old one is fxmanifest.lua.bak)".into(),
            Err(e) => format!("Could not write fxmanifest.lua: {e}"),
        });
        self.check_manifest(cx);
    }

    fn check_all_manifests(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.ws else { return };
        let roots: Vec<(usize, PathBuf)> =
            ws.resources.iter().enumerate().map(|(i, r)| (i, r.root.clone())).collect();
        self.busy = Some(format!("Checking {}", plural(roots.len(), "manifest", "manifests")));
        cx.notify();
        let job = cx.background_executor().spawn(async move {
            use rayon::prelude::*;
            roots
                .par_iter()
                .map(|(i, r)| {
                    let v = manifest::validate(r);
                    let e = v.iter().filter(|x| x.severity == Severity::Error).count();
                    let w = v.iter().filter(|x| x.severity == Severity::Warning).count();
                    (*i, e, w)
                })
                .filter(|(_, e, w)| e + w > 0)
                .collect::<Vec<_>>()
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let mut v = job.await;
            v.sort_by_key(|x| std::cmp::Reverse((x.1, x.2)));
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.note =
                    Some(format!("{} with problems", plural(v.len(), "resource", "resources")));
                this.all_issues = v;
                cx.notify();
            });
        }));
    }

    // Budget and scan.

    fn run_budget(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.clone() else { return };
        let limits = budget::Limits { textures: self.textures, ..Default::default() };
        self.busy = Some(if self.textures {
            "Reading every texture".into()
        } else {
            "Checking headers and page maps".into()
        });
        cx.notify();
        let job = cx.background_executor().spawn(async move {
            let baks = compress::backups_under(&ws.root).into_iter().map(|b| b.0).collect();
            (budget::check(&ws, &limits), baks)
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let (found, baks) = job.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.backups = baks;
                let errors = found.iter().filter(|f| f.severity == Severity::Error).count();
                this.note = Some(format!(
                    "{}, {} over budget or broken",
                    plural(found.len(), "finding", "findings"),
                    thousands(errors as u64)
                ));
                this.budget = Some(found);
                cx.notify();
            });
        }));
    }

    fn run_scan(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.clone() else { return };
        let fs = self.viewport.read(cx).assets().map(|a| a.fs.clone());
        let project_names: HashMap<u32, String> = HashMap::new();
        let o = scan::Options { distance: self.tolerance as f32 / 100., ..Default::default() };
        self.busy = Some("Reading every map and type file".into());
        cx.notify();
        let job = cx.background_executor().spawn(async move {
            let lookup = |h: u32| {
                project_names
                    .get(&h)
                    .cloned()
                    .or_else(|| fs.as_ref()?.name_of(h).map(str::to_string))
            };
            scan::scan(&ws, &lookup, &o)
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let found = job.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.note = Some(plural(found.len(), "finding", "findings"));
                this.scan = Some(found);
                cx.notify();
            });
        }));
    }

    /// Deletes the stacked copies inside each file, keeping the first; files are kept as `.bak`.
    /// The files the last check flagged with any of `kinds`.
    fn flagged(&self, kinds: &[budget::Kind]) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self
            .budget
            .iter()
            .flatten()
            .filter(|f| kinds.contains(&f.kind) && f.severity != Severity::Info)
            .map(|f| f.path.clone())
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// Shrinks, fixes or restores files in the background, then checks again and reloads the
    /// world so the edited files are drawn.
    fn run_fix(&mut self, job: Fix, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        if files.is_empty() {
            return;
        }
        let compress_raw = self.compress_raw;
        self.busy = Some(match job {
            Fix::Plan => "Working out the shrink in memory".into(),
            Fix::Shrink => format!("Shrinking {}", plural(files.len(), "file", "files")),
            Fix::Textures => format!("Fixing textures in {}", plural(files.len(), "file", "files")),
            Fix::Restore => "Restoring backups".into(),
        });
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            use rayon::prelude::*;
            let q = athanor_texture::Quality::Normal;
            files
                .par_iter()
                .map(|p| {
                    let r = match job {
                        Fix::Plan | Fix::Shrink => compress::shrink_file(
                            p,
                            budget::DEFAULT_LIMIT,
                            &compress::Options::default(),
                            q,
                            job == Fix::Plan,
                        ),
                        Fix::Textures => {
                            compress::fix_file(p, compress_raw, budget::DEFAULT_LIMIT, q, false)
                        }
                        Fix::Restore => compress::restore(p).map(|done| compress::Outcome {
                            lines: if done { vec!["Original restored".into()] } else { vec![] },
                            fits: true,
                            ..Default::default()
                        }),
                    };
                    (p.clone(), r)
                })
                .collect::<Vec<_>>()
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let done = work.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                let (mut changed, mut over, mut failed) = (0, 0, Vec::new());
                for (p, r) in done {
                    match r {
                        Ok(o) => {
                            changed += (o.backup.is_some() || !o.lines.is_empty()) as usize;
                            over += (!o.fits) as usize;
                            if matches!(job, Fix::Restore) {
                                this.outcomes.remove(&p);
                            } else {
                                this.outcomes.insert(p, o);
                            }
                        }
                        Err(e) => failed.push(format!("{}: {e}", file_name(&p))),
                    }
                }
                let mut note = match job {
                    Fix::Plan => "Planned in memory; nothing written".to_string(),
                    Fix::Restore => format!("{} restored", plural(changed, "file", "files")),
                    _ => format!(
                        "{} changed, originals kept in athanor-backup beside the resources folder",
                        plural(changed, "file", "files")
                    ),
                };
                if over > 0 {
                    note.push_str(&format!(
                        "; {} still over budget (the models themselves are too big: split the file)",
                        thousands(over as u64)
                    ));
                }
                if !failed.is_empty() {
                    note.push_str(&format!("; failed: {}", failed.join(", ")));
                }
                if job != Fix::Plan {
                    this.reload_world(cx);
                    this.run_budget(cx);
                }
                this.note = Some(note);
                cx.notify();
            });
        }));
    }

    fn fix_stacks(&mut self, cx: &mut Context<Self>) {
        let Some(found) = &self.scan else { return };
        let mut done = 0;
        let mut failed = Vec::new();
        for (path, del) in scan::in_file_fixes(found) {
            let r = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| {
                let r = mapmod::remove_entities(&b, &del, &[], false)?;
                let mut bak = path.clone().into_os_string();
                bak.push(".bak");
                std::fs::write(&bak, &b).map_err(|e| e.to_string())?;
                std::fs::write(&path, &r.bytes).map_err(|e| e.to_string())?;
                Ok(r.entities)
            });
            match r {
                Ok(n) => done += n,
                Err(e) => failed.push(format!("{}: {e}", file_name(&path))),
            }
        }
        self.note = Some(if failed.is_empty() {
            format!(
                "Removed {} (the files are kept as .bak)",
                plural(done, "stacked entity", "stacked entities")
            )
        } else {
            format!("Removed {done}; failed: {}", failed.join("; "))
        });
        self.reload_world(cx);
        self.run_scan(cx);
    }

    // Map mods.

    /// Queues the selected entity for removal from its vanilla map file.
    fn queue_selection(&mut self, cx: &mut Context<Self>) {
        let vp = self.viewport.read(cx);
        let Some(s) = vp.selection() else {
            return self.say("Select an entity in the world first", cx);
        };
        if s.entity.interior_parts().is_some() {
            return self.say("That entity is inside an interior: hide it with the interior's entity sets instead", cx);
        }
        let ymap = s.ymap_name.trim_end_matches(".ymap").to_string();
        let index = s.entity.index as usize;
        let source = s.ymap_path.clone();
        if self.removals.iter().any(|r| r.ymap == ymap && r.index == index && r.source == source) {
            return self.say("Already queued", cx);
        }
        let f = s.fields;
        let bounds = vp
            .assets()
            .and_then(|a| a.world.archetype(f.archetype).map(|i| (i.aabb.min, i.aabb.max)))
            .filter(|(min, max)| min[0] <= max[0])
            .map_or_else(
                || mapmod::Bounds::around(f.position, 5.),
                |(min, max)| {
                    mapmod::Bounds::placed(
                        min,
                        max,
                        f.position,
                        f.rotation,
                        [f.scale_xy, f.scale_z],
                    )
                },
            );
        self.removals.push(Removal {
            ymap,
            source,
            index,
            archetype: s.archetype_name.clone(),
            position: f.position,
            bounds,
        });
        self.note = Some(format!("Queued {} for removal", s.archetype_name));
        cx.notify();
    }

    /// Where vanilla map edits go: a resource of their own in the workspace, else in the
    /// project folder.
    fn edits_root(&self, cx: &App) -> PathBuf {
        match &self.ws {
            Some(ws) => ws.root.join(EDITS_RESOURCE),
            None => crate::ui::viewport::project_dir(&self.state, cx).join(EDITS_RESOURCE),
        }
    }

    /// A game map file's bytes, by name.
    fn vanilla_ymap(&self, name: &str, cx: &App) -> Result<Vec<u8>, String> {
        let a = self.viewport.read(cx).assets().ok_or("The game is not open yet")?;
        let h = athanor_crypto::hash::joaat_lower(name.as_bytes());
        let f =
            a.fs.find(h, athanor_game::FileKind::Ymap)
                .ok_or_else(|| format!("{name}.ymap is not in the game"))?;
        let res = a.fs.resource(f).ok_or_else(|| format!("{name}.ymap could not be read"))?;
        Ok(res.to_file(9))
    }

    fn write_removals(&mut self, cx: &mut Context<Self>) {
        let root = self.edits_root(cx);
        let mut by_file: HashMap<(String, Option<PathBuf>), Vec<&Removal>> = HashMap::new();
        for r in &self.removals {
            by_file.entry((r.ymap.clone(), r.source.clone())).or_default().push(r);
        }
        let mut written = Vec::new();
        let mut notes = Vec::new();
        let mut parents = 0;
        for ((name, source), list) in by_file {
            let indices: Vec<usize> = list.iter().map(|r| r.index).collect();
            let bounds: Vec<mapmod::Bounds> = list.iter().map(|r| r.bounds).collect();
            let bytes = match &source {
                Some(p) => std::fs::read(p).map_err(|e| e.to_string()),
                None => self.vanilla_ymap(&name, cx),
            };
            let r = bytes.and_then(|b| {
                // A resource's own file (not one this page wrote) is kept as .bak first.
                if let Some(p) = source.as_ref().filter(|p| !p.starts_with(&root)) {
                    let mut bak = p.clone().into_os_string();
                    bak.push(".bak");
                    std::fs::write(bak, &b).map_err(|e| e.to_string())?;
                }
                mapmod::remove_entities(&b, &indices, &bounds, self.occlusion)
            });
            match r {
                Ok(r) => {
                    let path = source
                        .clone()
                        .unwrap_or_else(|| root.join("stream").join(format!("{name}.ymap")));
                    let w = std::fs::create_dir_all(path.parent().unwrap_or(&root))
                        .and_then(|_| std::fs::write(&path, &r.bytes));
                    match w {
                        Ok(()) => {
                            parents += r.lod_parents.len();
                            notes.push(format!(
                                "{name}: {} removed{}",
                                plural(r.entities, "entity", "entities"),
                                if r.box_occluders + r.occlude_models > 0 {
                                    format!(", {} occluders", r.box_occluders + r.occlude_models)
                                } else {
                                    String::new()
                                }
                            ));
                            written.push(path);
                        }
                        Err(e) => notes.push(format!("{name}: {e}")),
                    }
                }
                Err(e) => notes.push(format!("{name}: {e}")),
            }
        }
        if written.is_empty() {
            return self.say(notes.join("; "), cx);
        }
        notes.extend(crate::project::resource::prepare(&written));
        if parents > 0 {
            notes.push(format!(
                "{} still draw their LOD at range",
                plural(parents, "entity", "entities")
            ));
        }
        self.removals.clear();
        self.project.update(cx, |p, cx| p.add_saved(&written, cx));
        self.note = Some(notes.join("; "));
        if let Some(ws) = &self.ws {
            let root = ws.root.clone();
            self.open(root, false, cx);
        }
        cx.notify();
    }

    /// Reads the selected interior instance and its archetype's entity sets.
    fn edit_selected_interior(&mut self, cx: &mut Context<Self>) {
        let vp = self.viewport.read(cx);
        let Some(s) = vp.selection() else {
            return self.say("Select an interior instance in the world first", cx);
        };
        if !s.is_mlo || s.entity.interior_parts().is_some() {
            return self.say("The selection is not an interior instance", cx);
        }
        let Some(a) = vp.assets() else { return };
        let ymap = s.ymap_name.trim_end_matches(".ymap").to_string();
        let index = s.entity.index as usize;
        let source = s.ymap_path.clone();
        let file = match &source {
            Some(p) => std::fs::read(p).map_err(|e| e.to_string()),
            None => self.vanilla_ymap(&ymap, cx),
        };
        let inst = file.and_then(|b| mapmod::mlo_instances(&b)).and_then(|v| {
            v.into_iter()
                .find(|m| m.index == index)
                .ok_or_else(|| "the instance was not found in its file".to_string())
        });
        let inst = match inst {
            Ok(i) => i,
            Err(e) => return self.say(e, cx),
        };
        let name_of =
            |h: u32| a.fs.name_of(h).map_or_else(|| format!("hash_{h:08X}"), str::to_string);
        let sets = a
            .world
            .archetype(inst.archetype)
            .and_then(|i| a.fs.resource(i.ytyp))
            .and_then(|r| mapmod::mlo_archetypes(&r.to_file(9)).ok())
            .and_then(|v| v.into_iter().find(|m| m.name == inst.archetype))
            .map(|m| m.sets)
            .unwrap_or_default();
        let mut rows: Vec<(u32, String, usize, bool)> =
            sets.iter().map(|&(h, n)| (h, name_of(h), n, inst.default_sets.contains(&h))).collect();
        // Defaults naming sets the archetype lacks stay listed, so saving keeps them.
        for &h in &inst.default_sets {
            if !rows.iter().any(|r| r.0 == h) {
                rows.push((h, name_of(h), 0, true));
            }
        }
        self.mlo = Some(MloEdit {
            ymap,
            source,
            index,
            archetype: s.archetype_name.clone(),
            group: inst.group,
            floor: inst.floor,
            sets: rows,
        });
        cx.notify();
    }

    fn save_interior(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.mlo.clone() else { return };
        let sets: Vec<u32> = m.sets.iter().filter(|s| s.3).map(|s| s.0).collect();
        let bytes = match &m.source {
            Some(p) => std::fs::read(p).map_err(|e| e.to_string()),
            None => self.vanilla_ymap(&m.ymap, cx),
        };
        let out =
            bytes.and_then(|b| mapmod::set_mlo_instance(&b, m.index, m.group, m.floor, &sets));
        let out = match out {
            Ok(o) => o,
            Err(e) => return self.say(e, cx),
        };
        let dest = m
            .source
            .clone()
            .unwrap_or_else(|| self.edits_root(cx).join("stream").join(format!("{}.ymap", m.ymap)));
        let w = std::fs::create_dir_all(dest.parent().unwrap_or(Path::new(".")))
            .and_then(|_| std::fs::write(&dest, out));
        if let Err(e) = w {
            return self.say(format!("Could not write {}: {e}", dest.display()), cx);
        }
        let mut notes =
            vec![format!("Saved {}'s entity sets to {}", m.archetype, file_name(&dest))];
        if m.source.is_none() {
            notes.extend(crate::project::resource::prepare(std::slice::from_ref(&dest)));
            self.project.update(cx, |p, cx| p.add_saved(std::slice::from_ref(&dest), cx));
        } else {
            self.reload_world(cx);
        }
        self.say(notes.join("; "), cx);
    }

    fn find_interiors(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.clone() else { return };
        let fs = self.viewport.read(cx).assets().map(|a| a.fs.clone());
        self.busy = Some("Reading the resources' interiors".into());
        cx.notify();
        let job = cx.background_executor().spawn(async move {
            let mut names = scan::workspace_names(&ws);
            if let Some(fs) = fs {
                let all: Vec<(String, usize)> = mapmod::workspace_interiors(&ws, &names);
                for (n, _) in &all {
                    if let Some(h) =
                        n.strip_prefix("hash_").and_then(|h| u32::from_str_radix(h, 16).ok())
                        && let Some(real) = fs.name_of(h)
                    {
                        names.insert(h, real.to_string());
                    }
                }
            }
            let mut v = mapmod::workspace_interiors(&ws, &names);
            // Keep an existing order file's order first.
            let existing =
                std::fs::read_to_string(ws.root.join(PROXY_RESOURCE).join("interiorproxies.meta"))
                    .ok();
            if let Some(x) = existing {
                let (_, order) = mapmod::parse_proxies(&x);
                v.sort_by_key(|(n, _)| {
                    order.iter().position(|o| o.eq_ignore_ascii_case(n)).unwrap_or(usize::MAX)
                });
            }
            v
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let v = job.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.note = Some(format!(
                    "{} defined by the enabled resources",
                    plural(v.len(), "interior", "interiors")
                ));
                this.proxies = v;
                cx.notify();
            });
        }));
    }

    fn write_proxies(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.ws else { return };
        let start = self.proxy_start.read(cx).text().trim().parse().unwrap_or(2000);
        let names: Vec<String> = self.proxies.iter().map(|p| p.0.clone()).collect();
        let root = ws.root.join(PROXY_RESOURCE);
        let r = std::fs::create_dir_all(&root).and_then(|_| {
            std::fs::write(root.join("interiorproxies.meta"), mapmod::proxies_meta(&names, start))
        });
        if let Err(e) = r {
            return self.say(format!("Could not write the proxy order: {e}"), cx);
        }
        let items = manifest::list(&root);
        let text = match manifest::Manifest::read(&root) {
            Some(m) => manifest::complete(&m, &items),
            None => Some(manifest::generate(&items)),
        };
        if let Some(t) = text {
            let _ = std::fs::write(root.join("fxmanifest.lua"), t);
        }
        let unnamed = names.iter().filter(|n| n.starts_with("hash_")).count();
        let mut msg = format!(
            "Wrote {}/interiorproxies.meta with {}",
            PROXY_RESOURCE,
            plural(names.len(), "interior", "interiors")
        );
        if unnamed > 0 {
            msg += &format!(
                "; {unnamed} have no known name and are written as hashes: rename them to their archetype names"
            );
        }
        self.say(msg, cx);
    }

    // Merge.

    /// Whether a resource shows under the merge filter: a name or `[category]` part, or a
    /// pattern with `*` and `?`.
    fn merge_shows(&self, r: &athanor_fivem::Resource, cx: &App) -> bool {
        let f = self.merge_filter.read(cx).text().trim().to_ascii_lowercase();
        if f.is_empty() {
            return true;
        }
        let label = r.label().to_ascii_lowercase();
        if athanor_fivem::glob::is_glob(&f) {
            athanor_fivem::glob::matches(&f, &r.name.to_ascii_lowercase())
                || label.split('/').any(|c| athanor_fivem::glob::matches(&f, c))
        } else {
            label.contains(&f)
        }
    }

    fn merge_toggle(&mut self, name: &str, cx: &mut Context<Self>) {
        let k = name.to_ascii_lowercase();
        if !self.merge_pick.remove(&k) {
            self.merge_pick.insert(k);
        }
        self.merge_plan = None;
        cx.notify();
    }

    /// Picks (or unpicks) every resource the filter shows.
    fn merge_pick_shown(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(ws) = &self.ws else { return };
        let names: Vec<String> = ws
            .resources
            .iter()
            .filter(|r| self.merge_shows(r, cx))
            .map(|r| r.name.to_ascii_lowercase())
            .collect();
        for n in names {
            if on {
                self.merge_pick.insert(n);
            } else {
                self.merge_pick.remove(&n);
            }
        }
        self.merge_plan = None;
        cx.notify();
    }

    fn merge_picked(&self) -> Vec<usize> {
        let Some(ws) = &self.ws else { return Vec::new() };
        ws.resources
            .iter()
            .enumerate()
            .filter(|(_, r)| self.merge_pick.contains(&r.name.to_ascii_lowercase()))
            .map(|(i, _)| i)
            .collect()
    }

    fn merge_options(&self, cx: &App) -> merge::Options {
        merge::Options {
            name: self.merge_name.read(cx).text().trim().to_string(),
            parent: None,
            scripts: self.merge_scripts,
            replace: self.merge_replace,
            keep_missing_deps: self.merge_keep_deps,
        }
    }

    /// Works out the merge in the background (`write` false: the dry run), or does it: writes
    /// the resource and, when asked, switches the sources off and starts it in their place.
    fn run_merge(&mut self, write: bool, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.clone() else { return };
        let picked = self.merge_picked();
        let opts = self.merge_options(cx);
        let adopt = self.merge_adopt;
        self.busy = Some(if write {
            format!("Merging {} into {}", plural(picked.len(), "resource", "resources"), opts.name)
        } else {
            "Working out the merge".into()
        });
        cx.notify();
        let job = cx.background_executor().spawn(async move {
            let plan = merge::plan(&ws, &picked, &opts)?;
            if !write {
                return Ok((plan, None, None));
            }
            let w = merge::write(&plan).map_err(|e| e.to_string())?;
            let next = if adopt {
                merge::adopt(&ws.root, &plan).map_err(|e| e.to_string())?
            } else {
                Workspace::open(&ws.root)
            };
            Ok::<_, String>((plan, Some(w), Some((next, adopt))))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match r {
                    Err(e) => {
                        this.merge_plan = None;
                        this.note = Some(format!("Cannot merge: {e}"));
                    }
                    Ok((plan, None, _)) => {
                        this.note = Some(format!(
                            "Dry run: {} files, {}, {} overridden, {} errors, {} warnings",
                            thousands(plan.copies.len() as u64),
                            human_size(plan.bytes()),
                            plural(plan.overrides.len(), "name", "names"),
                            plan.count(Severity::Error),
                            plan.count(Severity::Warning),
                        ));
                        this.merge_plan = Some(plan);
                        this.merge_written = false;
                    }
                    Ok((plan, Some(w), next)) => {
                        let mut msg = format!(
                            "Merged into {}: {}, {}",
                            plan.dest.display(),
                            plural(w.files, "file", "files"),
                            human_size(w.bytes)
                        );
                        if next.as_ref().is_some_and(|n| n.1) {
                            msg += "; the sources are switched off and it starts in their place";
                        }
                        this.note = Some(msg);
                        this.merge_pick.clear();
                        this.merge_plan = Some(plan);
                        this.merge_written = true;
                        if let Some((ws, _)) = next {
                            this.set_workspace(ws, cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    // Coordinates.

    /// The selection's position and heading, else the camera's.
    fn current_point(&self, cx: &App) -> Option<([f32; 3], f32, &'static str)> {
        let vp = self.viewport.read(cx);
        if let Some(s) = vp.selection() {
            let h = euler_deg(s.fields.rotation, s.is_mlo)[0];
            return Some((
                s.fields.position,
                coords::heading_from_yaw(h.to_radians()),
                "selection",
            ));
        }
        let c = vp.camera()?;
        Some((c.position.to_array(), coords::heading_from_yaw(c.yaw), "camera"))
    }
}

impl FivemView {
    fn toolbar(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ws_open = self.ws.is_some();
        let mut row =
            div().flex_none().flex().items_center().gap(px(6.)).px(px(16.)).py(px(8.)).child(
                button("fm-open", "Open resources folder…", ButtonStyle::Primary, t)
                    .on_click(cx.listener(|this, _, _, cx| this.prompt_open(cx))),
            );
        if ws_open {
            row = row
                .child(button("fm-reload", "Reload", ButtonStyle::Secondary, t).on_click(
                    cx.listener(|this, _, _, cx| {
                        if let Some(ws) = &this.ws {
                            let root = ws.root.clone();
                            this.open(root, false, cx);
                        }
                    }),
                ))
                .child(
                    button("fm-close", "Close", ButtonStyle::Ghost, t)
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                );
        }
        row = row.child(div().flex_1());
        if let Some(b) = &self.busy {
            row = row
                .child(div().text_size(t.small_size).text_color(t.accent).child(format!("{b}…")));
        } else if let Some(n) = &self.note {
            row = row.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(t.small_size)
                    .text_color(t.text_muted)
                    .child(n.clone()),
            );
        }
        row.into_any_element()
    }

    fn needs_workspace(&self, t: &Theme) -> AnyElement {
        empty_state(
            "No workspace open",
            Some("Open a server's resources folder: its resources load into the project, in the server's order.".into()),
            t,
        )
        .into_any_element()
    }

    fn workspace_tab(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(ws) = &self.ws else { return self.needs_workspace(t) };
        let n = ws.resources.len();
        let mut list = div().id("fm-res").flex_1().min_h_0().overflow_y_scroll().flex().flex_col();
        // Which resources override others, and which are overridden, for the row marks.
        let mut wins = vec![0usize; n];
        let mut loses = vec![0usize; n];
        for c in self.conflicts.iter().filter(|c| self.filter.keeps(&c.kind)) {
            let w = c.winner();
            wins[w] += 1;
            for (i, _) in &c.providers[..c.providers.len() - 1] {
                loses[*i] += 1;
            }
        }
        for (i, r) in ws.resources.iter().enumerate().take(MAX_ROWS) {
            let picked = self.picked == Some(i);
            let marks = match (wins[i], loses[i]) {
                (0, 0) => String::new(),
                (w, 0) => format!("overrides {w}"),
                (0, l) => format!("overridden {l}"),
                (w, l) => format!("overrides {w} · overridden {l}"),
            };
            list = list.child(
                div()
                    .id(("fm-row", i))
                    .flex_none()
                    .h(t.s(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(t.radius_small)
                    .cursor_pointer()
                    .when(picked, |el| el.bg(t.selected_row))
                    .when(!picked, |el| el.hover(|s| s.bg(t.hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick(i, cx)))
                    .child(
                        div()
                            .flex_none()
                            .w(t.s(28.))
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .font_family(t.mono_font.clone())
                            .child(format!("{:>3}", i + 1)),
                    )
                    .child(checkbox(
                        ("fm-on", i),
                        "",
                        r.enabled,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle(i, cx);
                        }),
                        t,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(t.ui_size)
                            .text_color(if r.enabled { t.text } else { t.text_faint })
                            .child(r.label()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(t.small_size)
                            .text_color(t.warning)
                            .child(marks),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(t.s(120.))
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .text_right()
                            .child(format!(
                                "{} · {}",
                                thousands(r.assets.len() as u64),
                                human_size(r.stream_size())
                            )),
                    )
                    .child(
                        icon_button(("fm-up", i), Icon::ArrowUp, t)
                            .tooltip(|_, cx| Tooltip::view("Load earlier", cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.shift(i, -1, cx);
                            })),
                    )
                    .child(
                        icon_button(("fm-down", i), Icon::ArrowDown, t)
                            .tooltip(|_, cx| Tooltip::view("Load later (wins over earlier)", cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.shift(i, 1, cx);
                            })),
                    ),
            );
        }
        if n > MAX_ROWS {
            list = list.child(hint(format!("{} more", thousands((n - MAX_ROWS) as u64)), t));
        }
        let src = match &ws.source {
            OrderSource::Saved => "Saved order".to_string(),
            OrderSource::Config(p) => format!("Order from {}", p.display()),
            OrderSource::Folders => {
                "Folder order: no server.cfg found beside the folder".to_string()
            }
        };
        let left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .px(px(16.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pb(px(4.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .child(format!(
                                "{} · {} on · later resources win",
                                src,
                                ws.resources.iter().filter(|r| r.enabled).count()
                            )),
                    )
                    .child(
                        button("fm-all-on", "All on", ButtonStyle::Ghost, t)
                            .on_click(cx.listener(|this, _, _, cx| this.set_all(true, cx))),
                    )
                    .child(
                        button("fm-all-off", "All off", ButtonStyle::Ghost, t)
                            .on_click(cx.listener(|this, _, _, cx| this.set_all(false, cx))),
                    )
                    .child(
                        button("fm-reset", "Reset order", ButtonStyle::Ghost, t)
                            .on_click(cx.listener(|this, _, _, cx| this.reset_order(cx))),
                    ),
            )
            .child(list);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(left)
            .child(self.conflict_pane(ws, t, cx))
            .into_any_element()
    }

    fn conflict_pane(&self, ws: &Workspace, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity().downgrade();
        let filter = segmented(
            "fm-kind",
            &[
                ("All", KindFilter::All),
                ("ymap", KindFilter::Ymap),
                ("ytyp", KindFilter::Ytyp),
                ("ytd", KindFilter::Ytd),
                ("ydr", KindFilter::Ydr),
            ],
            self.filter,
            on_view(view, |this, v, _| this.filter = v),
            t,
        );
        let shown: Vec<&Conflict> = self
            .conflicts
            .iter()
            .filter(|c| self.filter.keeps(&c.kind))
            .filter(|c| self.picked.is_none_or(|p| c.providers.iter().any(|(i, _)| *i == p)))
            .collect();
        let title = match self.picked.and_then(|p| ws.resources.get(p)) {
            Some(r) => format!(
                "{}: {} shared with other resources",
                r.name,
                plural(shown.len(), "name", "names")
            ),
            None => format!(
                "{} streamed by more than one resource",
                plural(shown.len(), "name", "names")
            ),
        };
        let mut list = div().id("fm-conf").flex_1().min_h_0().overflow_y_scroll().flex().flex_col();
        for (k, c) in shown.iter().enumerate().take(MAX_ROWS) {
            let w = c.winner();
            let losers: Vec<&str> = c.providers[..c.providers.len() - 1]
                .iter()
                .map(|(i, _)| ws.resources[*i].name.as_str())
                .collect();
            let mine =
                self.picked.map(|p| if p == w { t.success } else { t.warning }).unwrap_or(t.text);
            list =
                list.child(
                    div()
                        .id(("fm-c", k))
                        .flex_none()
                        .py(px(3.))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(t.ui_size)
                                .text_color(mine)
                                .font_family(t.mono_font.clone())
                                .child(c.name.clone()),
                        )
                        .child(div().text_size(t.small_size).text_color(t.text_faint).child(
                            format!("{} wins over {}", ws.resources[w].name, losers.join(", ")),
                        )),
                );
        }
        if shown.len() > MAX_ROWS {
            list =
                list.child(hint(format!("{} more", thousands((shown.len() - MAX_ROWS) as u64)), t));
        }
        if shown.is_empty() {
            list = list.child(hint("Nothing here is streamed by two resources.", t));
        }
        div()
            .w(px(420.))
            .flex_none()
            .flex()
            .flex_col()
            .px(px(16.))
            .border_l_1()
            .border_color(t.border)
            .child(div().flex_none().pb(px(6.)).child(filter))
            .child(
                div()
                    .flex_none()
                    .pb(px(4.))
                    .text_size(t.small_size)
                    .text_color(t.text_muted)
                    .child(title),
            )
            .when(self.picked.is_some(), |el| {
                el.child(div().flex_none().pb(px(4.)).child(
                    button("fm-unpick", "Show every resource's", ButtonStyle::Ghost, t).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.picked = None;
                            cx.notify();
                        }),
                    ),
                ))
            })
            .child(list)
            .into_any_element()
    }

    fn issue_list(&self, issues: &[Issue], t: &Theme) -> AnyElement {
        let mut list = div().flex().flex_col();
        for i in issues {
            let line = i.line.map(|l| format!("line {l}: ")).unwrap_or_default();
            list = list.child(
                div()
                    .py(px(2.))
                    .flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .w(t.s(60.))
                            .text_size(t.small_size)
                            .text_color(severity_color(i.severity, t))
                            .child(i.severity.label()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(t.ui_size)
                            .text_color(t.text)
                            .child(format!("{line}{}", i.message))
                            .child(
                                div()
                                    .text_size(t.small_size)
                                    .text_color(t.text_muted)
                                    .child(i.detail.clone()),
                            ),
                    ),
            );
        }
        if issues.is_empty() {
            list = list
                .child(hint("No problems: the manifest loads everything the resource holds.", t));
        }
        list.into_any_element()
    }

    fn manifest_tab(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(ws) = &self.ws else { return self.needs_workspace(t) };
        let mut body =
            div().id("fm-man").flex_1().min_h_0().overflow_y_scroll().px(px(16.)).flex().flex_col();
        body = body.child(
            div().flex().gap(px(6.)).child(
                button("fm-checkall", "Check every resource", ButtonStyle::Secondary, t)
                    .on_click(cx.listener(|this, _, _, cx| this.check_all_manifests(cx))),
            ),
        );
        if !self.all_issues.is_empty() {
            body = body.child(caption("Resources with problems", t));
            for (k, &(i, e, w)) in self.all_issues.iter().enumerate().take(MAX_ROWS) {
                let Some(r) = ws.resources.get(i) else { continue };
                body = body.child(
                    div()
                        .id(("fm-ai", k))
                        .h(t.s(24.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .rounded(t.radius_small)
                        .cursor_pointer()
                        .hover(|s| s.bg(t.hover))
                        .when(self.picked == Some(i), |el| el.bg(t.selected_row))
                        .on_click(cx.listener(move |this, _, _, cx| this.pick(i, cx)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(t.ui_size)
                                .text_color(t.text)
                                .child(r.label()),
                        )
                        .child(
                            div()
                                .text_size(t.small_size)
                                .text_color(t.danger)
                                .child(plural(e, "error", "errors")),
                        )
                        .child(
                            div()
                                .text_size(t.small_size)
                                .text_color(t.warning)
                                .child(plural(w, "warning", "warnings")),
                        ),
                );
            }
        }
        match (self.picked.and_then(|p| ws.resources.get(p)), &self.issues) {
            (Some(r), Some((i, issues))) if Some(*i) == self.picked => {
                body = body
                    .child(caption("Resource", t))
                    .child(div().text_size(t.ui_size).text_color(t.text).child(format!("{} ({})", r.label(), r.manifest)))
                    .child(
                        div()
                            .py(px(6.))
                            .flex()
                            .gap(px(6.))
                            .child(button("fm-complete", "Add what is missing", ButtonStyle::Primary, t).on_click(cx.listener(|this, _, _, cx| this.complete_manifest(cx))))
                            .child(button("fm-gen", "Preview a fresh manifest", ButtonStyle::Secondary, t).on_click(cx.listener(|this, _, _, cx| this.generate_preview(cx))))
                            .child(button("fm-recheck", "Check again", ButtonStyle::Ghost, t).on_click(cx.listener(|this, _, _, cx| this.check_manifest(cx)))),
                    )
                    .child(caption("Findings", t))
                    .child(self.issue_list(issues, t));
                if let Some(p) = &self.preview {
                    body = body
                        .child(caption("Fresh manifest", t))
                        .child(hint("Writing replaces the manifest (the old one is kept as fxmanifest.lua.bak). Scripts in the old one are not carried over: use Add what is missing to keep them.", t))
                        .child(
                            div()
                                .p(px(8.))
                                .rounded(t.radius_small)
                                .bg(t.base)
                                .border_1()
                                .border_color(t.border)
                                .font_family(t.mono_font.clone())
                                .text_size(t.mono_size)
                                .text_color(t.text)
                                .children(p.lines().map(|l| div().child(SharedString::from(l.to_string())))),
                        )
                        .child(
                            div()
                                .py(px(6.))
                                .flex()
                                .gap(px(6.))
                                .child(button("fm-write", "Write it", ButtonStyle::Danger, t).on_click(cx.listener(|this, _, _, cx| this.write_manifest(cx))))
                                .child(button("fm-copy-man", "Copy", ButtonStyle::Ghost, t).on_click({
                                    let text = p.clone();
                                    move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                                })),
                        );
                }
            }
            _ => body = body.child(hint("Pick a resource on the Workspace tab, or check every resource, to see its manifest's findings.", t)),
        }
        body.into_any_element()
    }

    /// A kind's heading: its name, count and what it means and how to fix it.
    fn kind_header(
        id: (&'static str, usize),
        label: &str,
        count: usize,
        color: Hsla,
        detail: &'static str,
        t: &Theme,
    ) -> AnyElement {
        div()
            .id(id)
            .mt(px(10.))
            .mb(px(4.))
            .p(px(8.))
            .rounded(t.radius_small)
            .bg(t.base)
            .border_1()
            .border_color(t.border)
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(t.ui_size)
                    .text_color(color)
                    .child(format!("{label} ({})", thousands(count as u64))),
            )
            .child(div().text_size(t.small_size).text_color(t.text_muted).child(detail))
            .into_any_element()
    }

    fn budget_tab(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(ws) = &self.ws else { return self.needs_workspace(t) };
        let textures = self.textures;
        let mut body =
            div().id("fm-bud").flex_1().min_h_0().overflow_y_scroll().px(px(16.)).flex().flex_col();
        body = body
            .child(hint(
                "Each ytd, ydr, ydd and yft is checked against the 16 MiB of physical (video) and virtual (system) memory the client warns past; with textures on, every texture is read for sides that are not powers of two and missing mips.",
                t,
            ))
            .child(
                div()
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(checkbox("fm-tex", "Read textures", textures, cx.listener(|this, _, _, cx| {
                        this.textures ^= true;
                        cx.notify();
                    }), t))
                    .child(button("fm-run-bud", "Check", ButtonStyle::Primary, t).on_click(cx.listener(|this, _, _, cx| this.run_budget(cx)))),
            );
        let over: Vec<PathBuf> = self
            .flagged(&[budget::Kind::Oversized])
            .into_iter()
            .filter(|p| budget::page_sizes(p).is_some_and(|(_, g)| g > budget::DEFAULT_LIMIT))
            .collect();
        let odd = self.flagged(&[
            budget::Kind::NotPowerOfTwo,
            budget::Kind::NoMips,
            budget::Kind::BadBlockSize,
        ]);
        let baks = self.backups.clone();
        let compress_raw = self.compress_raw;
        if !over.is_empty() || !odd.is_empty() || !baks.is_empty() {
            let mut bar = div().py(px(4.)).flex().flex_wrap().items_center().gap(px(12.));
            if !over.is_empty() {
                let files = over.clone();
                bar = bar.child(
                    button(
                        "fm-shrink-all",
                        format!(
                            "Shrink {}",
                            plural(over.len(), "oversized file", "oversized files")
                        ),
                        ButtonStyle::Primary,
                        t,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run_fix(Fix::Shrink, files.clone(), cx)
                    })),
                );
            }
            if !odd.is_empty() {
                let files = odd.clone();
                bar = bar
                    .child(
                        button(
                            "fm-fix-tex",
                            format!("Fix textures in {}", plural(odd.len(), "file", "files")),
                            ButtonStyle::Secondary,
                            t,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.run_fix(Fix::Textures, files.clone(), cx)
                        })),
                    )
                    .child(checkbox(
                        "fm-raw",
                        "Also compress uncompressed",
                        compress_raw,
                        cx.listener(|this, _, _, cx| {
                            this.compress_raw ^= true;
                            cx.notify();
                        }),
                        t,
                    ));
            }
            if !baks.is_empty() {
                let files = baks.clone();
                bar = bar.child(
                    button(
                        "fm-restore",
                        format!("Restore {}", plural(baks.len(), "original", "originals")),
                        ButtonStyle::Secondary,
                        t,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run_fix(Fix::Restore, files.clone(), cx)
                    })),
                );
            }
            body = body.child(bar).child(hint(
                "Shrink brings physical memory strictly under 16 MiB: uncompressed textures are block-compressed (same resolution, four to eight times smaller), sides over 2048 come down, then the largest textures are halved together (ones not yet halved first, normal maps last), never below 512 unless nothing else fits. Tint palettes (_pal) and textures under 16 pixels are never touched, and names and texture counts never change. Every rewritten file is parsed and every pointer checked before it replaces the original. Virtual memory (geometry, collision) is only reported. Fix textures resizes sides that are not powers of two and builds missing mip chains. Originals are kept in athanor-backup beside the resources folder, never inside a resource; Restore puts every one back.",
                t,
            ));
        }
        let Some(found) = &self.budget else { return body.into_any_element() };
        if found.is_empty() {
            return body.child(hint("Everything is within budget.", t)).into_any_element();
        }
        let mut order: Vec<usize> = (0..found.len()).collect();
        order.sort_by_key(|&i| (std::cmp::Reverse(found[i].severity), found[i].kind));
        let mut last = None;
        let mut shown = 0;
        for i in order {
            let f = &found[i];
            if last != Some(f.kind) {
                last = Some(f.kind);
                let n = found.iter().filter(|x| x.kind == f.kind).count();
                body = body.child(Self::kind_header(
                    ("fm-bh", i),
                    f.kind.label(),
                    n,
                    severity_color(f.severity, t),
                    f.kind.detail(),
                    t,
                ));
                shown = 0;
            }
            shown += 1;
            if shown > 300 {
                continue;
            }
            let res = ws.resources.get(f.resource).map_or("", |r| r.name.as_str());
            let tex = f.texture.as_deref().map(|x| format!(" [{x}]")).unwrap_or_default();
            let path = f.path.clone();
            let done = self.outcomes.get(&f.path);
            body = body.child(
                div()
                    .id(("fm-b", i))
                    .py(px(2.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_none()
                                    .w(t.s(160.))
                                    .truncate()
                                    .text_size(t.small_size)
                                    .text_color(t.text_muted)
                                    .child(res.to_string()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(t.ui_size)
                                    .text_color(t.text)
                                    .child(format!("{}{tex}: {}", file_name(&f.path), f.message)),
                            )
                            .when(f.kind == budget::Kind::Oversized && done.is_none(), |el| {
                                let path = path.clone();
                                el.child(
                                    button(
                                        ("fm-plan", i),
                                        "Plan shrink",
                                        ButtonStyle::Secondary,
                                        t,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.run_fix(Fix::Plan, vec![path.clone()], cx)
                                        },
                                    )),
                                )
                            })
                            .when(f.kind == budget::Kind::Oversized, |el| {
                                let path = path.clone();
                                el.child(
                                    button(("fm-shrink", i), "Shrink", ButtonStyle::Primary, t)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.run_fix(Fix::Shrink, vec![path.clone()], cx)
                                        })),
                                )
                            }),
                    )
                    .when_some(done, |el, o| {
                        let mut lines = div()
                            .pl(t.s(168.))
                            .flex()
                            .flex_col()
                            .text_size(t.small_size)
                            .text_color(t.text_muted);
                        lines = lines.child(format!(
                            "{}: physical {} → {}, virtual {} → {}{}",
                            if o.dry { "Plan (nothing written)" } else { "Done" },
                            human_size(o.before.0),
                            human_size(o.after.0),
                            human_size(o.before.1),
                            human_size(o.after.1),
                            if o.fits { "" } else { " (still over)" }
                        ));
                        if o.lines.is_empty() {
                            lines = lines.child(
                                "Nothing to change: what is left is left alone on purpose (see the notes above)",
                            );
                        }
                        for d in o.lines.iter().take(60) {
                            lines = lines.child(d.clone());
                        }
                        if o.lines.len() > 60 {
                            lines = lines.child(format!("and {} more", o.lines.len() - 60));
                        }
                        for d in o.skipped.iter().filter(|d| !d.contains("under 16 pixels")) {
                            lines = lines.child(format!("Skipped {d}"));
                        }
                        for w in &o.warnings {
                            lines = lines
                                .child(div().text_color(t.warning).child(format!("Warning: {w}")));
                        }
                        el.child(lines)
                    }),
            );
        }
        body.into_any_element()
    }

    fn scan_tab(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.ws.is_none() {
            return self.needs_workspace(t);
        }
        let view = cx.entity().downgrade();
        let tol = segmented(
            "fm-tol",
            &[("1 cm", 1u32), ("5 cm", 5), ("25 cm", 25), ("1 m", 100)],
            self.tolerance,
            on_view(view, |this, v, _| this.tolerance = v),
            t,
        );
        let mut body = div()
            .id("fm-scan")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(16.))
            .flex()
            .flex_col();
        body = body
            .child(hint("Finds one ymap name in two resources, archetypes defined by more than one ytyp, and one archetype placed twice at one spot (in a file or across resources).", t))
            .child(
                div()
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(labelled("Stacked within", tol, t))
                    .child(button("fm-run-scan", "Scan", ButtonStyle::Primary, t).on_click(cx.listener(|this, _, _, cx| this.run_scan(cx)))),
            );
        let Some(found) = &self.scan else { return body.into_any_element() };
        if found.is_empty() {
            return body.child(hint("No duplicates or conflicts found.", t)).into_any_element();
        }
        let fixable = scan::in_file_fixes(found).values().map(Vec::len).sum::<usize>();
        if fixable > 0 {
            body = body.child(
                div().py(px(4.)).child(
                    button(
                        "fm-fix",
                        format!(
                            "Remove stacked copies ({} inside single files)",
                            thousands(fixable as u64)
                        ),
                        ButtonStyle::Danger,
                        t,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.fix_stacks(cx))),
                ),
            );
        }
        let mut last = None;
        let mut shown = 0;
        for (k, f) in found.iter().enumerate() {
            if last != Some(f.kind) {
                last = Some(f.kind);
                let n = found.iter().filter(|x| x.kind == f.kind).count();
                body = body.child(Self::kind_header(
                    ("fm-sh", k),
                    f.kind.label(),
                    n,
                    severity_color(f.severity, t),
                    f.kind.detail(),
                    t,
                ));
                shown = 0;
            }
            shown += 1;
            if shown > 500 {
                continue;
            }
            let at = f.at.iter().find_map(|l| l.position);
            body = body.child(
                div()
                    .id(("fm-s", k))
                    .py(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(t.ui_size)
                            .text_color(t.text)
                            .child(f.message.clone()),
                    )
                    .when_some(at, |el, p| {
                        el.child(
                            icon_button(("fm-go", k), Icon::Pin, t)
                                .tooltip(|_, cx| Tooltip::view("Go there", cx))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.viewport.read(cx).go_to(p);
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }
        body.into_any_element()
    }

    fn mapmods_tab(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div()
            .id("fm-mods")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(16.))
            .flex()
            .flex_col();

        // Vanilla removal.
        body = body
            .child(caption("Remove vanilla entities", t))
            .child(hint(
                format!(
                    "Select an entity in the world and queue it. Writing copies each game map file without the queued entities into the {EDITS_RESOURCE} resource, which then streams in place of the game's; entities from a resource's own map file are removed from that file (kept as .bak)."
                ),
                t,
            ))
            .child(
                div()
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(button("fm-queue", "Queue selected entity", ButtonStyle::Secondary, t).on_click(cx.listener(|this, _, _, cx| this.queue_selection(cx))))
                    .child(checkbox("fm-occ", "Remove the occlusion over them", self.occlusion, cx.listener(|this, _, _, cx| {
                        this.occlusion ^= true;
                        cx.notify();
                    }), t)),
            );
        for (k, r) in self.removals.iter().enumerate() {
            body = body.child(
                div()
                    .id(("fm-rm", k))
                    .py(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(t.ui_size)
                            .text_color(t.text)
                            .child(format!(
                                "{} #{} in {} at {:.1}, {:.1}, {:.1}",
                                r.archetype,
                                r.index,
                                r.ymap,
                                r.position[0],
                                r.position[1],
                                r.position[2]
                            )),
                    )
                    .child(icon_button(("fm-rm-x", k), Icon::Close, t).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if k < this.removals.len() {
                                this.removals.remove(k);
                            }
                            cx.notify();
                        },
                    ))),
            );
        }
        if !self.removals.is_empty() {
            body = body.child(
                div().py(px(4.)).child(
                    button(
                        "fm-write-rm",
                        format!(
                            "Write removal ymaps for {}",
                            plural(self.removals.len(), "entity", "entities")
                        ),
                        ButtonStyle::Primary,
                        t,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.write_removals(cx))),
                ),
            );
        }

        // Entity sets.
        body = body
            .child(caption("Interior entity sets", t))
            .child(hint("Select an interior instance (an MLO placed in a map file) and read it: switch which entity sets it shows by default, and its group and floor.", t))
            .child(div().py(px(4.)).child(button("fm-read-mlo", "Read selected interior", ButtonStyle::Secondary, t).on_click(cx.listener(|this, _, _, cx| this.edit_selected_interior(cx)))));
        if let Some(m) = &self.mlo {
            body = body.child(div().text_size(t.ui_size).text_color(t.text).child(format!(
                "{} (#{} in {}) · group {} · floor {}",
                m.archetype, m.index, m.ymap, m.group, m.floor
            )));
            for (k, (_, name, count, on)) in m.sets.iter().enumerate() {
                body = body.child(checkbox(
                    ("fm-set", k),
                    format!("{name} ({})", plural(*count, "entity", "entities")),
                    *on,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(s) = this.mlo.as_mut().and_then(|m| m.sets.get_mut(k)) {
                            s.3 = !s.3;
                        }
                        cx.notify();
                    }),
                    t,
                ));
            }
            if m.sets.is_empty() {
                body = body.child(hint("Its archetype has no entity sets.", t));
            }
            let view = cx.entity().downgrade();
            let floor = segmented(
                "fm-floor",
                &[("0", 0u32), ("1", 1), ("2", 2), ("3", 3), ("4", 4)],
                m.floor.min(4),
                on_view(view, |this, v, _| {
                    if let Some(m) = this.mlo.as_mut() {
                        m.floor = v;
                    }
                }),
                t,
            );
            body = body.child(labelled("Floor", floor, t)).child(
                div().py(px(4.)).child(
                    button(
                        "fm-save-mlo",
                        if m.source.is_some() {
                            "Save into its file"
                        } else {
                            "Save as a replacement ymap"
                        },
                        ButtonStyle::Primary,
                        t,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.save_interior(cx))),
                ),
            );
        }

        // Interior proxies.
        body = body
            .child(caption("Interior proxy order", t))
            .child(hint(
                format!("An interiorproxies.meta pins each interior's proxy number, so every player agrees which interior is which (people blinking or vanishing inside MLOs). It is written into the {PROXY_RESOURCE} resource with its manifest."),
                t,
            ));
        if self.ws.is_none() {
            body = body.child(hint("Open a workspace to list its interiors.", t));
        } else {
            body = body.child(
                div()
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        button(
                            "fm-find-int",
                            "List the resources' interiors",
                            ButtonStyle::Secondary,
                            t,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.find_interiors(cx))),
                    )
                    .child(div().w(px(160.)).child(labelled(
                        "Start at",
                        field(&self.proxy_start, t, window, cx),
                        t,
                    ))),
            );
            let ws = self.ws.as_ref();
            for (k, (name, r)) in self.proxies.iter().enumerate().take(MAX_ROWS) {
                let res = ws.and_then(|w| w.resources.get(*r)).map_or("", |r| r.name.as_str());
                body = body.child(
                    div()
                        .id(("fm-px", k))
                        .h(t.s(24.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_none()
                                .w(t.s(40.))
                                .text_size(t.small_size)
                                .text_color(t.text_faint)
                                .child(format!("{}", k + 1)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(t.mono_size)
                                .text_color(t.text)
                                .child(name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(t.small_size)
                                .text_color(t.text_faint)
                                .child(res.to_string()),
                        )
                        .child(icon_button(("fm-px-up", k), Icon::ArrowUp, t).on_click(
                            cx.listener(move |this, _, _, cx| {
                                if k > 0 {
                                    this.proxies.swap(k, k - 1);
                                }
                                cx.notify();
                            }),
                        ))
                        .child(icon_button(("fm-px-dn", k), Icon::ArrowDown, t).on_click(
                            cx.listener(move |this, _, _, cx| {
                                if k + 1 < this.proxies.len() {
                                    this.proxies.swap(k, k + 1);
                                }
                                cx.notify();
                            }),
                        )),
                );
            }
            if !self.proxies.is_empty() {
                body = body.child(
                    div().py(px(4.)).child(
                        button(
                            "fm-write-px",
                            "Write interiorproxies.meta",
                            ButtonStyle::Primary,
                            t,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.write_proxies(cx))),
                    ),
                );
            }
        }
        body.into_any_element()
    }

    fn merge_tab(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(ws) = &self.ws else { return self.needs_workspace(t) };
        let picked = self.merge_picked();
        let (files, bytes) = picked.iter().fold((0usize, 0u64), |(f, b), &i| {
            let r = &ws.resources[i];
            (f + r.assets.len(), b + r.stream_size())
        });
        let shown: Vec<usize> =
            (0..ws.resources.len()).filter(|&i| self.merge_shows(&ws.resources[i], cx)).collect();
        let mut list =
            div().id("fm-mlist").flex_1().min_h_0().overflow_y_scroll().flex().flex_col();
        for &i in shown.iter().take(MAX_ROWS) {
            let r = &ws.resources[i];
            let on = self.merge_pick.contains(&r.name.to_ascii_lowercase());
            let name = r.name.clone();
            list = list.child(
                div()
                    .id(("fm-mrow", i))
                    .flex_none()
                    .h(t.s(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(t.radius_small)
                    .cursor_pointer()
                    .when(on, |el| el.bg(t.selected_row))
                    .when(!on, |el| el.hover(|s| s.bg(t.hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.merge_toggle(&name, cx)))
                    .child(
                        div()
                            .flex_none()
                            .w(t.s(28.))
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .font_family(t.mono_font.clone())
                            .child(format!("{:>3}", i + 1)),
                    )
                    .child(checkbox(("fm-mon", i), "", on, |_, _, _| {}, t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(t.ui_size)
                            .text_color(if r.enabled { t.text } else { t.text_faint })
                            .child(r.label()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(t.s(120.))
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .text_right()
                            .child(format!(
                                "{} · {}",
                                thousands(r.assets.len() as u64),
                                human_size(r.stream_size())
                            )),
                    ),
            );
        }
        if shown.len() > MAX_ROWS {
            list =
                list.child(hint(format!("{} more", thousands((shown.len() - MAX_ROWS) as u64)), t));
        }
        if shown.is_empty() {
            list = list.child(hint("No resource matches the filter.", t));
        }
        let left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .px(px(16.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pb(px(4.))
                    .child(div().flex_1().min_w_0().child(field(&self.merge_filter, t, window, cx)))
                    .child(
                        button("fm-mall", "Pick shown", ButtonStyle::Ghost, t)
                            .on_click(cx.listener(|this, _, _, cx| this.merge_pick_shown(true, cx))),
                    )
                    .child(
                        button("fm-mnone", "Unpick shown", ButtonStyle::Ghost, t)
                            .on_click(cx.listener(|this, _, _, cx| this.merge_pick_shown(false, cx))),
                    ),
            )
            .child(div().flex_none().pb(px(4.)).text_size(t.small_size).text_color(t.text_faint).child(format!(
                "{} picked · {} streamed files · {} · merged in load order, later resources win",
                plural(picked.len(), "resource", "resources"),
                thousands(files as u64),
                human_size(bytes)
            )))
            .child(list);

        // The right side: name, options, actions and the report.
        let mut right = div()
            .id("fm-mright")
            .w(px(520.))
            .flex_none()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .px(px(16.))
            .border_l_1()
            .border_color(t.border)
            .child(caption("Merged resource", t))
            .child(labelled("Name", field(&self.merge_name, t, window, cx), t))
            .child(hint(
                format!(
                    "Made in {} inside the workspace; the sources are only read.",
                    merge::DEFAULT_CATEGORY
                ),
                t,
            ))
            .child(checkbox(
                "fm-mscripts",
                "Carry scripts (without it, resources that have scripts are left out)",
                self.merge_scripts,
                cx.listener(|this, _, _, cx| {
                    this.merge_scripts = !this.merge_scripts;
                    this.merge_plan = None;
                    cx.notify();
                }),
                t,
            ))
            .child(checkbox(
                "fm-madopt",
                "Switch the sources off and start it in their place",
                self.merge_adopt,
                cx.listener(|this, _, _, cx| {
                    this.merge_adopt = !this.merge_adopt;
                    cx.notify();
                }),
                t,
            ))
            .child(checkbox(
                "fm-mkeepdeps",
                "Keep dependencies nothing in the workspace provides",
                self.merge_keep_deps,
                cx.listener(|this, _, _, cx| {
                    this.merge_keep_deps = !this.merge_keep_deps;
                    this.merge_plan = None;
                    cx.notify();
                }),
                t,
            ))
            .child(checkbox(
                "fm-mreplace",
                "Replace an earlier merge of this name",
                self.merge_replace,
                cx.listener(|this, _, _, cx| {
                    this.merge_replace = !this.merge_replace;
                    this.merge_plan = None;
                    cx.notify();
                }),
                t,
            ))
            .child(
                div()
                    .py(px(6.))
                    .flex()
                    .gap(px(6.))
                    .child(
                        button("fm-mdry", "Preview (dry run)", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.run_merge(false, cx))),
                    )
                    .child(
                        button("fm-mgo", "Merge", ButtonStyle::Primary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.run_merge(true, cx))),
                    ),
            );
        let Some(plan) = &self.merge_plan else {
            right = right.child(hint(
                "Pick two or more resources on the left, name the result, and preview: the report shows which copy of each shared file is kept, what is left out and why, and the merged manifest.",
                t,
            ));
            return div().flex_1().min_h_0().flex().child(left).child(right).into_any_element();
        };
        let kept: usize = plan.sources.iter().map(|s| s.kept).sum();
        let identical = plan.overrides.iter().filter(|o| o.identical).count();
        right = right
            .child(caption(if self.merge_written { "Written" } else { "Dry run" }, t))
            .child(value_row("Destination", plan.dest.display().to_string(), t))
            .child(value_row(
                "Files",
                format!(
                    "{} ({} streamed) · {}",
                    thousands(plan.copies.len() as u64),
                    thousands(kept as u64),
                    human_size(plan.bytes())
                ),
                t,
            ))
            .child(value_row(
                "Overridden",
                format!(
                    "{} ({} identical)",
                    plural(plan.overrides.len(), "name", "names"),
                    thousands(identical as u64)
                ),
                t,
            ))
            .when(plan.replaces, |el| el.child(hint("Replaces the earlier merge of this name.", t)))
            .child(caption("Sources, in load order", t));
        for (k, src) in plan.sources.iter().enumerate() {
            right = right.child(
                div()
                    .flex()
                    .gap(px(8.))
                    .text_size(t.small_size)
                    .child(
                        div()
                            .flex_none()
                            .w(t.s(28.))
                            .text_color(t.text_faint)
                            .child(format!("#{}", src.order + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if src.left_out.is_some() { t.danger } else { t.text })
                            .child(src.label.clone()),
                    )
                    .child(div().flex_none().text_color(t.text_faint).child(
                        if src.left_out.is_some() {
                            if src.escrowed {
                                "left out (escrowed)"
                            } else {
                                "left out (see findings)"
                            }
                            .to_string()
                        } else {
                            format!("{} of {} kept", src.kept, src.streamed)
                        },
                    ))
                    .id(("fm-msrc", k)),
            );
        }
        if !plan.notes.is_empty() {
            right = right.child(caption("Findings", t));
            for n in &plan.notes {
                right = right.child(
                    div()
                        .py(px(2.))
                        .text_size(t.small_size)
                        .text_color(severity_color(n.severity, t))
                        .child(format!("{}: {}", n.severity.label(), n.message)),
                );
            }
        }
        if !plan.outside.is_empty() {
            right = right.child(caption("Also streamed outside the merge", t));
            for o in plan.outside.iter().take(MAX_ROWS) {
                right = right.child(
                    div()
                        .text_size(t.small_size)
                        .text_color(if o.changes { t.warning } else { t.text_muted })
                        .child(format!(
                            "{} · {} {}{}",
                            o.name,
                            o.label,
                            if o.after {
                                "starts after: it wins"
                            } else {
                                "starts before: the merge wins"
                            },
                            if o.changes { " (winner changes)" } else { "" }
                        )),
                );
            }
        }
        if !plan.overrides.is_empty() {
            right = right.child(caption("Overridden names", t));
            for o in plan.overrides.iter().take(MAX_ROWS) {
                let losers: Vec<&str> =
                    o.losers.iter().map(|(k, _)| plan.sources[*k].name.as_str()).collect();
                right = right.child(
                    div()
                        .flex()
                        .flex_col()
                        .py(px(2.))
                        .child(
                            div()
                                .text_size(t.ui_size)
                                .font_family(t.mono_font.clone())
                                .text_color(if o.identical { t.text_muted } else { t.text })
                                .child(o.name.clone()),
                        )
                        .child(div().text_size(t.small_size).text_color(t.text_faint).child(
                            format!(
                                "{} wins over {}{}",
                                plan.sources[o.winner.0].name,
                                losers.join(", "),
                                if o.identical { " · identical" } else { "" }
                            ),
                        )),
                );
            }
            if plan.overrides.len() > MAX_ROWS {
                right = right.child(hint(
                    format!("{} more", thousands((plan.overrides.len() - MAX_ROWS) as u64)),
                    t,
                ));
            }
        }
        let text = plan.manifest.clone();
        let cfg = plan.config_lines();
        let cfg_shown = cfg.clone();
        right = right
            .child(caption("server.cfg: start order", t))
            .child(
                div()
                    .p(px(8.))
                    .rounded(t.radius_small)
                    .bg(t.base)
                    .border_1()
                    .border_color(t.border)
                    .font_family(t.mono_font.clone())
                    .text_size(t.mono_size)
                    .text_color(t.text)
                    .children(
                        cfg_shown.lines().map(|l| div().child(SharedString::from(l.to_string()))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(caption("fxmanifest.lua", t))
                    .child(div().flex_1())
                    .child(button("fm-mcopy", "Copy", ButtonStyle::Ghost, t).on_click(
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                        },
                    ))
                    .child(
                        button("fm-mcfg", "Copy server.cfg lines", ButtonStyle::Ghost, t).on_click(
                            move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(cfg.clone()))
                            },
                        ),
                    ),
            )
            .child(
                div()
                    .mb(px(8.))
                    .p(px(8.))
                    .rounded(t.radius_small)
                    .bg(t.base)
                    .border_1()
                    .border_color(t.border)
                    .font_family(t.mono_font.clone())
                    .text_size(t.mono_size)
                    .text_color(t.text)
                    .children(
                        plan.manifest
                            .lines()
                            .map(|l| div().child(SharedString::from(l.to_string()))),
                    ),
            );
        div().flex_1().min_h_0().flex().child(left).child(right).into_any_element()
    }

    fn coords_tab(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity().downgrade();
        let decimals = segmented(
            "fm-dec",
            &[("1", 1usize), ("2", 2), ("3", 3), ("4", 4)],
            self.decimals,
            on_view(view, |this, v, _| this.decimals = v),
            t,
        );
        let mut body = div()
            .id("fm-coords")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(16.))
            .flex()
            .flex_col();
        body = body.child(labelled("Decimals", decimals, t));
        let Some((p, h, from)) = self.current_point(cx) else {
            return body.child(hint("The world is not open yet.", t)).into_any_element();
        };
        body = body.child(caption("Position", t)).child(hint(
            format!("From the {from}: select an entity to use its position and heading, deselect to use the camera's."),
            t,
        ));
        for form in coords::Form::ALL {
            let text = coords::format(form, p, h, self.decimals);
            body = body.child(value_row(form.label(), text, t));
        }
        body = body.child(
            div()
                .py(px(6.))
                .flex()
                .gap(px(6.))
                .child(button("fm-add-pt", "Add to list", ButtonStyle::Secondary, t).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.points.push((p, h));
                        cx.notify();
                    }),
                ))
                .when(!self.points.is_empty(), |el| {
                    let list = coords::list(&self.points, self.decimals);
                    el.child(button("fm-copy-list", "Copy list", ButtonStyle::Primary, t).on_click(
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(list.clone()))
                        },
                    ))
                    .child(
                        button("fm-clear-pts", "Clear", ButtonStyle::Ghost, t).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.points.clear();
                                cx.notify();
                            }),
                        ),
                    )
                }),
        );
        if !self.points.is_empty() {
            body = body.child(
                div()
                    .p(px(8.))
                    .rounded(t.radius_small)
                    .bg(t.base)
                    .border_1()
                    .border_color(t.border)
                    .font_family(t.mono_font.clone())
                    .text_size(t.mono_size)
                    .text_color(t.text)
                    .children(
                        coords::list(&self.points, self.decimals)
                            .lines()
                            .map(|l| div().child(SharedString::from(l.to_string()))),
                    ),
            );
        }
        body.into_any_element()
    }
}

/// A label, a value in the mono font and a button to copy it.
fn value_row(label: &'static str, value: String, t: &Theme) -> AnyElement {
    let shown: SharedString = value.clone().into();
    div()
        .min_h(t.s(30.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .flex_none()
                .w(t.s(96.))
                .text_size(t.ui_size)
                .text_color(t.text_muted)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h(t.s(26.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(t.radius_small)
                .bg(t.base)
                .border_1()
                .border_color(t.border)
                .font_family(t.mono_font.clone())
                .text_size(t.mono_size)
                .text_color(t.text)
                .truncate()
                .child(shown),
        )
        .child(
            icon_button(SharedString::from(format!("fm-copy-{label}")), Icon::Copy, t)
                .tooltip(|_, cx| Tooltip::view("Copy", cx))
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(value.clone()))
                }),
        )
        .into_any_element()
}

impl Focusable for FivemView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FivemView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        // A workspace saved in an earlier session is found when the world loads its files.
        if self.ws.is_none()
            && self.busy.is_none()
            && let Some(root) = athanor_fivem::workspace::active_root()
        {
            self.open(root, false, cx);
        }
        let labels: Vec<&'static str> = Tab::ALL.iter().map(|t| t.label()).collect();
        let current = Tab::ALL.iter().position(|&x| x == self.tab).unwrap_or(0);
        let view = cx.entity().downgrade();
        let strip = tabs(
            "fivem-tab",
            &labels,
            current,
            on_view(view, |this, ix: usize, _| this.tab = Tab::ALL[ix]),
            &t,
        );
        let body = match self.tab {
            Tab::Workspace => self.workspace_tab(&t, cx),
            Tab::Manifest => self.manifest_tab(&t, cx),
            Tab::Budget => self.budget_tab(&t, cx),
            Tab::Scan => self.scan_tab(&t, cx),
            Tab::Addons => self.addons_tab(&t, cx),
            Tab::MapMods => self.mapmods_tab(&t, window, cx),
            Tab::Merge => self.merge_tab(&t, window, cx),
            Tab::Coordinates => self.coords_tab(&t, cx),
        };
        div()
            .id("fivem")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(t.surface)
            .child(div().flex_none().px(px(16.)).pt(px(8.)).child(strip))
            .child(self.toolbar(&t, cx))
            .children(self.summary_banner(&t, cx))
            .child(div().flex_1().min_h_0().flex().flex_col().pb(px(8.)).child(body))
    }
}
