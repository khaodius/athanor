//! The world view's side of the ray tracer, DLSS and frame generation: what each frame needs of
//! them, the structures of the meshes in use, and the items as instances and materials.

use std::ops::Range;
use std::sync::mpsc;
use std::time::Instant;

use super::*;
use crate::ngx::{Generate, Ngx};
use crate::rt::{
    self, BLEND, Cards, Frame, GrassBatch, Key, Material, MeshAccel, Record, SOLID, Status,
    Texture, Tracer, Triangles, WATER, flags, frame_jitter, list4,
};

/// Tree cards turned again a frame; the rest wait.
const TURNS: usize = 32;
/// How far, as a share of its distance, the camera moves before a mesh's cards turn again.
const TURN: f32 = 0.035;
/// The most grass blades traced.
const BLADES: u32 = 400_000;
/// Frames the first structures may take before tracing starts without the last of them.
const WARM_UP: u32 = 600;

/// D3D12 objects made on another thread, which they allow.
struct Sent<T>(T);
// SAFETY: D3D12's devices, pipelines and resources are free-threaded, and the value is only
// used by one thread at a time.
unsafe impl<T> Send for Sent<T> {}

/// The water quads' structure.
struct WaterQuads {
    /// The buffer it was built from.
    of: u64,
    range: rt::Range,
    view: rt::Slot,
}

/// A grass batch in view, with its runs of blades.
pub(super) struct GrassView<'a> {
    pub gd: &'a athanor_world::assets::GrassData,
    pub key: (u32, u32),
    pub dist: f32,
    pub runs: Range<usize>,
}

/// How a frame is drawn.
#[derive(Debug, Clone, Copy)]
pub(super) struct Plan {
    /// By rays, instead of the rasterizer.
    pub trace: bool,
    /// The rasterizer's scene is scaled by DLSS.
    pub scale: bool,
    /// What is drawn at, before scaling, and the scene that goes to the post pass.
    pub render: (u32, u32),
    pub out: (u32, u32),
    /// The rasterizer's shift of the picture under one pixel.
    pub shift: [f32; 2],
    /// The path tracer's picture goes through DLSS.
    dlss: bool,
}

/// What a frame is traced from.
pub(super) struct Scene<'a> {
    pub device: &'a ID3D12Device,
    pub cam: &'a Camera,
    pub aspect: f32,
    pub env: &'a Environment,
    pub items: &'a [DrawItem],
    pub runs: &'a [(u32, u32, Detail)],
    pub grass: &'a [GrassView<'a>],
    pub blades: &'a [(u32, u32)],
    pub water: Option<&'a CollisionMesh>,
    pub white: u32,
    pub solid: &'a [bool],
    pub frame: u64,
}

#[derive(Default)]
pub(super) struct Rays {
    /// First, so it is dropped before the textures it was given.
    ngx: Option<Ngx>,
    no_ngx: Option<String>,
    tracer: Option<Tracer>,
    making: Option<(mpsc::Receiver<Sent<Result<Tracer>>>, Instant)>,
    no_tracer: Option<String>,
    water: Option<WaterQuads>,
    /// Meshes hold structures.
    holds: bool,
    /// The first structures are built: from here on, new ones are made the frame they show.
    started: bool,
    waited: u32,
    /// When meshes were last logged as left out.
    missed: Option<Instant>,
    /// The finished picture in the format DLSS takes, and the camera it was seen from.
    shown: Option<Texture>,
    last: Option<(Camera, f32, u64)>,
    said: Status,
    pub status: Status,
}

fn is_blend(p: &Part) -> bool {
    p.blend == Blend::Alpha || p.water != Water::None
}

/// An instance and its record.
#[derive(Clone, Copy)]
struct Inst {
    desc: D3D12_RAYTRACING_INSTANCE_DESC,
    record: Record,
}

/// What one part of the runs came to.
#[derive(Default)]
struct Gathered {
    materials: Vec<Material>,
    solid: Vec<Inst>,
    /// With the map's order, which layers on one spot keep.
    blend: Vec<((u32, u32), Inst)>,
    cables: Vec<(usize, usize)>,
    want: Vec<(f32, u32)>,
}

impl Rays {
    /// Whether the options ask for path tracing and nothing is known to stand against it.
    pub fn may_trace(&self, env: &Environment) -> bool {
        env.renderer == Renderer::PathTraced
            && self.no_tracer.is_none()
            && env.render_mode == 0
            && !env.wireframe
    }

    /// The same for DLSS scaling the picture.
    pub fn may_scale(&self, env: &Environment) -> bool {
        env.dlss.mode != DlssMode::Off
            && self.no_tracer.is_none()
            && self.no_ngx.is_none()
            && self.ngx.as_ref().is_none_or(|n| n.no_scaling.is_none())
            && env.render_mode == 0
            && !env.wireframe
    }

    /// Frames to be made between two drawn.
    pub fn may_generate(&self, env: &Environment) -> u32 {
        let ready = self
            .ngx
            .as_ref()
            .filter(|n| n.no_generation.is_none() && self.tracer.is_some())
            .map_or(1, |n| n.most);
        env.dlss.frame_gen.factor().min(ready) - 1
    }

