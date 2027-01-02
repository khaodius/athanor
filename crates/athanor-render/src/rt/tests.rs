use athanor_settings::{Denoiser, DlssMode, DlssModel, Tracing};
use athanor_world::{Camera, Vec3};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;

use super::*;
use crate::device::CpuFence;
use crate::gpu::{Descriptors, SourceMip, Staging, texture_view, upload_buffer, upload_texture};
use crate::ngx::{Generate, Ngx};
use crate::post::HDR_FORMAT;
use crate::world_pass::FrameConstants;

pub(crate) const SIZE: u32 = 256;

/// The shaders' text, hashed as `scripts/build-shaders.ps1` does: with line ends as `\n`.
#[test]
fn shaders_are_compiled_from_their_source() {
    use sha1::{Digest, Sha1};
    let src = [
        include_str!("../shaders/frame.hlsl"),
        include_str!("../shaders/storm.hlsl"),
        include_str!("shaders/scene.hlsl"),
        include_str!("shaders/light.hlsl"),
        include_str!("shaders/pathtrace.hlsl"),
        include_str!("shaders/filters.hlsl"),
        include_str!("shaders/geometry.hlsl"),
    ]
    .concat()
    .replace('\r', "");
    let hex: String = Sha1::digest(src.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        hex,
        include_str!("shaders/bin/source.sha1").trim(),
        "run scripts/build-shaders.ps1 after a change to the ray tracing shaders"
    );
}

pub(crate) fn vertex(p: [f32; 3], n: [i8; 3], uv: [f32; 2]) -> [u8; 40] {
    let mut v = [0u8; 40];
    for (k, x) in p.iter().enumerate() {
        v[k * 4..k * 4 + 4].copy_from_slice(&x.to_le_bytes());
    }
    v[12..16].copy_from_slice(&[n[0] as u8, n[1] as u8, n[2] as u8, 0]);
    v[16..20].copy_from_slice(&[255; 4]);
    v[20..24].copy_from_slice(&uv[0].to_le_bytes());
    v[24..28].copy_from_slice(&uv[1].to_le_bytes());
    v[28..32].copy_from_slice(&[127, 0, 0, 127]);
    v[32..36].copy_from_slice(&[255; 4]);
    v
}

/// A ground of 40 metres and a box of 2 floating above it, in one buffer.
fn mesh() -> (Vec<u8>, u32, [(u32, u32); 2]) {
    let (mut v, mut i) = (Vec::new(), Vec::new());
    let mut quad = |c: [f32; 3], u: [f32; 3], w: [f32; 3], n: [i8; 3]| {
        let base = (v.len() / 40) as u16;
        for (a, b) in [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)] {
            let p = std::array::from_fn(|k| c[k] + u[k] * a + w[k] * b);
            v.extend(vertex(p, n, [a, b]));
        }
        i.extend([0u16, 1, 2, 0, 2, 3].map(|k| base + k));
    };
    quad([0.; 3], [20., 0., 0.], [0., 20., 0.], [0, 0, 127]);
    for axis in 0..3 {
        for s in [-1f32, 1.] {
            let unit = |k: usize| std::array::from_fn(|j| (j == k % 3) as u8 as f32);
            let mut c = [0., 0., 3.];
            c[axis] += s;
            let mut n = [0i8; 3];
            n[axis] = (127. * s) as i8;
            quad(c, unit(axis + 1), unit(axis + 2), n);
        }
    }
    let first = v.len() as u32;
    v.extend(i.iter().flat_map(|x| x.to_le_bytes()));
    (v, first, [(0, 6), (6, 36)])
}

pub(crate) struct Bench {
    pub device: ID3D12Device,
    queue: ID3D12CommandQueue,
    alloc: ID3D12CommandAllocator,
    pub list: ID3D12GraphicsCommandList,
    fence: CpuFence,
    pub heap: Descriptors,
    pub staging: Staging,
}

