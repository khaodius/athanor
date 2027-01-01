//! The Direct3D 12 renderer behind every 3D view.
//!
//! A viewport renders on its own thread, on its own D3D12 device created on the same adapter as
//! the window's (matched by LUID), into a ring of shared textures. The window composites the
//! newest finished frame through [`gpui_interop`]: the texture is opened on GPUI's D3D11 device
//! and a shared fence orders the two queues on the GPU, so no pixel crosses the CPU and the UI
//! thread never waits for a frame.

mod cube;
mod device;
mod gpu;
pub mod log;
mod model_viewport;
mod ngx;
mod post;
mod rt;
mod timer;
mod viewport;
mod warp;
mod world_pass;
mod world_renderer;

pub use athanor_world::Mat4;
pub use device::background_thread;
pub use model_viewport::{
    Animator, BONE_IDENTITY, BoneRows, MAX_BONES, ModelFrame, ModelOptions, ModelScene, ModelStats,
    ModelViewport, RenderMode, SceneMesh,
};
pub use rt::Status as TracingStatus;
pub use viewport::{Deletion, GizmoEdit, GizmoMode, SaveResult};
pub use viewport::{Frame, Viewport, ViewportStats, end_process, quit_all};
pub use world_renderer::{Environment, Helpers, ItemSelection, Selection, WorldStats};