    /// Starts a frame: makes what the options newly need, lets go of what they no longer do.
    pub fn next_frame(
        &mut self,
        device: &ID3D12Device,
        heap: &mut Descriptors,
        env: &Environment,
        models: &mut HashMap<u32, ModelSlot>,
        grass: &mut HashMap<(u32, u32), GrassSlot>,
    ) {
        let tracing = env.renderer == Renderer::PathTraced;
        let scaling = env.dlss.mode != DlssMode::Off;
        let generating = env.dlss.frame_gen != FrameGen::Off;
        let made = self.making.as_ref().and_then(|(rx, _)| match rx.try_recv() {
            Ok(Sent(made)) => Some(made),
            Err(mpsc::TryRecvError::Empty) => None,
            // The thread ended with nothing to send: it panicked.
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!(
                "compiling the ray tracing shaders failed; the log has more"
            ))),
        });
        if let Some(made) = made {
            let took = self.making.take().map_or(0., |(_, at)| at.elapsed().as_secs_f32());
            match made {
                Ok(t) => {
                    log::info!("ray tracing: shaders ready after {took:.1} s");
                    self.tracer = Some(t);
                }
                Err(e) => {
                    log::warn!("no ray tracing: {e:#}");
                    self.no_tracer = Some(format!("{e:#}"));
                }
            }
        }
        if (tracing || scaling || generating)
            && self.tracer.is_none()
            && self.making.is_none()
            && self.no_tracer.is_none()
        {
            // The driver takes seconds over the path tracer's shader the first time.
            let (tx, rx) = mpsc::channel();
            let device = Sent(device.clone());
            std::thread::spawn(move || {
                let device = device;
                let _ = tx.send(Sent(Tracer::new(&device.0)));
            });
            log::info!("ray tracing: compiling the shaders");
            self.making = Some((rx, Instant::now()));
        }
        let rebuilding = tracing && env.tracing.denoiser == Denoiser::Auto;
        if (rebuilding || scaling || generating)
            && self.ngx.is_none()
            && self.no_ngx.is_none()
            && self.tracer.is_some()
        {
            match Ngx::open(device) {
                Ok(n) => self.ngx = Some(n),
                Err(e) => {
                    log::warn!("no DLSS: {e:#}");
                    self.no_ngx = Some(format!("{e:#}"));
                }
            }
        }
        if let Some(n) = &mut self.ngx {
            n.next_frame();
        }
        if !self.may_trace(env) && self.holds {
            for m in models.values_mut() {
                if let ModelSlot::Ready(g, _) = m {
                    g.lods.iter_mut().flatten().for_each(|l| l.accel = None);
                }
            }
            grass.values_mut().for_each(|g| g.view = None);
            self.water = None;
            (self.holds, self.started, self.waited) = (false, false, 0);
            if let Some(t) = &mut self.tracer {
                t.release();
            }
        }
        if let Some(t) = &mut self.tracer {
            t.builder.arena.next_frame(heap);
        }
    }

    /// Picks how this frame is drawn. The list's bindings have to be set after this.
    pub fn plan(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        env: &Environment,
        size: (u32, u32),
        render_scale: f32,
        may: bool,
        samples: u32,
        frame: u64,
    ) -> Plan {
        let trace = may && self.started && self.tracer.is_some() && self.may_trace(env);
        let accumulate = trace && env.tracing.denoiser == Denoiser::Accumulate;
        let wants = may && samples == 1 && self.tracer.is_some() && !accumulate;
        let rebuild = trace
            && env.tracing.denoiser == Denoiser::Auto
            && self.ngx.as_ref().is_some_and(|n| n.no_rebuild.is_none());
        let scaling = self.may_scale(env) && self.ngx.is_some();
        // Ray Reconstruction first, then plain scaling, then neither.
        for rebuild in
            [true, false].into_iter().filter(|&r| wants && if r { rebuild } else { scaling })
        {
            let Some(n) = &mut self.ngx else { break };
            let mode = if env.dlss.mode == DlssMode::Off { DlssMode::Dlaa } else { env.dlss.mode };
            let render = n.render_size(mode, rebuild, size);
            match n.prepare(list, rebuild, mode, env.dlss.model, render, size) {
                Ok(()) => {
                    return Plan {
                        trace,
                        scale: !trace,
                        render,
                        out: size,
                        shift: if trace {
                            [0.; 2]
                        } else {
                            frame_jitter(frame as u32, render, size)
                        },
                        dlss: true,
                    };
                }
                Err(e) => self.refuse(rebuild, format!("{e:#}")),
            }
        }
        if let Some(n) = &mut self.ngx {
            n.stop_scaling();
        }
        let at = |s: f32| [size.0, size.1].map(|v| ((v as f32 * s).round() as u32).max(1)).into();
        // The rasterizer scales its scene in the post pass; the tracer up to the view itself.
        let (render, out) = if trace {
            (at(render_scale.min(1.)), at(render_scale.max(1.)))
        } else {
            (at(render_scale), at(render_scale))
        };
        Plan { trace, scale: false, render, out, shift: [0.; 2], dlss: false }
    }

    fn refuse(&mut self, rebuild: bool, why: String) {
        log::warn!("DLSS failed: {why}");
        if let Some(n) = &mut self.ngx {
            *(if rebuild { &mut n.no_rebuild } else { &mut n.no_scaling }) = Some(why);
        }
    }

    /// Builds the structures the frame's items miss, nearest first, as many as a frame may.
    pub fn build(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        heap: &mut Descriptors,
        s: &Scene,
        models: &mut HashMap<u32, ModelSlot>,
        grass: &mut HashMap<(u32, u32), GrassSlot>,
        textures: TexRead,
    ) -> Result<()> {
        let Some(tracer) = self.tracer.as_mut().filter(|_| s.env.renderer == Renderer::PathTraced)
        else {
            return Ok(());
        };
        let list = list4(list)?;
        self.holds = true;
        tracer.builder.begin(&list, (s.frame % 2) as usize, |(a, lod, blend): Key, f| {
            if let Some(ModelSlot::Ready(g, _)) = models.get_mut(&a)
                && let Some(acc) = g.lods[lod as usize].as_mut().and_then(|m| m.accel.as_mut())
                && let Some(r) = if blend { acc.blend.as_mut() } else { acc.solid.as_mut() }
            {
                f(r);
            }
        })?;

        // The meshes without structures and the cards to turn: the nearest item of each.
        let mut total = 0usize;
        let mut need: HashMap<(u32, u8), (f32, usize)> = HashMap::default();
        let mut cards: HashMap<(u32, u8), (f32, usize)> = HashMap::default();
        let nearest = |of: &mut HashMap<(u32, u8), (f32, usize)>, k, near: f32, i| {
            let e = of.entry(k).or_insert((near, i));
            if near < e.0 {
                *e = (near, i);
            }
        };
        for &(ii, ..) in s.runs {
            let it = &s.items[ii as usize];
            let Some(ModelSlot::Ready(g, _)) = models.get(&it.archetype) else { continue };
            let Some(lod) = g.lod_for(it.distance) else { continue };
            total += 1;
            let (k, near) = ((it.archetype, lod as u8), it.near_distance());
            match g.lods[lod].as_ref().and_then(|m| m.accel.as_ref()) {
                None => nearest(&mut need, k, near, ii as usize),
                Some(a) if a.cards.is_some() => nearest(&mut cards, k, near, ii as usize),
                Some(_) => {}
            }
        }
        for v in s.grass {
            let a = v.gd.archetype;
            if let Some(ModelSlot::Ready(g, _)) = models.get(&a)
                && let Some(lod) = g.lod_for(0.)
                && g.lods[lod].as_ref().is_some_and(|m| m.accel.is_none())
            {
                nearest(&mut need, (a, lod as u8), v.dist, usize::MAX);
            }
            if let Some(slot) = grass.get_mut(&v.key)
                && slot.view.is_none()
            {
                // Without one left, the batch waits until eviction has freed some.
                let Some(view) = tracer.builder.arena.streamed_slot(heap) else { continue };
                rt::raw_view(s.device, heap, view.index, &slot._buf, 0, slot.count as u64 * 16);
                slot.view = Some(view);
            }
        }

        // Meshes of tree cards first: their corners turn to the camera before they are built, and
        // again once it has moved, the most out of place first.
        let mut missed: Vec<anyhow::Error> = Vec::new();
        let mut need: Vec<_> = need.into_iter().collect();
        need.retain(|&((a, lod), (near, item))| {
            let Some(ModelSlot::Ready(g, _)) = models.get_mut(&a) else { return false };
            let mesh = g.lods[lod as usize].as_mut().expect("picked above");
            if item == usize::MAX || !is_cards(mesh) {
                return true;
            }
            match new_accel(tracer, heap, s, mesh, true) {
                Ok(acc) => {
                    mesh.accel = Some(Box::new(acc));
                    cards.insert((a, lod), (near, item));
                }
                Err(e) => missed.push(e),
            }
            false
        });
        let mut late: Vec<(f32, (u32, u8), usize)> = Vec::new();
        for (k, (near, i)) in cards {
            if let Some(ModelSlot::Ready(g, _)) = models.get(&k.0)
                && let Some(c) = g.lods[k.1 as usize]
                    .as_ref()
                    .and_then(|m| m.accel.as_ref())
                    .and_then(|a| a.cards.as_ref())
            {
                let off =
                    c.eye.map_or(f32::MAX, |e| (eye(s, &s.items[i]) - e).length() / near.max(5.));
                if off > TURN {
                    late.push((off, k, i));
                }
            }
        }
        late.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        let turns = if self.started { TURNS } else { TURNS * 8 };
        let mut left = late.iter().skip(turns).filter(|l| l.0 == f32::MAX).count();
        late.truncate(turns);
        let mut turned: Vec<ID3D12Resource> = Vec::with_capacity(late.len());
        for &(_, (a, lod), i) in &late {
            let Some(ModelSlot::Ready(g, _)) = models.get_mut(&a) else { continue };
            let mesh = g.lods[lod as usize].as_mut().expect("picked above");
            let vertices = mesh.vbv.SizeInBytes / VERTEX_SIZE as u32;
            let acc = mesh.accel.as_mut().expect("it has cards");
            let c = acc.cards.as_mut().expect("picked above");
            let it = &s.items[i];
            tracer.turn_cards(
                &list,
                heap,
                &c.positions,
                acc.view.index,
                vertices,
                &rows(it, s.cam),
            );
            c.eye = Some(eye(s, it));
            turned.push(c.positions.clone());
        }
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        barriers(&list, &turned.iter().map(|r| (r, write, read)).collect::<Vec<_>>());
        for (_, (a, lod), _) in late {
            let Some(ModelSlot::Ready(g, _)) = models.get_mut(&a) else { continue };
            let mesh = g.lods[lod as usize].as_mut().expect("picked above");
            let mut acc = mesh.accel.take().expect("it has cards");
            match build_accel(tracer, &list, mesh, &mut acc, None, |_| false) {
                Ok(()) => mesh.accel = Some(acc),
                Err(e) => missed.push(e),
            }
        }

        // Then the rest, nearest first.
        left += need.len();
        need.sort_unstable_by(|a, b| a.1.0.total_cmp(&b.1.0));
        let mut unused = Vec::new();
        for ((a, lod), (near, _)) in need {
            if !tracer.builder.room() {
                break;
            }
            let Some(ModelSlot::Ready(g, _)) = models.get_mut(&a) else { continue };
            let mesh = g.lods[lod as usize].as_ref().expect("picked above");
            let opaque = |p: &Part| {
                p.terrain != TerrainBlend::None
                    || (p.diffuse2.is_none()
                        && p.diffuse
                            .and_then(|d| textures.resolve(g, d, near, &mut unused))
                            .is_some_and(|t| s.solid[t as usize]))
            };
            // No view or memory left: what is further away waits, and the frame goes on with the
            // structures there are.
            let made = new_accel(tracer, heap, s, mesh, false).and_then(|mut made| {
                build_accel(tracer, &list, mesh, &mut made, Some((a, lod)), opaque)?;
                Ok(made)
            });
            let made = match made {
                Ok(made) => made,
                Err(e) => {
                    missed.push(e);
                    break;
                }
            };
            g.lods[lod as usize].as_mut().unwrap().accel = Some(Box::new(made));
            left -= 1;
        }
        if let Some(e) = missed.first()
            && self.missed.is_none_or(|at| at.elapsed().as_secs() >= 10)
        {
            log::warn!("ray tracing: meshes left out for now: {e:#}");
            self.missed = Some(Instant::now());
        }

        // The water quads, from the frame after their buffer was filled.
        match s.water {
            Some(CollisionMesh { gpu: Some((vbv, buf)), count, used, .. }) => {
                let of = vbv.BufferLocation;
                if *used < s.frame && self.water.as_ref().is_none_or(|w| w.of != of) {
                    let t = Triangles {
                        vertices: of,
                        stride: vbv.StrideInBytes as u64,
                        vertex_count: *count,
                        indices: None,
                        opaque: false,
                    };
                    let range = tracer.builder.build(&list, &[t], None, None)?;
                    let view = tracer.builder.arena.slot(heap)?;
                    rt::raw_view(s.device, heap, view.index, buf, 0, vbv.SizeInBytes as u64);
                    self.water = Some(WaterQuads { of, range, view });
                }
            }
            _ => self.water = None,
        }
        tracer.builder.end(&list);

        if !self.started {
            self.waited += 1;
            self.started = total > 0 && (left == 0 || self.waited > WARM_UP);
            self.status.ready = 1. - left as f32 / total.max(1) as f32;
            if self.started {
                self.status.ready = 1.;
                log::info!("path tracing starts after {} frames of building", self.waited);
            }
        }
        Ok(())
    }

    /// Traces the frame. Returns the views of the picture and its depth for [`Self::draw`], and
    /// leaves power lines to the rasterizer in `cables`.
    #[allow(clippy::too_many_arguments)]
    pub fn trace(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        heap: &mut Descriptors,
        staging: &mut Staging,
        s: &Scene,
        plan: &Plan,
        models: &HashMap<u32, ModelSlot>,
        grass: &HashMap<(u32, u32), GrassSlot>,
        textures: TexRead,
        marks: Marks,
        (constants, lights, maps, mark): (u64, [&[u8]; 2], [u32; 3], u64),
        cables: &mut Vec<(usize, usize)>,
        want: &mut Vec<(f32, u32)>,
    ) -> Result<(u32, u32)> {
        use rayon::prelude::*;
        let tracer = self.tracer.as_mut().expect("the plan has checked");
        let list = list4(list)?;
        let parts: Vec<Gathered> = s
            .runs
            .par_chunks(128)
            .map(|runs| gather(runs, s, models, textures, marks, maps))
            .collect();

        let mut materials: Vec<Material> = Vec::new();
        let mut instances: Vec<D3D12_RAYTRACING_INSTANCE_DESC> =
            Vec::with_capacity(s.items.len() + 1);
        let mut records: Vec<Record> = Vec::with_capacity(s.items.len() + 1);
        let mut blend: Vec<((u32, u32), Inst)> = Vec::new();
        for p in parts {
            let base = materials.len() as u32;
            materials.extend(p.materials);
            for mut i in p.solid {
                i.desc._bitfield1 += base;
                instances.push(i.desc);
                records.push(i.record);
            }
            blend.extend(p.blend.into_iter().map(|(k, mut i)| {
                i.desc._bitfield1 += base;
                (k, i)
            }));
            cables.extend(p.cables);
            want.extend(p.want);
        }
        if let (Some(w), true) = (&self.water, s.env.water) {
            let p = s.cam.position;
            instances.push(instance(
                [[1., 0., 0., -p.x], [0., 1., 0., -p.y], [0., 0., 1., -p.z]],
                materials.len() as u32,
                WATER,
                0,
                w.range.va,
            ));
            records.push(Record::default());
            materials.push(Material {
                vb: w.view.index,
                flags: flags::WATER | flags::WATER_QUADS,
                tex: s.white,
                extra: [maps[0], maps[1], maps[2], NO_TEXTURE],
                // CodeWalker's ripple settings for the quads.
                detail: [2.1, 0.02, 4.5, 0.],
                ..Default::default()
            });
        }
        blend.par_sort_by_key(|b| b.0);
        for (_, i) in blend {
            instances.push(i.desc);
            records.push(i.record);
        }

        // Grass: each run of blades becomes instances on the GPU, after the ones above.
        let mut batches: Vec<GrassBatch> = Vec::new();
        let mut blades = 0u32;
        for v in s.grass {
            let gd = v.gd;
            let Some(ModelSlot::Ready(g, _)) = models.get(&gd.archetype) else { continue };
            let Some(mesh) = g.mesh_for(0.) else { continue };
            let Some(acc) = &mesh.accel else { continue };
            let Some(view) = grass.get(&v.key).and_then(|b| b.view.as_ref()) else { continue };
            let (range, order) = match (&acc.solid, &acc.blend) {
                (Some(r), _) => (r, &acc.parts[..acc.solid_parts as usize]),
                (None, Some(r)) => (r, &acc.parts[..]),
                _ => continue,
            };
            let mut res = |d: TexRef| textures.resolve(g, d, v.dist, want);
            let made: Vec<Material> = order
                .iter()
                .map(|&pi| {
                    let mut m = material(&mesh.parts[pi as usize], g, mesh, acc, s, maps, &mut res);
                    m.flags = (m.flags & !(flags::BLEND | flags::WATER)) | flags::GRASS;
                    m.grass = view.index;
                    m
                })
                .collect();
            let (at, size) = (gd.min - s.cam.position, gd.max - gd.min);
            for &(start, count) in &s.blades[v.runs.clone()] {
                if blades + count > BLADES {
                    break;
                }
                let first = instances.len() as u32 + blades;
                batches.push(GrassBatch {
                    view: view.index,
                    start,
                    count,
                    material: materials.len() as u32,
                    blas: range.va,
                    min: at.to_array(),
                    size: size.to_array(),
                    reach: gd.lod_dist * s.env.detail_distance,
                    base: gd.lod_dist,
                    scale: gd.scale_range,
                });
                materials.extend(
                    made.iter().map(|m| Material { grass_first: first.wrapping_sub(start), ..*m }),
                );
                blades += count;
            }
        }

        let frame = Frame {
            cam: s.cam,
            aspect: s.aspect,
            constants,
            settings: &s.env.tracing,
            sky: s.env.skydome,
            instances: &instances,
            records: &records,
            materials: &materials,
            grass: &batches,
            lights,
            water: maps,
            render: plan.render,
            out: plan.out,
            mark,
        };
        let ngx = self.ngx.as_ref().filter(|_| plan.dlss);
        let views = tracer.render(&list, heap, staging, &frame, ngx)?;
        let failed = tracer.failed.take();
        let (denoiser, count, bytes) =
            (tracer.status.denoiser, tracer.status.instances, tracer.status.structures);
        self.status.denoiser = denoiser;
        self.status.instances = count;
        self.status.structures = bytes;
        if let Some(e) = failed {
            let rebuild = self.ngx.as_ref().is_some_and(Ngx::rebuilds);
            self.refuse(rebuild, e);
        }
        Ok(views)
    }

    /// Names what moves by itself this frame, for the motion the denoisers, DLSS and frame
    /// generation go by.
    pub fn follow(&mut self, movers: Vec<Mover>) {
        if let Some(t) = &mut self.tracer {
            t.movers = movers;
        }
    }

    /// Draws what [`Self::trace`] made over the bound scene target.
    ///
    /// # Safety
    /// As [`Tracer::draw`].
    pub unsafe fn draw(
        &self,
        list: &ID3D12GraphicsCommandList,
        heap: &Descriptors,
        views: (u32, u32),
        size: (u32, u32),
        env: &Environment,
    ) {
        if let Some(t) = &self.tracer {
            // SAFETY: per the caller.
            unsafe { t.draw(list, heap, views, size, env.hdr, env.skydome) };
        }
    }

    /// Scales the rasterizer's scene. Returns the view of the result.
    #[allow(clippy::too_many_arguments)]
    pub fn scale(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        heap: &mut Descriptors,
        staging: &mut Staging,
        plan: &Plan,
        (cam, aspect): (&Camera, f32),
        constants: u64,
        (colour, depth, depth_view): (&ID3D12Resource, &ID3D12Resource, u32),
    ) -> Result<Option<u32>> {
        let (Some(t), Some(n)) = (&mut self.tracer, &self.ngx) else { return Ok(None) };
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let (rt, dw) = (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_DEPTH_WRITE);
        barriers(list, &[(colour, rt, read), (depth, dw, read)]);
        let made = t.upscale(
            &list4(list)?,
            heap,
            staging,
            n,
            cam,
            aspect,
            constants,
            colour,
            (depth, depth_view),
            plan.shift,
            plan.render,
            plan.out,
        )?;
        barriers(list, &[(colour, read, rt), (depth, read, dw)]);
        if let Some(e) = t.failed.take() {
            self.refuse(false, e);
        }
        Ok(made)
    }

    /// Makes the frames between the last one and the one just drawn into `to`. Returns how
    /// many. The list's bindings are lost.
    #[allow(clippy::too_many_arguments)]
    pub fn generate(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        heap: &mut Descriptors,
        staging: &mut Staging,
        (cam, aspect): (&Camera, f32),
        constants: u64,
        to: &Targets,
        frame: u64,
    ) -> Result<u32> {
        let last = self.last.replace((*cam, aspect, frame));
        let (Some(t), Some(n)) = (&mut self.tracer, &mut self.ngx) else { return Ok(0) };
        let count = to.made.len().min(n.most as usize - 1);
        if count == 0 || n.no_generation.is_some() {
            if self.shown.take().is_some() {
                n.stop_generating();
                t.drop_flow();
            }
            return Ok(0);
        }
        // A cut, or the first frame: nothing to go from.
        let from = last.filter(|(c, a, f)| {
            f + 1 == frame
                && *a == aspect
                && c.projection == cam.projection
                && (c.position - cam.position).length() < 50.
                && c.forward().dot(cam.forward()) > 0.5
        });
        let list = &list4(list)?;
        let size = (to.width, to.height);
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        if self.shown.as_ref().is_none_or(|x| x.size != size) {
            self.shown = Some(Texture::new(device, &t.builder.arena, heap, size, format)?);
        }
        let shown = self.shown.as_mut().unwrap();
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let (rt, dw) = (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_DEPTH_WRITE);
        // Views for this frame alone: the caller's targets change each frame.
        let views = [t.builder.arena.slot(heap)?, t.builder.arena.slot(heap)?];
        texture_view(device, heap, views[0].index, to.color, DXGI_FORMAT_B8G8R8A8_UNORM, 1);
        texture_view(device, heap, views[1].index, to.depth, DXGI_FORMAT_R32_FLOAT, 1);
        barriers(list, &[(to.color, rt, read), (to.depth, dw, read)]);
        shown.write(list);
        t.copy(list, heap, views[0].index, shown.uav.index, size);
        shown.read(list);
        let seen = from.map_or(*cam, |l| l.0);
        t.camera_motion(list, heap, staging, cam, aspect, constants, views[1].index, size, &seen)?;
        let flow = t.flow().expect("just made");
        let readable = crate::warp::READABLE;
        let made = &to.made[..count];
        barriers(list, &made.iter().map(|r| (r, readable, write)).collect::<Vec<_>>());
        let r = n.generate(
            list,
            &Generate {
                frame: &shown.res,
                depth: to.depth,
                motion: &flow.res,
                render: size,
                jitter: [0.; 2],
                cam,
                last: &seen,
                aspect,
                reset: from.is_none(),
            },
            &made.iter().collect::<Vec<_>>(),
        );
        barriers(list, &made.iter().map(|r| (r, write, readable)).collect::<Vec<_>>());
        barriers(list, &[(to.color, read, rt), (to.depth, read, dw)]);
        match r {
            Ok(()) => Ok(if from.is_some() { count as u32 } else { 0 }),
            Err(e) => {
                log::warn!("no frame generation: {e:#}");
                n.no_generation = Some(format!("{e:#}"));
                Ok(0)
            }
        }
    }

    /// Brings the status up to date with the frame drawn, and logs what changed.
    pub fn report(&mut self, env: &Environment, plan: &Plan) {
        let tracing = env.renderer == Renderer::PathTraced;
        let s = &mut self.status;
        s.tracing = self.no_tracer.clone().filter(|_| tracing);
        s.traced = plan.trace;
        s.compiling = self.making.as_ref().map(|(_, at)| at.elapsed().as_secs() as u32);
        (s.render, s.out) = (plan.render, plan.out);
        if !plan.trace {
            (s.denoiser, s.instances) = ("", 0);
        }
        if !tracing {
            (s.structures, s.ready) = (0, 0.);
        }
        let none = self.no_tracer.clone().or_else(|| self.no_ngx.clone());
        let n = self.ngx.as_ref();
        let scaling = env.dlss.mode != DlssMode::Off;
        let rebuilding = tracing && env.tracing.denoiser == Denoiser::Auto;
        s.dlss = none.clone().filter(|_| scaling || rebuilding).or_else(|| {
            let n = n?;
            n.no_scaling.clone().filter(|_| scaling).or(n.no_rebuild.clone().filter(|_| rebuilding))
        });
        s.frame_gen = none
            .or_else(|| n.and_then(|n| n.no_generation.clone()))
            .filter(|_| env.dlss.frame_gen != FrameGen::Off);
        s.most_frames = n.map_or(0, |n| n.most);
        let said = Status { instances: 0, structures: 0, ready: 0., compiling: None, ..s.clone() };
        if said != self.said {
            log::info!(
                "view: {}, {}x{} shown at {}x{}{}{}",
                if said.traced { "path traced" } else { "rasterized" },
                said.render.0,
                said.render.1,
                said.out.0,
                said.out.1,
                if plan.dlss { ", DLSS" } else { "" },
                if said.denoiser.is_empty() {
                    String::new()
                } else {
                    format!(", denoised: {}", said.denoiser)
                },
            );
            self.said = said;
        }
    }
}

