//! NVIDIA's DLSS through its NGX library: Super Resolution, Ray Reconstruction and Frame
//! Generation, evaluated on the renderer's own command lists.
//!
//! The library is NVIDIA's and is not in this repository. `build.rs` links it where it finds
//! it and sets `cfg(ngx)`; without it, opening DLSS returns why. The library is not
//! thread-safe: one renderer's thread uses it, and [`Ngx`] stays there.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};

use anyhow::{Result, anyhow};
use athanor_settings::{DlssMode, DlssModel};
use athanor_world::{Camera, Mat4, Vec3};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

type Code = u32;
type Raw = *mut c_void;

const OK: Code = 1;
const VERSION: c_int = 0x15;
const SUPER_RESOLUTION: c_int = 1;
const FRAME_GENERATION: c_int = 11;
const RAY_RECONSTRUCTION: c_int = 13;

#[repr(C)]
struct Paths {
    path: *const *const u16,
    length: c_uint,
}

#[repr(C)]
struct Common {
    paths: Paths,
    internal: Raw,
    callback: Option<extern "C" fn(*const c_char, c_int, c_int)>,
    level: c_int,
    only_callback: bool,
}

#[cfg(ngx)]
#[allow(non_snake_case)]
mod sys {
    use super::*;
    unsafe extern "C" {
        pub fn NVSDK_NGX_D3D12_Init_with_ProjectID(
            project: *const c_char,
            engine: c_int,
            engine_version: *const c_char,
            data: *const u16,
            device: Raw,
            common: *const Common,
            version: c_int,
        ) -> Code;
        pub fn NVSDK_NGX_D3D12_Shutdown1(device: Raw) -> Code;
        pub fn NVSDK_NGX_D3D12_GetCapabilityParameters(out: *mut Raw) -> Code;
        pub fn NVSDK_NGX_D3D12_AllocateParameters(out: *mut Raw) -> Code;
        pub fn NVSDK_NGX_D3D12_DestroyParameters(p: Raw) -> Code;
        pub fn NVSDK_NGX_D3D12_CreateFeature(l: Raw, id: c_int, p: Raw, out: *mut Raw) -> Code;
        pub fn NVSDK_NGX_D3D12_ReleaseFeature(h: Raw) -> Code;
        pub fn NVSDK_NGX_D3D12_EvaluateFeature_C(l: Raw, h: Raw, p: Raw, progress: Raw) -> Code;
        pub fn NVSDK_NGX_Parameter_SetUI(p: Raw, k: *const c_char, v: c_uint);
        pub fn NVSDK_NGX_Parameter_SetI(p: Raw, k: *const c_char, v: c_int);
        pub fn NVSDK_NGX_Parameter_SetF(p: Raw, k: *const c_char, v: f32);
        pub fn NVSDK_NGX_Parameter_SetD3d12Resource(p: Raw, k: *const c_char, v: Raw);
        pub fn NVSDK_NGX_Parameter_SetVoidPointer(p: Raw, k: *const c_char, v: Raw);
        pub fn NVSDK_NGX_Parameter_GetUI(p: Raw, k: *const c_char, v: *mut c_uint) -> Code;
        pub fn NVSDK_NGX_Parameter_GetI(p: Raw, k: *const c_char, v: *mut c_int) -> Code;
        pub fn NVSDK_NGX_Parameter_GetVoidPointer(p: Raw, k: *const c_char, v: *mut Raw) -> Code;
    }
}

