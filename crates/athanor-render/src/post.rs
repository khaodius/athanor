//! The post pass, as CodeWalker's final pass runs it: the scene is drawn in high dynamic range,
//! its bright parts are blurred at a quarter of the size into bloom, and the two are put
//! through the filmic curve into the output. Exposure follows the scene's mean luminance,
//! reduced on the GPU and blended toward each frame, as CodeWalker's `PPReduceTo0D` and
//! `PPLumBlend` do.

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::device::{blob_bytes, compile, descriptor_heap, release_barrier, shader, transition};
use crate::gpu::{Descriptors, GpuRes, texture_view};

/// The scene's format.
pub const HDR_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;

const SRC: &str = r#"
// p: xy a source texel (or the blur step), z bloom strength, w 1 to tone map (bright pass:
// w the threshold; adaptation: x the blend toward this frame).
cbuffer P : register(b0) { float4 p; };
Texture2D src : register(t0);
Texture2D bloom : register(t1);
// The adapted mean luminance, in a 1x1 texture.
Texture2D lum : register(t2);
SamplerState ls : register(s0);

static const float3 LUM = float3(0.299, 0.587, 0.114);
// NaNs dropped (min and max return the other operand) and infinities capped, so one bad pixel
// cannot spread through bloom or the exposure.
float3 sanitize(float3 c) { return min(max(c, 0), 60000); }
static const float MIDDLE_GRAY = 0.72;

// The exposure CodeWalker's final pass applies, its amplification limited.
float exposure() { return MIDDLE_GRAY / (clamp(lum.Load(int3(0, 0, 0)).r, 0.2, 10.0) + 0.001); }
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };

V vs(uint id : SV_VertexID) {
    V o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.uv = uv;
    o.pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return o;
}

// A quarter-size copy of what is brighter than the threshold.
float4 ps_bright(V i) : SV_Target {
    // Each tap weighted down by its own brightness (Karis's average), so one tiny, very bright
    // pixel (a glint on a small part, a light's highlight) cannot grow into a blotch of bloom
    // that flashes as it comes and goes; the result is capped as well.
    float3 c = 0;
    float wsum = 0;
    float e = exposure();
    [unroll] for (int y = -1; y <= 1; y += 2)
        [unroll] for (int x = -1; x <= 1; x += 2) {
            float3 s = sanitize(src.Sample(ls, i.uv + float2(x, y) * p.xy).rgb) * e;
            float w = 1.0 / (1.0 + max(s.r, max(s.g, s.b)));
            c += s * w;
            wsum += w;
        }
    c /= max(wsum, 1e-4);
    float l = max(c.r, max(c.g, c.b));
    c *= min(l, 16.0) / max(l, 1e-4);
    l = min(l, 16.0);
    return float4(c * saturate((l - p.w) / max(l, 1e-4)), 1);
}

// Nine taps of a Gaussian along p.xy.
float4 ps_blur(V i) : SV_Target {
    static const float w[5] = { 0.2270270, 0.1945946, 0.1216216, 0.0540541, 0.0162162 };
    float3 c = src.Sample(ls, i.uv).rgb * w[0];
    [unroll] for (int k = 1; k < 5; k++) {
        c += src.Sample(ls, i.uv + p.xy * k).rgb * w[k];
        c += src.Sample(ls, i.uv - p.xy * k).rgb * w[k];
    }
    return float4(c, 1);
}

// The mean luminance of the scene over a 64x64 grid, sixteen filtered taps a cell.
float4 ps_lum(V i) : SV_Target {
    float l = 0;
    [unroll] for (int y = 0; y < 4; y++)
        [unroll] for (int x = 0; x < 4; x++)
            // Capped, so a few blinding pixels cannot swing the whole frame's exposure.
            l += min(dot(sanitize(src.Sample(ls, i.uv + (float2(x, y) - 1.5) * p.xy).rgb), LUM), 64.0);
    return float4(l / 16.0, 0, 0, 1);
}

// The mean of each 4x4 block of the source.
float4 ps_reduce(V i) : SV_Target {
    int2 b = int2(i.pos.xy) * 4;
    float l = 0;
    [unroll] for (int y = 0; y < 4; y++)
        [unroll] for (int x = 0; x < 4; x++)
            l += src.Load(int3(b + int2(x, y), 0)).r;
    return float4(l / 16.0, 0, 0, 1);
}