/// Moves resources between states.
fn barriers(
    list: &ID3D12GraphicsCommandList,
    of: &[(&ID3D12Resource, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)],
) {
    if of.is_empty() {
        return;
    }
    let b: Vec<_> = of.iter().map(|&(r, a, b)| transition(r, a, b)).collect();
    // SAFETY: the caller's list is open; the resources are live and in the states given.
    unsafe { list.ResourceBarrier(&b) };
    b.into_iter().for_each(release_barrier);
}

/// An item's rows with its place taken from the camera: the map's far corners keep the
/// precision they would lose against its origin.
fn rows(it: &DrawItem, cam: &Camera) -> [[f32; 4]; 3] {
    let w = &it.transform.0;
    let p = cam.position.to_array();
    std::array::from_fn(|k| [w[k][0], w[k][1], w[k][2], w[k][3] - p[k]])
}

/// Where the camera stands from an item's origin.
fn eye(s: &Scene, it: &DrawItem) -> Vec3 {
    Vec3::from_array(rows(it, s.cam).map(|r| -r[3]))
}

fn instance(
    rows: [[f32; 4]; 3],
    id: u32,
    mask: u32,
    flags: i32,
    va: u64,
) -> D3D12_RAYTRACING_INSTANCE_DESC {
    let mut t = [0f32; 12];
    t.copy_from_slice(rows.as_flattened());
    D3D12_RAYTRACING_INSTANCE_DESC {
        Transform: t,
        _bitfield1: id | mask << 24,
        _bitfield2: (flags as u32) << 24,
        AccelerationStructure: va,
    }
}

