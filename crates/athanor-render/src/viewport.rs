//! A viewport's threads and the ring of shared frames they hand to the window.
//!
//! The world thread renders into source frames of its own (see [`crate::warp`]) on a
//! normal-priority queue, at most once per window paint. The present thread flies the camera
//! and, each paint, reprojects the newest finished source to where the camera is now on a
//! high-priority queue, so the view moves at the window's rate even while the world renders
//! slower.
//!
//! Hand-off: the present thread owns four shared textures. It never writes the slot the window
//! was last given, nor the two slots the window painted most recently (the window's GPU may
//! still be sampling them), so with four slots one is always free and neither side ever blocks
//! on the other. It makes a new frame only after the window has taken the previous one, so it
//! runs at the window's frame rate and idles when the window does.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use anyhow::{Context, Result};
use gpui_interop::{Fence, SharedSurface};
use windows::Win32::Foundation::{LUID, RECT};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_D32_FLOAT};
use windows::core::Interface;

use athanor_world::{Assets, Camera, EntityFields, EntityRef, Projection, Vec3};

use crate::cube::{CONSTANT_WORDS, CubePass};
use crate::device::{
    CpuFence, Idle, adapter_luid, create_device, depth_buffer, descriptor_heap, present_queue,
    release_barrier, transition,
};
use crate::warp::{IDENTITY, READABLE, SOURCES, Sources, WarpPass, reprojection};
use crate::world_renderer::{
    Environment, Helpers, ItemSelection, Selection, WorldRenderer, WorldStats,
};
use athanor_world::Mat4;

const SLOTS: usize = 4;

/// A finished frame, as the window composites it. Handles are raw values so the frame can cross
/// threads; the ring keeps them open while any frame names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub texture: usize,
    pub fence: usize,
    pub fence_value: u64,
    pub width: u32,
    pub height: u32,
    slot: u8,
    generation: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ViewportStats {
    pub adapter: String,
    pub frames: u64,
    pub last_frame_ms: f32,
    /// The longest time between two frames over the last second: the hitch measure.
    pub worst_frame_ms: f32,
    /// How long the last frame waited for the GPU.
    pub gpu_wait_ms: f32,
    /// Frames the world rendered over the last second.
    pub fps: f32,
    /// How path tracing, DLSS and frame generation are doing.
    pub tracing: crate::TracingStatus,
    pub error: Option<String>,
}

/// The outcome of the last save: the files written, or why it failed.
#[derive(Debug, Clone)]
pub enum SaveResult {
    /// The files written, and what was done to them beyond the edits.
    Saved(Vec<std::path::PathBuf>, Vec<String>),
    Failed(String),
    /// Not a save: why an editing request did nothing.
    Notice(String),
}

/// Editor requests, run by the render thread before its next frame.
enum Command {
    Pick(f32, f32),
    PickAdd(f32, f32),
    Deselect,
    Edit(EntityFields),
    EditEntity(EntityRef, EntityFields),
    Select(EntityRef),
    /// Deletes an entity, with every level of detail of the object when set; or takes it back.
    Delete(EntityRef, bool),
    Undelete(EntityRef, bool),
    /// Deletes everything selected, the entities with their levels of detail when set.
    DeleteSelection(bool),
    SelectMany(Vec<EntityRef>),
    Add(u32, Option<(f32, f32)>),
    Save(std::path::PathBuf),
    Focus,
    GizmoBegin(f32, f32),
    GizmoEnd,
    EditCarGen(athanor_world::items::ItemRef, athanor_world::items::CarGenInfo),
    DeleteItem(athanor_world::items::ItemRef),
    AddCarGen(Vec3),
    EditItem(athanor_world::items::ItemRef, athanor_world::items::ItemData),
    SetNewMapName(String),
    GrassBrush(Option<f32>),
    PaintGrass(f32, f32, athanor_world::grass::GrassBrush),
    EraseGrass(f32, f32, f32, bool),
    AddGrassBatch(f32, f32, String),
    SetGrassBatch(athanor_world::items::ItemRef, athanor_formats::map_write::GrassBatchFields),
    SplitGrassBatch(athanor_world::items::ItemRef, f32),
    AddOccluder(Vec3, bool),
    AddScenarioCluster(Vec3),
    AddScenarioRegion(String),
    ImportNavXml(std::path::PathBuf),
    ExportNavXml(u32, std::path::PathBuf),
    AddPathLink(athanor_world::items::ItemRef, athanor_world::items::ItemRef),
    DeletePathLink(athanor_world::items::ItemRef, usize),
    SetPathLink(athanor_world::items::ItemRef, usize, [u8; 3]),
    DeleteOccludeModel(athanor_world::items::ItemRef),
    SetLodLight(athanor_world::items::ItemRef, athanor_formats::map_write::LodLightFields),
    AddItem(athanor_world::items::ItemKind, Vec3),
    /// Places an item on the ground under a point of the view, or at the position when there
    /// is no ground there.
    PlaceItem(athanor_world::items::ItemKind, Option<(f32, f32)>, Vec3),
    /// Moves an item by a distance and turns it about z by an angle (radians).
    NudgeItem(athanor_world::items::ItemRef, Vec3, f32),
    DuplicateItem(athanor_world::items::ItemRef),
    SnapItemToGround(athanor_world::items::ItemRef),
    ProjectFiles(Vec<std::path::PathBuf>),
    /// A change to the interior an entity is in or is.
    Mlo(EntityRef, athanor_world::edit::MloOp),
    /// Adds a collision polygon (true) or bound of a type under a point of the view.
    CollisionAdd(bool, u8, Option<(f32, f32)>),
    /// Puts a collision file back to a recorded state.
    CollisionRestore(u32, u32),
    /// Selects what holds the selected collision part.
    CollisionUp,
    SelectItem(Option<athanor_world::items::ItemRef>),
}

pub use athanor_world::GizmoMode;

/// A finished widget drag or an item moved by a key, for undo: what moved, and its fields
/// before and after.
#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum GizmoEdit {
    Entity {
        entity: EntityRef,
        before: EntityFields,
        after: EntityFields,
    },
    Item {
        item: athanor_world::items::ItemRef,
        before: athanor_world::items::ItemData,
        after: athanor_world::items::ItemData,
    },
    /// A collision file's makeup changed: its recorded states before and after.
    Collision {
        name: u32,
        before: u32,
        after: u32,
    },
    /// An entity placed in the map.
    Added(EntityRef),
}

/// What deleting a selection of several did, for undo and the note about it.
#[derive(Debug, Clone, Default)]
pub struct Deletion {
    /// The map entities hidden, with their other levels of detail when `lods`.
    pub entities: Vec<EntityRef>,
    pub lods: bool,
    /// The interiors entities were removed from; steps on their other entities no longer hold.
    pub interiors: Vec<EntityRef>,
    /// The collision files changed.
    pub collision: Vec<athanor_world::edit::CollisionDone>,
    /// How many went, and how many of them no undo step brings back.
    pub count: usize,
    pub lasting: usize,
    /// How many could not be removed.
    pub kept: usize,
}

/// What a widget drag started on.
enum DragStart {
    Entity(EntityRef, EntityFields),
    Item(athanor_world::items::ItemRef, athanor_world::items::ItemData),
}

/// Options the render thread applies each frame.
#[derive(Debug, Clone)]
struct Options {
    env: Environment,
    lod_scale: f32,
    hd_textures: bool,
    helpers: Helpers,
    widget_size: f32,
    filter: athanor_world::Filter,
    /// Multisampling of the world: 1, 2, 4 or 8 samples.
    msaa: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            env: Environment::default(),
            lod_scale: 1.,
            hd_textures: true,
            helpers: Helpers::default(),
            widget_size: 1.,
            filter: athanor_world::Filter::default(),
            msaa: 4,
        }
    }
}

/// A finished world frame in a source slot: the world fence value that marks it done, and the
/// view and projection it was drawn with (none for the test cube, which is shown as it is).
#[derive(Debug, Clone, Copy)]
struct SourceFrame {
    seq: u64,
    view_projection: Option<[[f32; 4]; 4]>,
    /// Generated frames to show before it.
    made: u32,
}