// The adapted luminance moved toward this frame's (src) from the last (bloom).
float4 ps_adapt(V i) : SV_Target {
    float t = min(max(src.Load(int3(0, 0, 0)).r, 0), 1000);
    float c = max(bloom.Load(int3(0, 0, 0)).r, 0);
    return float4(c + (t - c) * p.x, 0, 0, 1);
}

// The scene's depth, copied into the output's so the editor's helpers test against it.
#ifdef MS
Texture2DMS<float> depth : register(t3);
float sceneDepth(float2 uv) {
    uint w, h, n;
    depth.GetDimensions(w, h, n);
    return depth.Load(int2(uv * float2(w, h)), 0);
}
#else
Texture2D<float> depth : register(t3);
// Read by the output's texture coordinate: the scene may be drawn at another size.
float sceneDepth(float2 uv) {
    uint w, h;
    depth.GetDimensions(w, h);
    return depth.Load(int3(uv * float2(w, h), 0));
}
#endif

// The scene plus bloom through the filmic curve; alpha lets the background show where nothing
// was drawn. p.x 1 for a scene that comes without alpha.
float4 ps_composite(V i, out float z : SV_Depth) : SV_Target {
    z = sceneDepth(i.uv);
    float4 s = src.Sample(ls, i.uv);
    float3 c = sanitize(s.rgb);
    if (p.w > 0.5) {
        c = c * exposure() + sanitize(bloom.Sample(ls, i.uv).rgb) * p.z;
        c *= 1.0 + c / 1.5;
        c = c / (1.0 + c);
    }
    return float4(c, saturate(max(s.a, p.x)));
}
"#;

struct Targets {
    size: (u32, u32),
    samples: u32,
    /// The multisampled scene, resolved into `hdr`; `None` with one sample, when the scene
    /// draws into `hdr` itself.
    ms: Option<ID3D12Resource>,
    /// The scene's depth (`R32_TYPELESS`, written as D32, read as R32).
    depth: ID3D12Resource,
    depth_srv: u32,
    hdr: ID3D12Resource,
    bloom: [ID3D12Resource; 2],
    /// Shader views of the scene and the two bloom textures.
    srv: [u32; 3],
}

/// The luminance chain: 64, 16, 4 and 1 texel squares, then the adapted value in two 1x1
/// textures that swap each frame.
const LUM_SIZES: [u32; 4] = [64, 16, 4, 1];

struct Luminance {
    reduce: [ID3D12Resource; 4],
    adapted: [ID3D12Resource; 2],
    /// Views of `reduce` then `adapted`.
    srv: [u32; 6],
    /// Which of `adapted` holds the current value.
    current: usize,
    /// Whether any value was adapted yet; the first frame takes the scene's as it is.
    primed: bool,
    last: std::time::Instant,
}

pub struct Post {
    root: ID3D12RootSignature,
    bright: ID3D12PipelineState,
    lum_ps: ID3D12PipelineState,
    reduce: ID3D12PipelineState,
    adapt: ID3D12PipelineState,
    lum: Option<Luminance>,
    blur: ID3D12PipelineState,
    composite: ID3D12PipelineState,
    composite_ms: ID3D12PipelineState,
    _rtv_heap: ID3D12DescriptorHeap,
    _dsv_heap: ID3D12DescriptorHeap,
    dsv: D3D12_CPU_DESCRIPTOR_HANDLE,
    rtv_start: usize,
    rtv_step: u32,
    targets: Option<Targets>,
    /// Whether the scene texture was left readable by the last frame.
    readable: bool,
}

fn render_target(device: &ID3D12Device, w: u32, h: u32) -> Result<ID3D12Resource> {
    render_target_ms(device, w, h, 1)
}

