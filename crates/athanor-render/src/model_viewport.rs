//! The model viewer's 3D view, after CodeWalker's ModelForm: one drawable file shown on its own,
//! turned about its centre with the mouse.
//!
//! It runs on a thread and device of its own, as the world viewport does, and hands the window
//! frames through a ring of shared textures. Unlike the world it draws only when something
//! changed (the camera, the options, the size or the model), so an idle viewer costs nothing.
//! Frames are drawn with 4x multisampling and resolved into the shared texture.
//!
//! A scene may carry a skin stream (each vertex's bones and weights): the view then poses it by
//! bone matrices from an [`Animator`], on the GPU, as CodeWalker's skinned vertex shaders do.
//! While an animation plays the view draws every frame; paused, it draws only on change.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use gpui_interop::{Fence, SharedSurface};
use windows::Win32::Foundation::{LUID, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_PRIMITIVE_TOPOLOGY_LINELIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR};

use athanor_world::mesh::{Blend, Mesh, SKIN_SIZE, SkinVertex, VERTEX_SIZE, Vertex};
use athanor_world::texture::TextureData;
use athanor_world::{Mat4, Vec3};

use crate::device::{
    CpuFence, Idle, adapter_luid, blob_bytes, compile, create_device, descriptor_heap,
    release_barrier, shader, transition,
};
use crate::gpu::{
    Descriptors, GpuRes, PreparedBuffer, PreparedTexture, SourceMip, Staging, texture_view,
};

const SLOTS: usize = 4;
const SAMPLES: u32 = 4;
const COLOR: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
const DEPTH: DXGI_FORMAT = DXGI_FORMAT_D32_FLOAT;
/// Root constants: the matrix, the light, the draw's parameters and its tint.
const WORDS: u32 = 16 + 4 + 4 + 4;

/// The most bones a pose may have: the bone constant buffer's size.
pub const MAX_BONES: usize = 1024;

/// A bone's skinning matrix: three rows, `p' = row · [p, 1]`.
pub type BoneRows = [[f32; 4]; 3];

/// The identity skinning matrix.
pub const BONE_IDENTITY: BoneRows = [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]];

/// The pose at a moment, in seconds: one skinning matrix per bone of the scene's skeleton.
pub type Animator = Arc<dyn Fn(f64) -> Vec<BoneRows> + Send + Sync>;

/// One LOD of one drawable of the file.
#[derive(Debug, Clone)]
pub struct SceneMesh {
    /// The drawable it belongs to: an index into the viewer's list, for hiding.
    pub group: u32,
    /// 0 high to 3 very low.
    pub lod: u8,
    pub mesh: Mesh,
    /// Each vertex's bones, for a posed scene; as long as the mesh's vertices.
    pub skin: Option<Vec<SkinVertex>>,
    /// Per part, the vehicle paint layer that colours it (1 primary to 7 dashboard, as
    /// `matDiffuseColor` = (2, n, n) names them); 0 for none. Empty for none at all.
    pub paint: Vec<u8>,
}

impl SceneMesh {
    pub fn new(group: u32, lod: u8, mesh: Mesh) -> Self {
        Self { group, lod, mesh, skin: None, paint: Vec::new() }
    }
}

/// What the viewer shows: every LOD of every drawable, and the textures they sample by name hash.
#[derive(Debug, Clone, Default)]
pub struct ModelScene {
    pub meshes: Vec<SceneMesh>,
    pub textures: Vec<(u32, TextureData)>,
    pub centre: [f32; 3],
    pub radius: f32,
}

/// CodeWalker's render modes, as far as one shader shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum RenderMode {
    #[default]
    Default = 0,
    /// The diffuse texture without lighting.
    Diffuse = 1,
    Normals = 2,
    Tangents = 3,
    Colour0 = 4,
    Colour1 = 5,
    TexCoord0 = 6,
    TexCoord1 = 7,
}

/// The viewer's options, applied at the next frame.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelOptions {
    pub lod: u8,
    /// Drawables hidden, by group.
    pub hidden: Vec<bool>,
    pub wireframe: bool,
    pub textures: bool,
    pub grid: bool,
    /// The grid's cell size in metres and its cells each way from the centre.
    pub grid_unit: f32,
    pub grid_count: u32,
    pub mode: RenderMode,
    /// Turns the model slowly, as a turntable.
    pub spin: bool,
    /// Vehicle paint colours by layer (index 1 primary to 7 dashboard; 0 unused).
    pub paint: [[f32; 4]; 8],
    /// Plays the animator; paused, the pose holds.
    pub playing: bool,
    /// Animation speed, 1 for real time.
    pub speed: f32,
    pub clear: [f32; 4],
    pub grid_colour: [f32; 4],
}

impl Default for ModelOptions {
    fn default() -> Self {
        Self {
            lod: 0,
            hidden: Vec::new(),
            wireframe: false,
            textures: true,
            grid: true,
            grid_unit: 1.,
            grid_count: 20,
            mode: RenderMode::Default,
            spin: false,
            paint: [[1.; 4]; 8],
            playing: true,
            speed: 1.,
            clear: [0.1, 0.1, 0.11, 1.],
            grid_colour: [0.5, 0.5, 0.5, 0.5],
        }
    }
}

/// A finished frame, as the window composites it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelFrame {
    pub texture: usize,
    pub fence: usize,
    pub fence_value: u64,
    pub width: u32,
    pub height: u32,
    slot: u8,
    generation: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ModelStats {
    pub adapter: String,
    /// Triangles and draws of the last frame.
    pub triangles: u64,
    pub draws: u32,
    pub frame_ms: f32,
    pub error: Option<String>,
    /// Where the animation is, in seconds.
    pub anim_time: f64,
}

