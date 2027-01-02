//! The path tracer's frame: its resources, passes and history.

use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use athanor_settings::{Denoiser, Tracing};
use athanor_world::traffic::Mover;
use athanor_world::{Camera, Vec3};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::accel::{Arena, Builder, Slot};
use super::{buffer, committed, transition_now, uav_barrier};
use crate::device::{blob_bytes, compile, shader};
use crate::gpu::{Descriptors, Staging};
use crate::ngx::{Guides, Inputs, Ngx};
use crate::post::HDR_FORMAT;

/// `Material::flags`, as `scene.hlsl` names them.
pub mod flags {
    pub const EMISSIVE: u32 = 1;
    pub const NORMAL: u32 = 2;
    pub const SPEC: u32 = 4;
    pub const BLEND: u32 = 8;
    pub const TESTED: u32 = 16;
    pub const WATER: u32 = 32;
    pub const GRASS: u32 = 64;
    pub const TERRAIN: u32 = 128;
    pub const UV_ANIM: u32 = 256;
    pub const CARDS: u32 = 512;
    pub const WATER_QUADS: u32 = 1024;
}

/// Instance masks, as `scene.hlsl` names them.
pub const SOLID: u32 = 1;
pub const BLEND: u32 = 2;
pub const WATER: u32 = 4;
pub const GRASS: u32 = 8;

/// One part of a drawn mesh, as the shaders read it.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Material {
    pub vb: u32,
    pub ib: u32,
    pub vb_off: u32,
    pub flags: u32,
    pub tex: u32,
    pub nrm: u32,
    pub spc: u32,
    pub grass: u32,
    pub bump: f32,
    pub spec: f32,
    pub tint: [u32; 2],
    pub spec_mask: [f32; 3],
    pub grass_first: u32,
    pub terrain: [u32; 12],
    pub extra: [u32; 4],
    pub detail: [f32; 4],
}
const _: () = assert!(size_of::<Material>() == 144);

/// An instance's own values.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Record {
    pub highlight: f32,
    pub tint: u32,
    pub inside: u32,
    pub _pad: u32,
}

/// A run of a grass batch's blades, made into instances on the GPU.
#[derive(Debug, Clone, Copy)]
pub struct GrassBatch {
    /// The blades' view, the first and how many.
    pub view: u32,
    pub start: u32,
    pub count: u32,
    pub material: u32,
    pub blas: u64,
    /// The batch box's corner from the camera, and its size.
    pub min: [f32; 3],
    pub size: [f32; 3],
    /// How far it is drawn, and its own distance.
    pub reach: f32,
    pub base: f32,
    pub scale: [f32; 3],
}

/// The most things that move by themselves a frame's motion follows.
pub const MOST_MOVERS: usize = 32;

/// What a frame is traced from.
pub struct Frame<'a> {
    pub cam: &'a Camera,
    pub aspect: f32,
    /// The rasterizer's frame constants.
    pub constants: u64,
    pub settings: &'a Tracing,
    pub sky: bool,
    pub instances: &'a [D3D12_RAYTRACING_INSTANCE_DESC],
    pub records: &'a [Record],
    pub materials: &'a [Material],
    pub grass: &'a [GrassBatch],
    /// The lamp grids, then the lamps.
    pub lights: [&'a [u8]; 2],
    /// graphics.ytd's ripple and colour maps.
    pub water: [u32; 3],
    pub render: (u32, u32),
    pub out: (u32, u32),
    /// Changes when what is in the scene, its light or a setting does.
    pub mark: u64,
}

/// What the view's options came to, for the interface and the log.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    /// Why there is no path tracing, when it was asked for.
    pub tracing: Option<String>,
    /// Why there is no DLSS, and no frame generation.
    pub dlss: Option<String>,
    pub frame_gen: Option<String>,
    /// The graphics driver is compiling the shaders, for this many seconds.
    pub compiling: Option<u32>,
    /// The world is traced now; before, its structures are being built (the share done).
    pub traced: bool,
    pub ready: f32,
    /// What cleans up or scales the picture.
    pub denoiser: &'static str,
    pub render: (u32, u32),
    pub out: (u32, u32),
    pub instances: u32,
    pub structures: u64,
    /// The most frames the card can show for each drawn.
    pub most_frames: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    rel_vp: [[f32; 4]; 4],
    prev_vp: [[f32; 4]; 4],
    size: [u32; 2],
    jitter: [f32; 2],
    out: [u32; 2],
    mip_bias: f32,
    frame: u32,
    samples: u32,
    bounces: u32,
    lights: u32,
    flags: u32,
    sun: f32,
    sky: f32,
    bounced: f32,
    lamps: f32,
    emissive: f32,
    cutoff: f32,
    reflect: f32,
    clamp: f32,
    ambient: f32,
    ray_length: f32,
    near: f32,
    far: f32,
    lamp_radius: f32,
    cone: f32,
    history: f32,
    shadow_length: f32,
    water: [u32; 3],
    blades: u32,
    targets: [u32; 12],
}

const COMPOSED: u32 = 1;
const SKY: u32 = 2;
const REFLECT: u32 = 4;
const GRASS_SHADOWS: u32 = 8;
const GLASS: u32 = 16;