fn render_target_ms(device: &ID3D12Device, w: u32, h: u32, samples: u32) -> Result<ID3D12Resource> {
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: w.max(1) as u64,
        Height: h.max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: HDR_FORMAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        Alignment: 0,
    };
    let clear =
        D3D12_CLEAR_VALUE { Format: HDR_FORMAT, Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.; 4] } };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: every descriptor is a local that outlives the call.
    unsafe {
        device.CreateCommittedResource(
            &props,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            Some(&clear),
            &mut res,
        )?;
    }
    res.ok_or_else(|| anyhow!("no post target"))
}

/// The scene's depth, multisampled like its colour, readable by the composite.
fn depth_target(device: &ID3D12Device, w: u32, h: u32, samples: u32) -> Result<ID3D12Resource> {
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: w.max(1) as u64,
        Height: h.max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R32_TYPELESS,
        SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        Alignment: 0,
    };
    // Reversed depth: far is 0.
    let clear = D3D12_CLEAR_VALUE {
        Format: DXGI_FORMAT_D32_FLOAT,
        Anonymous: D3D12_CLEAR_VALUE_0 {
            DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 0.0, Stencil: 0 },
        },
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: every descriptor is a local that outlives the call.
    unsafe {
        device.CreateCommittedResource(
            &props,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
            Some(&clear),
            &mut res,
        )?;
    }
    res.ok_or_else(|| anyhow!("no scene depth"))
}

/// The most samples up to `wanted` the device supports for the scene's colour and depth.
pub fn supported_samples(device: &ID3D12Device, wanted: u32) -> u32 {
    let mut n = wanted.clamp(1, 8).next_power_of_two().min(8);
    while n > 1 {
        let ok = [HDR_FORMAT, DXGI_FORMAT_D32_FLOAT].iter().all(|&f| {
            let mut q = D3D12_FEATURE_DATA_MULTISAMPLE_QUALITY_LEVELS {
                Format: f,
                SampleCount: n,
                Flags: D3D12_MULTISAMPLE_QUALITY_LEVELS_FLAG_NONE,
                NumQualityLevels: 0,
            };
            // SAFETY: the query writes into a local of the size given.
            let r = unsafe {
                device.CheckFeatureSupport(
                    D3D12_FEATURE_MULTISAMPLE_QUALITY_LEVELS,
                    (&mut q as *mut D3D12_FEATURE_DATA_MULTISAMPLE_QUALITY_LEVELS).cast(),
                    std::mem::size_of_val(&q) as u32,
                )
            };
            r.is_ok() && q.NumQualityLevels > 0
        });
        if ok {
            return n;
        }
        n /= 2;
    }
    1
}

/// How fast exposure follows the scene, per second, as CodeWalker's `LumBlendSpeed`.
const ADAPT_SPEED: f32 = 1.0;
/// RTV slots: the scene, two bloom textures, the four reductions, two adapted values, the
/// multisampled scene.
const RTVS: u32 = 10;
const MS_RTV: usize = 9;

fn root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature> {
    let r0 = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let r1 = D3D12_DESCRIPTOR_RANGE { BaseShaderRegister: 1, ..r0 };
    let r2 = D3D12_DESCRIPTOR_RANGE { BaseShaderRegister: 2, ..r0 };
    let r3 = D3D12_DESCRIPTOR_RANGE { BaseShaderRegister: 3, ..r0 };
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
        table(&r0),
        table(&r1),
        table(&r2),
        table(&r3),
    ];
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        BorderColor: D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK,
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 1,
        pStaticSamplers: &sampler,
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    // SAFETY: every pointer in `desc` is to a local that outlives the call.
    unsafe {
        D3D12SerializeRootSignature(
            &desc,
            D3D_ROOT_SIGNATURE_VERSION_1,
            &mut blob,
            Some(&mut err),
        )?;
        let blob = blob.ok_or_else(|| anyhow!("no post root signature blob"))?;
        Ok(device.CreateRootSignature(0, blob_bytes(&blob))?)
    }
}

fn pso(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    vs: &ID3DBlob,
    ps: &ID3DBlob,
    format: DXGI_FORMAT,
    blend: bool,
) -> Result<ID3D12PipelineState> {
    pso_depth(device, root, vs, ps, format, blend, false)
}