/// The same functions for a build without the library: [`Ngx::open`] never lets them be called.
#[cfg(not(ngx))]
#[allow(non_snake_case, clippy::missing_safety_doc)]
mod sys {
    use super::*;
    macro_rules! none {
        ($($name:ident($($t:ty),*) $(-> $r:ident)?;)*) => {
            $(pub unsafe fn $name($(_: $t),*) $(-> $r)? { $(0xBAD0_0001 as $r)? })*
        };
    }
    type K = *const c_char;
    none! {
        NVSDK_NGX_D3D12_Init_with_ProjectID(K, c_int, K, *const u16, Raw, *const Common, c_int) -> Code;
        NVSDK_NGX_D3D12_Shutdown1(Raw) -> Code;
        NVSDK_NGX_D3D12_GetCapabilityParameters(*mut Raw) -> Code;
        NVSDK_NGX_D3D12_AllocateParameters(*mut Raw) -> Code;
        NVSDK_NGX_D3D12_DestroyParameters(Raw) -> Code;
        NVSDK_NGX_D3D12_CreateFeature(Raw, c_int, Raw, *mut Raw) -> Code;
        NVSDK_NGX_D3D12_ReleaseFeature(Raw) -> Code;
        NVSDK_NGX_D3D12_EvaluateFeature_C(Raw, Raw, Raw, Raw) -> Code;
        NVSDK_NGX_Parameter_SetUI(Raw, K, c_uint);
        NVSDK_NGX_Parameter_SetI(Raw, K, c_int);
        NVSDK_NGX_Parameter_SetF(Raw, K, f32);
        NVSDK_NGX_Parameter_SetD3d12Resource(Raw, K, Raw);
        NVSDK_NGX_Parameter_SetVoidPointer(Raw, K, Raw);
        NVSDK_NGX_Parameter_GetUI(Raw, K, *mut c_uint) -> Code;
        NVSDK_NGX_Parameter_GetI(Raw, K, *mut c_int) -> Code;
        NVSDK_NGX_Parameter_GetVoidPointer(Raw, K, *mut Raw) -> Code;
    }
}

extern "C" fn on_log(message: *const c_char, _: c_int, _: c_int) {
    if !message.is_null() {
        // SAFETY: the library passes a string it owns for the length of the call.
        let m = unsafe { CStr::from_ptr(message) }.to_string_lossy();
        log::info!("DLSS: {}", m.trim_end());
    }
}

fn check(code: Code, what: &str) -> Result<()> {
    if code & 0xFFF0_0000 != 0xBAD0_0000 {
        return Ok(());
    }
    let why = match code & 0xFFFFF {
        1 => "this graphics card does not support it",
        2 => "the platform refused it",
        3 => "it is made already",
        4 => "its library file is missing",
        5 => "a wrong parameter",
        7 => "the library is not started",
        8 | 14 => "a texture format it does not take",
        9 => "a texture without write access",
        10 => "a missing input",
        11 => "it could not start",
        12 => "the graphics driver is too old",
        13 => "video memory ran out",
        _ => "it failed",
    };
    Err(anyhow!("{what}: {why} ({code:#010x})"))
}

/// A parameter block.
struct Params(Raw);

impl Params {
    fn new() -> Result<Self> {
        let mut p = std::ptr::null_mut();
        // SAFETY: the library is started; it writes the pointer.
        check(unsafe { sys::NVSDK_NGX_D3D12_AllocateParameters(&mut p) }, "DLSS parameters")?;
        Ok(Self(p))
    }

    fn u(&self, k: &CStr, v: u32) {
        // SAFETY: a live block and a terminated name; the same for the ones below.
        unsafe { sys::NVSDK_NGX_Parameter_SetUI(self.0, k.as_ptr(), v) }
    }

    fn i(&self, k: &CStr, v: i32) {
        // SAFETY: as above.
        unsafe { sys::NVSDK_NGX_Parameter_SetI(self.0, k.as_ptr(), v) }
    }

    fn f(&self, k: &CStr, v: f32) {
        // SAFETY: as above.
        unsafe { sys::NVSDK_NGX_Parameter_SetF(self.0, k.as_ptr(), v) }
    }

    fn res(&self, k: &CStr, v: &ID3D12Resource) {
        // SAFETY: as above; the resource outlives the evaluation the block is for.
        unsafe { sys::NVSDK_NGX_Parameter_SetD3d12Resource(self.0, k.as_ptr(), v.as_raw()) }
    }

    /// `v` must live until the evaluation is recorded.
    fn matrix(&self, k: &CStr, v: &[[f32; 4]; 4]) {
        let p: *const [[f32; 4]; 4] = v;
        // SAFETY: as above.
        unsafe { sys::NVSDK_NGX_Parameter_SetVoidPointer(self.0, k.as_ptr(), p as Raw) }
    }

    fn get_u(&self, k: &CStr) -> u32 {
        let mut v = 0;
        // SAFETY: as above, into a local.
        unsafe { sys::NVSDK_NGX_Parameter_GetUI(self.0, k.as_ptr(), &mut v) };
        v
    }

    fn get_i(&self, k: &CStr) -> i32 {
        let mut v = 0;
        // SAFETY: as above, into a local.
        unsafe { sys::NVSDK_NGX_Parameter_GetI(self.0, k.as_ptr(), &mut v) };
        v
    }

