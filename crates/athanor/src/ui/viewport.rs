//! A 3D viewport in the window: the renderer runs on its own thread and device, and each paint
//! composites its newest frame through a shared texture.
//!
//! The game is opened in the background when the view is created. Until it is ready the
//! viewport shows the test cube; then it flies through the world. Controls, as CodeWalker's:
//! drag with the left button to look; drag with the right button to run the clock when
//! "Control time of day" is on, and to look otherwise; WASD to move, Q and E (or Space) for
//! down and up, Shift to go faster, Ctrl to go slower, the wheel to change speed.
//!
//! Editing: click an entity to select it. Arrow keys move it across the ground relative to the
//! view and Page Up and Page Down raise and lower it (Shift for metre steps), comma and period
//! turn it, F frames it, Escape deselects, Ctrl+Z and Ctrl+Y undo and redo, and Ctrl+S writes
//! the edited map files to the project folder.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crate::world::grass::{GrassMode, GrassTool};
use athanor_formats::map_write::LodLightFields;
use athanor_render::{
    Deletion, GizmoEdit, ItemSelection, SaveResult, Selection, Viewport, ViewportStats,
};
use athanor_theme::{Theme, to_rgba_f32};
use athanor_world::items::{ItemData, ItemKind, ItemRef};
use athanor_world::{Assets, Camera, EntityFields, EntityRef};
use gpui::{
    Context, DirectXRenderer, DirectXSource, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, KeyUpEvent, ModifiersChangedEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, ScrollWheelEvent, SharedDirectXFence,
    SharedDirectXSurface, SurfaceSource, Window, div, gpu_canvas, prelude::*, px,
};
use windows::Win32::Foundation::HANDLE;

use crate::state::{AppState, StateEvent};
use crate::world::bridge;

/// Where opening the game has got to.
#[derive(Clone)]
enum Load {
    Working(&'static str),
    Ready(Assets, String, Vec<String>),
    Failed(String),
}

/// The DLC packs among the opened archives, in load order.
fn dlc_levels(fs: &athanor_game::GameFs) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for i in 0..fs.archive_count() {
        let p = fs.archive_path(i).to_ascii_lowercase();
        if let Some(rest) = p.split("dlcpacks\\").nth(1)
            && let Some(pack) = rest.split('\\').next()
            && !pack.is_empty()
            && seen.insert(pack.to_string())
        {
            out.push(pack.to_string());
        }
    }
    out
}

fn open_game(state: Arc<Mutex<Load>>, opts: athanor_game::OpenOptions) {
    let set = |l: Load| *state.lock().unwrap_or_else(|e| e.into_inner()) = l;
    let run = || -> anyhow::Result<(Assets, String, Vec<String>)> {
        set(Load::Working("Finding the game folder…"));
        let dir = athanor_cli::game::find_game_dir(None)?;
        set(Load::Working("Reading keys from GTA5.exe…"));
        let (keys, _) = athanor_cli::game::load_keys(Some(&dir), &Default::default())?;
        set(Load::Working("Opening archives…"));
        let t = std::time::Instant::now();
        let fs = athanor_game::GameFs::open_with(&dir, keys, &opts)?;
        set(Load::Working("Indexing archetypes and map files…"));
        let world = athanor_game::WorldIndex::build(&fs);
        let summary = format!(
            "{} archives, {} files, {} archetypes, {} map files in {:.1}s",
            fs.report.archives,
            fs.report.files,
            world.archetypes.len(),
            world.ymaps.len(),
            t.elapsed().as_secs_f32()
        );
        let dlc = dlc_levels(&fs);
        Ok((Assets::new(Arc::new(fs), Arc::new(world)), summary, dlc))
    };
    match run() {
        Ok((a, s, d)) => set(Load::Ready(a, s, d)),
        Err(e) => set(Load::Failed(format!("{e:#}"))),
    }
}

/// The open options the world settings ask for.
fn content_options(w: &athanor_settings::World) -> athanor_game::OpenOptions {
    athanor_game::OpenOptions { mods: w.mods, dlc: w.dlc, dlc_level: w.dlc_level.clone() }
}

/// Opens the game on its own thread.
/// Whether a key the view noted as down is still held: letters, digits and space are asked of
/// the keyboard; any other name counts as held until its release arrives.
fn key_held(name: &str) -> bool {
    let vk = match name.as_bytes() {
        [c] if c.is_ascii_alphanumeric() => u16::from(c.to_ascii_uppercase()),
        _ if name == "space" => 0x20,
        _ => return true,
    };
    // SAFETY: a plain query of the keyboard's state.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(i32::from(vk)) < 0 }
}

fn start_load(opts: athanor_game::OpenOptions) -> Arc<Mutex<Load>> {
    let load = Arc::new(Mutex::new(Load::Working("Starting…")));
    let l = load.clone();
    let _ = std::thread::Builder::new().name("open-game".into()).spawn(move || open_game(l, opts));
    load
}

/// One edit, for undo and redo.
#[derive(Debug, Clone, Copy)]
#[allow(clippy::large_enum_variant)]
pub enum EditStep {
    Entity {
        entity: EntityRef,
        before: EntityFields,
        after: EntityFields,
    },
    Item {
        item: ItemRef,
        before: ItemData,
        after: ItemData,
    },
    LodLight {
        item: ItemRef,
        before: LodLightFields,
        after: LodLightFields,
    },
    /// An entity deleted, with the object's other levels of detail when `lods`.
    Delete {
        entity: EntityRef,
        lods: bool,
    },
    /// A collision file's makeup changed: its recorded states before and after.
    Collision {
        name: u32,
        before: u32,
        after: u32,
    },
    /// An entity placed in the map; undoing it deletes it.
    Add {
        entity: EntityRef,
    },
    /// The steps under this one, so many, are one edit: a selection of several moved
    /// together. Undone and redone as one.
    Group(usize),
}

impl EditStep {
    /// Puts back the fields before (`undo`) or after the step. False when the engine has no
    /// such entity or item now.
    fn apply(&self, vp: &Viewport, undo: bool) -> bool {
        match *self {
            EditStep::Entity { entity, before, after } => {
                bridge::edit_entity(vp, entity, if undo { before } else { after })
            }
            EditStep::Item { item, before, after } => {
                vp.edit_item(item, if undo { before } else { after });
                true
            }
            EditStep::LodLight { item, before, after } => {
                vp.set_lod_light(item, if undo { before } else { after });
                true
            }
            EditStep::Delete { entity, lods } => {
                if undo {
                    vp.undelete_entity(entity, lods);
                } else {
                    vp.delete_entity(entity, lods);
                }
                true
            }
            EditStep::Add { entity } => {
                if undo {
                    vp.delete_entity(entity, false);
                } else {
                    vp.undelete_entity(entity, false);
                }
                true
            }
            EditStep::Collision { name, before, after } => {
                vp.restore_collision(name, if undo { before } else { after });
                true
            }
            EditStep::Group(_) => true,
        }
    }
}