/// The textures by what they hold; the pairs swap each frame.
mod t {
    pub const COLOUR: usize = 0;
    pub const DEPTH: usize = 1;
    pub const NORMAL: usize = 3;
    pub const MOTION: usize = 5;
    pub const ALBEDO: usize = 6;
    pub const SPEC_ALBEDO: usize = 7;
    pub const SPEC_HIT: usize = 8;
    pub const DIFFUSE: usize = 9;
    pub const SPECULAR: usize = 10;
    pub const OVERLAY: usize = 11;
    pub const HIST_DIFFUSE: usize = 12;
    pub const HIST_SPECULAR: usize = 14;
    pub const MOMENTS: usize = 16;
    pub const BLUR: usize = 18;
    pub const MEAN: usize = 22;
    pub const OUT: usize = 24;
    pub const FLOW: usize = 26;
    pub const COUNT: usize = 27;
}

fn format(k: usize) -> DXGI_FORMAT {
    match k {
        t::DEPTH | 2 => DXGI_FORMAT_R32_FLOAT,
        t::MOTION | t::FLOW => DXGI_FORMAT_R16G16_FLOAT,
        t::ALBEDO | t::SPEC_ALBEDO => DXGI_FORMAT_R8G8B8A8_UNORM,
        t::SPEC_HIT => DXGI_FORMAT_R16_FLOAT,
        t::MEAN | 23 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        _ => HDR_FORMAT,
    }
}

const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0,
);
const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

/// A texture shaders read and write.
pub struct Texture {
    pub res: ID3D12Resource,
    pub srv: Slot,
    pub uav: Slot,
    pub size: (u32, u32),
    state: D3D12_RESOURCE_STATES,
    arena: Arc<Arena>,
}

impl Drop for Texture {
    fn drop(&mut self) {
        self.arena.retire(self.res.clone());
    }
}

impl Texture {
    pub fn new(
        device: &ID3D12Device,
        arena: &Arc<Arena>,
        heap: &mut Descriptors,
        size: (u32, u32),
        format: DXGI_FORMAT,
    ) -> Result<Self> {
        let res = committed(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: size.0.max(1) as u64,
                Height: size.1.max(1),
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            },
            READ,
        )?;
        let (srv, uav) = (arena.slot(heap)?, arena.slot(heap)?);
        crate::gpu::texture_view(device, heap, srv.index, &res, format, 1);
        // SAFETY: a view of a live texture into a slot of its own.
        unsafe { device.CreateUnorderedAccessView(&res, None, None, heap.cpu(uav.index)) };
        Ok(Self { res, srv, uav, size, state: READ, arena: arena.clone() })
    }

    pub fn to(&mut self, list: &ID3D12GraphicsCommandList4, state: D3D12_RESOURCE_STATES) {
        if self.state != state {
            transition_now(list, &self.res, self.state, state);
            self.state = state;
        } else if state == WRITE {
            uav_barrier(list, Some(&self.res));
        }
    }

    pub fn read(&mut self, list: &ID3D12GraphicsCommandList4) {
        self.to(list, READ);
    }

    pub fn write(&mut self, list: &ID3D12GraphicsCommandList4) {
        self.to(list, WRITE);
    }
}

/// The compiled shaders, in the order of [`Pass`].
const SHADERS: [&[u8]; 10] = [
    include_bytes!("shaders/bin/pathtrace.dxil"),
    include_bytes!("shaders/bin/temporal.dxil"),
    include_bytes!("shaders/bin/atrous.dxil"),
    include_bytes!("shaders/bin/compose.dxil"),
    include_bytes!("shaders/bin/accumulate.dxil"),
    include_bytes!("shaders/bin/taa.dxil"),
    include_bytes!("shaders/bin/motion.dxil"),
    include_bytes!("shaders/bin/copy.dxil"),
    include_bytes!("shaders/bin/grass.dxil"),
    include_bytes!("shaders/bin/cards.dxil"),
];

#[derive(Clone, Copy)]
enum Pass {
    Trace,
    Temporal,
    Atrous,
    Compose,
    Accumulate,
    Taa,
    Motion,
    Copy,
    Grass,
    Cards,
}

/// Root constants of the small passes.
const WORDS: u32 = 32;

/// A buffer in video memory that grows.
#[derive(Default)]
struct Growing(Option<(ID3D12Resource, u64)>);

impl Growing {
    fn fit(&mut self, device: &ID3D12Device, arena: &Arena, need: u64) -> Result<&ID3D12Resource> {
        if self.0.as_ref().is_none_or(|b| b.1 < need) {
            let size = (need + need / 2).next_multiple_of(1 << 16);
            let made = buffer(device, size, D3D12_RESOURCE_STATE_COMMON, true)?;
            if let Some((old, _)) = self.0.replace((made, size)) {
                arena.retire(old);
            }
        }
        Ok(&self.0.as_ref().unwrap().0)
    }
}

/// The camera a frame was seen from.
#[derive(Clone, Copy)]
struct Seen {
    cam: Camera,
    aspect: f32,
    render: (u32, u32),
    out: (u32, u32),
    /// Whether the built-in denoiser ran, and so left its history.
    denoised: bool,
    scaled: bool,
}

pub struct Tracer {
    device: ID3D12Device,
    pub builder: Builder,
    root: ID3D12RootSignature,
    psos: Vec<ID3D12PipelineState>,
    screen: (ID3D12RootSignature, ID3D12PipelineState),
    tex: [Option<Texture>; t::COUNT],
    data: Growing,
    descs: Growing,
    last: Option<Seen>,
    /// Frames averaged so far, and what they were of.
    mean: (u32, u64),
    frame: u32,
    constants: Constants,
    constants_va: u64,
    frame_va: u64,
    pub status: Status,
    /// Why DLSS failed just now; the picture was scaled without it.
    pub failed: Option<String>,
    /// What moves by itself this frame.
    pub movers: Vec<Mover>,
}