/// The triangles of a mesh's parts, from its own vertices or from turned `positions`.
fn triangles(
    mesh: &GpuMesh,
    parts: &[u16],
    positions: Option<u64>,
    mut opaque: impl FnMut(&Part) -> bool,
) -> Vec<Triangles> {
    let count = mesh.vbv.SizeInBytes / VERTEX_SIZE as u32;
    let (from, stride) =
        positions.map_or((mesh.vbv.BufferLocation, VERTEX_SIZE as u64), |p| (p, 12));
    parts
        .iter()
        .map(|&pi| {
            let p = &mesh.parts[pi as usize];
            Triangles {
                vertices: from + p.base_vertex as u64 * stride,
                stride,
                vertex_count: count.saturating_sub(p.base_vertex),
                indices: Some((
                    mesh.ibv.BufferLocation + p.first_index as u64 * 2,
                    p.index_count / 3 * 3,
                )),
                opaque: opaque(p),
            }
        })
        .collect()
}

/// Whether every part of a mesh that rays meet is a tree card.
fn is_cards(mesh: &GpuMesh) -> bool {
    let mut met = mesh.parts.iter().filter(|p| !p.cable && p.index_count >= 3).peekable();
    met.peek().is_some() && met.all(|p| p.billboard)
}

/// A mesh's parts in the order its structures hold them, and the view shaders read it by; the
/// structures are still to be built.
fn new_accel(
    tracer: &Tracer,
    heap: &mut Descriptors,
    s: &Scene,
    mesh: &GpuMesh,
    cards: bool,
) -> Result<MeshAccel> {
    let of = |blend: bool| {
        mesh.parts
            .iter()
            .enumerate()
            .filter(move |(_, p)| !p.cable && p.index_count >= 3 && is_blend(p) == blend)
            .map(|(i, _)| i as u16)
    };
    let mut parts: Vec<u16> = of(false).collect();
    let solid_parts = parts.len() as u16;
    parts.extend(of(true));
    let view = tracer.builder.arena.streamed_slot(heap).context("no view left for a mesh")?;
    // SAFETY: a query on a live buffer.
    let base = unsafe { mesh._buffer.GetGPUVirtualAddress() };
    rt::raw_view(
        s.device,
        heap,
        view.index,
        &mesh._buffer,
        mesh.vbv.BufferLocation - base,
        // The last word may hold one index; the shaders read whole words.
        (mesh.vbv.SizeInBytes as u64 + mesh.ibv.SizeInBytes as u64).next_multiple_of(4),
    );
    let cards = if cards {
        let positions = tracer.card_positions(mesh.vbv.SizeInBytes / VERTEX_SIZE as u32)?;
        Some(Cards { positions, eye: None, arena: tracer.builder.arena.clone() })
    } else {
        None
    };
    Ok(MeshAccel { solid: None, blend: None, parts, solid_parts, view, cards })
}