/// The orbit camera: about `target`, at `distance`, Z up as in the game.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Orbit {
    target: Vec3,
    distance: f32,
    yaw: f32,
    pitch: f32,
}

impl Orbit {
    fn framing(centre: [f32; 3], radius: f32) -> Self {
        let r = radius.max(0.1);
        Self { target: Vec3::from_array(centre), distance: r * 2.6, yaw: 0.6, pitch: 0.35 }
    }

    /// From the target towards the eye.
    fn back(&self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        Vec3::new(cp * cy, cp * sy, sp)
    }

    fn eye(&self) -> Vec3 {
        self.target + self.back() * self.distance
    }

    /// The camera's right and up, for panning.
    fn axes(&self) -> (Vec3, Vec3) {
        let f = self.back() * -1.;
        let right = f.cross(Vec3::new(0., 0., 1.)).normalize();
        (right, right.cross(f))
    }
}

#[derive(Default)]
struct State {
    size: (u32, u32),
    latest: Option<ModelFrame>,
    taken: bool,
    painted: [Option<(u32, u8)>; 2],
    stop: bool,
    /// Something changed since the last frame.
    dirty: bool,
    scene: Option<Arc<ModelScene>>,
    /// A new scene for the thread to upload.
    new_scene: bool,
    orbit: Option<Orbit>,
    radius: f32,
    options: ModelOptions,
    stats: ModelStats,
    animator: Option<Animator>,
    /// The pose needs computing again (a new animator, a seek, or a pause).
    pose_dirty: bool,
    /// A time to jump to.
    seek: Option<f64>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

/// The window's side of a model view.
pub struct ModelViewport {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl ModelViewport {
    /// Starts the view beside the window's D3D11 device, on the same adapter.
    pub fn start(window_device: &ID3D11Device, options: ModelOptions) -> Result<Self> {
        let luid = adapter_luid(window_device)?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State { size: (1, 1), dirty: true, options, ..Default::default() }),
            wake: Condvar::new(),
        });
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("model-view".into())
            .spawn(move || {
                if let Err(e) = render_thread(&s, luid) {
                    log::error!("the model view stopped: {e:#}");
                    let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.stats.error = Some(format!("{e:#}"));
                }
            })
            .context("starting the model view thread")?;
        Ok(Self { shared, thread: Some(thread) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self, f: impl FnOnce(&mut State)) {
        let mut st = self.lock();
        f(&mut st);
        st.dirty = true;
        self.shared.wake.notify_all();
    }

    pub fn resize(&self, width: u32, height: u32) {
        let size = (width.clamp(1, 16384), height.clamp(1, 16384));
        if self.lock().size != size {
            self.changed(|st| st.size = size);
        }
    }

    /// Shows `scene`, framed by the camera.
    pub fn set_scene(&self, scene: Arc<ModelScene>) {
        self.changed(|st| {
            st.orbit = Some(Orbit::framing(scene.centre, scene.radius));
            st.radius = scene.radius.max(0.1);
            st.scene = Some(scene);
            st.new_scene = true;
        });
    }

    /// Shows `scene` in place of the current one and keeps the camera where it is, for a change
    /// of parts (a ped's clothes, a vehicle's mods) rather than of model.
    pub fn replace_scene(&self, scene: Arc<ModelScene>) {
        self.changed(|st| {
            if st.orbit.is_none() {
                st.orbit = Some(Orbit::framing(scene.centre, scene.radius));
                st.radius = scene.radius.max(0.1);
            }
            st.scene = Some(scene);
            st.new_scene = true;
        });
    }

    /// Poses the scene by `a` from now on (from its start), or not at all.
    pub fn set_animator(&self, a: Option<Animator>) {
        self.changed(|st| {
            st.animator = a;
            st.pose_dirty = true;
        });
    }

    /// Replaces the animator but keeps the time, for a change of what is shown (hidden bones)
    /// rather than of the animation.
    pub fn swap_animator(&self, a: Option<Animator>) {
        self.changed(|st| {
            let t = st.stats.anim_time;
            st.animator = a;
            st.pose_dirty = true;
            st.seek = Some(t);
        });
    }

    /// Jumps the animation to `t` seconds.
    pub fn seek(&self, t: f64) {
        self.changed(|st| {
            st.seek = Some(t.max(0.));
            st.pose_dirty = true;
        });
    }

    pub fn set_options(&self, o: ModelOptions) {
        if self.lock().options != o {
            self.changed(|st| st.options = o);
        }
    }

    /// Turns the camera about the model, in radians.
    pub fn orbit(&self, dyaw: f32, dpitch: f32) {
        self.changed(|st| {
            if let Some(o) = &mut st.orbit {
                o.yaw += dyaw;
                o.pitch = (o.pitch + dpitch).clamp(-1.55, 1.55);
            }
        });
    }

    /// Moves the camera and its target across the view, in fractions of the view's height.
    pub fn pan(&self, dx: f32, dy: f32) {
        self.changed(|st| {
            if let Some(o) = &mut st.orbit {
                let (r, u) = o.axes();
                let k = o.distance * 0.83;
                o.target = o.target + r * (-dx * k) + u * (dy * k);
            }
        });
    }

    /// Moves the camera nearer (below 1) or further (above 1).
    pub fn zoom(&self, factor: f32) {
        self.changed(|st| {
            let lo = st.radius * 0.02;
            let hi = st.radius * 60.;
            if let Some(o) = &mut st.orbit {
                o.distance = (o.distance * factor).clamp(lo.max(0.01), hi.max(1.));
            }
        });
    }

    /// Frames the whole model again.
    pub fn reset_camera(&self) {
        self.changed(|st| {
            if let Some(s) = &st.scene {
                st.orbit = Some(Orbit::framing(s.centre, s.radius));
            }
        });
    }

    /// The newest frame for this paint, marking it painted so the thread may draw the next.
    pub fn frame(&self) -> Option<ModelFrame> {
        let mut st = self.lock();
        let f = st.latest?;
        if !st.taken {
            st.taken = true;
            st.painted = [Some((f.generation, f.slot)), st.painted[0]];
            self.shared.wake.notify_all();
        }
        Some(f)
    }

    /// Whether the window should keep painting: a frame is coming or the model spins.
    pub fn busy(&self) -> bool {
        let st = self.lock();
        st.dirty || st.options.spin || !st.taken || (st.animator.is_some() && st.options.playing)
    }

    pub fn stats(&self) -> ModelStats {
        self.lock().stats.clone()
    }
}

impl Drop for ModelViewport {
    fn drop(&mut self) {
        self.lock().stop = true;
        self.shared.wake.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

const HLSL: &str = r#"
cbuffer Draw : register(b0) {
    row_major float4x4 mvp;
    float4 light;   // xyz towards the light, w ambient
    float4 params;  // x mode, y textured, z alpha cut, w unlit
    float4 tint;
};
cbuffer Bones : register(b1) {
    float4 bones[3072];
};
Texture2D diffuse : register(t0);
SamplerState smp : register(s0);

struct VIn {
    float3 pos : POSITION;
    float4 n : NORMAL;
    float4 c0 : COLOR0;
    float2 uv : TEXCOORD0;
    float4 t : TANGENT;
    float4 c1 : COLOR1;
    float2 uv1 : TEXCOORD1;
    uint4 bi : BLENDINDICES;
    float4 bw : BLENDWEIGHT;
};

struct VOut {
    float4 pos : SV_Position;
    float3 n : NORMAL;
    float4 c0 : COLOR0;
    float2 uv : TEXCOORD0;
    float3 t : TANGENT;
    float4 c1 : COLOR1;
    float2 uv1 : TEXCOORD1;
};

VOut vs(VIn i) {
    VOut o;
    float3 p = i.pos;
    float3 n = i.n.xyz;
    float3 t = i.t.xyz;
    float ws = dot(i.bw, 1);
    [branch] if (ws > 0.001) {
        float4 r0 = 0, r1 = 0, r2 = 0;
        [unroll] for (uint k = 0; k < 4; k++) {
            uint b = min(i.bi[k], 1023) * 3;
            float w = i.bw[k] / ws;
            r0 += bones[b] * w;
            r1 += bones[b + 1] * w;
            r2 += bones[b + 2] * w;
        }
        float4 p4 = float4(p, 1);
        p = float3(dot(r0, p4), dot(r1, p4), dot(r2, p4));
        n = float3(dot(r0.xyz, n), dot(r1.xyz, n), dot(r2.xyz, n));
        t = float3(dot(r0.xyz, t), dot(r1.xyz, t), dot(r2.xyz, t));
    }
    o.pos = mul(mvp, float4(p, 1));
    o.n = n;
    o.c0 = i.c0;
    o.uv = i.uv;
    o.t = t;
    o.c1 = i.c1;
    o.uv1 = i.uv1;
    return o;
}

float4 ps(VOut i, bool front : SV_IsFrontFace) : SV_Target {
    uint mode = (uint)params.x;
    float3 n = normalize(i.n + 1e-6);
    if (!front) n = -n;
    if (mode == 2) return float4(n * 0.5 + 0.5, 1);
    if (mode == 3) return float4(normalize(i.t + 1e-6) * 0.5 + 0.5, 1);
    if (mode == 4) return float4(i.c0.rgb, 1);
    if (mode == 5) return float4(i.c1.rgb, 1);
    if (mode == 6) return float4(frac(i.uv), 0, 1);
    if (mode == 7) return float4(frac(i.uv1), 0, 1);
    float4 c = float4(0.8, 0.8, 0.8, 1);
    [branch] if (params.y > 0.5) c = diffuse.Sample(smp, i.uv);
    c *= tint;
    if (c.a < params.z) discard;
    if (mode == 1 || params.w > 0.5) return c;
    float d = saturate(dot(n, light.xyz));
    float back = saturate(-dot(n, light.xyz)) * 0.15;
    return float4(c.rgb * (light.w + (1 - light.w) * d + back), c.a);
}
"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Opaque,
    Alpha,
    Wire,
    Lines,
}

struct Pipelines {
    root: ID3D12RootSignature,
    opaque: ID3D12PipelineState,
    alpha: ID3D12PipelineState,
    wire: ID3D12PipelineState,
    lines: ID3D12PipelineState,
}

fn root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature> {
    let range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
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
                    Num32BitValues: WORDS,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 1, RegisterSpace: 0 },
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
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
    ];
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_ANISOTROPIC,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        MipLODBias: 0.0,
        MaxAnisotropy: 8,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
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
        Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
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
        let blob = blob.ok_or_else(|| anyhow!("no root signature blob"))?;
        Ok(device.CreateRootSignature(0, blob_bytes(&blob))?)
    }
}