impl Bench {
    pub fn new() -> Option<Self> {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain creation calls.
        unsafe {
            // As in the app: the debug layer, when it is installed.
            if std::env::var_os("ATHANOR_D3D12_DEBUG").is_some() {
                let mut debug: Option<ID3D12Debug> = None;
                match (D3D12GetDebugInterface(&mut debug), debug) {
                    (Ok(()), Some(d)) => d.EnableDebugLayer(),
                    _ => eprintln!("the D3D12 debug layer is not installed"),
                }
            }
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
            let device = device.unwrap();
            if let Err(e) = supported(&device) {
                eprintln!("no ray tracing here: {e}");
                return None;
            }
            let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
            let queue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() })
                .unwrap();
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(kind).unwrap();
            let list = device.CreateCommandList(0, kind, &alloc, None).unwrap();
            Some(Self {
                fence: CpuFence::new(&device).unwrap(),
                heap: Descriptors::new(&device, 4096).unwrap(),
                staging: Staging::new(&device, 4 << 20).unwrap(),
                device,
                queue,
                alloc,
                list,
            })
        }
    }

    pub fn submit(&mut self) {
        use windows::core::Interface;
        // SAFETY: the list is open; the wait lets everything be reused.
        unsafe {
            self.list.Close().unwrap();
            self.queue.ExecuteCommandLists(&[Some(self.list.cast().unwrap())]);
            self.fence.signal(&self.queue).unwrap();
            self.fence.wait().unwrap();
            let said = crate::device::debug_messages(&self.device);
            if !said.is_empty() {
                eprintln!("the debug layer:{said}");
            }
            super::alive(&self.device, "a frame").unwrap();
            self.alloc.Reset().unwrap();
            self.list.Reset(&self.alloc, None).unwrap();
        }
        self.staging.reset();
    }
}

pub(crate) fn half(h: u16) -> f32 {
    let (s, e, m) = (h >> 15, (h >> 10) & 31, h & 1023);
    let v = match e {
        0 => m as f32 * 2f32.powi(-24),
        31 => f32::NAN,
        _ => (1. + m as f32 / 1024.) * 2f32.powi(e as i32 - 15),
    };
    if s != 0 { -v } else { v }
}

/// A scene target to draw on and read back.
pub(crate) struct Canvas {
    pub size: u32,
    pub target: ID3D12Resource,
    pub depth: ID3D12Resource,
    back: ID3D12Resource,
    _heaps: [ID3D12DescriptorHeap; 2],
    pub rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub dsv: D3D12_CPU_DESCRIPTOR_HANDLE,
}

impl Canvas {
    pub fn new(b: &Bench) -> Self {
        Self::sized(b, SIZE)
    }

