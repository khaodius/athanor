//! Reprojection: the newest finished world frame, moved to where the camera is now.
//!
//! The world renders at whatever rate it can into one of three source frames (colour and
//! depth). Every window paint, the present thread draws the newest finished source through a
//! grid of one vertex per two pixels: each vertex takes the nearest depth around it, goes back
//! to the world through the source's view and projection and forward through the current
//! camera's, and carries the source's colour with it. Turning is exact; moving shifts near
//! things against far ones as they would, stretching over what the source frame could not see.
//! A ring of vertices far outside the view stretches the edge pixels over what a turn uncovers.

use std::sync::Arc;

use anyhow::{Result, anyhow};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::device::{blob_bytes, compile, shader};

/// Source frames: one the world draws, the newest finished one the window shows, and the one
/// before it, still readable while the world's next frame finishes.
pub const SOURCES: usize = 3;
/// The most frames generated before each source frame.
pub const MADE: usize = 3;
/// Pixels between grid vertices.
const STEP: u32 = 2;
/// Root constants: the reprojection matrix's rows, then the grid (inner vertices across and
/// down, the source's size).
pub const WARP_WORDS: u32 = 16 + 4;

const HLSL: &str = r#"
cbuffer C : register(b0) { float4 m0, m1, m2, m3; float4 grid; };
Texture2D<float4> color : register(t0);
Texture2D<float> depth : register(t1);
SamplerState ls : register(s0);

static const float STEP = 2.0;

struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };

// One instance is a row of cells as a strip: vertex v is column v / 2 of row instance + v % 2.
// Columns and rows 0 and n + 1 are the outer ring, far outside the view.
V vs(uint v : SV_VertexID, uint row : SV_InstanceID) {
    uint2 g = uint2(v >> 1, row + (v & 1));
    float2 n = grid.xy;
    float2 inner = clamp(float2(g) - 1.0, 0.0, n - 1.0);
    float2 uv = min(inner * STEP, grid.zw) / grid.zw;
    // The nearest of the four texels around the corner (far is 0), so edges stay on the
    // object in front.
    float4 d4 = depth.GatherRed(ls, uv);
    float d = max(max(d4.x, d4.y), max(d4.z, d4.w));
    float2 at = uv;
    if (g.x == 0) at.x = -2.0;
    if (g.x >= (uint)n.x + 1) at.x = 3.0;
    if (g.y == 0) at.y = -2.0;
    if (g.y >= (uint)n.y + 1) at.y = 3.0;
    float4 p = float4(at.x * 2.0 - 1.0, 1.0 - at.y * 2.0, d, 1.0);
    V o;
    o.pos = float4(dot(m0, p), dot(m1, p), dot(m2, p), dot(m3, p));
    o.uv = uv;
    return o;
}

float4 ps(V i) : SV_Target { return color.Sample(ls, i.uv); }
"#;

pub struct WarpPass {
    pub root: ID3D12RootSignature,
    pub pso: ID3D12PipelineState,
}

impl WarpPass {
    pub fn new(device: &ID3D12Device, color: DXGI_FORMAT, depth: DXGI_FORMAT) -> Result<Self> {
        let vs = compile(HLSL, "vs", "vs_5_0")?;
        let ps = compile(HLSL, "ps", "ps_5_0")?;
        let root = root_signature(device)?;
        let pso = pipeline(device, &root, &vs, &ps, color, depth)?;
        Ok(Self { root, pso })
    }

    /// Draws `source` of `set` into the bound target with the reprojection `m` (rows): the frame
    /// itself, or one of those [made](Sources::made) before it.
    ///
    /// # Safety
    /// `list` is open with the target, viewport and scissor bound; the source is readable by
    /// shaders and stays alive until the list has run.
    pub unsafe fn draw(
        &self,
        list: &ID3D12GraphicsCommandList,
        set: &Sources,
        source: usize,
        made: Option<usize>,
        m: &[[f32; 4]; 4],
    ) {
        let (nx, ny) = (set.width.div_ceil(STEP) + 1, set.height.div_ceil(STEP) + 1);
        let mut c = [0f32; WARP_WORDS as usize];
        c[..16].copy_from_slice(m.as_flattened());
        let pair = made.map_or(source, |k| SOURCES + source * MADE + k);
        c[16..].copy_from_slice(&[nx as f32, ny as f32, set.width as f32, set.height as f32]);
        // SAFETY: per the caller; the heap and its views are owned by `set`.
        unsafe {
            list.SetGraphicsRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetDescriptorHeaps(&[Some(set.srv_heap.clone())]);
            list.SetGraphicsRoot32BitConstants(0, WARP_WORDS, c.as_ptr().cast(), 0);
            list.SetGraphicsRootDescriptorTable(
                1,
                D3D12_GPU_DESCRIPTOR_HANDLE {
                    ptr: set.srv_gpu + (pair * 2) as u64 * set.srv_step as u64,
                },
            );
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            );
            // Rows of cells, outer ring included: n + 1 cells and n + 2 columns of vertices.
            list.DrawInstanced(2 * (nx + 2), ny + 1, 0, 0);
        }
    }
}