#[derive(Default)]
struct State {
    size: (u32, u32),
    latest: Option<Frame>,
    taken: bool,
    /// Window paints that asked for a frame, for the perf line.
    paints: u32,
    /// Every window paint so far: the world renders its next frame after a paint.
    paint_seq: u64,
    /// Frames the present thread handed the window, for the perf line.
    presents: u32,
    /// Milliseconds the present thread waited for its own frame two before, summed for the perf
    /// line: long waits mean the reprojection queues behind the world on the GPU.
    present_wait: f32,
    /// Milliseconds the GPU spent moving frames to the camera since the last perf line.
    present_gpu: f32,
    /// The world's source frames at the current size, and what each holds.
    sources: Option<Arc<Sources>>,
    source_frames: [Option<SourceFrame>; SOURCES],
    /// The one the window shows, or the frames made before it.
    showing: Option<SourceFrame>,
    /// The present fence value of the last reprojection that read each source frame.
    last_read: [u64; SOURCES],
    painted: [Option<(u32, u8)>; 2],
    stop: bool,
    /// The app is quitting: on stop the world thread waits for the GPU, says so in `parked`
    /// and then holds everything it has until the process ends.
    quitting: bool,
    parked: bool,
    yaw: f32,
    pitch: f32,
    clear: [f32; 4],
    tint: [f32; 4],
    stats: ViewportStats,
    /// A world to show instead of the test cube, taken by the render thread.
    world: Option<Assets>,
    camera: Camera,
    /// Movement in metres per second: right, forward, up.
    motion: [f32; 3],
    /// Turning still to apply, in radians of yaw and pitch: the camera eases through it.
    turn: [f32; 2],
    /// CodeWalker's camera smoothing: the share of the remaining turn taken per second; 0 turns
    /// at once.
    smoothing: f32,
    world_stats: Option<WorldStats>,
    commands: Vec<Command>,
    selection: Option<Selection>,
    save_result: Option<SaveResult>,
    options: Options,
    /// What a click picks: the index of CodeWalker's selection modes, 0 for entities.
    selection_mode: u8,
    gizmo: (GizmoMode, bool),
    /// Grid size in metres and angle step in degrees; 0 is off.
    snap: (f32, f32),
    /// Moved things land on the ground.
    snap_ground: bool,
    weathers: Vec<String>,
    /// The game's timecycle, shared with the render thread, once it has loaded.
    timecycle: Option<athanor_world::SharedTimecycle>,
    /// The modifiers that lit the last frame, by name hash and strength.
    active_modifiers: Vec<(u32, f32)>,
    clouds: Vec<String>,
    dlc_levels: Vec<String>,
    /// The mouse over the view, in normalized coordinates; none when it is outside.
    mouse: Option<(f32, f32)>,
    /// The widget handle under the mouse, as axis bits; 0 for none.
    gizmo_hover: u8,
    gizmo_dragging: bool,
    gizmo_edit: Option<GizmoEdit>,
    gizmo_group: Vec<GizmoEdit>,
    deletions: Vec<Deletion>,
    extra_count: usize,
    item_selection: Option<ItemSelection>,
    new_map_name: Option<String>,
    /// The project's map files and the ids they are drawn under, as of the last
    /// [`Viewport::set_project_files`].
    project_maps: Vec<(std::path::PathBuf, u32)>,
    /// See [`Viewport::archetypes`].
    archetypes: Option<(u64, Arc<athanor_game::WorldIndex>)>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

/// Whether a file holds timecycle modifiers, by its name: `timecycle_mods_x.xml` and the like,
/// as resources name them for `TIMECYCLEMOD_FILE`.
fn is_timecycle_file(p: &std::path::Path) -> bool {
    p.file_name().is_some_and(|n| {
        let n = n.to_string_lossy().to_ascii_lowercase();
        n.ends_with(".xml") && n.contains("timecycle")
    })
}

/// The timecycle modifier files of the FiveM resources the project's files belong to: a
/// resource streams its interiors from `stream` and declares their rooms' modifiers in an
/// XML file beside it, which the project does not list. Each folder is looked at once.
fn timecycle_files(paths: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    const UP: usize = 8;
    let mut root_of: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut roots = HashSet::new();
    let mut out: Vec<PathBuf> = paths.iter().filter(|p| is_timecycle_file(p)).cloned().collect();
    for p in paths {
        let Some(dir) = p.parent() else { continue };
        let mut chain = Vec::new();
        let mut cur: Option<&Path> = Some(dir);
        let mut found = None;
        while let Some(d) = cur {
            if let Some(r) = root_of.get(d) {
                found = r.clone();
                break;
            }
            chain.push(d.to_path_buf());
            if ["fxmanifest.lua", "__resource.lua"].iter().any(|m| d.join(m).is_file()) {
                found = Some(d.to_path_buf());
                break;
            }
            if chain.len() >= UP {
                break;
            }
            cur = d.parent();
        }
        for d in chain {
            root_of.insert(d, found.clone());
        }
        if let Some(r) = found {
            roots.insert(r);
        }
    }
    for root in roots {
        let mut stack = vec![(root, 0)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                match e.file_type() {
                    // Streamed assets hold no data files; skipping them keeps this to a few
                    // folders per resource.
                    Ok(t)
                        if t.is_dir()
                            && depth < 4
                            && !e.file_name().eq_ignore_ascii_case("stream") =>
                    {
                        stack.push((p, depth + 1))
                    }
                    Ok(t) if t.is_file() && is_timecycle_file(&p) => out.push(p),
                    _ => {}
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The window's side of a viewport.
pub struct Viewport {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Viewport {
    /// Starts a viewport beside the window's D3D11 device, on the same adapter.
    pub fn start(window_device: &ID3D11Device, clear: [f32; 4], tint: [f32; 4]) -> Result<Self> {
        let luid = adapter_luid(window_device)?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                size: (1, 1),
                clear,
                tint,
                pitch: -0.45,
                smoothing: 10.,
                ..Default::default()
            }),
            wake: Condvar::new(),
        });
        {
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            live.retain(|w| w.strong_count() > 0);
            live.push(Arc::downgrade(&shared));
        }
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("viewport".into())
            .spawn(move || {
                crate::device::frame_thread();
                let r = render_thread(&s, luid);
                let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(e) = r {
                    log::error!("the viewport stopped: {e:#}");
                    st.stats.error = Some(format!("{e:#}"));
                }
                st.parked = true;
                s.wake.notify_all();
            })
            .context("starting the viewport thread")?;
        Ok(Self { shared, thread: Some(thread) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sets the size frames are rendered at, in physical pixels.
    pub fn resize(&self, width: u32, height: u32) {
        let size = (width.clamp(1, 16384), height.clamp(1, 16384));
        let mut st = self.lock();
        if st.size != size {
            st.size = size;
            self.shared.wake.notify_one();
        }
    }

    /// Turns the camera, in radians.
    pub fn orbit(&self, dyaw: f32, dpitch: f32) {
        let mut st = self.lock();
        st.yaw += dyaw;
        st.pitch = (st.pitch + dpitch).clamp(-1.5, 1.5);
    }

    pub fn set_colors(&self, clear: [f32; 4], tint: [f32; 4]) {
        let mut st = self.lock();
        st.clear = clear;
        st.tint = tint;
    }

    /// The newest frame for this paint, marking it painted so the thread renders the next one.
    pub fn frame(&self) -> Option<Frame> {
        let mut st = self.lock();
        st.paints += 1;
        st.paint_seq += 1;
        // The present thread makes the next frame; the world thread may start one too.
        self.shared.wake.notify_all();
        let f = st.latest?;
        if !st.taken {
            st.taken = true;
            st.painted = [Some((f.generation, f.slot)), st.painted[0]];
        }
        Some(f)
    }

    pub fn stats(&self) -> ViewportStats {
        self.lock().stats.clone()
    }

    /// Shows a game world instead of the test cube.
    pub fn set_world(&self, assets: Assets) {
        let mut st = self.lock();
        st.world = Some(assets);
        self.shared.wake.notify_one();
    }

    /// Turns the camera, in radians.
    pub fn look(&self, dyaw: f32, dpitch: f32) {
        let mut st = self.lock();
        if st.smoothing <= 0. {
            st.camera.look(dyaw, dpitch);
            return;
        }
        // Pitch stops at the camera's limit, so a turn past it does not linger.
        let pitch = st.camera.pitch + st.turn[1];
        st.turn[0] += dyaw;
        st.turn[1] = (pitch + dpitch).clamp(-1.55, 1.55) - st.camera.pitch;
    }

    /// Sets how quickly the camera eases into a turn, as CodeWalker's camera smoothing (10 by
    /// default); 0 turns at once.
    pub fn set_smoothing(&self, smoothing: f32) {
        self.lock().smoothing = smoothing.max(0.);
    }

    /// Sets the camera's velocity in metres per second, relative to the view.
    pub fn set_motion(&self, right: f32, forward: f32, up: f32) {
        self.lock().motion = [right, forward, up];
    }

    pub fn camera(&self) -> Camera {
        self.lock().camera
    }

    pub fn set_camera(&self, c: Camera) {
        let mut st = self.lock();
        st.camera = c;
        st.turn = [0.; 2];
    }

    pub fn world_stats(&self) -> Option<WorldStats> {
        self.lock().world_stats
    }

    fn command(&self, c: Command) {
        self.lock().commands.push(c);
        self.shared.wake.notify_one();
    }

    /// Selects the entity under a point of the view, in normalized coordinates (-1..1, y up).
    pub fn pick(&self, nx: f32, ny: f32) {
        self.command(Command::Pick(nx, ny));
    }

    /// Adds what is under a point of the view to the selection, or takes it out of it.
    pub fn pick_add(&self, nx: f32, ny: f32) {
        self.command(Command::PickAdd(nx, ny));
    }

    /// How many are selected besides the one the widget is on.
    pub fn extra_count(&self) -> usize {
        self.lock().extra_count
    }

    /// The undo steps of the rest of a selection of several, after a widget drag moved it.
    pub fn take_gizmo_group(&self) -> Vec<GizmoEdit> {
        std::mem::take(&mut self.lock().gizmo_group)
    }

    /// Deletes everything selected, with `lods` the entities' other levels of detail too. What
    /// it did comes back from [`Self::take_deletions`].
    pub fn delete_selection(&self, lods: bool) {
        self.command(Command::DeleteSelection(lods));
    }

    /// What [`Self::delete_selection`] did since the last call.
    pub fn take_deletions(&self) -> Vec<Deletion> {
        std::mem::take(&mut self.lock().deletions)
    }

    /// Selects several entities, the widget on the first.
    pub fn select_many(&self, list: Vec<EntityRef>) {
        self.command(Command::SelectMany(list));
    }

    pub fn deselect(&self) {
        self.command(Command::Deselect);
    }

    /// Replaces the selected entity's fields.
    pub fn edit(&self, f: EntityFields) {
        // Shown at once, before the render thread applies it.
        if let Some(s) = self.lock().selection.as_mut() {
            s.fields = f;
            s.unsaved = true;
        }
        self.command(Command::Edit(f));
    }

    /// Writes every edited map file into `dir`; the outcome comes back from
    /// [`take_save_result`](Self::take_save_result).
    pub fn save_project(&self, dir: std::path::PathBuf) {
        self.command(Command::Save(dir));
    }

    /// Brings a project's loose files into the world over the game's, as CodeWalker's project
    /// does, replacing the previous set: `.ytyp` archetypes (interiors included), `.ymap` files
    /// drawn wherever the camera is and editable (in place of the game's file of the same
    /// name), and `.ydr`, `.ydd`, `.yft` and `.ytd` files over the game's of the same name.
    /// Other files are ignored. Call it again whenever the list changes or a file is saved; the
    /// files are read on the render thread.
    pub fn set_project_files(&self, files: Vec<std::path::PathBuf>) {
        self.command(Command::ProjectFiles(files));
    }

    /// The project's map files and the ids their entities are drawn under
    /// ([`EntityRef::ymap`]), once the render thread has read them.
    pub fn project_maps(&self) -> Vec<(std::path::PathBuf, u32)> {
        self.lock().project_maps.clone()
    }

    /// Moves the camera to the selected entity.
    pub fn focus_selection(&self) {
        self.command(Command::Focus);
    }

    pub fn selection(&self) -> Option<Selection> {
        self.lock().selection.clone()
    }

    /// The selected time cycle modifier, car generator, grass batch, distant light, interior
    /// instance or box occluder, in those selection modes.
    pub fn item_selection(&self) -> Option<ItemSelection> {
        self.lock().item_selection.clone()
    }

    pub fn take_save_result(&self) -> Option<SaveResult> {
        self.lock().save_result.take()
    }

    /// Replaces any entity's fields, so the UI can undo and redo edits to entities other than
    /// the selected one.
    pub fn edit_entity(&self, r: EntityRef, f: EntityFields) {
        self.command(Command::EditEntity(r, f));
    }

    /// Changes the interior `r` is in or is: its rooms, portals, entity sets or entities.
    pub fn mlo_edit(&self, r: EntityRef, op: athanor_world::edit::MloOp) {
        self.command(Command::Mlo(r, op));
    }

    pub fn select(&self, r: EntityRef) {
        self.command(Command::Select(r));
    }

    /// Deletes an entity, with `lods` the object's other levels of detail too. It is hidden at
    /// once and left out of the map file on save.
    pub fn delete_entity(&self, r: EntityRef, lods: bool) {
        self.command(Command::Delete(r, lods));
    }

    /// Takes back [`Self::delete_entity`], until a save has left the entity out of its file.
    pub fn undelete_entity(&self, r: EntityRef, lods: bool) {
        self.command(Command::Undelete(r, lods));
    }

    /// Sets a car generator's fields; saved with the project.
    pub fn edit_car_gen(
        &self,
        r: athanor_world::items::ItemRef,
        f: athanor_world::items::CarGenInfo,
    ) {
        self.command(Command::EditCarGen(r, f));
    }

    /// Removes a map item (car generators for now) from the saved file.
    pub fn delete_item(&self, r: athanor_world::items::ItemRef) {
        self.command(Command::DeleteItem(r));
    }

    /// Adds a collision polygon (`poly`) or bound of a type to the selected collision file,
    /// under a point of the view (normalized, y up) or ahead.
    pub fn add_collision_part(&self, poly: bool, ty: u8, at: Option<(f32, f32)>) {
        self.command(Command::CollisionAdd(poly, ty, at));
    }

    /// Puts a collision file back to a state recorded by an earlier change.
    pub fn restore_collision(&self, name: u32, state: u32) {
        self.command(Command::CollisionRestore(name, state));
    }

    /// Selects what holds the selected collision part.
    pub fn collision_up(&self) {
        self.command(Command::CollisionUp);
    }

    pub fn select_item(&self, r: Option<athanor_world::items::ItemRef>) {
        self.command(Command::SelectItem(r));
    }

    /// Shows the grass brush's sphere, of `radius` metres, on the ground under the mouse; `None`
    /// hides it.
    pub fn set_grass_brush(&self, radius: Option<f32>) {
        self.command(Command::GrassBrush(radius));
    }

    /// One stroke of the grass brush into the selected grass batch, at a point of the view
    /// (normalized, y up): CodeWalker paints a stroke per mouse move while the button is held.
    pub fn paint_grass(&self, nx: f32, ny: f32, brush: athanor_world::grass::GrassBrush) {
        self.command(Command::PaintGrass(nx, ny, brush));
    }

    /// Erases grass within `radius` of the ground at a point of the view: in the selected batch
    /// only, or in every loaded batch, as CodeWalker's delete grass panel does.
    pub fn erase_grass(&self, nx: f32, ny: f32, radius: f32, selected_only: bool) {
        self.command(Command::EraseGrass(nx, ny, radius, selected_only));
    }

    /// Adds an empty grass batch of an archetype (by name, `proc_grasses01` in CodeWalker) on
    /// the ground at a point of the view, in the map file there, and selects it.
    pub fn add_grass_batch(&self, nx: f32, ny: f32, archetype: &str) {
        self.command(Command::AddGrassBatch(nx, ny, archetype.to_string()));
    }

    /// Sets a grass batch's own fields: archetype, LOD distances, scale range, orientation.
    /// Its box and instances are left as they are.
    pub fn set_grass_batch(
        &self,
        r: athanor_world::items::ItemRef,
        f: athanor_formats::map_write::GrassBatchFields,
    ) {
        self.command(Command::SetGrassBatch(r, f));
    }

    /// Splits a grass batch into batches no wider than `min_radius` metres, as CodeWalker's
    /// instance optimizer does.
    pub fn split_grass_batch(&self, r: athanor_world::items::ItemRef, min_radius: f32) {
        self.command(Command::SplitGrassBatch(r, min_radius));
    }

    /// Adds an occlusion triangle at a position (CodeWalker's corners: there, a metre along y,
    /// a metre along x) and selects it: into the selected triangle's mesh, or a new mesh when
    /// `new_model`. Move its corners with `edit_item` and `ItemData::OccludeTriangle`.
    pub fn add_occluder(&self, position: Vec3, new_model: bool) {
        self.command(Command::AddOccluder(position, new_model));
    }

    /// Adds a scenario cluster at a position, with one point like the selected point, and
    /// selects the point.
    pub fn add_scenario_cluster(&self, position: Vec3) {
        self.command(Command::AddScenarioCluster(position));
    }

    /// Adds a new, empty scenario region file (`.ymt`) to the project.
    pub fn add_scenario_region(&self, file: &str) {
        self.command(Command::AddScenarioRegion(file.to_string()));
    }

    /// Replaces a nav mesh cell with one read from a CodeWalker XML file.
    pub fn import_nav_xml(&self, path: std::path::PathBuf) {
        self.command(Command::ImportNavXml(path));
    }

    /// Writes a nav mesh cell, as edited, to a CodeWalker XML file.
    pub fn export_nav_xml(&self, area: u32, path: std::path::PathBuf) {
        self.command(Command::ExportNavXml(area, path));
    }

    /// Adds a one-way link from one path node to another, with the first node's first link's
    /// flags. Path nodes are edited with `edit_item` (`ItemData::PathNode`: position, street,
    /// flags), added with `add_item(ItemKind::Path, ..)` (linked both ways to the selected
    /// node, as CodeWalker does) and removed with `delete_item`; saving writes each changed
    /// `nodes<area>.ynd`.
    pub fn add_path_link(
        &self,
        from: athanor_world::items::ItemRef,
        to: athanor_world::items::ItemRef,
    ) {
        self.command(Command::AddPathLink(from, to));
    }

    /// Removes one of a path node's links, by its index in `ItemSelection::path_links`.
    pub fn delete_path_link(&self, from: athanor_world::items::ItemRef, link: usize) {
        self.command(Command::DeletePathLink(from, link));
    }

    /// Sets the three flag bytes of one of a path node's links.
    pub fn set_path_link(&self, from: athanor_world::items::ItemRef, link: usize, flags: [u8; 3]) {
        self.command(Command::SetPathLink(from, link, flags));
    }

    /// Removes the whole occlusion mesh a triangle belongs to.
    pub fn delete_occlude_model(&self, r: athanor_world::items::ItemRef) {
        self.command(Command::DeleteOccludeModel(r));
    }

    /// Names the editor's own map file, which new entities with no game map around them go
    /// into: trimmed, lowercase, `.ymap` dropped; blank restores `new_map`.
    pub fn set_new_map_name(&self, name: &str) {
        self.lock().new_map_name = athanor_world::edit::map_stem(name);
        self.command(Command::SetNewMapName(name.to_string()));
    }

    /// The editor's own map file's name, without extension.
    pub fn new_map_name(&self) -> String {
        self.lock().new_map_name.clone().unwrap_or_else(|| "new_map".into())
    }

    /// Sets every field of a LOD light: colour, intensity, falloff, cone, hours, type and the
    /// rest. It saves to both its lodlights and distlodlights maps.
    pub fn set_lod_light(
        &self,
        r: athanor_world::items::ItemRef,
        f: athanor_formats::map_write::LodLightFields,
    ) {
        self.command(Command::SetLodLight(r, f));
    }

    /// Sets a saved kind of map item's data: car generator, time cycle modifier or box occluder.
    pub fn edit_item(
        &self,
        r: athanor_world::items::ItemRef,
        data: athanor_world::items::ItemData,
    ) {
        self.command(Command::EditItem(r, data));
    }

    /// Places a new car generator, time cycle modifier or box occluder and selects it.
    pub fn add_item(&self, kind: athanor_world::items::ItemKind, position: Vec3) {
        self.command(Command::AddItem(kind, position));
    }

    /// Places a new item of a kind on the ground under a point of the view (normalized, y up;
    /// the middle when `None`), or at `fallback` when no ground is near there, and selects it.
    pub fn place_item(
        &self,
        kind: athanor_world::items::ItemKind,
        at: Option<(f32, f32)>,
        fallback: Vec3,
    ) {
        self.command(Command::PlaceItem(kind, at, fallback));
    }

    /// Moves an item by a distance and turns it about z by `turn` radians, as one undo step.
    pub fn nudge_item(&self, r: athanor_world::items::ItemRef, by: Vec3, turn: f32) {
        self.command(Command::NudgeItem(r, by, turn));
    }

    /// Places a copy of an item beside it and selects the copy.
    pub fn duplicate_item(&self, r: athanor_world::items::ItemRef) {
        self.command(Command::DuplicateItem(r));
    }

    /// Drops an item onto the static collision below it, as one undo step.
    pub fn snap_item_to_ground(&self, r: athanor_world::items::ItemRef) {
        self.command(Command::SnapItemToGround(r));
    }

    /// Where the mouse is over the view, in normalized coordinates, if it is.
    pub fn mouse(&self) -> Option<(f32, f32)> {
        self.lock().mouse
    }

    /// Places a car generator with CodeWalker's defaults at a position and selects it.
    pub fn add_car_gen(&self, position: Vec3) {
        self.command(Command::AddCarGen(position));
    }

    /// Places an archetype, by name hash, on the surface under a point of the view, or its
    /// middle, and selects it; see [`WorldRenderer::add_entity`].
    pub fn add_entity(&self, archetype: u32, at: Option<(f32, f32)>) {
        self.command(Command::Add(archetype, at));
    }

    /// The archetypes the world has now, the project's among them, and a number that changes
    /// whenever they or the project's files may have. `None` until a world is open.
    pub fn archetypes(&self) -> Option<(u64, Arc<athanor_game::WorldIndex>)> {
        self.lock().archetypes.clone()
    }

    /// Moves the camera to a point.
    pub fn go_to(&self, p: Vec3) {
        self.lock().camera.position = p;
    }

    /// Sets the world's multisampling (the viewer's anti-aliasing setting): 1, 2, 4 or 8
    /// samples, lowered to what the device supports.
    pub fn set_msaa(&self, samples: u32) {
        self.lock().options.msaa = samples.max(1);
    }

    /// Applies the world view's options: what the renderer supports of them takes effect on the
    /// next frame.
    pub fn set_world_options(&self, w: &athanor_settings::World) {
        use athanor_settings::{CameraMode, RenderMode};
        let mut st = self.lock();
        let o = &mut st.options;
        o.lod_scale = w.lod_distance;
        o.hd_textures = w.hd_textures;
        o.env.hour = w.time_of_day;
        o.env.weather = w.weather.clone();
        o.env.region = w.region.label().to_string();
        o.env.hdr = w.hdr;
        o.env.natural_ambient = w.natural_ambient;
        o.env.artificial_ambient = w.artificial_ambient;
        o.env.skydome = w.skydome;
        o.env.fog = w.fog;
        o.env.weather_effects = w.weather_effects;
        o.env.water = w.water_quads;
        o.env.grass = w.grass;
        o.env.car_generators = w.car_generators;
        o.env.traffic = w.traffic;
        o.env.traffic_density = w.traffic_density;
        o.env.hd_lights = w.hd_lights;
        o.env.detail_distance = w.detail_distance;
        o.env.anisotropic = w.anisotropic;
        o.env.wait_for_children = w.wait_for_children;
        o.env.occlusion = w.occlusion;
        o.env.texture_animation = w.texture_animation;
        o.env.game_light_hue = w.game_light_hue;
        o.env.timecycle_zones = w.timecycle_zones;
        o.env.render_scale = w.render_scale;
        o.env.drawable_lods = w.drawable_lods;
        o.env.renderer = w.renderer;
        o.env.tracing = w.tracing;
        o.env.dlss = w.dlss;
        o.env.clouds = w.clouds.clone();
        o.env.render_mode = match w.render_mode {
            RenderMode::Default => 0,
            RenderMode::SingleTexture => 1,
            RenderMode::VertexNormals => 2,
            RenderMode::VertexTangents => 3,
            RenderMode::VertexColour1 => 4,
            RenderMode::VertexColour2 => 5,
            RenderMode::TextureCoord1 | RenderMode::TextureCoord2 | RenderMode::TextureCoord3 => 6,
        };
        o.env.wireframe = w.wireframe;
        o.env.lod_lights = w.lod_lights;
        o.env.shadows = w.shadows;
        o.helpers = Helpers {
            selection_box: w.selection_bounds,
            box_through: !w.bounds_depth_clip,
            widget: w.selection_widget,
            bounds_range: w.bounds_range,
            // The water surface replaces the plain quad overlay; selecting water still shows it.
            water: false,
            paths: w.paths,
            trains: w.train_paths,
            collision: w.collision_meshes,
            nav_meshes: w.nav_meshes,
            pop_zones: w.pop_zones,
            heightmaps: w.heightmaps,
            watermaps: w.watermaps,
            skeletons: w.skeletons,
            hover: w.mouse_select && w.hover_highlight,
            audio_outer: w.audio_outer_bounds,
            collision_range: w.collision_range.clamp(1, 15) as f32 * 50.,
            collision_layers: w.collision_layers,
            collision_view: w.collision_view,
            collision_detach: w.collision_detach,
        };
        o.widget_size = w.widget_size;
        o.filter = athanor_world::Filter {
            entities: w.entities,
            scripted: w.scripted_ymaps,
            as_server: w.scripted_as_server,
            proxies: w.proxies,
            timed: w.timed_entities,
            timed_always: w.timed_entities_always,
            hour: w.time_of_day,
            interiors: w.interiors,
            north_yankton: w.north_yankton,
            cayo_perico: w.cayo_perico,
            ymap_hour: w.ymap_time_filter.then_some(w.time_of_day as u32),
            ymap_weather: w
                .ymap_weather_filter
                .then(|| athanor_crypto::hash::joaat_lower(w.weather.as_bytes())),
            only: (w.view_mode == athanor_settings::ViewMode::Ymap)
                .then(|| ymap_names(&w.ymaps_to_load)),
            dynamic_lod: w.dynamic_lod,
            children: w.ymap_children,
            model: (w.view_mode == athanor_settings::ViewMode::Model && !w.model.trim().is_empty())
                .then(|| athanor_crypto::hash::joaat_lower(w.model.trim().as_bytes())),
            max_lod: match w.max_lod {
                athanor_settings::MaxLod::OrphanHd => None,
                athanor_settings::MaxLod::Hd => Some(0),
                athanor_settings::MaxLod::Lod => Some(1),
                athanor_settings::MaxLod::Slod1 => Some(2),
                athanor_settings::MaxLod::Slod2 => Some(3),
                athanor_settings::MaxLod::Slod3 => Some(4),
                athanor_settings::MaxLod::Slod4 => Some(6),
            },
        };
        st.camera.near = w.near_clip.max(0.01);
        st.camera.far = w.far_clip.max(st.camera.near + 1.);
        st.camera.projection = match w.camera_mode {
            CameraMode::Perspective => Projection::Perspective,
            CameraMode::Orthographic => Projection::Orthographic,
            CameraMode::Map => Projection::Map,
        };
        st.selection_mode = w.selection_mode as u8;
        st.snap = (
            if matches!(
                w.snap,
                athanor_settings::SnapMode::Grid | athanor_settings::SnapMode::GridGround
            ) {
                w.snap_grid
            } else {
                0.
            },
            w.snap_angle,
        );
        st.snap_ground = matches!(
            w.snap,
            athanor_settings::SnapMode::Ground | athanor_settings::SnapMode::GridGround
        );
    }

    /// Hours, 0 to 24.
    pub fn set_time_of_day(&self, hours: f32) {
        self.lock().options.env.hour = hours.rem_euclid(24.);
    }

    pub fn time_of_day(&self) -> f32 {
        self.lock().options.env.hour
    }

    pub fn set_weather(&self, name: &str) {
        self.lock().options.env.weather = name.to_string();
    }

    /// `GLOBAL` or `URBAN`.
    pub fn set_region(&self, name: &str) {
        self.lock().options.env.region = name.to_string();
    }

    /// The cloud hat fragment drawn over the sky, one of `available_clouds`; empty for none.
    pub fn set_clouds(&self, name: &str) {
        self.lock().options.env.clouds = name.to_string();
    }

    /// The game's timecycle once it has loaded. Edits made through it light the next frame;
    /// the weather list is read again from it.
    pub fn timecycle(&self) -> Option<athanor_world::SharedTimecycle> {
        self.lock().timecycle.clone()
    }

    /// The timecycle modifiers lighting the view, by name hash and strength: the camera's
    /// room, the map files' modifier boxes around it, and the preview.
    pub fn active_modifiers(&self) -> Vec<(u32, f32)> {
        self.lock().active_modifiers.clone()
    }

    /// Applies a modifier over the whole view at a strength (0 to 1); `None` stops.
    pub fn set_timecycle_preview(&self, preview: Option<(u32, f32)>) {
        self.lock().options.env.timecycle_preview = preview;
    }

    /// Reads the weather list again from the timecycle, after the editor added a weather.
    pub fn refresh_weathers(&self) {
        let mut st = self.lock();
        if let Some(tc) = &st.timecycle {
            let names = tc.read().unwrap_or_else(|e| e.into_inner()).weather_names();
            st.weathers = names;
        }
    }

    /// The game's weather types, once its timecycle has loaded.
    pub fn available_weathers(&self) -> Vec<String> {
        self.lock().weathers.clone()
    }

    pub fn available_clouds(&self) -> Vec<String> {
        self.lock().clouds.clone()
    }

    /// DLC pack names, oldest first, from the game's `dlclist.xml`.
    pub fn available_dlc_levels(&self) -> Vec<String> {
        self.lock().dlc_levels.clone()
    }

    pub fn set_camera_mode(&self, p: Projection) {
        self.lock().camera.projection = p;
    }

    /// CodeWalker's selection mode index (0 entity, 3 time cycle modifier, 4 car generator, 5
    /// grass, 6-8 water, calming and wave quads, 9 collision, 11 traffic path, 12 train track, 13 LOD lights, 14 interior
    /// instance, 17 occlusion pick; the rest are not yet).
    pub fn set_selection_mode(&self, mode: u8) {
        self.lock().selection_mode = mode;
    }

    pub fn selection_mode(&self) -> u8 {
        self.lock().selection_mode
    }

    /// Where the mouse is over the view, in normalized coordinates (-1..1, y up), or `None`
    /// when it has left. The widget highlights the handle under it and follows it while dragging.
    pub fn set_mouse(&self, at: Option<(f32, f32)>) {
        let mut st = self.lock();
        if st.mouse != at {
            st.mouse = at;
            self.shared.wake.notify_one();
        }
    }

    /// The widget handle under the mouse, as axis bits (X 1, Y 2, Z 4); 0 for none.
    pub fn gizmo_hover(&self) -> u8 {
        self.lock().gizmo_hover
    }

    /// On a left press: starts dragging the widget when the mouse is on a handle, and says so.
    /// While it drags, the press should not turn the camera or pick.
    pub fn begin_gizmo_drag(&self, nx: f32, ny: f32) -> bool {
        let mut st = self.lock();
        if st.gizmo_hover == 0 || (st.selection.is_none() && st.item_selection.is_none()) {
            return false;
        }
        st.mouse = Some((nx, ny));
        st.gizmo_dragging = true;
        st.commands.push(Command::GizmoBegin(nx, ny));
        self.shared.wake.notify_one();
        true
    }

    /// On the left release after [`begin_gizmo_drag`](Self::begin_gizmo_drag).
    pub fn end_gizmo_drag(&self) {
        let mut st = self.lock();
        st.gizmo_dragging = false;
        st.commands.push(Command::GizmoEnd);
        self.shared.wake.notify_one();
    }

    pub fn gizmo_dragging(&self) -> bool {
        self.lock().gizmo_dragging
    }

    /// The last finished widget drag, once, for the undo history.
    pub fn take_gizmo_edit(&self) -> Option<GizmoEdit> {
        self.lock().gizmo_edit.take()
    }

    /// The widget's mode and whether it works in world space.
    pub fn set_gizmo(&self, mode: GizmoMode, world_space: bool) {
        self.lock().gizmo = (mode, world_space);
    }

    pub fn gizmo(&self) -> (GizmoMode, bool) {
        self.lock().gizmo
    }

    /// Grid snap in metres and angle snap in degrees; 0 turns each off.
    pub fn set_snap(&self, grid: f32, angle: f32) {
        self.lock().snap = (grid.max(0.), angle.max(0.));
    }

    pub fn snap(&self) -> (f32, f32) {
        self.lock().snap
    }
}

/// Every viewport started, for [`quit_all`].
static LIVE: Mutex<Vec<std::sync::Weak<Shared>>> = Mutex::new(Vec::new());

/// For the app's quit: stops every viewport and waits, two seconds at most, until the GPU has
/// finished their last frames, without freeing anything they hold. The caller then ends the
/// process, and Windows takes back all of its video memory at once: freeing many gigabytes
/// resource by resource, as dropping the world does, held the driver long enough to freeze
/// the desktop.
pub fn quit_all() {
    let live: Vec<Arc<Shared>> = LIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .collect();
    log::info!("closing");
    let until = Instant::now() + std::time::Duration::from_secs(2);
    for s in &live {
        let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
        st.quitting = true;
        st.stop = true;
        s.wake.notify_all();
    }
    for s in &live {
        let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
        // A viewport whose thread has already ended has nothing in flight.
        while !st.parked {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                log::warn!("quitting while a viewport is still busy");
                break;
            }
            st = match s.wake.wait_timeout(st, left) {
                Ok(r) => r.0,
                Err(e) => e.into_inner().0,
            };
        }
    }
}

/// Ends the process at once, after [`quit_all`]: no destructors, no driver teardown per
/// resource. The log is flushed first.
pub fn end_process() -> ! {
    log::logger().flush();
    // SAFETY: ends this process; nothing runs after it.
    unsafe {
        let _ = windows::Win32::System::Threading::TerminateProcess(
            windows::Win32::System::Threading::GetCurrentProcess(),
            0,
        );
    }
    std::process::exit(0)
}

impl Drop for Viewport {
    fn drop(&mut self) {
        self.lock().stop = true;
        self.shared.wake.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Ring {
    surfaces: Vec<SharedSurface>,
    _depth: ID3D12Resource,
    width: u32,
    height: u32,
    generation: u32,
}

/// Runs the viewport: the world thread here, and beside it the present thread, which hands the
/// window a reprojected frame each paint.
fn render_thread(shared: &Shared, luid: LUID) -> Result<()> {
    let gpu = create_device(luid)?;
    shared.state.lock().unwrap_or_else(|e| e.into_inner()).stats.adapter = gpu.name.clone();
    let present_q = present_queue(&gpu.device)?;
    let present_fence = CpuFence::new(&gpu.device)?;
    let world_fence = CpuFence::new(&gpu.device)?;
    let present_done = present_fence.fence().clone();
    let world_done = world_fence.fence().clone();
    let stop = || {
        let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.stop = true;
        shared.wake.notify_all();
    };
    std::thread::scope(|s| {
        let device = &gpu.device;
        let present = std::thread::Builder::new()
            .name("present".into())
            .spawn_scoped(s, || {
                crate::device::present_thread_priority();
                let r = present_thread(shared, device, &present_q, present_fence, &world_done);
                rest(&PRESENT_BEAT);
                if r.is_err() {
                    stop();
                }
                r
            })
            .context("starting the present thread")?;
        let r = world_thread(shared, &gpu, world_fence, &present_done);
        rest(&WORLD_BEAT);
        if let Err(e) = &r {
            // SAFETY: a plain query on a live device.
            let removed = unsafe { gpu.device.GetDeviceRemovedReason() };
            match removed {
                Ok(()) => log::error!("the world thread stopped: {e:#}"),
                Err(why) => log::error!(
                    "the GPU device was removed ({why}): {e:#}; video memory {}",
                    gpu.memory().map_or("unknown".into(), |(u, b)| format!(
                        "{} MB of {} MB",
                        u >> 20,
                        b >> 20
                    ))
                ),
            }
        }
        stop();
        let p = present.join().map_err(|_| anyhow::anyhow!("the present thread panicked"))?;
        r.and(p)
    })
}

static WORLD_BEAT: crate::log::Beat = crate::log::Beat::new("viewport");
static PRESENT_BEAT: crate::log::Beat = crate::log::Beat::new("present");
use crate::log::{beat, rest};

/// Spreads drawn frames, and the ones generated before each, evenly over the window's paints.
#[derive(Debug, Default)]
struct Pacer {
    /// The frame shown, which of its pictures (its generated frames, then itself), and when its
    /// first was due.
    seq: u64,
    step: u32,
    start: f64,
    /// The newest frame, when it came, and the seconds between two, smoothed.
    newest: u64,
    came: f64,
    every: f64,
}

impl Pacer {
    /// What to show at `now`, from the finished frames, oldest first, as sequence numbers with
    /// how many were generated before each: the frame and which of its pictures.
    fn next(&mut self, now: f64, ready: &[(u64, u32)]) -> (u64, u32) {
        let Some(&(newest, _)) = ready.last() else { return (self.seq, self.step) };
        if newest != self.newest {
            let gap = now - self.came;
            if gap < 0.25 {
                let blend = if self.every == 0. { 1. } else { 0.15 };
                self.every += (gap - self.every) * blend;
            }
            (self.newest, self.came) = (newest, now);
        }
        let Some(at) = ready.iter().position(|f| f.0 == self.seq) else {
            (self.seq, self.step, self.start) = (newest, 0, now);
            return (newest, 0);
        };
        let made = ready[at].1;
        let turn = self.every / (made + 1) as f64;
        let past = now - self.start;
        // Paints come a little early or late: a quarter of a turn early still counts.
        let over = past >= self.every - turn * 0.25;
        let waiting = ready.len() - 1 - at;
        if waiting > 0 && ((over && self.step >= made) || waiting > 1 || past > self.every * 1.5) {
            // On the beat while it holds, and from now where it was missed.
            let due = self.start + self.every;
            self.start = if (now - due).abs() < turn { due } else { now };
            self.seq = ready[at + waiting].0;
            self.step = 0;
        } else if turn > 0. {
            let due = (past / turn + 0.25) as u32;
            self.step = due.clamp(self.step, self.step + 1).min(made);
        }
        (self.seq, self.step)
    }
}

/// Each window paint: the newest finished world frame, reprojected to the camera as it is now,
/// into a free slot of the shared ring. It also flies the camera, so the camera moves at the
/// window's rate whatever the world's.
fn present_thread(
    shared: &Shared,
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    mut fence: CpuFence,
    world_done: &ID3D12Fence,
) -> Result<()> {
    let color = DXGI_FORMAT_B8G8R8A8_UNORM;
    let warp = WarpPass::new(device, color, DXGI_FORMAT_D32_FLOAT)?;
    let (_rtv_heap, rtv_start, rtv_step) =
        descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, SLOTS as u32)?;
    let (_dsv_heap, dsv_start, _) = descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1)?;
    let rtv = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_start + i * rtv_step as usize };
    let dsv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv_start };
    // SAFETY: COM creation calls; everything is owned by this thread.
    let (allocators, list): ([ID3D12CommandAllocator; 2], ID3D12GraphicsCommandList) = unsafe {
        let a: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let b: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let l: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None)?;
        l.Close()?;
        ([a, b], l)
    };
    let mut shared_fence = Fence::new(device)?;
    let mut in_flight = [0u64; 2];
    // The source frames each frame in flight reads, kept until it has finished.
    let mut reading: [Option<Arc<Sources>>; 2] = [None, None];
    let mut submitted = 0usize;
    // The GPU takes this out of the world's time: its queue goes first.
    let mut timer = crate::timer::GpuTimer::<2>::new(device).ok();
    if let Some(t) = timer.as_mut() {
        // SAFETY: a query on a live queue.
        t.set_frequency(unsafe { queue.GetTimestampFrequency() }.unwrap_or(0));
    }
    let mut ring: Option<Ring> = None;
    // Retired rings stay open a while: GPUI caches opened textures by handle value, and closing a
    // handle lets the system hand the same value to the next texture.
    let mut retired: Vec<Ring> = Vec::new();
    let mut generation = 0u32;
    let mut last = Instant::now();
    let mut gap_logged = last;
    let started = last;
    let mut pacer = Pacer::default();
    // Last, so that an error below frees nothing a frame in flight still uses.
    let _idle = Idle::new(device, queue);

    loop {
        rest(&PRESENT_BEAT);
        let (size, busy, clear, camera, set, source, frame, picture) = {
            let idle = Instant::now();
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if st.stop {
                    fence.wait()?;
                    return Ok(());
                }
                let resized = ring.as_ref().is_none_or(|r| (r.width, r.height) != st.size);
                let ready = st.sources.is_some() && st.source_frames.iter().any(Option::is_some);
                if ready && (st.latest.is_none() || st.taken || resized) {
                    break;
                }
                st = shared.wake.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            let mut busy = [false; SLOTS];
            let gen_now = ring.as_ref().map_or(u32::MAX, |r| r.generation);
            if let Some(f) = st.latest.filter(|f| f.generation == gen_now) {
                busy[f.slot as usize] = true;
            }
            for (g, s) in st.painted.iter().flatten() {
                if *g == gen_now {
                    busy[*s as usize] = true;
                }
            }
            // Fly the camera by the time since the last paint.
            let now = Instant::now();
            // What the eye sees as a hitch: a gap between the frames shown while the camera moves,
            // whatever the world's own rate.
            let gap = (now - last).as_secs_f32() * 1000.;
            if gap > 25.
                && (st.motion != [0.; 3] || st.turn[0].abs() + st.turn[1].abs() > 1e-4)
                && now.duration_since(gap_logged).as_millis() > 200
            {
                gap_logged = now;
                log::warn!(
                    "camera hitch: {gap:.0} ms between shown frames, {:.0} of it waiting for the window",
                    (now - idle).as_secs_f32() * 1000.
                );
            }
            let dt = (now - last).as_secs_f32().min(0.25);
            last = now;
            beat(&PRESENT_BEAT, "showing a frame");
            // Ease through the turn first, so movement follows the view.
            let sv = if st.smoothing > 0. { (st.smoothing * dt).min(1.) } else { 1. };
            let [ty, tp] = st.turn;
            let (dy, dp) = if ty.abs() + tp.abs() < 1e-5 { (ty, tp) } else { (ty * sv, tp * sv) };
            st.camera.look(dy, dp);
            st.turn = [ty - dy, tp - dp];
            // A movement key let go while another control had the keyboard never told the view;
            // the camera stops on any axis none of whose keys is still held.
            if st.motion != [0.; 3] {
                for (axis, keys) in MOVE_KEYS.iter().enumerate() {
                    if st.motion[axis] != 0. && !keys.iter().any(|&k| key_down(k)) {
                        st.motion[axis] = 0.;
                    }
                }
            }
            let m = st.motion;
            st.camera.fly(Vec3::new(m[0] * dt, m[1] * dt, m[2] * dt));
            // The newest source the GPU has finished; the newest of all only before any has.
            // SAFETY: a query on a live fence.
            let done = unsafe { world_done.GetCompletedValue() };
            let newest = |finished: bool| {
                (0..SOURCES)
                    .filter_map(|i| st.source_frames[i].map(|f| (i, f)))
                    .filter(|(_, f)| !finished || f.seq <= done)
                    .max_by_key(|(_, f)| f.seq)
            };
            let (mut source, mut frame) =
                newest(true).or_else(|| newest(false)).expect("a source frame");
            // With generated frames, each picture in its turn, as it was made; without, the
            // newest one moved to where the camera is now.
            let mut picture = None;
            if st.source_frames.iter().flatten().any(|f| f.made > 0) {
                let mut ready: Vec<(u64, u32)> = st
                    .source_frames
                    .iter()
                    .flatten()
                    .filter(|f| f.seq <= done.max(frame.seq))
                    .map(|f| (f.seq, f.made))
                    .collect();
                ready.sort_unstable();
                let (seq, step) = pacer.next(started.elapsed().as_secs_f64(), &ready);
                if let Some((i, f)) = st
                    .source_frames
                    .iter()
                    .enumerate()
                    .find_map(|(i, f)| f.filter(|f| f.seq == seq).map(|f| (i, f)))
                {
                    (source, frame) = (i, f);
                }
                picture = Some((step < frame.made).then_some(step as usize));
            }
            st.showing = Some(frame);
            // The world waits for this before drawing over the source.
            st.last_read[source] = fence.next();
            let set = st.sources.clone().expect("the source frames");
            (st.size, busy, st.clear, st.camera, set, source, frame, picture)
        };
        let waited = Instant::now();
        fence.wait_for(in_flight[submitted % 2])?;
        let waited = waited.elapsed().as_secs_f32() * 1000.;
        reading[submitted % 2] = None;
        let gpu_ms =
            timer.as_mut().and_then(|t| t.collect(submitted as u64)).map_or(0., |spans| spans[0]);

        if ring.as_ref().is_none_or(|r| (r.width, r.height) != size) {
            fence.wait()?;
            generation += 1;
            let mut surfaces = Vec::with_capacity(SLOTS);
            for i in 0..SLOTS {
                let s = SharedSurface::new(device, size.0, size.1, color)?;
                // SAFETY: a render target view of a live texture into a heap slot this ring owns.
                unsafe { device.CreateRenderTargetView(s.resource(), None, rtv(i)) };
                surfaces.push(s);
            }
            let depth = depth_buffer(device, size.0, size.1, DXGI_FORMAT_D32_FLOAT)?;
            // SAFETY: as above, for the depth view.
            unsafe { device.CreateDepthStencilView(&depth, None, dsv) };
            if let Some(old) = ring.replace(Ring {
                surfaces,
                _depth: depth,
                width: size.0,
                height: size.1,
                generation,
            }) {
                retired.push(old);
                if retired.len() > 3 {
                    retired.remove(0);
                }
            }
        }
        let r = ring.as_ref().expect("the ring was just made");
        let slot = (0..SLOTS).find(|&i| !busy[i]).unwrap_or(0);
        let target = r.surfaces[slot].resource();
        let aspect = r.width as f32 / r.height as f32;
        let m = match frame.view_projection.filter(|_| picture.is_none()) {
            Some(then) => reprojection(&then, &camera.view_projection(aspect).0),
            None => IDENTITY,
        };

        let allocator = &allocators[submitted % 2];
        // SAFETY: the list records on this thread only; every view and resource is live until
        // the fence below has passed (the source set is held in `reading` until then).
        unsafe {
            allocator.Reset()?;
            list.Reset(allocator, &warp.pso)?;
            if let Some(t) = &timer {
                t.mark(&list, submitted as u64, 0);
            }
            let to_rt =
                transition(target, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET);
            list.ResourceBarrier(std::slice::from_ref(&to_rt));
            release_barrier(to_rt);
            let rt = rtv(slot);
            list.OMSetRenderTargets(1, Some(&rt), false, Some(&dsv));
            list.ClearRenderTargetView(rt, &clear, None);
            list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 0.0, 0, None);
            list.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: r.width as f32,
                Height: r.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            list.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: r.width as i32,
                bottom: r.height as i32,
            }]);
            warp.draw(&list, &set, source, picture.flatten(), &m);
            // A shared texture crosses to the other device in the common state.
            let to_common =
                transition(target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COMMON);
            list.ResourceBarrier(std::slice::from_ref(&to_common));
            release_barrier(to_common);
            if let Some(t) = timer.as_mut() {
                t.mark(&list, submitted as u64, 1);
                t.resolve(&list, submitted as u64);
            }
            list.Close()?;
            // Only the very first frames read a source still being drawn.
            if world_done.GetCompletedValue() < frame.seq {
                queue.Wait(world_done, frame.seq)?;
            }
            queue.ExecuteCommandLists(&[Some(list.cast()?)]);
        }
        let value = shared_fence.signal(queue)?;
        in_flight[submitted % 2] = fence.signal(queue)?;
        reading[submitted % 2] = Some(set);
        submitted += 1;

        let frame = Frame {
            texture: r.surfaces[slot].handle().0 as usize,
            fence: shared_fence.handle().0 as usize,
            fence_value: value,
            width: r.width,
            height: r.height,
            slot: slot as u8,
            generation: r.generation,
        };
        let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.latest = Some(frame);
        st.taken = false;
        st.presents += 1;
        st.present_wait += waited;
        st.present_gpu += gpu_ms;
    }
}