    pub fn sized(b: &Bench, size: u32) -> Self {
        let target = committed(
            &b.device,
            D3D12_HEAP_TYPE_DEFAULT,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: size as u64,
                Height: size,
                Format: HDR_FORMAT,
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..desc(1, false)
            },
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        )
        .unwrap();
        let depth =
            crate::device::depth_buffer(&b.device, size, size, DXGI_FORMAT_D32_FLOAT).unwrap();
        let back = readback(&b.device, (size * size * 8) as u64).unwrap();
        let heap = |kind| crate::device::descriptor_heap(&b.device, kind, 1).unwrap();
        let (rh, rtv, _) = heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        let (dh, dsv, _) = heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
        let (rtv, dsv) =
            (D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv }, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv });
        // SAFETY: views of live textures.
        unsafe {
            b.device.CreateRenderTargetView(&target, None, rtv);
            b.device.CreateDepthStencilView(&depth, None, dsv);
        }
        Self { size, target, depth, back, _heaps: [rh, dh], rtv, dsv }
    }

    pub fn bind(&self, b: &Bench) {
        let size = self.size;
        // SAFETY: the targets are live and in their states.
        unsafe {
            b.list.OMSetRenderTargets(1, Some(&self.rtv), false, Some(&self.dsv));
            b.list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: size as f32,
                Height: size as f32,
                MaxDepth: 1.,
                ..Default::default()
            }]);
            b.list.RSSetScissorRects(&[RECT {
                right: size as i32,
                bottom: size as i32,
                ..Default::default()
            }]);
        }
    }

    /// The picture, written to the folder `ATHANOR_TEST_PICTURES` names, if any.
    pub fn read(self, b: &mut Bench, name: &str) -> Vec<[f32; 4]> {
        let size = self.size;
        let (rt, src) = (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
        transition_now(&list4(&b.list).unwrap(), &self.target, rt, src);
        let mut foot = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        // SAFETY: the buffer holds the picture at its row pitch.
        unsafe {
            let d = self.target.GetDesc();
            b.device.GetCopyableFootprints(&d, 0, 1, 0, Some(&mut foot), None, None, None);
            let mut to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(self.back.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: foot },
            };
            let mut from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(self.target.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            b.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            std::mem::ManuallyDrop::drop(&mut to.pResource);
            std::mem::ManuallyDrop::drop(&mut from.pResource);
        }
        b.submit();
        let mut p = std::ptr::null_mut();
        // SAFETY: the copy is done; the buffer holds that many texels.
        let texels = unsafe {
            self.back.Map(0, None, Some(&mut p)).unwrap();
            std::slice::from_raw_parts(p.cast::<[u16; 4]>(), (size * size) as usize)
        };
        let out: Vec<[f32; 4]> = texels.iter().map(|t| t.map(half)).collect();
        if let Some(dir) = std::env::var_os("ATHANOR_TEST_PICTURES") {
            let mut ppm = format!("P6 {size} {size} 255\n").into_bytes();
            ppm.extend(
                out.iter().flat_map(|c| {
                    [0, 1, 2].map(|k| (c[k].clamp(0., 1.).powf(1. / 2.2) * 255.) as u8)
                }),
            );
            std::fs::write(std::path::Path::new(&dir).join(format!("{name}.ppm")), ppm).unwrap();
        }
        out
    }
}

/// Frame constants for a camera, under a plain sky with the sun at `sun`.
pub(crate) fn constants(cam: &Camera, sun: Vec3) -> FrameConstants {
    let (f, r) = (cam.forward(), cam.right());
    let u = r.cross(f);
    let t = (cam.fov_y * 0.5).tan();
    let v = |a: Vec3, k: f32| [a.x * k, a.y * k, a.z * k, 0.];
    FrameConstants {
        vp: cam.view_projection(1.).0,
        cam: [cam.position.x, cam.position.y, cam.position.z, 1.],
        light_dir: [sun.x, sun.y, sun.z, 1.],
        light_col: [1., 1., 1., 0.],
        ray_right: v(r, t),
        ray_up: v(u, t),
        ray_fwd: v(f, 1.),
        zenith: [0.2, 0.3, 0.6, 0.],
        zenith_transition: [0.2, 0.3, 0.6, 0.],
        zenith_constants: [0.5, 0.5, 0.5, 1.],
        azimuth_east: [0.4, 0.5, 0.6, 0.],
        azimuth_west: [0.4, 0.5, 0.6, 0.],
        azimuth_transition: [0.4, 0.5, 0.6, 0.5],
        sky: [1., 0., 0., 0.],
        sun_dir: [sun.x, sun.y, sun.z, 0.],
        sun_constants: [1.5, 2., 0., 0.],
        ..Default::default()
    }
}

/// What [`trace`] has DLSS do.
struct Dlss<'a> {
    ngx: &'a mut Ngx,
    mode: DlssMode,
    how: How,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum How {
    /// Ray Reconstruction of the traced picture.
    Rebuild,
    /// Super Resolution of the traced picture, after the built-in denoiser.
    Scale,
    /// Super Resolution of a finished picture and its depth, as the rasterizer's.
    Raster,
    /// Frame Generation: the last frame shown is one made between two.
    Generate,
}