/// The state a source frame is in while it is not being drawn: readable by the warp's vertex
/// (depth) and pixel (colour) shaders.
pub const READABLE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0,
);

/// The world's source frames at one size: colour and depth each, with the views both threads
/// need. Shared between the world and present threads; whoever drops it last frees it, after
/// the GPU work that named it has finished.
pub struct Sources {
    pub color: [ID3D12Resource; SOURCES],
    pub depth: [ID3D12Resource; SOURCES],
    /// The frames DLSS makes between the source before and each, oldest first; empty while it
    /// makes none.
    pub made: [Vec<ID3D12Resource>; SOURCES],
    pub width: u32,
    pub height: u32,
    _rtv_heap: ID3D12DescriptorHeap,
    _dsv_heap: ID3D12DescriptorHeap,
    rtv_start: usize,
    rtv_step: u32,
    dsv_start: usize,
    dsv_step: u32,
    srv_heap: ID3D12DescriptorHeap,
    srv_gpu: u64,
    srv_step: u32,
}

impl Sources {
    pub fn new(
        device: &ID3D12Device,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        frames_made: usize,
    ) -> Result<Arc<Self>> {
        let n = SOURCES as u32;
        let (rtv_heap, rtv_start, rtv_step) =
            crate::device::descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, n)?;
        let (dsv_heap, dsv_start, dsv_step) =
            crate::device::descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, n)?;
        // SAFETY: creation calls with local descriptors; every view is of a texture made here,
        // into a heap made here.
        unsafe {
            let srv_heap: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2 * n * (1 + MADE as u32),
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?;
            let srv_step =
                device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            let srv_cpu = srv_heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let srv_gpu = srv_heap.GetGPUDescriptorHandleForHeapStart().ptr;
            let mut color = Vec::with_capacity(SOURCES);
            let mut depth = Vec::with_capacity(SOURCES);
            let mut made: [Vec<ID3D12Resource>; SOURCES] = Default::default();
            for i in 0..SOURCES {
                let c = texture(
                    device,
                    width,
                    height,
                    format,
                    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                )?;
                let d = texture(
                    device,
                    width,
                    height,
                    DXGI_FORMAT_R32_TYPELESS,
                    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                )?;
                device.CreateRenderTargetView(
                    &c,
                    None,
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_start + i * rtv_step as usize },
                );
                device.CreateDepthStencilView(
                    &d,
                    Some(&D3D12_DEPTH_STENCIL_VIEW_DESC {
                        Format: DXGI_FORMAT_D32_FLOAT,
                        ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
                        Flags: D3D12_DSV_FLAG_NONE,
                        Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_DSV { MipSlice: 0 },
                        },
                    }),
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv_start + i * dsv_step as usize },
                );
                let srv = |res: &ID3D12Resource, f: DXGI_FORMAT, k: usize| {
                    device.CreateShaderResourceView(
                        res,
                        Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: f,
                            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Texture2D: D3D12_TEX2D_SRV {
                                    MostDetailedMip: 0,
                                    MipLevels: 1,
                                    PlaneSlice: 0,
                                    ResourceMinLODClamp: 0.,
                                },
                            },
                        }),
                        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: srv_cpu + k * srv_step as usize },
                    )
                };
                srv(&c, format, 2 * i);
                srv(&d, DXGI_FORMAT_R32_FLOAT, 2 * i + 1);
                for k in 0..frames_made.min(MADE) {
                    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
                    let write = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
                    let m = texture(device, width, height, format, write)?;
                    let at = 2 * (SOURCES + i * MADE + k);
                    srv(&m, format, at);
                    srv(&d, DXGI_FORMAT_R32_FLOAT, at + 1);
                    made[i].push(m);
                }
                color.push(c);
                depth.push(d);
            }
            let arr = |v: Vec<ID3D12Resource>| -> Result<[ID3D12Resource; SOURCES]> {
                v.try_into().map_err(|_| anyhow!("source frame count"))
            };
            Ok(Arc::new(Self {
                color: arr(color)?,
                depth: arr(depth)?,
                made,
                width,
                height,
                _rtv_heap: rtv_heap,
                _dsv_heap: dsv_heap,
                rtv_start,
                rtv_step,
                dsv_start,
                dsv_step,
                srv_heap,
                srv_gpu,
                srv_step,
            }))
        }
    }

    pub fn rtv(&self, i: usize) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.rtv_start + i * self.rtv_step as usize }
    }

    pub fn dsv(&self, i: usize) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.dsv_start + i * self.dsv_step as usize }
    }
}