/// Renders the world (or the test cube) into a source frame as fast as the window paints, at
/// most, and as the GPU allows.
fn world_thread(
    shared: &Shared,
    gpu: &crate::device::Gpu,
    mut cpu_fence: CpuFence,
    present_done: &ID3D12Fence,
) -> Result<()> {
    let device = &gpu.device;
    let color = DXGI_FORMAT_B8G8R8A8_UNORM;
    let depth_format = DXGI_FORMAT_D32_FLOAT;
    let pass = CubePass::new(device, color, depth_format)?;

    // Two frames in flight: one allocator each. The thread records a frame while the GPU
    // still draws the one before, and waits only for the one before that.
    // SAFETY: COM creation calls; everything is owned by this thread.
    let (allocators, list): ([ID3D12CommandAllocator; 2], ID3D12GraphicsCommandList) = unsafe {
        let a: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let b: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let l: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None)?;
        l.Close()?;
        ([a, b], l)
    };
    // The fence value each allocator's last frame signalled, and frames submitted. The value a
    // frame signals is its sequence number, which the present thread compares.
    let mut in_flight = [0u64; 2];
    let mut submitted = 0usize;
    // SAFETY: a query on a live queue.
    let timestamp_freq = unsafe { gpu.queue.GetTimestampFrequency() }.unwrap_or(0);

    let mut world: Option<WorldRenderer> = None;
    // The project's files as last sent, given again to every world opened after them (a DLC
    // level, mods or DLC switch reopens the world without the UI sending them again).
    let mut last_project: Option<Vec<std::path::PathBuf>> = None;
    // The selection and its fields when a widget drag started.
    let mut drag_start: Option<DragStart> = None;

    let mut sources: Option<Arc<Sources>> = None;
    // The window paint count when the last frame was started: the next frame waits for a paint
    // after it, so the world never renders faster than the window shows. Counted from when the
    // frame was published, a paint while it was being made did not count, and every frame then
    // waited for one more: 2 ms of each at 240 paints a second.
    let mut started_at: Option<u64> = None;
    let started = Instant::now();
    let mut last_memory = started;
    let (mut prev_frame, mut worst_window, mut worst) = (started, started, 0f32);
    let mut second_frames = 0u32;
    // A performance line in the log every ten seconds: frames, CPU time, GPU wait, draws and
    // video memory, for comparing builds.
    let (mut perf_start, mut perf_frames, mut perf_cpu, mut perf_gpu) = (started, 0u32, 0f32, 0f32);
    let mut perf_idle = 0f32;
    // The last frame had commands: what they changed is not in the items kept from before it.
    let mut edited = false;
    let mut last_free = started;
    let mut memory_logged = started;
    // This frame's wait for the window to paint the last one.
    let mut frame_idle;
    // Last, so that an error below frees nothing the frame before still draws with.
    let _idle = Idle::new(device, &gpu.queue);

    loop {
        let (size, yaw, pitch, clear, tint, new_world, camera, commands, options, gz) = {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let idle_start = Instant::now();
            rest(&WORLD_BEAT);
            loop {
                if st.stop {
                    // Nothing may be freed while the last frame still runs.
                    cpu_fence.wait()?;
                    if st.quitting {
                        // The process is ending: keep the world, whose gigabytes Windows takes
                        // back at once when it ends, and wait for that.
                        st.parked = true;
                        shared.wake.notify_all();
                        loop {
                            st = shared.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                    }
                    return Ok(());
                }
                let resized = sources.as_ref().is_none_or(|s| (s.width, s.height) != st.size);
                // With generated frames to show between, a frame starts every so many paints.
                let paints = 1 + st.showing.map_or(0, |f| f.made) as u64;
                if started_at.is_none_or(|p| st.paint_seq - p >= paints) || resized {
                    break;
                }
                st = shared.wake.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            frame_idle = idle_start.elapsed().as_secs_f32() * 1000.;
            perf_idle += frame_idle;
            started_at = Some(st.paint_seq);
            let commands = std::mem::take(&mut st.commands);
            let options = st.options.clone();
            if let Some(a) = &st.world {
                st.dlc_levels = a.fs.dlc.clone();
            }
            (
                st.size,
                st.yaw,
                st.pitch,
                st.clear,
                st.tint,
                st.world.take(),
                st.camera,
                commands,
                options,
                (st.gizmo, (st.snap, st.snap_ground), st.mouse, st.selection_mode),
            )
        };
        let mut camera = camera;
        // The CPU half of the frame runs while the GPU finishes the last one: what the streamer
        // finds in the view. Everything that touches GPU objects waits below.
        let wait_start = Instant::now();
        if new_world.is_none()
            && let Some(w) = world.as_mut()
            && size.0 > 0
            && size.1 > 0
        {
            // What is being edited shows in the very next frame.
            let fresh = edited || !commands.is_empty() || drag_start.is_some();
            edited = !commands.is_empty();
            beat(&WORLD_BEAT, "finding what is in view");
            w.prepare(&camera, size.0 as f32 / size.1 as f32, fresh);
        }
        let prep_ms = wait_start.elapsed().as_secs_f32() * 1000.;
        beat(&WORLD_BEAT, "waiting for the GPU");
        let wait_start = Instant::now();
        // Replacing the world, the source frames or objects the passes hold waits for the GPU to
        // finish everything; otherwise only for the frame before the last, whose allocator
        // and staging memory this frame takes over.
        // Room for the frames DLSS makes comes and goes with the source frames.
        let room = world.as_ref().map_or(0, |w| w.frames_made(&options.env)) as usize;
        let resized =
            sources.as_ref().is_none_or(|s| (s.width, s.height) != size || s.made[0].len() != room);
        let idle = new_world.is_some()
            || resized
            || world.as_ref().is_some_and(|w| w.needs_idle(&options.env, options.msaa));
        if idle {
            cpu_fence.wait()?;
        } else {
            cpu_fence.wait_for(in_flight[submitted % 2])?;
        }
        let gpu_wait = wait_start.elapsed().as_secs_f32() * 1000.;
        beat(&WORLD_BEAT, "running commands");
        let commands_start = Instant::now();
        let reopened = new_world.is_some();
        if let Some(assets) = new_world {
            // The old world's resources go with it, after the GPU has finished with them.
            drop(world.take());
            let mut w = WorldRenderer::new(device, color, depth_format, assets)?;
            w.set_video_memory(gpu.video_memory);
            w.set_system_memory(crate::device::system_memory());
            w.set_timestamp_frequency(timestamp_freq);
            log::info!(
                "world opened on {} with {} MB of video memory",
                gpu.name,
                gpu.video_memory >> 20
            );
            world = Some(w);
        }
        let mut commands = commands;
        if world.is_some()
            && reopened
            && let Some(p) = &last_project
            && !commands.iter().any(|c| matches!(c, Command::ProjectFiles(_)))
        {
            log::info!("world reopened: loading the project's {} files again", p.len());
            commands.insert(0, Command::ProjectFiles(p.clone()));
        }
        let mut moved = false;
        let selection_mode = gz.3;
        let mut saved = None;
        let mut project_maps = None;
        // A project set before the world opens waits for it.
        if world.is_none() {
            let keep: Vec<Command> =
                commands.drain(..).filter(|c| matches!(c, Command::ProjectFiles(_))).collect();
            if !keep.is_empty() {
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                let later = std::mem::replace(&mut st.commands, keep);
                st.commands.extend(later);
            }
        }
        let mut gizmo_edit = None;
        let mut gizmo_group: Vec<GizmoEdit> = Vec::new();
        let mut deletions: Vec<Deletion> = Vec::new();
        if let Some(w) = world.as_mut() {
            let aspect = size.0 as f32 / size.1.max(1) as f32;
            w.env = options.env.clone();
            w.hd_textures = options.hd_textures;
            w.set_lod_scale(options.lod_scale);
            if let Err(e) = w.set_samples(device, options.msaa) {
                log::warn!("multisampling: {e}");
            }
            w.helpers = options.helpers.clone();
            w.selection_mode = selection_mode;
            let mut filter = options.filter.clone();
            filter.hour = options.env.hour;
            w.set_filter(filter);
            w.view_height = size.1 as f32;
            let ((mode, world_space), (snap, snap_ground), mouse, _) = gz;
            w.gizmo.mode = mode;
            w.gizmo.world_space = world_space;
            w.gizmo.snap = snap;
            w.snap_ground = snap_ground;
            w.gizmo.scale = options.widget_size;
            for c in commands {
                match c {
                    Command::Pick(x, y) => {
                        w.pick(&camera, aspect, x, y);
                    }
                    Command::PickAdd(x, y) => w.pick_add(&camera, aspect, x, y),
                    Command::Deselect => {
                        w.selected = None;
                        w.selected_item = None;
                    }
                    Command::Select(r) => w.selected = Some(r),
                    Command::EditEntity(r, f) => w.edit(r, f),
                    Command::Delete(r, lods) => w.delete_entity(r, lods),
                    Command::Undelete(r, lods) => w.undelete_entity(r, lods),
                    Command::DeleteSelection(lods) => {
                        let d = w.delete_selection(lods);
                        if d.count + d.kept > 0 {
                            deletions.push(d);
                        }
                    }
                    Command::SelectMany(list) => w.select_many(&list),
                    Command::EditCarGen(r, f) => w.edit_car_gen(r, f),
                    Command::DeleteItem(r) if r.kind.is_collision_part() => {
                        match w.collision_op(athanor_world::edit::CollisionOp::Delete(r)) {
                            Some(d) => {
                                gizmo_edit = Some(GizmoEdit::Collision {
                                    name: d.name,
                                    before: d.before,
                                    after: d.after,
                                });
                            }
                            None => {
                                saved = Some(SaveResult::Notice(
                                    "a file's only bound stays; delete its polygons instead".into(),
                                ));
                            }
                        }
                    }
                    Command::DeleteItem(r) => w.delete_item(r),
                    Command::CollisionAdd(poly, ty, at) => {
                        match w.add_collision_part(&camera, aspect, poly, ty, at) {
                            Some(d) => {
                                gizmo_edit = Some(GizmoEdit::Collision {
                                    name: d.name,
                                    before: d.before,
                                    after: d.after,
                                });
                            }
                            None => {
                                saved = Some(SaveResult::Notice(if poly {
                                    "select a collision file or a part of one with a mesh to add polygons to".into()
                                } else {
                                    "select a collision file or a part of one to add a bound to"
                                        .into()
                                }));
                            }
                        }
                    }
                    Command::CollisionRestore(name, state) => w.restore_collision(name, state),
                    Command::CollisionUp => {
                        w.collision_up();
                    }
                    Command::SelectItem(r) => w.select_item(r),
                    Command::EditItem(r, d) => w.edit_item(r, d),
                    Command::SetLodLight(r, f) => w.set_lod_light(r, f),
                    Command::SetNewMapName(n) => w.set_new_map_name(&n),
                    Command::GrassBrush(r) => w.set_grass_brush(r),
                    Command::PaintGrass(x, y, b) => {
                        w.paint_grass(&camera, aspect, x, y, &b);
                    }
                    Command::EraseGrass(x, y, r, only) => {
                        w.erase_grass(&camera, aspect, x, y, r, only);
                    }
                    Command::AddGrassBatch(x, y, a) => {
                        if !w.add_grass_batch(&camera, aspect, x, y, &a) {
                            saved = Some(SaveResult::Failed(
                                "no loaded map file or ground under the mouse for a grass batch"
                                    .into(),
                            ));
                        }
                    }
                    Command::SetGrassBatch(r, f) => w.set_grass_batch(r, &f),
                    Command::SplitGrassBatch(r, m) => {
                        w.split_grass_batch(r, m);
                    }
                    Command::AddOccluder(p, new_model) => {
                        if w.add_occluder(p, new_model).is_none() {
                            saved = Some(SaveResult::Failed(
                                "no loaded map file around that position for an occluder".into(),
                            ));
                        }
                    }
                    Command::AddScenarioCluster(p) => {
                        if w.add_scenario_cluster(p).is_none() {
                            saved = Some(SaveResult::Failed(
                                "scenario regions are not loaded yet: switch the selection mode \
                                 to Scenario points and wait for them to load"
                                    .into(),
                            ));
                        }
                    }
                    Command::AddScenarioRegion(name) => {
                        saved = Some(match w.add_scenario_region(&name) {
                            Some(_) => SaveResult::Notice(format!(
                                "Added the scenario region {name}; new points outside every \
                                 other region go into it"
                            )),
                            None => SaveResult::Failed("the scenario region was not added".into()),
                        });
                    }
                    Command::ImportNavXml(path) => {
                        let r = std::fs::read_to_string(&path)
                            .map_err(|e| e.to_string())
                            .and_then(|x| w.import_nav_xml(&x));
                        saved = Some(match r {
                            Ok(a) => SaveResult::Notice(format!(
                                "Imported {} as nav mesh cell {} ({}); save to write it",
                                path.display(),
                                a,
                                athanor_formats::navmesh::file_name(a)
                            )),
                            Err(e) => SaveResult::Failed(format!(
                                "{} could not be imported as a nav mesh: {e}",
                                path.display()
                            )),
                        });
                    }
                    Command::ExportNavXml(a, path) => {
                        let r = w
                            .nav_xml(a)
                            .ok_or_else(|| format!("nav mesh cell {a} is not loaded or edited"))
                            .and_then(|x| std::fs::write(&path, x).map_err(|e| e.to_string()));
                        saved = Some(match r {
                            Ok(()) => SaveResult::Notice(format!("Wrote {}", path.display())),
                            Err(e) => SaveResult::Failed(e),
                        });
                    }
                    Command::DeleteOccludeModel(r) => w.delete_occlude_model(r),
                    Command::AddPathLink(a, b) => {
                        w.add_path_link(a, b);
                    }
                    Command::DeletePathLink(a, l) => {
                        w.delete_path_link(a, l);
                    }
                    Command::SetPathLink(a, l, f) => {
                        w.set_path_link(a, l, f);
                    }
                    Command::AddItem(k, p) => {
                        if w.add_item(k, p).is_none() {
                            use athanor_world::items::ItemKind as K;
                            let why = match k {
                                K::Scenario | K::ScenarioNode => format!(
                                    "the {} was not added: scenario regions are not loaded yet \
                                     (switch the selection mode to Scenario points and wait), \
                                     or the selected chain node is gone",
                                    k.name().to_lowercase()
                                ),
                                K::NavMesh | K::NavPoint | K::NavPortal => format!(
                                    "the {} was not added: the cell is full (16383 polygons) \
                                     or the selected polygon is gone",
                                    k.name().to_lowercase()
                                ),
                                _ => format!(
                                    "no map file is loaded here for the {}",
                                    k.name().to_lowercase()
                                ),
                            };
                            saved = Some(SaveResult::Failed(why));
                        }
                    }
                    Command::AddCarGen(p) => {
                        if w.add_car_gen(p).is_none() {
                            saved = Some(SaveResult::Failed(
                                "no map file is loaded here for the car generator".into(),
                            ));
                        }
                    }
                    Command::Add(archetype, at) => {
                        match w.add_entity(&camera, aspect, archetype, at) {
                            Ok((r, note)) => {
                                saved = Some(SaveResult::Notice(note));
                                // An interior's entities are not undone one by one.
                                if r.interior_parts().is_none() {
                                    gizmo_group.push(GizmoEdit::Added(r));
                                }
                            }
                            Err(e) => saved = Some(SaveResult::Notice(e)),
                        }
                    }
                    Command::Edit(f) => {
                        if let Some(r) = w.selected {
                            w.edit(r, f);
                        }
                    }
                    Command::Mlo(r, op) => w.mlo_edit(r, op),
                    Command::ProjectFiles(paths) => {
                        last_project = Some(paths.clone());
                        // Collision files too: left out, a project's `.ybn` (a saved edit of
                        // the game's, a custom interior's) never replaced the game's, so a
                        // saved collision edit was gone at the next start and the next save
                        // of that file began again from the game's.
                        const KINDS: [&str; 7] =
                            ["ytyp", "ymap", "ydr", "ydd", "yft", "ytd", "ybn"];
                        w.set_project_timecycles(timecycle_files(&paths));
                        // Only names and stamps here: models and textures are read from disk
                        // as the camera needs them, so a project of thousands of files costs
                        // its map and archetype files, not gigabytes of reads.
                        let files: Vec<_> = paths
                            .into_iter()
                            .filter(|p| {
                                p.extension().is_some_and(|e| {
                                    KINDS.iter().any(|k| e.eq_ignore_ascii_case(k))
                                })
                            })
                            .collect();
                        let n = files.len();
                        let t = std::time::Instant::now();
                        let maps = w.set_project_files(files);
                        log::info!(
                            "project: {n} files in the world, {} map files, in {:.0} ms",
                            maps.len(),
                            t.elapsed().as_secs_f64() * 1000.
                        );
                        project_maps = Some(maps);
                    }
                    Command::Save(dir) => {
                        saved = Some(match w.save(&dir) {
                            Ok((files, notes)) => SaveResult::Saved(files, notes),
                            Err(e) => SaveResult::Failed(e.to_string()),
                        });
                    }
                    Command::Focus => {
                        if let Some(r) = w.selected {
                            w.focus(&mut camera, r);
                            moved = true;
                        } else if w.focus_item(&mut camera) {
                            moved = true;
                        }
                    }
                    Command::GizmoBegin(x, y) => {
                        if let (Some(r), Some(before)) =
                            (w.selected, w.begin_gizmo(&camera, aspect, x, y))
                        {
                            drag_start = Some(DragStart::Entity(r, before));
                        } else if let Some((r, before)) = w.begin_item_gizmo(&camera, aspect, x, y)
                        {
                            drag_start = Some(DragStart::Item(r, before));
                        }
                    }
                    Command::GizmoEnd => {
                        gizmo_group = w.end_group();
                        w.end_gizmo();
                        match drag_start.take() {
                            Some(DragStart::Entity(r, before)) => {
                                if let Some(s) = w.selection().filter(|s| s.entity == r)
                                    && s.fields != before
                                {
                                    gizmo_edit = Some(GizmoEdit::Entity {
                                        entity: r,
                                        before,
                                        after: s.fields,
                                    });
                                }
                            }
                            Some(DragStart::Item(r, before)) => {
                                // A polygon detached for the drag: one step back to the
                                // file as it was before it was split off.
                                if let Some(e) = w.end_detached_move() {
                                    gizmo_edit = Some(e);
                                } else if let Some(after) = w.item_data(r).filter(|a| *a != before)
                                {
                                    gizmo_edit = Some(GizmoEdit::Item { item: r, before, after });
                                }
                            }
                            None => {}
                        }
                    }
                    Command::PlaceItem(k, at, fallback) => {
                        if w.place_item(&camera, aspect, k, at, fallback).is_none() {
                            saved = Some(SaveResult::Notice(format!(
                                "no map file is loaded here for the {}",
                                k.name().to_lowercase()
                            )));
                        }
                    }
                    Command::NudgeItem(r, by, turn) => {
                        w.detach_for_move(r);
                        let moved = w.nudge_item(r, by, turn);
                        if let Some(e) = w.end_detached_move() {
                            gizmo_edit = Some(e);
                        } else if let Some((before, after)) = moved {
                            gizmo_edit = Some(GizmoEdit::Item { item: r, before, after });
                        }
                    }
                    Command::SnapItemToGround(r) => match w.snap_item_to_ground(r) {
                        Some((before, after)) => {
                            gizmo_edit = Some(GizmoEdit::Item { item: r, before, after });
                        }
                        None => {
                            saved = Some(SaveResult::Notice(
                                "no ground under the selection to drop it onto".into(),
                            ));
                        }
                    },
                    Command::DuplicateItem(r) if r.kind.is_collision_part() => {
                        match w.duplicate_collision_part(&camera, r) {
                            Some(d) => {
                                gizmo_edit = Some(GizmoEdit::Collision {
                                    name: d.name,
                                    before: d.before,
                                    after: d.after,
                                });
                            }
                            None => {
                                saved = Some(SaveResult::Notice(
                                    "only collision polygons and bounds can be copied".into(),
                                ));
                            }
                        }
                    }
                    Command::DuplicateItem(r) => {
                        if w.duplicate_item(&camera, r).is_none() {
                            saved = Some(SaveResult::Notice(format!(
                                "the {} could not be copied",
                                r.kind.name().to_lowercase()
                            )));
                        }
                    }
                }
            }
            match w.take_mlo_note() {
                Some(Ok(n)) if !n.is_empty() => saved = Some(SaveResult::Notice(n)),
                Some(Err(e)) => saved = Some(SaveResult::Failed(e)),
                _ => {}
            }
            w.update_gizmo(&camera, aspect, mouse);
        }
        let selection = world.as_ref().and_then(WorldRenderer::selection);
        let item_selection = world.as_mut().and_then(WorldRenderer::item_selection);
        {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if moved {
                st.camera.position = camera.position;
            }
            if saved.is_some() {
                st.save_result = saved;
            }
            // After the world opened, and after each change of the project's files.
            if let Some(w) = world.as_ref()
                && (reopened || project_maps.is_some() || st.archetypes.is_none())
            {
                let n = st.archetypes.as_ref().map_or(0, |a| a.0) + 1;
                st.archetypes = Some((n, w.world_index()));
            }
            if let Some(m) = project_maps {
                st.project_maps = m;
            }
            st.selection = selection;
            st.item_selection = item_selection;
            if let Some(w) = world.as_ref() {
                st.gizmo_hover = w.gizmo.hovered;
                st.extra_count = w.extra_count();
            }
            if !gizmo_group.is_empty() {
                st.gizmo_group.append(&mut gizmo_group);
            }
            st.deletions.append(&mut deletions);
            if gizmo_edit.is_some() {
                st.gizmo_edit = gizmo_edit;
            }
            if let Some(w) = world.as_ref() {
                if st.weathers.is_empty() {
                    st.weathers = w.weathers();
                    st.clouds = w.clouds();
                }
                if st.timecycle.is_none() {
                    st.timecycle = w.timecycle();
                }
                if st.active_modifiers[..] != *w.active_modifiers() {
                    st.active_modifiers.clear();
                    st.active_modifiers.extend_from_slice(w.active_modifiers());
                }
            }
        }
        if resized {
            let s = Sources::new(device, size.0, size.1, color, room)?;
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.sources = Some(s.clone());
            st.source_frames = [None; SOURCES];
            st.last_read = [0; SOURCES];
            sources = Some(s);
        }
        let set = sources.as_ref().expect("the source frames were just made");
        // The oldest source frame: never the newest finished one, which the window may be
        // showing. Its last reader must finish on the present queue before this frame draws.
        let (slot, last_reader) = {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            // The camera is read again here, after the wait for the GPU and the commands, as
            // late as it can be before the frame is recorded: the input of that wait shows in
            // this frame instead of the next. Items prepared for the camera read earlier are
            // kept when it has only moved within their guard band.
            camera = st.camera;
            let slot =
                (0..SOURCES).min_by_key(|&i| st.source_frames[i].map_or(0, |f| f.seq)).unwrap_or(0);
            st.source_frames[slot] = None;
            (slot, st.last_read[slot])
        };

        let frame_start = Instant::now();
        let commands_ms = (frame_start - commands_start).as_secs_f32() * 1000.;
        beat(&WORLD_BEAT, "recording a frame");
        // The machine's own memory every two seconds, and in the log every ten.
        if frame_start.duration_since(last_free).as_secs() >= 2 {
            last_free = frame_start;
            if let (Some(w), Some((physical, commit))) =
                (world.as_mut(), crate::device::free_memory())
            {
                w.fit_system_memory(physical, commit);
                if frame_start.duration_since(memory_logged).as_secs() >= 10 {
                    memory_logged = frame_start;
                    log::info!(
                        "system memory: {} MB free, {} MB left to commit",
                        physical >> 20,
                        commit >> 20
                    );
                }
            }
        }
        // Twice a second, keep models and textures inside the video memory Windows gives
        // the process now, which other programs change.
        if frame_start.duration_since(last_memory).as_millis() >= 500 {
            last_memory = frame_start;
            if let (Some(w), Some((usage, budget))) = (world.as_mut(), gpu.memory()) {
                w.fit_video_memory(usage, budget);
            }
        }
        let t = started.elapsed().as_secs_f32();
        let aspect = set.width as f32 / set.height as f32;
        let model =
            Mat4::rotation_x(pitch + 0.25 * (t * 0.7).sin()).mul(&Mat4::rotation_y(yaw + t * 0.6));
        let mvp = Mat4::perspective(0.9, aspect, 0.1, 100.0)
            .mul(&Mat4::translation(0.0, 0.0, -4.0))
            .mul(&model);
        let mut constants = [0f32; CONSTANT_WORDS as usize];
        constants[..16].copy_from_slice(mvp.0.as_flattened());
        constants[16..20].copy_from_slice(&tint);
        constants[20..24].copy_from_slice(&[0.4, 0.8, 0.6, 0.0]);

        let (color_tex, depth_tex) = (&set.color[slot], &set.depth[slot]);
        let mut made = 0;
        let allocator = &allocators[submitted % 2];
        // SAFETY: the list records on this thread only; every view and resource is live until the
        // CPU fence below has passed.
        unsafe {
            allocator.Reset()?;
            list.Reset(allocator, &pass.pso)?;
            let to_write = [
                transition(color_tex, READABLE, D3D12_RESOURCE_STATE_RENDER_TARGET),
                transition(depth_tex, READABLE, D3D12_RESOURCE_STATE_DEPTH_WRITE),
            ];
            list.ResourceBarrier(&to_write);
            to_write.into_iter().for_each(release_barrier);
            let rt = set.rtv(slot);
            let dsv = set.dsv(slot);
            list.OMSetRenderTargets(1, Some(&rt), false, Some(&dsv));
            list.ClearRenderTargetView(rt, &clear, None);
            // The world draws with reversed depth (far is 0); the test cube does not.
            let far = if world.is_some() { 0.0 } else { 1.0 };
            list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, far, 0, None);
            list.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: set.width as f32,
                Height: set.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            list.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: set.width as i32,
                bottom: set.height as i32,
            }]);
            match world.as_mut() {
                Some(w) => {
                    made = w.record(
                        device,
                        &list,
                        &camera,
                        aspect,
                        crate::world_renderer::Targets {
                            color: color_tex,
                            depth: depth_tex,
                            made: &set.made[slot],
                            rtv: rt,
                            dsv,
                            width: set.width,
                            height: set.height,
                        },
                    )?
                }
                None => {
                    list.SetGraphicsRootSignature(&pass.root);
                    list.SetGraphicsRoot32BitConstants(
                        0,
                        CONSTANT_WORDS,
                        constants.as_ptr().cast(),
                        0,
                    );
                    list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                    list.DrawInstanced(36, 1, 0, 0);
                }
            }
            let to_read = [
                transition(color_tex, D3D12_RESOURCE_STATE_RENDER_TARGET, READABLE),
                transition(depth_tex, D3D12_RESOURCE_STATE_DEPTH_WRITE, READABLE),
            ];
            list.ResourceBarrier(&to_read);
            to_read.into_iter().for_each(release_barrier);
            list.Close()?;
            if last_reader > 0 {
                gpu.queue.Wait(present_done, last_reader)?;
            }
            if let Some(w) = &world {
                w.wait_for_copies(&gpu.queue)?;
            }
            gpu.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
        }
        // This thread waits for its own work two frames later, before reusing the allocator;
        // the present thread reads the source once the GPU has passed this value.
        let seq = cpu_fence.signal(&gpu.queue)?;
        in_flight[submitted % 2] = seq;
        submitted += 1;

        let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.source_frames[slot] = Some(SourceFrame {
            seq,
            view_projection: world.is_some().then(|| camera.view_projection(aspect).0),
            made,
        });
        shared.wake.notify_all();
        st.stats.frames += 1;
        st.stats.last_frame_ms = frame_start.elapsed().as_secs_f32() * 1000.0 + prep_ms;
        st.stats.gpu_wait_ms = gpu_wait;
        if let Some(w) = &world
            && st.stats.tracing != *w.tracing_status()
        {
            st.stats.tracing = w.tracing_status().clone();
        }
        let now = Instant::now();
        let gap = (now - prev_frame).as_secs_f32() * 1000.;
        worst = worst.max(gap);
        prev_frame = now;
        // A hitch: a frame whose CPU side took long (not the wait for the window or the GPU,
        // which the reprojection hides). Logged with where the time went, to find what loading
        // still does on this thread.
        if gap - frame_idle - gpu_wait > 30. {
            let t = world.as_ref().map(|w| w.timings).unwrap_or_default();
            log::warn!(
                "hitch: {gap:.0} ms between frames (window {frame_idle:.1}, view prep {prep_ms:.1}, GPU wait {gpu_wait:.1}, commands {commands_ms:.1}, uploads {:.1}, streaming {:.1}, draws {:.1}, record {:.1})",
                t.uploads_ms,
                t.stream_ms,
                t.draw_ms,
                st.stats.last_frame_ms - prep_ms,
            );
        }
        perf_frames += 1;
        perf_cpu += st.stats.last_frame_ms;
        perf_gpu += gpu_wait;
        if now - perf_start >= std::time::Duration::from_secs(10) {
            let secs = (now - perf_start).as_secs_f32();
            let n = perf_frames.max(1) as f32;
            match world.as_mut() {
                Some(w) => {
                    let report = w.perf_report();
                    let presents = std::mem::take(&mut st.presents);
                    let present_wait = std::mem::take(&mut st.present_wait);
                    log::info!(
                        "perf: {:.0} fps world, {:.0} shown (present wait {:.2} ms, GPU {:.2}; {:.0} window paints/s, {:.1} ms a frame waiting for the window), frame {:.1} ms (GPU wait {:.1}), worst {:.0} ms, models {} MB, textures {} MB, uploads queued {}; {}",
                        perf_frames as f32 / secs,
                        presents as f32 / secs,
                        present_wait / presents.max(1) as f32,
                        std::mem::take(&mut st.present_gpu) / presents.max(1) as f32,
                        std::mem::take(&mut st.paints) as f32 / secs,
                        perf_idle / n,
                        perf_cpu / n,
                        perf_gpu / n,
                        st.stats.worst_frame_ms,
                        w.stats.model_bytes >> 20,
                        w.stats.texture_bytes >> 20,
                        w.stats.uploads_queued,
                        report
                    )
                }
                None => log::info!("perf: {:.0} fps", perf_frames as f32 / secs),
            }
            (perf_start, perf_frames, perf_cpu, perf_gpu, perf_idle) = (now, 0, 0., 0., 0.);
        }
        second_frames += 1;
        if now - worst_window >= std::time::Duration::from_secs(1) {
            st.stats.fps = second_frames as f32 / (now - worst_window).as_secs_f32();
            second_frames = 0;
            st.stats.worst_frame_ms = worst;
            worst = 0.;
            worst_window = now;
        }
        st.world_stats = world.as_ref().map(|w| w.stats);
    }
}