/// Traces the scene for `frames` frames. Returns the picture, or with `flow` how far each pixel
/// moved in the last frame, as frame generation is told, and its depth.
fn trace(
    b: &mut Bench,
    settings: Tracing,
    frames: usize,
    move_by: f32,
    flow: bool,
    mut dlss: Option<Dlss>,
) -> Vec<[f32; 4]> {
    let (bytes, first_index, parts) = mesh();
    let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let vb = upload_buffer(&b.device, &b.list, &mut b.staging, &bytes, read).unwrap();
    let grey = [[128u8, 128, 128, 255]; 16].concat();
    let mips = [SourceMip { bytes: &grey, row_pitch: 16, rows: 4 }];
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let tex = upload_texture(&b.device, &b.list, &mut b.staging, format, 4, 4, &mips).unwrap();
    let (vb_view, tex_view) = (b.heap.alloc().unwrap(), b.heap.alloc().unwrap());
    raw_view(&b.device, &b.heap, vb_view, &vb, 0, bytes.len() as u64);
    texture_view(&b.device, &b.heap, tex_view, &tex, format, 1);
    let mut tracer = Tracer::new(&b.device).unwrap();
    // SAFETY: a query on a live buffer.
    let va = unsafe { vb.GetGPUVirtualAddress() };
    let mut mesh = MeshAccel {
        solid: None,
        blend: None,
        parts: vec![0, 1],
        solid_parts: 2,
        view: tracer.builder.arena.slot(&mut b.heap).unwrap(),
        cards: None,
    };
    let none = u32::MAX;
    let materials = parts.map(|(first, _)| Material {
        vb: vb_view,
        ib: first_index + first * 2,
        tex: tex_view,
        nrm: tex_view,
        spc: tex_view,
        tint: [none, 0],
        terrain: [none; 12],
        extra: [none, none, 0, 0],
        ..Default::default()
    });
    let canvas = Canvas::new(b);
    let sun = Vec3::new(0.3, 0.2, 1.).normalize();
    // Far from the origin, as the map's edges are.
    let origin = Vec3::new(4000., -2500., 30.);
    let lights = vec![0u8; 131_072];
    let (mut side, mut other, mut seen) = (None::<[Texture; 3]>, None::<Tracer>, None::<Camera>);
    for frame in 0..frames {
        let left = (frames - 1 - frame) as f32 * move_by;
        let cam = Camera {
            position: origin + Vec3::new(left, -9., 6.),
            yaw: 0.,
            pitch: -0.45,
            ..Default::default()
        };
        tracer.builder.arena.next_frame(&mut b.heap);
        let list = list4(&b.list).unwrap();
        tracer
            .builder
            .begin(&list, frame & 1, |_, f| {
                if let Some(r) = mesh.solid.as_mut() {
                    f(r);
                }
            })
            .unwrap();
        if mesh.solid.is_none() {
            let t = parts.map(|(first, count)| Triangles {
                vertices: va,
                stride: 40,
                vertex_count: first_index / 40,
                indices: Some((va + (first_index + first * 2) as u64, count)),
                opaque: true,
            });
            mesh.solid = Some(tracer.builder.build(&list, &t, Some((0, 0, false)), None).unwrap());
        }
        tracer.builder.end(&list);
        let words = constants(&cam, sun);
        let (cb, off, dst) = b.staging.alloc(&b.device, 2048, 256).unwrap();
        // SAFETY: plain words, smaller than the room for them.
        dst[..size_of::<FrameConstants>()].copy_from_slice(unsafe {
            std::slice::from_raw_parts((&raw const words).cast::<u8>(), size_of::<FrameConstants>())
        });
        let at = origin - cam.position;
        let instance = D3D12_RAYTRACING_INSTANCE_DESC {
            Transform: [1., 0., 0., at.x, 0., 1., 0., at.y, 0., 0., 1., at.z],
            _bitfield1: 1 << 24,
            _bitfield2: 0,
            AccelerationStructure: mesh.solid.as_ref().unwrap().va,
        };
        // SAFETY: a query on a live buffer.
        let constants_va = unsafe { cb.GetGPUVirtualAddress() } + off;
        let size = (SIZE, SIZE);
        let mut render = size;
        if let Some(d) = &mut dlss
            && matches!(d.how, How::Rebuild | How::Scale)
        {
            let rebuild = d.how == How::Rebuild;
            render = d.ngx.render_size(d.mode, rebuild, size);
            d.ngx.prepare(&b.list, rebuild, d.mode, DlssModel::Auto, render, size).unwrap();
            alive(&b.device, "preparing DLSS").unwrap();
        }
        let mut shown = tracer
            .render(
                &list,
                &mut b.heap,
                &mut b.staging,
                &Frame {
                    cam: &cam,
                    aspect: 1.,
                    constants: constants_va,
                    settings: &settings,
                    sky: true,
                    instances: &[instance],
                    records: &[Record::default()],
                    materials: &materials,
                    grass: &[],
                    lights: [&lights, &[0; 80]],
                    water: [none; 3],
                    render,
                    out: size,
                    mark: 1,
                },
                dlss.as_ref()
                    .filter(|d| matches!(d.how, How::Rebuild | How::Scale))
                    .map(|d| &*d.ngx),
            )
            .unwrap();
        assert_eq!(tracer.failed, None);
        alive(&b.device, "tracing").unwrap();
        if let Some(d) = &mut dlss
            && matches!(d.how, How::Raster | How::Generate)
        {
            // The rasterizer's side: the picture and its depth as textures of its own.
            let Bench { device, heap, staging, list: plain, .. } = &mut *b;
            let (arena, last) = (tracer.builder.arena.clone(), seen.replace(cam).unwrap_or(cam));
            let format = if d.how == How::Raster { HDR_FORMAT } else { DXGI_FORMAT_R8G8B8A8_UNORM };
            let made = side.get_or_insert_with(|| {
                [format, DXGI_FORMAT_R32_FLOAT, format]
                    .map(|f| Texture::new(device, &arena, heap, size, f).unwrap())
            });
            for (k, from) in [shown.0, shown.1].into_iter().enumerate() {
                made[k].write(&list);
                tracer.copy(&list, heap, from, made[k].uav.index, size);
                made[k].read(&list);
            }
            let [picture, depth, between] = made;
            if d.how == How::Raster {
                let model = DlssModel::Auto;
                d.ngx.prepare(plain, false, d.mode, model, size, size).unwrap();
                let other = other.get_or_insert_with(|| Tracer::new(device).unwrap());
                let deep = (&depth.res, depth.srv.index);
                let (n, c) = (&*d.ngx, &cam);
                shown.0 = other
                    .upscale(
                        &list,
                        heap,
                        staging,
                        n,
                        c,
                        1.,
                        constants_va,
                        &picture.res,
                        deep,
                        [0.; 2],
                        size,
                        size,
                    )
                    .unwrap()
                    .expect("a scaled picture");
                assert_eq!(other.failed, None);
            } else {
                let deep = depth.srv.index;
                tracer
                    .camera_motion(&list, heap, staging, &cam, 1., constants_va, deep, size, &last)
                    .unwrap();
                between.write(&list);
                let g = Generate {
                    frame: &picture.res,
                    depth: &depth.res,
                    motion: &tracer.flow().unwrap().res,
                    render: size,
                    jitter: [0.; 2],
                    cam: &cam,
                    last: &last,
                    aspect: 1.,
                    reset: frame == 0,
                };
                d.ngx.generate(plain, &g, &[&between.res]).unwrap();
                between.read(&list);
                shown.0 = between.srv.index;
            }
            alive(device, "DLSS on a finished picture").unwrap();
        }
        if flow {
            let last = Camera { position: cam.position + Vec3::new(move_by, 0., 0.), ..cam };
            let Bench { heap, staging, .. } = b;
            tracer
                .camera_motion(&list, heap, staging, &cam, 1., constants_va, shown.1, size, &last)
                .unwrap();
            shown.0 = tracer.flow().unwrap().srv.index;
        }
        canvas.bind(b);
        // SAFETY: the target is bound; the picture is readable.
        unsafe { tracer.draw(&b.list, &b.heap, shown, (SIZE, SIZE), true, true) };
        b.submit();
    }
    canvas.read(
        b,
        &format!(
            "{:?}-{frames}-{move_by}{}{}",
            settings.denoiser,
            if flow { "-flow" } else { "" },
            dlss.map_or(String::new(), |d| format!("-{:?}-{:?}", d.how, d.mode)),
        ),
    )
}

