//! The world as the viewer and the map editor see it, independent of the GPU: a camera, the
//! streaming of map files around it, LOD selection, and drawables converted to one vertex
//! format and textures copied out, ready for the renderer to upload.

pub mod assets;
pub mod audio;
pub mod camera;
pub mod clouds;
pub mod collision;
pub mod details;
pub mod edit;
pub mod gizmo;
pub mod grass;
pub mod items;
pub mod lights;
pub mod math;
pub mod mesh;
pub mod navmesh;
pub mod occlusion;
pub mod paths;
pub mod pick;
pub mod popzones;
pub mod ramcache;
pub mod reduce;
pub mod scenarios;
pub mod snap;
pub mod storm;
pub mod stream;
pub mod terrainmaps;
pub mod texture;
pub mod timecycle;
pub mod traffic;
pub mod trains;
pub mod water;
pub mod xml;

pub use assets::{Assets, EntityInst, ModelData, YmapData};
pub use athanor_formats::map::{EntityFields, LodLevel};
pub use camera::{Camera, Projection};
pub use edit::Project;
pub use gizmo::{Gizmo, GizmoMode, LineVertex, Transform};
pub use items::{ItemKind, ItemRef, MapItem};
pub use math::{Frustum, Mat4, Vec3};
pub use stream::{DrawItem, EntityRef, Filter, Loaded, StreamStats, Streamer};
pub use timecycle::{Lighting, SharedTimecycle, Timecycle};
