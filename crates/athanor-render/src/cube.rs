//! The spike's one pass: a lit cube whose geometry the vertex shader generates from the vertex
//! index, so there is no vertex or index buffer to upload.

use anyhow::{Result, anyhow};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

use crate::device::{blob_bytes, compile, shader};

/// Root constants: the matrix, the base color and the light direction.
pub const CONSTANT_WORDS: u32 = 16 + 4 + 4;

const HLSL: &str = r#"
cbuffer Frame : register(b0) {
    row_major float4x4 mvp;
    float4 tint;
    float4 light;
};

struct VOut {
    float4 pos : SV_Position;
    float3 n : NORMAL;
    float2 uv : TEXCOORD0;
};

static const float3 N[6] = { float3(1,0,0), float3(-1,0,0), float3(0,1,0), float3(0,-1,0), float3(0,0,1), float3(0,0,-1) };
static const float3 U[6] = { float3(0,0,1), float3(0,0,-1), float3(1,0,0), float3(1,0,0), float3(-1,0,0), float3(1,0,0) };
static const float3 V[6] = { float3(0,1,0), float3(0,1,0), float3(0,0,1), float3(0,0,-1), float3(0,1,0), float3(0,1,0) };
static const float2 C[6] = { float2(-1,-1), float2(1,-1), float2(1,1), float2(-1,-1), float2(1,1), float2(-1,1) };

VOut vs(uint id : SV_VertexID) {
    uint f = id / 6;
    float2 c = C[id % 6];
    float3 p = N[f] + U[f] * c.x + V[f] * c.y;
    VOut o;
    o.pos = mul(mvp, float4(p * 0.8, 1));
    o.n = N[f];
    o.uv = c;
    return o;
}

float4 ps(VOut i) : SV_Target {
    float d = saturate(dot(normalize(i.n), normalize(light.xyz)));
    float edge = smoothstep(0.86, 0.98, max(abs(i.uv.x), abs(i.uv.y)));
    float3 c = tint.rgb * (0.22 + 0.78 * d);
    c = lerp(c, tint.rgb * 1.25 + 0.08, edge * 0.85);
    return float4(c, 1);
}
"#;

pub struct CubePass {
    pub root: ID3D12RootSignature,
    pub pso: ID3D12PipelineState,
}

impl CubePass {
    pub fn new(device: &ID3D12Device, color: DXGI_FORMAT, depth: DXGI_FORMAT) -> Result<Self> {
        let vs = compile(HLSL, "vs", "vs_5_0")?;
        let ps = compile(HLSL, "ps", "ps_5_0")?;
        let root = root_signature(device)?;
        let pso = pipeline(device, &root, &vs, &ps, color, depth)?;
        Ok(Self { root, pso })
    }
}

fn root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature> {
    let param = D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: 0,
                Num32BitValues: CONSTANT_WORDS,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 1,
        pParameters: &param,
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    // SAFETY: `param` and `desc` outlive the call.
    unsafe {
        D3D12SerializeRootSignature(
            &desc,
            D3D_ROOT_SIGNATURE_VERSION_1,
            &mut blob,
            Some(&mut err),
        )?;
        let blob = blob.ok_or_else(|| anyhow!("no root signature blob"))?;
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
            DepthClipEnable: true.into(),
            ..Default::default()
        },
        DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
            DepthEnable: true.into(),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
            DepthFunc: D3D12_COMPARISON_FUNC_LESS,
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
    // The descriptor holds a reference to the root signature; release it.
    drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
    Ok(pso?)
}