fn mean(p: &[[f32; 4]], x: std::ops::Range<u32>, y: std::ops::Range<u32>) -> f32 {
    let mut s = (0., 0.);
    for j in y {
        for i in x.clone() {
            let c = p[(j * SIZE + i) as usize];
            s = (s.0 + (c[0] + c[1] + c[2]) / 3., s.1 + 1.);
        }
    }
    s.0 / s.1
}

/// A box over a floor, traced with each denoiser, still and moving: no broken pixels, the box's
/// shadow on the floor, and the denoised pictures as bright as the averaged one.
#[test]
fn traces_a_box_over_a_floor() {
    let Some(mut b) = Bench::new() else {
        eprintln!("no ray tracing device: skipped");
        return;
    };
    let base = Tracing { denoiser: Denoiser::Accumulate, ..Default::default() };
    let exact = trace(&mut b, base, 48, 0., false, None);
    let built = Tracing { denoiser: Denoiser::BuiltIn, ..base };
    let still = trace(&mut b, built, 12, 0., false, None);
    let moving = trace(&mut b, built, 12, 0.05, false, None);
    for (name, p) in [("averaged", &exact), ("still", &still), ("moving", &moving)] {
        assert!(p.iter().flatten().all(|v| v.is_finite() && *v >= 0.), "{name}");
        let mut off = 0f32;
        for y in (0..SIZE).step_by(32) {
            for x in (0..SIZE).step_by(32) {
                let (a, e) = (mean(p, x..x + 32, y..y + 32), mean(&exact, x..x + 32, y..y + 32));
                off = off.max((a - e).abs() / e.max(0.05));
            }
        }
        let floor = mean(p, 20..40, 200..220);
        eprintln!("{name}: floor {floor:.3}, furthest from the average {:.1}%", off * 100.);
        assert!(floor > 0.2, "{name}: {floor}");
        assert!(off < 0.25, "{name}: {off}");
    }
}