/// A low-discrepancy point under one pixel, from its middle.
fn jitter(i: u32) -> [f32; 2] {
    let halton = |mut i: u32, b: u32| {
        let (mut f, mut r) = (1f32, 0f32);
        while i > 0 {
            f /= b as f32;
            r += f * (i % b) as f32;
            i /= b;
        }
        r
    };
    [halton(i + 1, 2) - 0.5, halton(i + 1, 3) - 0.5]
}

/// This frame's shift of the image, in the render's pixels: enough points for each output
/// pixel to be covered eight times over.
pub fn frame_jitter(frame: u32, render: (u32, u32), out: (u32, u32)) -> [f32; 2] {
    let up = out.0 as f32 / render.0.max(1) as f32;
    jitter(frame % ((8. * up * up).ceil() as u32).clamp(32, 512))
}

fn root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature> {
    let all = D3D12_SHADER_VISIBILITY_ALL;
    let range = |ty, space| D3D12_DESCRIPTOR_RANGE {
        RangeType: ty,
        NumDescriptors: u32::MAX,
        BaseShaderRegister: 0,
        RegisterSpace: space,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let ranges = [
        range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1),
        range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 3),
        range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1),
    ];
    let view = |ty, reg, space| D3D12_ROOT_PARAMETER {
        ParameterType: ty,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: reg, RegisterSpace: space },
        },
        ShaderVisibility: all,
    };
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: WORDS,
                },
            },
            ShaderVisibility: all,
        },
        view(D3D12_ROOT_PARAMETER_TYPE_CBV, 1, 0),
        view(D3D12_ROOT_PARAMETER_TYPE_CBV, 2, 0),
        view(D3D12_ROOT_PARAMETER_TYPE_SRV, 0, 2),
        view(D3D12_ROOT_PARAMETER_TYPE_SRV, 1, 2),
        view(D3D12_ROOT_PARAMETER_TYPE_SRV, 2, 2),
        view(D3D12_ROOT_PARAMETER_TYPE_SRV, 3, 2),
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: ranges.len() as u32,
                    pDescriptorRanges: ranges.as_ptr(),
                },
            },
            ShaderVisibility: all,
        },
        view(D3D12_ROOT_PARAMETER_TYPE_UAV, 0, 2),
    ];
    let sampler = |reg, filter, address| D3D12_STATIC_SAMPLER_DESC {
        Filter: filter,
        AddressU: address,
        AddressV: address,
        AddressW: address,
        MipLODBias: 0.,
        MaxAnisotropy: 8,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        BorderColor: D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK,
        MinLOD: 0.,
        MaxLOD: f32::MAX,
        ShaderRegister: reg,
        RegisterSpace: 0,
        ShaderVisibility: all,
    };
    let (wrap, edge) = (D3D12_TEXTURE_ADDRESS_MODE_WRAP, D3D12_TEXTURE_ADDRESS_MODE_CLAMP);
    let samplers = [
        sampler(0, D3D12_FILTER_ANISOTROPIC, wrap),
        sampler(1, D3D12_FILTER_MIN_MAG_MIP_LINEAR, edge),
        sampler(2, D3D12_FILTER_MIN_MAG_MIP_LINEAR, wrap),
    ];
    sign(device, &params, &samplers, D3D12_ROOT_SIGNATURE_FLAG_NONE)
}

fn sign(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    flags: D3D12_ROOT_SIGNATURE_FLAGS,
) -> Result<ID3D12RootSignature> {
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: samplers.len() as u32,
        pStaticSamplers: samplers.as_ptr(),
        Flags: flags,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    // SAFETY: every pointer in `desc` outlives the call.
    unsafe {
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut err))
            .with_context(|| {
                err.as_ref()
                    .map(|e| String::from_utf8_lossy(blob_bytes(e)).into_owned())
                    .unwrap_or_default()
            })?;
        let blob = blob.ok_or_else(|| anyhow!("no ray tracing root signature"))?;
        Ok(device.CreateRootSignature(0, blob_bytes(&blob))?)
    }
}

/// The traced picture and its depth, drawn into the rasterizer's scene for what follows.
const SCREEN: &str = r#"
cbuffer P : register(b0) { uint4 p; };
Texture2D colour : register(t0);
Texture2D<float> depth : register(t1);
float4 vs(uint id : SV_VertexID) : SV_Position {
    return float4(float2((id << 1) & 2, id & 2) * float2(2, -2) + float2(-1, 1), 0, 1);
}
// p: the size drawn at; z 1 with high dynamic range, w 1 when the sky was traced too.
float4 ps(float4 at : SV_Position, out float z : SV_Depth) : SV_Target {
    uint w, h;
    depth.GetDimensions(w, h);
    z = depth.Load(int3(at.xy * float2(w, h) / p.xy, 0));
    colour.GetDimensions(w, h);
    float3 c = colour.Load(int3(at.xy * float2(w, h) / p.xy, 0)).rgb;
    if (p.z == 0) c = saturate(c);
    return float4(c, p.w != 0 || z > 0 ? 1 : 0);
}
"#;