fn element(
    name: &'static [u8],
    index: u32,
    format: DXGI_FORMAT,
    offset: u32,
) -> D3D12_INPUT_ELEMENT_DESC {
    slot_element(name, index, format, offset, 0)
}

fn slot_element(
    name: &'static [u8],
    index: u32,
    format: DXGI_FORMAT,
    offset: u32,
    slot: u32,
) -> D3D12_INPUT_ELEMENT_DESC {
    D3D12_INPUT_ELEMENT_DESC {
        SemanticName: PCSTR(name.as_ptr()),
        SemanticIndex: index,
        Format: format,
        InputSlot: slot,
        AlignedByteOffset: offset,
        InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
        InstanceDataStepRate: 0,
    }
}

fn pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    vs: &ID3DBlob,
    ps: &ID3DBlob,
    kind: Kind,
) -> Result<ID3D12PipelineState> {
    let layout = [
        element(b"POSITION\0", 0, DXGI_FORMAT_R32G32B32_FLOAT, 0),
        element(b"NORMAL\0", 0, DXGI_FORMAT_R8G8B8A8_SNORM, 12),
        element(b"COLOR\0", 0, DXGI_FORMAT_R8G8B8A8_UNORM, 16),
        element(b"TEXCOORD\0", 0, DXGI_FORMAT_R32G32_FLOAT, 20),
        element(b"TANGENT\0", 0, DXGI_FORMAT_R8G8B8A8_SNORM, 28),
        element(b"COLOR\0", 1, DXGI_FORMAT_R8G8B8A8_UNORM, 32),
        element(b"TEXCOORD\0", 1, DXGI_FORMAT_R16G16_FLOAT, 36),
        // The skin stream: bones, then weights.
        slot_element(b"BLENDINDICES\0", 0, DXGI_FORMAT_R16G16B16A16_UINT, 0, 1),
        slot_element(b"BLENDWEIGHT\0", 0, DXGI_FORMAT_R8G8B8A8_UNORM, 8, 1),
    ];
    let blending = matches!(kind, Kind::Alpha | Kind::Lines);
    let mut rtv = [DXGI_FORMAT_UNKNOWN; 8];
    rtv[0] = COLOR;
    let mut blend = D3D12_BLEND_DESC::default();
    blend.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
        BlendEnable: blending.into(),
        LogicOpEnable: false.into(),
        SrcBlend: D3D12_BLEND_SRC_ALPHA,
        DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
        BlendOp: D3D12_BLEND_OP_ADD,
        SrcBlendAlpha: D3D12_BLEND_ONE,
        DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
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
            FillMode: if kind == Kind::Wire {
                D3D12_FILL_MODE_WIREFRAME
            } else {
                D3D12_FILL_MODE_SOLID
            },
            // Many game models are single sided cards seen from both sides.
            CullMode: D3D12_CULL_MODE_NONE,
            DepthClipEnable: true.into(),
            MultisampleEnable: true.into(),
            AntialiasedLineEnable: (kind == Kind::Lines).into(),
            DepthBias: if kind == Kind::Wire { -8 } else { 0 },
            SlopeScaledDepthBias: if kind == Kind::Wire { -1.0 } else { 0.0 },
            ..Default::default()
        },
        DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
            DepthEnable: true.into(),
            DepthWriteMask: if blending {
                D3D12_DEPTH_WRITE_MASK_ZERO
            } else {
                D3D12_DEPTH_WRITE_MASK_ALL
            },
            DepthFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL,
            ..Default::default()
        },
        InputLayout: D3D12_INPUT_LAYOUT_DESC {
            pInputElementDescs: layout.as_ptr(),
            NumElements: layout.len() as u32,
        },
        PrimitiveTopologyType: if kind == Kind::Lines {
            D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE
        } else {
            D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE
        },
        NumRenderTargets: 1,
        RTVFormats: rtv,
        DSVFormat: DEPTH,
        SampleDesc: DXGI_SAMPLE_DESC { Count: SAMPLES, Quality: 0 },
        ..Default::default()
    };
    // SAFETY: the descriptor and everything it points to outlive the call.
    let pso = unsafe { device.CreateGraphicsPipelineState(&desc) };
    drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
    pso.map_err(|e| anyhow!("{e}{}", crate::device::debug_messages(device)))
}