/// The camera slides left: the ground's pixels came from the left of where they are, by as much
/// as its distance says, and the sky's stood still.
#[test]
fn tells_how_far_the_picture_moved() {
    let Some(mut b) = Bench::new() else {
        eprintln!("no ray tracing device: skipped");
        return;
    };
    let settings = Tracing { denoiser: Denoiser::BuiltIn, ..Default::default() };
    let p = trace(&mut b, settings, 2, 0.1, true, None);
    let cam = Camera { position: Vec3::new(0., -9., 6.), pitch: -0.45, ..Default::default() };
    for (x, y) in [(30u32, 220u32), (128, 240), (220, 200)] {
        // Where the pixel's ray meets the ground, seen from where the camera was.
        let nd = [(x as f32 + 0.5) / 128. - 1., 1. - (y as f32 + 0.5) / 128.];
        let t = (cam.fov_y * 0.5).tan();
        let up = cam.right().cross(cam.forward());
        let ray = cam.forward() + cam.right() * (nd[0] * t) + up * (nd[1] * t);
        let hit = cam.position + ray * (-cam.position.z / ray.z);
        let was = Camera { position: cam.position + Vec3::new(0.1, 0., 0.), ..cam };
        let m = was.view_projection(1.);
        let w = m.0[3][0] * hit.x + m.0[3][1] * hit.y + m.0[3][2] * hit.z + m.0[3][3];
        let c = m.transform_point(hit) * (1. / w);
        let want = [(c.x - nd[0]) * 128., (nd[1] - c.y) * 128.];
        let got = p[(y * SIZE + x) as usize];
        assert!(want[0] < -1., "{want:?}");
        for k in 0..2 {
            assert!((got[k] - want[k]).abs() < 0.05, "({x}, {y}): {got:?}, not {want:?}");
        }
    }
    assert!(p[128].iter().take(2).all(|v| v.abs() < 1e-3), "{:?}", p[128]);
}