/// Keeps the steps `keep` holds for. A group shrinks to its steps left, and goes with one or
/// none.
fn retain_steps(steps: &mut Vec<EditStep>, keep: impl Fn(&EditStep) -> bool) {
    if steps.iter().all(|s| matches!(s, EditStep::Group(_)) || keep(s)) {
        return;
    }
    let old = std::mem::take(steps);
    let mut kept: Vec<bool> = Vec::with_capacity(old.len());
    for s in old {
        let k = match s {
            EditStep::Group(n) => {
                let left = kept.iter().rev().take(n).filter(|k| **k).count();
                if left > 1 {
                    steps.push(EditStep::Group(left));
                }
                left > 1
            }
            s => {
                let k = keep(&s);
                if k {
                    steps.push(s);
                }
                k
            }
        };
        kept.push(k);
    }
}

/// How many steps Undo or Redo takes to go through `steps`: a group is one.
fn step_count(steps: &[EditStep]) -> usize {
    let (mut n, mut i) = (0, steps.len());
    while i > 0 {
        i -= 1;
        if let EditStep::Group(k) = steps[i] {
            i = i.saturating_sub(k);
        }
        n += 1;
    }
    n
}

/// Something the world view shows outside the canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewportEvent {
    /// The selection or its fields changed.
    Selection,
    /// Edited map files were written.
    Saved(Vec<std::path::PathBuf>),
}

impl EventEmitter<ViewportEvent> for ViewportView {}

pub struct ViewportView {
    state: Entity<AppState>,
    viewport: Rc<RefCell<Option<Viewport>>>,
    error: Rc<RefCell<Option<String>>>,
    load: Arc<Mutex<Load>>,
    world_set: bool,
    summary: Option<String>,
    dlc: Vec<String>,
    /// The button held for a drag, and where the pointer was.
    drag: Option<(MouseButton, Point<Pixels>)>,
    /// Where a left press started, to tell a click from a drag.
    press: Option<Point<Pixels>>,
    /// The canvas's bounds in window pixels: origin x, y, width, height.
    bounds: Rc<Cell<[f32; 4]>>,
    notice: Option<String>,
    keys: HashSet<String>,
    shift: bool,
    ctrl: bool,
    /// A check of the held keys against the keyboard runs while any is held; see
    /// [`Self::watch_keys`].
    watching_keys: bool,
    speed: f32,
    focus: FocusHandle,
    colors: ([f32; 4], [f32; 4]),
    undo: Vec<EditStep>,
    redo: Vec<EditStep>,
    last_selection: Option<(EntityRef, EntityFields)>,
    last_item: Option<ItemSelection>,
    last_extra: usize,
    /// A left press grabbed the selection widget.
    gizmo_drag: bool,
    /// The grass brush, and whether a left press is painting with it.
    grass: GrassTool,
    grass_stroke: bool,
    /// What the game was opened with: mods, DLC and the DLC level.
    content: athanor_game::OpenOptions,
    /// The camera was placed once; a reopen keeps it where it is.
    placed: bool,
    /// The status bar's counts and when they were made: redrawn four times a second, so the
    /// numbers can be read and the line does not shake.
    status_cache: RefCell<Option<(std::time::Instant, String)>>,
    _sub: gpui::Subscription,
}