/// With `depth`, the pass writes SV_Depth into a D32 target whatever is there.
fn pso_depth(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    vs: &ID3DBlob,
    ps: &ID3DBlob,
    format: DXGI_FORMAT,
    blend: bool,
    depth: bool,
) -> Result<ID3D12PipelineState> {
    let mut bd = D3D12_BLEND_DESC::default();
    bd.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
        BlendEnable: blend.into(),
        LogicOpEnable: false.into(),
        SrcBlend: if blend { D3D12_BLEND_SRC_ALPHA } else { D3D12_BLEND_ONE },
        DestBlend: if blend { D3D12_BLEND_INV_SRC_ALPHA } else { D3D12_BLEND_ZERO },
        BlendOp: D3D12_BLEND_OP_ADD,
        SrcBlendAlpha: D3D12_BLEND_ONE,
        DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D12_BLEND_OP_ADD,
        LogicOp: D3D12_LOGIC_OP_NOOP,
        RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let mut rtv = [DXGI_FORMAT_UNKNOWN; 8];
    rtv[0] = format;
    let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
        VS: shader(vs),
        PS: shader(ps),
        BlendState: bd,
        SampleMask: u32::MAX,
        RasterizerState: D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: D3D12_CULL_MODE_NONE,
            DepthClipEnable: true.into(),
            ..Default::default()
        },
        DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
            DepthEnable: depth.into(),
            DepthWriteMask: if depth {
                D3D12_DEPTH_WRITE_MASK_ALL
            } else {
                D3D12_DEPTH_WRITE_MASK_ZERO
            },
            DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            ..Default::default()
        },
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: 1,
        RTVFormats: rtv,
        DSVFormat: if depth { DXGI_FORMAT_D32_FLOAT } else { DXGI_FORMAT_UNKNOWN },
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    // SAFETY: the descriptor and everything it points to outlive the call.
    let p = unsafe { device.CreateGraphicsPipelineState(&desc) };
    drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
    p.map_err(|e| anyhow!("{e}{}", crate::device::debug_messages(device)))
}