impl Pipelines {
    fn new(device: &ID3D12Device) -> Result<Self> {
        let vs = compile(HLSL, "vs", "vs_5_0")?;
        let ps = compile(HLSL, "ps", "ps_5_0")?;
        let root = root_signature(device)?;
        Ok(Self {
            opaque: pipeline(device, &root, &vs, &ps, Kind::Opaque)?,
            alpha: pipeline(device, &root, &vs, &ps, Kind::Alpha)?,
            wire: pipeline(device, &root, &vs, &ps, Kind::Wire)?,
            lines: pipeline(device, &root, &vs, &ps, Kind::Lines)?,
            root,
        })
    }
}

/// A texture of the multisampled target or depth, with its clear value.
fn target(
    device: &ID3D12Device,
    w: u32,
    h: u32,
    depth: bool,
    clear: [f32; 4],
) -> Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let format = if depth { DEPTH } else { COLOR };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: w as u64,
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: SAMPLES, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: if depth {
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE
        } else {
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
        },
    };
    let cv = if depth {
        D3D12_CLEAR_VALUE {
            Format: format,
            Anonymous: D3D12_CLEAR_VALUE_0 {
                DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 1.0, Stencil: 0 },
            },
        }
    } else {
        D3D12_CLEAR_VALUE { Format: format, Anonymous: D3D12_CLEAR_VALUE_0 { Color: clear } }
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: every descriptor is a local that outlives the call.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            if depth {
                D3D12_RESOURCE_STATE_DEPTH_WRITE
            } else {
                D3D12_RESOURCE_STATE_RENDER_TARGET
            },
            Some(&cv),
            &mut res,
        )?;
    }
    res.ok_or_else(|| anyhow!("no render target"))
}

struct Ring {
    surfaces: Vec<SharedSurface>,
    msaa: ID3D12Resource,
    _depth: ID3D12Resource,
    width: u32,
    height: u32,
    generation: u32,
}