    fn get_ptr(&self, k: &CStr) -> Raw {
        let mut v = std::ptr::null_mut();
        // SAFETY: as above, into a local.
        unsafe { sys::NVSDK_NGX_Parameter_GetVoidPointer(self.0, k.as_ptr(), &mut v) };
        v
    }
}

impl Drop for Params {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: made by the library, destroyed once.
            unsafe { sys::NVSDK_NGX_D3D12_DestroyParameters(self.0) };
        }
    }
}

/// A made feature.
struct Feature {
    handle: Raw,
    params: Params,
}

impl Feature {
    fn new(
        list: &ID3D12GraphicsCommandList,
        id: c_int,
        params: Params,
        what: &str,
    ) -> Result<Self> {
        params.u(c"CreationNodeMask", 1);
        params.u(c"VisibilityNodeMask", 1);
        let mut handle = std::ptr::null_mut();
        // SAFETY: an open list of the device the library was started with.
        let code =
            unsafe { sys::NVSDK_NGX_D3D12_CreateFeature(list.as_raw(), id, params.0, &mut handle) };
        check(code, what)?;
        Ok(Self { handle, params })
    }

    fn evaluate(&self, list: &ID3D12GraphicsCommandList, what: &str) -> Result<()> {
        // SAFETY: an open list; the block's resources and matrices are alive.
        let code = unsafe {
            sys::NVSDK_NGX_D3D12_EvaluateFeature_C(
                list.as_raw(),
                self.handle,
                self.params.0,
                std::ptr::null_mut(),
            )
        };
        check(code, what)
    }
}

impl Drop for Feature {
    fn drop(&mut self) {
        // SAFETY: released once, by [`Ngx`] when no frame in flight uses it.
        unsafe { sys::NVSDK_NGX_D3D12_ReleaseFeature(self.handle) };
    }
}

/// What Ray Reconstruction takes besides the picture.
pub struct Guides<'a> {
    pub diffuse: &'a ID3D12Resource,
    pub specular: &'a ID3D12Resource,
    /// World space normals, the roughness in alpha.
    pub normals: &'a ID3D12Resource,
    pub hit: &'a ID3D12Resource,
    /// For row vectors, as NVIDIA's own engines keep them.
    pub world_to_view: [[f32; 4]; 4],
    pub view_to_clip: [[f32; 4]; 4],
}

/// A frame to scale. All but the output are readable by compute shaders, the output writable.
pub struct Inputs<'a> {
    pub colour: &'a ID3D12Resource,
    pub output: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    /// To where each pixel was, in the render's pixels.
    pub motion: &'a ID3D12Resource,
    pub jitter: [f32; 2],
    pub reset: bool,
    pub render: (u32, u32),
    /// With them, Ray Reconstruction denoises it as well.
    pub guides: Option<Guides<'a>>,
}

/// What the scaling feature was made for.
#[derive(Clone, Copy, PartialEq)]
struct Scaling {
    rebuild: bool,
    mode: DlssMode,
    model: DlssModel,
    render: (u32, u32),
    out: (u32, u32),
}

#[derive(Clone, Copy, PartialEq)]
struct Generating {
    format: DXGI_FORMAT,
    size: (u32, u32),
    render: (u32, u32),
}

/// A finished frame to put others before.
pub struct Generate<'a> {
    /// The picture, readable by compute shaders, with the generated ones' size and format.
    pub frame: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    pub motion: &'a ID3D12Resource,
    /// The size of the depth and motion.
    pub render: (u32, u32),
    pub jitter: [f32; 2],
    pub cam: &'a Camera,
    pub last: &'a Camera,
    pub aspect: f32,
    pub reset: bool,
}

/// The library started on a device.
pub struct Ngx {
    device: ID3D12Device,
    caps: Params,
    /// Why each feature is missing here.
    pub no_scaling: Option<String>,
    pub no_rebuild: Option<String>,
    pub no_generation: Option<String>,
    /// The most frames shown for each drawn.
    pub most: u32,
    scaling: Option<(Scaling, Feature)>,
    generating: Option<(Generating, Feature)>,
    /// Features the last frames may still use, and the frames left to wait.
    old: Vec<(Feature, u32)>,
}