/// Builds a mesh's structures, over those it has when it is tree cards turned again.
fn build_accel(
    tracer: &mut Tracer,
    list: &ID3D12GraphicsCommandList4,
    mesh: &GpuMesh,
    acc: &mut MeshAccel,
    key: Option<(u32, u8)>,
    mut opaque: impl FnMut(&Part) -> bool,
) -> Result<()> {
    // SAFETY: a query on a live buffer.
    let from = acc.cards.as_ref().map(|c| unsafe { c.positions.GetGPUVirtualAddress() });
    let (solid, blend) = acc.parts.split_at(acc.solid_parts as usize);
    for (parts, range, see) in [(solid, &mut acc.solid, false), (blend, &mut acc.blend, true)] {
        if !parts.is_empty() {
            let t = triangles(mesh, parts, from, |p| !see && opaque(p));
            let key = key.map(|(a, lod)| (a, lod, see));
            *range = Some(tracer.builder.build(list, &t, key, range.take())?);
        }
    }
    Ok(())
}

/// A part's material, its textures resolved as the rasterizer resolves them.
fn material(
    p: &Part,
    g: &GpuModel,
    mesh: &GpuMesh,
    acc: &MeshAccel,
    s: &Scene,
    maps: [u32; 3],
    res: &mut impl FnMut(TexRef) -> Option<u32>,
) -> Material {
    let mut m = Material {
        vb: acc.view.index,
        ib: mesh.vbv.SizeInBytes + p.first_index * 2,
        vb_off: p.base_vertex * VERTEX_SIZE as u32,
        tex: p.diffuse.and_then(&mut *res).unwrap_or(s.white),
        nrm: s.white,
        spc: s.white,
        bump: p.bumpiness,
        spec: p.spec_intensity,
        spec_mask: p.spec_mask,
        ..Default::default()
    };
    if let Some(t) = p.normal.and_then(&mut *res) {
        (m.nrm, m.flags) = (t, m.flags | flags::NORMAL);
    }
    if let Some(t) = p.spec.and_then(&mut *res) {
        (m.spc, m.flags) = (t, m.flags | flags::SPEC);
    }
    let mut on = |f: u32, b: bool| m.flags |= if b { f } else { 0 };
    on(flags::EMISSIVE, p.emissive);
    on(flags::CARDS, p.billboard);
    if p.water != Water::None {
        on(flags::WATER, true);
        let flow = p.flow.and_then(&mut *res);
        let mut w = [0f32; DRAW_WORDS as usize];
        water_words(p.water, p.ripple, flow, maps, &mut w);
        m.detail.copy_from_slice(&w[16..20]);
        m.extra = std::array::from_fn(|k| w[EXTRA_WORD as usize + k].to_bits());
        if let Some(w) = uv_words(g, p) {
            (m.terrain, m.flags) = (w, m.flags | flags::UV_ANIM);
        }
        return m;
    }
    on(flags::BLEND, p.blend == Blend::Alpha);
    if p.tint_mode != 0
        && let Some(t) = p.tint.and_then(&mut *res)
    {
        m.tint = [t, p.tint_mode as u32];
    }
    if let Some(w) = extra_words(p, &mut *res) {
        m.extra.copy_from_slice(&w[..4]);
        m.detail = std::array::from_fn(|k| f32::from_bits(w[4 + k]));
    }
    if p.terrain != TerrainBlend::None {
        (m.terrain, m.flags) = (terrain_words(p, &mut *res), m.flags | flags::TERRAIN);
    } else {
        if let Some(w) = uv_words(g, p) {
            (m.terrain, m.flags) = (w, m.flags | flags::UV_ANIM);
        }
        // As the rasterizer picks its alpha-tested pipeline.
        if p.blend != Blend::Alpha && !(s.solid[m.tex as usize] && p.diffuse2.is_none()) {
            m.flags |= flags::TESTED;
        }
    }
    m
}