#[test]
fn views_stay_inside_their_buffers() {
    // An odd number of 16 bit indices, in a buffer of just their size and in a shared one.
    assert_eq!(words(130, 0, 132), (0, 32));
    assert_eq!(words(1 << 20, 256, 132), (64, 33));
    assert_eq!(words(256, 256, 16), (64, 0));
}

/// Everything DLSS does, on a card that has it: Ray Reconstruction, Super Resolution of a traced
/// and of a drawn picture, and a frame made between two, each about as bright as the averaged
/// picture. Run with `ATHANOR_D3D12_DEBUG=1` the debug layer checks every call.
#[test]
fn dlss_scales_rebuilds_and_generates() {
    let Some(mut b) = Bench::new() else {
        eprintln!("no ray tracing device: skipped");
        return;
    };
    let _one = crate::ngx::ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut ngx = match Ngx::open(&b.device) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("skipped: {e:#}");
            return;
        }
    };
    let base = Tracing { denoiser: Denoiser::Accumulate, ..Default::default() };
    let built = Tracing { denoiser: Denoiser::BuiltIn, ..base };
    let auto = Tracing { denoiser: Denoiser::Auto, ..base };
    let exact = trace(&mut b, base, 48, 0., false, None);
    let mut bad = Vec::new();
    for (how, mode, settings) in [
        (How::Scale, DlssMode::Dlaa, built),
        (How::Scale, DlssMode::Quality, built),
        (How::Raster, DlssMode::Dlaa, built),
        (How::Rebuild, DlssMode::Dlaa, auto),
        (How::Rebuild, DlssMode::Performance, auto),
        (How::Generate, DlssMode::Off, built),
    ] {
        let without = match how {
            How::Rebuild => &ngx.no_rebuild,
            How::Generate => &ngx.no_generation,
            How::Scale | How::Raster => &ngx.no_scaling,
        };
        if let Some(why) = without {
            eprintln!("{how:?} skipped: {why}");
            continue;
        }
        let p = trace(&mut b, settings, 16, 0.02, false, Some(Dlss { ngx: &mut ngx, mode, how }));
        let mut off = 0f32;
        for y in (0..SIZE).step_by(32) {
            for x in (0..SIZE).step_by(32) {
                let a = mean(&p, x..x + 32, y..y + 32);
                // A generated frame holds what a screen shows: no brighter than white.
                let top = if how == How::Generate { 1. } else { f32::MAX };
                let shown: Vec<_> = exact.iter().map(|c| c.map(|v| v.min(top))).collect();
                let e = mean(&shown, x..x + 32, y..y + 32);
                off = off.max((a - e).abs() / e.max(0.05));
            }
        }
        let floor = mean(&p, 20..40, 200..220);
        eprintln!(
            "{how:?} {mode:?}: floor {floor:.3}, furthest from the average {:.1}%",
            off * 100.
        );
        if !p.iter().flatten().all(|v| v.is_finite()) || floor < 0.2 || off > 0.35 {
            bad.push((how, mode, floor, off));
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
    drop(ngx);
}