/// The name the library knows a quality by, as its preset hints spell it.
const fn quality(mode: DlssMode) -> (i32, &'static str) {
    match mode {
        DlssMode::Performance => (0, "Performance"),
        DlssMode::Balanced => (1, "Balanced"),
        DlssMode::Quality => (2, "Quality"),
        DlssMode::UltraPerformance => (3, "UltraPerformance"),
        DlssMode::Off | DlssMode::Dlaa => (5, "DLAA"),
    }
}

/// The share of the output's width and height each mode draws at.
pub const fn share(mode: DlssMode) -> f32 {
    match mode {
        DlssMode::Off | DlssMode::Dlaa => 1.,
        DlssMode::Quality => 1. / 1.5,
        DlssMode::Balanced => 0.58,
        DlssMode::Performance => 0.5,
        DlssMode::UltraPerformance => 1. / 3.,
    }
}

fn wide(s: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_os_str().encode_wide().chain([0]).collect()
}

impl Ngx {
    /// Starts the library.
    pub fn open(device: &ID3D12Device) -> Result<Self> {
        if !cfg!(ngx) {
            return Err(anyhow!(
                "this build has no DLSS: run scripts/fetch-dlss.ps1, then build again"
            ));
        }
        let exe = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf()));
        let mut dirs: Vec<Vec<u16>> = Vec::new();
        if let Some(d) = std::env::var_os("ATHANOR_DLSS_DIR") {
            dirs.push(wide(d.as_ref()));
        }
        if let Some(d) = &exe {
            dirs.extend([wide(d), wide(&d.join("dlss"))]);
            // Tests run from `deps`, a folder below where the build puts the library's files:
            // without them it takes whatever version the driver has of some, and misses others.
            if cfg!(test)
                && let Some(up) = d.parent()
            {
                dirs.push(wide(up));
            }
        }
        let paths: Vec<*const u16> = dirs.iter().map(|d| d.as_ptr()).collect();
        let data = std::env::temp_dir().join("athanor-dlss");
        let _ = std::fs::create_dir_all(&data);
        let common = Common {
            paths: Paths { path: paths.as_ptr(), length: paths.len() as u32 },
            internal: std::ptr::null_mut(),
            callback: Some(on_log),
            level: 0,
            only_callback: true,
        };
        // SAFETY: every pointer is to a local that outlives the call.
        let code = unsafe {
            sys::NVSDK_NGX_D3D12_Init_with_ProjectID(
                c"5b0f6c0e-6f0a-4a5c-9f0e-3c1d7a2b84d1".as_ptr(),
                0,
                c"0.1".as_ptr(),
                wide(&data).as_ptr(),
                device.as_raw(),
                &common,
                VERSION,
            )
        };
        check(code, "DLSS")?;
        let mut p = std::ptr::null_mut();
        // SAFETY: the library is started; it writes the pointer.
        let code = unsafe { sys::NVSDK_NGX_D3D12_GetCapabilityParameters(&mut p) };
        if let Err(e) = check(code, "DLSS") {
            // SAFETY: started just above, with nothing made from it.
            unsafe { sys::NVSDK_NGX_D3D12_Shutdown1(device.as_raw()) };
            return Err(e);
        }
        let caps = Params(p);
        let missing = |name: &str, what: &str| -> Option<String> {
            let key = |k: &str| CString::new(format!("{name}.{k}")).unwrap();
            if caps.get_i(&key("Available")) != 0 {
                return None;
            }
            if caps.get_i(&key("NeedsUpdatedDriver")) != 0 {
                let (a, b) = ("MinDriverVersionMajor", "MinDriverVersionMinor");
                let (a, b) = (caps.get_u(&key(a)), caps.get_u(&key(b)));
                return Some(format!("{what} needs graphics driver {a}.{b:02} or newer"));
            }
            let code = caps.get_i(&key("FeatureInitResult")) as u32;
            Some(match check(code, what) {
                Err(e) => e.to_string(),
                Ok(()) => format!("{what} is not available on this graphics card"),
            })
        };
        let no_scaling = missing("SuperSampling", "DLSS Super Resolution");
        let no_rebuild = missing("SuperSamplingDenoising", "DLSS Ray Reconstruction");
        let no_generation = missing("FrameGeneration", "DLSS Frame Generation");
        let most = if no_generation.is_some() {
            1
        } else {
            caps.get_u(c"DLSSG.MultiFrameCountMax").max(1) + 1
        };
        for no in [&no_scaling, &no_rebuild, &no_generation].into_iter().flatten() {
            log::info!("{no}");
        }
        log::info!("DLSS is ready: up to {most} frames for each drawn");
        Ok(Self {
            device: device.clone(),
            caps,
            no_scaling,
            no_rebuild,
            no_generation,
            most,
            scaling: None,
            generating: None,
            old: Vec::new(),
        })
    }

    /// Starts a frame: features no frame uses any more are released.
    pub fn next_frame(&mut self) {
        self.old.retain_mut(|(_, left)| {
            *left = left.saturating_sub(1);
            *left > 0
        });
    }

    fn retire(&mut self, f: Option<Feature>) {
        self.old.extend(f.map(|f| (f, 4)));
    }

    /// The size a mode is drawn at.
    pub fn render_size(&self, mode: DlssMode, rebuild: bool, out: (u32, u32)) -> (u32, u32) {
        let s = share(mode);
        let plain = [out.0, out.1].map(|v| ((v as f32 * s).round() as u32).clamp(1, v.max(1)));
        let name =
            if rebuild { c"DLSSDOptimalSettingsCallback" } else { c"DLSSOptimalSettingsCallback" };
        let f = self.caps.get_ptr(name);
        if f.is_null() || matches!(mode, DlssMode::Off | DlssMode::Dlaa) {
            return (plain[0], plain[1]);
        }
        self.caps.u(c"Width", out.0);
        self.caps.u(c"Height", out.1);
        self.caps.i(c"PerfQualityValue", quality(mode).0);
        self.caps.i(c"RTXValue", 0);
        // SAFETY: the library's own callback, of this type by its documentation.
        let code = unsafe {
            std::mem::transmute::<Raw, unsafe extern "C" fn(Raw) -> Code>(f)(self.caps.0)
        };
        let (w, h) = (self.caps.get_u(c"OutWidth"), self.caps.get_u(c"OutHeight"));
        if code != OK || w == 0 || h == 0 || w > out.0 || h > out.1 {
            return (plain[0], plain[1]);
        }
        (w, h)
    }

    /// Makes the scaling feature for these sizes, unless it is made already.
    pub fn prepare(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        rebuild: bool,
        mode: DlssMode,
        model: DlssModel,
        render: (u32, u32),
        out: (u32, u32),
    ) -> Result<()> {
        let want = Scaling { rebuild, mode, model, render, out };
        if self.scaling.as_ref().is_some_and(|(s, _)| *s == want) {
            return Ok(());
        }
        let old = self.scaling.take().map(|s| s.1);
        self.retire(old);
        let p = Params::new()?;
        p.u(c"Width", render.0);
        p.u(c"Height", render.1);
        p.u(c"OutWidth", out.0);
        p.u(c"OutHeight", out.1);
        let (q, name) = quality(mode);
        p.i(c"PerfQualityValue", q);
        // High dynamic range, motion at the render's size, reversed depth, its own exposure.
        p.i(c"DLSS.Feature.Create.Flags", 1 | 2 | 8 | 64);
        let f = if rebuild {
            p.i(c"DLSS.Denoise.Mode", 1);
            // The roughness is with the normals, and the depth is the hardware's.
            p.u(c"DLSS.Roughness.Mode", 1);
            p.u(c"DLSS.Use.HW.Depth", 1);
            Feature::new(list, RAY_RECONSTRUCTION, p, "DLSS Ray Reconstruction")?
        } else {
            p.i(c"DLSS.Enable.Output.Subrects", 0);
            let hint = match model {
                DlssModel::Auto => 0,
                DlssModel::J => 10,
                DlssModel::K => 11,
                DlssModel::L => 12,
                DlssModel::M => 13,
            };
            let key = CString::new(format!("DLSS.Hint.Render.Preset.{name}")).unwrap();
            p.u(&key, hint);
            Feature::new(list, SUPER_RESOLUTION, p, "DLSS Super Resolution")?
        };
        log::info!("DLSS: {name} from {render:?} to {out:?}, rays rebuilt: {rebuild}");
        self.scaling = Some((want, f));
        Ok(())
    }

    /// Whether the scaling feature rebuilds rays too.
    pub fn rebuilds(&self) -> bool {
        self.scaling.as_ref().is_some_and(|s| s.0.rebuild)
    }

    /// Records the scaling. Every binding of the list has to be set again after it.
    pub fn scale(&self, list: &ID3D12GraphicsCommandList, i: &Inputs) -> Result<()> {
        let (_, f) = self.scaling.as_ref().ok_or_else(|| anyhow!("DLSS is not prepared"))?;
        let p = &f.params;
        p.res(c"Color", i.colour);
        p.res(c"Output", i.output);
        p.res(c"Depth", i.depth);
        p.res(c"MotionVectors", i.motion);
        p.f(c"Jitter.Offset.X", i.jitter[0]);
        p.f(c"Jitter.Offset.Y", i.jitter[1]);
        p.i(c"Reset", i.reset as i32);
        p.f(c"MV.Scale.X", 1.);
        p.f(c"MV.Scale.Y", 1.);
        p.u(c"DLSS.Render.Subrect.Dimensions.Width", i.render.0);
        p.u(c"DLSS.Render.Subrect.Dimensions.Height", i.render.1);
        p.f(c"DLSS.Pre.Exposure", 1.);
        p.f(c"DLSS.Exposure.Scale", 1.);
        if let Some(g) = &i.guides {
            p.res(c"DLSS.Input.DiffuseAlbedo", g.diffuse);
            p.res(c"DLSS.Input.SpecularAlbedo", g.specular);
            p.res(c"GBuffer.Normals", g.normals);
            p.res(c"DLSSD.SpecularHitDistance", g.hit);
            p.matrix(c"WorldToViewMatrix", &g.world_to_view);
            p.matrix(c"ViewToClipMatrix", &g.view_to_clip);
        }
        f.evaluate(list, "DLSS")
    }

    /// Gives the scaling's memory back.
    pub fn stop_scaling(&mut self) {
        let old = self.scaling.take().map(|s| s.1);
        self.retire(old);
    }

    /// Gives the generation's memory back.
    pub fn stop_generating(&mut self) {
        let old = self.generating.take().map(|s| s.1);
        self.retire(old);
    }

    /// Records the frames between the last one given and this one, a texture each, writable by
    /// compute shaders. Every binding of the list has to be set again after it.
    pub fn generate(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        g: &Generate,
        into: &[&ID3D12Resource],
    ) -> Result<()> {
        // SAFETY: a query on a live resource.
        let d = unsafe { g.frame.GetDesc() };
        let want =
            Generating { format: d.Format, size: (d.Width as u32, d.Height), render: g.render };
        let mut reset = g.reset;
        if self.generating.as_ref().is_none_or(|(s, _)| *s != want) {
            self.stop_generating();
            let p = Params::new()?;
            p.u(c"Width", want.size.0);
            p.u(c"Height", want.size.1);
            p.u(c"DLSSG.BackbufferFormat", want.format.0 as u32);
            p.u(c"DLSSG.InternalWidth", want.render.0);
            p.u(c"DLSSG.InternalHeight", want.render.1);
            p.u(c"DLSSG.DynamicResolution", 0);
            let f = Feature::new(list, FRAME_GENERATION, p, "DLSS Frame Generation")?;
            self.generating = Some((want, f));
            reset = true;
        }
        let (_, f) = self.generating.as_ref().unwrap();
        let p = &f.params;
        // The camera at the origin: far from it, clip space loses the map's fine positions.
        let here = Camera { position: Vec3::ZERO, ..*g.cam };
        let last = Camera { position: g.last.position - g.cam.position, ..*g.last };
        let proj = g.cam.projection(g.aspect);
        let (vp, was) = (here.view_projection(g.aspect), last.view_projection(g.aspect));
        let back = was.mul(&vp.inverse());
        // For row vectors, as NVIDIA's own engines keep them.
        let clip = proj.transpose().0;
        let unclip = proj.inverse().transpose().0;
        let to_last = back.transpose().0;
        let from_last = back.inverse().transpose().0;
        let lens = Mat4::IDENTITY.0;
        p.res(c"DLSSG.Backbuffer", g.frame);
        p.res(c"DLSSG.MVecs", g.motion);
        p.res(c"DLSSG.Depth", g.depth);
        p.matrix(c"DLSSG.CameraViewToClip", &clip);
        p.matrix(c"DLSSG.ClipToCameraView", &unclip);
        p.matrix(c"DLSSG.ClipToLensClip", &lens);
        p.matrix(c"DLSSG.ClipToPrevClip", &to_last);
        p.matrix(c"DLSSG.PrevClipToClip", &from_last);
        p.f(c"DLSSG.JitterOffsetX", g.jitter[0]);
        p.f(c"DLSSG.JitterOffsetY", g.jitter[1]);
        p.f(c"DLSSG.MvecScaleX", 1.);
        p.f(c"DLSSG.MvecScaleY", 1.);
        p.f(c"DLSSG.CameraPinholeOffsetX", 0.);
        p.f(c"DLSSG.CameraPinholeOffsetY", 0.);
        let (fwd, right) = (g.cam.forward(), g.cam.right());
        let up = right.cross(fwd);
        for (keys, v) in [
            ([c"DLSSG.CameraPosX", c"DLSSG.CameraPosY", c"DLSSG.CameraPosZ"], g.cam.position),
            ([c"DLSSG.CameraUpX", c"DLSSG.CameraUpY", c"DLSSG.CameraUpZ"], up),
            ([c"DLSSG.CameraRightX", c"DLSSG.CameraRightY", c"DLSSG.CameraRightZ"], right),
            ([c"DLSSG.CameraFwdX", c"DLSSG.CameraFwdY", c"DLSSG.CameraFwdZ"], fwd),
        ] {
            for (k, v) in keys.into_iter().zip([v.x, v.y, v.z]) {
                p.f(k, v);
            }
        }
        p.f(c"DLSSG.CameraNear", g.cam.near);
        p.f(c"DLSSG.CameraFar", g.cam.far);
        p.f(c"DLSSG.CameraFOV", g.cam.fov_y);
        p.f(c"DLSSG.CameraAspectRatio", g.aspect);
        p.u(c"DLSSG.ColorBuffersHDR", 0);
        p.u(c"DLSSG.DepthInverted", 1);
        p.u(c"DLSSG.CameraMotionIncluded", 1);
        p.u(c"DLSSG.Reset", reset as u32);
        p.u(c"DLSSG.NotRenderingGameFrames", 0);
        p.u(c"DLSSG.OrthoProjection", 0);
        p.f(c"DLSSG.MvecInvalidValue", f32::MAX);
        p.u(c"DLSSG.MvecDilated", 0);
        p.u(c"DLSSG.MenuDetectionEnabled", 0);
        p.f(c"DLSSG.MinRelativeLinearDepthObjectSeparation", 40.);
        p.u(c"DLSSG.MultiFrameCount", into.len() as u32);
        for (k, to) in into.iter().enumerate() {
            p.res(c"DLSSG.OutputInterpolated", to);
            p.u(c"DLSSG.MultiFrameIndex", k as u32 + 1);
            f.evaluate(list, "DLSS Frame Generation")?;
        }
        Ok(())
    }
}