/// Runs of items as instances, with their meshes' materials.
fn gather(
    runs: &[(u32, u32, Detail)],
    s: &Scene,
    models: &HashMap<u32, ModelSlot>,
    textures: TexRead,
    marks: Marks,
    maps: [u32; 3],
) -> Gathered {
    let mut out = Gathered::default();
    for &(ii, next, _) in runs {
        let run = ii as usize..next as usize;
        let it = &s.items[run.start];
        let Some(ModelSlot::Ready(g, _)) = models.get(&it.archetype) else { continue };
        let Some(mesh) = g.mesh_for(it.distance) else { continue };
        for (pi, _) in mesh.parts.iter().enumerate().filter(|(_, p)| p.cable) {
            out.cables.extend(run.clone().map(|k| (k, pi)));
        }
        let Some(acc) = &mesh.accel else { continue };
        let near = it.near_distance();
        let Gathered { materials, want, .. } = &mut out;
        let base = materials.len() as u32;
        let mut res = |d: TexRef| textures.resolve(g, d, near, want);
        materials.extend(
            acc.parts
                .iter()
                .map(|&pi| material(&mesh.parts[pi as usize], g, mesh, acc, s, maps, &mut res)),
        );
        let (solid, blend) = materials[base as usize..].split_at(acc.solid_parts as usize);
        // Nothing to test: rays stop at the first triangle without asking.
        let opaque = !solid.iter().any(|m| m.flags & flags::TESTED != 0);
        let opaque = if opaque { D3D12_RAYTRACING_INSTANCE_FLAG_FORCE_OPAQUE.0 } else { 0 };
        let water = blend.iter().any(|m| m.flags & flags::WATER != 0);
        let glass = blend.iter().any(|m| m.flags & flags::WATER == 0);
        let mask = if water { WATER } else { 0 } | if glass { BLEND } else { 0 };
        for it in &s.items[run] {
            let mut t = rows(it, s.cam);
            if acc.cards.is_some() {
                // The cards were turned as the entity is.
                t = std::array::from_fn(|k| {
                    let mut r = [0., 0., 0., t[k][3]];
                    r[k] = 1.;
                    r
                });
            }
            let record = Record {
                highlight: marks.of(it.entity),
                tint: it.tint as u32,
                inside: it.interior as u32,
                _pad: 0,
            };
            if let Some(r) = &acc.solid {
                let desc = instance(t, base, SOLID, opaque, r.va);
                out.solid.push(Inst { desc, record });
            }
            if let Some(r) = &acc.blend {
                let desc = instance(t, base + acc.solid_parts as u32, mask, 0, r.va);
                out.blend.push(((it.entity.ymap, it.entity.index), Inst { desc, record }));
            }
        }
    }
    out
}

/// The grass in view: its batches, each with its runs of blades, and what is to load for it.
#[allow(clippy::too_many_arguments)]
pub(super) fn grass_in_view<'a>(
    streamer: &'a Streamer,
    models: &mut HashMap<u32, ModelSlot>,
    slots: &mut HashMap<(u32, u32), GrassSlot>,
    asked: &HashMap<(u32, u32), u32>,
    cam: &Camera,
    frustum: &athanor_world::Frustum,
    detail: f32,
    frame: u64,
    want_models: &mut Vec<(f32, u32)>,
    want_grass: &mut Vec<GrassWanted>,
) -> (Vec<GrassView<'a>>, Vec<(u32, u32)>) {
    let mut near = Vec::new();
    streamer.grass_near(cam.position, detail, &mut near);
    let (mut out, mut runs): (Vec<GrassView>, Vec<(u32, u32)>) = Default::default();
    for (y, i, gd) in near {
        let key = (y, i);
        let centre = (gd.min + gd.max) * 0.5;
        if !frustum.sphere(centre, (gd.max - gd.min).length() * 0.5) {
            continue;
        }
        let dist = (centre - cam.position).length();
        match models.get_mut(&gd.archetype) {
            Some(ModelSlot::Ready(_, used)) => *used = frame,
            Some(_) => continue,
            None => {
                want_models.push((dist, gd.archetype));
                continue;
            }
        }
        // An edited batch draws its old instances until the new ones are up.
        let slot = slots.get_mut(&key);
        if slot.as_ref().is_none_or(|s| s.version != gd.version)
            && asked.get(&key) != Some(&gd.version)
        {
            want_grass.push((key, gd.version, gd.instances.clone()));
        }
        let Some(slot) = slot else { continue };
        slot.used = frame;
        // The cells in view and in range, as runs of instances.
        let size = gd.max - gd.min;
        let reach = gd.lod_dist * detail;
        let from = runs.len();
        for c in &slot.cells {
            let at = |q: [f32; 3]| gd.min + Vec3::new(size.x * q[0], size.y * q[1], size.z * q[2]);
            let (lo, hi) = (at(c.min), at(c.max));
            let centre = (lo + hi) * 0.5;
            let r = (hi - lo).length() * 0.5 + 2.;
            if (centre - cam.position).length() - r > reach || !frustum.sphere(centre, r) {
                continue;
            }
            // The shader's thinning at the cell's nearest: what it would drop further on is not
            // drawn.
            let near = ((centre - cam.position).length() - r).max(0.01);
            let shown = c.shown((gd.lod_dist / near).powi(2));
            match runs[from..].last_mut() {
                Some((s, n)) if *s + *n == c.start => *n += shown,
                _ if shown > 0 => runs.push((c.start, shown)),
                _ => {}
            }
        }
        if runs.len() > from {
            out.push(GrassView { gd, key, dist, runs: from..runs.len() });
        }
    }
    (out, runs)
}