impl ViewportView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let t = cx.global::<Theme>();
        let colors = (to_rgba_f32(t.viewport), to_rgba_f32(t.accent));
        let content = content_options(&state.read(cx).settings.world);
        let load = start_load(content.clone());
        let speed = state.read(cx).settings.viewer.camera_speed;
        let sub = cx.subscribe(&state, |this, _, e: &StateEvent, cx| match e {
            StateEvent::Settings => {
                this.apply_options(cx);
                let now = content_options(&this.state.read(cx).settings.world);
                if now != this.content {
                    this.reopen(now, cx);
                }
            }
            StateEvent::Reload => {
                let now = content_options(&this.state.read(cx).settings.world);
                this.reopen(now, cx);
            }
            StateEvent::ShowModel => {}
        });
        Self {
            state,
            viewport: Rc::default(),
            error: Rc::default(),
            load,
            world_set: false,
            summary: None,
            dlc: Vec::new(),
            drag: None,
            press: None,
            bounds: Rc::new(Cell::new([0., 0., 1., 1.])),
            notice: None,
            keys: HashSet::new(),
            shift: false,
            ctrl: false,
            watching_keys: false,
            speed,
            focus: cx.focus_handle(),
            colors,
            undo: Vec::new(),
            redo: Vec::new(),
            last_selection: None,
            last_item: None,
            last_extra: 0,
            gizmo_drag: false,
            grass: GrassTool::default(),
            grass_stroke: false,
            content,
            placed: false,
            status_cache: RefCell::new(None),
            _sub: sub,
        }
    }

    /// Runs `f` on the renderer once it has started.
    pub fn with<R>(&self, f: impl FnOnce(&Viewport) -> R) -> Option<R> {
        self.viewport.borrow().as_ref().map(f)
    }

    pub fn stats(&self) -> Option<ViewportStats> {
        self.with(Viewport::stats)
    }

    pub fn error(&self) -> Option<String> {
        self.error.borrow().clone().or_else(|| self.stats().and_then(|s| s.error))
    }

    /// The opened game, once it is open.
    pub fn assets(&self) -> Option<Assets> {
        match &*self.load.lock().unwrap_or_else(|e| e.into_inner()) {
            Load::Ready(a, ..) => Some(a.clone()),
            _ => None,
        }
    }

    pub fn is_world_ready(&self) -> bool {
        self.world_set
    }

    /// The DLC packs, oldest first: the game's list once the renderer has it, else the packs
    /// among the opened archives.
    pub fn dlc_levels(&self) -> Vec<String> {
        match self.with(Viewport::available_dlc_levels) {
            Some(l) if !l.is_empty() => l,
            _ => self.dlc.clone(),
        }
    }

    /// The game's weather types, once its timecycle has loaded.
    pub fn weathers(&self) -> Vec<String> {
        self.with(Viewport::available_weathers).unwrap_or_default()
    }

    /// The game's cloud settings, once loaded.
    pub fn clouds(&self) -> Vec<String> {
        self.with(Viewport::available_clouds).unwrap_or_default()
    }

    /// Selects an entity of a loaded map file.
    pub fn select_entity(&mut self, r: EntityRef, cx: &mut Context<Self>) {
        self.with(|vp| vp.select(r));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Records steps as one edit, dropping the oldest past 500 but none of these.
    fn push_steps(&mut self, steps: Vec<EditStep>) {
        let n = steps.len();
        if n == 0 {
            return;
        }
        self.undo.extend(steps);
        if n > 1 {
            self.undo.push(EditStep::Group(n));
        }
        let over = self.undo.len().saturating_sub(500.max(n + 1));
        self.undo.drain(..over);
        self.redo.clear();
    }

    /// Records what deleting a selection of several did.
    fn note_deletion(&mut self, d: Deletion) {
        for r in &d.interiors {
            self.drop_interior_steps(r.instance());
        }
        let lods = d.lods;
        let entities = d.entities.iter().map(|&entity| EditStep::Delete { entity, lods });
        let files = d.collision.iter().map(|c| EditStep::Collision {
            name: c.name,
            before: c.before,
            after: c.after,
        });
        self.push_steps(entities.chain(files).collect());
        let mut text = format!("Deleted {} selected", d.count);
        if d.lasting > 0 {
            text.push_str(&format!(". Undo does not bring back {} of them", d.lasting));
        }
        if d.kept > 0 {
            text.push_str(&format!(". {} could not be deleted", d.kept));
        }
        self.notice = Some(text);
    }

    /// Hides the selected entity, with `lods` the object's other levels of detail too. With
    /// several things selected, deletes them all as one undo step.
    pub fn delete_selected(&mut self, lods: bool, cx: &mut Context<Self>) {
        if self.extra_count() > 0 {
            self.with(|vp| vp.delete_selection(lods));
            cx.notify();
            return;
        }
        if let Some(s) = self.selection() {
            if let Some((_, k)) = s.entity.interior_parts() {
                self.mlo_edit(s.entity, athanor_world::edit::MloOp::RemoveEntity(k), cx);
                self.with(Viewport::deselect);
                self.notice = Some(format!("Deleted {}", s.archetype_name));
            } else {
                let lods = lods && s.lod.levels > 1;
                self.with(|vp| vp.delete_entity(s.entity, lods));
                self.undo.push(EditStep::Delete { entity: s.entity, lods });
                self.redo.clear();
                self.notice = Some(match (lods, &s.lod.parent) {
                    (true, _) => {
                        format!(
                            "Deleted {} at all {} levels of detail",
                            s.archetype_name, s.lod.levels
                        )
                    }
                    (false, Some((_, p))) if s.lod.levels > 1 => format!(
                        "Deleted {}. Its LOD model {p} is left and shows in its place: Ctrl+Z, then Shift+Delete removes both",
                        s.archetype_name
                    ),
                    _ => format!("Deleted {}", s.archetype_name),
                });
            }
            cx.emit(ViewportEvent::Selection);
            cx.notify();
        }
    }

    /// Changes the interior `r` is in or is. Undo steps on that interior's entities go, as
    /// their indices in it may no longer hold.
    pub fn mlo_edit(
        &mut self,
        r: EntityRef,
        op: athanor_world::edit::MloOp,
        cx: &mut Context<Self>,
    ) {
        self.drop_interior_steps(r.instance());
        self.with(|vp| vp.mlo_edit(r, op));
        cx.notify();
    }

    fn drop_interior_steps(&mut self, inst: EntityRef) {
        let other = |s: &EditStep| {
            !matches!(s, EditStep::Entity { entity, .. }
                if entity.interior_parts().is_some() && entity.instance() == inst)
        };
        retain_steps(&mut self.undo, other);
        retain_steps(&mut self.redo, other);
    }

    /// Places an archetype, by name hash, on what the middle of the view looks at.
    pub fn add_entity(&mut self, archetype: u32, cx: &mut Context<Self>) {
        self.notice = Some(if self.world_set {
            self.with(|vp| vp.add_entity(archetype, None));
            "Adding…".into()
        } else {
            "The world has not loaded yet".into()
        });
        cx.notify();
    }

    pub fn camera(&self) -> Option<Camera> {
        self.with(Viewport::camera)
    }

    pub fn selection(&self) -> Option<Selection> {
        self.with(Viewport::selection).flatten()
    }

    /// The selected item when the selection mode picks something other than entities.
    /// How many are selected besides the one the widget is on.
    pub fn extra_count(&self) -> usize {
        self.with(Viewport::extra_count).unwrap_or(0)
    }

    pub fn item_selection(&self) -> Option<ItemSelection> {
        self.with(Viewport::item_selection).flatten()
    }

    pub fn set_notice(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
        cx.notify();
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn load_summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }

    /// Opens the game again, as CodeWalker does when the mods or DLC options change.
    fn reopen(&mut self, opts: athanor_game::OpenOptions, cx: &mut Context<Self>) {
        self.content = opts.clone();
        self.load = start_load(opts);
        self.world_set = false;
        self.undo.clear();
        self.redo.clear();
        self.notice = Some("Reopening the game with the new content options…".into());
        cx.notify();
    }

    fn apply_options(&mut self, cx: &mut Context<Self>) {
        let s = &self.state.read(cx).settings;
        let (w, v) = (&s.world, &s.viewer);
        if let Some(vp) = self.viewport.borrow().as_ref() {
            bridge::apply(vp, w, v);
            bridge::set_time_of_day(vp, w.time_of_day);
        }
        let t = cx.global::<Theme>();
        let colors = (to_rgba_f32(t.viewport), to_rgba_f32(t.accent));
        if colors != self.colors {
            self.colors = colors;
            if let Some(vp) = self.viewport.borrow().as_ref() {
                vp.set_colors(colors.0, colors.1);
            }
        }
    }

    /// While movement keys are held, checks them against the keyboard itself every few frames
    /// and lets go of those no longer down. A key's release only reaches the view while it has
    /// focus: one held while the toolbar, a panel, a menu or another window took focus never
    /// came up, and the camera kept flying.
    fn watch_keys(&mut self, cx: &mut Context<Self>) {
        if self.watching_keys {
            return;
        }
        self.watching_keys = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(30)).await;
                let go_on = this
                    .update(cx, |this, _| {
                        // Another program in front: what is typed there does not fly the view.
                        if !app_in_front() {
                            this.release_keys();
                            this.watching_keys = false;
                            return false;
                        }
                        let (keys, shift, ctrl) = (this.keys.len(), this.shift, this.ctrl);
                        this.keys.retain(|k| key_held(k));
                        this.shift &= vk_down(VK_SHIFT.0);
                        this.ctrl &= vk_down(VK_CONTROL.0);
                        if this.keys.len() != keys || this.shift != shift || this.ctrl != ctrl {
                            this.update_motion();
                        }
                        let held = !this.keys.is_empty() || this.shift || this.ctrl;
                        this.watching_keys = held;
                        held
                    })
                    .unwrap_or(false);
                if !go_on {
                    break;
                }
            }
        })
        .detach();
    }

    /// Lets go of every key.
    fn release_keys(&mut self) {
        if !self.keys.is_empty() || self.shift || self.ctrl {
            self.keys.clear();
            self.shift = false;
            self.ctrl = false;
            self.update_motion();
        }
    }

    fn update_motion(&mut self) {
        // Keys let go while another control had the keyboard sent their release there.
        self.keys.retain(|k| key_held(k));
        let k = |c: &str| self.keys.contains(c) as i32 as f32;
        let mut speed = self.speed;
        if self.shift {
            speed *= 5.;
        }
        if self.ctrl {
            speed *= 0.2;
        }
        let right = k("d") - k("a");
        let fwd = k("w") - k("s");
        let up = k("e").max(k("space")) - k("q");
        if let Some(vp) = self.viewport.borrow().as_ref() {
            vp.set_motion(right * speed, fwd * speed, up * speed);
        }
    }

    /// A window point in the view's -1..1 coordinates, y up.
    fn norm(&self, at: Point<Pixels>) -> (f32, f32) {
        let [x, y, w, h] = self.bounds.get();
        ((f32::from(at.x) - x) / w * 2. - 1., 1. - (f32::from(at.y) - y) / h * 2.)
    }

    fn click(&self, at: Point<Pixels>) {
        let (nx, ny) = self.norm(at);
        if let Some(vp) = self.viewport.borrow().as_ref() {
            // Ctrl+Shift adds to the selection or takes out of it, as in CodeWalker.
            if self.ctrl && self.shift {
                vp.pick_add(nx, ny);
            } else {
                vp.pick(nx, ny);
            }
        }
    }

    /// Sets the selected entity's fields, keeping the step for undo.
    pub fn edit_selected(&mut self, f: EntityFields, cx: &mut Context<Self>) {
        let Some(sel) = self.selection() else { return };
        if sel.fields == f {
            return;
        }
        self.with(|vp| vp.edit(f));
        self.undo.push(EditStep::Entity { entity: sel.entity, before: sel.fields, after: f });
        if self.undo.len() > 500 {
            self.undo.remove(0);
        }
        self.redo.clear();
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Writes a map item's data, as one undoable step.
    pub fn edit_item(
        &mut self,
        item: ItemRef,
        before: ItemData,
        after: ItemData,
        cx: &mut Context<Self>,
    ) {
        if before == after {
            return;
        }
        self.with(|vp| vp.edit_item(item, after));
        self.undo.push(EditStep::Item { item, before, after });
        if self.undo.len() > 500 {
            self.undo.remove(0);
        }
        self.redo.clear();
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Writes a LOD light's fields, as one undoable step.
    pub fn set_lod_light(
        &mut self,
        item: ItemRef,
        before: LodLightFields,
        after: LodLightFields,
        cx: &mut Context<Self>,
    ) {
        if before == after {
            return;
        }
        self.with(|vp| vp.set_lod_light(item, after));
        self.undo.push(EditStep::LodLight { item, before, after });
        if self.undo.len() > 500 {
            self.undo.remove(0);
        }
        self.redo.clear();
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    pub fn grass_tool(&self) -> GrassTool {
        self.grass
    }

    /// Sets the grass brush; the viewport shows its sphere while it paints or erases.
    pub fn set_grass_tool(&mut self, tool: GrassTool, cx: &mut Context<Self>) {
        self.grass = tool;
        let radius = (tool.mode != GrassMode::Off).then_some(tool.brush.radius);
        self.with(|vp| vp.set_grass_brush(radius));
        cx.notify();
    }

    /// One brush stroke at a point of the canvas.
    fn grass_at(&self, at: Point<Pixels>) {
        let (nx, ny) = self.norm(at);
        let g = self.grass;
        self.with(|vp| match g.mode {
            GrassMode::Paint => vp.paint_grass(nx, ny, g.brush),
            GrassMode::Erase => vp.erase_grass(nx, ny, g.brush.radius, g.selected_only),
            GrassMode::Off => {}
        });
    }

    /// Ends a brush stroke. False when none was going.
    fn end_grass_stroke(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.grass_stroke) {
            return false;
        }
        cx.emit(ViewportEvent::Selection);
        cx.notify();
        true
    }

    /// Adds an empty grass batch on the ground at the middle of the view, and selects it.
    pub fn add_grass_batch(&mut self, archetype: &str, cx: &mut Context<Self>) {
        self.with(|vp| vp.add_grass_batch(0.0, 0.0, archetype));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Sets a grass batch's own fields. Its instances are kept.
    pub fn set_grass_batch(
        &mut self,
        item: ItemRef,
        fields: athanor_formats::map_write::GrassBatchFields,
        cx: &mut Context<Self>,
    ) {
        self.with(|vp| vp.set_grass_batch(item, fields));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Splits a grass batch into smaller ones, down to `min_radius`.
    pub fn split_grass_batch(&mut self, item: ItemRef, min_radius: f32, cx: &mut Context<Self>) {
        self.with(|vp| vp.split_grass_batch(item, min_radius));
        self.notice = Some("Split the grass batch".into());
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Places a new map item of `kind` ten metres in front of the camera.
    /// Places a new item on the ground under the mouse, or the middle of the view when the
    /// mouse is not over it (ten metres ahead when no ground is near), and selects it.
    pub fn add_item(&mut self, kind: ItemKind, cx: &mut Context<Self>) {
        let Some(c) = self.camera() else { return };
        let p = c.position + c.forward() * 10.0;
        self.with(|vp| vp.place_item(kind, vp.mouse(), p));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Adds a collision polygon (`poly`) or bound of a type to the selected collision file,
    /// on the ground under the mouse, and selects it.
    pub fn add_collision_part(&mut self, poly: bool, ty: u8, cx: &mut Context<Self>) {
        self.with(|vp| vp.add_collision_part(poly, ty, vp.mouse()));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Selects what holds the selected collision part: its bound, then its file.
    pub fn collision_up(&mut self, cx: &mut Context<Self>) {
        self.with(Viewport::collision_up);
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Places a copy of the selected item beside it and selects the copy.
    pub fn duplicate_item(&mut self, cx: &mut Context<Self>) {
        let Some(it) = self.item_selection() else { return };
        self.with(|vp| vp.duplicate_item(it.item));
        self.notice = Some(format!("Copied the {}", it.kind.to_lowercase()));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Drops the selected item onto the ground below it.
    pub fn snap_item_to_ground(&mut self, cx: &mut Context<Self>) {
        let Some(it) = self.item_selection() else { return };
        self.with(|vp| vp.snap_item_to_ground(it.item));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Item keys, with no entity selected: Insert places an item of the selection mode's kind
    /// under the mouse; with an item selected, Delete removes it, Ctrl+D copies it, End drops it
    /// to the ground, the arrows and Page Up/Down move it (Shift for 1 m steps) and , and .
    /// turn it. In collision mode V cycles how collision shows against the map.
    fn item_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let mode = self.with(Viewport::selection_mode).and_then(ItemKind::from_mode);
        if key == "v" && !self.ctrl && mode == Some(ItemKind::Collision) {
            // Cycles see-through, hidden by the map, and collision only.
            use athanor_settings::CollisionView as V;
            let mut shown = "";
            self.state.update(cx, |s, cx| {
                s.update_settings(cx, |st| {
                    let all = V::ALL;
                    let i = all.iter().position(|v| *v == st.world.collision_view).unwrap_or(0);
                    st.world.collision_view = all[(i + 1) % all.len()];
                    shown = st.world.collision_view.label();
                })
            });
            self.notice = Some(format!("Collision view: {shown}"));
            cx.notify();
            return true;
        }
        if key == "insert" && mode == Some(ItemKind::Collision) {
            // A triangle under the mouse, into the selected collision file's mesh.
            self.add_collision_part(true, athanor_formats::ybn::poly::TRIANGLE, cx);
            return true;
        }
        if key == "insert" {
            if let Some(k) = mode {
                self.add_item(k, cx);
                return true;
            }
            return false;
        }
        let Some(it) = self.item_selection() else { return false };
        if self.ctrl {
            if key == "d" {
                self.duplicate_item(cx);
                return true;
            }
            return false;
        }
        let Some(cam) = self.camera() else { return false };
        let flat = |v: athanor_world::Vec3| {
            let v = athanor_world::Vec3::new(v.x, v.y, 0.);
            if v.length() < 1e-4 { v } else { v.normalize() }
        };
        let (fwd, right) = (flat(cam.forward()), flat(cam.right()));
        let step = if self.shift { 1. } else { 0.1 };
        let (mut by, mut turn) = (athanor_world::Vec3::ZERO, 0f32);
        match key {
            "delete" => {
                self.delete_item(it.item, cx);
                return true;
            }
            "end" => {
                self.snap_item_to_ground(cx);
                return true;
            }
            "escape" => {
                self.deselect(cx);
                return true;
            }
            "f" => {
                self.focus_selection();
                return true;
            }
            "backspace" if it.item.kind.is_collision_part() => {
                self.collision_up(cx);
                return true;
            }
            "up" => by = fwd * step,
            "down" => by = fwd * -step,
            "right" => by = right * step,
            "left" => by = right * -step,
            "pageup" => by = athanor_world::Vec3::new(0., 0., step),
            "pagedown" => by = athanor_world::Vec3::new(0., 0., -step),
            "," | "." => {
                let deg: f32 = if self.shift { 45. } else { 5. };
                turn = deg.to_radians() * if key == "," { 1. } else { -1. };
            }
            _ => return false,
        }
        self.with(|vp| vp.nudge_item(it.item, by, turn));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
        true
    }

    /// Adds an occlusion triangle ten metres in front of the camera: into the selected
    /// triangle's mesh, or a new mesh when `new_model`.
    pub fn add_occluder(&mut self, new_model: bool, cx: &mut Context<Self>) {
        let Some(c) = self.camera() else { return };
        let p = c.position + c.forward() * 10.0;
        self.with(|vp| vp.add_occluder(p, new_model));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Adds a scenario cluster ten metres in front of the camera, with one point like the
    /// selected point.
    pub fn add_scenario_cluster(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.camera() else { return };
        let p = c.position + c.forward() * 10.0;
        self.with(|vp| vp.add_scenario_cluster(p));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Asks for a CodeWalker nav mesh XML file and puts its cell in the world.
    pub fn import_nav_xml(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Import nav mesh XML".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                for p in paths {
                    this.with(|vp| vp.import_nav_xml(p));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks where to write a nav mesh cell, as edited, as CodeWalker XML.
    pub fn export_nav_xml(&mut self, area: u32, cx: &mut Context<Self>) {
        let name = format!("{}.xml", athanor_formats::navmesh::file_name(area));
        let dir = std::env::current_dir().unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.with(|vp| vp.export_nav_xml(area, path));
                cx.notify();
            });
        })
        .detach();
    }

    /// Removes an occlusion triangle's whole mesh.
    pub fn delete_occlude_model(&mut self, item: ItemRef, cx: &mut Context<Self>) {
        self.with(|vp| vp.delete_occlude_model(item));
        self.notice = Some("Deleted the occlusion mesh".into());
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Links two path nodes.
    pub fn add_path_link(&mut self, from: ItemRef, to: ItemRef, cx: &mut Context<Self>) {
        self.with(|vp| vp.add_path_link(from, to));
        self.notice = Some("Linked the nodes".into());
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Removes one of a path node's links, by its index in `ItemSelection::path_links`.
    pub fn delete_path_link(&mut self, from: ItemRef, link: usize, cx: &mut Context<Self>) {
        self.with(|vp| vp.delete_path_link(from, link));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Sets one of a path node's link flags.
    pub fn set_path_link(
        &mut self,
        from: ItemRef,
        link: usize,
        flags: [u8; 3],
        cx: &mut Context<Self>,
    ) {
        self.with(|vp| vp.set_path_link(from, link, flags));
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Removes a map item from the saved file, with the rest of the selection when it is the
    /// selected one of several.
    pub fn delete_item(&mut self, item: ItemRef, cx: &mut Context<Self>) {
        if self.extra_count() > 0 && self.item_selection().is_some_and(|i| i.item == item) {
            return self.delete_selected(false, cx);
        }
        self.with(|vp| vp.delete_item(item));
        self.notice = Some("Deleted the item".into());
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// How many edits Undo and Redo can step through.
    pub fn step_counts(&self) -> (usize, usize) {
        (step_count(&self.undo), step_count(&self.redo))
    }

    /// Undoes the last `n` steps.
    pub fn undo(&mut self, n: usize, cx: &mut Context<Self>) {
        for _ in 0..n {
            let Some(step) = self.undo.pop() else { break };
            if let EditStep::Group(k) = step {
                let mut back = Vec::new();
                let mut done = 0;
                for _ in 0..k {
                    let Some(s) = self.undo.pop() else { break };
                    self.with(|vp| s.apply(vp, true));
                    if let EditStep::Delete { entity, .. } = s {
                        back.push(entity);
                    }
                    self.redo.push(s);
                    done += 1;
                }
                // What a delete took is selected again, all of it.
                if back.len() > 1 {
                    self.with(|vp| vp.select_many(back));
                }
                self.redo.push(EditStep::Group(done));
                continue;
            }
            if !self.with(|vp| step.apply(vp, true)).unwrap_or(false) {
                self.undo.push(step);
                self.notice = Some("Select the edited entity to undo its change".into());
                break;
            }
            self.redo.push(step);
        }
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Redoes the last `n` undone steps.
    pub fn redo(&mut self, n: usize, cx: &mut Context<Self>) {
        for _ in 0..n {
            let Some(step) = self.redo.pop() else { break };
            if let EditStep::Group(k) = step {
                let mut done = 0;
                for _ in 0..k {
                    let Some(s) = self.redo.pop() else { break };
                    self.with(|vp| s.apply(vp, false));
                    self.undo.push(s);
                    done += 1;
                }
                self.undo.push(EditStep::Group(done));
                continue;
            }
            if !self.with(|vp| step.apply(vp, false)).unwrap_or(false) {
                self.redo.push(step);
                self.notice = Some("Select the edited entity to redo its change".into());
                break;
            }
            self.undo.push(step);
        }
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    /// Writes the edited map files, the game's into the stream folder of the resource `dir`
    /// is or holds (made when there is none), a project's own over themselves.
    pub fn save(&mut self, dir: std::path::PathBuf, cx: &mut Context<Self>) {
        let dir = crate::project::resource::stream_target(&dir);
        let Some(()) = self.with(|vp| vp.save_project(dir.clone())) else {
            self.set_notice("The world has not loaded yet", cx);
            return;
        };
        self.set_notice(format!("Saving to {}…", dir.display()), cx);
    }

    pub fn deselect(&mut self, cx: &mut Context<Self>) {
        self.with(Viewport::deselect);
        cx.emit(ViewportEvent::Selection);
        cx.notify();
    }

    pub fn focus_selection(&self) {
        self.with(Viewport::focus_selection);
    }

    pub fn go_to(&self, p: [f32; 3]) {
        self.with(|vp| bridge::go_to(vp, p));
    }

    /// Editor keys; true when the key was used.
    fn edit_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.ctrl {
            match key {
                "s" => {
                    let dir = project_dir(&self.state, cx);
                    self.save(dir, cx);
                    return true;
                }
                "z" => {
                    self.undo(1, cx);
                    return true;
                }
                "y" => {
                    self.redo(1, cx);
                    return true;
                }
                _ => {}
            }
        }
        let Some(sel) = self.selection() else { return self.item_key(key, cx) };
        if key == "delete" {
            self.delete_selected(self.shift, cx);
            return true;
        }
        let step = if self.shift { 1. } else { 0.1 };
        let Some(cam) = self.camera() else { return false };
        let flat = |v: athanor_world::Vec3| {
            let v = athanor_world::Vec3::new(v.x, v.y, 0.);
            if v.length() < 1e-4 { v } else { v.normalize() }
        };
        let (fwd, right) = (flat(cam.forward()), flat(cam.right()));
        let mut f = sel.fields;
        let mut moved = [0f32; 3];
        match key {
            "escape" => {
                self.deselect(cx);
                return true;
            }
            "f" => {
                self.focus_selection();
                return true;
            }
            "up" => moved = [fwd.x, fwd.y, 0.],
            "down" => moved = [-fwd.x, -fwd.y, 0.],
            "right" => moved = [right.x, right.y, 0.],
            "left" => moved = [-right.x, -right.y, 0.],
            "pageup" => moved = [0., 0., 1.],
            "pagedown" => moved = [0., 0., -1.],
            "," | "." => {
                let deg: f32 = if self.shift { 45. } else { 5. };
                let a = deg.to_radians() * if key == "," { 1. } else { -1. };
                f.rotation = turn_z(f.rotation, a, sel.is_mlo);
            }
            _ => return false,
        }
        for (p, m) in f.position.iter_mut().zip(moved) {
            *p += m * step;
        }
        self.edit_selected(f, cx);
        true
    }

    fn poll_load(&mut self, cx: &mut Context<Self>) {
        if self.world_set {
            return;
        }
        let state = self.load.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Load::Ready(assets, summary, dlc) = state
            && self.viewport.borrow().is_some()
        {
            // The model viewer looks up shared textures through the opened game.
            cx.set_global(crate::explorer::viewers::model_window::GameAssets(assets.clone()));
            let w = self.state.read(cx).settings.world.clone();
            let placed = self.placed;
            self.placed = true;
            self.with(|vp| {
                vp.set_world(assets);
                if !placed
                    && w.save_position
                    && let Some(p) = w.last_position
                {
                    bridge::go_to(vp, p);
                    if let Some([yaw, pitch]) = w.last_yaw_pitch {
                        bridge::look_at(vp, yaw, pitch);
                    }
                }
            });
            self.summary = Some(summary);
            self.dlc = dlc;
            self.world_set = true;
            self.apply_options(cx);
        }
    }

    /// Where the game load or the renderer has got to, for the status bar.
    pub fn load_line(&self) -> Option<String> {
        if let Some(e) = self.error() {
            return Some(format!("Viewport unavailable: {e}"));
        }
        if self.world_set {
            return None;
        }
        Some(match &*self.load.lock().unwrap_or_else(|e| e.into_inner()) {
            Load::Working(m) => m.to_string(),
            Load::Ready(..) => "Loading the world…".into(),
            Load::Failed(e) => format!("Could not open the game: {e}"),
        })
    }

    /// The renderer's counts, for the status bar, made again at most four times a second.
    pub fn stats_line(&self) -> String {
        let now = std::time::Instant::now();
        if let Some((at, s)) = &*self.status_cache.borrow()
            && now.duration_since(*at) < std::time::Duration::from_millis(250)
        {
            return s.clone();
        }
        let s = self.make_stats_line();
        *self.status_cache.borrow_mut() = Some((now, s.clone()));
        s
    }

    /// The counts, each padded to a fixed width so the line keeps its length as they change.
    fn make_stats_line(&self) -> String {
        let Some(s) = self.stats() else { return "Starting the renderer…".into() };
        let vp = self.viewport.borrow();
        let vp = vp.as_ref();
        match (vp.and_then(Viewport::world_stats), vp.map(Viewport::camera)) {
            (Some(w), Some(c)) => format!(
                "{:>4.0} fps · {:>6.0}, {:>6.0}, {:>5.0} · {:>5} map files ({:>3} loading) · {:>6} entities, {:>6} draws · {:>4} interiors ({:>4} loaded, {:>6} entities) · {:>6} models {:>5} MB · {:>6} textures {:>5} MB · {:>6.2} ms, worst {:>4.0} ms (uploads {:>4.1}, streaming {:>4.1}, draws {:>4.1}, GPU {:>4.1})",
                s.fps,
                c.position.x,
                c.position.y,
                c.position.z,
                w.stream.ymaps_loaded,
                w.stream.ymaps_pending,
                w.stream.entities_drawn,
                w.draws,
                w.stream.interiors,
                w.stream.interiors_loaded,
                w.stream.interior_entities,
                w.models,
                w.model_bytes >> 20,
                w.textures,
                w.texture_bytes >> 20,
                s.last_frame_ms,
                s.worst_frame_ms,
                w.timings.uploads_ms,
                w.timings.stream_ms,
                w.timings.draw_ms,
                s.gpu_wait_ms
            ),
            _ => format!("{} · {:>4.0} fps · {:>6.2} ms", s.adapter, s.fps, s.last_frame_ms),
        }
    }

    fn drag_to(&mut self, button: MouseButton, d: Point<Pixels>, cx: &mut Context<Self>) {
        let (dx, dy) = (f32::from(d.x), f32::from(d.y));
        let w = &self.state.read(cx).settings;
        let (time_drag, light_drag, sens, invert) = (
            w.world.drag_time_of_day,
            w.world.drag_light_direction,
            w.viewer.mouse_sensitivity,
            w.viewer.invert_y,
        );
        if button == MouseButton::Right && self.world_set && (time_drag || light_drag) {
            if time_drag {
                let hours = (dx - dy) / 30.0;
                self.state.update(cx, |s, cx| {
                    s.update_quietly(cx, |st| st.world.advance_time(hours));
                    cx.notify();
                });
                let h = self.state.read(cx).settings.world.time_of_day;
                self.with(|vp| bridge::set_time_of_day(vp, h));
            }
            // pending: the light direction, once the renderer takes one.
            return;
        }
        let dy = if invert { -dy } else { dy };
        let k = sens.to_radians();
        if let Some(vp) = self.viewport.borrow().as_ref() {
            if self.world_set {
                vp.look(-dx * k, -dy * k);
            } else {
                vp.orbit(dx * 0.01, dy * 0.01);
            }
        }
    }
}

/// Where Ctrl+S writes edited map files: the open project's folder, or
/// `Documents\athanor\project`.
pub fn project_dir(state: &Entity<AppState>, cx: &gpui::App) -> std::path::PathBuf {
    if let Some(dir) = state.read(cx).project_dir.clone() {
        return dir;
    }
    athanor_settings::documents_dir().join("project")
}

fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

/// Turns a stored rotation about the world's up axis. Map entities store the inverse rotation,
/// so the turn is applied on the other side and inverted; interior instances store it as is.
fn turn_z(stored: [f32; 4], angle: f32, is_mlo: bool) -> [f32; 4] {
    let (s, c) = (angle * 0.5).sin_cos();
    if is_mlo { qmul([0., 0., s, c], stored) } else { qmul(stored, [0., 0., -s, c]) }
}

/// The world rotation of a stored one.
fn world_rotation(stored: [f32; 4], is_mlo: bool) -> [f32; 4] {
    let [x, y, z, w] = stored;
    if is_mlo { [x, y, z, w] } else { [x, y, z, -w] }
}

/// Yaw, pitch and roll in degrees of a stored rotation.
pub fn euler_deg(stored: [f32; 4], is_mlo: bool) -> [f32; 3] {
    let [x, y, z, w] = world_rotation(stored, is_mlo);
    let roll = (2. * (w * x + y * z)).atan2(1. - 2. * (x * x + y * y));
    let pitch = (2. * (w * y - z * x)).clamp(-1., 1.).asin();
    let yaw = (2. * (w * z + x * y)).atan2(1. - 2. * (y * y + z * z));
    [yaw.to_degrees(), pitch.to_degrees(), roll.to_degrees()]
}

/// The stored rotation for yaw, pitch and roll in degrees.
pub fn from_euler_deg([yaw, pitch, roll]: [f32; 3], is_mlo: bool) -> [f32; 4] {
    let (sy, cy) = (yaw.to_radians() * 0.5).sin_cos();
    let (sp, cp) = (pitch.to_radians() * 0.5).sin_cos();
    let (sr, cr) = (roll.to_radians() * 0.5).sin_cos();
    let q = [
        sr * cp * cy - cr * sp * sy,
        cr * sp * cy + sr * cp * sy,
        cr * cp * sy - sr * sp * cy,
        cr * cp * cy + sr * sp * sy,
    ];
    world_rotation(q, is_mlo)
}

/// What a save wrote, for the status line: the files saved over themselves (a project's own)
/// by name, and the copies of the game's files with the folder they went into.
fn save_summary(files: &[std::path::PathBuf], dir: &std::path::Path) -> String {
    let (copies, own): (Vec<_>, Vec<_>) = files.iter().partition(|f| f.starts_with(dir));
    let names = |v: &[&std::path::PathBuf]| {
        let mut t = v
            .iter()
            .take(3)
            .map(|f| f.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()))
            .collect::<Vec<_>>()
            .join(", ");
        if v.len() > 3 {
            t.push_str(&format!(" and {} more", v.len() - 3));
        }
        t
    };
    let mut text = String::from("Saved");
    if !own.is_empty() {
        let folder = match own.as_slice() {
            [one] => one.parent().map(|p| format!(" in {}", p.display())),
            _ => None,
        };
        text.push_str(&format!(": overwrote {}{}", names(&own), folder.unwrap_or_default()));
    }
    if !copies.is_empty() {
        text.push_str(if own.is_empty() { ": " } else { "; " });
        text.push_str(&format!("wrote {} to {}", names(&copies), dir.display()));
    }
    text
}

impl Focusable for ViewportView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ViewportView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.global::<Theme>().clone();
        if self.error().is_none() {
            window.request_animation_frame();
        }
        self.poll_load(cx);
        if let Some(r) = self.with(Viewport::take_save_result).flatten() {
            let dir = crate::project::resource::stream_target(&project_dir(&self.state, cx));
            self.notice = Some(match r {
                SaveResult::Saved(files, _) if files.is_empty() => "Nothing to save".into(),
                SaveResult::Saved(files, mut notes) => {
                    notes.extend(crate::project::resource::prepare(&files));
                    for note in &notes {
                        log::info!("save: {note}");
                    }
                    let mut text = save_summary(&files, &dir);
                    for f in &files {
                        log::info!("save: wrote {}", f.display());
                    }
                    // The files have closed up over what was deleted: no taking it back.
                    if !files.is_empty() {
                        let other = |s: &EditStep| {
                            !matches!(s, EditStep::Delete { .. } | EditStep::Add { .. })
                        };
                        retain_steps(&mut self.undo, other);
                        retain_steps(&mut self.redo, other);
                    }
                    cx.emit(ViewportEvent::Saved(files));
                    for note in notes {
                        text.push_str(". ");
                        text.push_str(&note);
                    }
                    text
                }
                SaveResult::Failed(e) => format!("Save failed: {e}"),
                SaveResult::Notice(e) => {
                    let mut c = e.chars();
                    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
                }
            });
        }
        // The widget's own edit first, then the rest of a selection of several it carried.
        let edits: Vec<GizmoEdit> = self
            .with(Viewport::take_gizmo_edit)
            .flatten()
            .into_iter()
            .chain(self.with(Viewport::take_gizmo_group).unwrap_or_default())
            .collect();
        let steps: Vec<EditStep> = edits
            .into_iter()
            .filter_map(|e| match e {
                GizmoEdit::Entity { entity, before, after } => {
                    (before != after).then_some(EditStep::Entity { entity, before, after })
                }
                GizmoEdit::Item { item, before, after } => {
                    (before != after).then_some(EditStep::Item { item, before, after })
                }
                GizmoEdit::Collision { name, before, after } => {
                    Some(EditStep::Collision { name, before, after })
                }
                GizmoEdit::Added(entity) => Some(EditStep::Add { entity }),
            })
            .collect();
        self.push_steps(steps);
        for d in self.with(Viewport::take_deletions).unwrap_or_default() {
            self.note_deletion(d);
        }
        let now = self.selection().map(|s| (s.entity, s.fields));
        let item = self.item_selection();
        let extra = self.extra_count();
        if now != self.last_selection || item != self.last_item || extra != self.last_extra {
            self.last_extra = extra;
            self.last_selection = now;
            self.last_item = item;
            cx.emit(ViewportEvent::Selection);
        }
        let bounds = self.bounds.clone();
        let viewport = self.viewport.clone();
        let error = self.error.clone();
        let (clear, tint) = self.colors;
        let canvas = gpu_canvas(move |gpu| {
            let mut vp = viewport.borrow_mut();
            if vp.is_none() && error.borrow().is_none() {
                let started = gpu
                    .try_device::<DirectXRenderer>()
                    .ok_or_else(|| anyhow::anyhow!("the window is not drawn with Direct3D 11"))
                    .and_then(|device| Viewport::start(&device, clear, tint));
                match started {
                    Ok(v) => *vp = Some(v),
                    Err(e) => {
                        *error.borrow_mut() = Some(format!("{e:#}"));
                        return;
                    }
                }
            }
            let Some(vp) = vp.as_ref() else { return };
            let b = gpu.bounds();
            bounds.set([
                f32::from(b.origin.x),
                f32::from(b.origin.y),
                f32::from(b.size.width).max(1.),
                f32::from(b.size.height).max(1.),
            ]);
            let s = gpu.scale_factor();
            vp.resize((f32::from(b.size.width) * s) as u32, (f32::from(b.size.height) * s) as u32);
            if let Some(f) = vp.frame() {
                gpu.paint_surface(SurfaceSource::DirectX(DirectXSource::Shared(
                    SharedDirectXSurface {
                        texture: HANDLE(f.texture as *mut _),
                        fence: Some(SharedDirectXFence {
                            handle: HANDLE(f.fence as *mut _),
                            value: f.fence_value,
                        }),
                        width: f.width,
                        height: f.height,
                    },
                )));
            }
        })
        .size_full();

        let press = |button: MouseButton| {
            cx.listener(move |this: &mut Self, e: &MouseDownEvent, window: &mut Window, cx| {
                window.focus(&this.focus, cx);
                if this.grass_stroke {
                    return;
                }
                if button == MouseButton::Left && this.world_set {
                    let (nx, ny) = this.norm(e.position);
                    if this.with(|vp| vp.begin_gizmo_drag(nx, ny)).unwrap_or(false) {
                        this.gizmo_drag = true;
                        return;
                    }
                }
                this.drag = Some((button, e.position));
                if button == MouseButton::Left {
                    this.press = Some(e.position);
                }
            })
        };
        let release = |button: MouseButton| {
            cx.listener(move |this: &mut Self, _: &MouseUpEvent, _: &mut Window, _| {
                if this.drag.is_some_and(|(b, _)| b == button) {
                    this.drag = None;
                }
            })
        };

        div()
            .id("viewport")
            .key_context("Viewport")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(t.viewport)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    if this.grass.mode != GrassMode::Off && this.world_set {
                        if this.item_selection().is_some_and(|i| i.grass.is_some()) {
                            this.grass_stroke = true;
                            this.grass_at(e.position);
                            cx.stop_propagation();
                        } else {
                            this.set_grass_tool(
                                GrassTool { mode: GrassMode::Off, ..this.grass },
                                cx,
                            );
                        }
                    }
                }),
            )
            .on_mouse_down(MouseButton::Left, press(MouseButton::Left))
            .on_mouse_down(MouseButton::Right, press(MouseButton::Right))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, _, cx| {
                    this.drag = None;
                    if this.end_grass_stroke(cx) {
                        this.press = None;
                        return;
                    }
                    if this.gizmo_drag {
                        this.gizmo_drag = false;
                        this.press = None;
                        this.with(Viewport::end_gizmo_drag);
                        return;
                    }
                    if let Some(from) = this.press.take() {
                        let d = e.position - from;
                        let select = this.state.read(cx).settings.world.mouse_select;
                        if f32::from(d.x).abs() + f32::from(d.y).abs() < 4.
                            && this.world_set
                            && select
                        {
                            this.click(e.position);
                        }
                    }
                }),
            )
            .on_mouse_up(MouseButton::Right, release(MouseButton::Right))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.drag = None;
                    this.end_grass_stroke(cx);
                    if this.gizmo_drag {
                        this.gizmo_drag = false;
                        this.with(Viewport::end_gizmo_drag);
                    }
                }),
            )
            .on_mouse_up_out(MouseButton::Right, release(MouseButton::Right))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                let at = this.norm(e.position);
                this.with(|vp| vp.set_mouse(Some(at)));
                if this.grass_stroke {
                    this.grass_at(e.position);
                    return;
                }
                if this.gizmo_drag {
                    return;
                }
                if let Some((button, from)) = this.drag {
                    this.drag = Some((button, e.position));
                    this.drag_to(button, e.position - from, cx);
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                if !*hovered && !this.gizmo_drag {
                    this.with(|vp| vp.set_mouse(None));
                }
            }))
            .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, _, _| {
                let dy = f32::from(e.delta.pixel_delta(px(20.)).y);
                this.speed = (this.speed * (1.0 + dy * 0.01)).clamp(1., 2000.);
                this.update_motion();
            }))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                this.shift = e.keystroke.modifiers.shift;
                this.ctrl = e.keystroke.modifiers.control;
                let key = e.keystroke.key.to_ascii_lowercase();
                if this.edit_key(&key, cx) {
                    return;
                }
                this.keys.insert(key);
                this.update_motion();
                this.watch_keys(cx);
            }))
            .on_key_up(cx.listener(|this, e: &KeyUpEvent, _, _| {
                this.shift = e.keystroke.modifiers.shift;
                this.ctrl = e.keystroke.modifiers.control;
                this.keys.remove(&e.keystroke.key.to_ascii_lowercase());
                this.update_motion();
            }))
            .on_modifiers_changed(cx.listener(|this, e: &ModifiersChangedEvent, _, cx| {
                this.shift = e.modifiers.shift;
                this.ctrl = e.modifiers.control;
                this.update_motion();
                if this.shift || this.ctrl {
                    this.watch_keys(cx);
                }
            }))
            .child(canvas)
    }
}