fn screen(device: &ID3D12Device) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    let ranges = [0, 1].map(|reg| D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: reg,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    });
    let table = |r: &D3D12_DESCRIPTOR_RANGE| D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                NumDescriptorRanges: 1,
                pDescriptorRanges: r,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
    };
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
        table(&ranges[0]),
        table(&ranges[1]),
    ];
    let root = sign(device, &params, &[], D3D12_ROOT_SIGNATURE_FLAG_NONE)?;
    let (vs, ps) = (compile(SCREEN, "vs", "vs_5_0")?, compile(SCREEN, "ps", "ps_5_0")?);
    let mut blend = D3D12_BLEND_DESC::default();
    blend.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
    let mut rtv = [DXGI_FORMAT_UNKNOWN; 8];
    rtv[0] = HDR_FORMAT;
    let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
        VS: shader(&vs),
        PS: shader(&ps),
        BlendState: blend,
        SampleMask: u32::MAX,
        RasterizerState: D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: D3D12_CULL_MODE_NONE,
            DepthClipEnable: true.into(),
            ..Default::default()
        },
        DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
            DepthEnable: true.into(),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
            DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            ..Default::default()
        },
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: 1,
        RTVFormats: rtv,
        DSVFormat: DXGI_FORMAT_D32_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    // SAFETY: the description and everything it points to outlive the call.
    let p = unsafe { device.CreateGraphicsPipelineState(&desc) };
    drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
    Ok((root, p.map_err(|e| anyhow!("{e}{}", crate::device::debug_messages(device)))?))
}

/// The bytes of plain values.
fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    // SAFETY: only called on `repr(C)` structs of words, without padding.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), size_of_val(v)) }
}