/// A source texture, made readable (see [`READABLE`]).
fn texture(
    device: &ID3D12Device,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
) -> Result<ID3D12Resource> {
    let depth = flags == D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: w.max(1) as u64,
        Height: h.max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
        Alignment: 0,
    };
    let clear = if depth {
        D3D12_CLEAR_VALUE {
            Format: DXGI_FORMAT_D32_FLOAT,
            Anonymous: D3D12_CLEAR_VALUE_0 {
                DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 0.0, Stencil: 0 },
            },
        }
    } else {
        D3D12_CLEAR_VALUE { Format: format, Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.; 4] } }
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: every descriptor is a local that outlives the call.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            READABLE,
            // Only what is drawn into has a clear value.
            (flags != D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).then_some(&raw const clear),
            &mut res,
        )?;
    }
    res.ok_or_else(|| anyhow!("no source frame texture"))
}

/// The matrix that takes the source frame's clip coordinates to the current camera's:
/// `now * inverse(then)`, worked in double precision. Rows, as the shader reads them.
pub fn reprojection(then: &[[f32; 4]; 4], now: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let a = then.map(|r| r.map(f64::from));
    let b = now.map(|r| r.map(f64::from));
    let Some(inv) = invert(&a) else { return IDENTITY };
    let mut m = [[0f32; 4]; 4];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| b[i][k] * inv[k][j]).sum::<f64>() as f32;
        }
    }
    m
}

pub const IDENTITY: [[f32; 4]; 4] =
    [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.], [0., 0., 0., 1.]];

/// Gauss-Jordan with partial pivoting; `None` when singular.
fn invert(m: &[[f64; 4]; 4]) -> Option<[[f64; 4]; 4]> {
    let mut a = *m;
    let mut inv = [[0f64; 4]; 4];
    for (i, r) in inv.iter_mut().enumerate() {
        r[i] = 1.;
    }
    for c in 0..4 {
        let p = (c..4).max_by(|&x, &y| a[x][c].abs().total_cmp(&a[y][c].abs()))?;
        if a[p][c].abs() < 1e-300 {
            return None;
        }
        a.swap(c, p);
        inv.swap(c, p);
        let d = 1. / a[c][c];
        for j in 0..4 {
            a[c][j] *= d;
            inv[c][j] *= d;
        }
        for r in 0..4 {
            if r != c {
                let f = a[r][c];
                if f != 0. {
                    for j in 0..4 {
                        a[r][j] -= f * a[c][j];
                        inv[r][j] -= f * inv[c][j];
                    }
                }
            }
        }
    }
    Some(inv)
}

fn root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature> {
    let range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 2,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: WARP_WORDS,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_VERTEX,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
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
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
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
        let blob = blob.ok_or_else(|| anyhow!("no warp root signature blob"))?;
        Ok(device.CreateRootSignature(0, blob_bytes(&blob))?)
    }
}

fn pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    vs: &ID3DBlob,
    ps: &ID3DBlob,
    color: DXGI_FORMAT,
    depth: DXGI_FORMAT,
) -> Result<ID3D12PipelineState> {
    let mut rtv = [DXGI_FORMAT_UNKNOWN; 8];
    rtv[0] = color;
    let mut blend = D3D12_BLEND_DESC::default();
    blend.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
        BlendEnable: false.into(),
        LogicOpEnable: false.into(),
        SrcBlend: D3D12_BLEND_ONE,
        DestBlend: D3D12_BLEND_ZERO,
        BlendOp: D3D12_BLEND_OP_ADD,
        SrcBlendAlpha: D3D12_BLEND_ONE,
        DestBlendAlpha: D3D12_BLEND_ZERO,
        BlendOpAlpha: D3D12_BLEND_OP_ADD,
        LogicOp: D3D12_LOGIC_OP_NOOP,
        RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
        VS: shader(vs),
        PS: shader(ps),
        BlendState: blend,
        SampleMask: u32::MAX,
        RasterizerState: D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: D3D12_CULL_MODE_NONE,
            // The sky sits on the far plane; a turn must not clip it away.
            DepthClipEnable: false.into(),
            ..Default::default()
        },
        // Reversed depth: where the grid folds over itself, the nearer surface wins.
        DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
            DepthEnable: true.into(),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
            DepthFunc: D3D12_COMPARISON_FUNC_GREATER_EQUAL,
            ..Default::default()
        },
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: 1,
        RTVFormats: rtv,
        DSVFormat: depth,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    // SAFETY: the descriptor and the blobs it points into outlive the call.
    let pso = unsafe { device.CreateGraphicsPipelineState(&desc) };
    drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
    Ok(pso?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_view_is_identity() {
        let m =
            [[1.2, 0., 0.1, -300.], [0., 1.7, 0.4, 900.], [0., 0., 0.0001, 0.5], [0., 0., 1., 40.]];
        let r = reprojection(&m, &m);
        for i in 0..4 {
            for j in 0..4 {
                let want = if i == j { 1. } else { 0. };
                assert!((r[i][j] - want).abs() < 1e-5, "{i},{j}: {}", r[i][j]);
            }
        }
    }
}