impl Drop for Ngx {
    /// The renderer waits for the GPU before it drops this.
    fn drop(&mut self) {
        self.scaling = None;
        self.generating = None;
        self.old.clear();
        drop(std::mem::replace(&mut self.caps, Params(std::ptr::null_mut())));
        // SAFETY: nothing made by the library is left, and no frame in flight uses it.
        unsafe { sys::NVSDK_NGX_D3D12_Shutdown1(self.device.as_raw()) };
    }
}

/// The library is one a process: tests that open it take turns.
#[cfg(test)]
pub(crate) static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// Without NVIDIA's card or library it says why, and leaves the device alone.
    #[test]
    fn opens_or_says_why_not() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let mut device: Option<ID3D12Device> = None;
        let level = windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        // SAFETY: a plain creation call.
        if unsafe { D3D12CreateDevice(None, level, &mut device) }.is_err() {
            return;
        }
        let device = device.unwrap();
        match Ngx::open(&device) {
            Ok(n) => {
                for size in [(1920, 1080), (3840, 2160)] {
                    let (w, h) = n.render_size(DlssMode::Performance, false, size);
                    assert!(w <= size.0 && h <= size.1 && w * 3 >= size.0, "{w}x{h}");
                }
                eprintln!("{:?} {:?} {:?}", n.no_scaling, n.no_rebuild, n.no_generation);
            }
            Err(e) => {
                eprintln!("{e:#}");
                assert!(!e.to_string().is_empty());
            }
        }
        // SAFETY: a query on a live device.
        unsafe { device.GetDeviceRemovedReason() }.unwrap();
    }
}