impl Tracer {
    pub fn new(device: &ID3D12Device) -> Result<Self> {
        let device5 = super::supported(device)?;
        let root = root_signature(device)?;
        // Side by side: the path tracer's takes a driver a while.
        let made: Vec<Result<ID3D12PipelineState>> = {
            use rayon::prelude::*;
            let (device, root) = (Shared(device.clone()), Shared(root.clone()));
            let (device, root) = (&device, &root);
            SHADERS
                .par_iter()
                .map(|code| {
                    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::ManuallyDrop::new(Some(root.0.clone())),
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: code.as_ptr().cast(),
                            BytecodeLength: code.len(),
                        },
                        ..Default::default()
                    };
                    let at = std::time::Instant::now();
                    // SAFETY: the description and the shader outlive the call.
                    let p = unsafe { device.0.CreateComputePipelineState(&desc) };
                    let (size, took) = (code.len(), at.elapsed().as_secs_f32());
                    if took > 1. {
                        log::info!("ray tracing: a shader of {size} bytes took {took:.1} s");
                    }
                    drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
                    p.map_err(|e| anyhow!("{e}{}", crate::device::debug_messages(&device.0)))
                })
                .collect()
        };
        let psos = made.into_iter().collect::<Result<_>>().context("the ray tracing shaders")?;
        Ok(Self {
            builder: Builder::new(&device5, device)?,
            screen: screen(device)?,
            device: device.clone(),
            root,
            psos,
            tex: Default::default(),
            data: Growing::default(),
            descs: Growing::default(),
            last: None,
            mean: (0, 0),
            frame: 0,
            constants: Constants::default(),
            constants_va: 0,
            frame_va: 0,
            status: Status::default(),
            failed: None,
            movers: Vec::new(),
        })
    }

    /// Forgets the frames before: the next stands alone.
    pub fn forget(&mut self) {
        self.last = None;
        self.mean = (0, 0);
    }

    /// Gives the textures' memory back.
    pub fn release(&mut self) {
        self.tex = Default::default();
        self.builder.forget();
        self.forget();
    }

    fn make(&mut self, heap: &mut Descriptors, k: usize, size: (u32, u32)) -> Result<()> {
        if self.tex[k].as_ref().is_none_or(|x| x.size != size) {
            self.tex[k] = None;
            self.tex[k] =
                Some(Texture::new(&self.device, &self.builder.arena, heap, size, format(k))?);
        }
        Ok(())
    }

    fn at(&mut self, k: usize) -> &mut Texture {
        self.tex[k].as_mut().expect("made at the frame's start")
    }

    fn srv(&self, k: usize) -> u32 {
        self.tex[k].as_ref().map_or(u32::MAX, |x| x.srv.index)
    }

    fn uav(&self, k: usize) -> u32 {
        self.tex[k].as_ref().map_or(u32::MAX, |x| x.uav.index)
    }

    /// Sets every binding the passes share: at the start, and after NVIDIA's library, which
    /// leaves the list's state as it likes.
    fn bind(&self, list: &ID3D12GraphicsCommandList4, heap: &Descriptors) {
        // SAFETY: the caller's list is open; the heap and signature outlive the frame.
        unsafe {
            list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetComputeRootConstantBufferView(1, self.frame_va);
            list.SetComputeRootConstantBufferView(2, self.constants_va);
            list.SetComputeRootDescriptorTable(7, heap.gpu(0));
        }
    }

    /// Binds what moves on its own, for a motion pass without a traced frame's tables.
    fn bind_movers(&self, list: &ID3D12GraphicsCommandList4, staging: &mut Staging) -> Result<()> {
        let b = bytes(&self.movers[..self.movers.len().min(MOST_MOVERS)]);
        let (buf, off, dst) = staging.alloc(&self.device, b.len().max(16) as u64, 256)?;
        dst[..b.len()].copy_from_slice(b);
        // SAFETY: as in `bind`; staging memory is readable by shaders and outlives the frame.
        unsafe { list.SetComputeRootShaderResourceView(3, buf.GetGPUVirtualAddress() + off) };
        Ok(())
    }

    fn run(&self, list: &ID3D12GraphicsCommandList4, pass: Pass, words: &[u32], size: (u32, u32)) {
        // SAFETY: as in `bind`.
        unsafe {
            list.SetPipelineState(&self.psos[pass as usize]);
            if !words.is_empty() {
                list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            }
            list.Dispatch(size.0.div_ceil(8), size.1.div_ceil(8), 1);
        }
    }

    /// The frame's own constants, for the camera, the sizes and the settings; keeps the camera
    /// for the next. Returns whether the last frame's pictures line up with this one.
    #[allow(clippy::too_many_arguments)]
    fn begin(
        &mut self,
        staging: &mut Staging,
        cam: &Camera,
        aspect: f32,
        render: (u32, u32),
        out: (u32, u32),
        shift: [f32; 2],
        fill: impl FnOnce(&mut Constants),
    ) -> Result<bool> {
        let here = Camera { position: Vec3::ZERO, ..*cam };
        let kept = self.last.filter(|l| {
            l.render == render
                && l.out == out
                && l.cam.projection == cam.projection
                && (l.cam.position - cam.position).length() < 50.
                && l.cam.forward().dot(cam.forward()) > 0.5
        });
        let prev = kept.map_or(here.view_projection(aspect), |l| {
            Camera { position: l.cam.position - cam.position, ..l.cam }.view_projection(l.aspect)
        });
        let mut c = Constants {
            rel_vp: here.view_projection(aspect).0,
            prev_vp: prev.0,
            size: [render.0, render.1],
            jitter: shift,
            out: [out.0, out.1],
            mip_bias: (render.0 as f32 / out.0.max(1) as f32).min(1.).log2(),
            frame: self.frame,
            near: cam.near,
            far: cam.far,
            cone: 2. * (cam.fov_y * 0.5).tan() / render.1 as f32,
            ..Default::default()
        };
        c.targets[11] = self.movers.len().min(MOST_MOVERS) as u32;
        fill(&mut c);
        self.constants = c;
        let (b, off, dst) = staging.alloc(&self.device, size_of::<Constants>() as u64, 256)?;
        dst.copy_from_slice(bytes(std::slice::from_ref(&c)));
        // SAFETY: a query on a live buffer.
        self.constants_va = unsafe { b.GetGPUVirtualAddress() } + off;
        self.last = Some(Seen { cam: *cam, aspect, render, out, denoised: false, scaled: false });
        Ok(kept.is_some())
    }

    /// Turns a mesh's tree cards to the camera: `rows` are the entity's, its position from the
    /// camera. The positions are left writable.
    pub fn turn_cards(
        &self,
        list: &ID3D12GraphicsCommandList4,
        heap: &Descriptors,
        positions: &ID3D12Resource,
        view: u32,
        vertices: u32,
        rows: &[[f32; 4]; 3],
    ) {
        let mut w = [0u32; 16];
        w[..3].copy_from_slice(&[view, vertices, 0]);
        for (k, r) in rows.iter().enumerate() {
            w[4 + k * 4..8 + k * 4].copy_from_slice(&r.map(f32::to_bits));
        }
        // SAFETY: the caller's list is open; the buffer holds a position a vertex.
        unsafe {
            list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetComputeRootDescriptorTable(7, heap.gpu(0));
            list.SetPipelineState(&self.psos[Pass::Cards as usize]);
            list.SetComputeRoot32BitConstants(0, w.len() as u32, w.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(8, positions.GetGPUVirtualAddress());
            list.Dispatch(vertices.div_ceil(64), 1, 1);
        }
    }

    /// Room for a mesh's turned positions.
    pub fn card_positions(&self, vertices: u32) -> Result<ID3D12Resource> {
        buffer(&self.device, vertices as u64 * 12, D3D12_RESOURCE_STATE_COMMON, true)
    }

    /// Traces a frame. The structures its instances name are built. Afterwards [`Self::draw`]
    /// puts the picture on the bound target.
    pub fn render(
        &mut self,
        list: &ID3D12GraphicsCommandList4,
        heap: &mut Descriptors,
        staging: &mut Staging,
        f: &Frame,
        ngx: Option<&Ngx>,
    ) -> Result<(u32, u32)> {
        let s = f.settings;
        self.frame = self.frame.wrapping_add(1);
        let cur = (self.frame & 1) as usize;
        let was = 1 - cur;
        let accumulate = s.denoiser == Denoiser::Accumulate;
        let ngx = ngx.filter(|_| !accumulate);
        let rebuild = ngx.is_some_and(Ngx::rebuilds);
        // Ray Reconstruction and the plain average take the composed picture; the built-in
        // denoiser the light apart from the surfaces.
        let composed = accumulate || rebuild;
        let (render, out) = (f.render, f.out);
        for k in [t::DEPTH, t::DEPTH + 1, t::NORMAL, t::NORMAL + 1, t::MOTION, t::ALBEDO] {
            self.make(heap, k, render)?;
        }
        for k in [t::COLOUR, t::SPEC_ALBEDO] {
            self.make(heap, k, render)?;
        }
        let (depth, normal) = (t::DEPTH + cur, t::NORMAL + cur);
        for k in t::DIFFUSE..t::MEAN {
            if composed {
                self.tex[k] = None;
            } else {
                self.make(heap, k, render)?;
            }
        }
        for k in [t::MEAN, t::MEAN + 1] {
            if accumulate {
                self.make(heap, k, render)?;
            } else {
                self.tex[k] = None;
            }
        }
        if rebuild {
            self.make(heap, t::SPEC_HIT, render)?;
        }
        if accumulate {
            self.tex[t::OUT] = None;
            self.tex[t::OUT + 1] = None;
        } else {
            self.make(heap, t::OUT, out)?;
            self.make(heap, t::OUT + 1, out)?;
        }
        if self.mean.1 != f.mark || self.last.is_none_or(|l| l.cam != *f.cam || l.render != render)
        {
            self.mean = (0, f.mark);
        }
        let shift = if accumulate {
            jitter(self.mean.0 % 4096)
        } else {
            frame_jitter(self.frame, render, out)
        };
        let last = self.last;
        let targets = [
            self.uav(t::COLOUR),
            self.uav(depth),
            self.uav(t::MOTION),
            self.uav(normal),
            self.uav(t::ALBEDO),
            self.uav(t::SPEC_ALBEDO),
            self.uav(t::SPEC_HIT),
            self.uav(t::DIFFUSE),
            self.uav(t::SPECULAR),
            self.uav(t::OVERLAY),
            (f.lights[0].len() + f.lights[1].len()) as u32,
            self.movers.len().min(MOST_MOVERS) as u32,
        ];
        let kept = self.begin(staging, f.cam, f.aspect, render, out, shift, |c| {
            c.samples = s.samples;
            c.bounces = s.bounces;
            c.lights = s.lights;
            c.flags = [
                (composed, COMPOSED),
                (f.sky, SKY),
                (s.reflections, REFLECT),
                (s.grass_shadows, GRASS_SHADOWS),
                (s.glass_reflections, GLASS),
            ]
            .iter()
            .map(|&(on, bit)| if on { bit } else { 0 })
            .sum();
            c.sun = (s.sun_size * 0.5).to_radians();
            c.sky = s.sky;
            c.bounced = s.bounced;
            c.lamps = s.lamps;
            c.emissive = s.emissive;
            c.cutoff = s.roughness_cutoff;
            c.reflect = s.reflection_strength;
            c.clamp = s.clamp;
            c.ambient = s.ambient;
            c.ray_length = s.ray_length;
            c.lamp_radius = s.lamp_size;
            c.history = s.history as f32;
            c.shadow_length = s.shadow_length;
            c.water = f.water;
            c.targets = targets;
        })?;

        // The frame's tables, into video memory: rays read them from everywhere.
        let blades: u32 = f.grass.iter().map(|g| g.count).sum();
        let count = f.instances.len() as u32 + blades;
        let moving = bytes(&self.movers[..self.movers.len().min(MOST_MOVERS)]);
        let parts = [bytes(f.materials), bytes(f.records), f.lights[0], f.lights[1], moving];
        let mut at = [0u64; 5];
        let mut total = 0u64;
        for (k, p) in parts.iter().enumerate() {
            // The lights follow their grid directly, and what moves follows them.
            if k < 3 {
                total = total.next_multiple_of(256);
            }
            at[k] = total;
            total += p.len() as u64;
        }
        total = total.max(256);
        let arena = self.builder.arena.clone();
        let (src, src_off, dst) = staging.alloc(&self.device, total, 256)?;
        for (p, &o) in parts.iter().zip(&at) {
            dst[o as usize..o as usize + p.len()].copy_from_slice(p);
        }
        let data = self.data.fit(&self.device, &arena, total)?.clone();
        let desc_bytes = (count.max(1) as u64) * 64;
        let descs = self.descs.fit(&self.device, &arena, desc_bytes)?.clone();
        let copy = D3D12_RESOURCE_STATE_COPY_DEST;
        let input = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        // SAFETY: both buffers have room; buffers start each list in the common state, which
        // promotes to the copy's.
        unsafe { list.CopyBufferRegion(&data, 0, &src, src_off, total) };
        transition_now(list, &data, copy, input);
        let own = bytes(f.instances);
        if !own.is_empty() {
            let (b, off, dst) = staging.alloc(&self.device, own.len() as u64, 64)?;
            dst.copy_from_slice(own);
            // SAFETY: as above.
            unsafe { list.CopyBufferRegion(&descs, 0, &b, off, own.len() as u64) };
        }
        self.frame_va = f.constants;
        self.bind(list, heap);
        // SAFETY: queries on live buffers.
        let (data_va, descs_va) =
            unsafe { (data.GetGPUVirtualAddress(), descs.GetGPUVirtualAddress()) };
        if f.grass.is_empty() {
            if !own.is_empty() {
                transition_now(list, &descs, copy, input);
            }
        } else {
            if !own.is_empty() {
                transition_now(list, &descs, copy, WRITE);
            }
            let mut to = f.instances.len() as u32;
            // SAFETY: each run writes its own descriptions inside the buffer.
            unsafe {
                list.SetPipelineState(&self.psos[Pass::Grass as usize]);
                list.SetComputeRootUnorderedAccessView(8, descs_va);
                for g in f.grass {
                    let b = f32::to_bits;
                    let w = [
                        g.view,
                        g.start,
                        g.count,
                        to,
                        g.material,
                        GRASS,
                        g.blas as u32,
                        (g.blas >> 32) as u32,
                        b(g.min[0]),
                        b(g.min[1]),
                        b(g.min[2]),
                        b(g.reach),
                        b(g.size[0]),
                        b(g.size[1]),
                        b(g.size[2]),
                        b(g.base),
                        b(g.scale[0]),
                        b(g.scale[1]),
                        b(g.scale[2]),
                        0,
                    ];
                    list.SetComputeRoot32BitConstants(0, w.len() as u32, w.as_ptr().cast(), 0);
                    list.Dispatch(g.count.div_ceil(64), 1, 1);
                    to += g.count;
                }
            }
            transition_now(list, &descs, WRITE, input);
        }
        let scene = self.builder.scene(list, descs_va, count)?;

        // The paths.
        let written: &[usize] = if rebuild {
            &[t::COLOUR, t::MOTION, t::ALBEDO, t::SPEC_ALBEDO, t::SPEC_HIT]
        } else if composed {
            &[t::COLOUR, t::MOTION, t::ALBEDO, t::SPEC_ALBEDO]
        } else {
            &[t::MOTION, t::ALBEDO, t::SPEC_ALBEDO, t::DIFFUSE, t::SPECULAR, t::OVERLAY]
        };
        for &k in written.iter().chain(&[depth, normal]) {
            self.at(k).write(list);
        }
        // SAFETY: every view is of a live buffer in a readable state.
        unsafe {
            list.SetComputeRootShaderResourceView(3, data_va + at[2]);
            list.SetComputeRootShaderResourceView(4, data_va + at[1]);
            list.SetComputeRootShaderResourceView(5, data_va + at[0]);
            list.SetComputeRootShaderResourceView(6, scene);
        }
        self.run(list, Pass::Trace, &[], render);
        for &k in written.iter().chain(&[depth, normal]) {
            self.at(k).read(list);
        }

        let shown;
        if accumulate {
            let (from, to) = (t::MEAN + was, t::MEAN + cur);
            self.at(to).write(list);
            let w = [self.srv(t::COLOUR), self.srv(from), self.uav(to), self.mean.0];
            self.run(list, Pass::Accumulate, &w, render);
            self.at(to).read(list);
            self.mean.0 += 1;
            shown = to;
            self.status.denoiser = "averaging";
        } else {
            if !composed {
                self.denoise(list, s, cur, kept && last.is_some_and(|l| l.denoised), render);
            }
            let to = t::OUT + cur;
            let mut done = false;
            if let Some(u) = ngx {
                self.at(to).write(list);
                let view = f.cam.view().transpose();
                let proj = f.cam.projection(f.aspect).transpose();
                let tex = |k: usize| &self.tex[k].as_ref().unwrap().res;
                let inputs = Inputs {
                    colour: tex(t::COLOUR),
                    output: tex(to),
                    depth: tex(depth),
                    motion: tex(t::MOTION),
                    jitter: shift,
                    reset: !kept,
                    render,
                    guides: rebuild.then(|| Guides {
                        diffuse: tex(t::ALBEDO),
                        specular: tex(t::SPEC_ALBEDO),
                        normals: tex(normal),
                        hit: tex(t::SPEC_HIT),
                        world_to_view: view.0,
                        view_to_clip: proj.0,
                    }),
                };
                match u.scale(list, &inputs) {
                    Ok(()) => {
                        done = true;
                        self.status.denoiser =
                            if rebuild { "Ray Reconstruction" } else { "built in, then DLSS" };
                    }
                    Err(e) => self.failed = Some(e.to_string()),
                }
                self.bind(list, heap);
            }
            if !done {
                self.at(to).write(list);
                let history = kept && last.is_some_and(|l| l.scaled);
                let w = [
                    self.srv(t::COLOUR),
                    self.srv(depth),
                    self.srv(t::MOTION),
                    self.srv(t::OUT + was),
                    self.uav(to),
                    history as u32,
                ];
                self.run(list, Pass::Taa, &w, out);
                if !rebuild {
                    self.status.denoiser = "built in";
                }
            }
            self.at(to).read(list);
            shown = to;
            if let Some(l) = self.last.as_mut() {
                (l.denoised, l.scaled) = (!composed, true);
            }
        }
        self.status.render = render;
        self.status.out = out;
        self.status.instances = count;
        self.status.structures = arena.used.load(std::sync::atomic::Ordering::Relaxed);
        Ok((self.srv(shown), self.srv(depth)))
    }

    /// The built-in denoiser, into the colour texture.
    fn denoise(
        &mut self,
        list: &ID3D12GraphicsCommandList4,
        s: &Tracing,
        cur: usize,
        history: bool,
        render: (u32, u32),
    ) {
        let was = 1 - cur;
        let (depth, normal) = (t::DEPTH + cur, t::NORMAL + cur);
        let into = [t::HIST_DIFFUSE + cur, t::HIST_SPECULAR + cur, t::MOMENTS + cur];
        for k in into {
            self.at(k).write(list);
        }
        let w = [
            self.srv(t::DIFFUSE),
            self.srv(t::SPECULAR),
            self.srv(depth),
            self.srv(normal),
            self.srv(t::MOTION),
            self.srv(t::DEPTH + was),
            self.srv(t::NORMAL + was),
            self.srv(t::HIST_DIFFUSE + was),
            self.srv(t::HIST_SPECULAR + was),
            self.srv(t::MOMENTS + was),
            self.uav(into[0]),
            self.uav(into[1]),
            self.uav(into[2]),
            history as u32,
        ];
        self.run(list, Pass::Temporal, &w, render);
        for k in into {
            self.at(k).read(list);
        }
        let (mut diffuse, mut specular) = (into[0], into[1]);
        for pass in 0..s.blur_passes as usize {
            let to = t::BLUR + (pass & 1) * 2;
            self.at(to).write(list);
            self.at(to + 1).write(list);
            let w = [
                self.srv(diffuse),
                self.srv(specular),
                self.srv(depth),
                self.srv(normal),
                self.uav(to),
                self.uav(to + 1),
                self.srv(into[2]),
                1 << pass,
            ];
            self.run(list, Pass::Atrous, &w, render);
            self.at(to).read(list);
            self.at(to + 1).read(list);
            (diffuse, specular) = (to, to + 1);
        }
        self.at(t::COLOUR).write(list);
        let w = [
            self.srv(diffuse),
            self.srv(specular),
            self.srv(t::ALBEDO),
            self.srv(t::SPEC_ALBEDO),
            self.srv(t::OVERLAY),
            self.uav(t::COLOUR),
        ];
        self.run(list, Pass::Compose, &w, render);
        self.at(t::COLOUR).read(list);
    }

    /// Scales the rasterizer's scene up with DLSS. `scene` and `depth` are readable by compute
    /// shaders, with their views; `shift` is the jitter it was drawn with. Returns the view of
    /// the result, or none when it failed.
    #[allow(clippy::too_many_arguments)]
    pub fn upscale(
        &mut self,
        list: &ID3D12GraphicsCommandList4,
        heap: &mut Descriptors,
        staging: &mut Staging,
        ngx: &Ngx,
        cam: &Camera,
        aspect: f32,
        constants: u64,
        scene: &ID3D12Resource,
        depth: (&ID3D12Resource, u32),
        shift: [f32; 2],
        render: (u32, u32),
        out: (u32, u32),
    ) -> Result<Option<u32>> {
        for k in 0..t::OUT {
            if k != t::MOTION {
                self.tex[k] = None;
            }
        }
        self.make(heap, t::MOTION, render)?;
        self.make(heap, t::OUT, out)?;
        self.tex[t::OUT + 1] = None;
        self.frame = self.frame.wrapping_add(1);
        let kept = self.begin(staging, cam, aspect, render, out, shift, |_| {})?;
        self.frame_va = constants;
        self.bind(list, heap);
        self.bind_movers(list, staging)?;
        self.at(t::MOTION).write(list);
        self.run(list, Pass::Motion, &[depth.1, self.uav(t::MOTION)], render);
        self.at(t::MOTION).read(list);
        self.at(t::OUT).write(list);
        let r = ngx.scale(
            list,
            &Inputs {
                colour: scene,
                output: &self.tex[t::OUT].as_ref().unwrap().res,
                depth: depth.0,
                motion: &self.tex[t::MOTION].as_ref().unwrap().res,
                jitter: shift,
                reset: !kept,
                render,
                guides: None,
            },
        );
        self.at(t::OUT).read(list);
        self.status.render = render;
        self.status.out = out;
        self.status.denoiser = "";
        match r {
            Ok(()) => Ok(Some(self.srv(t::OUT))),
            Err(e) => {
                self.failed = Some(e.to_string());
                Ok(None)
            }
        }
    }

    /// Motion vectors for frame generation: the camera's since `last`, from a finished frame's
    /// depth. Leaves the denoisers' history as it is.
    #[allow(clippy::too_many_arguments)]
    pub fn camera_motion(
        &mut self,
        list: &ID3D12GraphicsCommandList4,
        heap: &mut Descriptors,
        staging: &mut Staging,
        cam: &Camera,
        aspect: f32,
        constants: u64,
        depth: u32,
        size: (u32, u32),
        last: &Camera,
    ) -> Result<()> {
        self.make(heap, t::FLOW, size)?;
        let history = self.last.replace(Seen {
            cam: *last,
            aspect,
            render: size,
            out: size,
            denoised: false,
            scaled: false,
        });
        let made = self.begin(staging, cam, aspect, size, size, [0.; 2], |_| {});
        self.last = history;
        made?;
        self.frame_va = constants;
        self.bind(list, heap);
        self.bind_movers(list, staging)?;
        self.at(t::FLOW).write(list);
        self.run(list, Pass::Motion, &[depth, self.uav(t::FLOW)], size);
        self.at(t::FLOW).read(list);
        Ok(())
    }

    /// Copies one view into another's texture, which may have another format.
    pub fn copy(
        &self,
        list: &ID3D12GraphicsCommandList4,
        heap: &Descriptors,
        from: u32,
        to: u32,
        size: (u32, u32),
    ) {
        self.bind(list, heap);
        self.run(list, Pass::Copy, &[from, to, 0, 0, size.0, size.1], size);
    }

    /// What [`Self::camera_motion`] made.
    pub fn flow(&self) -> Option<&Texture> {
        self.tex[t::FLOW].as_ref()
    }

    /// Gives its memory back.
    pub fn drop_flow(&mut self) {
        self.tex[t::FLOW] = None;
    }

    /// Draws a traced picture and its depth (by view) over the bound target.
    ///
    /// # Safety
    /// `list` is open with a scene target of `size` and its depth, viewport and scissor bound.
    pub unsafe fn draw(
        &self,
        list: &ID3D12GraphicsCommandList,
        heap: &Descriptors,
        (colour, depth): (u32, u32),
        size: (u32, u32),
        hdr: bool,
        sky: bool,
    ) {
        let c = [size.0, size.1, hdr as u32, sky as u32];
        // SAFETY: per the caller; both textures are readable and owned by `self`.
        unsafe {
            list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            list.SetGraphicsRootSignature(&self.screen.0);
            list.SetPipelineState(&self.screen.1);
            list.SetGraphicsRoot32BitConstants(0, 4, c.as_ptr().cast(), 0);
            list.SetGraphicsRootDescriptorTable(1, heap.gpu(colour));
            list.SetGraphicsRootDescriptorTable(2, heap.gpu(depth));
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.DrawInstanced(3, 1, 0, 0);
        }
    }
}

struct Shared<T>(T);
// SAFETY: D3D12 devices and root signatures are free-threaded.
unsafe impl<T> Send for Shared<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for Shared<T> {}

/// The list as ray tracing needs it.
pub fn list4(list: &ID3D12GraphicsCommandList) -> Result<ID3D12GraphicsCommandList4> {
    list.cast().context("a command list that records ray tracing")
}