/// One mesh on the GPU, with its draws resolved to texture slots.
struct GpuMesh {
    group: u32,
    lod: u8,
    _vb: GpuRes,
    _ib: GpuRes,
    _sb: Option<GpuRes>,
    vb_view: D3D12_VERTEX_BUFFER_VIEW,
    /// The skin stream, or the shared zero stream.
    sb_view: Option<D3D12_VERTEX_BUFFER_VIEW>,
    ib_view: D3D12_INDEX_BUFFER_VIEW,
    parts: Vec<GpuPart>,
}

#[derive(Clone, Copy)]
struct GpuPart {
    first_index: u32,
    index_count: u32,
    base_vertex: i32,
    /// The diffuse texture's descriptor, or none.
    texture: Option<u32>,
    blend: Blend,
    lines: bool,
    paint: u8,
}

struct GpuScene {
    meshes: Vec<GpuMesh>,
    _textures: Vec<GpuRes>,
    descriptors: Descriptors,
    /// The grid, rebuilt when its size changes: the buffer, its view, the vertices and its key.
    grid: Option<(GpuRes, D3D12_VERTEX_BUFFER_VIEW, u32, (u32, u32))>,
}

fn colour(c: [f32; 4]) -> u32 {
    let q = |f: f32| (f.clamp(0., 1.) * 255.).round() as u32;
    q(c[0]) | (q(c[1]) << 8) | (q(c[2]) << 16) | (q(c[3]) << 24)
}

/// Runs a one-off command list that records uploads, and waits for it.
fn upload(
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    fence: &mut CpuFence,
    record: impl FnOnce(&ID3D12GraphicsCommandList) -> Vec<GpuRes>,
) -> Result<()> {
    // SAFETY: a short-lived allocator and list owned by this call; the fence wait below keeps
    // every upload buffer alive until the GPU has read it.
    unsafe {
        let a: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let l: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None)?;
        let keep = record(&l);
        l.Close()?;
        queue.ExecuteCommandLists(&[Some(l.cast()?)]);
        fence.signal(queue)?;
        fence.wait()?;
        drop(keep);
    }
    Ok(())
}

fn build_scene(
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    fence: &mut CpuFence,
    scene: &ModelScene,
) -> Result<GpuScene> {
    let mut descriptors = Descriptors::new(device, scene.textures.len() as u32 + 1)?;
    // Slot 0: a null texture, bound for draws without one.
    let none = descriptors.alloc().ok_or_else(|| anyhow!("no descriptor"))?;
    let null = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
        },
    };
    // SAFETY: a null view into a slot of the heap just made.
    unsafe { device.CreateShaderResourceView(None, Some(&null), descriptors.cpu(none)) };
    let mut prepared_tex = Vec::new();
    let mut slots = std::collections::HashMap::new();
    for (hash, t) in &scene.textures {
        if slots.contains_key(hash) {
            continue;
        }
        let mips: Vec<SourceMip<'_>> = t
            .mips
            .iter()
            .filter_map(|m| {
                let len = (m.row_pitch * m.rows) as usize;
                Some(SourceMip {
                    row_pitch: m.row_pitch,
                    rows: m.rows,
                    bytes: t.data.get(m.offset..m.offset + len)?,
                })
            })
            .collect();
        if mips.is_empty() {
            continue;
        }
        let format = DXGI_FORMAT(t.dxgi as i32);
        let Ok(p) = PreparedTexture::new(device, format, t.width, t.height, &mips) else {
            continue;
        };
        let Some(slot) = descriptors.alloc() else { break };
        slots.insert(*hash, slot);
        prepared_tex.push((slot, p));
    }
    let mut prepared_mesh = Vec::new();
    for m in &scene.meshes {
        if m.mesh.vertices.is_empty() || m.mesh.indices.is_empty() {
            continue;
        }
        let vbytes = m.mesh.vertices.len() * VERTEX_SIZE;
        // SAFETY: `Vertex` is plain `repr(C)` data of exactly VERTEX_SIZE bytes.
        let vsrc =
            unsafe { std::slice::from_raw_parts(m.mesh.vertices.as_ptr().cast::<u8>(), vbytes) };
        let vb = PreparedBuffer::new(
            device,
            vbytes as u64,
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
            |d| d.copy_from_slice(vsrc),
        )?;
        let ibytes = m.mesh.indices.len() * 2;
        let ib =
            PreparedBuffer::new(device, ibytes as u64, D3D12_RESOURCE_STATE_INDEX_BUFFER, |d| {
                for (o, i) in d.as_chunks_mut::<2>().0.iter_mut().zip(&m.mesh.indices) {
                    o.copy_from_slice(&i.to_le_bytes());
                }
            })?;
        let parts = m
            .mesh
            .parts
            .iter()
            .enumerate()
            .map(|(k, p)| GpuPart {
                first_index: p.first_index,
                index_count: p.index_count,
                base_vertex: p.base_vertex as i32,
                texture: p.diffuse.and_then(|d| slots.get(&d.hash).copied()),
                blend: p.blend,
                lines: p.cable,
                paint: m.paint.get(k).copied().unwrap_or(0),
            })
            .collect::<Vec<_>>();
        let sb = match &m.skin {
            Some(sk) if sk.len() == m.mesh.vertices.len() => {
                let bytes = sk.len() * SKIN_SIZE;
                // SAFETY: `SkinVertex` is plain `repr(C)` data of exactly SKIN_SIZE bytes.
                let src = unsafe { std::slice::from_raw_parts(sk.as_ptr().cast::<u8>(), bytes) };
                Some((
                    PreparedBuffer::new(
                        device,
                        bytes as u64,
                        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
                        |d| d.copy_from_slice(src),
                    )?,
                    bytes,
                ))
            }
            _ => None,
        };
        prepared_mesh.push((m.group, m.lod, vb, ib, vbytes, ibytes, parts, sb));
    }
    let mut textures = Vec::new();
    let mut meshes = Vec::new();
    upload(device, queue, fence, |list| {
        let mut keep = Vec::new();
        for (slot, p) in prepared_tex {
            let (mips, format) = (p.mips(), p.format);
            let (tex, src) = p.record(list);
            texture_view(device, &descriptors, slot, &tex, format, mips);
            textures.push(tex);
            keep.push(src);
        }
        for (group, lod, vb, ib, vbytes, ibytes, parts, sb) in prepared_mesh {
            let (vb, vsrc) = vb.record(list);
            let (ib, isrc) = ib.record(list);
            keep.push(vsrc);
            keep.push(isrc);
            let (sb, sb_view) = match sb {
                Some((p, bytes)) => {
                    let (b, src) = p.record(list);
                    keep.push(src);
                    // SAFETY: a query on a live buffer.
                    let va = unsafe { b.GetGPUVirtualAddress() };
                    let view = D3D12_VERTEX_BUFFER_VIEW {
                        BufferLocation: va,
                        SizeInBytes: bytes as u32,
                        StrideInBytes: SKIN_SIZE as u32,
                    };
                    (Some(b), Some(view))
                }
                None => (None, None),
            };
            // SAFETY: plain queries on live buffers.
            let (va, ia) = unsafe { (vb.GetGPUVirtualAddress(), ib.GetGPUVirtualAddress()) };
            meshes.push(GpuMesh {
                group,
                lod,
                vb_view: D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: va,
                    SizeInBytes: vbytes as u32,
                    StrideInBytes: VERTEX_SIZE as u32,
                },
                ib_view: D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: ia,
                    SizeInBytes: ibytes as u32,
                    Format: DXGI_FORMAT_R16_UINT,
                },
                _vb: vb,
                _ib: ib,
                _sb: sb,
                sb_view,
                parts,
            });
        }
        keep
    })?;
    Ok(GpuScene { meshes, _textures: textures, descriptors, grid: None })
}