/// A batch whose instances are to be uploaded: its key, version and instances.
pub(super) type GrassWanted = ((u32, u32), u32, std::sync::Arc<[[u32; 4]]>);

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::rt::tests::{Bench, Canvas, SIZE, constants, vertex};
    use crate::world_pass::FrameConstants;

    /// Quads of (centre, half sides, normal, corner cards) in one mesh, a part each.
    pub(crate) struct Quad {
        c: [f32; 3],
        pub(crate) u: [f32; 3],
        w: [f32; 3],
        n: [i8; 3],
        part: Part,
        /// Half the size of a card whose corners all stand at the centre.
        pub(crate) card: Option<[f32; 2]>,
    }

    pub(crate) fn quad(c: [f32; 3], u: [f32; 3], w: [f32; 3], n: [i8; 3], part: Part) -> Quad {
        Quad { c, u, w, n, part, card: None }
    }

    pub(crate) fn part(diffuse: &str) -> Part {
        Part { diffuse: tex(diffuse), bumpiness: 1., ..Default::default() }
    }

    fn tex(name: &str) -> Option<TexRef> {
        (!name.is_empty()).then(|| TexRef { hash: hash(name), embedded: true })
    }

    pub(crate) fn hash(name: &str) -> u32 {
        athanor_crypto::hash::joaat_lower(name.as_bytes())
    }

    /// A 16 bit float, for the cards' corners.
    fn to_half(x: f32) -> u16 {
        if x == 0. {
            return 0;
        }
        let e = x.abs().log2().floor();
        let m = ((x.abs() / e.exp2() - 1.) * 1024.) as u16;
        ((x < 0.) as u16) << 15 | ((e as i32 + 15) as u16) << 10 | m
    }

    /// A texture the alpha test needs or not, by a function of the texel.
    pub(crate) fn texture(
        b: &mut Bench,
        solid: &mut Vec<bool>,
        of: impl Fn(u32, u32) -> [u8; 4],
    ) -> GpuTexture {
        let px: Vec<u8> = (0..64u32).flat_map(|i| of(i % 8, i / 8)).collect();
        let f = DXGI_FORMAT_R8G8B8A8_UNORM;
        let mips = [SourceMip { bytes: &px, row_pitch: 32, rows: 8 }];
        let t = upload_texture(&b.device, &b.list, &mut b.staging, f, 8, 8, &mips).unwrap();
        let srv = b.heap.alloc().unwrap();
        texture_view(&b.device, &b.heap, srv, &t, f, 1);
        solid.resize(solid.len().max(srv as usize + 1), false);
        solid[srv as usize] = px.chunks(4).all(|p| p[3] > 100);
        GpuTexture { _tex: t.into(), srv, bytes: 0 }
    }

    pub(crate) fn model(
        b: &mut Bench,
        textures: Vec<(u32, GpuTexture)>,
        quads: &[Quad],
    ) -> ModelSlot {
        let (mut v, mut i, mut parts) = (Vec::new(), Vec::new(), Vec::new());
        for (k, q) in quads.iter().enumerate() {
            for (x, y) in [(-1f32, -1f32), (1., -1.), (1., 1.), (-1., 1.)] {
                let p = std::array::from_fn(|k| q.c[k] + q.u[k] * x + q.w[k] * y);
                let mut out = vertex(p, q.n, [x * 0.5 + 0.5, 0.5 - y * 0.5]);
                if let Some([w, h]) = q.card {
                    let corner = [to_half(w * x), to_half(h * y)];
                    out[36..38].copy_from_slice(&corner[0].to_le_bytes());
                    out[38..40].copy_from_slice(&corner[1].to_le_bytes());
                }
                v.extend(out);
            }
            i.extend([0u16, 1, 2, 0, 2, 3]);
            // Each part from its own first vertex, as the game's meshes are joined.
            parts.push(Part {
                first_index: k as u32 * 6,
                index_count: 6,
                base_vertex: k as u32 * 4,
                billboard: q.card.is_some(),
                ..q.part
            });
        }
        let vbytes = v.len() as u32;
        v.extend(i.iter().flat_map(|x| x.to_le_bytes()));
        let read = D3D12_RESOURCE_STATE_COMMON;
        let buf = upload_buffer(&b.device, &b.list, &mut b.staging, &v, read).unwrap();
        // SAFETY: a query on a live buffer.
        let va = unsafe { buf.GetGPUVirtualAddress() };
        let mesh = GpuMesh {
            _buffer: buf.into(),
            vbv: D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: va,
                SizeInBytes: vbytes,
                StrideInBytes: 40,
            },
            ibv: D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: va + vbytes as u64,
                SizeInBytes: v.len() as u32 - vbytes,
                Format: DXGI_FORMAT_R16_UINT,
            },
            parts,
            levels: Vec::new(),
            accel: None,
        };
        let mut embedded = textures;
        embedded.sort_unstable_by_key(|t| t.0);
        ModelSlot::Ready(
            Box::new(GpuModel {
                lods: [Some(mesh), None, None, None],
                lights: Vec::new(),
                bones: Vec::new(),
                sd: Vec::new(),
                hd: Vec::new(),
                hd_dist: 0.,
                lod_dist: [1e4; 4],
                bytes: 0,
                embedded,
                near: 0.,
                uv_clips: Vec::new(),
            }),
            0,
        )
    }

    pub(crate) fn item(archetype: u32, at: [f32; 3], cam: &Camera) -> DrawItem {
        DrawItem {
            archetype,
            transform: athanor_world::Mat4::translation(at[0], at[1], at[2]),
            distance: (Vec3::from_array(at) - cam.position).length(),
            radius: 3.,
            entity: EntityRef { ymap: 1, index: archetype },
            parent: None,
            tint: 0,
            lights: [0; 4],
            interior: false,
            casts_shadow: true,
        }
    }

    /// The mean colour of a square of 9 pixels.
    fn at(p: &[[f32; 4]], x: u32, y: u32) -> [f32; 3] {
        let mut c = [0f32; 3];
        for k in 0..81 {
            let t = p[((y + k / 9 - 4) * SIZE + x + k % 9 - 4) as usize];
            c.iter_mut().zip(t).for_each(|(a, b)| *a += b / 81.);
        }
        c
    }

    /// With every view taken, a mesh waits instead of ending the frame, and is built once some
    /// are free again.
    #[test]
    fn waits_for_a_view() {
        let Some(mut b) = Bench::new() else {
            eprintln!("no ray tracing device: skipped");
            return;
        };
        let cam = Camera::default();
        let mut solid = Vec::new();
        let white = texture(&mut b, &mut solid, |_, _| [255; 4]);
        let floor = texture(&mut b, &mut solid, |_, _| [150, 150, 150, 255]);
        let flat = quad([0.; 3], [30., 0., 0.], [0., 30., 0.], [0, 0, 127], part("floor"));
        let town = model(&mut b, vec![(hash("floor"), floor)], &[flat]);
        let mut models: HashMap<u32, ModelSlot> = HashMap::default();
        models.insert(1, town);
        b.submit();
        let mut env = Environment { renderer: Renderer::PathTraced, ..Default::default() };
        // Not DLSS: its library is one a process, and another test may be using it.
        env.tracing.denoiser = Denoiser::BuiltIn;
        let mut slots = HashMap::default();
        let items = [item(1, [0.; 3], &cam)];
        let none = HashMap::default();
        let (no_txds, no_names) = (HashMap::default(), HashMap::default());
        let textures = TexRead { textures: &none, txds: &no_txds, globals: &no_names, hd: false };
        let mut rays = Rays::default();
        while rays.tracer.is_none() {
            rays.next_frame(&b.device, &mut b.heap, &env, &mut models, &mut slots);
            assert_eq!(rays.no_tracer, None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut taken: Vec<u32> = std::iter::from_fn(|| b.heap.alloc_streamed()).collect();
        assert!(b.heap.excess() > 0 && b.heap.alloc().is_some());
        for frame in 1..=4 {
            if frame == 3 {
                taken.drain(..).for_each(|i| b.heap.release(i));
            }
            rays.next_frame(&b.device, &mut b.heap, &env, &mut models, &mut slots);
            let s = Scene {
                device: &b.device,
                cam: &cam,
                aspect: 1.,
                env: &env,
                items: &items,
                runs: &[(0, 1, FULL)],
                grass: &[],
                blades: &[],
                water: None,
                white: white.srv,
                solid: &solid,
                frame,
            };
            rays.build(&b.list, &mut b.heap, &s, &mut models, &mut slots, textures).unwrap();
            b.submit();
            let Some(ModelSlot::Ready(g, _)) = models.get(&1) else { unreachable!() };
            assert_eq!(g.lods[0].as_ref().unwrap().accel.is_some(), frame >= 3, "frame {frame}");
        }
    }

    /// Every kind of surface at once, by the way the world view takes: a floor, a red wall seen
    /// through a blue pane, a fence with holes, a pool, a tree card, grass, and a green lamp;
    /// first with the sun, then by the lamp alone.
    #[test]
    fn traces_every_kind_of_surface() {
        let Some(mut b) = Bench::new() else {
            eprintln!("no ray tracing device: skipped");
            return;
        };
        let origin = [3000., -1500., 20.];
        let cam = Camera {
            position: Vec3::new(origin[0], origin[1] - 12., origin[2] + 3.),
            yaw: 0.,
            pitch: -0.2,
            ..Default::default()
        };
        let mut solid = Vec::new();
        let plain = |c: [u8; 4]| move |_: u32, _: u32| c;
        let white = texture(&mut b, &mut solid, plain([255; 4]));
        let white_srv = white.srv;
        let up = [0, 0, 127];
        let front = [0, -127, 0];
        let floor = texture(&mut b, &mut solid, plain([150, 150, 150, 255]));
        let red = texture(&mut b, &mut solid, plain([200, 20, 20, 255]));
        let blue = texture(&mut b, &mut solid, plain([20, 20, 220, 128]));
        let bars = texture(&mut b, &mut solid, |x, _| [240, 200, 40, if x < 4 { 255 } else { 0 }]);
        let leaf = texture(&mut b, &mut solid, plain([30, 160, 30, 255]));
        let blade = texture(&mut b, &mut solid, plain([200, 255, 200, 255]));
        let town = model(
            &mut b,
            vec![
                (hash("floor"), floor),
                (hash("red"), red),
                (hash("blue"), blue),
                (hash("bars"), bars),
            ],
            &[
                quad([0.; 3], [30., 0., 0.], [0., 30., 0.], up, part("floor")),
                quad([-4., 2., 2.], [1.5, 0., 0.], [0., 0., 2.], front, part("red")),
                quad(
                    [-4., 0., 2.],
                    [0.75, 0., 0.],
                    [0., 0., 2.],
                    front,
                    Part { blend: Blend::Alpha, ..part("blue") },
                ),
                quad(
                    [4., 0., 1.5],
                    [1.5, 0., 0.],
                    [0., 0., 1.5],
                    front,
                    Part { blend: Blend::Cutout, ..part("bars") },
                ),
                quad(
                    [0., -5., 0.05],
                    [2., 0., 0.],
                    [0., 1., 0.],
                    up,
                    Part { water: Water::Surface, ripple: [1., 0.02, 1.], ..part("") },
                ),
            ],
        );
        let mut card = quad([0., 0., 1.5], [0.; 3], [0.; 3], front, part("leaf"));
        card.card = Some([0.75, 1.5]);
        let tree = model(&mut b, vec![(hash("leaf"), leaf)], &[card]);
        let tuft = quad([0., 0., 0.5], [0.2, 0., 0.], [0., 0., 0.5], front, part("blade"));
        let tuft = model(&mut b, vec![(hash("blade"), blade)], &[tuft]);
        let mut models: HashMap<u32, ModelSlot> = HashMap::default();
        models.extend([(1, town), (2, tree), (3, tuft)]);

        // A row of grass two metres right of the middle, in front of the fence.
        let blades: Vec<[u32; 4]> = (0..64u32)
            .map(|k| [(k * 1024) | 0x8000 << 16, 0x8080 << 16, 0xFFFF_FFFF, 255])
            .collect();
        // SAFETY: plain words.
        let bytes = unsafe { super::super::plain(&blades) };
        let common = D3D12_RESOURCE_STATE_COMMON;
        let buf = upload_buffer(&b.device, &b.list, &mut b.staging, bytes, common).unwrap();
        let mut slots: HashMap<(u32, u32), GrassSlot> = HashMap::default();
        slots.insert(
            (0, 0),
            GrassSlot {
                vbv: Default::default(),
                count: 64,
                used: 0,
                version: 0,
                cells: Vec::new(),
                view: None,
                _buf: buf.into(),
            },
        );
        let o = Vec3::from_array(origin);
        let gd = athanor_world::assets::GrassData {
            archetype: 3,
            min: o + Vec3::new(2., -4., 0.),
            max: o + Vec3::new(4., -3.5, 0.),
            scale_range: [1., 1., 0.],
            lod_dist: 100.,
            instances: blades.as_slice().into(),
            version: 0,
        };
        let grass = [GrassView { gd: &gd, key: (0, 0), dist: 9., runs: 0..1 }];

        let mut env = Environment { renderer: Renderer::PathTraced, ..Default::default() };
        env.tracing.denoiser = Denoiser::Accumulate;
        env.tracing.range = 100.;
        let lamp = GpuLight {
            position: [origin[0] - 1., origin[1] - 1., origin[2] + 2.5],
            falloff: 12.,
            colour: [2., 10., 2.],
            falloff_exponent: 32.,
            direction: [0., 0., -1.],
            kind: 1,
            cone_inner: 0.,
            cone_outer: 0.,
            extent: 0.,
            flags: 0,
            plane: [0.; 4],
        };
        let mut grid = Vec::new();
        let lamps = [lamp];
        super::super::lamps::lamp_grids(&lamps, cam.position, env.tracing.lamp_range, &mut grid);
        let items =
            [item(1, origin, &cam), item(2, [origin[0] + 0.5, origin[1] + 2., origin[2]], &cam)];
        let runs = [(0, 1, FULL), (1, 2, FULL)];
        let none = HashMap::default();
        let (no_txds, no_names) = (HashMap::default(), HashMap::default());
        let textures = TexRead { textures: &none, txds: &no_txds, globals: &no_names, hd: false };
        b.submit();
        let mut rays = Rays::default();
        let mut pictures = Vec::new();
        for (name, sun, denoiser, frames) in [
            ("surfaces-sun", 1., Denoiser::Accumulate, 24u32),
            ("surfaces-lamp", 0., Denoiser::Accumulate, 24),
            ("surfaces-built-in", 1., Denoiser::BuiltIn, 8),
        ] {
            env.tracing.denoiser = denoiser;
            let canvas = Canvas::new(&b);
            let mut left = frames;
            while left > 0 {
                rays.next_frame(&b.device, &mut b.heap, &env, &mut models, &mut slots);
                assert_eq!(rays.no_tracer, None);
                if rays.tracer.is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                let plan = rays.plan(&b.list, &env, (SIZE, SIZE), 1., true, 1, left as u64);
                let mut fc: FrameConstants =
                    constants(&cam, Vec3::new(-0.4, -0.7, 0.8).normalize());
                fc.light_col = [sun, sun, sun, 0.];
                fc.opts[2] = 1.;
                fc.sky[0] = sun;
                let (cb, off, dst) = b.staging.alloc(&b.device, 2048, 256).unwrap();
                // SAFETY: plain floats, smaller than the room for them.
                let bytes = unsafe { super::super::plain(std::slice::from_ref(&fc)) };
                dst[..bytes.len()].copy_from_slice(bytes);
                // SAFETY: a query on a live buffer.
                let cb = unsafe { cb.GetGPUVirtualAddress() } + off;
                let frame = 1000 - left as u64;
                let s = Scene {
                    device: &b.device,
                    cam: &cam,
                    aspect: 1.,
                    env: &env,
                    items: &items,
                    runs: &runs,
                    grass: &grass,
                    blades: &[(0, 64)],
                    water: None,
                    white: white_srv,
                    solid: &solid,
                    frame,
                };
                rays.build(&b.list, &mut b.heap, &s, &mut models, &mut slots, textures).unwrap();
                if plan.trace {
                    // SAFETY: plain words and floats.
                    let lights =
                        unsafe { [super::super::plain(&grid), super::super::plain(&lamps)] };
                    let (mut cables, mut want) = Default::default();
                    let views = rays
                        .trace(
                            &b.list,
                            &mut b.heap,
                            &mut b.staging,
                            &s,
                            &plan,
                            &models,
                            &slots,
                            textures,
                            Marks::default(),
                            (cb, lights, [NO_TEXTURE; 3], sun as u64),
                            &mut cables,
                            &mut want,
                        )
                        .unwrap();
                    canvas.bind(&b);
                    // SAFETY: the target is bound.
                    unsafe { rays.draw(&b.list, &b.heap, views, (SIZE, SIZE), &env) };
                    left -= 1;
                }
                rays.report(&env, &plan);
                b.submit();
            }
            assert_eq!(rays.status.tracing, None);
            // The town's two structures, the tree's and the blades.
            assert_eq!(rays.status.instances, 3 + 64);
            let p = canvas.read(&mut b, name);
            assert!(p.iter().flatten().all(|v| v.is_finite() && *v >= 0.), "{name}");
            pictures.push(p);
        }
        eprintln!("{:?}", rays.status);
        // By the sun: the wall red beside the pane and bluer behind it, the fence's bar there and
        // its gap not, the tree card green, and the pool darker than the floor.
        for p in [&pictures[0], &pictures[2]] {
            let (wall, pane) = (at(p, 78, 90), at(p, 45, 90));
            assert!(wall[0] > 2. * wall[2] && pane[2] > wall[2] * 1.5, "{wall:?} {pane:?}");
            let (bar, gap) = (at(p, 193, 105), at(p, 222, 88));
            assert!(bar[0] > 2. * bar[2] && gap[0] < 1.5 * gap[2], "{bar:?} {gap:?}");
            let leaf = at(p, 137, 105);
            assert!(leaf[1] > 2. * leaf[0] && leaf[1] > 2. * leaf[2], "{leaf:?}");
            let (pool, floor) = (at(p, 128, 176), at(p, 128, 210));
            assert!(pool[0] < 0.6 * floor[0], "{pool:?} {floor:?}");
        }
        // By the lamp: green on the floor under it, nothing in the sky.
        let (floor, sky) = (at(&pictures[1], 110, 145), at(&pictures[1], 128, 20));
        assert!(floor[1] > 3. * floor[0] && sky[1] < 1e-3, "{floor:?} {sky:?}");
        drop(white);
    }
}