impl Post {
    /// `output` is the format the composite writes.
    pub fn new(device: &ID3D12Device, output: DXGI_FORMAT) -> Result<Self> {
        let root = root_signature(device)?;
        let vs = compile(SRC, "vs", "vs_5_0")?;
        let bright = compile(SRC, "ps_bright", "ps_5_0")?;
        let blur = compile(SRC, "ps_blur", "ps_5_0")?;
        let composite = compile(SRC, "ps_composite", "ps_5_0")?;
        let composite_ms = compile(&format!("#define MS\n{SRC}"), "ps_composite", "ps_5_0")?;
        let lum_ps = compile(SRC, "ps_lum", "ps_5_0")?;
        let reduce = compile(SRC, "ps_reduce", "ps_5_0")?;
        let adapt = compile(SRC, "ps_adapt", "ps_5_0")?;
        let (heap, rtv_start, rtv_step) =
            descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, RTVS)?;
        let (dsv_heap, dsv_start, _) = descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1)?;
        Ok(Self {
            bright: pso(device, &root, &vs, &bright, HDR_FORMAT, false)?,
            blur: pso(device, &root, &vs, &blur, HDR_FORMAT, false)?,
            composite: pso_depth(device, &root, &vs, &composite, output, true, true)?,
            composite_ms: pso_depth(device, &root, &vs, &composite_ms, output, true, true)?,
            _dsv_heap: dsv_heap,
            dsv: D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv_start },
            lum_ps: pso(device, &root, &vs, &lum_ps, HDR_FORMAT, false)?,
            reduce: pso(device, &root, &vs, &reduce, HDR_FORMAT, false)?,
            adapt: pso(device, &root, &vs, &adapt, HDR_FORMAT, false)?,
            lum: None,
            root,
            _rtv_heap: heap,
            rtv_start,
            rtv_step,
            targets: None,
            readable: false,
        })
    }

    fn rtv(&self, i: usize) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.rtv_start + i * self.rtv_step as usize }
    }

    /// The scene's render target, made (again) for a size. What it replaces, which the last
    /// frame may still use, goes to `dead` and its views to `slots`.
    #[allow(clippy::too_many_arguments)]
    pub fn scene_target(
        &mut self,
        device: &ID3D12Device,
        heap: &mut Descriptors,
        w: u32,
        h: u32,
        samples: u32,
        dead: &mut Vec<GpuRes>,
        slots: &mut Vec<u32>,
    ) -> Result<(D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_CPU_DESCRIPTOR_HANDLE)> {
        let samples = samples.max(1);
        if self.targets.as_ref().is_none_or(|t| t.size != (w, h) || t.samples != samples) {
            if let Some(old) = self.targets.take() {
                slots.extend(old.srv.into_iter().chain([old.depth_srv]));
                dead.extend(
                    old.ms.into_iter().chain([old.depth, old.hdr]).chain(old.bloom).map(Into::into),
                );
            }
            let (qw, qh) = (w.div_ceil(4).max(1), h.div_ceil(4).max(1));
            let hdr = render_target(device, w, h)?;
            let bloom = [render_target(device, qw, qh)?, render_target(device, qw, qh)?];
            let mut srv = [0u32; 3];
            for (k, tex) in [&hdr, &bloom[0], &bloom[1]].into_iter().enumerate() {
                srv[k] = heap.alloc().ok_or_else(|| anyhow!("no slot for a post texture"))?;
                texture_view(device, heap, srv[k], tex, HDR_FORMAT, 1);
                // SAFETY: a view of a live texture into this pass's own heap.
                unsafe { device.CreateRenderTargetView(tex, None, self.rtv(k)) };
            }
            let ms = if samples > 1 {
                let t = render_target_ms(device, w, h, samples)?;
                // SAFETY: as above.
                unsafe { device.CreateRenderTargetView(&t, None, self.rtv(MS_RTV)) };
                Some(t)
            } else {
                None
            };
            let depth = depth_target(device, w, h, samples)?;
            let depth_srv = heap.alloc().ok_or_else(|| anyhow!("no slot for the scene depth"))?;
            let (dim, view) = if samples > 1 {
                (
                    D3D12_SRV_DIMENSION_TEXTURE2DMS,
                    D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2DMS: D3D12_TEX2DMS_SRV { UnusedField_NothingToDefine: 0 },
                    },
                )
            } else {
                (
                    D3D12_SRV_DIMENSION_TEXTURE2D,
                    D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MostDetailedMip: 0,
                            MipLevels: 1,
                            PlaneSlice: 0,
                            ResourceMinLODClamp: 0.,
                        },
                    },
                )
            };
            let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_FLOAT,
                ViewDimension: dim,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: view,
            };
            let dsv_desc = D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: DXGI_FORMAT_D32_FLOAT,
                ViewDimension: if samples > 1 {
                    D3D12_DSV_DIMENSION_TEXTURE2DMS
                } else {
                    D3D12_DSV_DIMENSION_TEXTURE2D
                },
                Flags: D3D12_DSV_FLAG_NONE,
                Anonymous: if samples > 1 {
                    D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                        Texture2DMS: D3D12_TEX2DMS_DSV { UnusedField_NothingToDefine: 0 },
                    }
                } else {
                    D3D12_DEPTH_STENCIL_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_DSV { MipSlice: 0 } }
                },
            };
            // SAFETY: views of a live texture into this pass's heaps.
            unsafe {
                device.CreateShaderResourceView(&depth, Some(&srv_desc), heap.cpu(depth_srv));
                device.CreateDepthStencilView(&depth, Some(&dsv_desc), self.dsv);
            }
            self.targets =
                Some(Targets { size: (w, h), samples, ms, depth, depth_srv, hdr, bloom, srv });
            self.readable = false;
        }
        if self.lum.is_none() {
            let mk = |n| render_target(device, n, n);
            let reduce = [mk(64)?, mk(16)?, mk(4)?, mk(1)?];
            let adapted = [mk(1)?, mk(1)?];
            let mut srv = [0u32; 6];
            for (k, tex) in reduce.iter().chain(&adapted).enumerate() {
                srv[k] = heap.alloc().ok_or_else(|| anyhow!("no slot for a luminance texture"))?;
                texture_view(device, heap, srv[k], tex, HDR_FORMAT, 1);
                // SAFETY: as above.
                unsafe { device.CreateRenderTargetView(tex, None, self.rtv(3 + k)) };
            }
            // Every texture starts as a render target; the adapted values are read first.
            self.lum = Some(Luminance {
                reduce,
                adapted,
                srv,
                current: 0,
                primed: false,
                last: std::time::Instant::now(),
            });
        }
        let draw = if samples > 1 { self.rtv(MS_RTV) } else { self.rtv(0) };
        Ok((draw, self.dsv))
    }

    /// The scene as drawn, its depth and the depth's view. With one sample the first is a render
    /// target and the second writable, between [`Self::begin`] and [`Self::finish`].
    pub fn scene(&self) -> Option<(&ID3D12Resource, &ID3D12Resource, u32)> {
        self.targets.as_ref().map(|t| (&t.hdr, &t.depth, t.depth_srv))
    }

    /// Makes the scene target writable and clears it and its depth.
    pub fn begin(&mut self, list: &ID3D12GraphicsCommandList) {
        let Some(t) = &self.targets else { return };
        let multisampled = t.ms.is_some();
        // SAFETY: recording on the render thread; the texture is owned by `self`.
        unsafe {
            list.ClearDepthStencilView(self.dsv, D3D12_CLEAR_FLAG_DEPTH, 0.0, 0, None);
            if multisampled {
                // The resolved scene is only written by the resolve.
                list.ClearRenderTargetView(self.rtv(MS_RTV), &[0.; 4], None);
                return;
            }
            if self.readable {
                let b = transition(
                    &t.hdr,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                );
                list.ResourceBarrier(std::slice::from_ref(&b));
                release_barrier(b);
            }
            list.ClearRenderTargetView(self.rtv(0), &[0.; 4], None);
        }
        self.readable = false;
    }

    /// Bloom, then the composite into `output`. `tonemap` off passes the scene through as it
    /// is, without bloom (debug render modes, HDR off). `scaled` is a view of the scene made
    /// bigger, to use in its place. Leaves the post root signature bound.
    #[allow(clippy::too_many_arguments)]
    pub fn finish(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        heap: &Descriptors,
        output: D3D12_CPU_DESCRIPTOR_HANDLE,
        output_depth: D3D12_CPU_DESCRIPTOR_HANDLE,
        output_size: (u32, u32),
        tonemap: bool,
        bloom_strength: f32,
        threshold: f32,
        scaled: Option<u32>,
    ) {
        let Some(t) = &self.targets else { return };
        let scene = scaled.unwrap_or(t.srv[0]);
        let (w, h) = t.size;
        let (qw, qh) = (w.div_ceil(4).max(1), h.div_ceil(4).max(1));
        let barrier = |res: &ID3D12Resource, a, b| {
            let x = transition(res, a, b);
            // SAFETY: as below.
            unsafe { list.ResourceBarrier(std::slice::from_ref(&x)) };
            release_barrier(x);
        };
        let view = |vw: u32, vh: u32| {
            // SAFETY: as below.
            unsafe {
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: 0.,
                    TopLeftY: 0.,
                    Width: vw as f32,
                    Height: vh as f32,
                    MinDepth: 0.,
                    MaxDepth: 1.,
                }]);
                list.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: vw as i32,
                    bottom: vh as i32,
                }]);
            }
        };
        let (rt, sr) =
            (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
        if let Some(ms) = &t.ms {
            let before = if self.readable { sr } else { rt };
            barrier(ms, rt, D3D12_RESOURCE_STATE_RESOLVE_SOURCE);
            barrier(&t.hdr, before, D3D12_RESOURCE_STATE_RESOLVE_DEST);
            // SAFETY: both textures are owned by `self`, in the states the resolve needs.
            unsafe { list.ResolveSubresource(&t.hdr, 0, ms, 0, HDR_FORMAT) };
            barrier(&t.hdr, D3D12_RESOURCE_STATE_RESOLVE_DEST, sr);
            barrier(ms, D3D12_RESOURCE_STATE_RESOLVE_SOURCE, rt);
        } else {
            barrier(&t.hdr, rt, sr);
        }
        barrier(&t.depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, sr);
        self.readable = true;
        let bloom = tonemap && bloom_strength > 0.;
        let rtv = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.rtv_start + i * self.rtv_step as usize,
        };
        // SAFETY: recording on the render thread; every texture and view is owned by `self` or
        // `heap` and outlives the frame.
        unsafe {
            list.SetGraphicsRootSignature(&self.root);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let pass =
                |pso: &ID3D12PipelineState, target: usize, src: u32, prev: u32, c: [f32; 4]| {
                    list.SetPipelineState(pso);
                    list.OMSetRenderTargets(1, Some(&rtv(target)), false, None);
                    list.SetGraphicsRoot32BitConstants(0, 4, c.as_ptr().cast(), 0);
                    list.SetGraphicsRootDescriptorTable(1, heap.gpu(src));
                    list.SetGraphicsRootDescriptorTable(2, heap.gpu(prev));
                    list.DrawInstanced(3, 1, 0, 0);
                };
            // The scene's mean luminance, reduced to one texel, then adapted toward.
            if let (true, Some(l)) = (tonemap, self.lum.as_mut()) {
                view(64, 64);
                let step = 1. / 256.;
                pass(&self.lum_ps, 3, scene, scene, [step, step, 0., 0.]);
                barrier(&l.reduce[0], rt, sr);
                for k in 1..LUM_SIZES.len() {
                    view(LUM_SIZES[k], LUM_SIZES[k]);
                    pass(&self.reduce, 3 + k, l.srv[k - 1], l.srv[k - 1], [0.; 4]);
                    barrier(&l.reduce[k], rt, sr);
                }
                let now = std::time::Instant::now();
                let blend = if l.primed {
                    ((now - l.last).as_secs_f32() * ADAPT_SPEED).min(1.)
                } else {
                    // Nothing adapted yet: take this frame's value, and make the invariant hold
                    // (the current value readable, the other writable).
                    barrier(&l.adapted[l.current], rt, sr);
                    l.primed = true;
                    1.
                };
                l.last = now;
                let next = 1 - l.current;
                pass(&self.adapt, 7 + next, l.srv[3], l.srv[4 + l.current], [blend, 0., 0., 0.]);
                barrier(&l.adapted[next], rt, sr);
                barrier(&l.adapted[l.current], sr, rt);
                l.current = next;
                for r in &l.reduce {
                    barrier(r, sr, rt);
                }
            }
            let adapted =
                self.lum.as_ref().filter(|l| l.primed).map_or(scene, |l| l.srv[4 + l.current]);
            list.SetGraphicsRootDescriptorTable(3, heap.gpu(adapted));
            if bloom {
                view(qw, qh);
                pass(
                    &self.bright,
                    1,
                    scene,
                    scene,
                    [0.5 / w as f32, 0.5 / h as f32, 0., threshold],
                );
                barrier(&t.bloom[0], rt, sr);
                pass(&self.blur, 2, t.srv[1], t.srv[1], [1. / qw as f32, 0., 0., 0.]);
                barrier(&t.bloom[1], rt, sr);
                barrier(&t.bloom[0], sr, rt);
                pass(&self.blur, 1, t.srv[2], t.srv[2], [0., 1. / qh as f32, 0., 0.]);
                barrier(&t.bloom[0], rt, sr);
            }
            view(output_size.0, output_size.1);
            list.SetPipelineState(if t.ms.is_some() {
                &self.composite_ms
            } else {
                &self.composite
            });
            list.OMSetRenderTargets(1, Some(&output), false, Some(&output_depth));
            list.SetGraphicsRootDescriptorTable(4, heap.gpu(t.depth_srv));
            let c = [scaled.is_some() as u32 as f32, 0., bloom_strength, tonemap as u32 as f32];
            list.SetGraphicsRoot32BitConstants(0, 4, c.as_ptr().cast(), 0);
            list.SetGraphicsRootDescriptorTable(1, heap.gpu(scene));
            list.SetGraphicsRootDescriptorTable(2, heap.gpu(if bloom { t.srv[1] } else { scene }));
            list.DrawInstanced(3, 1, 0, 0);
        }
        barrier(&t.depth, sr, D3D12_RESOURCE_STATE_DEPTH_WRITE);
        if bloom {
            barrier(&t.bloom[0], sr, rt);
            barrier(&t.bloom[1], sr, rt);
        }
    }
}