/// Lines on the ground plane through the model's base, `count` cells each way.
fn grid_vertices(unit: f32, count: u32, z: f32) -> Vec<Vertex> {
    let n = count as i32;
    let ext = unit * n as f32;
    let mut v = Vec::with_capacity((n as usize * 2 + 1) * 4);
    let grey = colour([1., 1., 1., 1.]);
    let up = 0x007F_0000u32;
    let mut push = |a: [f32; 3], b: [f32; 3], strong: bool| {
        let c = if strong { grey } else { colour([1., 1., 1., 0.55]) };
        for p in [a, b] {
            v.push(Vertex { position: p, normal: up, colour: c, colour1: c, ..Default::default() });
        }
    };
    for i in -n..=n {
        let f = i as f32 * unit;
        push([f, -ext, z], [f, ext, z], i == 0);
        push([-ext, f, z], [ext, f, z], i == 0);
    }
    v
}

fn render_thread(shared: &Shared, luid: LUID) -> Result<()> {
    let gpu = create_device(luid)?;
    let device = &gpu.device;
    let queue = &gpu.queue;
    shared.state.lock().unwrap_or_else(|e| e.into_inner()).stats.adapter = gpu.name.clone();
    let pipes = Pipelines::new(device)?;
    let (_rtv_heap, rtv_start, _) = descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1)?;
    let (_dsv_heap, dsv_start, _) = descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1)?;
    let rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_start };
    let dsv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv_start };
    // SAFETY: COM creation calls; everything is owned by this thread.
    let (allocator, list): (ID3D12CommandAllocator, ID3D12GraphicsCommandList) = unsafe {
        let a: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let l: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None)?;
        l.Close()?;
        (a, l)
    };
    let mut fence = CpuFence::new(device)?;
    let mut shared_fence = Fence::new(device)?;
    let mut ring: Option<Ring> = None;
    let mut retired: Vec<Ring> = Vec::new();
    let mut generation = 0u32;
    let mut scene: Option<GpuScene> = None;
    let mut last = Instant::now();
    // The bone matrices, written each frame into a mapped upload buffer the root reads.
    let mut bone_ring = Staging::new(device, (MAX_BONES * 48) as u64 + 256)?;
    let mut pose: Vec<BoneRows> = Vec::new();
    let mut anim_time = 0f64;
    // A stride-0 stream of one zero vertex: no bones, for meshes and lines that are not posed.
    let zero = PreparedBuffer::new(
        device,
        SKIN_SIZE as u64,
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        |d| d.fill(0),
    )?;
    let mut zero_buf = None;
    upload(device, queue, &mut fence, |list| {
        let (b, up) = zero.record(list);
        zero_buf = Some(b);
        vec![up]
    })?;
    let zero_buf = zero_buf.ok_or_else(|| anyhow!("no zero stream"))?;
    let zero_view = D3D12_VERTEX_BUFFER_VIEW {
        // SAFETY: a query on a live buffer.
        BufferLocation: unsafe { zero_buf.GetGPUVirtualAddress() },
        SizeInBytes: SKIN_SIZE as u32,
        StrideInBytes: 0,
    };
    // Last, so that an error below frees nothing the frame before still uses.
    let _idle = Idle::new(device, queue);

    loop {
        let (size, busy, new_scene, orbit, options, radius, animator, pose_now) = {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if st.stop {
                    fence.wait()?;
                    return Ok(());
                }
                let resized = ring.as_ref().is_none_or(|r| (r.width, r.height) != st.size);
                let free = st.latest.is_none() || st.taken;
                let animating = st.animator.is_some() && st.options.playing;
                if (free && (st.dirty || st.options.spin || animating)) || resized || st.new_scene {
                    break;
                }
                st = shared.wake.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            let now = Instant::now();
            let dt = (now - last).as_secs_f32().min(0.1);
            last = now;
            if st.options.spin
                && let Some(o) = &mut st.orbit
            {
                o.yaw += dt * 0.6;
            }
            if let Some(t) = st.seek.take() {
                anim_time = t;
            } else if st.animator.is_some() && st.options.playing {
                anim_time += dt as f64 * st.options.speed as f64;
            }
            st.stats.anim_time = anim_time;
            let pose_now =
                std::mem::take(&mut st.pose_dirty) || (st.animator.is_some() && st.options.playing);
            st.dirty = false;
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
            let new_scene = std::mem::take(&mut st.new_scene).then(|| st.scene.clone()).flatten();
            (
                st.size,
                busy,
                new_scene,
                st.orbit,
                st.options.clone(),
                st.radius,
                st.animator.clone(),
                pose_now,
            )
        };
        if pose_now {
            pose = match &animator {
                Some(a) => a(anim_time),
                None => Vec::new(),
            };
        }
        let started = Instant::now();
        // One frame in flight: the viewer draws seldom, so it never needs two.
        fence.wait()?;
        if let Some(s) = new_scene {
            scene = None;
            match build_scene(device, queue, &mut fence, &s) {
                Ok(g) => scene = Some(g),
                Err(e) => {
                    let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.stats.error = Some(format!("uploading the model: {e:#}"));
                }
            }
        }
        if ring.as_ref().is_none_or(|r| (r.width, r.height) != size) {
            generation += 1;
            let mut surfaces = Vec::with_capacity(SLOTS);
            for _ in 0..SLOTS {
                surfaces.push(SharedSurface::new(device, size.0, size.1, COLOR)?);
            }
            let msaa = target(device, size.0, size.1, false, options.clear)?;
            let depth = target(device, size.0, size.1, true, options.clear)?;
            // SAFETY: views of live textures into heap slots this thread owns.
            unsafe {
                device.CreateRenderTargetView(&msaa, None, rtv);
                device.CreateDepthStencilView(&depth, None, dsv);
            }
            if let Some(old) = ring.replace(Ring {
                surfaces,
                msaa,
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
        let out = r.surfaces[slot].resource();
        let aspect = r.width as f32 / r.height.max(1) as f32;
        let o = orbit.unwrap_or_else(|| Orbit::framing([0.; 3], 1.));
        let eye = o.eye();
        let near = (o.distance - radius * 1.5).max(o.distance * 0.002).max(0.005);
        let far = o.distance + radius * 3. + options.grid_unit * options.grid_count as f32 * 2.;
        let view = Mat4::look_to(eye, o.target - eye, Vec3::new(0., 0., 1.));
        let proj = Mat4::perspective(45f32.to_radians(), aspect, near, far);
        let mvp = proj.mul(&view);
        // A light from over the viewer's shoulder.
        let (right, up) = o.axes();
        let l = (o.back() + up * 0.6 + right * -0.35).normalize();
        let light = [l.x, l.y, l.z, 0.35];

        if let Some(s) = &mut scene {
            let key = (options.grid_unit.to_bits(), options.grid_count);
            if options.grid && s.grid.as_ref().is_none_or(|g| g.3 != key) {
                let v = grid_vertices(
                    options.grid_unit.max(0.001),
                    options.grid_count.clamp(1, 500),
                    0.,
                );
                let bytes = v.len() * VERTEX_SIZE;
                // SAFETY: as for the meshes.
                let src = unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), bytes) };
                let p = PreparedBuffer::new(
                    device,
                    bytes as u64,
                    D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
                    |d| d.copy_from_slice(src),
                )?;
                let mut buf = None;
                upload(device, queue, &mut fence, |list| {
                    let (b, up) = p.record(list);
                    buf = Some(b);
                    vec![up]
                })?;
                let b = buf.expect("recorded");
                // SAFETY: a query on a live buffer.
                let va = unsafe { b.GetGPUVirtualAddress() };
                let view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: va,
                    SizeInBytes: bytes as u32,
                    StrideInBytes: VERTEX_SIZE as u32,
                };
                s.grid = Some((b, view, v.len() as u32, key));
            }
        }

        let (mut triangles, mut draws) = (0u64, 0u32);
        // SAFETY: the list records on this thread only; every view and resource is live until
        // the fence wait at the top of the next frame.
        unsafe {
            allocator.Reset()?;
            list.Reset(&allocator, &pipes.opaque)?;
            list.OMSetRenderTargets(1, Some(&rtv), false, Some(&dsv));
            list.ClearRenderTargetView(rtv, &options.clear, None);
            list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 1.0, 0, None);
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
            list.SetGraphicsRootSignature(&pipes.root);
            bone_ring.reset();
            let (bb, off, bytes) = bone_ring.alloc(device, (MAX_BONES * 48) as u64, 256)?;
            for (i, out) in bytes.as_chunks_mut::<48>().0.iter_mut().enumerate() {
                let m = pose.get(i).unwrap_or(&BONE_IDENTITY);
                for (r, row) in m.iter().enumerate() {
                    for (k, v) in row.iter().enumerate() {
                        let o = r * 16 + k * 4;
                        out[o..o + 4].copy_from_slice(&v.to_le_bytes());
                    }
                }
            }
            list.SetGraphicsRootConstantBufferView(1, bb.GetGPUVirtualAddress() + off);
            if let Some(s) = &scene {
                list.SetDescriptorHeaps(&[Some(s.descriptors.heap.clone())]);
                let set_consts = |params: [f32; 4], tint: [f32; 4]| {
                    let mut c = [0f32; WORDS as usize];
                    for (i, row) in mvp.0.iter().enumerate() {
                        c[i * 4..i * 4 + 4].copy_from_slice(row);
                    }
                    c[16..20].copy_from_slice(&light);
                    c[20..24].copy_from_slice(&params);
                    c[24..28].copy_from_slice(&tint);
                    list.SetGraphicsRoot32BitConstants(0, WORDS, c.as_ptr().cast(), 0);
                };
                // Each drawable at the chosen LOD, or the nearest it has.
                let pick = |group: u32| -> Option<u8> {
                    let have = |l: u8| s.meshes.iter().any(|m| m.group == group && m.lod == l);
                    (options.lod..4).chain((0..options.lod).rev()).find(|&l| have(l))
                };
                let mut lods: Vec<Option<u8>> = Vec::new();
                let mode = options.mode as u8 as f32;
                let passes: &[(Kind, bool)] = if options.wireframe {
                    &[(Kind::Wire, false)]
                } else {
                    &[(Kind::Opaque, false), (Kind::Lines, false), (Kind::Alpha, true)]
                };
                for &(kind, alpha_pass) in passes {
                    list.SetPipelineState(match kind {
                        Kind::Opaque => &pipes.opaque,
                        Kind::Alpha => &pipes.alpha,
                        Kind::Wire => &pipes.wire,
                        Kind::Lines => &pipes.lines,
                    });
                    list.IASetPrimitiveTopology(if kind == Kind::Lines {
                        D3D_PRIMITIVE_TOPOLOGY_LINELIST
                    } else {
                        D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST
                    });
                    for m in &s.meshes {
                        if options.hidden.get(m.group as usize).copied().unwrap_or(false) {
                            continue;
                        }
                        let g = m.group as usize;
                        if lods.len() <= g {
                            lods.resize(g + 1, None);
                        }
                        if lods[g].is_none() {
                            lods[g] = Some(pick(m.group).unwrap_or(u8::MAX));
                        }
                        if lods[g] != Some(m.lod) {
                            continue;
                        }
                        list.IASetVertexBuffers(
                            0,
                            Some(&[m.vb_view, m.sb_view.unwrap_or(zero_view)]),
                        );
                        list.IASetIndexBuffer(Some(&m.ib_view));
                        for p in &m.parts {
                            let wanted = match kind {
                                Kind::Wire => !p.lines,
                                Kind::Lines => p.lines,
                                _ => !p.lines && (p.blend == Blend::Alpha) == alpha_pass,
                            };
                            if !wanted || p.index_count == 0 {
                                continue;
                            }
                            let tex = p.texture.filter(|_| options.textures && kind != Kind::Wire);
                            if let Some(t) = tex {
                                list.SetGraphicsRootDescriptorTable(2, s.descriptors.gpu(t));
                            } else {
                                // Slot 0 is the null texture.
                                list.SetGraphicsRootDescriptorTable(2, s.descriptors.gpu(0));
                            }
                            let cut = if p.blend == Blend::Cutout { 0.33 } else { 0.0 };
                            let paint = options.paint[(p.paint as usize).min(7)];
                            let (params, tint) = match kind {
                                Kind::Wire => ([0., 0., 0., 1.], [0.85, 0.85, 0.9, 1.]),
                                Kind::Lines => ([mode, 0., 0., 1.], [0.15, 0.15, 0.15, 1.]),
                                _ if p.paint > 0 => {
                                    ([mode, tex.is_some() as u8 as f32, cut, 0.], paint)
                                }
                                _ => ([mode, tex.is_some() as u8 as f32, cut, 0.], [1.; 4]),
                            };
                            set_consts(params, tint);
                            list.DrawIndexedInstanced(
                                p.index_count,
                                1,
                                p.first_index,
                                p.base_vertex,
                                0,
                            );
                            draws += 1;
                            if kind != Kind::Lines {
                                triangles += p.index_count as u64 / 3;
                            }
                        }
                    }
                }
                if options.grid
                    && let Some((_, view, n, _)) = &s.grid
                {
                    list.SetPipelineState(&pipes.lines);
                    list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_LINELIST);
                    list.IASetVertexBuffers(0, Some(&[*view, zero_view]));
                    list.SetGraphicsRootDescriptorTable(2, s.descriptors.gpu(0));
                    set_consts([0., 0., 0., 1.], options.grid_colour);
                    list.DrawInstanced(*n, 1, 0, 0);
                    draws += 1;
                }
            }
            let b = [
                transition(
                    &r.msaa,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
                ),
                transition(out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RESOLVE_DEST),
            ];
            list.ResourceBarrier(&b);
            b.into_iter().for_each(release_barrier);
            list.ResolveSubresource(out, 0, &r.msaa, 0, COLOR);
            // A shared texture crosses to the other device in the common state.
            let b = [
                transition(
                    &r.msaa,
                    D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                ),
                transition(out, D3D12_RESOURCE_STATE_RESOLVE_DEST, D3D12_RESOURCE_STATE_COMMON),
            ];
            list.ResourceBarrier(&b);
            b.into_iter().for_each(release_barrier);
            list.Close()?;
            queue.ExecuteCommandLists(&[Some(list.cast()?)]);
        }
        let value = shared_fence.signal(queue)?;
        fence.signal(queue)?;
        let frame = ModelFrame {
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
        st.stats.triangles = triangles;
        st.stats.draws = draws;
        st.stats.frame_ms = started.elapsed().as_secs_f32() * 1000.;
    }
}