use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SHIFT};

/// Whether one of this program's windows is the one in front.
fn app_in_front() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain queries; the process id is written to a local.
    unsafe {
        let w = GetForegroundWindow();
        if w.is_invalid() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, Some(&mut pid));
        pid == std::process::id()
    }
}

/// Whether a virtual key is down on the keyboard now, whichever window has focus.
fn vk_down(vk: u16) -> bool {
    // SAFETY: reads the key state; no pointers.
    unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_shrink_with_the_steps_they_lose() {
        let del = |index| EditStep::Delete { entity: EntityRef { ymap: 0, index }, lods: false };
        let col = |name| EditStep::Collision { name, before: 0, after: 1 };
        let mut s = vec![
            col(1),
            col(2),
            col(3),
            del(1),
            EditStep::Group(3),
            col(4),
            del(2),
            EditStep::Group(2),
            del(3),
            del(4),
            EditStep::Group(2),
        ];
        assert_eq!(step_count(&s), 4);
        retain_steps(&mut s, |s| !matches!(s, EditStep::Delete { .. }));
        let shape: Vec<u32> = s
            .iter()
            .map(|s| match s {
                EditStep::Collision { name, .. } => *name,
                EditStep::Group(n) => 100 + *n as u32,
                _ => 0,
            })
            .collect();
        assert_eq!(shape, [1, 2, 3, 102, 4]);
        assert_eq!(step_count(&s), 3);
    }

    #[test]
    fn euler_round_trip() {
        for mlo in [false, true] {
            let e = [30.0, 10.0, -5.0];
            let q = from_euler_deg(e, mlo);
            let back = euler_deg(q, mlo);
            for (a, b) in e.iter().zip(back) {
                assert!((a - b).abs() < 1e-3, "{e:?} {back:?}");
            }
        }
    }
}
