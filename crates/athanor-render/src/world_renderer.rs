//! The world view: streams map files and models around the camera, uploads them, and draws
//! the visible entities.

use std::collections::VecDeque;

use anyhow::{Context, Result};
use athanor_formats::map::EntityFields;
use athanor_game::HashMap;
use athanor_settings::{Denoiser, Dlss, DlssMode, FrameGen, Renderer, Tracing, WeatherEffects};
use athanor_world::clouds::CloudHat;
use athanor_world::math::Vec3;
use athanor_world::mesh::{Blend, Mesh, Part, TerrainBlend, TexRef, VERTEX_SIZE, Water};
use athanor_world::reduce::Level;
use athanor_world::texture::TextureData;
use athanor_world::traffic::{self, Mover, Traffic};
use athanor_world::{
    Assets, Camera, DrawItem, EntityRef, Gizmo, GizmoMode, ItemKind, ItemRef, Lighting, LineVertex,
    Loaded, MapItem, ModelData, Project, StreamStats, Streamer, Timecycle, gizmo,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_PRIMITIVE_TOPOLOGY_LINELIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::device::{release_barrier, transition};
use crate::gpu::{
    CopyQueue, Descriptors, GpuRes, PreparedBuffer, PreparedTexture, SharedDevice, SourceMip,
    Staging, texture_view, upload_buffer, upload_texture,
};
use crate::post::{HDR_FORMAT, Post};
use crate::rt::MeshAccel;
use crate::timer::{COUNTED, GpuTimer, MARKS, SPANS};
use crate::world_pass::{
    DRAW_WORDS, EXTRA_WORD, FrameConstants, LINE_STRIDE, NO_TEXTURE, TERRAIN_WORD, TINT_WORD,
    WorldPass,
};

pub(crate) mod lamps;
mod traced;
mod weather;
use traced::{GrassView, GrassWanted, Rays, Scene, grass_in_view};
use weather::{SHELTER_RADIUS, SHELTER_REACH, SHELTER_SIZE, Weather};

const STAGING_BYTES: u64 = 32 << 20;
/// What one frame copies to video memory before leaving the rest to the next. Resources are
/// created and filled on worker threads; the render thread only records the copies.
const UPLOAD_BYTES_PER_FRAME: u64 = 64 << 20;
/// The most a frame copies while a backlog waits: the budget grows with the backlog up to this,
/// so a burst of loads drains in a few frames instead of trickling in at the idle rate.
const UPLOAD_BYTES_BURST: u64 = 256 << 20;
/// Prepared uploads held before new loads wait. Each one's destination already sits in video
/// memory and its source in shared memory, so the backlog counts against the budget too.
const MAX_BACKLOG: u64 = 768 << 20;
/// Loads being prepared before new ones wait.
const MAX_PREPARING: usize = 384;
const UPLOAD_TIME_PER_FRAME: std::time::Duration = std::time::Duration::from_micros(2000);
/// The most time a frame spends recording copies while a backlog waits. The window reprojects
/// the last world frame at its own rate, so a slower world frame while an area fills in does
/// not slow the view down.
const UPLOAD_TIME_BURST: std::time::Duration = std::time::Duration::from_micros(5000);
/// Models and textures loaded ahead for what is around the camera but out of view stop at this
/// share of their budgets, so they never push out what is in view.
const PREFETCH_SHARE: (usize, usize) = (4, 5);
/// Seconds a model or texture past its budget is kept after its last use before it may go:
/// a second, as CodeWalker's GPUCacheTime, let a glance away free what the glance back loads
/// again.
const GPU_CACHE_SECS: f32 = 2.;
/// The same while what is in view waits for room.
const STARVED_CACHE_SECS: f32 = 0.25;
/// Seconds a grass batch's buffer is kept after it is last drawn.
const GRASS_CACHE_SECS: f32 = 5.;
/// Shader-visible views: one a texture, one a traced mesh and grass batch. A large project with
/// path tracing on passed 1 << 17; the most every card allows is a million.
const DESCRIPTORS: u32 = 1 << 19;
/// Video memory budgets when the adapter's size is unknown.
const MODEL_BUDGET: usize = 1536 << 20;
const TEXTURE_BUDGET: usize = 2048 << 20;

struct GpuMesh {
    _buffer: GpuRes,
    vbv: D3D12_VERTEX_BUFFER_VIEW,
    ibv: D3D12_INDEX_BUFFER_VIEW,
    parts: Vec<Part>,
    /// Reduced versions, finest first, for when the mesh is small on screen.
    levels: Vec<Level>,
    /// What rays meet of it, once path tracing has drawn it.
    accel: Option<Box<MeshAccel>>,
}

/// A place in [`GpuMesh::levels`], or [`FULL`] for the mesh as it is.
type Detail = u8;
const FULL: Detail = u8::MAX;

impl GpuMesh {
    /// The coarsest version within `error` metres of the mesh, of an entity scaled by `scale`.
    #[inline]
    fn detail(&self, error: f32, scale: f32) -> Detail {
        if self.levels.is_empty() {
            return FULL;
        }
        athanor_world::reduce::pick(&self.levels, error / scale.max(1e-6)).map_or(FULL, |i| i as u8)
    }

    /// Part `pi`'s first index and index count at a level of detail.
    #[inline]
    fn range(&self, pi: usize, detail: Detail) -> (u32, u32) {
        match self.levels.get(detail as usize) {
            Some(l) => l.ranges[pi],
            None => (self.parts[pi].first_index, self.parts[pi].index_count),
        }
    }
}

/// How far a reduced mesh's surface may move on screen, in pixels.
const DETAIL_PIXELS: f32 = 0.75;

/// The error allowed for an item in view: [`DETAIL_PIXELS`] at the nearest of its bounds.
/// `pixel` is the view's radians a pixel.
#[inline]
fn view_error(it: &DrawItem, pixel: f32) -> f32 {
    it.near_distance() * pixel * DETAIL_PIXELS
}

struct GpuModel {
    lods: [Option<GpuMesh>; 4],
    lights: Vec<athanor_world::lights::LightDef>,
    bones: Vec<([[f32; 4]; 3], Option<u16>)>,
    sd: Vec<u32>,
    hd: Vec<u32>,
    hd_dist: f32,
    lod_dist: [f32; 4],
    /// Its buffers and embedded textures, the textures counted here and not against the
    /// texture budget: they load and go with the model.
    bytes: usize,
    /// Textures embedded in the drawable, by name, sorted. Kept apart from the dictionaries'
    /// textures: an archetype and a dictionary often share a name, and a texture of each with
    /// the same name would otherwise take one key.
    embedded: Vec<(u32, GpuTexture)>,
    /// The distance it was last drawn at, which eviction weighs with its idle time.
    near: f32,
    /// The clips that move parts' texture coordinates, by `Part::uv_anim`.
    uv_clips: Vec<(u32, std::sync::Arc<athanor_formats::clip::UvClip>)>,
}

impl GpuModel {
    fn embedded(&self, hash: u32) -> Option<u32> {
        let i = self.embedded.binary_search_by_key(&hash, |e| e.0).ok()?;
        Some(self.embedded[i].1.srv)
    }

    /// Hands its buffers and textures to `dead` and its texture views to `slots`.
    fn retire(self, dead: &mut Vec<GpuRes>, slots: &mut Vec<u32>) {
        dead.extend(self.lods.into_iter().flatten().map(|m| m._buffer));
        for (_, t) in self.embedded {
            slots.push(t.srv);
            dead.push(t._tex);
        }
    }
    /// The mesh drawn: the drawable's high detail models, as CodeWalker draws them at any
    /// distance. With drawable LODs loaded, the lowest whose distance still reaches.
    fn mesh_for(&self, distance: f32) -> Option<&GpuMesh> {
        self.lods[self.lod_for(distance)?].as_ref()
    }

    /// Which of `lods` [`Self::mesh_for`] picks.
    fn lod_for(&self, distance: f32) -> Option<usize> {
        let mut pick = None;
        for (i, m) in self.lods.iter().enumerate() {
            if m.is_some() {
                pick = Some(i);
                if distance <= self.lod_dist[i] {
                    break;
                }
            }
        }
        pick
    }
}

enum ModelSlot {
    Requested,
    Missing,
    Ready(Box<GpuModel>, u64),
}

struct GpuTexture {
    _tex: GpuRes,
    srv: u32,
    bytes: usize,
}

/// Streaming counters since the last stream log line, written once a second to the session
/// log (target `athanor::stream`) so a run's loads, evictions and memory can be followed live.
#[derive(Default)]
struct StreamLog {
    frames: u32,
    /// The longest gap between two recorded frames, in milliseconds.
    worst_ms: f32,
    req_models: u32,
    req_txds: u32,
    /// Asked for again after being loaded once and freed: thrashing when high.
    again_models: u32,
    again_txds: u32,
    prefetch_models: u32,
    prefetch_txds: u32,
    up_models: u32,
    up_txds: u32,
    /// Entities left out behind occluders and interior entities past their LOD distance,
    /// summed over the frames, and the most occluder triangles a frame drew.
    occluded: u64,
    interior_far: u64,
    unseen_rooms: u64,
    occluder_tris: usize,
    /// Frames whose prepared items no longer covered the view and were gathered again.
    guard_miss: u32,
    /// Dictionaries asked for again at another detail, and those that arrived.
    req_remip: u32,
    remip_txds: u32,
    up_bytes: u64,
    up_frame_max: u64,
    ev_models: u32,
    ev_model_bytes: u64,
    ev_txds: u32,
    ev_tex_bytes: u64,
    /// Frames on which loading was held back, and why.
    held_backlog: u32,
    held_memory: u32,
    held_models: u32,
    held_textures: u32,
    heap_full: u32,
    /// Budget fits that changed a budget by more than a tenth.
    refits: u32,
}

/// A texture ready to copy, with the size it counts against the budget.
struct PrepTex {
    /// No texel the alpha test would drop.
    solid: bool,
    hash: u32,
    tex: PreparedTexture,
    bytes: usize,
    /// Top mips left out: fewer than asked when the texture is too small to lose more.
    skipped: u8,
}

/// One LOD's vertices and indices in one buffer, ready to copy.
struct PrepMesh {
    buf: PreparedBuffer,
    vbytes: u32,
    ibytes: u32,
    parts: Vec<Part>,
    levels: Vec<Level>,
}

struct PrepModel {
    lods: [Option<PrepMesh>; 4],
    /// Meshes and embedded textures that could not be made.
    lost: usize,
    lights: Vec<athanor_world::lights::LightDef>,
    bones: Vec<([[f32; 4]; 3], Option<u16>)>,
    embedded: Vec<PrepTex>,
    sd: Vec<u32>,
    hd: Vec<u32>,
    hd_dist: f32,
    lod_dist: [f32; 4],
    bytes: usize,
    uv_clips: Vec<(u32, std::sync::Arc<athanor_formats::clip::UvClip>)>,
}

enum Pending {
    Model(u32, Box<PrepModel>),
    /// A dictionary's textures, with the top mips left out of them, and how many more it has
    /// that could not be made.
    Textures(u32, u8, Vec<PrepTex>, usize),
    /// A preparation that failed, which only counts as done.
    Failed,
    /// A grass batch's instances, by map file and batch index.
    Grass((u32, u32), PreparedBuffer, u32, u32, Vec<GrassCell>),
}

/// A grass batch is cut into a grid of cells, its instances ordered cell by cell, so only the
/// cells in view and in range are drawn.
const GRASS_GRID: u32 = 8;

/// One cell of a grass batch: its run of instances and its bounds, in the batch's box from 0
/// to 1.
#[derive(Clone, Copy)]
struct GrassCell {
    start: u32,
    count: u32,
    /// How many of its instances, which come first, the shader's thinning leaves at each
    /// eighth of the share it keeps.
    kept: [u32; 8],
    min: [f32; 3],
    max: [f32; 3],
}

impl GrassCell {
    /// The instances to draw when the shader keeps at most `keep` of them, from 0 to 1.
    fn shown(&self, keep: f32) -> u32 {
        if keep >= 1. { self.count } else { self.kept[((keep.max(0.) * 8.) as usize).min(7)] }
    }
}

/// An instance's place in the grass shader's thinning, 0 to 65535: `vs_grass` keeps those under
/// the share it keeps.
fn grass_rank(i: &[u32; 4]) -> u32 {
    let mut h = i[0].wrapping_mul(0x9E37_79B1) ^ i[1].wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h & 0xFFFF
}

/// Orders a batch's instances cell by cell for drawing. Each instance keeps its turn, which the
/// shader takes from its index in the batch, in the spare bits of its last word.
fn grass_cells(inst: &[[u32; 4]]) -> (Vec<[u32; 4]>, Vec<GrassCell>) {
    let n = (GRASS_GRID * GRASS_GRID) as usize;
    let cell = |i: &[u32; 4]| {
        let x = ((i[0] & 0xFFFF) * GRASS_GRID) >> 16;
        let y = ((i[0] >> 16) * GRASS_GRID) >> 16;
        (y * GRASS_GRID + x) as usize
    };
    let mut counts = vec![0u32; n + 1];
    for i in inst {
        counts[cell(i) + 1] += 1;
    }
    for k in 0..n {
        counts[k + 1] += counts[k];
    }
    let mut cells: Vec<GrassCell> = (0..n)
        .map(|k| GrassCell {
            start: counts[k],
            count: counts[k + 1] - counts[k],
            kept: [0; 8],
            min: [f32::MAX; 3],
            max: [f32::MIN; 3],
        })
        .collect();
    let mut next = counts;
    let mut out = vec![[0u32; 4]; inst.len()];
    for (k, i) in inst.iter().enumerate() {
        let c = cell(i);
        let q = [(i[0] & 0xFFFF) as f32, (i[0] >> 16) as f32, (i[1] & 0xFFFF) as f32]
            .map(|v| v / 65535.);
        let b = &mut cells[c];
        for a in 0..3 {
            b.min[a] = b.min[a].min(q[a]);
            b.max[a] = b.max[a].max(q[a]);
        }
        let mut v = *i;
        v[3] = (v[3] & !0x700) | ((k as u32 & 7) << 8);
        out[next[c] as usize] = v;
        next[c] += 1;
    }
    cells.retain(|c| c.count > 0);
    for c in &mut cells {
        let run = &mut out[c.start as usize..][..c.count as usize];
        run.sort_by_cached_key(grass_rank);
        for (k, n) in c.kept.iter_mut().enumerate() {
            let limit = (k as u32 + 1) * 8192;
            *n = run.partition_point(|i| grass_rank(i) < limit) as u32;
        }
    }
    (out, cells)
}

/// A grass batch's instance buffer.
struct GrassSlot {
    vbv: D3D12_VERTEX_BUFFER_VIEW,
    count: u32,
    used: u64,
    /// The batch's edit version these instances are of.
    version: u32,
    cells: Vec<GrassCell>,
    /// The ray tracer's view of the instances.
    view: Option<crate::rt::Slot>,
    _buf: GpuRes,
}

impl Pending {
    fn bytes(&self) -> u64 {
        match self {
            Self::Model(_, m) => {
                m.lods.iter().flatten().map(|l| l.buf.bytes()).sum::<u64>()
                    + m.embedded.iter().map(|t| t.tex.bytes()).sum::<u64>()
            }
            Self::Textures(_, _, l, _) => l.iter().map(|t| t.tex.bytes()).sum(),
            Self::Failed => 0,
            Self::Grass(_, b, ..) => b.bytes(),
        }
    }

    /// The video memory its resources hold, alignment included.
    fn alloc(&self) -> u64 {
        match self {
            Self::Model(_, m) => {
                m.lods.iter().flatten().map(|l| l.buf.alloc_bytes()).sum::<u64>()
                    + m.embedded.iter().map(|t| t.tex.alloc_bytes()).sum::<u64>()
            }
            Self::Textures(_, _, l, _) => l.iter().map(|t| t.tex.alloc_bytes()).sum(),
            Self::Failed => 0,
            Self::Grass(_, b, ..) => b.alloc_bytes(),
        }
    }
}

/// The GPU preparation threads: resource creation and filling upload memory, off the render
/// thread.
fn prep_pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let n = std::thread::available_parallelism().map_or(4, |n| n.get());
        rayon::ThreadPoolBuilder::new()
            .num_threads((n / 2).clamp(2, 8))
            .thread_name(|i| format!("gpu-prep-{i}"))
            .start_handler(|_| crate::device::background_thread())
            .build()
            .expect("starting the GPU preparation threads")
    })
}

/// A texture ready to copy, with up to `skip` of its top mips left out: fewer when that would
/// take its top mip under [`MIN_TOP_MIP`] or break a block compressed size.
fn prep_texture(device: &ID3D12Device, hash: u32, t: &TextureData, skip: u8) -> Option<PrepTex> {
    let mut s = 0u32;
    let bc = matches!(t.dxgi, 70..=84 | 94..=99);
    while s < skip as u32 && (s + 1) < t.mips.len() as u32 {
        let (w, h) = (t.width >> (s + 1), t.height >> (s + 1));
        if w < MIN_TOP_MIP
            || h < MIN_TOP_MIP
            || w << (s + 1) != t.width
            || h << (s + 1) != t.height
            || (bc && (w % 4 != 0 || h % 4 != 0))
        {
            break;
        }
        s += 1;
    }
    let mips: Vec<SourceMip> = t.mips[s as usize..]
        .iter()
        .map(|m| SourceMip {
            row_pitch: m.row_pitch,
            rows: m.rows,
            bytes: t.data.get(m.offset..).unwrap_or(&[]),
        })
        .collect();
    let format = DXGI_FORMAT(t.dxgi as i32);
    let tex = PreparedTexture::new(device, format, t.width >> s, t.height >> s, &mips)
        .inspect_err(|e| {
            log::warn!(
                target: "athanor::stream",
                "texture {hash:#010x} could not be made ({}x{}, {} mips, format {}): {e}",
                t.width >> s,
                t.height >> s,
                mips.len(),
                t.dxgi
            );
        })
        .ok()?;
    // Counted as the video memory it takes: small textures still take a 64 KB page.
    let bytes = tex.alloc_bytes() as usize;
    let solid = always_solid(t);
    Some(PrepTex { solid, hash, tex, bytes, skipped: s as u8 })
}

fn prep_mesh(device: &ID3D12Device, m: &Mesh) -> Option<PrepMesh> {
    // SAFETY: `Vertex` is repr(C) plain data without padding and `u16` has none either.
    let (v, i) = unsafe {
        (
            std::slice::from_raw_parts(
                m.vertices.as_ptr().cast::<u8>(),
                m.vertices.len() * VERTEX_SIZE,
            ),
            std::slice::from_raw_parts(m.indices.as_ptr().cast::<u8>(), m.indices.len() * 2),
        )
    };
    let (extra, levels) = athanor_world::reduce::reduce(m);
    // SAFETY: as above.
    let e = unsafe { std::slice::from_raw_parts(extra.as_ptr().cast::<u8>(), extra.len() * 2) };
    // Whole words: rays read the indices two at a time.
    let len = (v.len() + i.len() + e.len()).next_multiple_of(4);
    let buf = PreparedBuffer::mesh(device, len as u64, |out| {
        let (a, rest) = out.split_at_mut(v.len());
        let (b, rest) = rest.split_at_mut(i.len());
        let (c, pad) = rest.split_at_mut(e.len());
        a.copy_from_slice(v);
        b.copy_from_slice(i);
        c.copy_from_slice(e);
        pad.fill(0);
    })
    .ok()?;
    Some(PrepMesh {
        buf,
        vbytes: v.len() as u32,
        ibytes: (i.len() + e.len()) as u32,
        parts: m.parts.clone(),
        levels,
    })
}

fn prep_model(device: &ID3D12Device, m: &ModelData) -> PrepModel {
    let mut lods: [Option<PrepMesh>; 4] = [None, None, None, None];
    let (mut bytes, mut lost) = (0, 0);
    for (i, mesh) in m.lods.iter().enumerate() {
        if let Some(mesh) = mesh {
            lods[i] = prep_mesh(device, mesh);
            lost += lods[i].is_none() as usize;
            // The video memory taken, a 64 KB page at least per buffer.
            bytes += lods[i].as_ref().map_or(0, |l| l.buf.alloc_bytes() as usize);
        }
    }
    let embedded: Vec<PrepTex> =
        m.embedded.iter().filter_map(|(h, t)| prep_texture(device, *h, t, 0)).collect();
    PrepModel {
        lods,
        lost: lost + m.embedded.len() - embedded.len(),
        lights: m.lights.clone(),
        bones: m.bones.clone(),
        embedded,
        sd: m.sd_chain.clone(),
        hd: m.hd_chain.clone(),
        hd_dist: m.hd_dist,
        lod_dist: m.lod_dist,
        bytes,
        uv_clips: m.uv_clips.clone(),
    }
}

/// Resources sent to the release thread and not yet released, and the longest a batch took
/// to release since the stream log last read it, in microseconds.
static REAP_QUEUED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static REAP_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Released resources go to a thread of their own: freeing video memory can take the driver a
/// while, and the render thread has already waited for the GPU to finish with them.
fn reap(dead: Vec<GpuRes>) {
    use std::sync::atomic::Ordering;
    static TX: std::sync::OnceLock<std::sync::mpsc::Sender<Reaped>> = std::sync::OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Reaped>();
        let _ = std::thread::Builder::new().name("gpu-release".into()).spawn(move || {
            for r in rx {
                let n = r.0.len();
                let t = std::time::Instant::now();
                drop(r);
                REAP_MAX_US.fetch_max(t.elapsed().as_micros() as u64, Ordering::Relaxed);
                REAP_QUEUED.fetch_sub(n, Ordering::Relaxed);
            }
        });
        tx
    });
    REAP_QUEUED.fetch_add(dead.len(), Ordering::Relaxed);
    let _ = tx.send(Reaped(dead));
}

struct Reaped(Vec<GpuRes>);
// SAFETY: resources the GPU has finished with, only released on the other side.
unsafe impl Send for Reaped {}

/// CPU milliseconds of one frame's stages on the render thread.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct FrameTimings {
    /// Taking finished loads and recording their copies.
    pub uploads_ms: f32,
    /// The map file and LOD tree walk.
    pub stream_ms: f32,
    /// Recording the draws.
    pub draw_ms: f32,
    /// Finding the shadow casters and their textures.
    pub shadow_ms: f32,
    /// Resolving the main pass's draws: constants and textures.
    pub main_ms: f32,
    /// Recording the shadow and main draws, on the bundle threads or this one.
    pub bundle_ms: f32,
}

/// Sums over the frames between two performance reports.
#[derive(Debug, Default, Clone, Copy)]
struct PerfSums {
    frames: u32,
    stream: f32,
    uploads: f32,
    shadow: f32,
    main: f32,
    bundle: f32,
    draw: f32,
    draws: usize,
    shadow_draws: usize,
    depth_draws: usize,
    items: usize,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WorldStats {
    pub timings: FrameTimings,
    pub stream: StreamStats,
    pub models: usize,
    pub model_bytes: usize,
    pub textures: usize,
    pub texture_bytes: usize,
    pub draws: usize,
    pub uploads_queued: usize,
}

/// The selected and hovered entities, which draw tinted.
#[derive(Debug, Clone, Copy, Default)]
struct Marks {
    selected: Option<EntityRef>,
    hovered: Option<EntityRef>,
}

impl Marks {
    /// The highlight word: positive for the selection, negative for the hover.
    #[inline]
    fn of(self, e: EntityRef) -> f32 {
        if self.selected == Some(e) {
            0.45
        } else if self.hovered == Some(e) {
            -0.3
        } else {
            0.
        }
    }
}

fn draw_constants(it: &DrawItem, marks: Marks) -> [f32; DRAW_WORDS as usize] {
    let w = &it.transform.0;
    let hl = marks.of(it.entity);
    let mut c = [0.; DRAW_WORDS as usize];
    c[..16].copy_from_slice(&[
        w[0][0], w[0][1], w[0][2], w[0][3], w[1][0], w[1][1], w[1][2], w[1][3], w[2][0], w[2][1],
        w[2][2], w[2][3], 0., 0., 0., hl,
    ]);
    for (k, m) in it.lights.iter().enumerate() {
        c[48 + k] = f32::from_bits(*m);
    }
    c[TINT_WORD as usize + 3] = f32::from_bits(it.interior as u32);
    c
}

/// A part's material words (16 on): bumpiness, specular intensity, whether it has normal and
/// specular maps, then the specular channel mask.
fn material_words(p: &Part, normal: bool, spec: bool) -> [f32; 8] {
    let m = p.spec_mask;
    [p.bumpiness, p.spec_intensity, normal as u32 as f32, spec as u32 as f32, m[0], m[1], m[2], 0.]
}

/// A tinted part's words (36 on): the palette's heap index, the mode, the entity's row and
/// whether it is inside an interior.
/// `None` when the part is untinted or its palette has not loaded.
fn tint_words(
    p: &Part,
    it: &DrawItem,
    resolve: impl FnOnce(TexRef) -> Option<u32>,
) -> Option<[u32; 4]> {
    if p.tint_mode == 0 {
        return None;
    }
    let t = resolve(p.tint?)?;
    Some([t, p.tint_mode as u32, it.tint as u32, it.interior as u32])
}

/// A terrain part's words (24 on): its layers and their normal maps by heap index, the lookup
/// mask, the blend mode and whether any layer has a normal map.
/// A part's extra words (40 on): the second diffuse and the detail map by heap index, which of
/// them are present, the decal variant, and the detail settings or dirt mask. `None` when it
/// has none of them.
fn extra_words(p: &Part, mut resolve: impl FnMut(TexRef) -> Option<u32>) -> Option<[u32; 8]> {
    if p.diffuse2.is_none() && p.detail.is_none() && p.decal == 0 {
        return None;
    }
    let d2 = p.diffuse2.and_then(&mut resolve);
    let dt = p.detail.and_then(&mut resolve);
    let flags = d2.is_some() as u32 | (dt.is_some() as u32) << 1;
    let s = p.detail_settings.map(f32::to_bits);
    Some([d2.unwrap_or(0), dt.unwrap_or(0), flags, p.decal as u32, s[0], s[1], s[2], s[3]])
}

/// The seconds texture coordinate animations play at this frame, as `f64` bits; NaN while
/// they are turned off.
static UV_TIME: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0x7FF8_0000_0000_0000);

/// The terrain words of a part whose texture coordinates a clip moves: the clip's two rows at
/// this frame, after undoing the static rows baked into its vertices, and the flag (terM.w)
/// the vertex shader reads them by. `None` for anything else.
fn uv_words(g: &GpuModel, p: &Part) -> Option<[u32; 12]> {
    if p.uv_anim == 0 || g.uv_clips.is_empty() || p.terrain != TerrainBlend::None {
        return None;
    }
    let t = f64::from_bits(UV_TIME.load(std::sync::atomic::Ordering::Relaxed));
    if t.is_nan() {
        return None;
    }
    let clip = &g.uv_clips.iter().find(|(u, _)| *u == p.uv_anim)?.1;
    let a = clip.rows(t);
    // The baked rows' inverse, so the clip's rows apply to the original coordinates.
    let [[s00, s01, s02], [s10, s11, s12]] = p.uv_static;
    let det = s00 * s11 - s01 * s10;
    let inv = if det.abs() > 1e-8 {
        let (i00, i01, i10, i11) = (s11 / det, -s01 / det, -s10 / det, s00 / det);
        [[i00, i01, -(i00 * s02 + i01 * s12)], [i10, i11, -(i10 * s02 + i11 * s12)]]
    } else {
        [[1., 0., 0.], [0., 1., 0.]]
    };
    let row = |r: [f32; 4]| -> [f32; 3] {
        [
            r[0] * inv[0][0] + r[1] * inv[1][0],
            r[0] * inv[0][1] + r[1] * inv[1][1],
            r[0] * inv[0][2] + r[1] * inv[1][2] + r[2],
        ]
    };
    let (r0, r1) = (row(a[0]), row(a[1]));
    let mut w = [0u32; 12];
    w[..3].copy_from_slice(&r0.map(f32::to_bits));
    w[4..7].copy_from_slice(&r1.map(f32::to_bits));
    w[11] = 1;
    Some(w)
}

fn terrain_words(p: &Part, mut resolve: impl FnMut(TexRef) -> Option<u32>) -> [u32; 12] {
    let mut w = [NO_TEXTURE; 12];
    for k in 0..4 {
        if let Some(t) = p.layers[k] {
            w[k] = resolve(t).unwrap_or(NO_TEXTURE);
        }
        if let Some(t) = p.layer_normals[k] {
            w[4 + k] = resolve(t).unwrap_or(NO_TEXTURE);
        }
    }
    w[8] = p.mask.and_then(&mut resolve).unwrap_or(NO_TEXTURE);
    w[9] = p.terrain as u32;
    w[10] = w[4..8].iter().any(|&t| t != NO_TEXTURE) as u32;
    w[11] = 0;
    w
}

/// How far from the camera drawable lights are gathered.
const LIGHT_RANGE: f32 = 120.;
/// The most drawable lights the rasterizer lights per frame, nearest first.
const MAX_LIGHTS: usize = 128;

/// A drawable light as the pixel shaders read it.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct GpuLight {
    pub position: [f32; 3],
    pub falloff: f32,
    pub colour: [f32; 3],
    pub falloff_exponent: f32,
    pub direction: [f32; 3],
    pub kind: u32,
    pub cone_inner: f32,
    pub cone_outer: f32,
    pub extent: f32,
    /// Bit 0 interior surfaces only, bit 1 exterior only, bit 2 no highlights, bit 3 the
    /// culling plane is used.
    pub flags: u32,
    /// The culling plane: xyz its normal in the world, w its offset.
    pub plane: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<GpuLight>() == 80);

/// The beam of a vehicle's headlights, both as one.
const HEADLIGHT: GpuLight = GpuLight {
    position: [0.; 3],
    falloff: 26.,
    colour: [13., 11.5, 9.],
    falloff_exponent: 8.,
    direction: [0., 1., 0.],
    kind: athanor_world::lights::LightKind::Spot as u32,
    cone_inner: 0.2,
    cone_outer: 0.7,
    extent: 0.,
    flags: 2,
    plane: [0.; 4],
};

/// The light grid's cells around the camera, and their size in metres; the shader has the same.
const GRID: [i32; 3] = [32, 32, 8];
const GRID_CELL: f32 = 4.;

/// Which lights reach each cell of the grid around `cam`, for the pixel shader to try only
/// those. The cells at the edges stand for everything past them.
pub(crate) fn light_grid(lights: &[GpuLight], cam: Vec3, out: &mut Vec<[u32; 4]>) {
    out.clear();
    out.resize((GRID[0] * GRID[1] * GRID[2]) as usize, [0; 4]);
    let cam = cam.to_array();
    for (k, l) in lights.iter().enumerate() {
        // A little over its reach, so rounding never cuts a light off at a cell's edge.
        let r = l.falloff + l.extent.abs() + 0.05;
        let cell = |a: usize, v: f32| {
            let c = (v / GRID_CELL).floor() - (cam[a] / GRID_CELL).floor();
            (c as i32).saturating_add(GRID[a] / 2).clamp(0, GRID[a] - 1)
        };
        let lo: [i32; 3] = std::array::from_fn(|a| cell(a, l.position[a] - r));
        let hi: [i32; 3] = std::array::from_fn(|a| cell(a, l.position[a] + r));
        for z in lo[2]..=hi[2] {
            for y in lo[1]..=hi[1] {
                let row = (z * GRID[1] + y) * GRID[0];
                for c in &mut out[(row + lo[0]) as usize..=(row + hi[0]) as usize] {
                    c[k >> 5] |= 1 << (k & 31);
                }
            }
        }
    }
}

/// One entity of an instanced draw, as the vertex shader reads it.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct GpuInstance {
    rows: [[f32; 4]; 3],
    /// Highlight, tint palette row, 1 inside an interior.
    sel: [f32; 4],
    lights: [u32; 4],
}

const _: () = assert!(std::mem::size_of::<GpuInstance>() == 80);

/// Below this many opaque and alpha-tested draws, they are recorded on the render thread.
const BUNDLE_MIN_DRAWS: usize = 1024;

/// Threads that record bundles of the main pass: all cores but two, up to twelve. Half the
/// cores, at most six, left recording 25,000 items' draws at 23 ms a frame.
fn bundle_workers() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(2).clamp(1, 12))
}

/// Triangles a depth-first draw may have for each of these pixels it covers, at most: big
/// surfaces hide much for little, dense small meshes cost their vertices twice and hide nothing.
const DEPTH_FIRST_PIXELS: f32 = 12.;
/// Frames between two trials of the depth-first pass, and the frames each side of one runs.
const TRIAL_EVERY: u64 = 600;
const TRIAL_FRAMES: u64 = 20;
/// Frames left out at the start of each side, while the last side's still finish.
const TRIAL_SETTLE: u64 = 4;

/// Whether the opaque pass is preceded by one that only writes depth. It saves shading what is
/// hidden and costs the vertices again; which wins depends on the place, the settings and the
/// card, so it is measured: every few seconds a few frames draw each way, and the faster stays.
/// The picture is the same either way.
struct DepthFirst {
    on: bool,
    /// Frames since the last trial began.
    at: u64,
    /// What each frame in flight drew with, and whether it counts for the trial.
    drew: [Option<(bool, bool)>; 2],
    /// This trial's milliseconds and frames, without and with.
    trial: [(f32, u32); 2],
    /// Every trial's since the last perf line, for it.
    log: [(f32, u32); 2],
    switches: u32,
}

impl Default for DepthFirst {
    fn default() -> Self {
        Self {
            on: true,
            at: 0,
            drew: [None; 2],
            trial: Default::default(),
            log: Default::default(),
            switches: 0,
        }
    }
}

impl DepthFirst {
    /// Takes in what the frame that last used this slot measured (the milliseconds the two
    /// ways differ in), and says whether this frame draws depth first.
    fn next(&mut self, slot: usize, ms: Option<f32>) -> bool {
        if let (Some((with, true)), Some(ms)) = (self.drew[slot].take(), ms) {
            for t in [&mut self.trial[with as usize], &mut self.log[with as usize]] {
                t.0 += ms;
                t.1 += 1;
            }
        }
        let at = self.at;
        self.at += 1;
        let within = at % TRIAL_FRAMES >= TRIAL_SETTLE;
        let (with, counts) = match at / TRIAL_FRAMES {
            0 => (self.on, within),
            1 => (!self.on, within),
            _ => (self.on, false),
        };
        if at == 2 * TRIAL_FRAMES + 2 {
            let [off, on] =
                std::mem::take(&mut self.trial).map(|(ms, n)| (n, ms / n.max(1) as f32));
            if off.0 >= 8 && on.0 >= 8 {
                let (now, other) = if self.on { (on.1, off.1) } else { (off.1, on.1) };
                // A clear win only, so the choice does not flicker between equals.
                if other < now * 0.97 {
                    self.on = !self.on;
                    self.switches += 1;
                }
            }
        }
        if at >= TRIAL_EVERY {
            self.at = 0;
        }
        self.drew[slot] = Some((with, counts));
        with
    }
}

/// Whether no texel of a texture has an alpha the alpha test (at a third) would drop, filtered
/// or not. Formats it does not read say no.
fn always_solid(t: &TextureData) -> bool {
    // The lowest alpha counted as solid: above the test's, for the rounding of filtering.
    const LEAST: u8 = 90;
    let blocks = |bytes: usize, ok: fn(&[u8]) -> bool| {
        t.mips.iter().all(|m| {
            let len = m.row_pitch as usize * m.rows as usize;
            t.data.get(m.offset..m.offset + len).is_some_and(|d| d.chunks_exact(bytes).all(ok))
        })
    };
    match t.dxgi {
        // BC1: a block whose first colour is not above its second has a transparent index, 3.
        70..=72 => blocks(8, |b| {
            let c = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
            let x = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
            c(0) > c(2) || x & (x >> 1) & 0x5555_5555 == 0
        }),
        // BC2: four bits a texel.
        73..=75 => blocks(16, |b| b[..8].iter().all(|a| a & 15 >= 6 && a >> 4 >= 6)),
        // BC3: two ends and steps between them; with the first not above the second, index 6 is
        // fully transparent.
        76..=78 => blocks(16, |b| {
            if b[0].min(b[1]) < LEAST {
                return false;
            }
            if b[0] > b[1] {
                return true;
            }
            let x = u64::from_le_bytes([b[2], b[3], b[4], b[5], b[6], b[7], 0, 0]);
            (0..16).all(|i| (x >> (3 * i)) & 7 != 6)
        }),
        // BC4 and BC5, and the formats with an unused alpha, read as opaque.
        79..=84 | 88 | 93 => true,
        _ => false,
    }
}

/// One opaque or alpha-tested draw, its constants and textures resolved.
#[derive(Clone, Copy)]
struct MainDraw {
    /// 0 solid, 1 alpha tested, 2 alpha tested by sample coverage: the pipeline drawing it.
    kind: u8,
    /// Whether the depth-first pass draws it too.
    first: bool,
    /// The nearest instance's distance, for drawing front to back.
    dist: f32,
    vbv: D3D12_VERTEX_BUFFER_VIEW,
    ibv: D3D12_INDEX_BUFFER_VIEW,
    consts: [u32; DRAW_WORDS as usize],
    /// Diffuse, normal and specular tables (root parameters 2, 4 and 5).
    tex: [D3D12_GPU_DESCRIPTOR_HANDLE; 3],
    index_count: u32,
    count: u32,
    first_index: u32,
    base_vertex: i32,
}

/// Records draws, setting the pipeline and buffers only when they change.
///
/// # Safety
/// `list` is open, with the world's root signature, heaps and frame parameters bound.
unsafe fn record_main(
    list: &ID3D12GraphicsCommandList,
    draws: &[MainDraw],
    psos: &[ID3D12PipelineState; 3],
) {
    let mut pso = None;
    let mut vb = None;
    // Tables set only when they change: a mesh's parts and neighbouring draws often share
    // them, and each set is a call into the driver.
    let mut tex = [u64::MAX; 3];
    // SAFETY: per the caller.
    unsafe {
        for d in draws {
            if pso != Some(d.kind) {
                list.SetPipelineState(&psos[d.kind as usize]);
                pso = Some(d.kind);
            }
            if vb != Some(d.vbv.BufferLocation) {
                list.IASetVertexBuffers(0, Some(&[d.vbv]));
                list.IASetIndexBuffer(Some(&d.ibv));
                vb = Some(d.vbv.BufferLocation);
            }
            list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, d.consts.as_ptr().cast(), 0);
            for (k, slot) in [2, 4, 5].into_iter().enumerate() {
                if tex[k] != d.tex[k].ptr {
                    list.SetGraphicsRootDescriptorTable(slot, d.tex[k]);
                    tex[k] = d.tex[k].ptr;
                }
            }
            list.DrawIndexedInstanced(d.index_count, d.count, d.first_index, d.base_vertex, 0);
        }
    }
}

/// Records the depth-first pass's share of `draws`.
///
/// # Safety
/// As [`record_main`].
unsafe fn record_depth_first(
    list: &ID3D12GraphicsCommandList,
    draws: &[MainDraw],
    psos: &[ID3D12PipelineState; 2],
) {
    let (mut pso, mut vb, mut tex) = (None, None, u64::MAX);
    // SAFETY: per the caller.
    unsafe {
        for d in draws.iter().filter(|d| d.first) {
            let tested = d.kind != 0;
            if pso != Some(tested) {
                list.SetPipelineState(&psos[tested as usize]);
                pso = Some(tested);
            }
            if vb != Some(d.vbv.BufferLocation) {
                list.IASetVertexBuffers(0, Some(&[d.vbv]));
                list.IASetIndexBuffer(Some(&d.ibv));
                vb = Some(d.vbv.BufferLocation);
            }
            list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, d.consts.as_ptr().cast(), 0);
            if tested && tex != d.tex[0].ptr {
                list.SetGraphicsRootDescriptorTable(2, d.tex[0]);
                tex = d.tex[0].ptr;
            }
            list.DrawIndexedInstanced(d.index_count, d.count, d.first_index, d.base_vertex, 0);
        }
    }
}

/// What a bundle job draws: one cascade's casters, the depth-first pass or the main pass.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    Cascade(usize),
    DepthFirst,
    Main,
}

/// One shadow caster draw (a run of instances), its constants and texture resolved.
struct ShadowDraw {
    vbv: D3D12_VERTEX_BUFFER_VIEW,
    ibv: D3D12_INDEX_BUFFER_VIEW,
    consts: [u32; DRAW_WORDS as usize],
    /// The diffuse table for the alpha test; `None` when no texel of it would be dropped.
    tex: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    index_count: u32,
    count: u32,
    first_index: u32,
    base_vertex: i32,
}

/// Records shadow draws with the solid and the alpha-tested pipeline, setting pipelines and
/// buffers only when they change.
///
/// # Safety
/// `list` is open, with the world's root signature, heaps and the cascade's constants bound.
unsafe fn record_shadow(
    list: &ID3D12GraphicsCommandList,
    draws: &[ShadowDraw],
    psos: &[ID3D12PipelineState; 2],
) {
    let mut vb = None;
    let mut bound = None;
    // SAFETY: per the caller.
    unsafe {
        for d in draws {
            if vb != Some(d.vbv.BufferLocation) {
                list.IASetVertexBuffers(0, Some(&[d.vbv]));
                list.IASetIndexBuffer(Some(&d.ibv));
                vb = Some(d.vbv.BufferLocation);
            }
            list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, d.consts.as_ptr().cast(), 0);
            let tested = d.tex.is_some();
            if bound != Some(tested) {
                list.SetPipelineState(&psos[tested as usize]);
                bound = Some(tested);
            }
            if let Some(t) = d.tex {
                list.SetGraphicsRootDescriptorTable(2, t);
            }
            list.DrawIndexedInstanced(d.index_count, d.count, d.first_index, d.base_vertex, 0);
        }
    }
}

/// A frame's bundle jobs, taken in turn by the bundle threads.
struct BundleJobs<'a> {
    roots: BundleRoots,
    white: D3D12_GPU_DESCRIPTOR_HANDLE,
    shadow_cb: [u64; VIEWS],
    shadow_psos: [ID3D12PipelineState; 2],
    psos: [ID3D12PipelineState; 3],
    depth_psos: [ID3D12PipelineState; 2],
    shadows: &'a [Vec<ShadowDraw>],
    main: &'a [MainDraw],
    /// Each job's pass and range of draws; job `j` records into
    /// `bundles[j]`.
    jobs: &'a [(Job, std::ops::Range<usize>)],
    bundles: &'a [Bundle],
    next: std::sync::atomic::AtomicUsize,
}

impl BundleJobs<'_> {
    fn run(&self) -> Result<()> {
        use std::sync::atomic::Ordering;
        loop {
            let j = self.next.fetch_add(1, Ordering::Relaxed);
            let Some((job, range)) = self.jobs.get(j) else { return Ok(()) };
            let b = &self.bundles[j];
            match *job {
                Job::Cascade(k) => {
                    let roots = BundleRoots {
                        cb: self.shadow_cb[k],
                        shadow: self.white,
                        heap: self.roots.heap.clone(),
                        root: self.roots.root.clone(),
                        ..self.roots
                    };
                    let draws = &self.shadows[k][range.clone()];
                    b.record(&roots, |l| {
                        // SAFETY: the bundle is open with the frame's bindings set.
                        unsafe {
                            record_shadow(l, draws, &self.shadow_psos);
                        }
                    })?;
                }
                Job::DepthFirst => {
                    let draws = &self.main[range.clone()];
                    // SAFETY: as above.
                    b.record(&self.roots, |l| unsafe {
                        record_depth_first(l, draws, &self.depth_psos)
                    })?;
                }
                Job::Main => {
                    let draws = &self.main[range.clone()];
                    // SAFETY: as above.
                    b.record(&self.roots, |l| unsafe { record_main(l, draws, &self.psos) })?;
                }
            }
        }
    }
}

/// The frame's bindings a bundle sets again for itself.
struct BundleRoots {
    heap: ID3D12DescriptorHeap,
    root: ID3D12RootSignature,
    cb: u64,
    shadow: D3D12_GPU_DESCRIPTOR_HANDLE,
    textures: D3D12_GPU_DESCRIPTOR_HANDLE,
    lights: u64,
    instances: u64,
}

/// A bundle and its allocator, recorded on a worker thread each frame.
struct Bundle {
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
}

impl Bundle {
    fn new(device: &ID3D12Device) -> Result<Self> {
        // SAFETY: plain creation calls.
        unsafe {
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_BUNDLE)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_BUNDLE, &alloc, None)?;
            list.Close()?;
            Ok(Self { alloc, list })
        }
    }

    /// Records the frame's bindings, then `draws`. The frame that last used this bundle has
    /// finished on the GPU, so the allocator can be reset.
    fn record(
        &self,
        r: &BundleRoots,
        draws: impl FnOnce(&ID3D12GraphicsCommandList),
    ) -> Result<()> {
        // SAFETY: this bundle is recorded by one thread at a time and executed after; every
        // resource it names outlives the frame.
        unsafe {
            self.alloc.Reset()?;
            self.list.Reset(&self.alloc, None)?;
            self.list.SetDescriptorHeaps(&[Some(r.heap.clone())]);
            self.list.SetGraphicsRootSignature(&r.root);
            self.list.SetGraphicsRootConstantBufferView(1, r.cb);
            self.list.SetGraphicsRootDescriptorTable(3, r.shadow);
            self.list.SetGraphicsRootDescriptorTable(6, r.textures);
            self.list.SetGraphicsRootShaderResourceView(7, r.lights);
            self.list.SetGraphicsRootShaderResourceView(8, r.instances);
            self.list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            draws(&self.list);
            self.list.Close()?;
        }
        Ok(())
    }
}

/// Shares render-thread objects with the bundle threads for the length of a scope.
struct SyncRef<T>(T);
// SAFETY: D3D12 objects are free-threaded for the calls made here (recording into distinct
// bundles, reading shared pipelines and heaps), and the scope ends before they change.
unsafe impl<T> Send for SyncRef<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for SyncRef<T> {}

/// A water quad's triangles, as CodeWalker builds them: corners 0 to 3 at (min x, min y),
/// (max x, min y), (min x, max y) and (max x, max y), each carrying its alpha in every colour
/// channel; type 0 is the whole rectangle and types 1 to 4 one triangle of it, which follow
/// diagonal shores. Drawn whole, those spread water over the land beside them.
fn water_quad_triangles(
    q: &athanor_world::water::WaterQuad,
) -> impl Iterator<Item = LineVertex> + '_ {
    let corner = |k: usize| {
        let x = if k & 1 == 0 { q.min[0] } else { q.max[0] };
        let y = if k & 2 == 0 { q.min[1] } else { q.max[1] };
        let a = q.alpha[k].clamp(0., 255.) as u8;
        LineVertex { position: [x, y, q.z], colour: gizmo::rgba(a, a, a, a) }
    };
    let idx: &'static [usize] = match q.kind {
        0 => &[0, 2, 1, 1, 2, 3],
        1 => &[0, 1, 2],
        2 => &[0, 3, 2],
        3 => &[1, 3, 2],
        4 => &[0, 1, 3],
        _ => &[],
    };
    idx.iter().map(move |&k| corner(k))
}

/// graphics.ytd, which holds the water's ripple and colour maps.
const GRAPHICS: u32 = athanor_crypto::hash::joaat_lower(b"graphics");
/// graphics.ytd's waterbump, waterbump2 and waterfog.
const WATER_TEXTURES: [u32; 3] = [
    athanor_crypto::hash::joaat_lower(b"waterbump"),
    athanor_crypto::hash::joaat_lower(b"waterbump2"),
    athanor_crypto::hash::joaat_lower(b"waterfog"),
];

/// A water draw's words: 16 to 19 the ripples and the mode, 40 to 43 the water maps' heap
/// indices and the flow map's; see the shaders' `ps_water`.
fn water_words(water: Water, ripple: [f32; 3], flow: Option<u32>, maps: [u32; 3], dc: &mut [f32]) {
    let mode = match water {
        Water::Foam => 1.,
        Water::TerrainFoam => 2.,
        _ => 0.,
    };
    dc[16..20].copy_from_slice(&[ripple[0], ripple[1], ripple[2], mode]);
    for (k, m) in maps.into_iter().chain([flow.unwrap_or(NO_TEXTURE)]).enumerate() {
        dc[EXTRA_WORD as usize + k] = f32::from_bits(m);
    }
}

#[inline]
fn tex_key(owner: u32, hash: u32) -> u64 {
    ((owner as u64) << 32) | hash as u64
}

/// Texture dictionaries kept loaded whose textures any model may use, as CodeWalker keeps them.
const RESIDENT: [u32; 2] = [
    athanor_crypto::hash::joaat_lower(b"mapdetail"),
    athanor_crypto::hash::joaat_lower(b"vehshare"),
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum TxdState {
    /// Asked for, with this many of its top mips left out.
    Requested(u8),
    Loaded(TxdUse),
}

/// A loaded dictionary's use: what eviction ages it by and what its textures' detail follows.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TxdUse {
    /// The last frame it was drawn from or consulted, its textures found or not: a dictionary
    /// a model needs stays while the model draws, whichever dictionary its textures came from.
    used: u64,
    /// The video memory its textures take.
    bytes: usize,
    /// Top mips left out of its textures as loaded.
    skip: u8,
    /// The nearest distance it was used at in frame `near_at`.
    near: f32,
    near_at: u64,
    /// The detail it is being loaded again at, sharper as the camera nears or coarser as it
    /// leaves; the loaded textures draw until the new ones replace them.
    again: Option<u8>,
    /// The bytes a sharper copy on its way is expected to add, held against the budget
    /// until it arrives.
    growth: usize,
}

/// Top mips left out of a dictionary's textures used `d` metres away: none within
/// `full`, then one more each time the distance doubles, at most [`MAX_MIP_SKIP`]. A texture
/// a screen's width away at 1080p needs about a pixel a texel at 48 m only to 512 wide.
#[inline]
fn mip_skip(d: f32, full: f32) -> u8 {
    if full <= 0. || d <= full {
        0
    } else if d <= full * 2. {
        1
    } else if d <= full * 4. {
        2
    } else {
        MAX_MIP_SKIP
    }
}

const MAX_MIP_SKIP: u8 = 3;

/// A load that came back short, to be asked for again.
#[derive(Debug, Clone, Copy)]
struct Retry {
    tries: u8,
    at: std::time::Instant,
}

impl Retry {
    /// A file that stays broken is left alone after this many tries.
    const MOST: u8 = 8;

    /// Waits a second after the first failure, then twice as long after each.
    fn after(was: Option<Self>, now: std::time::Instant) -> Self {
        let tries = was.map_or(0, |r| r.tries.saturating_add(1)).min(Self::MOST);
        Self { tries, at: now + std::time::Duration::from_secs(1 << tries) }
    }

    fn due(self, now: std::time::Instant) -> bool {
        self.tries < Self::MOST && now >= self.at
    }
}

/// Notes how a load came out: one that came back short is due again later.
fn note_load(map: &mut HashMap<u32, Retry>, key: u32, short: bool) {
    if short {
        let r = Retry::after(map.get(&key).copied(), std::time::Instant::now());
        map.insert(key, r);
    } else if !map.is_empty() {
        map.remove(&key);
    }
}
/// See [`WorldRenderer::mip_distance`].
pub const DEFAULT_MIP_DISTANCE: f32 = 48.;
/// The smallest a texture's top mip becomes when mips are left out.
const MIN_TOP_MIP: u32 = 64;

/// How far the camera may turn (radians) and move (metres) between preparing a frame's items
/// and recording the frame for the items to still cover the view, at least: the band widens
/// to what the camera has lately done between the two, see [`Guard`].
const GUARD_TURN: f32 = 0.04;
const GUARD_MOVE: f32 = 1.5;
/// How far behind the camera the guard band's view starts, at least. A move sideways stays
/// inside it up to this times the tangent of half the vertical angle of view (about 2 m at the
/// default angle); narrower views allow less, see [`within_guard`].
const GUARD_BACK: f32 = 4.;
const GUARD_TURN_MAX: f32 = 0.35;
const GUARD_BACK_MAX: f32 = 120.;

/// The guard band the next frame's items are prepared with. A fast flight or a flick of the
/// mouse moved the camera past a fixed band, and every such frame gathered its items a second
/// time on the render thread, the slow frames of a flight; the band grows at once to half again
/// the camera's last move and turn, and shrinks back slowly once it calms.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Guard {
    turn: f32,
    back: f32,
}

/// What a LOD walk found, and the camera, aspect and guard band it was made for.
struct Walked {
    cam: Camera,
    aspect: f32,
    guard: Guard,
    at: std::time::Instant,
    items: Vec<DrawItem>,
}

/// How long a walk's items stand while the camera stays inside its guard band. The walk was a
/// third of the CPU's part of a frame and ran for every one; what a frame at two hundred a
/// second finds is what the one before it found.
const WALK_FOR: std::time::Duration = std::time::Duration::from_millis(12);

/// The order items are drawn in: by archetype, then nearest first, so an archetype's items fall
/// into runs of the same mesh and texture detail, which both change only with distance, and
/// each run is one instanced draw a part. Sorted by archetype alone, near and far copies of a
/// street lamp interleaved and every change of detail started a new draw.
#[inline]
fn draw_order(i: &DrawItem) -> u64 {
    ((i.archetype as u64) << 32) | i.near_distance().max(0.).to_bits() as u64
}

/// How far up the LOD tree a stand-in is looked for: past every level there is.
const MAX_LOD_CLIMB: usize = 6;

/// The models and dictionaries of LOD parents, looked up, kept and asked for.
struct Parents<'a> {
    streamer: &'a Streamer,
    models: &'a mut HashMap<u32, ModelSlot>,
    txds: &'a mut HashMap<u32, TxdState>,
    want_models: &'a mut Vec<(f32, u32)>,
    want_txds: &'a mut Vec<(f32, u32)>,
    frame: u64,
    lod_scale: f32,
}

impl Parents<'_> {
    /// Whether an entity's model can be drawn with its textures now. Marks both used, and asks
    /// for what is missing, at the detail the entity will be drawn at once its children go.
    fn ready(&mut self, r: EntityRef, near: f32) -> bool {
        let Some(e) = self.streamer.entity(r) else { return false };
        let far = near.max(e.child_lod_dist * self.lod_scale);
        match self.models.get_mut(&e.archetype) {
            None => {
                self.want_models.push((near * 0.5, e.archetype));
                false
            }
            Some(ModelSlot::Requested | ModelSlot::Missing) => false,
            Some(ModelSlot::Ready(g, used)) => {
                *used = self.frame;
                let mut ready = true;
                for &t in &g.sd {
                    match self.txds.get_mut(&t) {
                        Some(TxdState::Loaded(u)) => touch(u, self.frame, far),
                        Some(TxdState::Requested(_)) => ready = false,
                        None => {
                            ready = false;
                            self.want_txds.push((far, t));
                        }
                    }
                }
                ready
            }
        }
    }

    /// The nearest of `from` and its LOD parents that can be drawn now, and the one under it on
    /// the way there (`from` itself when it can).
    fn stand_in(
        &mut self,
        found: &mut HashMap<EntityRef, Option<(EntityRef, EntityRef)>>,
        from: EntityRef,
        near: f32,
    ) -> Option<(EntityRef, EntityRef)> {
        if let Some(f) = found.get(&from) {
            return *f;
        }
        let mut at = Some(from);
        let mut hit = None;
        let mut under = from;
        for _ in 0..MAX_LOD_CLIMB {
            let Some(r) = at else { break };
            if self.ready(r, near) && self.streamer.draw_item(r, Vec3::ZERO).is_some() {
                hit = Some((r, under));
                break;
            }
            under = r;
            at = self.streamer.lod_parent(r);
        }
        found.insert(from, hit);
        hit
    }

    /// The LOD children of `r` that can be drawn now, and whether those are all of them. Asks
    /// for nothing.
    fn children(&self, r: EntityRef) -> (Vec<EntityRef>, bool) {
        if self.streamer.entity(r).is_none_or(|e| e.num_children == 0) {
            return (Vec::new(), false);
        }
        let mut all = true;
        let mut v = self.streamer.lod_children(r);
        v.retain(|&c| {
            let Some(e) = self.streamer.entity(c) else { return false };
            let ok = match self.models.get(&e.archetype) {
                Some(ModelSlot::Ready(g, _)) => {
                    g.sd.iter().all(|t| matches!(self.txds.get(t), Some(TxdState::Loaded(_))))
                }
                Some(ModelSlot::Missing) => return false,
                _ => false,
            };
            all &= ok || e.hidden;
            ok
        });
        let all = all && !v.is_empty();
        (v, all)
    }
}

impl Default for Guard {
    fn default() -> Self {
        Self { turn: GUARD_TURN, back: GUARD_BACK }
    }
}

impl Guard {
    /// The farthest the camera may move within the band.
    fn max_move(&self, fov_y: f32) -> f32 {
        (0.7 * self.back * (0.5 * fov_y).tan()).max(GUARD_MOVE.min(self.back))
    }

    /// Fit to the camera's move from `prepared` to `now`.
    fn adapt(&mut self, prepared: &Camera, now: &Camera) {
        let mv = (now.position - prepared.position).length();
        let turn = now.forward().dot(prepared.forward()).clamp(-1., 1.).acos();
        let t = (0.5 * prepared.fov_y).tan().max(0.05);
        let want_back = (1.5 * mv / (0.7 * t)).clamp(GUARD_BACK, GUARD_BACK_MAX);
        let want_turn = (1.5 * turn).clamp(GUARD_TURN, GUARD_TURN_MAX);
        self.back =
            if want_back > self.back { want_back } else { (self.back * 0.97).max(want_back) };
        self.turn =
            if want_turn > self.turn { want_turn } else { (self.turn * 0.97).max(want_turn) };
    }
}

/// The view culled when items are prepared ahead of the frame: the perspective view widened by
/// the band's turn on every side and started its distance behind the camera. Parallel
/// projections are culled exactly, and their items are only reused for the same camera.
fn guard_frustum(cam: &Camera, aspect: f32, g: Guard) -> athanor_world::Frustum {
    if cam.projection != athanor_world::camera::Projection::Perspective {
        return cam.frustum(aspect);
    }
    let mut c = *cam;
    // Widening the vertical angle by 2t widens the horizontal one by at least as much for any
    // aspect of 1 or more.
    c.fov_y = (cam.fov_y + 2. * g.turn * aspect.recip().max(1.)).min(3.0);
    c.position = cam.position - cam.forward() * g.back;
    c.frustum(aspect)
}

/// Whether items prepared for `prepared` cover the view of `now`, read later: the same lens,
/// turned and moved within the guard band.
fn within_guard(prepared: &Camera, now: &Camera, g: Guard) -> bool {
    if prepared == now {
        return true;
    }
    prepared.projection == athanor_world::camera::Projection::Perspective
        && now.projection == prepared.projection
        && now.fov_y == prepared.fov_y
        && now.near == prepared.near
        && now.far == prepared.far
        && (now.position - prepared.position).length() <= g.max_move(prepared.fov_y)
        && now.forward().dot(prepared.forward()) >= g.turn.cos()
}

/// The order models and texture dictionaries load in, lowest first: the distance to the
/// item's bounds, raised for items away from the centre of the view, so what the camera looks
/// at fills in before the edges, and what is near before what is far. Straight ahead counts
/// its distance, square to the view one and a half times, behind twice.
#[inline]
fn load_priority(it: &DrawItem, eye: athanor_world::Vec3, fwd: athanor_world::Vec3) -> f32 {
    let near = it.near_distance();
    if near <= 0. {
        return 0.;
    }
    let t = &it.transform.0;
    let to = athanor_world::Vec3::new(t[0][3], t[1][3], t[2][3]) - eye;
    let len = to.length();
    let cos = if len > 1e-3 { to.dot(fwd) / len } else { 1. };
    near * (1.5 - 0.5 * cos)
}

/// What texture lookups read, apart from the models.
struct TexLookup<'a> {
    textures: &'a HashMap<u64, GpuTexture>,
    txds: &'a mut HashMap<u32, TxdState>,
    globals: &'a HashMap<u32, u32>,
    /// Dictionaries to load, with the load priority of what asked (lower first).
    want: &'a mut Vec<(f32, u32)>,
    frame: u64,
    hd: bool,
}

impl TexLookup<'_> {
    fn find(&mut self, txd: u32, hash: u32, prio: f32) -> Option<u32> {
        if txd == 0 {
            return None;
        }
        match self.txds.get_mut(&txd) {
            None => {
                self.want.push((prio, txd));
                return None;
            }
            Some(TxdState::Requested(_)) => return None,
            Some(TxdState::Loaded(u)) => touch(u, self.frame, prio),
        }
        self.textures.get(&tex_key(txd, hash)).map(|t| t.srv)
    }

    /// Marks a drawn model's dictionaries used, those its textures were not found in too:
    /// lookups stop at the first that has a texture.
    fn touch_all(&mut self, txds: &[u32], d: f32) {
        for t in txds {
            if let Some(TxdState::Loaded(u)) = self.txds.get_mut(t) {
                touch(u, self.frame, d);
            }
        }
    }

    /// A texture's view, searched as CodeWalker searches: HD dictionaries when near, the
    /// drawable's own, the archetype's dictionary and its parents, then the resident ones.
    fn resolve(&mut self, g: &GpuModel, archetype: u32, d: TexRef, distance: f32) -> Option<u32> {
        if self.hd && distance <= g.hd_dist {
            for &t in &g.hd {
                if let Some(s) = self.find(t, d.hash, distance) {
                    return Some(s);
                }
            }
        }
        let _ = archetype;
        if d.embedded
            && let Some(s) = g.embedded(d.hash)
        {
            return Some(s);
        }
        for &t in &g.sd {
            if let Some(s) = self.find(t, d.hash, distance) {
                return Some(s);
            }
        }
        let owner = *self.globals.get(&d.hash)?;
        self.find(owner, d.hash, distance)
    }
}

/// Texture lookups that only read, for resolving draws across threads: dictionaries are
/// marked used per model beforehand, and missing ones are collected.
#[derive(Clone, Copy)]
struct TexRead<'a> {
    textures: &'a HashMap<u64, GpuTexture>,
    txds: &'a HashMap<u32, TxdState>,
    globals: &'a HashMap<u32, u32>,
    hd: bool,
}

impl TexRead<'_> {
    #[inline]
    fn find(&self, txd: u32, hash: u32, prio: f32, want: &mut Vec<(f32, u32)>) -> Option<u32> {
        if txd == 0 {
            return None;
        }
        match self.txds.get(&txd) {
            None => {
                want.push((prio, txd));
                None
            }
            Some(TxdState::Requested(_)) => None,
            Some(TxdState::Loaded(_)) => self.textures.get(&tex_key(txd, hash)).map(|t| t.srv),
        }
    }

    /// As [`TexLookup::resolve`].
    fn resolve(
        &self,
        g: &GpuModel,
        d: TexRef,
        distance: f32,
        want: &mut Vec<(f32, u32)>,
    ) -> Option<u32> {
        if self.hd && distance <= g.hd_dist {
            for &t in &g.hd {
                if let Some(s) = self.find(t, d.hash, distance, want) {
                    return Some(s);
                }
            }
        }
        if d.embedded
            && let Some(s) = g.embedded(d.hash)
        {
            return Some(s);
        }
        for &t in &g.sd {
            if let Some(s) = self.find(t, d.hash, distance, want) {
                return Some(s);
            }
        }
        let owner = *self.globals.get(&d.hash)?;
        self.find(owner, d.hash, distance, want)
    }
}

#[inline]
fn touch(u: &mut TxdUse, frame: u64, d: f32) {
    u.used = frame;
    let d = d.max(0.);
    if u.near_at != frame {
        u.near_at = frame;
        u.near = d;
    } else if d < u.near {
        u.near = d;
    }
}

pub struct WorldRenderer {
    /// Path tracing, DLSS and frame generation; first, so it is dropped before what it uses.
    rays: Rays,
    pass: WorldPass,
    post: Post,
    /// Samples per pixel of the scene, and the output's colour and depth formats.
    samples: u32,
    wanted_samples: u32,
    formats: (DXGI_FORMAT, DXGI_FORMAT),
    heap: Descriptors,
    staging: Staging,
    /// The staging memory of the frame before, which may still be running on the GPU; the two
    /// swap each frame.
    staging_prev: Staging,
    /// Resources released while a frame that may use them could still be running, by the
    /// parity of the frame they were released in; they go two frames later.
    graveyard: [Vec<GpuRes>; 2],
    /// Texture views released with them: a view is written again only once no frame in
    /// flight may read it.
    slot_grave: [Vec<u32>; 2],
    streamer: Streamer,
    models: HashMap<u32, ModelSlot>,
    /// The project's loose files: each one's stamp, and its name and the archetypes it defines
    /// (for a `.ytyp`): what loaded models and textures go again for when the file changes.
    project_files: HashMap<std::path::PathBuf, (u64, Vec<u32>)>,
    grass: HashMap<(u32, u32), GrassSlot>,
    /// Grass buffers being made, by batch, with the version asked for.
    grass_asked: HashMap<(u32, u32), u32>,
    textures: HashMap<u64, GpuTexture>,
    txds: HashMap<u32, TxdState>,
    /// Texture name to the resident dictionary holding it.
    globals: HashMap<u32, u32>,
    /// Use HD texture dictionaries near the camera.
    pub hd_textures: bool,
    /// The distance within which dictionaries load with every mip; past it their textures
    /// load smaller, half as wide each time the distance doubles. 0 loads every mip always.
    pub mip_distance: f32,
    pending: VecDeque<Pending>,
    /// Prepared loads coming back from the GPU preparation threads.
    prep_tx: std::sync::mpsc::Sender<Pending>,
    prep_rx: std::sync::mpsc::Receiver<Pending>,
    preparing: usize,
    /// The bytes of `pending`, kept as it changes.
    backlog_bytes: u64,
    /// The bytes sharper dictionaries on their way are expected to add.
    remip_growth: usize,
    /// Loads in view were held back for memory since the last eviction scan.
    starved: bool,
    slog: StreamLog,
    slog_at: std::time::Instant,
    /// Models and dictionaries loaded at least once, to count those asked for again.
    loaded_models: athanor_game::HashSet<u32>,
    loaded_txds: athanor_game::HashSet<u32>,
    /// Models and dictionaries of which something could not be read or made. Kept as if whole,
    /// what they lack drew white for the rest of the session.
    lost_models: HashMap<u32, Retry>,
    lost_txds: HashMap<u32, Retry>,
    /// Archetypes the log already names as drawn without one of their textures.
    untextured: athanor_game::HashSet<u32>,
    audit_at: std::time::Instant,
    /// The adapter's use and Windows' budget for the process at the last fit.
    vram: (u64, u64),
    vram_warned: std::time::Instant,
    device: SharedDevice,
    /// Upload buffers of this frame's copies, kept until the frame has run.
    uploads: Vec<GpuRes>,
    copies: CopyQueue,
    /// Counts frames that brought new models or textures.
    arrivals: u64,
    model_budget: usize,
    texture_budget: usize,
    /// The most the model and texture budgets grow to.
    budget_caps: (usize, usize),
    /// Per-stage CPU times of the last frame and the worst frame of the last second.
    pub timings: FrameTimings,
    white: Option<(ID3D12Resource, u32)>,
    items: Vec<DrawItem>,
    /// Bundles the shadow and main passes are recorded into across threads, one set per frame
    /// in flight.
    bundles: [Vec<Bundle>; 2],
    /// Last frame's draw lists, reused.
    main_spare: Vec<MainDraw>,
    shadow_spare: Vec<Vec<ShadowDraw>>,
    /// Each cascade as last drawn.
    cascades: [Cascade; VIEWS],
    /// The last frame shadows were on.
    shadow_frame: u64,
    shelter_frame: u64,
    timer: Option<GpuTimer<MARKS>>,
    depth_first: DepthFirst,
    /// By descriptor, whether its texture has no texel the alpha test would drop.
    solid_srv: Vec<bool>,
    /// What the system memory cache was sized to at most, see [`Self::fit_system_memory`].
    ram_cap: usize,
    /// The last LOD walk's items, for the frames until the next: see [`Self::prepare`].
    walked: Option<Walked>,
    walks: u64,
    /// The frame's [`light_grid`].
    light_grid: Vec<[u32; 4]>,
    /// The frame's [`lamps::lamp_grids`].
    lamp_grids: Vec<u32>,
    perf: PerfSums,
    /// The last frame's item buffer, reused for the next.
    spare: Vec<DrawItem>,
    /// Items gathered by [`Self::prepare`] for a camera and aspect, and how long that took.
    prepared: Option<(Camera, f32, Vec<DrawItem>, f32, Guard)>,
    /// The guard band the next items are prepared with.
    guard: Guard,
    /// When texture coordinate clips started playing.
    anim_start: std::time::Instant,
    frame: u64,
    /// When the last frame was recorded, and the seconds a frame takes, smoothed: what turns
    /// the cache times below into frame counts at any frame rate.
    last_record: Option<std::time::Instant>,
    frame_secs: f32,
    model_bytes: usize,
    texture_bytes: usize,
    pub stats: WorldStats,
    pub selected: Option<EntityRef>,
    /// What the last interior change did.
    mlo_note: Option<Result<String, String>>,
    /// The selection's details, for the entity they were read for.
    details: std::sync::Mutex<
        Option<(EntityRef, std::sync::Arc<athanor_world::details::SelectionDetails>)>,
    >,
    /// Surfaces of the map's collision inside the selection's box, for the entity and the
    /// placement they were counted for.
    map_collision: std::sync::Mutex<Option<(MapCollisionKey, MapCollisionFiles)>>,
    /// The game's collision boxes, read here once when the collision view has not read them.
    collision_index:
        std::sync::OnceLock<std::sync::Arc<Vec<athanor_formats::cachedat::BoundsItem>>>,
    /// The selection's interior view, made again when the selection or an interior changes.
    interior_view: std::sync::Mutex<
        Option<((EntityRef, usize), Option<std::sync::Arc<athanor_world::edit::InteriorView>>)>,
    >,
    pub project: Project,
    pub env: Environment,
    timecycle: Option<athanor_world::SharedTimecycle>,
    /// The timecycle modifiers lighting the last frame, by name hash and strength: the
    /// camera's room, the map files' modifier boxes around it, and the editor's preview.
    active_modifiers: Vec<(u32, f32)>,
    /// The modifiers last logged, so the log says when the set changes.
    logged_modifiers: Vec<u32>,
    /// The project's timecycle modifier files, added over the game's once it has loaded.
    project_timecycles: Vec<std::path::PathBuf>,
    timecycle_rx: Option<std::sync::mpsc::Receiver<(Option<Timecycle>, Vec<CloudHat>)>>,
    cloud_hats: Vec<CloudHat>,
    pub lighting: Lighting,
    /// The selection widget.
    pub gizmo: Gizmo,
    /// A moved selection lands on the ground below it.
    pub snap_ground: bool,
    /// The height of the ground the drag under way last put the selection on.
    snap_z: Option<f32>,
    /// Placed models' collision, for landing on it.
    solids: athanor_world::snap::SolidTrees,
    /// What the editor draws over the world.
    pub helpers: Helpers,
    /// The view's height in pixels, which sizes the widget.
    pub view_height: f32,
    lines: Vec<LineVertex>,
    /// The lightning bolt's ribbons.
    sky_lines: Vec<LineVertex>,
    overlay: Vec<LineVertex>,
    /// The water quads as one static mesh, made once water.xml has loaded.
    water_mesh: Option<CollisionMesh>,
    /// The water edit count `water_mesh` was made at, and whether with the island's water.
    water_built: (u32, bool),
    sprites: Vec<LineVertex>,
    /// The vehicles on the roads, while they are shown.
    traffic: Option<Traffic>,
    tris: Vec<LineVertex>,
    /// CodeWalker's selection mode index; 0 picks entities.
    pub selection_mode: u8,
    /// Where the last click picked, and from where: a click there again picks the next thing
    /// under it.
    last_pick: Option<(f32, f32, [f32; 3])>,
    /// What is selected besides the selection the widget is on: entities and items added
    /// with [`pick_add`](Self::pick_add). They follow its moves and turns.
    pub extra: Vec<EntityRef>,
    pub extra_items: Vec<ItemRef>,
    /// The selection the others were added around; they are dropped when it changes
    /// otherwise.
    extra_anchor: (Option<EntityRef>, Option<ItemRef>),
    /// The others as a widget drag started, and where the widget was then.
    group: Option<GroupDrag>,
    /// This click passes over collision inside models, for the map's behind it.
    past_embedded: bool,
    /// A collision polygon split off its neighbours for the move under way: its file and the
    /// file's recorded state before the split.
    detached: Option<(u32, u32)>,
    pub selected_item: Option<ItemRef>,
    /// What a click would pick under the mouse now, drawn highlighted.
    pub hovered: Option<EntityRef>,
    pub hovered_item: Option<ItemRef>,
    /// The mouse and camera the hover was found for, so a still view tests nothing.
    hover_key: Option<[u32; 9]>,
    hover_frame: u64,
    /// The selected item as a widget drag started on it: the drag moves this, so turns and
    /// scales are measured from where they began rather than piling up frame by frame.
    item_drag: Option<athanor_world::items::MapItem>,
    /// Collision material names, read from the game when first shown.
    material_names: Option<std::sync::Arc<[String]>>,
    /// Rays against the static collision, for brushes and placing on the ground.
    ground: athanor_world::collision::Ground,
    scatter: athanor_world::grass::Scatter,
    /// The grass brush's radius while it is out, and the ground under the mouse.
    grass_brush: Option<f32>,
    brush_at: Option<Vec3>,
    /// The current mode's items near the camera, drawn as boxes and picked from.
    near_items: Vec<(ItemRef, MapItem)>,
    shadow: Option<ShadowMap>,
    weather: Weather,
    /// Collision meshes by file name hash.
    collision: HashMap<u32, CollisionMesh>,
    /// Nav mesh cells' triangles by area id.
    navmeshes: HashMap<u32, CollisionMesh>,
    popzones: Option<CollisionMesh>,
    heightmaps: Option<CollisionMesh>,
    watermaps: Option<CollisionMesh>,
}

/// Line or triangle vertices moved by `d`.
/// Whether the widget in `mode` works on an item of `kind`: moving and turning on every
/// item that has a widget, scaling on collision bounds and polygons.
/// The rest of a selection of several while the widget drags its first.
struct GroupDrag {
    t0: gizmo::Transform,
    entities: Vec<(EntityRef, EntityFields, bool)>,
    items: Vec<(ItemRef, athanor_world::items::MapItem)>,
    /// Collision files with parts among them, each with its recorded state before the drag.
    files: Vec<(u32, u32)>,
    moved: bool,
}

/// How high above the ground an entity's position belongs, as it is turned and scaled.
fn entity_foot(e: &athanor_world::assets::EntityInst) -> f32 {
    let (a, b) = (e.local_min, e.local_max);
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for i in 0..8 {
        let pick = |bit: u32, a: f32, b: f32| if i & bit == 0 { a } else { b };
        let corner = Vec3::new(pick(1, a.x, b.x), pick(2, a.y, b.y), pick(4, a.z, b.z));
        let z = e.transform.transform_dir(corner).z;
        (lo, hi) = (lo.min(z), hi.max(z));
    }
    gizmo::ground_offset(lo, hi)
}

/// How high above the ground an item's position belongs: boxes stand on their bottom, points
/// lie on it.
fn item_foot(it: &MapItem) -> f32 {
    use athanor_world::items::ItemData as D;
    let boxy = matches!(
        it.data,
        D::Grass { .. } | D::TimeCycleModifier(_) | D::Occlusion(_) | D::Collision(_)
    );
    match it.gizmo_transform() {
        Some(t) if boxy => t.position.z - it.transform.transform_point(it.min).z,
        _ => 0.,
    }
}

fn item_gizmo_mode(mode: GizmoMode, kind: ItemKind) -> bool {
    match mode {
        GizmoMode::Move | GizmoMode::Rotate => true,
        GizmoMode::Scale => matches!(kind, ItemKind::CollisionBound | ItemKind::CollisionPoly),
        GizmoMode::None => false,
    }
}

/// How far a collision bound or polygon reaches from its widget along the widget's axes,
/// backwards and forwards: what lets a scale handle move one side and leave the other.
fn scale_extent(it: &athanor_world::items::MapItem, t: &gizmo::Transform) -> Option<(Vec3, Vec3)> {
    use athanor_world::items::ItemData as D;
    match it.data {
        D::CollisionBound { min, max, .. } => {
            let h = |k: usize| (max[k] - min[k]) * 0.5 * t.scale.to_array()[k];
            let h = Vec3::new(h(0), h(1), h(2));
            Some((h, h))
        }
        D::CollisionPoly { verts, count, radius, .. } => {
            let c = t.position.to_array();
            let (mut lo, mut hi) = ([radius; 3], [radius; 3]);
            for v in &verts[..(count as usize).clamp(1, 4)] {
                for k in 0..3 {
                    lo[k] = lo[k].max(c[k] - v[k] + radius);
                    hi[k] = hi[k].max(v[k] - c[k] + radius);
                }
            }
            Some((Vec3::from_array(lo), Vec3::from_array(hi)))
        }
        _ => None,
    }
}

fn shifted(v: &[LineVertex], d: Vec3) -> Vec<LineVertex> {
    let d = d.to_array();
    v.iter()
        .map(|l| LineVertex {
            position: [l.position[0] + d[0], l.position[1] + d[1], l.position[2] + d[2]],
            colour: l.colour,
        })
        .collect()
}

/// A collision file's triangles on the GPU; `None` when it has none.
struct CollisionMesh {
    gpu: Option<(D3D12_VERTEX_BUFFER_VIEW, ID3D12Resource)>,
    count: u32,
    used: u64,
    /// A moved collision file's triangles as read, kept so further moves only upload again.
    base: Option<Vec<LineVertex>>,
}

/// The directional light's shadow map: a depth texture, its depth view and its shader view.
struct ShadowMap {
    tex: ID3D12Resource,
    _dsv_heap: ID3D12DescriptorHeap,
    dsv: D3D12_CPU_DESCRIPTOR_HANDLE,
    srv: u32,
    /// Left readable by the last frame's shaders.
    readable: bool,
}

impl ShadowMap {
    fn new(device: &ID3D12Device, heap: &mut Descriptors, size: u32) -> Result<Self> {
        let tex = crate::device::shadow_map(device, size)?;
        let (own, start, _) =
            crate::device::descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1)?;
        let dsv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start };
        let dsv_desc = D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT,
            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        // SAFETY: a view of a live texture into a heap this map owns.
        unsafe { device.CreateDepthStencilView(&tex, Some(&dsv_desc), dsv) };
        let srv = heap.alloc().context("no slot for a shadow map")?;
        texture_view(device, heap, srv, &tex, DXGI_FORMAT_R32_FLOAT, 1);
        Ok(Self { tex, _dsv_heap: own, dsv, srv, readable: false })
    }

    /// Makes the map writable, or readable again.
    ///
    /// # Safety
    /// `list` is open, on the render thread.
    unsafe fn turn(&mut self, list: &ID3D12GraphicsCommandList, readable: bool) {
        if self.readable == readable {
            return;
        }
        let (read, write) =
            (D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_DEPTH_WRITE);
        let (from, to) = if readable { (write, read) } else { (read, write) };
        let b = transition(&self.tex, from, to);
        // SAFETY: per the caller; the map is in the state it was left in.
        unsafe { list.ResourceBarrier(std::slice::from_ref(&b)) };
        release_barrier(b);
        self.readable = readable;
    }
}

/// Where the frame is drawn: the caller's colour and depth, their views and their size.
#[derive(Debug, Clone, Copy)]
pub struct Targets<'a> {
    /// In the render target and depth write states.
    pub color: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    /// Room for the frames generated between the last one and this, in [`crate::warp::READABLE`].
    pub made: &'a [ID3D12Resource],
    pub rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub dsv: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub width: u32,
    pub height: u32,
}

/// How strongly collision shows where the map covers it, in the see-through view.
const COLLISION_HIDDEN_OPACITY: f32 = 0.3;

/// Editor drawing switches.
#[derive(Debug, Clone, PartialEq)]
pub struct Helpers {
    pub selection_box: bool,
    /// Draw the selection box through the world.
    pub box_through: bool,
    pub widget: bool,
    /// Item boxes are drawn within this many metres.
    pub bounds_range: f32,
    /// Draw the water quads.
    pub water: bool,
    /// Draw the traffic and pedestrian paths around the camera.
    pub paths: bool,
    pub trains: bool,
    /// Draw the static collision within `collision_range` metres, on the layers chosen.
    pub collision: bool,
    pub collision_range: f32,
    pub collision_layers: [bool; 4],
    /// How collision shows against the map: through it, behind it, or alone.
    pub collision_view: athanor_settings::CollisionView,
    /// A moved collision polygon takes vertices of its own first.
    pub collision_detach: bool,
    /// Draw the nav meshes within the collision range, in 150 m cells.
    pub nav_meshes: bool,
    /// Draw audio placements' outer volumes too.
    pub audio_outer: bool,
    /// Draw the population zones' boxes, flat at sea level as CodeWalker does.
    pub pop_zones: bool,
    pub heightmaps: bool,
    pub watermaps: bool,
    /// Draw the bones of drawables with skeletons, through the world, as CodeWalker does.
    pub skeletons: bool,
    /// Highlight what a click would pick under the mouse.
    pub hover: bool,
}

impl Default for Helpers {
    fn default() -> Self {
        Self {
            selection_box: true,
            box_through: false,
            widget: true,
            bounds_range: 500.,
            water: false,
            paths: false,
            trains: false,
            collision: false,
            collision_range: 300.,
            collision_layers: [true; 4],
            collision_view: athanor_settings::CollisionView::SeeThrough,
            collision_detach: true,
            nav_meshes: false,
            audio_outer: false,
            pop_zones: false,
            heightmaps: false,
            watermaps: false,
            skeletons: false,
            hover: true,
        }
    }
}

/// Time, weather and lighting switches.
#[derive(Debug, Clone, PartialEq)]
pub struct Environment {
    /// Hours, 0 to 24.
    pub hour: f32,
    pub weather: String,
    pub region: String,
    pub hdr: bool,
    pub natural_ambient: bool,
    pub artificial_ambient: bool,
    pub skydome: bool,
    /// What the shaders output: 0 lit, 1 texture only, 2 normals, 3 tangents, 4 vertex colour,
    /// 5 vertex alpha, 6 texture coordinates.
    pub render_mode: u32,
    pub wireframe: bool,
    /// Draw distant lights at night.
    pub lod_lights: bool,
    pub shadows: bool,
    /// The cloud hat fragment drawn over the sky, by name; empty for none.
    pub clouds: String,
    /// Height fog and aerial perspective.
    pub fog: bool,
    /// Rain, snow and lightning.
    pub weather_effects: WeatherEffects,
    /// The sea and lakes.
    pub water: bool,
    /// Grass batches.
    pub grass: bool,
    /// Vehicles at car generators.
    pub car_generators: bool,
    /// Vehicles driving the roads, and how many, as a share of the usual.
    pub traffic: bool,
    pub traffic_density: f32,
    /// The drawables' own lights.
    pub hd_lights: bool,
    /// Scales grass, car generator and light distances, as CodeWalker's detail distance.
    pub detail_distance: f32,
    /// Anisotropic texture filtering; trilinear when off.
    pub anisotropic: bool,
    /// Draw a LOD parent while any of its children's models load.
    pub wait_for_children: bool,
    /// Switch each drawable to its lower detail models with distance (off: high detail at
    /// every distance, as CodeWalker).
    pub drawable_lods: bool,
    /// Leave out what the map files' occluders hide, as the game does.
    pub occlusion: bool,
    /// The scene's size as a share of the output's, scaled to it by the post pass.
    pub render_scale: f32,
    /// Play texture coordinate clips.
    pub texture_animation: bool,
    pub game_light_hue: bool,
    /// Light the frame with the map files' timecycle modifier boxes around the camera, as the
    /// game does.
    pub timecycle_zones: bool,
    /// A modifier (by name hash) applied over the whole frame at a strength, to preview it.
    pub timecycle_preview: Option<(u32, f32)>,
    pub renderer: Renderer,
    pub tracing: Tracing,
    pub dlss: Dlss,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            hour: 12.,
            weather: "EXTRASUNNY".into(),
            region: "GLOBAL".into(),
            hdr: true,
            natural_ambient: true,
            artificial_ambient: true,
            skydome: true,
            render_mode: 0,
            wireframe: false,
            lod_lights: true,
            grass: true,
            car_generators: false,
            traffic: false,
            traffic_density: 1.,
            hd_lights: true,
            detail_distance: 1.,
            anisotropic: true,
            wait_for_children: true,
            drawable_lods: false,
            occlusion: true,
            render_scale: 1.,
            texture_animation: true,
            game_light_hue: false,
            timecycle_zones: false,
            timecycle_preview: None,
            renderer: Renderer::Rasterized,
            tracing: Tracing::default(),
            dlss: Dlss::default(),
            shadows: true,
            clouds: "contrails".into(),
            fog: true,
            weather_effects: WeatherEffects::default(),
            water: true,
        }
    }
}

/// The shadow cascades: the radius around a point ahead of the camera each covers, nearest
/// first, as CodeWalker splits its shadow map by distance. Each takes a quarter of the atlas.
const CASCADES: [f32; 4] = [24., 80., 260., 900.];
/// The map seen from above, for what stands in the rain's way: drawn as a cascade is, after
/// them, into a picture of its own.
const SHELTER: usize = CASCADES.len();
const VIEWS: usize = CASCADES.len() + 1;
/// How far around its middle each view reaches.
const REACH: [f32; VIEWS] = [CASCADES[0], CASCADES[1], CASCADES[2], CASCADES[3], SHELTER_RADIUS];
/// The shadow atlas's size in texels; each cascade is half that across.
const SHADOW_SIZE: u32 = 4096;
const CASCADE_SIZE: u32 = SHADOW_SIZE / 2;

/// The frames a cascade is kept for while what it holds changes: the near ones, whose texels
/// are fine and casters few, are drawn the most often.
const CASCADE_FRAMES: [u64; VIEWS] = [2, 3, 5, 8, 8];
/// The near cascades are drawn this often with nothing changed too, for trees in the wind.
const SWAYING: usize = 2;

/// The cascades vehicles on the roads are drawn into, every frame one moves in them.
const DRIVEN: usize = 2;
/// Cells of path nodes around the camera the traffic's lights run along at night.
const NIGHT_PATHS: i32 = 4;

/// A shadow cascade as it was last drawn, to tell whether the map still holds.
#[derive(Debug, Clone, Copy)]
struct Cascade {
    frame: u64,
    /// The middle of the area it covers and the direction to the light.
    centre: Vec3,
    to_light: Vec3,
    /// What it was drawn from; see [`scene_mark`].
    scene: u64,
    vp: athanor_world::Mat4,
}

impl Default for Cascade {
    fn default() -> Self {
        Self {
            frame: 0,
            centre: Vec3::ZERO,
            to_light: Vec3::ZERO,
            scene: 0,
            vp: athanor_world::Mat4::IDENTITY,
        }
    }
}

/// Whether a cascade needs drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Redraw {
    /// It still holds.
    No,
    /// It is out of date by less than shows; this many frames past its turn.
    Due(u64),
    Now,
}

impl Cascade {
    fn redraw(&self, k: usize, frame: u64, centre: Vec3, to_light: Vec3, scene: u64) -> Redraw {
        let turned = self.to_light.cross(to_light).length();
        // Kept past an eighth of its reach off centre, it would leave the view's edge bare; past
        // half a degree, the shadows would visibly lie wrong.
        if self.frame == 0
            || (centre - self.centre).length() > REACH[k] * 0.125
            || turned > 0.0087
            || self.to_light.dot(to_light) < 0.
        {
            return Redraw::Now;
        }
        let same = scene == self.scene && turned < 1e-5 && centre == self.centre;
        let age = frame - self.frame;
        if (same && k >= SWAYING) || age < CASCADE_FRAMES[k] {
            Redraw::No
        } else {
            Redraw::Due(age - CASCADE_FRAMES[k])
        }
    }
}

/// A mark of what casts shadows, the same for the same items in any order.
/// Traffic moves every frame, and has its own say in what is drawn again.
fn scene_mark(items: &[DrawItem], arrivals: u64) -> u64 {
    use rayon::prelude::*;
    let of = |it: &DrawItem| {
        if traffic::owns(it.entity) {
            return 0;
        }
        let mut h = it.archetype as u64 | (it.casts_shadow as u64) << 32;
        for v in it.transform.0[..3].as_flattened().as_chunks::<2>().0 {
            let w = v[0].to_bits() as u64 | (v[1].to_bits() as u64) << 32;
            h = (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(27);
        }
        h ^ h >> 29
    };
    items
        .par_chunks(2048)
        .map(|c| c.iter().fold(0u64, |a, i| a.wrapping_add(of(i))))
        .reduce(|| 0, u64::wrapping_add)
        .wrapping_add(arrivals.wrapping_mul(0xD6E8_FEB8_6659_FD93))
}

/// The middle of the area a cascade of `radius` covers.
fn cascade_centre(cam: &Camera, radius: f32) -> Vec3 {
    cam.position + cam.forward() * (radius * 0.5)
}

/// A cascade's view and projection: looking down the light onto a square of `radius` around a
/// point ahead of the camera, snapped to whole texels so shadows do not crawl as it moves.
fn light_view_projection(
    cam: &Camera,
    to_light: athanor_world::Vec3,
    radius: f32,
    size: u32,
) -> athanor_world::Mat4 {
    use athanor_world::{Mat4, Vec3};
    let l = to_light.normalize();
    let up = if l.z.abs() > 0.99 { Vec3::new(0., 1., 0.) } else { Vec3::Z };
    let view0 = Mat4::look_to(Vec3::ZERO, l * -1., up);
    let c = view0.transform_point(cascade_centre(cam, radius));
    let texel = 2. * radius / size as f32;
    let (x, y) = ((c.x / texel).round() * texel, (c.y / texel).round() * texel);
    // Casters up to 1500 m towards the light are kept in range.
    let view = Mat4::translation(-x, -y, -(c.z + 1500.)).mul(&view0);
    Mat4::orthographic(2. * radius, 2. * radius, 1., 3000.).mul(&view)
}

/// The per-frame constants for a camera and a moment's lighting.
fn frame_constants(cam: &Camera, aspect: f32, l: &Lighting, env: &Environment) -> FrameConstants {
    let v4 = |v: athanor_world::Vec3, w: f32| [v.x, v.y, v.z, w];
    let f = cam.forward();
    let r = cam.right();
    let u = r.cross(f);
    let h = (cam.fov_y * 0.5).tan();
    let zero = [0.; 4];
    let (nat_up, nat_down) =
        if env.natural_ambient { (l.natural_up, l.natural_down) } else { (zero, zero) };
    let (art_up, art_down) =
        if env.artificial_ambient { (l.artificial_up, l.artificial_down) } else { (zero, zero) };
    let (int_up, int_down) =
        if env.artificial_ambient { (l.interior_up, l.interior_down) } else { (zero, zero) };
    // Exposure is applied after the scene, from its mean luminance on the GPU; 1 keeps the
    // scene linear, 0 clamps it (HDR off).
    let exposure = if env.hdr { 1. } else { 0. };
    let sky_hdr = if env.hdr { l.sky_hdr } else { l.sky_hdr.min(1.8) };
    let sun_hdr = if env.hdr { l.sun_hdr } else { l.sun_hdr.min(4.8) };
    let horizon = l.sky_azimuth_transition;
    FrameConstants {
        vp: cam.view_projection(aspect).0,
        cam: v4(cam.position, exposure),
        light_dir: v4(l.light_dir, env.hdr as u32 as f32),
        light_col: l.light_col,
        light_amb: l.ambient,
        natural_up: nat_up,
        natural_down: nat_down,
        artificial_up: art_up,
        artificial_down: art_down,
        fog: if env.fog {
            [
                l.fog_start.clamp(150., 600.),
                // A clear day's haze, thickened by the weather's fog.
                0.00008 + l.fog_density.clamp(0., 1.) * 0.0016,
                0.7,
                1. / 450.,
            ]
        } else {
            [0., 0., 0., 1.]
        },
        fog_col: {
            // The horizon's colour, dimmed: haze near the ground is in shade more than the sky.
            let k = sky_hdr * 0.7;
            [horizon[0] * k, horizon[1] * k, horizon[2] * k, 0.]
        },
        ray_right: v4(r * (h * aspect), 0.),
        ray_up: v4(u * h, 0.),
        ray_fwd: v4(f, 0.),
        opts: [env.render_mode as f32, 0., 0., 0.],
        zenith: l.sky_zenith,
        zenith_transition: l.sky_zenith_transition,
        zenith_constants: l.sky_zenith_blend,
        azimuth_east: l.sky_east,
        azimuth_west: l.sky_west,
        azimuth_transition: [horizon[0], horizon[1], horizon[2], l.sky_azimuth_position],
        sky: [sky_hdr, l.stars * 5., l.sun_disc_size, l.moon_disc_size],
        sun_dir: v4(l.sun, 0.),
        sun_col: [l.sun_col[0] * sun_hdr, l.sun_col[1] * sun_hdr, l.sun_col[2] * sun_hdr, sun_hdr],
        sun_constants: [
            l.sun_mie[0] * l.sun_mie[1],
            l.sun_mie[1],
            0.00003 * l.sun_influence,
            l.sun_mie[2],
        ],
        sun_disc_col: [l.sun_disc_col[0], l.sun_disc_col[1], l.sun_disc_col[2], 0.],
        moon_dir: v4(l.moon, l.moon_inten),
        moon_col: [l.moon_col[0], l.moon_col[1], l.moon_col[2], 0.],
        light_vp: [[[0.; 4]; 4]; 4],
        shadow: [0.; 4],
        wind: [0.; 4],
        cloud_light: l.cloud_light,
        interior_up: int_up,
        interior_down: int_down,
        ..Default::default()
    }
}

/// A view and projection (rows) with the picture moved by `shift` pixels of `size`.
fn shifted_view(vp: &[[f32; 4]; 4], shift: [f32; 2], size: (u32, u32)) -> [[f32; 4]; 4] {
    let (x, y) = (2. * shift[0] / size.0 as f32, -2. * shift[1] / size.1 as f32);
    let mut m = *vp;
    for k in 0..4 {
        m[0][k] += x * vp[3][k];
        m[1][k] += y * vp[3][k];
    }
    m
}

/// The bytes of plain values.
///
/// # Safety
/// `T` has no padding.
unsafe fn plain<T>(v: &[T]) -> &[u8] {
    // SAFETY: per the caller.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), std::mem::size_of_val(v)) }
}

/// A mark of all a still picture is made of but the camera: it changes when the average of the
/// frames so far no longer holds.
fn still_mark(fc: &FrameConstants, t: &Tracing, marks: Marks, scene: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut fc = *fc;
    // The clock, for the water and the wind.
    fc.opts[1] = 0.;
    fc.wind = [0.; 4];
    fc.storm_flash[3] = 0.;
    let mut h = std::hash::DefaultHasher::new();
    // SAFETY: the constants are plain floats.
    unsafe { plain(std::slice::from_ref(&fc)) }.hash(&mut h);
    format!("{t:?}{marks:?}").hash(&mut h);
    scene.hash(&mut h);
    h.finish()
}

/// CodeWalker's wind: small oscillations of strength (x, y) and phase (z, w) over a 200 second
/// cycle.
fn wind_vector(t: f32) -> [f32; 4] {
    use std::f32::consts::PI;
    let t = t % 200.;
    let dir = t * 0.01 * PI;
    let d1 = (t * 0.1 * PI).sin() * 0.3;
    let d2 = t * 0.333 * PI;
    let d3 = t * 0.5 * PI;
    let d4 = (t * 0.223 * PI).sin() * 0.4;
    let d5 = (t * 0.4 * PI).sin() * 5.5;
    let s1 = t * 0.1 * PI;
    let s2 = t * 0.825 * PI;
    let s3 = t * 0.333 * PI;
    let s4 = t * 0.666 * PI;
    let base = 0.1 * (s1 * 0.5).sin();
    let base2 = 0.02 * (s2 * 0.1).sin();
    [
        s1.sin() * base + s3.cos() * base2,
        s2.cos() * base + (s4 - s3).sin() * base2,
        dir.sin() * d1 + d2.cos() * d4,
        dir.cos() * d5 + d3.sin() * d4,
    ]
}

/// A project's loose file on disk; none for the game's own files.
fn loose_path(
    fs: &athanor_game::GameFs,
    f: Option<athanor_game::FileRef>,
) -> Option<std::path::PathBuf> {
    let f = f.filter(|f| f.is_loose())?;
    let p = fs.path(f);
    (!p.is_empty()).then(|| p.into())
}

/// A selected item other than an entity, as the editor panel shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemSelection {
    pub item: ItemRef,
    pub kind: &'static str,
    pub ymap_name: String,
    /// The map file on disk, when it is a project's loose file.
    pub ymap_path: Option<std::path::PathBuf>,
    /// Field names and values.
    pub properties: Vec<(String, String)>,
    /// A car generator's fields, typed, for editing.
    pub car_gen: Option<athanor_world::items::CarGenInfo>,
    /// The item's data, typed, when it is a kind the editor saves: car generators, time cycle
    /// modifiers, box occluders, occlusion triangles, LOD lights, path nodes, and nav mesh
    /// polygons, points and portals. Edit it and pass it to `edit_item`.
    pub editable: Option<athanor_world::items::ItemData>,
    /// A LOD light's full fields, from its lodlights and distlodlights pair.
    pub lod_light: Option<athanor_formats::map_write::LodLightFields>,
    /// A grass batch's own fields (its instances left out; `ItemData::Grass` counts them).
    pub grass: Option<athanor_formats::map_write::GrassBatchFields>,
    /// A path node's links, in order: the index is what the link calls take.
    pub path_links: Vec<athanor_formats::nodes::PathLink>,
    /// For collision parts, the material names from materials.dat, by index.
    pub materials: Option<std::sync::Arc<[String]>>,
}

/// How the selected entity hangs in the LOD tree.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LodLinks {
    /// The coarser model that takes over from it far away, and its name.
    pub parent: Option<(EntityRef, String)>,
    /// How many models stand for this one object, itself included.
    pub levels: usize,
    /// For a LOD: the children it counts, and those its loaded map files have left.
    pub children: Option<(u32, usize)>,
}

/// The selected entity, as the editor panel shows it.
#[derive(Debug, Clone)]
pub struct Selection {
    pub entity: EntityRef,
    pub fields: EntityFields,
    pub archetype_name: String,
    pub ymap_name: String,
    /// The map file on disk, when it is a project's loose file: the FiveM resource it sits in
    /// and the file edits are saved back to.
    pub ymap_path: Option<std::path::PathBuf>,
    pub lod_level: &'static str,
    /// Its place among the object's levels of detail.
    pub lod: LodLinks,
    pub is_mlo: bool,
    pub project_edits: usize,
    pub unsaved: bool,
    /// The archetype, drawable and extension tabs, read when the selection changes.
    pub details: std::sync::Arc<athanor_world::details::SelectionDetails>,
    /// The interior the selection is in or is: its rooms, portals and entity sets.
    pub interior: Option<std::sync::Arc<athanor_world::edit::InteriorView>>,
    /// Whether players and vehicles hit it, and why.
    pub collision: athanor_world::collision::CollisionVerdict,
}

/// What the map's collision inside an entity's box depends on: the entity, its model and its
/// placement (not its flags), and the collision files' boxes.
type MapCollisionKey = (EntityRef, [u32; 9], usize);
/// The collision files with surfaces inside an entity's box, each with how many.
type MapCollisionFiles = Option<athanor_world::collision::MapCollision>;

/// How much of the blurred bright pass adds back, and the scene level it starts from.
const BLOOM_STRENGTH: f32 = 0.35;
const BLOOM_THRESHOLD: f32 = 1.2;

impl Drop for WorldRenderer {
    /// A frame given up after its copies were started leaves them running, and no frame that
    /// waited for them: what they fill goes only after them.
    fn drop(&mut self) {
        self.copies.finish(&self.device.0);
    }
}

impl WorldRenderer {
    pub fn new(
        device: &ID3D12Device,
        color: DXGI_FORMAT,
        depth: DXGI_FORMAT,
        assets: Assets,
    ) -> Result<Self> {
        // The timecycle and cloud hats are a dozen XML files; read them off the render thread.
        let (prep_tx, prep_rx) = std::sync::mpsc::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        let fs = assets.fs.clone();
        athanor_world::stream::set_worker_start(crate::device::background_thread);
        rayon::spawn(move || {
            let _ = tx.send((Timecycle::load(&fs), athanor_world::clouds::load(&fs)));
        });
        Ok(Self {
            pass: WorldPass::new(device, color, HDR_FORMAT, depth, DESCRIPTORS, 1, true, 0.)
                .context("the world pass")?,
            post: Post::new(device, color).context("the post pass")?,
            samples: 1,
            wanted_samples: 1,
            rays: Rays::default(),
            formats: (color, depth),
            heap: Descriptors::new(device, DESCRIPTORS)?,
            staging: Staging::new(device, STAGING_BYTES)?,
            staging_prev: Staging::new(device, STAGING_BYTES)?,
            graveyard: [Vec::new(), Vec::new()],
            slot_grave: [Vec::new(), Vec::new()],
            streamer: Streamer::new(assets),
            models: HashMap::default(),
            project_files: Default::default(),
            grass: HashMap::default(),
            grass_asked: HashMap::default(),
            textures: HashMap::default(),
            txds: HashMap::default(),
            globals: HashMap::default(),
            hd_textures: true,
            mip_distance: std::env::var("ATHANOR_MIP_DIST")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_MIP_DISTANCE),
            pending: VecDeque::new(),
            prep_tx,
            prep_rx,
            preparing: 0,
            backlog_bytes: 0,
            remip_growth: 0,
            starved: false,
            slog: StreamLog::default(),
            slog_at: std::time::Instant::now(),
            loaded_models: Default::default(),
            loaded_txds: Default::default(),
            lost_models: HashMap::default(),
            lost_txds: HashMap::default(),
            untextured: Default::default(),
            audit_at: std::time::Instant::now(),
            vram: (0, 0),
            vram_warned: std::time::Instant::now() - std::time::Duration::from_secs(60),
            device: SharedDevice(device.clone()),
            uploads: Vec::new(),
            copies: CopyQueue::new(device).context("the copy queue")?,
            arrivals: 0,
            model_budget: MODEL_BUDGET,
            texture_budget: TEXTURE_BUDGET,
            budget_caps: (MODEL_BUDGET, TEXTURE_BUDGET),
            timings: FrameTimings::default(),
            white: None,
            items: Vec::new(),
            bundles: [Vec::new(), Vec::new()],
            main_spare: Vec::new(),
            shadow_spare: Vec::new(),
            cascades: [Cascade::default(); VIEWS],
            shadow_frame: 0,
            shelter_frame: 0,
            depth_first: DepthFirst::default(),
            solid_srv: vec![false; DESCRIPTORS as usize],
            timer: GpuTimer::new(device)
                .inspect_err(|e| log::warn!("GPU timestamps unavailable: {e:#}"))
                .ok(),
            perf: PerfSums::default(),
            spare: Vec::new(),
            prepared: None,
            ram_cap: 0,
            walked: None,
            walks: 0,
            light_grid: Vec::new(),
            lamp_grids: Vec::new(),
            guard: Guard::default(),
            anim_start: std::time::Instant::now(),
            last_record: None,
            frame_secs: 1. / 60.,
            frame: 0,
            model_bytes: 0,
            texture_bytes: 0,
            stats: WorldStats::default(),
            selected: None,
            mlo_note: None,
            details: std::sync::Mutex::new(None),
            map_collision: std::sync::Mutex::new(None),
            collision_index: std::sync::OnceLock::new(),
            interior_view: std::sync::Mutex::new(None),
            project: Project::default(),
            env: Environment::default(),
            timecycle: None,
            active_modifiers: Vec::new(),
            logged_modifiers: Vec::new(),
            project_timecycles: Vec::new(),
            timecycle_rx: Some(rx),
            cloud_hats: Vec::new(),
            lighting: Lighting::fallback(),
            gizmo: Gizmo::new(),
            snap_ground: false,
            snap_z: None,
            solids: Default::default(),
            helpers: Helpers::default(),
            view_height: 720.,
            lines: Vec::new(),
            sky_lines: Vec::new(),
            overlay: Vec::new(),
            water_mesh: None,
            water_built: (0, false),
            sprites: Vec::new(),
            traffic: None,
            tris: Vec::new(),
            selection_mode: 0,
            last_pick: None,
            extra: Vec::new(),
            extra_items: Vec::new(),
            extra_anchor: (None, None),
            group: None,
            past_embedded: false,
            detached: None,
            selected_item: None,
            hovered: None,
            hovered_item: None,
            hover_key: None,
            hover_frame: 0,
            item_drag: None,
            material_names: None,
            ground: Default::default(),
            scatter: athanor_world::grass::Scatter::new(0x9E37_79B9_7F4A_7C15),
            grass_brush: None,
            brush_at: None,
            near_items: Vec::new(),
            shadow: None,
            weather: Weather::default(),
            collision: HashMap::default(),
            navmeshes: HashMap::default(),
            popzones: None,
            heightmaps: None,
            watermaps: None,
        })
    }

    /// The selected entity's placement and whether it is an interior instance.
    fn selected_transform(&self) -> Option<(EntityRef, gizmo::Transform, bool)> {
        let r = self.selected?;
        let e = self.streamer.entity(r)?;
        Some((r, gizmo::entity_transform(&e.fields, e.is_mlo), e.is_mlo))
    }

    /// Follows the mouse over the widget: highlights the handle under it, or moves the selection
    /// during a drag. `mouse` is in normalized view coordinates (-1..1, y up).
    pub fn update_gizmo(&mut self, cam: &Camera, aspect: f32, mouse: Option<(f32, f32)>) {
        self.brush_at = match (self.grass_brush, mouse) {
            (Some(_), Some((x, y))) => self.ground_under(cam, aspect, x, y).map(|h| h.0),
            _ => None,
        };
        let Some((x, y)) = mouse else {
            self.gizmo.hovered = 0;
            self.clear_hover();
            return;
        };
        let ray = cam.ray(aspect, x, y);
        self.update_gizmo_at(cam, ray);
        self.update_hover(cam, aspect, x, y);
    }

    fn clear_hover(&mut self) {
        self.hovered = None;
        self.hovered_item = None;
        self.hover_key = None;
    }

    /// Finds what a click would pick under the mouse, unless the mouse is on the widget or
    /// dragging it. Only when the mouse, the camera or the mode changed; collision, which tests
    /// triangles, at most every third frame.
    fn update_hover(&mut self, cam: &Camera, aspect: f32, x: f32, y: f32) {
        if !self.helpers.hover || self.gizmo.hovered != 0 || self.gizmo.dragging() {
            self.clear_hover();
            return;
        }
        let p = cam.position;
        let f = cam.forward();
        let key = [
            x.to_bits(),
            y.to_bits(),
            p.x.to_bits(),
            p.y.to_bits(),
            p.z.to_bits(),
            f.x.to_bits(),
            f.y.to_bits(),
            f.z.to_bits(),
            u32::from(self.selection_mode),
        ];
        if self.hover_key == Some(key) {
            return;
        }
        let collision = ItemKind::from_mode(self.selection_mode) == Some(ItemKind::Collision);
        if collision && self.frame < self.hover_frame + 3 {
            return;
        }
        self.hover_key = Some(key);
        self.hover_frame = self.frame;
        let (origin, dir) = cam.ray(aspect, x, y);
        let (e, i, pending) = self.hit(origin, dir, false);
        if pending {
            // Asked again once the models under the mouse have been read.
            self.hover_key = None;
        }
        self.hovered = e.filter(|&e| Some(e) != self.selected);
        self.hovered_item = i.filter(|&i| Some(i) != self.selected_item);
    }

    /// The selection and hover tints for this frame's draws.
    fn marks(&self) -> Marks {
        Marks { selected: self.selected, hovered: self.hovered }
    }

    fn update_gizmo_at(&mut self, cam: &Camera, ray: (Vec3, Vec3)) {
        self.sync_extras();
        if self.selected.is_none()
            && let Some((r, it)) = self.selected_map_item()
        {
            let Some(t) = it.gizmo_transform() else {
                self.gizmo.end();
                self.gizmo.hovered = 0;
                return;
            };
            self.gizmo.extent = scale_extent(&it, &t);
            if self.gizmo.dragging() {
                let start = self.item_drag.unwrap_or(it);
                if let Some(mut nt) = self.gizmo.drag(cam, ray) {
                    self.land(&mut nt, item_foot(&it));
                    if let Some(d) = start.transformed(&nt)
                        && d != it.data
                    {
                        self.edit_item(r, d);
                    }
                    self.apply_group(&nt);
                }
            } else if self.helpers.widget && item_gizmo_mode(self.gizmo.mode, r.kind) {
                self.gizmo.hover(cam, self.view_height, ray, &t);
            } else {
                self.gizmo.hovered = 0;
            }
            return;
        }
        self.gizmo.extent = None;
        let Some((r, t, is_mlo)) = self.selected_transform() else {
            self.gizmo.end();
            self.gizmo.hovered = 0;
            return;
        };
        if self.gizmo.dragging() {
            if let Some(mut nt) = self.gizmo.drag(cam, ray)
                && let Some(e) = self.streamer.entity(r)
            {
                let (mut f, now) = (e.fields, e.fields);
                let foot = entity_foot(e);
                self.land(&mut nt, foot);
                gizmo::apply_transform(&mut f, &nt, is_mlo);
                if f != now {
                    self.set_entity(r, f);
                }
                self.apply_group(&nt);
            }
        } else if self.helpers.widget {
            self.gizmo.hover(cam, self.view_height, ray, &t);
        }
    }

    /// Puts a moved selection on the ground under it, when ground snapping is on: the map's
    /// collision, an interior's, or a prop's, but nothing that moves along. `foot` is how high
    /// above the ground its position belongs. Without ground there it stays where the mouse
    /// has it.
    fn land(&mut self, t: &mut gizmo::Transform, foot: f32) {
        if !self.snap_ground || self.gizmo.mode != GizmoMode::Move {
            return;
        }
        // Along the ground the last height counts, so the selection climbs a slope it was
        // started at the foot of; a handle that goes up and down says itself which floor.
        let z = match self.snap_z {
            Some(z) if !self.gizmo.drags_height() => z,
            _ => t.position.z - foot,
        };
        let (at, down) = (t.position, Vec3::new(0., 0., -1.));
        let mut skip = self.extra.clone();
        skip.extend(self.selected);
        let solids = self.streamer.solids_at(&mut self.solids, at, &skip);
        let mut moving: Vec<u32> = skip
            .iter()
            .filter_map(|&r| self.streamer.entity(r))
            .filter(|e| e.is_mlo)
            .map(|e| e.archetype)
            .collect();
        for &r in self.extra_items.iter().chain(&self.selected_item) {
            if r.kind.is_collision_part() {
                moving.push(r.ymap);
            } else if let Some(athanor_world::items::ItemData::Collision(b)) =
                self.streamer.item(r).map(|i| i.data)
            {
                moving.push(b.name);
            }
        }
        let a = self.streamer.assets.clone();
        let index = self.streamer.bounds_now();
        // The files over this spot, but for those that move.
        let files: Vec<u32> = index
            .iter()
            .filter(|b| {
                (b.min[0]..=b.max[0]).contains(&at.x)
                    && (b.min[1]..=b.max[1]).contains(&at.y)
                    && !moving.contains(&b.name)
            })
            .map(|b| b.name)
            .collect();
        let shifts = self.streamer.collision_shifts();
        let shift = |n: u32| shifts.get(&n).copied().unwrap_or(Vec3::ZERO);
        let ground = &mut self.ground;
        let hit = gizmo::find_ground(z, |from, max| {
            let o = Vec3::new(at.x, at.y, from);
            let map = ground.ray_file(&a.fs, &index, &shift, o, down, max, Some(&files));
            solids
                .iter()
                .filter_map(|s| s.below(o, max))
                .chain(map.map(|h| h.0))
                .min_by(f32::total_cmp)
                .map(|d| from - d)
        });
        if let Some(g) = hit {
            self.snap_z = Some(g);
            t.position.z = g + foot;
        }
    }

    /// Starts dragging the handle under the mouse; false when it is on none. Returns the fields
    /// before the drag on success, for undo.
    pub fn begin_gizmo(
        &mut self,
        cam: &Camera,
        aspect: f32,
        x: f32,
        y: f32,
    ) -> Option<EntityFields> {
        if !self.helpers.widget || self.gizmo.mode == GizmoMode::None {
            return None;
        }
        let (r, t, _) = self.selected_transform()?;
        let ray = cam.ray(aspect, x, y);
        self.gizmo.extent = None;
        if !self.gizmo.begin(cam, self.view_height, ray, &t) {
            return None;
        }
        self.begin_group(t);
        self.streamer.entity(r).map(|e| e.fields)
    }

    /// Drops the added selections when the selection they were added around has changed
    /// some other way.
    fn sync_extras(&mut self) {
        if (self.selected, self.selected_item) != self.extra_anchor {
            self.extra.clear();
            self.extra_items.clear();
            self.extra_anchor = (self.selected, self.selected_item);
        }
    }

    /// An added item as it is now; a collision part's file is read again when it was let go.
    fn extra_item(&mut self, r: ItemRef) -> Option<athanor_world::items::MapItem> {
        if r.kind.is_collision_part() {
            self.streamer.collision_ybn(r.ymap);
        }
        self.streamer.item(r)
    }

    /// Adds what is under the mouse to the selection, or takes it out when it is in it, as
    /// CodeWalker's Ctrl+Shift click. The widget goes to what was added; the rest follow its
    /// moves and turns.
    pub fn pick_add(&mut self, cam: &Camera, aspect: f32, nx: f32, ny: f32) {
        self.sync_extras();
        let (origin, dir) = cam.ray(aspect, nx, ny);
        self.past_embedded = false;
        let (e, i, _) = self.hit(origin, dir, true);
        if e.is_none() && i.is_none() {
            return;
        }
        let first = e == self.selected && i == self.selected_item;
        if first {
            // The widget's own: the last one added takes its place.
            self.selected = self.extra.pop();
            self.selected_item =
                if self.selected.is_none() { self.extra_items.pop() } else { None };
        } else if let Some(k) = e.and_then(|e| self.extra.iter().position(|&x| x == e)) {
            self.extra.remove(k);
        } else if let Some(k) = i.and_then(|i| self.extra_items.iter().position(|&x| x == i)) {
            self.extra_items.remove(k);
        } else {
            if let Some(p) = self.selected {
                self.extra.push(p);
            } else if let Some(p) = self.selected_item {
                self.extra_items.push(p);
            }
            self.selected = e;
            self.selected_item = if e.is_none() { i } else { None };
        }
        self.extra_anchor = (self.selected, self.selected_item);
        self.hovered = None;
        self.hovered_item = None;
        self.last_pick = None;
    }

    /// How many are selected besides the one the widget is on.
    pub fn extra_count(&self) -> usize {
        self.extra.len() + self.extra_items.len()
    }

    /// Takes the rest of the selection as a drag of the widget from `t0` starts. Scaling is
    /// for the widget's own alone.
    fn begin_group(&mut self, t0: gizmo::Transform) {
        self.group = None;
        self.snap_z = None;
        self.sync_extras();
        if self.extra_count() == 0 || self.gizmo.mode == GizmoMode::Scale {
            return;
        }
        let entities = self
            .extra
            .iter()
            .filter_map(|&r| self.streamer.entity(r).map(|e| (r, e.fields, e.is_mlo)))
            .collect();
        let mut files: Vec<(u32, u32)> = Vec::new();
        let mut items = Vec::new();
        for r in self.extra_items.clone() {
            if r.kind.is_collision_part() {
                // The file as it was, for one step back whatever the drag does to it.
                if !files.iter().any(|f| f.0 == r.ymap)
                    && let Some(s) = self.project.collision_state(&mut self.streamer, r.ymap)
                {
                    files.push((r.ymap, s));
                }
                if self.helpers.collision_detach && r.kind == ItemKind::CollisionPoly {
                    let op = athanor_world::edit::CollisionOp::Detach(r);
                    self.project.collision_op(&mut self.streamer, op);
                }
            }
            if let Some(it) = self.extra_item(r) {
                items.push((r, it));
            }
        }
        self.group = Some(GroupDrag { t0, entities, items, files, moved: false });
    }

    /// Moves and turns the rest of the selection as the widget went from where the drag
    /// started to `nt`: each keeps its place around the widget.
    fn apply_group(&mut self, nt: &gizmo::Transform) {
        let Some(mut g) = self.group.take() else { return };
        let turn = gizmo::qnormalize(gizmo::qmul(nt.rotation, gizmo::qconj(g.t0.rotation)));
        let (from, to) = (g.t0.position, nt.position);
        let carry = |t: gizmo::Transform| gizmo::Transform {
            position: to + gizmo::qrotate(turn, t.position - from),
            rotation: gizmo::qnormalize(gizmo::qmul(turn, t.rotation)),
            scale: t.scale,
        };
        for &(r, before, mlo) in &g.entities {
            let mut f = before;
            gizmo::apply_transform(&mut f, &carry(gizmo::entity_transform(&before, mlo)), mlo);
            if self.streamer.entity(r).is_some_and(|e| e.fields != f) {
                self.set_entity(r, f);
            }
        }
        for (r, it) in &g.items {
            if let Some(t) = it.gizmo_transform()
                && let Some(d) = it.transformed(&carry(t))
                && self.streamer.item(*r).is_none_or(|now| now.data != d)
            {
                self.edit_item(*r, d);
            }
        }
        g.moved = true;
        self.group = Some(g);
    }

    /// Closes a drag for the rest of the selection: an undo step for each that changed.
    pub fn end_group(&mut self) -> Vec<crate::viewport::GizmoEdit> {
        use crate::viewport::GizmoEdit;
        let Some(g) = self.group.take().filter(|g| g.moved) else { return Vec::new() };
        let mut out = Vec::new();
        for (r, before, _) in g.entities {
            if let Some(after) = self.streamer.entity(r).map(|e| e.fields).filter(|a| *a != before)
            {
                out.push(GizmoEdit::Entity { entity: r, before, after });
            }
        }
        for (r, it) in g.items {
            if r.kind.is_collision_part() && g.files.iter().any(|f| f.0 == r.ymap) {
                continue;
            }
            if let Some(after) = self.extra_item(r).map(|i| i.data).filter(|a| *a != it.data) {
                out.push(GizmoEdit::Item { item: r, before: it.data, after });
            }
        }
        for (name, before) in g.files {
            if let Some(after) = self.project.collision_state(&mut self.streamer, name) {
                out.push(GizmoEdit::Collision { name, before, after });
            }
        }
        out
    }

    pub fn end_gizmo(&mut self) {
        self.gizmo.end();
        self.snap_z = None;
        self.item_drag = None;
    }

    /// A selected or hovered part of a collision file, drawn over everything: a polygon's
    /// edges, a vertex's ball, a bound's box.
    fn collision_part_lines(&mut self, r: ItemRef, c: u32) {
        use athanor_world::items::ItemData as D;
        if !r.kind.is_collision_part() {
            return;
        }
        let Some(it) = self.streamer.item(r) else { return };
        let out = &mut self.overlay;
        let line = |out: &mut Vec<LineVertex>, a: [f32; 3], b: [f32; 3]| {
            out.push(LineVertex { position: a, colour: c });
            out.push(LineVertex { position: b, colour: c });
        };
        match it.data {
            D::CollisionPoly { verts, count, ty, radius, part, file, .. } => {
                let n = (count as usize).min(4);
                let scale = self
                    .streamer
                    .collision_model(file)
                    .or_else(|| self.streamer.collision_ybn(file))
                    .and_then(|y| {
                        y.part(part).map(|(_, w)| (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt())
                    })
                    .unwrap_or(1.);
                let out = &mut self.overlay;
                match ty {
                    0 => {
                        for k in 0..3 {
                            line(out, verts[k], verts[(k + 1) % 3]);
                        }
                    }
                    3 => gizmo::box_lines(&it.transform, it.min, it.max, c, out),
                    _ => {
                        for v in &verts[..n] {
                            gizmo::sphere_lines(*v, radius * scale, c, out);
                        }
                        if n == 2 {
                            line(out, verts[0], verts[1]);
                        }
                    }
                }
            }
            D::CollisionVertex { position, .. } => gizmo::sphere_lines(position, 0.1, c, out),
            D::CollisionBound { .. } => gizmo::box_lines(&it.transform, it.min, it.max, c, out),
            _ => {}
        }
    }

    /// Adds, copies or removes a part of a collision file, and selects what it names.
    pub fn collision_op(
        &mut self,
        op: athanor_world::edit::CollisionOp,
    ) -> Option<athanor_world::edit::CollisionDone> {
        let d = self.project.collision_op(&mut self.streamer, op)?;
        self.selected = None;
        self.selected_item = d.select;
        Some(d)
    }

    /// Before a collision polygon moves, with the option on: gives it vertices of its own
    /// where it shares them, so its neighbours do not stretch after it.
    pub fn detach_for_move(&mut self, r: ItemRef) {
        if !self.helpers.collision_detach || r.kind != ItemKind::CollisionPoly {
            return;
        }
        let op = athanor_world::edit::CollisionOp::Detach(r);
        if let Some(d) = self.project.collision_op(&mut self.streamer, op) {
            self.detached = Some((d.name, d.before));
        }
    }

    /// Closes a move that began with [`Self::detach_for_move`] splitting the polygon off: the
    /// undo step from the file before the split to the file now.
    pub fn end_detached_move(&mut self) -> Option<crate::viewport::GizmoEdit> {
        let (name, before) = self.detached.take()?;
        let after = self.project.collision_state(&mut self.streamer, name)?;
        Some(crate::viewport::GizmoEdit::Collision { name, before, after })
    }

    /// Puts a collision file back to a recorded state, for undo and redo.
    pub fn restore_collision(&mut self, name: u32, state: u32) {
        self.project.restore_collision(&mut self.streamer, name, state);
        if let Some(r) = self.selected_item
            && r.kind.is_collision_part()
            && r.ymap == name
            && self.streamer.item(r).is_none()
        {
            self.selected_item = None;
        }
    }

    /// Selects an item directly, as the panel's level buttons do.
    pub fn select_item(&mut self, r: Option<ItemRef>) {
        if let Some(r) = r.filter(|r| r.kind.is_collision_part()) {
            self.streamer.collision_ybn(r.ymap);
        }
        self.selected = None;
        self.selected_item = r;
    }

    /// Selects what holds the selected collision part: a polygon's or vertex's bound, a
    /// bound's file. False when there is nothing above.
    pub fn collision_up(&mut self) -> bool {
        let Some(r) = self.selected_item else { return false };
        let up = match r.kind {
            ItemKind::CollisionPoly | ItemKind::CollisionVertex => {
                Some(ItemRef { kind: ItemKind::CollisionBound, index: r.index & 0xFFFF_0000, ..r })
            }
            ItemKind::CollisionBound => self.collision_file_ref(r.ymap),
            _ => None,
        };
        if up.is_some() {
            self.selected_item = up;
        }
        up.is_some()
    }

    /// The whole collision file named `name`, as an item.
    fn collision_file_ref(&mut self, name: u32) -> Option<ItemRef> {
        let list = self.streamer.bounds_now();
        let i = list.iter().position(|b| b.name == name)?;
        Some(ItemRef { ymap: i as u32, kind: ItemKind::Collision, index: 0 })
    }

    /// The selection as a collision op target: a part as it is, a whole file by its name.
    fn collision_target(&mut self) -> Option<ItemRef> {
        let r = self.selected_item?;
        if r.kind.is_collision_part() {
            return Some(r);
        }
        if r.kind == ItemKind::Collision {
            let name = self.streamer.bounds.as_ref()?.get(r.ymap as usize)?.name;
            return Some(ItemRef { ymap: name, kind: ItemKind::Collision, index: 0 });
        }
        None
    }

    /// Adds a polygon (`poly`) or bound of a type to the selected collision file, on the
    /// ground under a point of the view, else ten metres ahead as CodeWalker places new parts.
    pub fn add_collision_part(
        &mut self,
        cam: &Camera,
        aspect: f32,
        poly: bool,
        ty: u8,
        at: Option<(f32, f32)>,
    ) -> Option<athanor_world::edit::CollisionDone> {
        let target = self.collision_target()?;
        let (x, y) = at.unwrap_or((0., 0.));
        let p = self
            .ground_under(cam, aspect, x, y)
            .map(|h| h.0)
            .filter(|p| (*p - cam.position).length() < 100.)
            .unwrap_or(cam.position + cam.forward() * 10.);
        let lift = if poly { 0.05 } else { 1. };
        let p = [p.x, p.y, p.z + lift];
        use athanor_world::edit::CollisionOp as Op;
        self.collision_op(if poly {
            Op::AddPoly(target, ty, p)
        } else {
            Op::AddBound(target, ty, p)
        })
    }

    /// Copies the selected collision polygon or bound a little to the camera's right.
    pub fn duplicate_collision_part(
        &mut self,
        cam: &Camera,
        r: ItemRef,
    ) -> Option<athanor_world::edit::CollisionDone> {
        let rt = cam.right();
        let flat = Vec3::new(rt.x, rt.y, 0.);
        let flat = if flat.length() > 1e-4 { flat.normalize() } else { Vec3::new(1., 0., 0.) };
        let by = flat * if r.kind == ItemKind::CollisionBound { 3. } else { 1. };
        self.collision_op(athanor_world::edit::CollisionOp::Duplicate(r, by.to_array()))
    }

    /// The selected item, when no entity is selected and the item is still loaded.
    fn selected_map_item(&self) -> Option<(ItemRef, athanor_world::items::MapItem)> {
        let r = self.selected_item?;
        Some((r, self.streamer.item(r)?))
    }

    /// Starts dragging the widget on the selected item; returns the item and its data before
    /// the drag, for undo. Scaling is for entities only.
    pub fn begin_item_gizmo(
        &mut self,
        cam: &Camera,
        aspect: f32,
        x: f32,
        y: f32,
    ) -> Option<(ItemRef, athanor_world::items::ItemData)> {
        if !self.helpers.widget || self.selected.is_some() {
            return None;
        }
        // An interior's whole collision file is moved as an edit of it, which knows its box
        // exactly: taken up before the drag, so the box does not jump under the widget.
        if let Some((_, it)) = self.selected_map_item()
            && let athanor_world::items::ItemData::Collision(b) = it.data
            && b.layer == athanor_world::collision::INTERIOR_LAYER
            && self.streamer.collision_model(b.name).is_none()
            && let Some(y) = self.streamer.collision_ybn(b.name)
        {
            self.streamer.set_collision_model(b.name, Some(y));
        }
        let (r, it) = self.selected_map_item()?;
        if !item_gizmo_mode(self.gizmo.mode, r.kind) {
            return None;
        }
        let t = it.gizmo_transform()?;
        let ray = cam.ray(aspect, x, y);
        self.gizmo.extent = scale_extent(&it, &t);
        let on = self.gizmo.begin(cam, self.view_height, ray, &t);
        if !on {
            return None;
        }
        // Split off its neighbours once the drag is on; its corners keep their places, under
        // new vertices.
        self.detach_for_move(r);
        self.begin_group(t);
        let it = self.streamer.item(r).unwrap_or(it);
        self.item_drag = Some(it);
        Some((r, it.data))
    }

    /// The selected item's data now, to close a widget drag's undo step.
    pub fn item_data(&self, r: ItemRef) -> Option<athanor_world::items::ItemData> {
        self.streamer.item(r).map(|it| it.data)
    }

    /// Each drawn skeleton's bones, as CodeWalker draws them over everything: a small cross on
    /// each bone along its axes (red, green, blue) and a line from its parent, green to blue.
    fn skeleton_lines(&mut self, items: &[DrawItem], cam: athanor_world::Vec3) {
        use athanor_world::Vec3;
        let range = self.helpers.bounds_range;
        let mut last = None;
        for it in items {
            if it.distance - it.radius > range || last == Some((it.entity, it.archetype)) {
                continue;
            }
            last = Some((it.entity, it.archetype));
            let Some(ModelSlot::Ready(g, _)) = self.models.get(&it.archetype) else { continue };
            if g.bones.is_empty() {
                continue;
            }
            let at = |r: &[[f32; 4]; 3]| {
                it.transform.transform_point(Vec3::new(r[0][3], r[1][3], r[2][3]))
            };
            let v = |p: Vec3, colour| LineVertex { position: p.to_array(), colour };
            let (red, green, blue) = (
                gizmo::rgba(255, 0, 0, 255),
                gizmo::rgba(0, 255, 0, 255),
                gizmo::rgba(0, 0, 255, 255),
            );
            for (r, parent) in &g.bones {
                let p = at(r);
                let size = (p - cam).length() * 0.011;
                for (k, c) in [red, green, blue].into_iter().enumerate() {
                    let axis = it.transform.transform_dir(Vec3::new(r[0][k], r[1][k], r[2][k]));
                    let axis = axis.normalize() * size;
                    self.overlay.push(v(p + axis, c));
                    self.overlay.push(v(p - axis, c));
                }
                if let Some(pr) = parent.and_then(|i| g.bones.get(i as usize)) {
                    self.overlay.push(v(at(&pr.0), green));
                    self.overlay.push(v(p, blue));
                }
            }
        }
    }

    /// The lines drawn this frame: selection box and widget.
    fn build_lines(&mut self, cam: &Camera) {
        self.lines.clear();
        self.overlay.clear();
        self.near_items.clear();
        if let (Some(r), Some(at)) = (self.grass_brush, self.brush_at) {
            gizmo::sphere_lines(at.to_array(), r, gizmo::rgba(80, 255, 80, 255), &mut self.overlay);
        }
        let mut occluder_fill: Vec<LineVertex> = Vec::new();
        if let Some(kind) = ItemKind::from_mode(self.selection_mode) {
            let mut near = std::mem::take(&mut self.near_items);
            let range = self.helpers.bounds_range;
            self.streamer.items_near(kind, cam.position, range, &mut near);
            // Occlusion meshes are picked in the box occluders' mode, as in CodeWalker.
            if kind == ItemKind::Occlusion {
                self.streamer.items_near(ItemKind::OccludeTriangle, cam.position, range, &mut near);
            }
            // Nav mesh points and portals are picked with the polygons.
            if kind == ItemKind::NavMesh {
                self.streamer.items_near(ItemKind::NavPoint, cam.position, range, &mut near);
                self.streamer.items_near(ItemKind::NavPortal, cam.position, range, &mut near);
            }
            // Chain nodes are picked with the scenario points, as in CodeWalker.
            if kind == ItemKind::Scenario {
                self.streamer.items_near(ItemKind::ScenarioNode, cam.position, range, &mut near);
            }
            let out = if self.helpers.box_through { &mut self.overlay } else { &mut self.lines };
            for (r, it) in &near {
                let selected = Some(*r) == self.selected_item;
                let hovered = Some(*r) == self.hovered_item;
                let c = if selected {
                    gizmo::rgba(255, 255, 0, 255)
                } else if hovered {
                    gizmo::rgba(60, 200, 255, 255)
                } else {
                    gizmo::rgba(255, 255, 255, 110)
                };
                if let athanor_world::items::ItemData::OccludeTriangle { corners, .. } = it.data {
                    if it.max == it.min {
                        continue;
                    }
                    let fill = if selected {
                        gizmo::rgba(255, 255, 0, 150)
                    } else if hovered {
                        gizmo::rgba(60, 200, 255, 150)
                    } else {
                        gizmo::rgba(255, 0, 0, 110)
                    };
                    for k in 0..3 {
                        out.push(LineVertex { position: corners[k], colour: c });
                        out.push(LineVertex { position: corners[(k + 1) % 3], colour: c });
                        occluder_fill.push(LineVertex { position: corners[k], colour: fill });
                    }
                    continue;
                }
                gizmo::box_lines(&it.transform, it.min, it.max, c, out);
                if let athanor_world::items::ItemData::Audio { placement: a, .. } = it.data {
                    use athanor_world::audio::Shape;
                    if a.shape == Shape::Sphere {
                        gizmo::sphere_lines(a.inner.position, a.inner.radius, c, out);
                    }
                    if self.helpers.audio_outer {
                        let oc = gizmo::rgba(0, 160, 255, 110);
                        let o = a.outer;
                        if a.shape == Shape::Sphere {
                            gizmo::sphere_lines(o.position, o.radius, oc, out);
                        } else {
                            let m = athanor_world::math::Mat4::from_trs(
                                athanor_world::math::Vec3::from_array(o.position),
                                o.rotation,
                                athanor_world::math::Vec3::new(1., 1., 1.),
                            );
                            gizmo::box_lines(
                                &m,
                                athanor_world::math::Vec3::from_array(o.min),
                                athanor_world::math::Vec3::from_array(o.max),
                                oc,
                                out,
                            );
                        }
                    }
                }
            }
            self.near_items = near;
        }
        if let Some(r) = self.hovered_item {
            self.collision_part_lines(r, gizmo::rgba(255, 255, 255, 200));
        }
        if let Some(r) = self.selected_item {
            self.collision_part_lines(r, gizmo::rgba(255, 255, 0, 255));
        }
        let mode = ItemKind::from_mode(self.selection_mode);
        self.tris.clear();
        self.tris.extend_from_slice(&occluder_fill);
        if let Some(w) = self.streamer.water.as_ref() {
            let water = self.helpers.water || mode == Some(ItemKind::WaterQuad);
            let calm = mode == Some(ItemKind::WaterCalming);
            let wave = mode == Some(ItemKind::WaterWave);
            let lists = [
                (water, &w.quads, gizmo::rgba(40, 100, 160, 120)),
                (calm, &w.calming, gizmo::rgba(40, 160, 100, 90)),
                (wave, &w.waves, gizmo::rgba(160, 120, 40, 90)),
            ];
            // The selected and hovered water parts, by index into their list.
            let marked = |kind: ItemKind, r: Option<ItemRef>| {
                r.filter(|r| r.kind == kind && mode == Some(kind)).map(|r| r.index as usize)
            };
            let lists = [
                (lists[0], ItemKind::WaterQuad),
                (lists[1], ItemKind::WaterCalming),
                (lists[2], ItemKind::WaterWave),
            ];
            for ((on, list, c), kind) in lists {
                if !on {
                    continue;
                }
                let (sel, hov) =
                    (marked(kind, self.selected_item), marked(kind, self.hovered_item));
                for (i, q) in list.iter().enumerate().filter(|(_, q)| !q.invisible) {
                    let c = if Some(i) == sel {
                        gizmo::rgba(255, 255, 0, 120)
                    } else if Some(i) == hov {
                        gizmo::rgba(60, 200, 255, 140)
                    } else {
                        c
                    };
                    let v = |x: f32, y: f32| LineVertex { position: [x, y, q.z], colour: c };
                    let (a, b) = (q.min, q.max);
                    let quad = [v(a[0], a[1]), v(b[0], a[1]), v(b[0], b[1]), v(a[0], b[1])];
                    self.tris
                        .extend_from_slice(&[quad[0], quad[1], quad[2], quad[0], quad[2], quad[3]]);
                }
            }
        }
        if self.helpers.paths || mode == Some(ItemKind::Path) {
            let veh = gizmo::rgba(0, 220, 0, 255);
            let ped = gizmo::rgba(255, 0, 255, 255);
            let up = 0.5;
            // The traffic loads more of them than are useful to see.
            let here = athanor_world::stream::path_area(cam.position.x, cam.position.y);
            let shown: Vec<u16> =
                here.into_iter().flat_map(|a| traffic::neighbours(a, 1)).collect();
            let shown = |a: &u16| !self.env.traffic || shown.contains(a);
            for d in
                self.streamer.paths.iter().filter(|(a, _)| shown(a)).filter_map(|x| x.1.as_ref())
            {
                for n in &d.nodes {
                    let a = n.position;
                    for l in d.links_of(n) {
                        let Some(t) = self
                            .streamer
                            .paths
                            .get(&l.area)
                            .and_then(|o| o.as_ref())
                            .and_then(|td| td.nodes.get(l.node as usize))
                        else {
                            continue;
                        };
                        let c = if n.is_ped() || t.is_ped() { ped } else { veh };
                        self.lines
                            .push(LineVertex { position: [a[0], a[1], a[2] + up], colour: c });
                        let b = t.position;
                        self.lines
                            .push(LineVertex { position: [b[0], b[1], b[2] + up], colour: c });
                    }
                }
            }
        }
        if (self.helpers.trains || mode == Some(ItemKind::TrainTrack))
            && let Some(t) = self.streamer.trains.as_ref()
        {
            let c = gizmo::rgba(255, 140, 0, 255);
            for track in t.iter() {
                for w in track.nodes.windows(2) {
                    let (a, b) = (w[0].0, w[1].0);
                    self.lines.push(LineVertex { position: [a[0], a[1], a[2] + 0.5], colour: c });
                    self.lines.push(LineVertex { position: [b[0], b[1], b[2] + 0.5], colour: c });
                }
            }
        }
        // Scenario chains, coloured by whether each end has incoming edges, as CodeWalker does.
        if mode == Some(ItemKind::Scenario)
            && let Some(regions) = self.streamer.scenarios.as_ref()
        {
            let near = |p: [f32; 3]| {
                let d = athanor_world::Vec3::from_array(p) - cam.position;
                d.length() <= self.helpers.bounds_range.max(200.)
            };
            for r in regions.iter() {
                let c = |n: &athanor_world::scenarios::ChainNode| {
                    if n.incoming {
                        gizmo::rgba(255, 0, 0, 255)
                    } else {
                        gizmo::rgba(0, 0, 255, 255)
                    }
                };
                for e in &r.edges {
                    let (Some(a), Some(b)) =
                        (r.nodes.get(e.from as usize), r.nodes.get(e.to as usize))
                    else {
                        continue;
                    };
                    self.lines.push(LineVertex { position: a.position, colour: c(a) });
                    self.lines.push(LineVertex { position: b.position, colour: c(b) });
                }
                // Clusters as their spheres, in view range.
                for cl in &r.clusters {
                    let [x, y, z, rad] = cl.sphere;
                    if near([x, y, z]) {
                        let cc = gizmo::rgba(200, 80, 255, 200);
                        gizmo::sphere_lines([x, y, z], rad, cc, &mut self.lines);
                    }
                }
            }
        }
        if self.selected.is_none()
            && self.helpers.widget
            && matches!(self.gizmo.mode, GizmoMode::Move | GizmoMode::Rotate)
            && let Some(t) = self.selected_map_item().and_then(|(_, it)| it.gizmo_transform())
        {
            self.gizmo.lines(cam, self.view_height, &t, &mut self.overlay);
        }
        if let Some(e) = self.hovered.and_then(|r| self.streamer.entity(r)) {
            gizmo::box_lines(
                &e.transform,
                e.local_min,
                e.local_max,
                gizmo::rgba(60, 200, 255, 220),
                &mut self.overlay,
            );
        }
        // The rest of a selection of several, in the selection's yellow.
        self.sync_extras();
        let also = gizmo::rgba(255, 220, 0, 255);
        for k in 0..self.extra.len() {
            if let Some(e) = self.streamer.entity(self.extra[k]) {
                gizmo::box_lines(&e.transform, e.local_min, e.local_max, also, &mut self.overlay);
            }
        }
        for k in 0..self.extra_items.len() {
            let r = self.extra_items[k];
            if r.kind.is_collision_part() {
                if self.extra_item(r).is_some() {
                    self.collision_part_lines(r, also);
                }
            } else if let Some(it) = self.streamer.item(r) {
                gizmo::box_lines(&it.transform, it.min, it.max, also, &mut self.overlay);
            }
        }
        let Some(r) = self.selected else { return };
        let Some(e) = self.streamer.entity(r) else { return };
        if self.helpers.selection_box {
            let out = if self.helpers.box_through { &mut self.overlay } else { &mut self.lines };
            gizmo::box_lines(
                &e.transform,
                e.local_min,
                e.local_max,
                gizmo::rgba(255, 255, 255, 255),
                out,
            );
        }
        if self.helpers.widget {
            let t = gizmo::entity_transform(&e.fields, e.is_mlo);
            self.gizmo.lines(cam, self.view_height, &t, &mut self.overlay);
        }
    }

    /// Draws one part of an item on its own, with every per-draw word set: the blended and
    /// cable passes, which change state between parts. Returns whether it drew.
    #[allow(clippy::too_many_arguments)]
    fn draw_part(
        models: &HashMap<u32, ModelSlot>,
        heap: &Descriptors,
        list: &ID3D12GraphicsCommandList,
        it: &DrawItem,
        pi: usize,
        lookup: &mut TexLookup<'_>,
        selected: Marks,
        white: u32,
        water: Option<[u32; 3]>,
        pixel: f32,
    ) -> bool {
        let Some(ModelSlot::Ready(g, _)) = models.get(&it.archetype) else { return false };
        let Some(mesh) = g.mesh_for(it.distance) else { return false };
        let p = &mesh.parts[pi];
        let detail = mesh.detail(view_error(it, pixel), it.transform.max_scale());
        let (first_index, index_count) = mesh.range(pi, detail);
        if index_count == 0 {
            return false;
        }
        let srv = p
            .diffuse
            .and_then(|d| lookup.resolve(g, it.archetype, d, it.near_distance()))
            .unwrap_or(white);
        let nrm = p.normal.and_then(|d| lookup.resolve(g, it.archetype, d, it.near_distance()));
        let spc = p.spec.and_then(|d| lookup.resolve(g, it.archetype, d, it.near_distance()));
        let mut dc = draw_constants(it, selected);
        dc[12] = p.emissive as u32 as f32;
        dc[13] = p.billboard as u32 as f32;
        dc[14] = p.wind as u32 as f32;
        dc[16..24].copy_from_slice(&material_words(p, nrm.is_some(), spc.is_some()));
        if p.cable {
            // The cable shader reads mat.z as whether the wire has a diffuse texture.
            dc[18] = (srv != white) as u32 as f32;
        }
        if let Some(tw) =
            tint_words(p, it, |t| lookup.resolve(g, it.archetype, t, it.near_distance()))
        {
            for (k, w) in tw.into_iter().enumerate() {
                dc[TINT_WORD as usize + k] = f32::from_bits(w);
            }
        }
        if let Some(ew) = extra_words(p, |t| lookup.resolve(g, it.archetype, t, it.near_distance()))
        {
            for (k, w) in ew.into_iter().enumerate() {
                dc[EXTRA_WORD as usize + k] = f32::from_bits(w);
            }
        }
        if let Some(uw) = uv_words(g, p) {
            for (k, w) in uw.into_iter().enumerate() {
                dc[TERRAIN_WORD as usize + k] = f32::from_bits(w);
            }
        }
        if let Some(maps) = water {
            let flow = p.flow.and_then(|d| lookup.resolve(g, it.archetype, d, it.near_distance()));
            water_words(p.water, p.ripple, flow, maps, &mut dc);
        }
        // SAFETY: the list is recording with the world root signature bound, and the buffers
        // and views outlive the frame.
        unsafe {
            list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, dc.as_ptr().cast(), 0);
            list.IASetVertexBuffers(0, Some(&[mesh.vbv]));
            list.IASetIndexBuffer(Some(&mesh.ibv));
            list.SetGraphicsRootDescriptorTable(2, heap.gpu(srv));
            list.SetGraphicsRootDescriptorTable(4, heap.gpu(nrm.unwrap_or(white)));
            list.SetGraphicsRootDescriptorTable(5, heap.gpu(spc.unwrap_or(white)));
            list.DrawIndexedInstanced(index_count, 1, first_index, p.base_vertex as i32, 0);
        }
        true
    }

    /// The drawn entities' own lights that reach within [`LIGHT_RANGE`] (times the detail
    /// distance) of the camera and are on at this hour, nearest first, at most [`MAX_LIGHTS`];
    /// and for the path tracer those its own settings reach.
    /// Lights fade out towards the range and towards the end of the list, so none pops as the
    /// camera moves, and each item gets the mask of the lights that reach its bounds, so a
    /// pixel only loops over those.
    fn gather_lights(
        &self,
        items: &mut [DrawItem],
        cam: athanor_world::Vec3,
        traced: bool,
    ) -> (Vec<GpuLight>, Vec<GpuLight>) {
        let hour = self.env.hour;
        let near = LIGHT_RANGE * self.env.detail_distance;
        let tracing = &self.env.tracing;
        let range = if traced { near.max(tracing.lamp_range) } else { near };
        let mut out: Vec<(f32, GpuLight)> = Vec::new();
        let mut last = None;
        // Items come in runs of one archetype, few of which have lights.
        let mut dark = 0;
        for it in items.iter() {
            if it.archetype == dark {
                continue;
            }
            if it.distance - it.radius > range || last == Some((it.entity, it.archetype)) {
                continue;
            }
            last = Some((it.entity, it.archetype));
            let g = match self.models.get(&it.archetype) {
                Some(ModelSlot::Ready(g, _)) if !g.lights.is_empty() => g,
                _ => {
                    dark = it.archetype;
                    continue;
                }
            };
            for l in &g.lights {
                use athanor_world::lights::LightDef as L;
                // Corona only lights light nothing, in the game as in CodeWalker's deferred pass.
                if !l.on_at(hour) || l.flags & L::CORONA_ONLY != 0 {
                    continue;
                }
                let p = it.transform.transform_point(athanor_world::Vec3::from_array(l.position));
                let d = (p - cam).length() - l.falloff;
                if !d.is_finite() || d > range || l.colour.iter().any(|c| !c.is_finite()) {
                    continue;
                }
                let dir = it.transform.transform_dir(athanor_world::Vec3::from_array(l.direction));
                let len = dir.length();
                let dir = if len > 1e-6 && len.is_finite() {
                    dir * (1. / len)
                } else {
                    athanor_world::Vec3::new(0., 0., -1.)
                };
                let finite = |v: f32, or: f32| if v.is_finite() { v } else { or };
                // CodeWalker turns the plane's normal with the entity and keeps its offset.
                let cn = it.transform.transform_dir(athanor_world::Vec3::from_array(l.cull_normal));
                let cl = cn.length();
                let cull = l.flags & L::USE_CULL_PLANE != 0
                    && cl > 1e-6
                    && cl.is_finite()
                    && l.cull_offset.is_finite();
                let cn = if cull { cn * (1. / cl) } else { athanor_world::Vec3::ZERO };
                let bit = |f: u32, b: u32| ((l.flags & f != 0) as u32) << b;
                // A lamp in an interior's rooms lights only interior surfaces, as the game draws
                // an interior's lights on its own pixels alone. FiveM interiors seldom flag
                // their lamps so, and lit the house's roof, walls and the ground around it white.
                let flags = (bit(L::INTERIOR_ONLY, 0) | it.interior as u32)
                    | bit(L::EXTERIOR_ONLY, 1)
                    | bit(L::NO_SPECULAR, 2)
                    | ((cull as u32) << 3);
                out.push((
                    d,
                    GpuLight {
                        position: p.to_array(),
                        falloff: l.falloff,
                        colour: l.colour,
                        falloff_exponent: finite(l.falloff_exponent, 1.),
                        direction: dir.to_array(),
                        kind: l.kind as u32,
                        cone_inner: finite(l.cone_inner, 0.),
                        cone_outer: finite(l.cone_outer, 0.),
                        extent: finite(l.extent, 0.),
                        flags,
                        plane: [cn.x, cn.y, cn.z, if cull { l.cull_offset } else { 0. }],
                    },
                ));
            }
        }
        if let Some(t) =
            self.traffic.as_ref().filter(|_| self.weather.dims() || traffic::lamps_on(hour))
        {
            out.extend(t.lamps(cam, range + HEADLIGHT.falloff).map(|l| {
                let d = (l.position - cam).length() - HEADLIGHT.falloff;
                let (position, direction) = (l.position.to_array(), l.direction.to_array());
                (d, GpuLight { position, direction, ..HEADLIGHT })
            }));
        }
        out.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        // The nearest `most` within `range`, fading towards both limits.
        let pick = |range: f32, most: usize| -> Vec<GpuLight> {
            let fade = (most / 8) as f32;
            out.iter()
                .take(most)
                .take_while(|(d, _)| *d <= range)
                .enumerate()
                .filter_map(|(rank, &(d, mut l))| {
                    let by_range = ((range - d) / (range * 0.25)).clamp(0., 1.);
                    let by_rank = ((most - rank) as f32 / fade).min(1.);
                    l.colour = l.colour.map(|c| c * by_range * by_rank);
                    l.colour.iter().any(|&c| c > 0.).then_some(l)
                })
                .collect()
        };
        let lamps =
            if traced { pick(tracing.lamp_range, tracing.lamp_count as usize) } else { Vec::new() };
        let (range, lights) = (near, pick(near, MAX_LIGHTS));
        if lights.is_empty() {
            return (lights, lamps);
        }
        let reach = lights.iter().map(|l| l.falloff + l.extent).fold(0., f32::max);
        let mask = |it: &mut DrawItem| {
            it.lights = [0; 4];
            if it.distance - it.radius > range + reach {
                return;
            }
            // The item's origin, which lies within its bounding sphere, so twice the radius
            // around it covers the sphere wherever its centre is.
            let t = &it.transform.0;
            let c = [t[0][3], t[1][3], t[2][3]];
            for (k, l) in lights.iter().enumerate() {
                let r = 2. * it.radius + l.falloff + l.extent;
                let d2 = (0..3).map(|a| (l.position[a] - c[a]).powi(2)).sum::<f32>();
                if d2 <= r * r {
                    it.lights[k >> 5] |= 1 << (k & 31);
                }
            }
        };
        // Items by lights is the night's largest cost on this thread; spread it over the cores.
        if items.len() * lights.len() > 1 << 16 {
            use rayon::prelude::*;
            items.par_chunks_mut(1024).for_each(|c| c.iter_mut().for_each(mask));
        } else {
            items.iter_mut().for_each(mask);
        }
        (lights, lamps)
    }

    /// Copies frame constants into this frame's staging memory; returns their GPU address.
    fn frame_buffer(&mut self, device: &ID3D12Device, fc: &FrameConstants) -> Result<u64> {
        let bytes = std::mem::size_of::<FrameConstants>() as u64;
        let (cb, off, dst) = self.staging.alloc(device, bytes, 256)?;
        // SAFETY: `FrameConstants` is plain floats; the slice is exactly its size.
        dst.copy_from_slice(unsafe {
            std::slice::from_raw_parts((fc as *const FrameConstants).cast::<u8>(), bytes as usize)
        });
        // SAFETY: a query on a live buffer.
        Ok(unsafe { cb.GetGPUVirtualAddress() } + off)
    }

    /// Draws lines (0 depth tested, 1 over everything), glows (2, one per vertex) or
    /// translucent triangles (3), or lightning (4).
    fn draw_lines(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        kind: u8,
    ) -> Result<()> {
        let v = match kind {
            0 => &self.lines,
            1 => &self.overlay,
            3 => &self.tris,
            4 => &self.sky_lines,
            _ => &self.sprites,
        };
        if v.is_empty() {
            return Ok(());
        }
        let bytes = (v.len() * LINE_STRIDE as usize) as u64;
        let (buf, offset, dst) = self.staging.alloc(device, bytes, 16)?;
        // SAFETY: `LineVertex` is plain data of exactly `LINE_STRIDE` bytes.
        dst.copy_from_slice(unsafe {
            std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), bytes as usize)
        });
        let count = v.len() as u32;
        // SAFETY: the staging buffer lives until the frame has finished on the GPU.
        unsafe {
            let vbv = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: buf.GetGPUVirtualAddress() + offset,
                SizeInBytes: bytes as u32,
                StrideInBytes: LINE_STRIDE,
            };
            list.IASetVertexBuffers(0, Some(&[vbv]));
            if kind == 2 {
                list.SetPipelineState(&self.pass.sprites);
                list.DrawInstanced(6, count, 0, 0);
            } else if kind == 4 {
                let mut dc = [0f32; DRAW_WORDS as usize];
                dc[0] = self.weather.bolt_light();
                list.SetPipelineState(&self.pass.bolt);
                list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, dc.as_ptr().cast(), 0);
                list.DrawInstanced(count, 1, 0, 0);
            } else if kind == 3 {
                list.SetPipelineState(&self.pass.tris);
                list.DrawInstanced(count, 1, 0, 0);
            } else {
                list.SetPipelineState(if kind == 1 {
                    &self.pass.overlay
                } else {
                    &self.pass.lines
                });
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_LINELIST);
                list.DrawInstanced(count, 1, 0, 0);
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            }
        }
        Ok(())
    }

    /// Logs any other drawn entity of the same archetype in the same place as `r`: the same
    /// prop placed twice, by two map files that should not both load.
    fn report_duplicates(&self, r: EntityRef) {
        let Some(e) = self.streamer.entity(r) else { return };
        let at =
            |t: &athanor_world::Mat4| athanor_world::Vec3::new(t.0[0][3], t.0[1][3], t.0[2][3]);
        let p = at(&e.transform);
        let fs = &self.streamer.assets.fs;
        let file = |y: u32| {
            self.streamer.assets.ymap_file(y).map_or_else(|| format!("map {y}"), |f| fs.path(f))
        };
        let name = |h: u32| fs.name_of(h).map_or_else(|| format!("0x{h:08X}"), str::to_owned);
        let describe = |r: EntityRef| match self.streamer.entity(r) {
            Some(e) => format!(
                "{} #{} {} {:?} parent {} children {}{}",
                file(r.ymap),
                r.index,
                name(e.archetype),
                e.lod_level,
                e.parent_index,
                e.num_children,
                if e.is_mlo { " (interior)" } else { "" }
            ),
            None => format!("{} #{} (not loaded)", file(r.ymap), r.index),
        };
        let drawn = self.items.iter().find(|it| it.entity == r);
        log::info!("picked {}", describe(r));
        if let Some(parent) = drawn.and_then(|it| it.parent) {
            let shown = self.items.iter().any(|it| it.entity == parent);
            log::info!("  LOD parent {}{}", describe(parent), if shown { ", drawn" } else { "" });
        }
        // Every line is a write to the log on this thread: a few say what is wrong, and a pick
        // in a crowded interior wrote hundreds, a visible hitch.
        const LINES: usize = 8;
        let mut seen = Vec::new();
        let mut more = 0;
        for it in &self.items {
            if it.entity == r || seen.contains(&it.entity) {
                continue;
            }
            if it.parent == Some(r) {
                seen.push(it.entity);
                if seen.len() > LINES {
                    more += 1;
                    continue;
                }
                log::info!("  drawn LOD child {}", describe(it.entity));
            } else if (at(&it.transform) - p).length() < 0.5 {
                seen.push(it.entity);
                if seen.len() > LINES {
                    more += 1;
                    continue;
                }
                let what = if it.archetype == e.archetype { "copy" } else { "other entity" };
                log::warn!("  drawn {what} in the same place: {}", describe(it.entity));
            }
        }
        if more > 0 {
            log::info!("  and {more} more");
        }
    }

    /// Selects the entity under normalized screen coordinates (-1..1, y up), among those drawn
    /// last frame.
    pub fn pick(&mut self, cam: &Camera, aspect: f32, nx: f32, ny: f32) -> Option<EntityRef> {
        let (origin, dir) = cam.ray(aspect, nx, ny);
        self.extra.clear();
        self.extra_items.clear();
        let eye = cam.position.to_array();
        let again = self.last_pick.is_some_and(|(x, y, at)| {
            (x - nx).abs() < 0.012 && (y - ny).abs() < 0.012 && at == eye
        });
        self.last_pick = Some((nx, ny, eye));
        // In Collision mode a prop's own collision is picked as the prop: a second click on
        // it goes past, to the map's collision behind, and the prop stays when none is.
        let collision = ItemKind::from_mode(self.selection_mode) == Some(ItemKind::Collision);
        self.past_embedded = collision && again && self.selected.is_some();
        let (mut e, mut i, _) = self.hit(origin, dir, true);
        if self.past_embedded && i.is_none() {
            e = self.selected;
        }
        self.past_embedded = false;
        let again = again && !collision;
        // A second click on the same spot goes to the next thing under it, so what lies
        // behind or around the first pick can be reached: the other of two interiors built
        // into one building, a prop inside a shell.
        if again {
            if let Some(cur) = self.selected {
                let all = self.streamer.pick_all(&self.items, origin, dir, e);
                if let Some(k) = all.iter().position(|&r| r == cur)
                    && all.len() > 1
                {
                    e = Some(all[(k + 1) % all.len()]);
                }
            } else if let Some(cur) = self.selected_item.filter(|r| !r.kind.is_collision_part()) {
                let mut all: Vec<(f32, ItemRef)> = self
                    .near_items
                    .iter()
                    .filter_map(|(r, it)| it.hit(origin, dir).map(|d| (d, *r)))
                    .collect();
                all.sort_by(|a, b| a.0.total_cmp(&b.0));
                if let Some(k) = all.iter().position(|a| a.1 == cur)
                    && all.len() > 1
                    && i.is_some_and(|r| r.kind == cur.kind)
                {
                    i = Some(all[(k + 1) % all.len()].1);
                }
            }
        }
        self.selected = e;
        self.selected_item = i;
        self.hovered = None;
        self.hovered_item = None;
        if let Some(r) = self.selected {
            self.report_duplicates(r);
        }
        self.selected
    }

    /// The entity, or in an item mode the item, a click on the ray would pick. With `wait` the
    /// models it needs are read now; without, true comes back while some are still being read.
    fn hit(
        &mut self,
        origin: Vec3,
        dir: Vec3,
        wait: bool,
    ) -> (Option<EntityRef>, Option<ItemRef>, bool) {
        if ItemKind::from_mode(self.selection_mode) == Some(ItemKind::Collision) {
            // The collision file whose triangles are under the mouse, as CodeWalker picks
            // collision; the boxes overlap too much to pick by, and the camera is often in
            // several.
            // What can be hit is what the view draws: the files in the collision range on
            // the layers shown, not those the item boxes' own range happens to reach.
            let names = self.streamer.collision_pickable();
            let index = self.streamer.bounds_now();
            self.streamer.collision_keep =
                self.selected_item.filter(|r| r.kind.is_collision_part()).map(|r| r.ymap);
            // Interiors' files are in the interior's own space: hit through a copy placed by
            // the interior's instance.
            for b in index.iter() {
                if b.layer == athanor_world::collision::INTERIOR_LAYER
                    && names.contains(&b.name)
                    && !self.ground.has_model(b.name)
                    && let Some(y) = self.streamer.collision_ybn(b.name)
                {
                    self.ground.set_model(b.name, Some(y));
                }
            }
            let a = self.streamer.assets.clone();
            let shifts = self.streamer.collision_shifts();
            let shift = |n: u32| shifts.get(&n).copied().unwrap_or(Vec3::ZERO);
            let hit = self.ground.ray_file(&a.fs, &index, &shift, origin, dir, 5000., Some(&names));
            // Collision inside a model file (the view's drawable layer) is no part of a .ybn:
            // where it is what the mouse is on, its entity is picked, whose panel says where
            // the collision comes from and switches it off for the placement.
            let embedded =
                (!self.past_embedded).then(|| self.streamer.pick_embedded(origin, dir)).flatten();
            if let Some((e, t)) = embedded
                && hit.is_none_or(|h| t < h.0)
            {
                return (Some(e), None, false);
            }
            // The polygon under the mouse, as CodeWalker picks it, or its vertex when the hit
            // is within 10 cm of one; a primitive bound picks whole.
            let item = hit.and_then(|(t, _, name, id)| {
                // A file whose parts cannot be read for editing is still picked, whole.
                let Some(y) = self.streamer.collision_ybn(name) else {
                    return index.iter().position(|b| b.name == name).map(|i| ItemRef {
                        ymap: i as u32,
                        kind: ItemKind::Collision,
                        index: 0,
                    });
                };
                let (part, poly) = (id >> 16, id & 0xFFFF);
                if poly == athanor_world::collision::WHOLE_PART {
                    return Some(ItemRef {
                        ymap: name,
                        kind: ItemKind::CollisionBound,
                        index: part << 16,
                    });
                }
                let p = origin + dir * t;
                let vertex = y.part(part as u16).and_then(|(n, w)| {
                    let g = n.geometry()?;
                    let (vi, c) = athanor_formats::ybn::poly_vertices(g.polys.get(poly as usize)?);
                    vi[..c]
                        .iter()
                        .filter_map(|&v| {
                            let at = athanor_formats::ybn::apply(&w, *g.verts.get(v)?);
                            Some(((Vec3::from_array(at) - p).length(), v))
                        })
                        .min_by(|a, b| a.0.total_cmp(&b.0))
                        .filter(|d| d.0 < 0.1)
                        .map(|d| d.1)
                });
                Some(match vertex {
                    Some(v) => ItemRef {
                        ymap: name,
                        kind: ItemKind::CollisionVertex,
                        index: part << 16 | v as u32,
                    },
                    None => ItemRef { ymap: name, kind: ItemKind::CollisionPoly, index: id },
                })
            });
            return (None, item, false);
        }
        if ItemKind::from_mode(self.selection_mode).is_some() {
            // In an item mode, the nearest box of that kind under the mouse.
            let item = self
                .near_items
                .iter()
                .filter_map(|(r, it)| it.hit(origin, dir).map(|d| (d, *r)))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, r)| r);
            return (None, item, false);
        }
        let (e, pending) = self.streamer.pick_drawn(&self.items, origin, dir, wait);
        (e.map(|(e, _)| e), None, pending)
    }

    /// The selected item, in an item selection mode, as the panel shows it.
    pub fn item_selection(&mut self) -> Option<ItemSelection> {
        let r = self.selected_item?;
        let lod_light = if r.kind == ItemKind::LodLight { self.lod_light(r) } else { None };
        let grass = if r.kind == ItemKind::Grass { self.grass_batch(r) } else { None };
        let path_links = if r.kind == ItemKind::Path {
            self.streamer
                .paths
                .get(&(r.ymap as u16))
                .and_then(|d| d.as_ref())
                .and_then(|d| d.nodes.get(r.index as usize).map(|n| d.links_of(n).to_vec()))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let it = self.streamer.item(r)?;
        let fs = &self.streamer.assets.fs;
        let name = |h: u32| fs.name_of(h).map_or_else(|| format!("{h:#010x}"), str::to_string);
        let ymap = self.streamer.assets.ymap_file(r.ymap);
        Some(ItemSelection {
            item: r,
            kind: r.kind.name(),
            ymap_name: match r.kind {
                ItemKind::WaterQuad | ItemKind::WaterCalming | ItemKind::WaterWave => {
                    "water.xml".into()
                }
                ItemKind::Path => format!("nodes{}.ynd", r.ymap),
                ItemKind::Audio => self
                    .streamer
                    .audio
                    .as_ref()
                    .and_then(|a| a.get(r.ymap as usize))
                    .map_or_else(String::new, |a| a.0.clone()),
                ItemKind::Scenario | ItemKind::ScenarioNode => self
                    .streamer
                    .scenarios
                    .as_ref()
                    .and_then(|s| s.get(r.ymap as usize))
                    .map_or_else(String::new, |s| s.file.clone()),
                ItemKind::NavMesh | ItemKind::NavPoint | ItemKind::NavPortal => {
                    format!("navmesh[{}][{}].ynv", r.ymap % 100 * 3, r.ymap / 100 * 3)
                }
                ItemKind::Collision => format!("{}.ybn", it.properties(&name)[0].1),
                ItemKind::CollisionBound | ItemKind::CollisionPoly | ItemKind::CollisionVertex => {
                    format!("{}.ybn", name(r.ymap))
                }
                ItemKind::TrainTrack => self
                    .streamer
                    .trains
                    .as_ref()
                    .and_then(|t| t.get(r.ymap as usize))
                    .map_or_else(String::new, |t| t.file.clone()),
                _ => ymap.map_or_else(String::new, |f| fs.name(f).into_owned()),
            },
            ymap_path: match r.kind {
                ItemKind::CarGenerator
                | ItemKind::TimeCycleModifier
                | ItemKind::Occlusion
                | ItemKind::OccludeTriangle
                | ItemKind::LodLight
                | ItemKind::Grass => loose_path(fs, ymap),
                _ => None,
            },
            properties: {
                let mut p: Vec<(String, String)> =
                    it.properties(&name).into_iter().map(|(k, v)| (k.to_string(), v)).collect();
                if r.kind.is_collision_part() {
                    // Material numbers with their names from materials.dat.
                    let names = self
                        .material_names
                        .get_or_insert_with(|| athanor_world::collision::material_names(fs).into());
                    for (k, v) in &mut p {
                        if k == "Material"
                            && let Some(n) = v.parse::<usize>().ok().and_then(|i| names.get(i))
                        {
                            *v = format!("{v} ({n})");
                        }
                    }
                }
                p
            },
            car_gen: match it.data {
                athanor_world::items::ItemData::CarGenerator(c) => Some(c),
                _ => None,
            },
            editable: {
                use athanor_world::items::ItemData as D;
                let saved = matches!(
                    it.data,
                    D::PathNode(_)
                        | D::Water(..)
                        | D::Collision(_)
                        | D::CollisionBound { .. }
                        | D::CollisionPoly { .. }
                        | D::CollisionVertex { .. }
                        | D::NavPoly { .. }
                        | D::NavPoint { .. }
                        | D::NavPortal { .. }
                        | D::Scenario { .. }
                        | D::ScenarioNode { .. }
                        | D::TrainNode { .. }
                );
                (saved || athanor_world::items::editable_item(it.data).is_some()).then_some(it.data)
            },
            lod_light,
            grass,
            path_links,
            materials: if r.kind.is_collision_part() { self.material_names.clone() } else { None },
        })
    }

    /// Makes a change to the interior `r` is in or is; selects what it added or moved.
    pub fn mlo_edit(&mut self, r: EntityRef, op: athanor_world::edit::MloOp) {
        let res = self.project.mlo_edit(&mut self.streamer, r, op);
        if let Ok(o) = &res
            && let Some(s) = o.select
        {
            self.selected = Some(s);
        }
        self.mlo_note = Some(res.map(|o| o.note));
    }

    /// What the last interior change did, or why it failed, once.
    pub fn take_mlo_note(&mut self) -> Option<Result<String, String>> {
        self.mlo_note.take()
    }

    /// Deletes an entity (hides it and records the deletion), with `lods` every other level of
    /// detail of the same object too.
    pub fn delete_entity(&mut self, r: EntityRef, lods: bool) {
        self.selected = self.selected.filter(|&s| s != r);
        self.extra.retain(|&s| s != r);
        self.hover_key = None;
        for m in self.levels(r, lods) {
            self.project.delete(&mut self.streamer, m);
        }
    }

    /// Deletes everything selected, with `lods` the entities' other levels of detail too, and
    /// leaves nothing selected.
    pub fn delete_selection(&mut self, lods: bool) -> crate::viewport::Deletion {
        self.sync_extras();
        let mut entities = std::mem::take(&mut self.extra);
        let mut items = std::mem::take(&mut self.extra_items);
        match (self.selected.take(), self.selected_item.take()) {
            (Some(r), _) => entities.push(r),
            (None, Some(r)) => items.push(r),
            _ => {}
        }
        self.extra_anchor = (None, None);
        self.hover_key = None;
        let mut out = crate::viewport::Deletion { lods, ..Default::default() };
        let total = entities.len() + items.len();
        // One whose map file has gone from memory cannot be hidden or recorded.
        entities.retain(|&r| self.streamer.entity(r).is_some());
        out.kept = total - entities.len() - items.len();
        let (inside, placed): (Vec<_>, Vec<_>) =
            entities.into_iter().partition(|r| r.interior_parts().is_some());
        if !inside.is_empty() {
            let failed = self.project.delete_interior_entities(&mut self.streamer, &inside);
            out.kept += failed;
            out.lasting += inside.len() - failed;
            out.interiors = inside.iter().map(|r| r.instance()).collect();
        }
        for &r in &placed {
            self.delete_entity(r, lods);
        }
        out.entities = placed;
        if !items.is_empty() {
            let d = self.project.delete_items(&mut self.streamer, &items);
            out.kept += d.kept;
            out.lasting += d.lasting;
            out.collision = d.collision;
        }
        out.count = total - out.kept;
        out
    }

    /// Selects several entities, the widget on the first.
    pub fn select_many(&mut self, list: &[EntityRef]) {
        let Some((&first, rest)) = list.split_first() else { return };
        self.selected = Some(first);
        self.selected_item = None;
        self.extra = rest.to_vec();
        self.extra_items.clear();
        self.extra_anchor = (self.selected, None);
    }

    /// Takes back [`Self::delete_entity`] and selects the entity again.
    pub fn undelete_entity(&mut self, r: EntityRef, lods: bool) {
        for m in self.levels(r, lods) {
            self.project.undelete(&mut self.streamer, m);
        }
        self.selected = Some(r);
        self.selected_item = None;
    }

    fn levels(&self, r: EntityRef, lods: bool) -> Vec<EntityRef> {
        if lods { self.streamer.lod_group(r) } else { vec![r] }
    }

    fn lod_links(&self, r: EntityRef) -> LodLinks {
        use athanor_formats::map::LodLevel;
        let s = &self.streamer;
        let fs = &s.assets.fs;
        let shown = |r: EntityRef| s.entity(r).filter(|e| !e.hidden);
        let children = shown(r)
            .filter(|e| !matches!(e.lod_level, LodLevel::Hd | LodLevel::OrphanHd))
            .map(|e| {
                (
                    e.num_children,
                    s.lod_children(r).into_iter().filter(|&c| shown(c).is_some()).count(),
                )
            });
        LodLinks {
            parent: s.lod_parent(r).and_then(|p| {
                let a = shown(p)?.archetype;
                Some((p, fs.name_of(a).map_or_else(|| format!("{a:#010x}"), str::to_string)))
            }),
            levels: s.lod_group(r).into_iter().filter(|&m| shown(m).is_some()).count(),
            children,
        }
    }

    /// Places an archetype where the view looks and selects it: on the surface under a point of
    /// the view (the middle when `at` is `None`) when that is near enough for the model to be
    /// drawn there, else in the air in front of the camera, far enough to be seen whole. In an
    /// interior the camera is in, or with one or an entity of one selected, it goes into that
    /// interior, in the room the position is in, as CodeWalker adds interior entities. Returns
    /// it and where it went.
    pub fn add_entity(
        &mut self,
        cam: &Camera,
        aspect: f32,
        archetype: u32,
        at: Option<(f32, f32)>,
    ) -> Result<(EntityRef, String), String> {
        use athanor_world::Vec3;
        let fs = self.streamer.assets.fs.clone();
        let name =
            fs.name_of(archetype).map_or_else(|| format!("{archetype:#010x}"), str::to_owned);
        let a = *self
            .streamer
            .assets
            .world
            .archetype(archetype)
            .ok_or_else(|| format!("no archetype named {name}"))?;
        let (lo, hi) = (Vec3::from_array(a.aabb.min), Vec3::from_array(a.aabb.max));
        let radius = a.sphere_radius.max((hi - lo).length() / 2.);
        let lod = if a.lod_dist > 0. { a.lod_dist } else { 100. };
        let reach = (lod * self.streamer.lod_scale * 0.7).min(500.);
        let (x, y) = at.unwrap_or((0., 0.));
        let (o, d) = cam.ray(aspect, x, y);
        let hit = self.ground_under(cam, aspect, x, y).filter(|h| (h.0 - o).length() <= reach);
        let position = match hit {
            // Standing on the ground by its box, or against a wall.
            Some((p, n)) if n.z.abs() > 0.5 => p - Vec3::new(0., 0., lo.z),
            Some((p, n)) => {
                let n = if n.dot(d) > 0. { n * -1. } else { n };
                p + n * (hi.x - lo.x).min(hi.y - lo.y).max(0.) * 0.5
            }
            None => {
                let far = (radius * 2.2).max(10.).min(reach.max(2.));
                o + d * far - (lo + hi) * 0.5
            }
        };
        let near = |r: EntityRef| {
            self.streamer.entity(r).is_some_and(|e| (e.centre - position).length() <= e.radius)
        };
        let inside = |p: Vec3| self.project.interior_at(&self.streamer, p).map(|(r, _)| r);
        let interior = self
            .selected
            .filter(|&s| {
                s.interior_parts().is_some() || self.streamer.entity(s).is_some_and(|e| e.is_mlo)
            })
            .map(EntityRef::instance)
            .filter(|&r| near(r) || inside(position) == Some(r))
            .or_else(|| inside(position).filter(|&r| inside(cam.position) == Some(r)));
        if let Some(inst) = interior {
            let op = athanor_world::edit::MloOp::AddEntity {
                archetype,
                position: position.to_array(),
                place: None,
            };
            match self.project.mlo_edit(&mut self.streamer, inst, op) {
                Ok(o) => {
                    if let Some(s) = o.select {
                        self.selected = Some(s);
                        self.selected_item = None;
                        return Ok((s, format!("{name} {}", o.note)));
                    }
                }
                Err(e) => log::warn!(
                    target: "athanor::mlo", "{e}; {name} placed outside the interior instead"
                ),
            }
        }
        let target = self.selected.map(|s| s.ymap);
        let r = self.project.add(&mut self.streamer, archetype, position, target);
        self.selected = Some(r);
        self.selected_item = None;
        let map = match self.streamer.assets.ymap_file(r.ymap) {
            Some(f) => fs.name(f).into_owned(),
            None => format!("{}.ymap", self.project.new_map_name()),
        };
        log::info!(
            "added {name} at {:.2}, {:.2}, {:.2} to {map}",
            position.x,
            position.y,
            position.z
        );
        Ok((r, format!("{name} added to {map}")))
    }

    /// Places a new item of a kind on the ground under a point of the view (the middle when
    /// `at` is `None`), when that ground is within 500 m, else at `fallback`; and selects it.
    pub fn place_item(
        &mut self,
        cam: &Camera,
        aspect: f32,
        kind: ItemKind,
        at: Option<(f32, f32)>,
        fallback: athanor_world::Vec3,
    ) -> Option<ItemRef> {
        let (x, y) = at.unwrap_or((0., 0.));
        let p = self
            .ground_under(cam, aspect, x, y)
            .map(|h| h.0)
            .filter(|p| (*p - cam.position).length() <= 500.)
            .unwrap_or(fallback);
        self.add_item(kind, p)
    }

    /// Moves an item by `by` and turns it about z by `turn` radians. Returns its data before
    /// and after.
    pub fn nudge_item(
        &mut self,
        r: ItemRef,
        by: athanor_world::Vec3,
        turn: f32,
    ) -> Option<(athanor_world::items::ItemData, athanor_world::items::ItemData)> {
        let it = self.streamer.item(r)?;
        let mut t = it.gizmo_transform()?;
        t.position = t.position + by;
        if turn != 0. {
            let q = athanor_world::gizmo::qaxis_angle(athanor_world::Vec3::new(0., 0., 1.), turn);
            t.rotation =
                athanor_world::gizmo::qnormalize(athanor_world::gizmo::qmul(q, t.rotation));
        }
        let after = it.transformed(&t).filter(|a| *a != it.data)?;
        self.edit_item(r, after);
        Some((it.data, after))
    }

    /// Drops an item onto the static collision under it: a point (car generator, light, node)
    /// to the ground, a box (grass batch, modifier, occluder) so its bottom rests there.
    /// Returns its data before and after; `None` when there is no ground below.
    pub fn snap_item_to_ground(
        &mut self,
        r: ItemRef,
    ) -> Option<(athanor_world::items::ItemData, athanor_world::items::ItemData)> {
        use athanor_world::Vec3;
        let it = self.streamer.item(r)?;
        let t = it.gizmo_transform()?;
        let bottom = t.position.z - item_foot(&it);
        let down = Vec3::new(0., 0., -1.);
        let p = t.position;
        // From just above, so a roof or bridge overhead is not taken for the ground; from
        // high up when the item is below the ground.
        let hit = [2., 60.].into_iter().find_map(|up| {
            let o = Vec3::new(p.x, p.y, bottom + up);
            self.ground_ray(o, down, up + 200.).map(|(d, _)| o.z - d)
        })?;
        self.nudge_item(r, Vec3::new(0., 0., hit - bottom), 0.)
    }

    /// Places a copy of an item beside it and selects the copy: a car generator one parking
    /// bay to its side, anything else three metres to the camera's right.
    pub fn duplicate_item(&mut self, cam: &Camera, r: ItemRef) -> Option<ItemRef> {
        use athanor_world::Vec3;
        use athanor_world::items::ItemData as D;
        let it = self.streamer.item(r)?;
        let t = it.gizmo_transform()?;
        let by = match it.data {
            D::CarGenerator(c) => {
                let a = c.orient[1].atan2(c.orient[0]);
                let gap = c.perpendicular_length.max(2.6) + 0.4;
                Vec3::new(-a.sin(), a.cos(), 0.) * gap
            }
            _ => {
                let rt = cam.right();
                let flat = Vec3::new(rt.x, rt.y, 0.);
                let flat =
                    if flat.length() > 1e-4 { flat.normalize() } else { Vec3::new(1., 0., 0.) };
                flat * 3.
            }
        };
        let copy =
            it.transformed(&athanor_world::gizmo::Transform { position: t.position + by, ..t })?;
        let nr = self.project.add_item_data(&mut self.streamer, copy, Some(r.ymap))?;
        self.selected = None;
        self.selected_item = Some(nr);
        Some(nr)
    }

    /// Places a car generator at a position, in the selected entity's or item's map file when
    /// there is one, and selects it. `None` when no game map file is loaded there.
    pub fn add_car_gen(&mut self, position: athanor_world::Vec3) -> Option<ItemRef> {
        let target = self.selected.map(|s| s.ymap).or(self.selected_item.map(|i| i.ymap));
        let r = self.project.add_car_gen(&mut self.streamer, position, target)?;
        self.selected = None;
        self.selected_item = Some(r);
        Some(r)
    }

    /// Every archetype, the project's included.
    pub fn world_index(&self) -> std::sync::Arc<athanor_game::WorldIndex> {
        self.streamer.assets.world.clone()
    }

    /// What the world draws: entities, proxies, time archetypes, scripted maps, coarsest LOD.
    pub fn set_filter(&mut self, f: athanor_world::Filter) {
        self.streamer.filter = f;
    }

    /// Scales LOD distances.
    pub fn set_lod_scale(&mut self, s: f32) {
        self.streamer.lod_scale = s.clamp(0.1, 10.);
    }

    /// Coloured triangles in a vertex buffer of their own, for collision and nav meshes.
    fn line_mesh(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        mesh: &[LineVertex],
    ) -> Result<CollisionMesh> {
        let count = mesh.len() as u32;
        let gpu = if mesh.is_empty() {
            None
        } else {
            // SAFETY: `LineVertex` is plain data; the slice covers the vector.
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    mesh.as_ptr().cast::<u8>(),
                    mesh.len() * LINE_STRIDE as usize,
                )
            };
            let buf = upload_buffer(
                device,
                list,
                &mut self.staging,
                bytes,
                D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
            )?;
            // SAFETY: a query on a live buffer.
            let va = unsafe { buf.GetGPUVirtualAddress() };
            Some((
                D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: va,
                    SizeInBytes: bytes.len() as u32,
                    StrideInBytes: LINE_STRIDE,
                },
                buf,
            ))
        };
        Ok(CollisionMesh { gpu, count, used: self.frame, base: None })
    }

    /// Weather names from the game's timecycle, once it has loaded.
    pub fn weathers(&self) -> Vec<String> {
        self.timecycle
            .as_ref()
            .map(|t| t.read().unwrap_or_else(|e| e.into_inner()).weather_names())
            .unwrap_or_default()
    }

    /// The game's timecycle once it has loaded, shared with the editor: edits made through it
    /// light the next frame.
    pub fn timecycle(&self) -> Option<athanor_world::SharedTimecycle> {
        self.timecycle.clone()
    }

    /// The modifiers that lit the last frame, by name hash and strength.
    pub fn active_modifiers(&self) -> &[(u32, f32)] {
        &self.active_modifiers
    }

    /// The project's timecycle modifier files: their modifiers light the world over the
    /// game's of the same name, as a resource's `TIMECYCLEMOD_FILE` does in game, so custom
    /// interiors' rooms show with their own modifiers.
    pub fn set_project_timecycles(&mut self, files: Vec<std::path::PathBuf>) {
        if files == self.project_timecycles {
            return;
        }
        self.project_timecycles = files;
        self.apply_project_timecycles();
    }

    fn apply_project_timecycles(&mut self) {
        let Some(tc) = &self.timecycle else { return };
        if self.project_timecycles.is_empty() {
            return;
        }
        let read: Vec<_> = self
            .project_timecycles
            .iter()
            .filter_map(|p| {
                let text = std::fs::read_to_string(p).ok()?;
                match athanor_formats::timecycle::parse_modifiers(&text) {
                    Ok(m) => Some((p.display().to_string(), m)),
                    Err(e) => {
                        log::warn!("timecycle: {} did not parse: {e}", p.display());
                        None
                    }
                }
            })
            .collect();
        let mut tc = tc.write().unwrap_or_else(|e| e.into_inner());
        let mut n = 0;
        for (source, mods) in read {
            for m in mods {
                tc.put_modifier(m, &source);
                n += 1;
            }
        }
        log::info!("timecycle: {n} modifiers from {} project files", self.project_timecycles.len());
    }

    /// The cloud hat fragments one of which can be drawn, as CodeWalker's Clouds list shows them.
    pub fn clouds(&self) -> Vec<String> {
        self.cloud_hats.iter().map(|h| h.name.clone()).collect()
    }

    pub fn selection(&self) -> Option<Selection> {
        let r = self.selected?;
        let e = self.streamer.entity(r)?;
        let fs = &self.streamer.assets.fs;
        let name = |h: u32| fs.name_of(h).map_or_else(|| format!("{h:#010x}"), str::to_string);
        let ymap = self.streamer.assets.ymap_file(r.ymap);
        let details = {
            let mut cache = self.details.lock().unwrap_or_else(|e| e.into_inner());
            match &*cache {
                Some((at, d)) if *at == r => d.clone(),
                _ => {
                    let d = std::sync::Arc::new(athanor_world::details::describe(
                        &self.streamer.assets,
                        e.archetype,
                        r.ymap,
                        r.index,
                    ));
                    *cache = Some((r, d.clone()));
                    d
                }
            }
        };
        let interior = (e.is_mlo || r.interior_parts().is_some())
            .then(|| {
                let key = (r, self.project.interior_version());
                let mut cache = self.interior_view.lock().unwrap_or_else(|e| e.into_inner());
                match &*cache {
                    Some((k, v)) if *k == key => v.clone(),
                    _ => {
                        let v =
                            self.project.interior_view(&self.streamer, r).map(std::sync::Arc::new);
                        *cache = Some((key, v.clone()));
                        v
                    }
                }
            })
            .flatten();
        let collision = {
            let f = &e.fields;
            let bits = |v: f32| v.to_bits();
            let bounds = match &self.streamer.bounds {
                Some(b) => b.clone(),
                None => self
                    .collision_index
                    .get_or_init(|| {
                        let a = &self.streamer.assets;
                        let mut b = athanor_world::collision::bounds_index(&a.fs, &a.world);
                        b.retain(|b| !self.streamer.collision_is_off(b.name));
                        std::sync::Arc::new(b)
                    })
                    .clone(),
            };
            let key: MapCollisionKey = (
                r,
                [
                    f.archetype,
                    bits(f.position[0]),
                    bits(f.position[1]),
                    bits(f.position[2]),
                    bits(f.rotation[0]),
                    bits(f.rotation[1]),
                    bits(f.rotation[2]),
                    bits(f.rotation[3]),
                    bits(f.scale_xy) ^ bits(f.scale_z).rotate_left(16),
                ],
                std::sync::Arc::as_ptr(&bounds) as usize,
            );
            let mut cache = self.map_collision.lock().unwrap_or_else(|e| e.into_inner());
            let files = match &*cache {
                Some((k, n)) if *k == key => n.clone(),
                _ => {
                    let n = self.streamer.map_collision_files(r, &bounds);
                    *cache = Some((key, n.clone()));
                    n
                }
            };
            let mut v = athanor_world::collision::CollisionFacts {
                model: details.collision,
                map_surfaces: files.as_ref().map(|f| f.surfaces()),
                by_shape: files.as_ref().is_some_and(|f| f.by_shape),
                in_box: files.as_ref().map_or(0, |f| f.in_box),
            }
            .verdict(e.flags, e.lod_level);
            let files = files.map(|f| f.files);
            // The files those surfaces are in, the most first: where to look in Mode:
            // Collision.
            if let Some(files) = files.filter(|f| !f.is_empty()) {
                let mut list = files
                    .iter()
                    .take(4)
                    .map(|&(n, c)| format!("{}.ybn ({c})", name(n)))
                    .collect::<Vec<_>>()
                    .join(", ");
                if files.len() > 4 {
                    list.push_str(&format!(" and {} more", files.len() - 4));
                }
                v.checks.push(("In files", list));
            }
            let arch = self.streamer.assets.world.archetype(e.archetype);
            if let Some(a) = arch {
                let dict = match a.physics_dictionary {
                    0 => "Empty".to_string(),
                    d => name(d),
                };
                v.checks.insert(2, ("Physics dictionary", dict));
            }
            if r.interior_parts().is_some() {
                v.checks.push(("Placed in", "An interior: its .ybn is counted above".into()));
            }
            v
        };
        Some(Selection {
            collision,
            interior,
            entity: r,
            fields: e.fields,
            archetype_name: name(e.archetype),
            ymap_name: ymap.map_or_else(String::new, |f| fs.name(f).into_owned()),
            ymap_path: loose_path(fs, ymap),
            lod_level: e.lod_level.name(),
            lod: self.lod_links(r),
            is_mlo: e.is_mlo,
            project_edits: self.project.edit_count() + self.project.structural_changes(),
            unsaved: self.project.is_dirty(),
            details,
        })
    }

    pub fn edit(&mut self, r: EntityRef, f: EntityFields) {
        self.set_entity(r, f);
    }

    /// Sets an entity's fields and moves the rest of its LOD group (the same object's other
    /// levels of detail, see `Streamer::lod_group`) by the same move and turn about it, so a
    /// model is moved whole rather than one level at a time. Undo goes through here too and
    /// brings them back.
    fn set_entity(&mut self, r: EntityRef, f: EntityFields) {
        let Some(e) = self.streamer.entity(r) else { return };
        let (old, mlo) = (e.fields, e.is_mlo);
        self.project.set(&mut self.streamer, r, f);
        let (a, b) = (gizmo::entity_transform(&old, mlo), gizmo::entity_transform(&f, mlo));
        if a.position == b.position && a.rotation == b.rotation {
            return;
        }
        let turn = gizmo::qnormalize(gizmo::qmul(b.rotation, gizmo::qconj(a.rotation)));
        for m in self.streamer.lod_group(r).into_iter().skip(1) {
            let Some(e) = self.streamer.entity(m) else { continue };
            let (mut nf, mlo) = (e.fields, e.is_mlo);
            let mut t = gizmo::entity_transform(&nf, mlo);
            t.position = b.position + gizmo::qrotate(turn, t.position - a.position);
            t.rotation = gizmo::qnormalize(gizmo::qmul(turn, t.rotation));
            let (sxy, sz) = (nf.scale_xy, nf.scale_z);
            gizmo::apply_transform(&mut nf, &t, mlo);
            (nf.scale_xy, nf.scale_z) = (sxy, sz);
            self.project.set(&mut self.streamer, m, nf);
        }
    }

    pub fn edit_car_gen(&mut self, r: ItemRef, f: athanor_world::items::CarGenInfo) {
        self.project.set_car_gen(&mut self.streamer, r, f);
    }

    /// Sets a saved kind of map item's data (car generator, time cycle modifier, box
    /// occluder).
    /// The ground under a point of the view: where a ray from the camera meets the static
    /// collision, and the face's normal.
    pub fn ground_under(
        &mut self,
        cam: &Camera,
        aspect: f32,
        nx: f32,
        ny: f32,
    ) -> Option<(Vec3, Vec3)> {
        let (o, d) = cam.ray(aspect, nx, ny);
        self.ground_ray(o, d, 3000.).map(|(t, n)| (o + d * t, n))
    }

    /// The nearest static collision along a ray within `max_t`: distance and face normal.
    pub fn ground_ray(&mut self, o: Vec3, d: Vec3, max_t: f32) -> Option<(f32, Vec3)> {
        let a = self.streamer.assets.clone();
        let index = self.streamer.bounds_now();
        let shifts = self.streamer.collision_shifts();
        let shift = |n: u32| shifts.get(&n).copied().unwrap_or(Vec3::ZERO);
        self.ground.ray(&a.fs, &index, &shift, o, d, max_t)
    }

    /// Shows the grass brush's sphere on the ground under the mouse, or hides it.
    pub fn set_grass_brush(&mut self, radius: Option<f32>) {
        self.grass_brush = radius;
    }

    /// One stroke of the grass brush at a point of the view, into the selected grass batch.
    pub fn paint_grass(
        &mut self,
        cam: &Camera,
        aspect: f32,
        nx: f32,
        ny: f32,
        brush: &athanor_world::grass::GrassBrush,
    ) -> usize {
        let Some(r) = self.selected_item.filter(|r| r.kind == ItemKind::Grass) else { return 0 };
        let Some((centre, _)) = self.ground_under(cam, aspect, nx, ny) else { return 0 };
        let a = self.streamer.assets.clone();
        let index = self.streamer.bounds_now();
        let shifts = self.streamer.collision_shifts();
        let shift = |n: u32| shifts.get(&n).copied().unwrap_or(Vec3::ZERO);
        let ground = &mut self.ground;
        let down = Vec3::new(0., 0., -1.);
        self.project.paint_grass(&mut self.streamer, r, centre, brush, &mut self.scatter, |o| {
            ground.ray(&a.fs, &index, &shift, o, down, 50.).map(|(t, n)| (o + down * t, n))
        })
    }

    /// Erases grass within `radius` of the ground under a point of the view: in the selected
    /// batch only, or in every loaded batch.
    pub fn erase_grass(
        &mut self,
        cam: &Camera,
        aspect: f32,
        nx: f32,
        ny: f32,
        radius: f32,
        selected_only: bool,
    ) -> bool {
        let only = self.selected_item.filter(|r| r.kind == ItemKind::Grass);
        if selected_only && only.is_none() {
            return false;
        }
        let Some((centre, _)) = self.ground_under(cam, aspect, nx, ny) else { return false };
        self.project.erase_grass(&mut self.streamer, centre, radius, only.filter(|_| selected_only))
    }

    /// Adds an empty grass batch of an archetype (by name) on the ground at a point of the
    /// view, and selects it.
    pub fn add_grass_batch(
        &mut self,
        cam: &Camera,
        aspect: f32,
        nx: f32,
        ny: f32,
        archetype: &str,
    ) -> bool {
        let Some((at, _)) = self.ground_under(cam, aspect, nx, ny) else { return false };
        let h = athanor_crypto::hash::joaat_lower(archetype.as_bytes());
        let r = self.project.add_grass_batch(&mut self.streamer, h, at, None);
        if r.is_some() {
            self.selected = None;
            self.selected_item = r;
        }
        r.is_some()
    }

    /// The selected grass batch's fields, without its instances.
    pub fn grass_batch(
        &mut self,
        r: ItemRef,
    ) -> Option<athanor_formats::map_write::GrassBatchFields> {
        let a = self.streamer.assets.clone();
        self.project.grass_batch(&a, r).map(|b| athanor_formats::map_write::GrassBatchFields {
            min: b.min,
            max: b.max,
            scale_range: b.scale_range,
            archetype: b.archetype,
            lod_dist: b.lod_dist,
            lod_fade_start_dist: b.lod_fade_start_dist,
            lod_inst_fade_range: b.lod_inst_fade_range,
            orient_to_terrain: b.orient_to_terrain,
            instances: Vec::new(),
        })
    }

    pub fn set_grass_batch(
        &mut self,
        r: ItemRef,
        f: &athanor_formats::map_write::GrassBatchFields,
    ) {
        self.project.set_grass_batch(&mut self.streamer, r, f);
    }

    pub fn split_grass_batch(&mut self, r: ItemRef, min_radius: f32) -> usize {
        self.project.split_grass_batch(&mut self.streamer, r, min_radius)
    }

    pub fn set_new_map_name(&mut self, name: &str) {
        self.project.set_new_map_name(name);
    }

    pub fn edit_item(&mut self, r: ItemRef, data: athanor_world::items::ItemData) {
        // A path node can change id (sorted after a type change) or area (moved over a cell
        // edge); the selection follows it.
        if let athanor_world::items::ItemData::PathNode(n) = data {
            let now = self.project.set_path_node(&mut self.streamer, r, n);
            if self.selected_item == Some(r) {
                self.selected_item = now.or(Some(r));
            }
            return;
        }
        self.project.set_item(&mut self.streamer, r, data);
    }

    /// Adds a one-way link from one path node to another.
    pub fn add_path_link(&mut self, from: ItemRef, to: ItemRef) -> bool {
        self.project.add_path_link(&mut self.streamer, from, to)
    }

    pub fn delete_path_link(&mut self, from: ItemRef, link: usize) -> bool {
        self.project.delete_path_link(&mut self.streamer, from, link)
    }

    pub fn set_path_link(&mut self, from: ItemRef, link: usize, flags: [u8; 3]) -> bool {
        self.project.set_path_link(&mut self.streamer, from, link, flags)
    }

    /// Places a new map item of a saved kind and selects it; see [`Project::add_item`].
    pub fn add_item(&mut self, kind: ItemKind, position: athanor_world::Vec3) -> Option<ItemRef> {
        if kind == ItemKind::TrainTrack {
            // After the selected node, as CodeWalker inserts one.
            let r =
                self.project.add_train_node(&mut self.streamer, position, self.selected_item)?;
            self.selected = None;
            self.selected_item = Some(r);
            return Some(r);
        }
        if kind == ItemKind::Path {
            // Linked to the selected node both ways, with its flags, as CodeWalker adds one.
            let r = self.project.add_path_node(&mut self.streamer, position, self.selected_item)?;
            self.selected = None;
            self.selected_item = Some(r);
            return Some(r);
        }
        let target = self.selected.map(|s| s.ymap).or(self.selected_item.map(|i| i.ymap));
        // Nav mesh polygons grow from the selected one, chain nodes continue the selected
        // node's chain, scenario points join the selected point's cluster.
        let like = self.selected_item.and_then(|r| self.streamer.item(r)).map(|it| it.data);
        let r = self.project.add_item_like(&mut self.streamer, kind, position, target, like)?;
        self.selected = None;
        self.selected_item = Some(r);
        Some(r)
    }

    /// Adds a scenario cluster around a position, with one point like the selected one, and
    /// selects the point.
    pub fn add_scenario_cluster(&mut self, position: athanor_world::Vec3) -> Option<ItemRef> {
        let like = self.selected_item.and_then(|r| self.streamer.item(r)).map(|it| it.data);
        let r = self.project.add_scenario_cluster(&mut self.streamer, position, like)?;
        self.selected = None;
        self.selected_item = Some(r);
        Some(r)
    }

    /// Adds a new, empty scenario region file to the project.
    pub fn add_scenario_region(&mut self, file: &str) -> Option<u32> {
        self.project.add_scenario_region(&mut self.streamer, file)
    }

    /// A nav mesh cell, as edited, in CodeWalker's XML.
    pub fn nav_xml(&self, area: u32) -> Option<String> {
        self.project.nav_xml(&self.streamer, area)
    }

    /// Replaces a nav mesh cell with one from CodeWalker's XML; returns the cell.
    pub fn import_nav_xml(&mut self, xml: &str) -> Result<u32, String> {
        self.project.import_nav_xml(&mut self.streamer, xml)
    }

    /// Adds an occlusion triangle at a position: into the selected triangle's mesh, or a new
    /// mesh when `new_model`, else the file's last mesh. Selects it.
    pub fn add_occluder(&mut self, position: Vec3, new_model: bool) -> Option<ItemRef> {
        let target = self.selected.map(|s| s.ymap).or(self.selected_item.map(|i| i.ymap));
        let like = self.selected_item.filter(|_| !new_model);
        let r = if new_model {
            self.project.add_occlude_model(&mut self.streamer, position, target)
        } else {
            self.project.add_occlude_triangle(&mut self.streamer, position, target, like)
        }?;
        self.selected = None;
        self.selected_item = Some(r);
        Some(r)
    }

    /// Removes the whole occlusion mesh the selected triangle belongs to.
    pub fn delete_occlude_model(&mut self, r: ItemRef) {
        self.project.delete_occlude_model(&mut self.streamer, r);
        if self.selected_item.is_some_and(|s| s.ymap == r.ymap && s.kind == r.kind) {
            self.selected_item = None;
        }
    }

    /// A LOD light's full fields (both of its files' halves).
    pub fn lod_light(&mut self, r: ItemRef) -> Option<athanor_formats::map_write::LodLightFields> {
        let assets = self.streamer.assets.clone();
        self.project.lod_light(&assets, r)
    }

    /// Sets a LOD light's full fields.
    pub fn set_lod_light(&mut self, r: ItemRef, f: athanor_formats::map_write::LodLightFields) {
        self.project.set_lod_light(&mut self.streamer, r, f);
    }

    pub fn delete_item(&mut self, r: ItemRef) {
        self.project.delete_item(&mut self.streamer, r);
        if self.selected_item == Some(r) {
            self.selected_item = None;
        }
    }

    /// Brings a project's loose files in over the game's, replacing the previous set (see
    /// [`athanor_world::Streamer::set_project_files`]). Models and textures loaded from the files
    /// they replace, or from the previous set, load again. Returns each map file's id.
    pub fn set_project_files(
        &mut self,
        files: Vec<std::path::PathBuf>,
    ) -> Vec<(std::path::PathBuf, u32)> {
        use athanor_crypto::hash::joaat_lower;
        use rayon::prelude::*;
        // Each file's stamp and the names it brings: its own, and a ytyp's archetypes. Only
        // files added, removed or saved since the last set touch the models and textures
        // loaded, so adding one file to a project of thousands reloads nothing else.
        let old = &self.project_files;
        let fresh: Vec<(std::path::PathBuf, u64, Vec<u32>, bool)> = files
            .into_par_iter()
            .map(|path| {
                let stamp = athanor_world::stream::file_stamp(&path);
                if let Some((s, names)) = old.get(&path)
                    && *s == stamp
                {
                    let names = names.clone();
                    return (path, stamp, names, false);
                }
                let stem =
                    path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let mut names = vec![joaat_lower(stem.as_bytes())];
                let ytyp = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ytyp"));
                if ytyp
                    && let Ok(data) = std::fs::read(&path)
                    && let Ok(res) = athanor_formats::Resource::from_file(&data)
                    && let Some(t) = athanor_formats::map::MapTypes::from_ytyp(&res)
                {
                    names.extend(t.archetypes().map(|a| a.name()));
                }
                (path, stamp, names, true)
            })
            .collect();
        let mut touched: athanor_game::HashSet<u32> = Default::default();
        let mut now: HashMap<std::path::PathBuf, (u64, Vec<u32>)> = HashMap::default();
        now.reserve(fresh.len());
        // In the project's order: later files of the same name win.
        let paths: Vec<std::path::PathBuf> = fresh.iter().map(|f| f.0.clone()).collect();
        for (path, stamp, names, changed) in fresh {
            if changed {
                touched.extend(names.iter().copied());
                if let Some((_, was)) = self.project_files.get(&path) {
                    touched.extend(was.iter().copied());
                }
            }
            now.insert(path, (stamp, names));
        }
        for (path, (_, names)) in &self.project_files {
            if !now.contains_key(path) {
                touched.extend(names.iter().copied());
            }
        }
        self.project_files = now;
        // Collision files the project changed are read again.
        let stale: Vec<u32> =
            self.collision.keys().copied().filter(|n| touched.contains(n)).collect();
        for n in stale {
            if let Some(m) = self.collision.remove(&n) {
                self.retire(m);
            }
            self.streamer.forget_collision(n);
            self.ground.forget(n);
        }
        // Copies held for hitting interiors' files are read again from the files now there.
        for &n in &touched {
            if self.ground.has_model(n) && self.streamer.collision_model(n).is_none() {
                self.ground.set_model(n, None);
            }
        }
        self.solids.clear();
        let out = self.streamer.set_project_files(paths);
        let world = self.streamer.assets.world.clone();
        let hit = |k: &u32| {
            touched.contains(k)
                || world.archetype(*k).is_some_and(|a| {
                    [a.asset_name, a.drawable_dictionary, a.texture_dictionary]
                        .iter()
                        .any(|h| *h != 0 && touched.contains(h))
                })
        };
        let gone: Vec<u32> = self
            .models
            .iter()
            .filter(|(k, s)| matches!(s, ModelSlot::Missing) || hit(k))
            .map(|(k, _)| *k)
            .collect();
        let mut dead = Vec::new();
        let parity = (self.frame % 2) as usize;
        for k in gone {
            if let Some(ModelSlot::Ready(g, _)) = self.models.remove(&k) {
                self.model_bytes -= g.bytes;
                g.retire(&mut dead, &mut self.slot_grave[parity]);
            }
        }
        self.txds.retain(|t, _| !touched.contains(t));
        self.remip_growth = self
            .txds
            .values()
            .map(|s| if let TxdState::Loaded(u) = s { u.growth } else { 0 })
            .sum();
        let mut freed = 0;
        for (_, t) in self.textures.extract_if(|k, _| touched.contains(&((k >> 32) as u32))) {
            self.slot_grave[parity].push(t.srv);
            freed += t.bytes;
            dead.push(t._tex);
        }
        self.texture_bytes -= freed;
        // Drawn by the frames still in flight: freed, and their memory and views reused, after
        // those.
        self.graveyard[parity].extend(dead);
        out
    }

    /// Writes the edited files into `dir` (a project's own over themselves), ready for a
    /// server: returns the files written and what was done to them beyond the edits.
    pub fn save(
        &mut self,
        dir: &std::path::Path,
    ) -> std::io::Result<(Vec<std::path::PathBuf>, Vec<String>)> {
        let assets = self.streamer.assets.clone();
        let scenarios = self.streamer.scenarios.clone().unwrap_or_default();
        let trains = self.streamer.trains.clone().unwrap_or_default();
        let parents = self.streamer.parent_links().to_vec();
        let mut written = self.project.save_with(
            &assets,
            dir,
            Some((scenarios.as_slice(), trains.as_slice())),
            &parents,
        )?;
        written.extend(self.project.save_water(self.streamer.water.as_deref(), dir)?);
        for (name, path, offset) in self.project.save_collisions(&self.streamer, dir)? {
            // A project's file saved over itself now holds the move.
            if self.project_files.contains_key(&path) {
                self.streamer.note_collision_written(name, path.clone(), offset);
            }
            written.push(path);
        }
        // Project files saved over themselves keep their loaded copies: the world already
        // shows the edits, and reading them back would drop the record of what was edited.
        self.streamer.note_saved(&written);
        for p in &written {
            if let Some(v) = self.project_files.get_mut(p) {
                v.0 = athanor_world::stream::file_stamp(p);
            }
        }
        Ok((written, self.project.take_save_notes()))
    }

    /// Sets multisampling: 1, 2, 4 or 8 samples, as far as the device supports. The world's
    /// pipelines are made again when it changes.
    pub fn set_samples(&mut self, device: &ID3D12Device, msaa: u32) -> Result<()> {
        let (wanted, aniso, bias) = self.pass_for(&self.env, msaa);
        let n = if wanted == self.wanted_samples {
            self.samples
        } else {
            crate::post::supported_samples(device, wanted)
        };
        self.wanted_samples = wanted;
        // The filter and the bias are in the root signature's static sampler.
        if n != self.samples || aniso != self.pass.anisotropic || bias != self.pass.mip_bias {
            let (color, depth) = self.formats;
            self.pass =
                WorldPass::new(device, color, HDR_FORMAT, depth, DESCRIPTORS, n, aniso, bias)
                    .with_context(|| format!("the world pass at {n} samples"))?;
            self.samples = n;
        }
        Ok(())
    }

    /// The samples, texture filter and mip bias the world pass needs for these options. The
    /// path tracer and DLSS smooth edges themselves, from one sample a pixel.
    fn pass_for(&self, env: &Environment, msaa: u32) -> (u32, bool, f32) {
        let scaling = self.rays.may_scale(env);
        let one = scaling || self.rays.may_trace(env);
        let bias = if scaling { crate::ngx::share(env.dlss.mode).log2() } else { 0. };
        (if one { 1 } else { msaa }, env.anisotropic, bias)
    }

    /// How path tracing, DLSS and frame generation are doing.
    pub fn tracing_status(&self) -> &crate::rt::Status {
        &self.rays.status
    }

    /// Frames to leave room for in [`Targets::made`].
    pub fn frames_made(&self, env: &Environment) -> u32 {
        self.rays.may_generate(env)
    }

    /// Whether applying these options replaces objects a frame still running may use (the
    /// pipelines, the loaded models), so the caller must wait for the GPU
    /// to go idle first.
    pub fn needs_idle(&self, env: &Environment, msaa: u32) -> bool {
        use std::sync::atomic::Ordering;
        self.pass_for(env, msaa) != (self.wanted_samples, self.pass.anisotropic, self.pass.mip_bias)
            || env.drawable_lods != self.streamer.assets.all_lods.load(Ordering::Relaxed)
    }

    /// The direct queue's timestamp ticks per second, for the GPU pass times.
    pub fn set_timestamp_frequency(&mut self, ticks_per_second: u64) {
        if let Some(t) = self.timer.as_mut() {
            t.set_frequency(ticks_per_second);
        }
    }

    /// Averages since the last report: CPU stages, GPU passes and draw counts, for the log.
    pub fn perf_report(&mut self) -> String {
        let p = std::mem::take(&mut self.perf);
        let n = p.frames.max(1) as f32;
        let mut s = format!(
            "cpu ms: stream {:.2}, uploads {:.2}, shadow casters {:.2}, main draws {:.2}, \
             recording {:.2}, record total {:.2}; {} items, {} draws ({} shadow, {} depth first)",
            p.stream / n,
            p.uploads / n,
            p.shadow / n,
            p.main / n,
            p.bundle / n,
            p.draw / n,
            p.items / p.frames.max(1) as usize,
            p.draws / p.frames.max(1) as usize,
            p.shadow_draws / p.frames.max(1) as usize,
            p.depth_draws / p.frames.max(1) as usize,
        );
        if let Some(t) = self.timer.as_mut() {
            let (avg, frames) = t.take();
            if frames > 0 {
                let total: f32 = avg.iter().sum();
                s.push_str(&format!("; gpu ms {total:.2}:"));
                for (name, ms) in SPANS.iter().zip(avg) {
                    s.push_str(&format!(" {name} {ms:.2}"));
                }
            }
            if let Some(counts) = t.take_counts() {
                for (name, [tris, vs, ps]) in COUNTED.iter().zip(counts) {
                    s.push_str(&format!(
                        "; {name}: {:.2}M triangles, {:.2}M vertices, {:.2}M pixels shaded",
                        tris as f32 / 1e6,
                        vs as f32 / 1e6,
                        ps as f32 / 1e6,
                    ));
                }
            }
            let d = &mut self.depth_first;
            let [off, on] = std::mem::take(&mut d.log);
            s.push_str(&format!(
                "; depth first {}, trials {:.2} ms with, {:.2} without, {} switches",
                if d.on { "on" } else { "off" },
                on.0 / on.1.max(1) as f32,
                off.0 / off.1.max(1) as f32,
                std::mem::take(&mut d.switches),
            ));
        }
        s
    }

    /// Moves the camera to look at an entity from a few radii away.
    pub fn focus(&self, cam: &mut Camera, r: EntityRef) {
        if let Some(e) = self.streamer.entity(r) {
            let back = cam.forward() * (e.radius.max(2.) * 2.5);
            cam.position = e.centre - back;
        }
    }

    /// Moves the camera back from the selected item, to frame it; false when none is selected.
    pub fn focus_item(&self, cam: &mut Camera) -> bool {
        let Some((_, it)) = self.selected_map_item() else { return false };
        let r = ((it.max - it.min).length() * 0.5).clamp(2., 200.);
        cam.position = it.centre - cam.forward() * (r * 2.5);
        true
    }

    /// Sets the video memory budgets from the adapter's dedicated memory: most of it for
    /// textures and models, the rest left for the window and other programs.
    pub fn set_video_memory(&mut self, bytes: u64) {
        if bytes >= 2 << 30 {
            let b = bytes as usize;
            // Under three quarters of the card, counted as allocated: the render targets, the window, the
            // driver and other programs need the rest. As much of committed resources
            // ran a 16 GB card out once frees fell behind; placed in heaps, frees keep up, and
            // fit_video_memory keeps it inside what Windows grants. At two thirds, a card with
            // 3.5 GB to spare freed and loaded thousands of models again at every turn.
            // Split for far textures loading smaller: models, a third of the card, held 21% and
            // were freed and loaded again in bursts whenever textures took their room back.
            self.texture_budget = b / 100 * 37;
            self.model_budget = b / 100 * 36;
            self.budget_caps = (self.model_budget, self.texture_budget);
        }
    }

    /// Sizes the system memory cache of parsed models and textures from the machine's memory:
    /// over half again the video memory budgets, so what video memory lets go of is still
    /// there (smaller, it held only what video memory also held, and missed nearly every
    /// time), within a third of the machine's memory and 16 GB.
    pub fn set_system_memory(&mut self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let want = (self.budget_caps.0 + self.budget_caps.1) as u64 / 2 * 3;
        let cap = (bytes / 3).min(16 << 30);
        let b = want.min(cap).max(1 << 30) as usize;
        self.streamer.assets.ram.set_budget(b);
        self.ram_cap = b;
        log::info!(
            target: "athanor::stream",
            "system memory {} MB; model and texture cache {} MB",
            bytes >> 20,
            b >> 20
        );
    }

    /// Fits the system memory cache to what the machine has left: `physical` and `commit` bytes
    /// free. Other programs, the game among them, take memory after the cache was sized, and
    /// once Windows can commit no more the next allocation anywhere in the process ends it.
    pub fn fit_system_memory(&mut self, physical: u64, commit: u64) {
        const KEEP_PHYSICAL: i64 = 3 << 30;
        const KEEP_COMMIT: i64 = 5 << 30;
        const LEAST: usize = 512 << 20;
        let ram = &self.streamer.assets.ram;
        let spare = (physical as i64 - KEEP_PHYSICAL).min(commit as i64 - KEEP_COMMIT);
        let (was, held) = (ram.budget(), ram.usage().0);
        if self.ram_cap == 0 {
            return;
        }
        let to = if spare < 0 {
            // A sixteenth more than what is short, so it settles.
            let give = spare.unsigned_abs() as usize / 16 * 17;
            was.min(held.saturating_sub(give).max(LEAST))
        } else if spare > 1 << 30 {
            // Back up slowly, by at most half of what is free.
            was.saturating_add((spare as usize / 2).min(256 << 20)).min(self.ram_cap)
        } else {
            was
        };
        if to == was {
            return;
        }
        ram.set_budget(to);
        if to < was {
            log::warn!(
                target: "athanor::stream",
                "system memory short: {} MB free, {} MB left to commit; model and texture cache {} -> {} MB",
                physical >> 20,
                commit >> 20,
                was >> 20,
                to >> 20
            );
            let a = self.streamer.assets.clone();
            prep_pool().spawn(move || a.ram.trim());
        }
    }

    /// Fits the model and texture budgets to what Windows lets this process use now
    /// (`usage` and `budget` from the adapter): everything else the process holds (render
    /// targets, the window) stays, and models and textures get what is left of nine tenths of
    /// the budget, up to the caps [`set_video_memory`](Self::set_video_memory) set. A project
    /// of thousands of map files fills the view with far more models than the game's own map,
    /// and running past the budget made Windows page video memory until the driver reset.
    pub fn fit_video_memory(&mut self, usage: u64, budget: u64) {
        // Prepared uploads waiting to be copied already hold their video memory: counted as
        // the process's own "other" use, a backlog shrank the budgets, which freed what was in
        // view, which was asked for again and grew the backlog.
        // So do the free ranges of our own heaps and the upload heaps: counted as "other",
        // fragmentation after a big eviction shrank the budgets.
        let pools = crate::gpu::pool_stats(&self.device.0);
        // Upload heaps are left out: on a discrete adapter they are in system memory, which
        // the use read here does not count.
        let slack = pools[0].0.saturating_sub(pools[0].1) + pools[1].0.saturating_sub(pools[1].1);
        let ours = (self.model_bytes + self.texture_bytes) as u64 + self.backlog_bytes + slack;
        let other = usage.saturating_sub(ours);
        let room = (budget / 10 * 9).saturating_sub(other).max(768 << 20) as usize;
        let (mc, tc) = self.budget_caps;
        let caps = mc + tc;
        if caps == 0 {
            return;
        }
        let mut room = room.min(caps);
        let (om, ot) = (self.model_budget, self.texture_budget);
        let was = om + ot;
        // Shrink only under real pressure, and by at most a quarter a fit. Memory freed takes
        // the driver a while to give back, so read at once the use still counts it as
        // "other": the budgets then fell fit after fit to a few hundred megabytes, everything
        // in view was freed and asked for again, and the reloads never ended.
        if room < was {
            if usage < budget / 100 * 92 {
                room = was;
            } else {
                room = room.max(was / 4 * 3).max(caps / 3);
            }
        }
        self.model_budget = (room as u128 * mc as u128 / caps as u128) as usize;
        self.texture_budget = room - self.model_budget;
        self.vram = (usage, budget);
        if was.abs_diff(room) > was / 10 {
            self.slog.refits += 1;
            log::info!(
                target: "athanor::stream",
                "budget refit: {} -> {} MB (models {} MB, textures {} MB); usage {} MB of {} MB granted, other {} MB, backlog {} MB",
                was >> 20,
                room >> 20,
                self.model_budget >> 20,
                self.texture_budget >> 20,
                usage >> 20,
                budget >> 20,
                other >> 20,
                self.backlog_bytes >> 20
            );
        }
        if usage > budget && self.vram_warned.elapsed().as_secs() >= 5 {
            self.vram_warned = std::time::Instant::now();
            log::warn!(
                target: "athanor::stream",
                "video memory over budget: {} MB used of {} MB Windows grants (models {} MB, textures {} MB, backlog {} MB, other {} MB); Windows pages past this",
                usage >> 20,
                budget >> 20,
                self.model_bytes >> 20,
                self.texture_bytes >> 20,
                self.backlog_bytes >> 20,
                other >> 20
            );
        }
    }

    /// Frees a line mesh's buffer once the frames in flight are done with it.
    fn retire(&mut self, m: CollisionMesh) {
        if let Some((_, buf)) = m.gpu {
            self.graveyard[(self.frame % 2) as usize].push(buf.into());
        }
    }

    /// Places the collision files moved since the last frame again: from the triangles kept
    /// for a file already moved, else by reading it again.
    fn place_moved_collision(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
    ) -> Result<()> {
        let mut moved = std::mem::take(&mut self.streamer.collision_moved);
        moved.sort_unstable();
        moved.dedup();
        for name in moved {
            if let Some(model) = self.streamer.collision_model(name) {
                // An edited file: drawn from the edit at once, so a drag follows the mouse.
                self.ground.set_model(name, Some(model.clone()));
                let (verts, _) = athanor_world::collision::model_mesh(&model);
                let m = self.line_mesh(device, list, &verts)?;
                if let Some(old) = self.collision.remove(&name) {
                    self.retire(old);
                }
                self.collision.insert(name, m);
                continue;
            }
            self.ground.set_model(name, None);
            let Some(old) = self.collision.remove(&name) else { continue };
            if let Some(base) = &old.base {
                let shift = self.streamer.collision_shift(name);
                let mut m = self.line_mesh(device, list, &shifted(base, shift))?;
                m.base = old.base.clone();
                self.collision.insert(name, m);
            } else {
                self.streamer.forget_collision(name);
            }
            self.retire(old);
        }
        Ok(())
    }

    /// Sends finished loads to the preparation threads, and records the copies of prepared
    /// ones up to this frame's budget.
    fn process_uploads(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
    ) -> Result<()> {
        self.place_moved_collision(device, list)?;
        for l in self.streamer.poll() {
            match l {
                Loaded::Model(a, Some(m)) => {
                    let (tx, dev) = (self.prep_tx.clone(), self.device.clone());
                    self.preparing += 1;
                    prep_pool().spawn(move || {
                        let p = prep_model(&dev.0, &m);
                        let _ = tx.send(Pending::Model(a, Box::new(p)));
                    });
                }
                Loaded::Model(a, None) => {
                    log::debug!("no model for archetype {a:#010x}");
                    self.models.insert(a, ModelSlot::Missing);
                }
                Loaded::Txd(t, l) => {
                    let skip = match self.txds.get(&t) {
                        Some(TxdState::Requested(s)) => *s,
                        Some(TxdState::Loaded(u)) => u.again.unwrap_or(u.skip),
                        // Freed, or its file changed, while it loaded: unwanted, and the
                        // largest copy at that.
                        None => continue,
                    };
                    let (tx, dev) = (self.prep_tx.clone(), self.device.clone());
                    self.preparing += 1;
                    prep_pool().spawn(move || {
                        let v: Vec<PrepTex> = l
                            .iter()
                            .filter_map(|(h, t)| prep_texture(&dev.0, *h, t, skip))
                            .collect();
                        let lost = l.len() - v.len();
                        let _ = tx.send(Pending::Textures(t, skip, v, lost));
                    });
                }
                // As an empty one: what it has loaded already stays.
                Loaded::TxdFailed(t) => {
                    let skip = match self.txds.get(&t) {
                        Some(TxdState::Requested(s)) => *s,
                        Some(TxdState::Loaded(u)) => u.skip,
                        None => continue,
                    };
                    self.preparing += 1;
                    let _ = self.prep_tx.send(Pending::Textures(t, skip, Vec::new(), 1));
                }
                Loaded::Collision(name, mesh) => {
                    let base = mesh.unwrap_or_default();
                    let shift = self.streamer.collision_shift(name);
                    let m = if shift == Vec3::ZERO {
                        self.line_mesh(device, list, &base)?
                    } else {
                        let mut m = self.line_mesh(device, list, &shifted(&base, shift))?;
                        m.base = Some(base);
                        m
                    };
                    if let Some(old) = self.collision.insert(name, m) {
                        self.retire(old);
                    }
                }
                Loaded::NavMesh(area, _, tris) => {
                    let m = self.line_mesh(device, list, &tris)?;
                    if let Some(old) = self.navmeshes.insert(area, m) {
                        self.retire(old);
                    }
                }
                Loaded::Ymap(..)
                | Loaded::ProjectBounds(..)
                | Loaded::Water(_)
                | Loaded::Paths(..)
                | Loaded::BoundsIndex(_)
                | Loaded::Trains(_)
                | Loaded::PopZones(_)
                | Loaded::Heightmaps(_)
                | Loaded::Watermap(_)
                | Loaded::Scenarios(..)
                | Loaded::Audio(_)
                | Loaded::ArchetypeExtensions(_)
                | Loaded::Mlo(..)
                | Loaded::Scripts(..) => {}
            }
        }
        while let Ok(p) = self.prep_rx.try_recv() {
            self.preparing -= 1;
            self.backlog_bytes += p.alloc();
            self.pending.push_back(p);
        }
        // Copies stop at a size and time budget, so a burst of loads spreads over frames. The
        // budget grows with what waits: a quarter of the backlog a frame, between the idle and
        // burst limits, and the time with it.
        let started = std::time::Instant::now();
        let backlog = self.backlog_bytes;
        let max_bytes = (backlog / 4).clamp(UPLOAD_BYTES_PER_FRAME, UPLOAD_BYTES_BURST);
        let max_time = UPLOAD_TIME_PER_FRAME.mul_f64(
            (max_bytes as f64 / UPLOAD_BYTES_PER_FRAME as f64)
                .min(UPLOAD_TIME_BURST.as_secs_f64() / UPLOAD_TIME_PER_FRAME.as_secs_f64()),
        );
        let mut used = 0u64;
        if self.pending.is_empty() {
            return Ok(());
        }
        self.arrivals += 1;
        let copy = self.copies.list((self.frame % 2) as usize)?;
        while let Some(p) = self.pending.front() {
            let need = p.bytes();
            if used > 0 && (used + need > max_bytes || started.elapsed() > max_time) {
                break;
            }
            used += need;
            self.backlog_bytes = self.backlog_bytes.saturating_sub(p.alloc());
            match self.pending.pop_front().unwrap() {
                Pending::Model(a, m) => {
                    self.slog.up_models += 1;
                    self.loaded_models.insert(a);
                    let m = *m;
                    let mut lost = m.lost;
                    let mut g = GpuModel {
                        lods: [None, None, None, None],
                        lights: m.lights,
                        bones: m.bones,
                        sd: m.sd,
                        hd: m.hd,
                        hd_dist: m.hd_dist,
                        lod_dist: m.lod_dist,
                        bytes: m.bytes,
                        embedded: Vec::with_capacity(m.embedded.len()),
                        // Never drawn yet (loaded ahead): the first to go.
                        near: f32::MAX,
                        uv_clips: m.uv_clips,
                    };
                    for (i, l) in m.lods.into_iter().enumerate() {
                        let Some(l) = l else { continue };
                        let (buf, src) = l.buf.record_copy(&copy);
                        self.uploads.push(src);
                        // A range of a shared buffer, or a buffer of its own.
                        let va = buf.va();
                        g.lods[i] = Some(GpuMesh {
                            vbv: D3D12_VERTEX_BUFFER_VIEW {
                                BufferLocation: va,
                                SizeInBytes: l.vbytes,
                                StrideInBytes: VERTEX_SIZE as u32,
                            },
                            ibv: D3D12_INDEX_BUFFER_VIEW {
                                BufferLocation: va + l.vbytes as u64,
                                SizeInBytes: l.ibytes,
                                Format: DXGI_FORMAT_R16_UINT,
                            },
                            parts: l.parts,
                            levels: l.levels,
                            accel: None,
                            _buffer: buf,
                        });
                    }
                    // One texture a name, before any is copied: one dropped after its copy was
                    // recorded would be freed while the copy is pending.
                    let mut embedded = m.embedded;
                    embedded.sort_unstable_by_key(|t| t.hash);
                    embedded.dedup_by_key(|t| t.hash);
                    for t in embedded {
                        let h = t.hash;
                        if let Some(t) = self.make_texture(device, &copy, t) {
                            g.bytes += t.bytes;
                            g.embedded.push((h, t));
                        } else {
                            lost += 1;
                        }
                    }
                    note_load(&mut self.lost_models, a, lost > 0);
                    self.model_bytes += g.bytes;
                    // A model loaded twice (asked for again while the first was on its way)
                    // replaces the first, which the frame before may still draw.
                    if let Some(ModelSlot::Ready(old, _)) =
                        self.models.insert(a, ModelSlot::Ready(Box::new(g), self.frame))
                    {
                        self.model_bytes -= old.bytes;
                        let p = (self.frame % 2) as usize;
                        old.retire(&mut self.graveyard[p], &mut self.slot_grave[p]);
                    }
                }
                Pending::Grass(key, b, count, version, cells) => {
                    if self.grass_asked.get(&key) == Some(&version) {
                        self.grass_asked.remove(&key);
                    }
                    let (buf, src) = b.record_copy(&copy);
                    self.uploads.push(src);
                    // SAFETY: a query on a live buffer.
                    let va = unsafe { buf.GetGPUVirtualAddress() };
                    let vbv = D3D12_VERTEX_BUFFER_VIEW {
                        BufferLocation: va,
                        SizeInBytes: count * 16,
                        StrideInBytes: 16,
                    };
                    let slot = GrassSlot {
                        vbv,
                        count,
                        used: self.frame,
                        version,
                        cells,
                        view: None,
                        _buf: buf,
                    };
                    // The frame before may still draw the old buffer.
                    if let Some(old) = self.grass.insert(key, slot) {
                        self.graveyard[(self.frame % 2) as usize].push(old._buf);
                    }
                }
                Pending::Failed => {}
                Pending::Textures(txd, skip, l, mut lost) => {
                    if !self.txds.contains_key(&txd) {
                        // Freed while it was prepared; never copied, so it goes at once.
                        continue;
                    }
                    self.slog.up_txds += 1;
                    self.loaded_txds.insert(txd);
                    // Loaded again at another detail: its textures are replaced one by one,
                    // the old ones drawn until then.
                    let (mut u, again) = match self.txds.get(&txd) {
                        Some(TxdState::Loaded(u)) => (*u, true),
                        _ => (
                            TxdUse {
                                used: self.frame,
                                bytes: 0,
                                skip,
                                near: f32::MAX,
                                near_at: 0,
                                again: None,
                                growth: 0,
                            },
                            false,
                        ),
                    };
                    if again {
                        self.slog.remip_txds += 1;
                    }
                    self.remip_growth = self.remip_growth.saturating_sub(u.growth);
                    u.growth = 0;
                    // What it came at: a dictionary whose textures cannot lose more mips is
                    // not asked for again at a detail that changes nothing.
                    u.skip = l.iter().map(|t| t.skipped).max().unwrap_or(skip).min(skip);
                    u.again = None;
                    if RESIDENT.contains(&txd) {
                        self.globals.extend(l.iter().map(|t| (t.hash, txd)));
                    }
                    let p = (self.frame % 2) as usize;
                    for t in l {
                        let key = tex_key(txd, t.hash);
                        let Some(t) = self.make_texture(device, &copy, t) else {
                            lost += 1;
                            continue;
                        };
                        u.bytes += t.bytes;
                        self.texture_bytes += t.bytes;
                        if let Some(old) = self.textures.insert(key, t) {
                            u.bytes -= old.bytes;
                            self.texture_bytes -= old.bytes;
                            self.slot_grave[p].push(old.srv);
                            self.graveyard[p].push(old._tex);
                        }
                    }
                    self.txds.insert(txd, TxdState::Loaded(u));
                    note_load(&mut self.lost_txds, txd, lost > 0);
                }
            }
        }
        self.slog.up_bytes += used;
        self.slog.up_frame_max = self.slog.up_frame_max.max(used);
        Ok(())
    }

    /// Has `queue`'s next work wait for the copies of what it draws: call once a frame, after
    /// [`Self::record`] and before its list runs.
    pub fn wait_for_copies(&self, queue: &ID3D12CommandQueue) -> Result<()> {
        self.copies.wait_on(queue)
    }

    /// Records a texture's copies on the copy queue's list and gives it a view.
    fn make_texture(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        t: PrepTex,
    ) -> Option<GpuTexture> {
        let Some(slot) = self.heap.alloc_streamed() else {
            if self.slog.heap_full == 0 {
                log::warn!(
                    target: "athanor::stream",
                    "texture descriptor heap full ({DESCRIPTORS} views): textures are dropped"
                );
            }
            self.slog.heap_full += 1;
            // Dropped: its memory goes back once no copy into it can be pending.
            self.graveyard[(self.frame % 2) as usize].push(t.tex.tex);
            return None;
        };
        let (format, mips) = (t.tex.format, t.tex.mips());
        let (tex, src) = t.tex.record_copy(list);
        self.uploads.push(src);
        texture_view(device, &self.heap, slot, &tex, format, mips);
        self.solid_srv[slot as usize] = t.solid;
        Some(GpuTexture { _tex: tex, srv: slot, bytes: t.bytes })
    }

    /// The model and texture budgets in effect: each may use what the other leaves, the two
    /// together held to their sum less a sixteenth. With far textures loading smaller, the
    /// texture budget sat half empty while models, at theirs, were freed and loaded again
    /// two thousand a second. Each keeps its own budget as a floor, so one cannot starve the
    /// other.
    fn budgets(&self) -> (usize, usize) {
        let total = self.model_budget + self.texture_budget;
        let spare = total / 16;
        let mb = self.model_budget.max(total.saturating_sub(self.texture_bytes + spare));
        let tb = self.texture_budget.max(total.saturating_sub(self.model_bytes + spare));
        (mb, tb)
    }

    /// Frames that take `secs` seconds at the recent frame rate, at least one.
    fn frames_for(&self, secs: f32) -> u64 {
        (secs / self.frame_secs.max(1e-4)).ceil().max(1.) as u64
    }

    /// Frees what is least likely to be wanted again soon once a budget is passed, down to
    /// a thirty-second under it: the longest unused and farthest first, nothing used within
    /// [`GPU_CACHE_SECS`]. Small steps, so a pass over a budget frees a little at a time
    /// instead of throwing out hundreds of megabytes that the next turn of the camera loads
    /// again. The scan runs every quarter second at most, and the frees happen on another
    /// thread.
    fn evict(&mut self) {
        let frame = self.frame;
        if !frame.is_multiple_of(15) {
            return;
        }
        let mut dead = Vec::new();
        // While what is in view waits for room, what has been out of view for a quarter
        // second may go: kept two seconds, a model loaded and drawn a moment ago held the
        // budget against the ground under the camera, which then never loaded.
        let starved = std::mem::take(&mut self.starved);
        let idle = self.frames_for(if starved { STARVED_CACHE_SECS } else { GPU_CACHE_SECS });
        let grass_idle = self.frames_for(GRASS_CACHE_SECS);
        let secs = self.frame_secs.max(1e-4);
        // Idle seconds, and a second more for every 50 m away it was last used at.
        let score = |used: u64, near: f32| (frame - used) as f32 * secs + near.max(0.) / 50.;
        // Grass buffers go a few seconds after their batch is last drawn.
        dead.extend(self.grass.extract_if(|_, g| frame - g.used > grass_idle).map(|(_, g)| g._buf));
        let (mb, tb) = self.budgets();
        let parity = (frame % 2) as usize;
        let all_lods = self.streamer.assets.all_lods.load(std::sync::atomic::Ordering::Relaxed);
        // Views run out before memory does when much of the map is small: what is out of view goes
        // for them as for memory.
        let mut excess = self.heap.excess();
        if self.model_bytes > mb || excess > 0 {
            let mut old: Vec<(f32, u32)> = self
                .models
                .iter()
                .filter_map(|(k, s)| match s {
                    // The larger go first: freeing a hundred megabytes took thousands of small
                    // props, every one of them loaded again at the next turn of the camera, where
                    // a hundred large models do.
                    ModelSlot::Ready(g, used) if frame - used > idle => {
                        let size = (g.bytes as f32 / 65536.).clamp(0.1, 16.).sqrt();
                        Some((score(*used, g.near) * size, *k))
                    }
                    _ => None,
                })
                .collect();
            old.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
            for (_, k) in old {
                if self.model_bytes <= mb - mb / 32 && excess == 0 {
                    break;
                }
                if let Some(ModelSlot::Ready(g, _)) = self.models.remove(&k) {
                    self.streamer.assets.ram.touch(athanor_world::ramcache::model_key(k, all_lods));
                    self.model_bytes -= g.bytes;
                    self.slog.ev_models += 1;
                    self.slog.ev_model_bytes += g.bytes as u64;
                    let traced = g.lods.iter().flatten().filter(|m| m.accel.is_some()).count();
                    excess = excess.saturating_sub(g.embedded.len() + traced);
                    g.retire(&mut dead, &mut self.slot_grave[parity]);
                }
            }
        }
        // Texture dictionaries go whole, by the use of the dictionary rather than of its
        // textures: a model's dictionaries stay while it draws, those its textures were not
        // found in too. One that lost only some of its textures was asked for again whole,
        // and until it was back none of those it kept showed: buildings went blank.
        if self.texture_bytes > tb || excess > 0 {
            let mut views: HashMap<u32, usize> = HashMap::default();
            if excess > 0 {
                for k in self.textures.keys() {
                    *views.entry((k >> 32) as u32).or_default() += 1;
                }
            }
            let mut old: Vec<(f32, u32, usize)> = self
                .txds
                .iter()
                .filter_map(|(o, s)| match s {
                    TxdState::Loaded(u) if frame - u.used > idle && !RESIDENT.contains(o) => {
                        Some((score(u.used, u.near), *o, u.bytes))
                    }
                    _ => None,
                })
                .collect();
            old.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
            let mut left = self.texture_bytes;
            let mut gone_txds: athanor_game::HashSet<u32> = Default::default();
            for (_, o, b) in old {
                if left <= tb - tb / 32 && excess == 0 {
                    break;
                }
                excess = excess.saturating_sub(views.get(&o).copied().unwrap_or(0));
                left = left.saturating_sub(b);
                gone_txds.insert(o);
            }
            if !gone_txds.is_empty() {
                let mut freed = 0;
                for (_, t) in
                    self.textures.extract_if(|k, _| gone_txds.contains(&((k >> 32) as u32)))
                {
                    self.slot_grave[parity].push(t.srv);
                    freed += t.bytes;
                    dead.push(t._tex);
                }
                self.texture_bytes -= freed;
                self.slog.ev_tex_bytes += freed as u64;
                self.slog.ev_txds += gone_txds.len() as u32;
                for o in &gone_txds {
                    // It must load again before it shows.
                    if let Some(TxdState::Loaded(u)) = self.txds.remove(o) {
                        self.remip_growth = self.remip_growth.saturating_sub(u.growth);
                    }
                    self.streamer.assets.ram.touch(athanor_world::ramcache::txd_key(*o));
                }
            }
        }
        if !dead.is_empty() {
            reap(dead);
        }
    }

    /// Loads dictionaries again at the detail their distance wants: sharper as the camera
    /// nears, the coarser copy drawing until the sharper one replaces it; and, past the
    /// texture budget, coarser where the camera has left, which frees three quarters of a
    /// texture's memory a step. Nearest sharpening first.
    fn retune_txds(&mut self, room: bool) {
        if !room || !self.frame.is_multiple_of(4) || self.mip_distance <= 0. {
            return;
        }
        let (frame, full) = (self.frame, self.mip_distance);
        let (_, tb) = self.budgets();
        // Sharper what is in view and near, as any load is, while the budget holds the
        // larger copies already asked for; coarser past nineteen twentieths of it.
        let sharpen = self.texture_bytes + self.remip_growth < tb;
        let coarsen = self.texture_bytes > tb / 20 * 19;
        let recent = self.frames_for(0.5);
        let mut want: Vec<(f32, u32, u8)> = Vec::new();
        for (t, s) in &self.txds {
            let TxdState::Loaded(u) = s else { continue };
            if u.again.is_some() || frame - u.near_at > recent || RESIDENT.contains(t) {
                continue;
            }
            let w = mip_skip(u.near, full);
            // Sharpened a step past what the distance needs, so a camera closing in loads a
            // dictionary again once or twice rather than at every step.
            let w = if w < u.skip { w.saturating_sub(1) } else { w };
            if (sharpen && w < u.skip) || (coarsen && w > u.skip) {
                want.push((if w < u.skip { u.near } else { f32::MAX - u.near }, *t, w));
            }
        }
        want.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        for (_, t, w) in want.into_iter().take(64) {
            if !self.streamer.can_spawn() {
                break;
            }
            if let Some(TxdState::Loaded(u)) = self.txds.get_mut(&t) {
                if w < u.skip {
                    // Each mip fewer left out is four times the memory.
                    u.growth = u.bytes.saturating_mul((1usize << (2 * (u.skip - w))) - 1);
                    if self.texture_bytes + self.remip_growth + u.growth > tb
                        && self.remip_growth > 0
                    {
                        u.growth = 0;
                        break;
                    }
                    self.remip_growth += u.growth;
                }
                u.again = Some(w);
                self.streamer.request_txd(t);
                self.slog.req_remip += 1;
            }
        }
    }

    /// Asks again for the models and dictionaries in use that came back short; what they have
    /// draws until then.
    fn retry_lost(&mut self, room: bool) {
        if !room || (self.lost_models.is_empty() && self.lost_txds.is_empty()) {
            return;
        }
        let now = std::time::Instant::now();
        let (frame, recent) = (self.frame, self.frames_for(0.5));
        // What was freed is asked for as anything else is, and noted again if it fails.
        self.lost_models.retain(|a, _| self.models.contains_key(a));
        self.lost_txds.retain(|t, _| self.txds.contains_key(t));
        for (&a, r) in &mut self.lost_models {
            if !r.due(now) || !self.streamer.can_spawn() {
                continue;
            }
            if let Some(ModelSlot::Ready(_, used)) = self.models.get(&a)
                && frame - used <= recent
            {
                // Not due again before this try is back.
                r.at = now + std::time::Duration::from_secs(60);
                self.streamer.request_model(a);
            }
        }
        for (&t, r) in &mut self.lost_txds {
            if !r.due(now) || !self.streamer.can_spawn() {
                continue;
            }
            if let Some(TxdState::Loaded(u)) = self.txds.get_mut(&t)
                && u.again.is_none()
                && (frame - u.used <= recent || RESIDENT.contains(&t))
            {
                r.at = now + std::time::Duration::from_secs(60);
                u.again = Some(u.skip);
                self.streamer.request_txd(t);
            }
        }
    }

    /// Names in the log, once each, the models drawn without one of their colour textures though
    /// every dictionary it could be in has loaded, with what those dictionaries hold.
    fn audit_textures(&mut self) {
        const MOST: usize = 400;
        if self.audit_at.elapsed().as_secs() < 3 || self.untextured.len() >= MOST {
            return;
        }
        self.audit_at = std::time::Instant::now();
        let ro = TexRead {
            textures: &self.textures,
            txds: &self.txds,
            globals: &self.globals,
            hd: false,
        };
        let mut want = Vec::new();
        for run in self.items.chunk_by(|a, b| a.archetype == b.archetype) {
            let a = run[0].archetype;
            let Some(ModelSlot::Ready(g, _)) = self.models.get(&a) else { continue };
            if self.untextured.contains(&a)
                || !g.sd.iter().all(|t| matches!(self.txds.get(t), Some(TxdState::Loaded(_))))
            {
                continue;
            }
            let Some(mesh) = g.mesh_for(run[0].distance) else { continue };
            let mut missing: Vec<u32> = mesh
                .parts
                .iter()
                .filter(|p| p.water == Water::None)
                .flat_map(|p| {
                    let terrain = p.terrain != TerrainBlend::None;
                    let one = if terrain { None } else { p.diffuse };
                    let layers = if terrain { p.layers } else { [None; 4] };
                    one.into_iter().chain(layers.into_iter().flatten())
                })
                .filter(|&d| ro.resolve(g, d, 0., &mut want).is_none())
                .map(|d| d.hash)
                .collect();
            if missing.is_empty() {
                continue;
            }
            missing.sort_unstable();
            missing.dedup();
            self.untextured.insert(a);
            let fs = &self.streamer.assets.fs;
            let name = |h: u32| fs.name_of(h).map_or_else(|| format!("{h:#010x}"), str::to_owned);
            let sd: Vec<String> =
                g.sd.iter()
                    .map(|&t| {
                        let n = self.textures.keys().filter(|k| (**k >> 32) as u32 == t).count();
                        format!("{} ({n})", name(t))
                    })
                    .collect();
            log::warn!(
                target: "athanor::stream",
                "{} drawn without {} of its textures: {missing:08x?}; {} embedded, dictionaries and the textures loaded from them: [{}]",
                name(a),
                missing.len(),
                g.embedded.len(),
                sd.join(", ")
            );
            if self.untextured.len() >= MOST {
                break;
            }
        }
    }

    /// Loads every LOD of each drawable, or only the highest, as the option says. On a change
    /// the loaded models go, so they load again the new way.
    fn apply_drawable_lods(&mut self) {
        use std::sync::atomic::Ordering;
        let flag = &self.streamer.assets.all_lods;
        if flag.load(Ordering::Relaxed) == self.env.drawable_lods {
            return;
        }
        flag.store(self.env.drawable_lods, Ordering::Relaxed);
        let ready: Vec<u32> = self
            .models
            .iter()
            .filter(|(_, s)| matches!(s, ModelSlot::Ready(..)))
            .map(|(k, _)| *k)
            .collect();
        let mut dead = Vec::new();
        let p = (self.frame % 2) as usize;
        for k in ready {
            if let Some(ModelSlot::Ready(g, _)) = self.models.remove(&k) {
                self.model_bytes -= g.bytes;
                g.retire(&mut dead, &mut self.slot_grave[p]);
            }
        }
        self.graveyard[p].extend(dead);
    }

    /// The frame's draw items: what the streamer finds in the view, and car generators. CPU
    /// work only, so it runs while the GPU still draws the last frame; `record` uses the result
    /// when the camera has not changed since.
    ///
    /// The view is culled with a guard band (a slightly wider view from a little behind the
    /// camera), so the camera read again just before the frame is recorded, as late as
    /// possible, can still use these items when it has only turned or moved a little.
    pub fn prepare(&mut self, cam: &Camera, aspect: f32, fresh: bool) {
        if let Some((_, _, v, _, _)) = self.prepared.take() {
            self.spare = v;
        }
        let t = std::time::Instant::now();
        // The last walk's items again, while they are recent and the camera is well inside
        // the band they were culled with: it moves on until the frame is recorded.
        if !fresh
            && let Some(w) = &self.walked
            && w.aspect == aspect
            && w.at.elapsed() < WALK_FOR
            && within_guard(
                &w.cam,
                cam,
                Guard { turn: w.guard.turn * 0.6, back: w.guard.back * 0.6 },
            )
        {
            let mut items = std::mem::take(&mut self.spare);
            items.clear();
            items.extend_from_slice(&w.items);
            let (c, g) = (w.cam, w.guard);
            self.count_walk();
            self.prepared = Some((c, aspect, items, t.elapsed().as_secs_f32() * 1000., g));
            return;
        }
        let g = self.guard;
        let frustum = guard_frustum(cam, aspect, g);
        let items = self.gather_items(cam, aspect, &frustum, g.max_move(cam.fov_y));
        let mut keep = self.walked.take().map_or_else(Vec::new, |w| w.items);
        keep.clear();
        keep.extend_from_slice(&items);
        self.walked = Some(Walked { cam: *cam, aspect, guard: g, at: t, items: keep });
        self.prepared = Some((*cam, aspect, items, t.elapsed().as_secs_f32() * 1000., g));
    }

    /// Moves the traffic on and adds it to the frame's items.
    fn drive(&mut self, cam: &Camera, aspect: f32, dt: f32, items: &mut Vec<DrawItem>) {
        if !self.env.traffic || cam.projection != athanor_world::Projection::Perspective {
            self.traffic = None;
            return;
        }
        let tracing = self.rays.may_trace(&self.env);
        // The average of a still picture needs one.
        let still = tracing && self.env.tracing.denoiser == Denoiser::Accumulate;
        // What is just out of sight still casts its shadow into view, and shows in reflections.
        let reach = if tracing { self.env.tracing.range } else { 40. };
        let frustum = cam.frustum(aspect).with_reach(cam.position, reach);
        let t = self.traffic.get_or_insert_with(|| Traffic::new(&self.streamer.assets));
        t.update(&traffic::View {
            camera: cam.position,
            frustum: &cam.frustum(aspect),
            dt: if still { 0. } else { dt },
            hour: self.env.hour,
            density: self.env.traffic_density,
            areas: &self.streamer.paths,
            bounds: self.streamer.bounds.as_ref(),
        });
        let from = items.len();
        t.items(cam.position, &frustum, items);
        if items.len() > from {
            // One sorted run and a short tail: a merge.
            items.sort_by_key(draw_order);
        }
    }

    /// Adds what the last walk left out to the stream log's sums.
    fn count_walk(&mut self) {
        let st = &self.streamer.stats;
        self.slog.occluded += st.occluded as u64;
        self.slog.occluder_tris = self.slog.occluder_tris.max(st.occluder_tris);
        self.slog.interior_far += st.interior_far as u64;
        self.slog.unseen_rooms += st.unseen_rooms as u64;
    }

    fn gather_items(
        &mut self,
        cam: &Camera,
        aspect: f32,
        frustum: &athanor_world::Frustum,
        margin: f32,
    ) -> Vec<DrawItem> {
        let mut items = std::mem::take(&mut self.spare);
        items.clear();
        self.streamer.aspect = aspect;
        // Rays reach what the view does not: things out of sight around the camera, and behind
        // the occluders, still cast shadows and show in reflections.
        let tracing = self.rays.may_trace(&self.env);
        let reach = match tracing {
            true => self.env.tracing.range,
            false if self.weather.needs_shelter() => SHELTER_REACH,
            false => 0.,
        };
        let frustum = &frustum.with_reach(cam.position, reach);
        self.streamer.occlusion =
            self.env.occlusion && !tracing && std::env::var_os("ATHANOR_NO_OCCLUSION").is_none();
        self.streamer.occlusion_margin = margin;
        self.streamer.view_height = self.view_height;
        let mode = ItemKind::from_mode(self.selection_mode);
        self.streamer.want_water = self.env.water
            || self.helpers.water
            || matches!(
                mode,
                Some(ItemKind::WaterQuad | ItemKind::WaterCalming | ItemKind::WaterWave)
            );
        let traffic = self.env.traffic;
        self.streamer.want_paths = traffic || self.helpers.paths || mode == Some(ItemKind::Path);
        // At night and in the rain the traffic's lights show from afar.
        let far = traffic && (self.weather.dims() || traffic::lamps_on(self.env.hour));
        self.streamer.paths_reach = if far { NIGHT_PATHS } else { 1 };
        self.streamer.want_bounds = traffic;
        self.streamer.want_trains = self.helpers.trains || mode == Some(ItemKind::TrainTrack);
        self.streamer.want_popzones = self.helpers.pop_zones;
        self.streamer.want_heightmaps = self.helpers.heightmaps;
        self.streamer.want_watermap = self.helpers.watermaps;
        self.streamer.want_scenarios = mode == Some(ItemKind::Scenario);
        self.streamer.want_audio = mode == Some(ItemKind::Audio);
        if mode == Some(ItemKind::ArchetypeExtension) {
            self.streamer.request_archetype_extensions(cam.position, self.helpers.bounds_range);
        }
        let show_collision = self.helpers.collision || mode == Some(ItemKind::Collision);
        self.streamer.want_collision = show_collision;
        self.streamer.collision_range = self.helpers.collision_range;
        self.streamer.collision_layers = self.helpers.collision_layers;
        let show_nav = self.helpers.nav_meshes || mode == Some(ItemKind::NavMesh);
        self.streamer.want_navmeshes = show_nav;
        // CodeWalker counts its collision range slider in nav cells too.
        self.streamer.navmesh_range = (self.helpers.collision_range / 50.).round() as i32;
        // What is around the camera out of view, collected every third walk for loading ahead.
        self.walks += 1;
        self.streamer.want_prefetch = self.walks.is_multiple_of(3);
        self.streamer.update(cam, frustum, &mut items);
        // Hidden behind an occluder, not gone: their models and dictionaries stay loaded.
        self.streamer.occluded.sort_unstable();
        self.streamer.occluded.dedup();
        for a in &self.streamer.occluded {
            if let Some(ModelSlot::Ready(g, used)) = self.models.get_mut(a) {
                *used = self.frame;
                for t in &g.sd {
                    if let Some(TxdState::Loaded(u)) = self.txds.get_mut(t) {
                        u.used = self.frame;
                    }
                }
            }
        }
        self.count_walk();
        if self.env.car_generators {
            let from = items.len();
            self.streamer.car_generators(cam.position, 200. * self.env.detail_distance, &mut items);
            let mut k = from;
            while k < items.len() {
                let c = items[k].transform.transform_point(athanor_world::Vec3::ZERO);
                if frustum.sphere(c, items[k].radius) {
                    k += 1;
                } else {
                    items.swap_remove(k);
                }
            }
        }
        {
            use rayon::prelude::*;
            items.par_sort_unstable_by_key(draw_order);
        }
        items
    }

    /// Records this frame: uploads, the shadow map, then the world into `targets`, which the
    /// caller has cleared. Returns how many frames it made to show before this one.
    pub fn record(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        cam: &Camera,
        aspect: f32,
        targets: Targets<'_>,
    ) -> Result<u32> {
        let mut lent = None;
        let made = self.record_frame(device, list, cam, aspect, targets, &mut lent);
        // Kept after an error too: the frame before may still be tracing with them.
        if let Some(rays) = lent {
            self.rays = rays;
        }
        made
    }

    /// [`Self::record`], with the ray tracer left in `lent`.
    fn record_frame(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        cam: &Camera,
        aspect: f32,
        targets: Targets<'_>,
        lent: &mut Option<traced::Rays>,
    ) -> Result<u32> {
        self.frame += 1;
        let now = std::time::Instant::now();
        let mut elapsed = 0.;
        if let Some(last) = self.last_record.replace(now) {
            // Pauses (a minimised window) are left out of the average.
            let gap = (now - last).as_secs_f32();
            self.slog.worst_ms = self.slog.worst_ms.max(gap * 1000.);
            let dt = gap.min(0.25);
            elapsed = gap;
            self.frame_secs += (dt - self.frame_secs) * 0.05;
        }
        let parity = (self.frame % 2) as usize;
        // The frame two before this one has finished on the GPU (the caller waited for it), and
        // with it everything released while it was recorded, its staging memory and its
        // timestamps. The frame before may still be running.
        let dead = std::mem::take(&mut self.graveyard[parity]);
        if !dead.is_empty() {
            reap(dead);
        }
        for s in std::mem::take(&mut self.slot_grave[parity]) {
            self.heap.release(s);
        }
        let copies = std::mem::take(&mut self.uploads);
        self.graveyard[1 - parity].extend(copies);
        std::mem::swap(&mut self.staging, &mut self.staging_prev);
        self.staging.reset();
        let mut measured = None;
        if let Some(t) = self.timer.as_mut() {
            measured = t.collect(self.frame);
            // SAFETY: the caller's list is open.
            unsafe { t.mark(list, self.frame, 0) };
        }
        // The depth and opaque passes, and the grass after them, which their depth hides too.
        let depth_first =
            self.depth_first.next((self.frame % 2) as usize, measured.map(|s| s[2] + s[3] + s[4]));
        if self.white.is_none() {
            let slot = self.heap.alloc().expect("an empty heap has room");
            let px = [255u8; 4];
            let tex = upload_texture(
                device,
                list,
                &mut self.staging,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                1,
                1,
                &[SourceMip { row_pitch: 4, rows: 1, bytes: &px }],
            )?;
            texture_view(device, &self.heap, slot, &tex, DXGI_FORMAT_R8G8B8A8_UNORM, 1);
            self.solid_srv[slot as usize] = true;
            self.white = Some((tex, slot));
        }
        let white = self.white.as_ref().unwrap().1;
        let t0 = std::time::Instant::now();
        self.evict();
        self.apply_drawable_lods();
        self.rays.next_frame(device, &mut self.heap, &self.env, &mut self.models, &mut self.grass);
        crate::rt::alive(device, "starting ray tracing or DLSS")?;
        let uploaded = self.process_uploads(device, list);
        uploaded?;
        self.copies.submit().context("the frame's copies")?;
        // The water quads become one static mesh once water.xml has loaded, and again after
        // each edit and when Cayo Perico is switched on or off.
        let water_now = (self.streamer.water_version, self.streamer.filter.cayo_perico);
        if self.water_built != water_now
            && let Some(old) = self.water_mesh.take()
        {
            self.retire(old);
        }
        if self.water_mesh.is_none()
            && let Some(w) = self.streamer.water.clone()
        {
            self.water_built = water_now;
            let v: Vec<_> = w.surface(water_now.1).iter().flat_map(water_quad_triangles).collect();
            log::info!("water: {} quads, {} drawn", w.quads.len(), v.len() / 6);
            self.water_mesh = Some(self.line_mesh(device, list, &v)?);
        }
        let t1 = std::time::Instant::now();

        let taken = self.prepared.take();
        if let Some((c, a, ..)) = &taken
            && *a == aspect
        {
            self.guard.adapt(c, cam);
        }
        let (items_ms, prepared) = match taken {
            Some((c, a, items, ms, g)) if a == aspect && within_guard(&c, cam, g) => (ms, items),
            other => {
                if let Some((_, _, v, _, _)) = other {
                    self.spare = v;
                    self.slog.guard_miss += 1;
                }
                let t = std::time::Instant::now();
                let v = self.gather_items(cam, aspect, &cam.frustum(aspect), 0.);
                (t.elapsed().as_secs_f32() * 1000., v)
            }
        };
        let mut items = prepared;
        let mode = ItemKind::from_mode(self.selection_mode);
        let show_collision = self.helpers.collision || mode == Some(ItemKind::Collision);
        // Collision on its own: the map's draws are still gathered, so its models stay marked
        // used and come back at once, but none are recorded.
        let collision_only =
            show_collision && self.helpers.collision_view == athanor_settings::CollisionView::Only;
        let show_nav = self.helpers.nav_meshes || mode == Some(ItemKind::NavMesh);
        let wire = self.env.wireframe;
        let t2 = std::time::Instant::now();
        // While a model loads, what is loaded of its LOD tree stands in for it, as CodeWalker
        // waits for children to load: its nearest LOD parent that is ready, however far up, or,
        // for a parent whose children were on screen a moment ago, those children. Only the
        // parent just above used to be tried, and where that had been freed too, nothing
        // drew: a hole in the map until the model came.
        // A model that has loaded but whose own texture dictionaries have not waits too, as
        // CodeWalker counts a model loaded only with all its textures: the parent stays,
        // textured, instead of the child showing blank until its textures arrive; with no parent
        // ready it is drawn as it is. Its dictionaries are asked for here, since an item left out
        // of the draws asks for none.
        let mut early_txds: Vec<(f32, u32)> = Vec::new();
        let mut early_models: Vec<(f32, u32)> = Vec::new();
        if self.env.wait_for_children {
            #[derive(Clone, Copy, PartialEq)]
            enum Has {
                All,
                NoModel,
                NoTextures,
            }
            let frame = self.frame;
            let mut p = Parents {
                streamer: &self.streamer,
                models: &mut self.models,
                txds: &mut self.txds,
                want_models: &mut early_models,
                want_txds: &mut early_txds,
                frame,
                lod_scale: self.streamer.lod_scale,
            };
            let mut found: HashMap<EntityRef, Option<(EntityRef, EntityRef)>> = HashMap::default();
            let mut stand_in: Vec<EntityRef> = Vec::new();
            // Stand-ins from further up, each with the child of theirs that is missing.
            let mut far: Vec<(EntityRef, EntityRef)> = Vec::new();
            // Items come sorted by archetype, nearest first: each is looked up once.
            let mut run = None;
            items.retain(|it| {
                let near = it.near_distance();
                let has = match run {
                    Some((a, has)) if a == it.archetype => has,
                    _ => {
                        let has = match p.models.get_mut(&it.archetype) {
                            None | Some(ModelSlot::Requested) => Has::NoModel,
                            Some(ModelSlot::Missing) => Has::All,
                            Some(ModelSlot::Ready(g, used)) => {
                                // Kept while it waits, so it is not freed before it shows.
                                *used = frame;
                                let mut has = Has::All;
                                for &t in &g.sd {
                                    match p.txds.get_mut(&t) {
                                        Some(TxdState::Loaded(u)) => touch(u, frame, near),
                                        Some(TxdState::Requested(_)) => has = Has::NoTextures,
                                        None => {
                                            has = Has::NoTextures;
                                            p.want_txds.push((near, t));
                                        }
                                    }
                                }
                                has
                            }
                        };
                        run = Some((it.archetype, has));
                        has
                    }
                };
                if has == Has::All {
                    return true;
                }
                if has == Has::NoModel {
                    let (kids, all) = p.children(it.entity);
                    if all {
                        stand_in.extend(kids);
                        return true;
                    }
                    match it.parent.and_then(|r| p.stand_in(&mut found, r, near)) {
                        Some((r, under)) if r == under => stand_in.push(r),
                        Some(f) => {
                            far.push(f);
                            stand_in.extend(kids);
                        }
                        None => stand_in.extend(kids),
                    }
                    return true;
                }
                match it.parent.and_then(|r| p.stand_in(&mut found, r, near)) {
                    Some((r, under)) if r == under => {
                        stand_in.push(r);
                        false
                    }
                    _ => true,
                }
            });
            // One from further up covers a whole block: only where a good part of the block is
            // missing, or its coarse shapes would cut through the buildings that are there.
            far.sort_unstable();
            far.dedup();
            for of in far.chunk_by(|a, b| a.0 == b.0) {
                let r = of[0].0;
                if p.streamer.entity(r).is_some_and(|e| of.len() * 6 >= e.num_children as usize) {
                    stand_in.push(r);
                }
            }
            // The parents of what is drawn are kept, and asked for when missing, though they are
            // not drawn: they are what shows when the camera backs away or a child is freed.
            // Not being drawn, they were the first to be freed.
            if frame.is_multiple_of(8) {
                let mut seen: athanor_game::HashSet<EntityRef> = Default::default();
                let mut last = None;
                for it in &items {
                    if it.parent.is_none() || it.parent == last {
                        continue;
                    }
                    last = it.parent;
                    let mut at = it.parent;
                    for _ in 0..MAX_LOD_CLIMB {
                        let Some(r) = at.filter(|&r| seen.insert(r)) else { break };
                        p.ready(r, it.near_distance());
                        at = p.streamer.lod_parent(r);
                    }
                }
            }
            if !stand_in.is_empty() {
                stand_in.sort_unstable();
                stand_in.dedup();
                items.extend(
                    stand_in.into_iter().filter_map(|r| self.streamer.draw_item(r, cam.position)),
                );
                // One sorted run and a short tail: a merge.
                items.sort_by_key(draw_order);
            }
        }

        self.drive(cam, aspect, elapsed, &mut items);

        if let Some(rx) = &self.timecycle_rx
            && let Ok((tc, hats)) = rx.try_recv()
        {
            self.timecycle = tc.map(|t| std::sync::Arc::new(std::sync::RwLock::new(t)));
            self.apply_project_timecycles();
            self.cloud_hats = hats;
            self.timecycle_rx = None;
        }
        self.active_modifiers.clear();
        if self.streamer.camera_timecycle != 0 {
            self.active_modifiers.push((self.streamer.camera_timecycle, 1.));
        }
        if self.env.timecycle_zones {
            self.streamer.timecycle_zones(cam.position, self.env.hour, &mut self.active_modifiers);
        }
        if let Some((h, s)) = self.env.timecycle_preview {
            self.active_modifiers.push((h, s));
        }
        // The modifiers lighting the frame, logged when they change: what darkens or tints a
        // place shows here by name and file.
        if self.active_modifiers.iter().map(|m| m.0).ne(self.logged_modifiers.iter().copied()) {
            self.logged_modifiers.clear();
            self.logged_modifiers.extend(self.active_modifiers.iter().map(|m| m.0));
            if let Some(tc) = &self.timecycle {
                let tc = tc.read().unwrap_or_else(|e| e.into_inner());
                let names: Vec<String> = self
                    .active_modifiers
                    .iter()
                    .map(|&(h, s)| match tc.modifier_source(h) {
                        Some((n, src)) => format!("{n} {s:.2} ({src})"),
                        None => format!("{h:08x} {s:.2} (not found)"),
                    })
                    .collect();
                log::info!(target: "athanor::timecycle", "modifiers at the camera: [{}]", names.join(", "));
            }
        }
        if let Some(tc) = &self.timecycle
            && tc.read().unwrap_or_else(|e| e.into_inner()).game_hue != self.env.game_light_hue
        {
            tc.write().unwrap_or_else(|e| e.into_inner()).game_hue = self.env.game_light_hue;
        }
        self.lighting = match &self.timecycle {
            Some(tc) => tc.read().unwrap_or_else(|e| e.into_inner()).lighting_with(
                self.env.hour,
                &self.env.weather,
                &self.env.region,
                self.env.hdr,
                &self.active_modifiers,
            ),
            None => Lighting::fallback(),
        };
        let mut fc = frame_constants(cam, aspect, &self.lighting, &self.env);
        // Seconds, for the water's swell.
        fc.opts[1] = (self.frame % 216_000) as f32 / 60.;
        let uv_t = if self.env.texture_animation {
            self.anim_start.elapsed().as_secs_f64()
        } else {
            f64::NAN
        };
        UV_TIME.store(uv_t.to_bits(), std::sync::atomic::Ordering::Relaxed);
        fc.wind = wind_vector(fc.opts[1]);
        let brings = match &self.timecycle {
            Some(tc) => tc.read().unwrap_or_else(|e| e.into_inner()).storm(&self.env.weather),
            None => Default::default(),
        };
        // Only in the lit view: the others show the map's own data.
        let mut effects = self.env.weather_effects;
        effects.on &= self.env.render_mode == 0
            && !wire
            && !collision_only
            && cam.projection == athanor_world::Projection::Perspective;
        let still = self.env.renderer == Renderer::PathTraced
            && self.env.tracing.denoiser == Denoiser::Accumulate;
        self.weather.advance(brings, &effects, still, cam, &mut fc);
        fc.rain_dir[3] = 1. / targets.height as f32;
        // ATHANOR_RENDER_SCALE overrides the option, for comparing frame times at a glance.
        let scale = std::env::var("ATHANOR_RENDER_SCALE")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(self.env.render_scale)
            .clamp(0.25, 2.);
        // Out of the way of the borrows below until the frame is recorded.
        let rays = lent.insert(std::mem::take(&mut self.rays));
        rays.follow(self.traffic.as_ref().map_or_else(Vec::new, |t| {
            t.movers(cam.position, &cam.frustum(aspect), 200., crate::rt::MOST_MOVERS)
        }));
        let plan = rays.plan(
            list,
            &self.env,
            (targets.width, targets.height),
            scale,
            cam.projection == athanor_world::Projection::Perspective && !collision_only,
            self.samples,
            self.frame,
        );
        crate::rt::alive(device, "preparing DLSS")?;
        let tracing = rays.may_trace(&self.env);
        if plan.scale {
            fc.vp = shifted_view(&fc.vp, plan.shift, plan.render);
        }
        // Shadows from the sun or moon while it is clear of the horizon; rays cast their own.
        let shadows = !plan.trace
            && self.env.shadows
            && self.env.render_mode == 0
            && self.lighting.light_dir.z > 0.05;
        let sheltered = self.weather.needs_shelter();
        let to_light = self.lighting.light_dir.normalize();
        let to_cloud = Vec3::new(-fc.rain_dir[0], -fc.rain_dir[1], -fc.rain_dir[2]);
        let towards: [Vec3; VIEWS] =
            std::array::from_fn(|k| if k == SHELTER { to_cloud } else { to_light });
        let mut light_vp: [_; VIEWS] = std::array::from_fn(|k| {
            let size = if k == SHELTER { SHELTER_SIZE } else { CASCADE_SIZE };
            light_view_projection(cam, towards[k], REACH[k], size)
        });
        // Which cascades draw again. The world is static, so a cascade's map and matrix hold
        // from frame to frame until the view, the light or what is loaded changes, and then for
        // a few frames more: at most one that is merely due draws a frame, the longest overdue.
        let scene = if shadows || sheltered { scene_mark(&items, self.arrivals) } else { 0 };
        let mut redraw: [bool; VIEWS] =
            std::array::from_fn(|k| if k == SHELTER { sheltered } else { shadows });
        if shadows
            && self.shadow.as_ref().is_some_and(|s| s.readable)
            && self.shadow_frame + 1 == self.frame
        {
            let state: [Redraw; SHELTER] = std::array::from_fn(|k| {
                let centre = cascade_centre(cam, CASCADES[k]);
                let moving = self.traffic.as_ref().filter(|_| k < DRIVEN);
                let state = self.cascades[k].redraw(k, self.frame, centre, to_light, scene);
                if moving.is_some_and(|t| t.moves_near(centre, CASCADES[k])) {
                    return Redraw::Now;
                }
                state
            });
            let due = (0..CASCADES.len())
                .filter_map(|k| match state[k] {
                    Redraw::Due(late) => Some((late, k)),
                    _ => None,
                })
                .max()
                .map(|(_, k)| k);
            for k in 0..CASCADES.len() {
                redraw[k] = state[k] == Redraw::Now || due == Some(k);
                if !redraw[k] {
                    light_vp[k] = self.cascades[k].vp;
                }
            }
        }
        if sheltered
            && self.weather.shelter.as_ref().is_some_and(|s| s.readable)
            && self.shelter_frame + 1 == self.frame
        {
            let centre = cascade_centre(cam, SHELTER_RADIUS);
            let last = &self.cascades[SHELTER];
            // The wind turns the rain a little all the time: by less than shows, mostly.
            if last.redraw(SHELTER, self.frame, centre, to_cloud, scene) == Redraw::No {
                redraw[SHELTER] = false;
                light_vp[SHELTER] = last.vp;
            }
        }
        if sheltered {
            if self.weather.shelter.is_none() {
                self.weather.shelter = Some(ShadowMap::new(device, &mut self.heap, SHELTER_SIZE)?);
            }
            let srv = self.weather.shelter.as_ref().map_or(0, |s| s.srv);
            // About 12 cm, over the same range.
            fc.shelter = [srv as f32, 1., 0.00004, SHELTER_SIZE as f32];
            fc.shelter_vp = light_vp[SHELTER].0;
        }
        if shadows {
            if self.shadow.is_none() {
                self.shadow = Some(ShadowMap::new(device, &mut self.heap, SHADOW_SIZE)?);
            }
            fc.light_vp = std::array::from_fn(|k| light_vp[k].0);
            // About 20 cm of depth over the 3 km range, beside the rasterizer bias.
            fc.shadow = [1., 1. / SHADOW_SIZE as f32, 0.00007, CASCADES.len() as f32];
        }
        let (lights, lamps) = if self.env.hd_lights && self.env.render_mode == 0 {
            self.gather_lights(&mut items, cam.position, plan.trace)
        } else {
            Default::default()
        };
        fc.opts[2] = lights.len().max(lamps.len()) as f32;
        let cb_va = self.frame_buffer(device, &fc)?;
        // The rasterizer's picture is scaled after it is drawn; the tracer's comes scaled.
        let (sw, sh) = if plan.trace { plan.out } else { plan.render };
        let (scene_rtv, scene_dsv) = self
            .post
            .scene_target(
                device,
                &mut self.heap,
                sw,
                sh,
                self.samples,
                &mut self.graveyard[parity],
                &mut self.slot_grave[parity],
            )
            .with_context(|| format!("the scene targets ({} samples)", self.samples))?;
        self.post.begin(list);
        let lights_va = if lights.is_empty() {
            cb_va
        } else {
            let bytes = std::mem::size_of_val(lights.as_slice());
            light_grid(&lights, cam.position, &mut self.light_grid);
            let grid = std::mem::size_of_val(self.light_grid.as_slice());
            let (buf, off, dst) = self.staging.alloc(device, (grid + bytes) as u64, 256)?;
            // SAFETY: `GpuLight` and the grid's masks are plain floats and words.
            unsafe {
                dst[..grid].copy_from_slice(std::slice::from_raw_parts(
                    self.light_grid.as_ptr().cast::<u8>(),
                    grid,
                ));
                dst[grid..].copy_from_slice(std::slice::from_raw_parts(
                    lights.as_ptr().cast::<u8>(),
                    bytes,
                ));
            }
            // SAFETY: a query on a live buffer.
            unsafe { buf.GetGPUVirtualAddress() + off }
        };
        // Every item's rows, highlight, tint row and light mask, for instanced draws.
        let instances_va = if items.is_empty() {
            None
        } else {
            let bytes = (items.len() * std::mem::size_of::<GpuInstance>()) as u64;
            let marks = self.marks();
            let (buf, off, dst) = self.staging.alloc(device, bytes, 256)?;
            for (it, out) in items
                .iter()
                .zip(dst.as_chunks_mut::<{ std::mem::size_of::<GpuInstance>() }>().0.iter_mut())
            {
                let w = &it.transform.0;
                let inst = GpuInstance {
                    rows: [w[0], w[1], w[2]],
                    sel: [marks.of(it.entity), it.tint as f32, it.interior as u32 as f32, 0.],
                    lights: it.lights,
                };
                // SAFETY: `GpuInstance` is plain floats and words, exactly the chunk's size.
                out.copy_from_slice(unsafe {
                    std::slice::from_raw_parts(
                        (&raw const inst).cast::<u8>(),
                        std::mem::size_of::<GpuInstance>(),
                    )
                });
            }
            // SAFETY: a query on a live buffer.
            Some(unsafe { buf.GetGPUVirtualAddress() + off })
        };
        let shadow_cb = if shadows || sheltered {
            let mut cbs = [0u64; VIEWS];
            for (k, cb) in cbs.iter_mut().enumerate().filter(|(k, _)| redraw[*k]) {
                let mut sc = fc;
                sc.vp = light_vp[k].0;
                sc.cam = [cam.position.x, cam.position.y, cam.position.z, 0.];
                *cb = self.frame_buffer(device, &sc)?;
            }
            Some(cbs)
        } else {
            None
        };

        // SAFETY: recording on the render thread; every resource used is owned by `self` and
        // outlives the frame, which the caller waits for before the next one.
        unsafe {
            list.SetDescriptorHeaps(&[Some(self.heap.heap.clone())]);
            list.SetGraphicsRootSignature(&self.pass.root);
            list.SetGraphicsRootConstantBufferView(1, cb_va);
            list.SetGraphicsRootDescriptorTable(4, self.heap.gpu(white));
            list.SetGraphicsRootDescriptorTable(5, self.heap.gpu(white));
            list.SetGraphicsRootDescriptorTable(6, self.heap.gpu(0));
            list.SetGraphicsRootShaderResourceView(7, lights_va);
            list.SetGraphicsRootShaderResourceView(8, instances_va.unwrap_or(cb_va));
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }

        let mut draws = 0usize;
        let mut blended: Vec<(usize, usize)> = Vec::new();
        // Water drawables: item, part, and whether it is foam, which draws over the surface.
        let mut waters: Vec<(usize, usize, bool)> = Vec::new();
        let water_shading = self.env.render_mode == 0;
        let mut cables: Vec<(usize, usize)> = Vec::new();
        let mut want_models = Vec::new();
        let mut want_txds: Vec<(f32, u32)> = Vec::new();
        let fwd = cam.forward();
        let frame = self.frame;
        let selected = self.marks();
        // Radians a pixel of the scene, for picking meshes' versions; 0, in parallel
        // projections and wireframe, draws every mesh as it is. ATHANOR_FULL_MESHES does so too,
        // for comparing.
        let pixel = if cam.projection == athanor_world::Projection::Perspective
            && !wire
            && std::env::var_os("ATHANOR_FULL_MESHES").is_none()
        {
            // DLSS brings out detail finer than the pixels it is given.
            2. * (cam.fov_y * 0.5).tan() / plan.out.1 as f32
        } else {
            0.
        };
        // The resident dictionaries load once, up front.
        for t in RESIDENT {
            if !self.txds.contains_key(&t) {
                want_txds.push((-1., t));
            }
        }
        want_txds.append(&mut early_txds);
        want_models.append(&mut early_models);
        let mut lookup = TexLookup {
            textures: &self.textures,
            txds: &mut self.txds,
            globals: &self.globals,
            want: &mut want_txds,
            frame,
            hd: self.hd_textures,
        };

        // Shadow casters per redrawn cascade: opaque and alpha-tested parts, instanced by runs
        // of the same archetype and mesh as the main pass is.
        let t_shadow = std::time::Instant::now();
        let mut shadow_lists = std::mem::take(&mut self.shadow_spare);
        shadow_lists.resize_with(VIEWS, Vec::new);
        for l in &mut shadow_lists {
            l.clear();
        }
        if shadow_cb.is_some() {
            for (k, &radius) in REACH.iter().enumerate() {
                if !redraw[k] {
                    continue;
                }
                // Only casters whose bounds reach the cascade's square, seen from the light.
                let lvp = &light_vp[k];
                // Casters under three texels of the cascade leave no shadow worth its draws.
                let above = k == SHELTER;
                let texel = 2. * radius / if above { SHELTER_SIZE } else { CASCADE_SIZE } as f32;
                let smallest = 3. * texel;
                let casts = |it: &DrawItem| {
                    // Kept for many frames, the far ones would hold where vehicles were.
                    let gone = k >= DRIVEN && traffic::owns(it.entity);
                    // An interior casts no shadow, but its roof keeps the rain out.
                    let counts = it.casts_shadow || (above && it.radius > 2.);
                    if it.radius < smallest || !counts || gone {
                        return false;
                    }
                    let t = &it.transform.0;
                    let c =
                        lvp.transform_point(athanor_world::Vec3::new(t[0][3], t[1][3], t[2][3]));
                    let r = 1. + 2. * it.radius / radius;
                    c.x.abs() <= r && c.y.abs() <= r
                };
                let out = &mut shadow_lists[k];
                // The solid casters draw first, the alpha-tested ones after.
                let mut tested: Vec<ShadowDraw> = Vec::new();
                let mut next = 0;
                while next < items.len() {
                    let ii = next;
                    let it = &items[ii];
                    next += 1;
                    if !casts(it) {
                        continue;
                    }
                    let Some(ModelSlot::Ready(g, _)) = self.models.get(&it.archetype) else {
                        continue;
                    };
                    let Some(mesh) = g.mesh_for(it.distance) else { continue };
                    if instances_va.is_some() {
                        while next < items.len()
                            && items[next].archetype == it.archetype
                            && g.mesh_for(items[next].distance)
                                .is_some_and(|m| std::ptr::eq(m, mesh))
                            && casts(&items[next])
                        {
                            next += 1;
                        }
                    }
                    // As coarse as a texel of the cascade hides, one version for the whole run:
                    // its first, whose scale the rest nearly always share.
                    let detail = mesh.detail(texel, it.transform.max_scale());
                    let count = (next - ii) as u32;
                    // One past the run's first instance; 0 draws the constants' rows alone.
                    let base = if count > 1 { ii as u32 + 1 } else { 0 };
                    let mut consts = draw_constants(it, Marks::default()).map(f32::to_bits);
                    consts[23] = base;
                    let near = it.near_distance();
                    for (pi, p) in mesh.parts.iter().enumerate() {
                        if p.blend == Blend::Alpha || p.cable {
                            continue;
                        }
                        let (first_index, index_count) = mesh.range(pi, detail);
                        if index_count == 0 {
                            continue;
                        }
                        let srv = p
                            .diffuse
                            .and_then(|d| lookup.resolve(g, it.archetype, d, near))
                            .unwrap_or(white);
                        let solid = self.solid_srv[srv as usize];
                        let to = if solid { &mut *out } else { &mut tested };
                        to.push(ShadowDraw {
                            vbv: mesh.vbv,
                            ibv: mesh.ibv,
                            consts,
                            tex: (!solid).then(|| self.heap.gpu(srv)),
                            index_count,
                            count,
                            first_index,
                            base_vertex: p.base_vertex as i32,
                        });
                    }
                }
                out.append(&mut tested);
            }
        }
        let shadow_draws: usize = shadow_lists.iter().map(Vec::len).sum();
        let shadow_ms = t_shadow.elapsed().as_secs_f32() * 1000.;

        // The opaque and alpha-tested draws are resolved here (texture lookups, constants), then
        // recorded with the shadow draws: on this thread when there are few, otherwise split
        // into bundles that worker threads record side by side.
        let t_main = std::time::Instant::now();
        let mut main = std::mem::take(&mut self.main_spare);
        main.clear();
        // First, on this thread, the runs: items are sorted by archetype, then distance; a run
        // of the same archetype drawing the same mesh with the same texture detail is one
        // instanced draw a part. Models and dictionaries are marked used here.
        let mut runs: Vec<(u32, u32, Detail)> = Vec::new();
        {
            let mut next = 0;
            while next < items.len() {
                let ii = next;
                let it = &items[ii];
                next += 1;
                let g = match self.models.get_mut(&it.archetype) {
                    Some(ModelSlot::Ready(g, used)) => {
                        *used = frame;
                        g.near = it.near_distance();
                        &*g
                    }
                    Some(_) => continue,
                    None => {
                        want_models.push((load_priority(it, cam.position, fwd), it.archetype));
                        continue;
                    }
                };
                let Some(mesh) = g.mesh_for(it.distance) else { continue };
                let hd = |it: &DrawItem| self.hd_textures && it.near_distance() <= g.hd_dist;
                let sharp = hd(it);
                let level =
                    |it: &DrawItem| mesh.detail(view_error(it, pixel), it.transform.max_scale());
                let detail = level(it);
                if instances_va.is_some() {
                    while next < items.len()
                        && items[next].archetype == it.archetype
                        && g.mesh_for(items[next].distance).is_some_and(|m| std::ptr::eq(m, mesh))
                        && hd(&items[next]) == sharp
                        && level(&items[next]) == detail
                    {
                        next += 1;
                    }
                }
                let near = it.near_distance();
                lookup.touch_all(&g.sd, near);
                if sharp {
                    lookup.touch_all(&g.hd, near);
                }
                runs.push((ii as u32, next as u32, detail));
            }
        }
        let reach = if tracing { self.env.tracing.range } else { 0. };
        let frustum = cam.frustum(aspect).with_reach(cam.position, reach);
        let mut want_grass: Vec<GrassWanted> = Vec::new();
        let grass_on = self.env.grass
            && self.streamer.filter.max_lod.is_none()
            && !(plan.trace && !self.env.tracing.grass);
        let (grass, blades) = if grass_on {
            grass_in_view(
                &self.streamer,
                &mut self.models,
                &mut self.grass,
                &self.grass_asked,
                cam,
                &frustum,
                self.env.detail_distance,
                frame,
                &mut want_models,
                &mut want_grass,
            )
        } else {
            Default::default()
        };
        // graphics.ytd loads once, up front, as the resident dictionaries do.
        let water_maps = if water_shading {
            WATER_TEXTURES.map(|h| lookup.find(GRAPHICS, h, -1.).unwrap_or(NO_TEXTURE))
        } else {
            [NO_TEXTURE; 3]
        };
        let mut traced = None;
        if tracing {
            let ro = TexRead {
                textures: lookup.textures,
                txds: &*lookup.txds,
                globals: lookup.globals,
                hd: lookup.hd,
            };
            let what = Scene {
                device,
                cam,
                aspect,
                env: &self.env,
                items: &items,
                runs: &runs,
                grass: &grass,
                blades: &blades,
                water: self.water_mesh.as_ref(),
                white,
                solid: &self.solid_srv,
                frame,
            };
            rays.build(list, &mut self.heap, &what, &mut self.models, &mut self.grass, ro)?;
            crate::rt::alive(device, "building the ray tracing structures")?;
            if plan.trace {
                // Made for no lamps too: the shader looks whenever either renderer has some.
                let range = self.env.tracing.lamp_range;
                lamps::lamp_grids(&lamps, cam.position, range, &mut self.lamp_grids);
                // SAFETY: the grids and `GpuLight` are plain words and floats.
                let lit: [&[u8]; 2] = unsafe { [plain(&self.lamp_grids), plain(&lamps)] };
                let mark = if self.env.tracing.denoiser == Denoiser::Accumulate {
                    let moved = self.traffic.as_ref().map_or(0, |t| t.stands() as u64);
                    let scene = scene_mark(&items, self.arrivals) ^ moved << 32;
                    still_mark(&fc, &self.env.tracing, selected, scene)
                } else {
                    0
                };
                let mut want = Vec::new();
                traced = Some(
                    rays.trace(
                        list,
                        &mut self.heap,
                        &mut self.staging,
                        &what,
                        &plan,
                        &self.models,
                        &self.grass,
                        ro,
                        selected,
                        (cb_va, lit, water_maps, mark),
                        &mut cables,
                        &mut want,
                    )
                    .context("the path traced frame")?,
                );
                crate::rt::alive(device, "tracing the frame")?;
                lookup.want.extend(want);
            }
            // SAFETY: the list is open; what the ray tracer bound is replaced.
            unsafe {
                list.SetDescriptorHeaps(&[Some(self.heap.heap.clone())]);
                self.pass.bind(
                    list,
                    &self.heap,
                    [cb_va, lights_va, instances_va.unwrap_or(cb_va)],
                    [white; 2],
                );
            }
        }
        // Then the draws, their textures and constants resolved, across cores: with 25,000
        // items this was 15 ms on one thread. Lookups here only read; dictionaries found
        // missing are collected and asked for after.
        if !plan.trace {
            use rayon::prelude::*;
            let ro = TexRead {
                textures: lookup.textures,
                txds: &*lookup.txds,
                globals: lookup.globals,
                hd: lookup.hd,
            };
            let solid_srv = &self.solid_srv[..];
            let screen = (sw * sh) as f32;
            let depth_first = depth_first && pixel > 0.;
            let single = self.samples == 1;
            let models = &self.models;
            let items = &items[..];
            let (gbase, gstep) = {
                let a = self.heap.gpu(0).ptr;
                (a, self.heap.gpu(1).ptr - a)
            };
            let gpu = |i: u32| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gbase + i as u64 * gstep };
            type Out = (
                Vec<MainDraw>,
                Vec<(usize, usize)>,
                Vec<(usize, usize, bool)>,
                Vec<(usize, usize)>,
                Vec<(f32, u32)>,
            );
            let parts: Vec<Out> = runs
                .par_chunks(128)
                .map(|chunk| {
                    let mut out: Out = Default::default();
                    let (m_out, c_out, w_out, b_out, want) = &mut out;
                    for &(ii, next, detail) in chunk {
                        let (ii, next) = (ii as usize, next as usize);
                        let it = &items[ii];
                        let Some(ModelSlot::Ready(g, _)) = models.get(&it.archetype) else {
                            continue;
                        };
                        let Some(mesh) = g.mesh_for(it.distance) else { continue };
                        let run = ii..next;
                        let count = run.len() as u32;
                        // One past the run's first instance, for the vertex shader; 0 draws
                        // `dc` alone.
                        let base = if count > 1 { ii as u32 + 1 } else { 0 };
                        let dc = draw_constants(it, selected).map(f32::to_bits);
                        let run_dist =
                            items[run.clone()].iter().fold(f32::MAX, |m, i| m.min(i.distance));
                        let near = it.near_distance();
                        // The pixels its nearest instance may cover, from its bounding sphere.
                        let covers = if depth_first {
                            let r = it.radius
                                / (run_dist - it.radius).max(it.radius * 0.5).max(0.01)
                                / pixel;
                            (std::f32::consts::PI * r * r).min(screen)
                        } else {
                            0.
                        };
                        let mut res = |d: TexRef| ro.resolve(g, d, near, want);
                        for (pi, p) in mesh.parts.iter().enumerate() {
                            if p.cable {
                                c_out.extend(run.clone().map(|k| (k, pi)));
                                continue;
                            }
                            if p.water != Water::None && water_shading {
                                let foam = p.water != Water::Surface;
                                w_out.extend(run.clone().map(|k| (k, pi, foam)));
                                continue;
                            }
                            if p.blend == Blend::Alpha {
                                b_out.extend(run.clone().map(|k| (k, pi)));
                                continue;
                            }
                            let (first_index, index_count) = mesh.range(pi, detail);
                            if index_count == 0 {
                                continue;
                            }
                            let srv = p.diffuse.and_then(&mut res).unwrap_or(white);
                            let nrm = p.normal.and_then(&mut res);
                            let spc = p.spec.and_then(&mut res);
                            let mut consts = dc;
                            if let Some(tw) = tint_words(p, it, &mut res) {
                                consts[TINT_WORD as usize..][..4].copy_from_slice(&tw);
                            }
                            if let Some(ew) = extra_words(p, &mut res) {
                                consts[EXTRA_WORD as usize..][..8].copy_from_slice(&ew);
                            }
                            if p.terrain != TerrainBlend::None {
                                let tw = terrain_words(p, &mut res);
                                consts[TERRAIN_WORD as usize..][..12].copy_from_slice(&tw);
                            } else if let Some(uw) = uv_words(g, p) {
                                consts[TERRAIN_WORD as usize..][..12].copy_from_slice(&uw);
                            }
                            let flag = |b: bool| if b { 1f32.to_bits() } else { 0 };
                            consts[12] = flag(p.emissive);
                            consts[13] = flag(p.billboard);
                            consts[14] = flag(p.wind);
                            let mut mw =
                                material_words(p, nrm.is_some(), spc.is_some()).map(f32::to_bits);
                            mw[7] = base;
                            consts[16..24].copy_from_slice(&mw);
                            // Terrain is never alpha tested; a second texture's alpha counts too.
                            let solid = p.terrain != TerrainBlend::None
                                || (solid_srv[srv as usize] && p.diffuse2.is_none());
                            m_out.push(MainDraw {
                                kind: if solid { 0 } else { 1 + (p.blend == Blend::Cutout) as u8 },
                                first: (solid || single)
                                    && covers * 3. > index_count as f32 * DEPTH_FIRST_PIXELS,
                                dist: run_dist,
                                vbv: mesh.vbv,
                                ibv: mesh.ibv,
                                consts,
                                tex: [
                                    gpu(srv),
                                    gpu(nrm.unwrap_or(white)),
                                    gpu(spc.unwrap_or(white)),
                                ],
                                index_count,
                                count,
                                first_index,
                                base_vertex: p.base_vertex as i32,
                            });
                        }
                    }
                    out
                })
                .collect();
            for (m, c, w, b, want) in parts {
                main.extend(m);
                cables.extend(c);
                waters.extend(w);
                blended.extend(b);
                lookup.want.extend(want);
            }
        }
        if collision_only {
            main.clear();
            blended.clear();
            waters.clear();
        }
        // Front to back, solid before opaque before alpha tested: items come sorted by archetype, which put
        // far buildings before the near ones hiding them and shaded every hidden pixel. Near
        // first lets the depth test reject them before the pixel shader runs. The sort is stable
        // so a mesh's parts stay together and share their buffer bindings.
        // Sorted as packed keys (kind, distance bits, index), then gathered once: the
        // draws are a few hundred bytes each, too big to move around in a comparison sort.
        if main.len() > 1 && main.len() < (1 << 31) {
            let mut keys: Vec<u64> = main
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    ((d.kind as u64) << 62) | ((d.dist.max(0.).to_bits() as u64) << 31) | i as u64
                })
                .collect();
            keys.sort_unstable();
            let sorted: Vec<MainDraw> =
                keys.iter().map(|k| main[(k & 0x7fff_ffff) as usize]).collect();
            main = sorted;
        }
        draws += main.len() + shadow_draws;
        let main_ms = t_main.elapsed().as_secs_f32() * 1000.;

        let t_bundle = std::time::Instant::now();
        let psos = [
            self.pass.solid_opaque.get(wire).clone(),
            self.pass.opaque.get(wire).clone(),
            self.pass.cutout.get(wire).clone(),
        ];
        let first_draws = main.iter().filter(|d| d.first).count();
        self.perf.depth_draws += first_draws;
        let shadow_srv = match (&self.shadow, shadows) {
            (Some(sm), true) => sm.srv,
            _ => white,
        };
        let parallel = main.len() + shadow_draws >= BUNDLE_MIN_DRAWS;
        // Each job is a slice of one pass's draws.
        let mut jobs: Vec<(Job, std::ops::Range<usize>)> = Vec::new();
        if parallel {
            let workers = bundle_workers();
            let chunk = (main.len() + shadow_draws).div_ceil(workers).max(BUNDLE_MIN_DRAWS / 2);
            let mut split = |job: Job, n: usize| {
                let mut at = 0;
                while at < n {
                    let to = (at + chunk).min(n);
                    jobs.push((job, at..to));
                    at = to;
                }
            };
            for (k, l) in shadow_lists.iter().enumerate() {
                split(Job::Cascade(k), l.len());
            }
            if first_draws > 0 {
                split(Job::DepthFirst, main.len());
            }
            split(Job::Main, main.len());
            let bundles = &mut self.bundles[parity];
            while bundles.len() < jobs.len() {
                bundles.push(Bundle::new(device)?);
            }
            let roots = BundleRoots {
                heap: self.heap.heap.clone(),
                root: self.pass.root.clone(),
                cb: cb_va,
                shadow: self.heap.gpu(shadow_srv),
                textures: self.heap.gpu(0),
                lights: lights_va,
                instances: instances_va.unwrap_or(cb_va),
            };
            let ctx = BundleJobs {
                roots,
                white: self.heap.gpu(white),
                shadow_cb: shadow_cb.unwrap_or([cb_va; VIEWS]),
                shadow_psos: self.pass.shadow.clone(),
                psos: psos.clone(),
                depth_psos: self.pass.depth_first.clone(),
                shadows: &shadow_lists,
                main: &main,
                jobs: &jobs,
                bundles: &bundles[..jobs.len()],
                next: std::sync::atomic::AtomicUsize::new(0),
            };
            let shared = SyncRef(&ctx);
            let threads = workers.min(jobs.len());
            // On the pool's standing threads: starting a dozen each frame took as long as they
            // then recorded for.
            let results: Vec<Result<()>> = {
                use rayon::prelude::*;
                let shared = &shared;
                (0..threads).into_par_iter().with_max_len(1).map(|_| shared.0.run()).collect()
            };
            for r in results {
                r?;
            }
        }

        // The shadow map, seen from the light, a quarter per cascade, and the map from above.
        if let Some(scb) = shadow_cb {
            if let Some(t) = self.timer.as_ref() {
                // SAFETY: the list is open.
                unsafe { t.mark(list, self.frame, 1) };
            }
            let views = [(&mut self.shadow, shadows, 0..SHELTER)].into_iter().chain([(
                &mut self.weather.shelter,
                sheltered,
                SHELTER..VIEWS,
            )]);
            // SAFETY: recording on the render thread; the maps are owned by `self`, and
            // the bundles executed were recorded against this frame's heaps and root signature.
            unsafe {
                // Neither is read while it is drawn.
                list.SetGraphicsRootDescriptorTable(3, self.heap.gpu(white));
                for (map, on, views) in views {
                    let Some(sm) = map.as_mut().filter(|_| on) else { continue };
                    if views.clone().any(|k| redraw[k]) {
                        sm.turn(list, false);
                        list.OMSetRenderTargets(0, None, false, Some(&sm.dsv));
                    }
                    for k in views.filter(|&k| redraw[k]) {
                        let (qx, qy, size) = if k == SHELTER {
                            (0, 0, SHELTER_SIZE)
                        } else {
                            let (x, y) = (k as u32 & 1, k as u32 >> 1);
                            (x * CASCADE_SIZE, y * CASCADE_SIZE, CASCADE_SIZE)
                        };
                        let rect = windows::Win32::Foundation::RECT {
                            left: qx as i32,
                            top: qy as i32,
                            right: (qx + size) as i32,
                            bottom: (qy + size) as i32,
                        };
                        list.RSSetViewports(&[D3D12_VIEWPORT {
                            TopLeftX: qx as f32,
                            TopLeftY: qy as f32,
                            Width: size as f32,
                            Height: size as f32,
                            MinDepth: 0.,
                            MaxDepth: 1.,
                        }]);
                        list.RSSetScissorRects(&[rect]);
                        list.ClearDepthStencilView(
                            sm.dsv,
                            D3D12_CLEAR_FLAG_DEPTH,
                            1.0,
                            0,
                            Some(&[rect]),
                        );
                        if parallel {
                            for (j, (c, _)) in jobs.iter().enumerate() {
                                if *c == Job::Cascade(k) {
                                    list.ExecuteBundle(&self.bundles[parity][j].list);
                                }
                            }
                        } else {
                            list.SetGraphicsRootConstantBufferView(1, scb[k]);
                            record_shadow(list, &shadow_lists[k], &self.pass.shadow);
                        }
                    }
                    sm.turn(list, true);
                }
                // As after the main pass's bundles: every frame binding again, not just the
                // constants the cascades changed.
                list.SetGraphicsRootSignature(&self.pass.root);
                list.SetGraphicsRootConstantBufferView(1, cb_va);
                list.SetGraphicsRootDescriptorTable(4, self.heap.gpu(white));
                list.SetGraphicsRootDescriptorTable(5, self.heap.gpu(white));
                list.SetGraphicsRootDescriptorTable(6, self.heap.gpu(0));
                list.SetGraphicsRootShaderResourceView(7, lights_va);
                list.SetGraphicsRootShaderResourceView(8, instances_va.unwrap_or(cb_va));
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            }
            if shadows {
                self.shadow_frame = self.frame;
            }
            if sheltered {
                self.shelter_frame = self.frame;
            }
            for k in (0..VIEWS).filter(|&k| redraw[k]) {
                self.cascades[k] = Cascade {
                    frame: self.frame,
                    centre: cascade_centre(cam, REACH[k]),
                    to_light: towards[k],
                    scene,
                    vp: light_vp[k],
                };
            }
        } else if let Some(t) = self.timer.as_ref() {
            // SAFETY: the list is open.
            unsafe { t.mark(list, self.frame, 1) };
        }
        if let Some(t) = self.timer.as_ref() {
            // SAFETY: the list is open.
            unsafe { t.mark(list, self.frame, 2) };
        }
        // SAFETY: the caller's views outlive the frame.
        unsafe {
            list.OMSetRenderTargets(1, Some(&scene_rtv), false, Some(&scene_dsv));
            list.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.,
                TopLeftY: 0.,
                Width: sw as f32,
                Height: sh as f32,
                MinDepth: 0.,
                MaxDepth: 1.,
            }]);
            list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: sw as i32,
                bottom: sh as i32,
            }]);
            list.SetGraphicsRootDescriptorTable(3, self.heap.gpu(shadow_srv));
            if let Some(views) = traced {
                rays.draw(list, &self.heap, views, (sw, sh), &self.env);
                self.pass.bind(
                    list,
                    &self.heap,
                    [cb_va, lights_va, instances_va.unwrap_or(cb_va)],
                    [white, shadow_srv],
                );
            }
        }
        // The depth-first pass, then the draws that shade: what is hidden fails the depth test
        // before its pixel shader runs.
        let counting = GpuTimer::<MARKS>::counts(self.frame);
        for (k, job) in [Job::DepthFirst, Job::Main].into_iter().enumerate() {
            // SAFETY: the list is open; closed bundles recorded against its heaps and root
            // signature.
            unsafe {
                if counting && let Some(t) = self.timer.as_mut() {
                    t.count(list, self.frame, k, true);
                }
                if parallel {
                    for (j, (c, _)) in jobs.iter().enumerate() {
                        if *c == job {
                            list.ExecuteBundle(&self.bundles[parity][j].list);
                        }
                    }
                } else if job == Job::Main {
                    record_main(list, &main, &psos);
                } else if first_draws > 0 {
                    record_depth_first(list, &main, &self.pass.depth_first);
                }
                if counting && let Some(t) = self.timer.as_mut() {
                    t.count(list, self.frame, k, false);
                }
                if job == Job::DepthFirst
                    && let Some(t) = self.timer.as_ref()
                {
                    t.mark(list, self.frame, 3);
                }
            }
        }
        if parallel {
            // SAFETY: as above.
            unsafe {
                // Bundles leave the pipeline state and buffers undefined for the caller, and
                // since each sets the root signature for itself, drivers may leave the caller's
                // root arguments unset too (the sky then read an all-zero frame buffer and drew
                // black). Everything after this point gets the frame's bindings again.
                list.SetGraphicsRootSignature(&self.pass.root);
                list.SetGraphicsRootConstantBufferView(1, cb_va);
                list.SetGraphicsRootDescriptorTable(3, self.heap.gpu(shadow_srv));
                list.SetGraphicsRootDescriptorTable(4, self.heap.gpu(white));
                list.SetGraphicsRootDescriptorTable(5, self.heap.gpu(white));
                list.SetGraphicsRootDescriptorTable(6, self.heap.gpu(0));
                list.SetGraphicsRootShaderResourceView(7, lights_va);
                list.SetGraphicsRootShaderResourceView(8, instances_va.unwrap_or(cb_va));
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            }
        }
        let bundle_ms = t_bundle.elapsed().as_secs_f32() * 1000.;
        if let Some(t) = self.timer.as_ref() {
            // SAFETY: the list is open.
            unsafe { t.mark(list, self.frame, 4) };
        }
        self.shadow_spare = shadow_lists;
        self.main_spare = main;

        // Grass batches, instanced, as CodeWalker draws them when every LOD level shows.
        if !plan.trace {
            let detail = self.env.detail_distance;
            let mut bound = false;
            for GrassView { gd, key, dist, runs } in &grass {
                let (dist, runs) = (*dist, &blades[runs.clone()]);
                let Some(ModelSlot::Ready(g, _)) = self.models.get(&gd.archetype) else { continue };
                let Some(slot) = self.grass.get(key) else { continue };
                let size = gd.max - gd.min;
                let Some(mesh) = g.mesh_for(0.) else { continue };
                let mut dc = [0f32; DRAW_WORDS as usize];
                dc[..12].copy_from_slice(&[
                    gd.min.x,
                    gd.min.y,
                    gd.min.z,
                    gd.lod_dist * detail,
                    size.x,
                    size.y,
                    size.z,
                    gd.lod_dist,
                    gd.scale_range[0],
                    gd.scale_range[1],
                    gd.scale_range[2],
                    0.,
                ]);
                dc[TINT_WORD as usize + 1] = f32::from_bits(3);
                // The lights whose reach meets the batch's box.
                let mut lm = [0u32; 4];
                for (k, l) in lights.iter().enumerate() {
                    let p = athanor_world::Vec3::from_array(l.position);
                    let q = p.max(gd.min).min(gd.max);
                    let r = l.falloff + l.extent;
                    let d = p - q;
                    if d.dot(d) <= r * r {
                        lm[k >> 5] |= 1 << (k & 31);
                    }
                }
                for (k, m) in lm.iter().enumerate() {
                    dc[48 + k] = f32::from_bits(*m);
                }
                // SAFETY: as above; the buffers are owned by `self.models` and `self.grass`.
                unsafe {
                    if !bound {
                        list.SetPipelineState(&self.pass.grass);
                        bound = true;
                    }
                    list.IASetVertexBuffers(0, Some(&[mesh.vbv, slot.vbv]));
                    list.IASetIndexBuffer(Some(&mesh.ibv));
                }
                for p in &mesh.parts {
                    let srv = p
                        .diffuse
                        .and_then(|d| lookup.resolve(g, gd.archetype, d, dist))
                        .unwrap_or(white);
                    let nrm = p.normal.and_then(|d| lookup.resolve(g, gd.archetype, d, dist));
                    let spc = p.spec.and_then(|d| lookup.resolve(g, gd.archetype, d, dist));
                    dc[16..24].copy_from_slice(&material_words(p, nrm.is_some(), spc.is_some()));
                    // SAFETY: as above.
                    unsafe {
                        list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, dc.as_ptr().cast(), 0);
                        list.SetGraphicsRootDescriptorTable(2, self.heap.gpu(srv));
                        list.SetGraphicsRootDescriptorTable(4, self.heap.gpu(nrm.unwrap_or(white)));
                        list.SetGraphicsRootDescriptorTable(5, self.heap.gpu(spc.unwrap_or(white)));
                        for &(start, n) in runs {
                            list.DrawIndexedInstanced(
                                p.index_count,
                                n,
                                p.first_index,
                                p.base_vertex as i32,
                                start,
                            );
                        }
                    }
                    draws += runs.len();
                }
            }
        }

        // Collision files out of range for a few seconds are dropped and may load again. Their
        // buffers go two frames later, off this thread: freed here, over a thousand at once held
        // the frame up for 200 ms, and one this frame had just filled again was freed before the
        // copy into it ran, which hung the GPU.
        let dropped: Vec<_> =
            self.collision.extract_if(|_, m| frame.saturating_sub(m.used) >= 300).collect();
        for (k, m) in dropped {
            self.streamer.forget_collision(k);
            self.graveyard[parity].extend(m.gpu.map(|(_, buf)| buf.into()));
        }

        // Power lines, as line lists.
        if !cables.is_empty() {
            // SAFETY: as above.
            unsafe {
                list.SetPipelineState(&self.pass.cable);
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_LINELIST);
            }
            for &(ii, pi) in &cables {
                draws += Self::draw_part(
                    &self.models,
                    &self.heap,
                    list,
                    &items[ii],
                    pi,
                    &mut lookup,
                    selected,
                    white,
                    None,
                    pixel,
                ) as usize;
            }
            // SAFETY: as above.
            unsafe { list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST) };
        }

        if let Some(t) = self.timer.as_ref() {
            // SAFETY: the list is open.
            unsafe { t.mark(list, self.frame, 5) };
        }
        // The sky fills what nothing else covered, before the blended parts that show it through.
        if self.env.skydome {
            // The rays have met it already.
            if !plan.trace {
                // SAFETY: as above; the sky reads only the frame constants.
                unsafe {
                    list.SetPipelineState(&self.pass.sky);
                    list.DrawInstanced(3, 1, 0, 0);
                }
            }
            // The chosen cloud hat, centred on the camera, its layers shown once the camera is
            // high enough, as CodeWalker draws it outside the map view.
            let hat = (cam.projection != athanor_world::Projection::Map)
                .then(|| {
                    self.cloud_hats.iter().find(|h| h.name.eq_ignore_ascii_case(&self.env.clouds))
                })
                .flatten();
            if let Some(hat) = hat {
                let mut set = false;
                let s = hat.scale.map(|v| v * 0.05);
                let p = cam.position;
                let mut dc = [0f32; DRAW_WORDS as usize];
                dc[..12]
                    .copy_from_slice(&[s[0], 0., 0., p.x, 0., s[1], 0., p.y, 0., 0., s[2], p.z]);
                for layer in &hat.layers {
                    if cam.position.z.max(0.) < layer.height_trigger {
                        continue;
                    }
                    let arch = athanor_crypto::hash::joaat_lower(layer.file.as_bytes());
                    let g = match self.models.get_mut(&arch) {
                        Some(ModelSlot::Ready(g, used)) => {
                            *used = frame;
                            &*g
                        }
                        Some(_) => continue,
                        None => {
                            want_models.push((0., arch));
                            continue;
                        }
                    };
                    let Some(mesh) = g.mesh_for(0.) else { continue };
                    // SAFETY: as above.
                    unsafe {
                        if !set {
                            list.SetPipelineState(&self.pass.clouds);
                            set = true;
                        }
                        list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, dc.as_ptr().cast(), 0);
                        list.IASetVertexBuffers(0, Some(&[mesh.vbv]));
                        list.IASetIndexBuffer(Some(&mesh.ibv));
                    }
                    for p in &mesh.parts {
                        let srv =
                            p.diffuse.and_then(|d| lookup.resolve(g, arch, d, 0.)).unwrap_or(white);
                        // SAFETY: as above.
                        unsafe {
                            list.SetGraphicsRootDescriptorTable(2, self.heap.gpu(srv));
                            list.DrawIndexedInstanced(
                                p.index_count,
                                1,
                                p.first_index,
                                p.base_vertex as i32,
                                0,
                            );
                        }
                        draws += 1;
                    }
                }
            }
        }

        // Drops breaking on the ground: the water's surface hides those on its bed.
        // SAFETY: the list is open with the frame's bindings; the map from above was drawn.
        draws += unsafe { self.weather.draw_splashes(list, &self.pass, cam) };

        // The water surface, over the sky and the sea bed, under the blended parts: the water
        // quads, then the rivers and pools, then their foam, each far to near.
        let quads = self.env.water && water_shading && self.water_mesh.is_some() && !plan.trace;
        if quads && let Some(CollisionMesh { gpu: Some((vbv, _)), count, .. }) = &self.water_mesh {
            // CodeWalker's ripple settings for the quads.
            let mut dc = [0f32; DRAW_WORDS as usize];
            water_words(Water::Surface, [2.1, 0.02, 4.5], None, water_maps, &mut dc);
            // SAFETY: as above; the buffer is owned by `self.water_mesh`.
            unsafe {
                list.SetPipelineState(&self.pass.water);
                list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, dc.as_ptr().cast(), 0);
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                list.IASetVertexBuffers(0, Some(&[*vbv]));
                list.DrawInstanced(*count, 1, 0, 0);
            }
            draws += 1;
        }
        if !waters.is_empty() {
            waters.sort_unstable_by(|a, b| {
                let (x, y) = (&items[a.0], &items[b.0]);
                a.2.cmp(&b.2)
                    .then_with(|| y.distance.total_cmp(&x.distance))
                    .then_with(|| {
                        (x.entity.ymap, x.entity.index).cmp(&(y.entity.ymap, y.entity.index))
                    })
                    .then_with(|| a.1.cmp(&b.1))
            });
            // SAFETY: as above.
            unsafe { list.SetPipelineState(&self.pass.water_geom) };
            for &(ii, pi, _) in &waters {
                draws += Self::draw_part(
                    &self.models,
                    &self.heap,
                    list,
                    &items[ii],
                    pi,
                    &mut lookup,
                    selected,
                    white,
                    Some(water_maps),
                    pixel,
                ) as usize;
            }
        }

        if let Some(t) = self.timer.as_ref() {
            // SAFETY: the list is open.
            unsafe { t.mark(list, self.frame, 6) };
        }
        // Alpha-blended parts last, far to near. Parts at one distance (a road's decals, which
        // are parts of one model or entities on one spot) keep the model's and the map's
        // order: sorted without it they swapped from frame to frame, and a road marking under a
        // crack decal flashed in and out as the camera turned.
        blended.sort_unstable_by(|a, b| {
            let (x, y) = (&items[a.0], &items[b.0]);
            y.distance
                .total_cmp(&x.distance)
                .then_with(|| (x.entity.ymap, x.entity.index).cmp(&(y.entity.ymap, y.entity.index)))
                .then_with(|| x.archetype.cmp(&y.archetype))
                .then_with(|| a.1.cmp(&b.1))
        });
        if !blended.is_empty() {
            // SAFETY: as above.
            unsafe { list.SetPipelineState(self.pass.blend.get(wire)) };
        }
        for (ii, pi) in blended {
            draws += Self::draw_part(
                &self.models,
                &self.heap,
                list,
                &items[ii],
                pi,
                &mut lookup,
                selected,
                white,
                None,
                pixel,
            ) as usize;
        }

        let dropped: Vec<_> =
            self.navmeshes.extract_if(|_, m| frame.saturating_sub(m.used) >= 300).collect();
        for (k, m) in dropped {
            self.streamer.forget_navmesh(k);
            self.graveyard[parity].extend(m.gpu.map(|(_, buf)| buf.into()));
        }

        // Distant lights at night, as CodeWalker shows them between 20:00 and 06:00.
        self.sprites.clear();
        if self.env.lod_lights && (self.env.hour < 6. || self.env.hour > 20.) {
            self.streamer.distant_lights(&mut self.sprites);
        }
        let lit = self.weather.dims() || traffic::lamps_on(self.env.hour);
        if let Some(t) = self.traffic.as_ref().filter(|_| lit) {
            t.glows(cam.position, self.env.traffic_density, self.env.hour, &mut self.sprites);
        }
        self.sky_lines =
            self.weather.bolt_ribbons(cam, fc.rain_dir[3] * 2. * (cam.fov_y * 0.5).tan());
        self.draw_lines(device, list, 4)?;
        self.draw_lines(device, list, 2)?;
        // SAFETY: as for the splashes.
        draws += unsafe { self.weather.draw_fall(list, &self.pass, cam) };

        // Bloom and the filmic curve into the output; the editor helpers draw over that.
        let tonemap = self.env.hdr && self.env.render_mode == 0;
        if let Some(t) = self.timer.as_ref() {
            // SAFETY: the list is open.
            unsafe { t.mark(list, self.frame, 7) };
        }
        let mut scaled = None;
        if plan.scale
            && let Some(scene) = self.post.scene()
        {
            scaled = rays
                .scale(list, &mut self.heap, &mut self.staging, &plan, (cam, aspect), cb_va, scene)
                .context("scaling the scene")?;
            crate::rt::alive(device, "scaling the scene")?;
            // SAFETY: the list is open; DLSS may have bound a heap of its own.
            unsafe { list.SetDescriptorHeaps(&[Some(self.heap.heap.clone())]) };
        }
        self.post.finish(
            list,
            &self.heap,
            targets.rtv,
            targets.dsv,
            (targets.width, targets.height),
            tonemap,
            BLOOM_STRENGTH,
            BLOOM_THRESHOLD,
            scaled,
        );
        if let Some(t) = self.timer.as_ref() {
            // SAFETY: the list is open.
            unsafe { t.mark(list, self.frame, 8) };
        }
        // SAFETY: as above; the post pass left its own root signature bound.
        unsafe {
            list.SetGraphicsRootSignature(&self.pass.root);
            list.SetGraphicsRootConstantBufferView(1, cb_va);
            list.SetGraphicsRootDescriptorTable(2, self.heap.gpu(white));
            list.SetGraphicsRootDescriptorTable(3, self.heap.gpu(shadow_srv));
            list.SetGraphicsRootDescriptorTable(4, self.heap.gpu(white));
            list.SetGraphicsRootDescriptorTable(5, self.heap.gpu(white));
            list.SetGraphicsRootDescriptorTable(6, self.heap.gpu(0));
            list.SetGraphicsRootShaderResourceView(7, lights_va);
            list.SetGraphicsRootShaderResourceView(8, instances_va.unwrap_or(cb_va));
            list.OMSetRenderTargets(1, Some(&targets.rtv), false, Some(&targets.dsv));
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }
        // Collision meshes, solid, with the world. Seen through the map, the parts it covers
        // are drawn first, faded, against the map's depth alone; then the solid pass writes
        // depth over them where the collision is in front. On its own, the map is cleared away.
        if collision_only {
            // SAFETY: as above; both views are the caller's, bound above.
            unsafe {
                list.ClearRenderTargetView(targets.rtv, &[0.11, 0.115, 0.125, 1.], None);
                // Reversed depth: 0 is the far plane.
                list.ClearDepthStencilView(targets.dsv, D3D12_CLEAR_FLAG_DEPTH, 0., 0, None);
            }
        }
        if show_collision && !self.streamer.collision_wanted.is_empty() {
            use athanor_settings::CollisionView as V;
            let view = self.helpers.collision_view;
            let passes: &[(&ID3D12PipelineState, bool)] = if view == V::SeeThrough {
                &[(&self.pass.solid_hidden, true), (&self.pass.solid, false)]
            } else {
                &[(&self.pass.solid, false)]
            };
            for &(pso, hidden) in passes {
                // SAFETY: as above; each buffer is owned by `self.collision`.
                unsafe {
                    list.SetPipelineState(pso);
                    if hidden {
                        list.OMSetBlendFactor(Some(&[COLLISION_HIDDEN_OPACITY; 4]));
                    }
                }
                for name in &self.streamer.collision_wanted {
                    let Some(m) = self.collision.get_mut(name) else { continue };
                    m.used = frame;
                    if let Some((vbv, _)) = &m.gpu {
                        // SAFETY: as above.
                        unsafe {
                            list.IASetVertexBuffers(0, Some(&[*vbv]));
                            list.DrawInstanced(m.count, 1, 0, 0);
                        }
                        draws += 1;
                    }
                }
            }
        }
        // Population zones at sea level, heightmaps and watermaps, translucent, each built once.
        if self.helpers.pop_zones
            && self.popzones.is_none()
            && let Some(z) = self.streamer.popzones.clone()
        {
            self.popzones =
                Some(self.line_mesh(device, list, &athanor_world::popzones::triangles(&z))?);
        }
        if self.helpers.heightmaps
            && self.heightmaps.is_none()
            && let Some(h) = self.streamer.heightmaps.clone()
        {
            let t = athanor_world::terrainmaps::heightmap_triangles(&h);
            self.heightmaps = Some(self.line_mesh(device, list, &t)?);
        }
        if self.helpers.watermaps
            && self.watermaps.is_none()
            && let Some(w) = self.streamer.watermap.clone()
        {
            let t = athanor_world::terrainmaps::watermap_triangles(&w);
            self.watermaps = Some(self.line_mesh(device, list, &t)?);
        }
        for (on, mesh) in [
            (self.helpers.pop_zones, &self.popzones),
            (self.helpers.heightmaps, &self.heightmaps),
            (self.helpers.watermaps, &self.watermaps),
        ] {
            if let (true, Some(CollisionMesh { gpu: Some((vbv, _)), count, .. })) = (on, mesh) {
                // SAFETY: as above; the buffer is owned by `self`. Drawn over the map, as
                // CodeWalker draws them: at sea level the ground would hide most of them.
                unsafe {
                    list.SetPipelineState(&self.pass.tris_over);
                    list.IASetVertexBuffers(0, Some(&[*vbv]));
                    list.DrawInstanced(*count, 1, 0, 0);
                }
                draws += 1;
            }
        }

        // Nav meshes, translucent over the world.
        if show_nav && !self.streamer.navmesh_wanted.is_empty() {
            // SAFETY: as above; each buffer is owned by `self.navmeshes`.
            unsafe { list.SetPipelineState(&self.pass.tris) };
            for a in &self.streamer.navmesh_wanted {
                let Some(m) = self.navmeshes.get_mut(a) else { continue };
                m.used = frame;
                if let Some((vbv, _)) = &m.gpu {
                    // SAFETY: as above.
                    unsafe {
                        list.IASetVertexBuffers(0, Some(&[*vbv]));
                        list.DrawInstanced(m.count, 1, 0, 0);
                    }
                    draws += 1;
                }
            }
        }
        self.build_lines(cam);
        if self.helpers.skeletons {
            self.skeleton_lines(&items, cam.position);
        }
        self.draw_lines(device, list, 3)?;
        self.draw_lines(device, list, 0)?;
        self.draw_lines(device, list, 1)?;
        let made = rays.generate(
            device,
            list,
            &mut self.heap,
            &mut self.staging,
            (cam, aspect),
            cb_va,
            &targets,
            self.frame,
        )?;
        crate::rt::alive(device, "generating frames")?;
        rays.report(&self.env, &plan);
        if let Some(t) = self.timer.as_mut() {
            // SAFETY: the list is open and every mark of the frame is recorded.
            unsafe {
                t.mark(list, self.frame, 9);
                t.resolve(list, self.frame);
            }
        }

        // Nearest first: the archetypes the camera is closest to load first.
        want_models.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        // Prepared uploads wait in system memory; while too many do, nothing more is asked for,
        // so flying fast cannot pile up more than the copies can drain.
        let backlog = self.backlog_bytes;
        // Frees that fall behind hold their memory: nothing new loads until they catch up.
        let reaping = REAP_QUEUED.load(std::sync::atomic::Ordering::Relaxed);
        let room = backlog < MAX_BACKLOG && self.preparing < MAX_PREPARING && reaping < 4096;
        // What is loaded and what waits to be copied, against both budgets together: the
        // backlog already holds its video memory.
        let held = (self.model_bytes + self.texture_bytes) as u64 + backlog;
        let full = held > ((self.model_budget + self.texture_budget) / 20 * 21) as u64;
        let any_wanted = !want_models.is_empty() || !want_txds.is_empty();
        if !room {
            want_models.clear();
            want_txds.clear();
            self.slog.held_backlog += any_wanted as u32;
        } else if full {
            want_models.clear();
            want_txds.retain(|(_, t)| RESIDENT.contains(t) || *t == GRAPHICS);
            self.slog.held_memory += any_wanted as u32;
            self.starved |= any_wanted;
        }
        // Past a budget with everything in view, nothing more loads until something goes:
        // what is missing keeps showing its lower detail parent, and video memory stays inside
        // what Windows gives the process.
        let (emb, etb) = self.budgets();
        if self.model_bytes > emb / 20 * 21 && !want_models.is_empty() {
            want_models.clear();
            self.slog.held_models += 1;
            self.starved = true;
        }
        if self.texture_bytes > etb / 20 * 21 && !want_txds.is_empty() {
            want_txds.retain(|(_, t)| RESIDENT.contains(t) || *t == GRAPHICS);
            self.slog.held_textures += 1;
            self.starved = true;
        }
        let mut asked = athanor_game::HashSet::default();
        for (_, a) in want_models {
            if !asked.insert(a) {
                continue;
            }
            if !self.streamer.can_spawn() {
                break;
            }
            self.models.insert(a, ModelSlot::Requested);
            self.streamer.request_model(a);
            self.slog.req_models += 1;
            self.slog.again_models += self.loaded_models.contains(&a) as u32;
        }
        // Then, with what capacity is left, what the LOD walk picked around the camera but out
        // of view: turning finds it loaded, with its textures.
        let prefetch = std::mem::take(&mut self.streamer.prefetch);
        let (pn, pd) = PREFETCH_SHARE;
        if room && !full && self.streamer.can_spawn() {
            let models_ok = self.model_bytes < emb / pd * pn;
            let textures_ok = self.texture_bytes < etb / pd * pn;
            for &(pdist, a) in &prefetch {
                if !self.streamer.can_spawn() {
                    break;
                }
                match self.models.get_mut(&a) {
                    None if models_ok && asked.insert(a) => {
                        self.models.insert(a, ModelSlot::Requested);
                        self.streamer.request_model(a);
                        self.slog.prefetch_models += 1;
                        self.slog.again_models += self.loaded_models.contains(&a) as u32;
                    }
                    // Not marked used: what is loaded ahead goes first when memory runs short,
                    // instead of holding the budget against what is in view. It stops at four
                    // fifths of the budgets and eviction starts past them, so the two never
                    // chase each other.
                    Some(ModelSlot::Ready(g, _)) if textures_ok => {
                        for &t in &g.sd {
                            if !self.txds.contains_key(&t) && self.streamer.can_spawn() {
                                let s = mip_skip(pdist, self.mip_distance);
                                self.txds.insert(t, TxdState::Requested(s));
                                self.streamer.request_txd(t);
                                self.slog.prefetch_txds += 1;
                                self.slog.again_txds += self.loaded_txds.contains(&t) as u32;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        self.streamer.prefetch = prefetch;
        for (key, version, inst) in want_grass {
            self.grass_asked.insert(key, version);
            let (tx, dev) = (self.prep_tx.clone(), self.device.clone());
            self.preparing += 1;
            prep_pool().spawn(move || {
                let (inst, cells) = grass_cells(&inst);
                // SAFETY: `[u32; 4]` is plain data.
                let bytes = unsafe {
                    std::slice::from_raw_parts(inst.as_ptr().cast::<u8>(), inst.len() * 16)
                };
                match PreparedBuffer::new(
                    &dev.0,
                    bytes.len() as u64,
                    D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
                    |out| out.copy_from_slice(bytes),
                ) {
                    Ok(b) => {
                        let _ = tx.send(Pending::Grass(key, b, inst.len() as u32, version, cells));
                    }
                    Err(e) => {
                        log::warn!("grass batch buffer: {e}");
                        let _ = tx.send(Pending::Failed);
                    }
                }
            });
        }
        // Nearest first, as models load; a dictionary asked for twice is skipped the second time.
        want_txds.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let full = self.mip_distance;
        for (prio, t) in want_txds {
            if !self.streamer.can_spawn() {
                break;
            }
            if let std::collections::hash_map::Entry::Vacant(e) = self.txds.entry(t) {
                let s = mip_skip(prio, full);
                e.insert(TxdState::Requested(s));
                self.streamer.request_txd(t);
                self.slog.req_txds += 1;
                self.slog.again_txds += self.loaded_txds.contains(&t) as u32;
            }
        }
        self.retune_txds(room);
        self.retry_lost(room);

        self.spare = std::mem::replace(&mut self.items, items);
        let ms = |a: std::time::Instant, b: std::time::Instant| (b - a).as_secs_f32() * 1000.;
        self.timings = FrameTimings {
            uploads_ms: ms(t0, t1),
            stream_ms: items_ms,
            draw_ms: ms(t2, std::time::Instant::now()),
            shadow_ms,
            main_ms,
            bundle_ms,
        };
        let p = &mut self.perf;
        p.frames += 1;
        p.stream += self.timings.stream_ms;
        p.uploads += self.timings.uploads_ms;
        p.shadow += shadow_ms;
        p.main += main_ms;
        p.bundle += bundle_ms;
        p.draw += self.timings.draw_ms;
        p.draws += draws;
        p.shadow_draws += shadow_draws;
        p.items += self.items.len();
        self.stats = WorldStats {
            timings: self.timings,
            stream: self.streamer.stats,
            // Tens of thousands of slots: counted now and then.
            models: if self.frame.is_multiple_of(32) {
                self.models.values().filter(|m| matches!(m, ModelSlot::Ready(..))).count()
            } else {
                self.stats.models
            },
            model_bytes: self.model_bytes,
            textures: self.textures.len(),
            texture_bytes: self.texture_bytes,
            draws,
            uploads_queued: self.pending.len() + self.preparing,
        };
        self.slog.frames += 1;
        if self.slog_at.elapsed().as_millis() >= 1000 {
            self.write_stream_log();
            self.audit_textures();
        }
        Ok(made)
    }

    /// One line of the last second's streaming: frames, loads asked for (and asked for again
    /// after being freed), copies, evictions, what held loading back, the backlog, and video
    /// memory against the budgets and what Windows grants.
    fn write_stream_log(&mut self) {
        let secs = self.slog_at.elapsed().as_secs_f32().max(1e-3);
        self.slog_at = std::time::Instant::now();
        let l = std::mem::take(&mut self.slog);
        let st = self.streamer.stats;
        if self.streamer.want_collision {
            let wanted = &self.streamer.collision_wanted;
            let loaded = wanted.iter().filter(|n| self.collision.contains_key(n)).count();
            let drawn = wanted
                .iter()
                .filter(|n| self.collision.get(n).is_some_and(|m| m.gpu.is_some()))
                .count();
            log::info!(
                target: "athanor::collision",
                "collision: index={} wanted={} loaded={} with triangles={} range={}m",
                self.streamer.bounds.as_ref().map_or(0, |b| b.len()),
                wanted.len(),
                loaded,
                drawn,
                self.streamer.collision_range
            );
        }
        let mb = |b: u64| b >> 20;
        let pools = crate::gpu::pool_stats(&self.device.0);
        let ram = self.streamer.assets.ram.usage();
        log::info!(
            target: "athanor::stream",
            "fps={:.0} worst={:.0}ms items={} ymaps={}/{}p jobs={} | req m={} t={} again m={} t={} prefetch m={} t={} | up m={} t={} {}MB max/frame={}MB remip req={} up={} | occluded/frame={} occluder tris={} interior far/frame={} unseen rooms/frame={} tiny/frame={} guard miss={} | evict m={} {}MB t={} {}MB | held backlog={} mem={} m={} t={} | backlog={}MB/{} preparing={} | models={}/{}MB tex={}/{}MB n={}/{} heap={} full={} | vram {}/{}MB refits={} | release queued={} slowest={}ms | heaps buf {}/{}MB tex {}/{}MB upload {}/{}MB | ram cache {}/{}MB {} hits={} misses={}",
            l.frames as f32 / secs,
            l.worst_ms,
            self.items.len(),
            st.ymaps_loaded,
            st.ymaps_pending,
            st.jobs_in_flight,
            l.req_models,
            l.req_txds,
            l.again_models,
            l.again_txds,
            l.prefetch_models,
            l.prefetch_txds,
            l.up_models,
            l.up_txds,
            mb(l.up_bytes),
            mb(l.up_frame_max),
            l.req_remip,
            l.remip_txds,
            l.occluded / l.frames.max(1) as u64,
            l.occluder_tris,
            l.interior_far / l.frames.max(1) as u64,
            l.unseen_rooms / l.frames.max(1) as u64,
            st.tiny,
            l.guard_miss,
            l.ev_models,
            mb(l.ev_model_bytes),
            l.ev_txds,
            mb(l.ev_tex_bytes),
            l.held_backlog,
            l.held_memory,
            l.held_models,
            l.held_textures,
            mb(self.backlog_bytes),
            self.pending.len(),
            self.preparing,
            self.model_bytes >> 20,
            self.budgets().0 >> 20,
            self.texture_bytes >> 20,
            self.budgets().1 >> 20,
            self.stats.models,
            self.textures.len(),
            self.heap.used(),
            l.heap_full,
            mb(self.vram.0),
            mb(self.vram.1),
            l.refits,
            REAP_QUEUED.load(std::sync::atomic::Ordering::Relaxed),
            REAP_MAX_US.swap(0, std::sync::atomic::Ordering::Relaxed) / 1000,
            mb(pools[0].1),
            mb(pools[0].0),
            mb(pools[1].1),
            mb(pools[1].0),
            mb(pools[2].1),
            mb(pools[2].0),
            ram.0 >> 20,
            self.streamer.assets.ram.budget() >> 20,
            ram.1,
            self.streamer.assets.ram.hits.swap(0, std::sync::atomic::Ordering::Relaxed),
            self.streamer.assets.ram.misses.swap(0, std::sync::atomic::Ordering::Relaxed),
        );
        if l.again_txds + l.again_models > 200 {
            log::warn!(
                target: "athanor::stream",
                "thrashing: {} models and {} texture dictionaries asked for again in {secs:.1} s after being freed",
                l.again_models,
                l.again_txds
            );
        }
    }
}

#[cfg(test)]
mod depth_first_tests {
    use super::*;

    #[test]
    fn the_faster_way_stays() {
        let mut d = DepthFirst::default();
        // Drawing depth first takes 5 ms here, not doing so 4.
        for f in 0..TRIAL_EVERY as usize {
            let ms = d.drew[f % 2].map(|(with, _)| if with { 5. } else { 4. });
            d.next(f % 2, ms);
        }
        assert!(!d.on);
        assert_eq!(d.switches, 1);
        // Within the margin, nothing changes.
        for f in 0..3 * TRIAL_EVERY as usize {
            let ms = d.drew[f % 2].map(|(with, _)| if with { 3.95 } else { 4. });
            d.next(f % 2, ms);
        }
        assert!(!d.on);
    }

    #[test]
    fn solid_blocks() {
        let tex = |dxgi: u32, data: &[u8]| {
            always_solid(&TextureData {
                dxgi,
                width: 4,
                height: 4,
                mips: vec![athanor_world::texture::MipLayout {
                    width: 4,
                    height: 4,
                    offset: 0,
                    row_pitch: data.len() as u32,
                    rows: 1,
                }],
                data: data.to_vec(),
            })
        };
        // BC1: four colours, then three and the transparent index unused and used.
        assert!(tex(71, &[2, 0, 1, 0, 0xFF, 0xFF, 0xFF, 0xFF]));
        assert!(tex(71, &[1, 0, 2, 0, 0xAA, 0x55, 0, 0]));
        assert!(!tex(71, &[1, 0, 2, 0, 0, 0, 0, 0x30]));
        // BC3: steps between two high ends; a low end; the fully transparent index.
        assert!(tex(77, &[255, 200, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!tex(77, &[255, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!tex(77, &[200, 255, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(tex(77, &[200, 255, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn short_loads_come_back() {
        let now = std::time::Instant::now();
        let secs = std::time::Duration::from_secs;
        let first = Retry::after(None, now);
        assert!(!first.due(now) && first.due(now + secs(1)));
        let second = Retry::after(Some(first), now);
        assert!(!second.due(now + secs(1)) && second.due(now + secs(2)));
        // A file that is broken for good is given up on.
        let last = (0..20).fold(first, |r, _| Retry::after(Some(r), now));
        assert!(!last.due(now + secs(1 << 20)));

        let mut map = HashMap::default();
        note_load(&mut map, 7, true);
        note_load(&mut map, 7, true);
        assert_eq!(map[&7].tries, 1);
        note_load(&mut map, 7, false);
        assert!(map.is_empty());
    }
}