/// The keys that move the camera, by axis: right, forward, up (virtual-key codes).
const MOVE_KEYS: [&[u16]; 3] =
    [&[b'A' as u16, b'D' as u16], &[b'W' as u16, b'S' as u16], &[b'E' as u16, b'Q' as u16, 0x20]];

/// Whether a key is held now, whichever window has the keyboard.
fn key_down(vk: u16) -> bool {
    // SAFETY: a plain query of the keyboard's state.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(i32::from(vk)) < 0 }
}

/// The name hashes of the map files listed one per line (or separated by commas), as paths or
/// bare names, with or without the extension.
fn ymap_names(list: &str) -> std::sync::Arc<[u32]> {
    list.split(['\n', ',', ';'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            let name = l.rsplit(['/', '\\']).next().unwrap_or(l).to_ascii_lowercase();
            let stem = name.strip_suffix(".ymap").unwrap_or(&name);
            athanor_crypto::hash::joaat_lower(stem.as_bytes())
        })
        .collect()
}

#[cfg(test)]
mod pacing {
    use super::Pacer;

    /// Shows frames drawn every `every` seconds, three generated before each, at 240 paints a
    /// second; returns the pictures shown, in fours a frame.
    fn shown(every: f64) -> Vec<u64> {
        let mut p = Pacer::default();
        (0..480)
            .map(|k| {
                let now = 1. + k as f64 / 240.;
                let newest = ((now - 1.) / every) as u64 + 3;
                let (seq, step) = p.next(now, &[(newest - 1, 3), (newest, 3)]);
                seq * 4 + step as u64
            })
            .skip(120)
            .collect()
    }

    #[test]
    fn every_picture_shows_in_turn() {
        // Four paints a frame: one picture each.
        let v = shown(4. / 240.);
        let steps = v.windows(2).filter(|w| w[1] == w[0] + 1).count();
        assert!(v.windows(2).all(|w| w[1] >= w[0]), "{v:?}");
        assert!(steps * 100 > v.len() * 95, "{steps} of {}: {v:?}", v.len());
        // Slower: each held for a while, none passed over or shown out of turn.
        let v = shown(1. / 40.);
        assert!(v.windows(2).all(|w| w[1] == w[0] || w[1] == w[0] + 1), "{v:?}");
        // Faster than the window can show them all: still in order, and never far behind.
        let v = shown(1. / 120.);
        assert!(v.windows(2).all(|w| w[1] >= w[0]), "{v:?}");
        assert!(v.last().unwrap() / 4 + 2 >= (479f64 / 240. * 120.) as u64 + 3, "{v:?}");
    }
}
