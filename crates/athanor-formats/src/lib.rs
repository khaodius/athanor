//! Readers for GTA V legacy (PC) game files.
//!
//! Resource formats (`.ytd`, `.ydr`, `.ydd`, `.yft`, `.ybn`, `.ymap`, `.ytyp`) are read in
//! place over their inflated pages: a view is a pointer into the pages and each accessor is one
//! bounds-checked load, so opening a file costs its inflate and nothing else. Views never panic on
//! malformed data; broken pointers read as absent.

pub mod anim;
pub mod awc;
pub mod bounds;
pub mod builder;
pub mod cachedat;
pub mod clip;
pub mod dds;
pub mod drawable;
pub mod fragment;
pub mod gxt2;
pub mod heightmap;
pub mod map;
pub mod map_fix;
pub mod map_write;
pub mod meta;
pub mod meta_write;
pub mod mlo;
pub mod navmesh;
pub mod nodes;
pub mod pedvar;
pub mod pso;
pub mod rbf;
pub mod rel;
pub mod res;
pub mod res_write;
pub mod texture;
pub mod timecycle;
pub mod watermap;
pub mod xml;
pub mod ybn;

pub use bounds::{Bound, BoundType};
pub use drawable::{
    Drawable, DrawableDictionary, Geometry, Lod, Model, Shader, ShaderGroup, Skeleton,
};
pub use fragment::Fragment;
pub use map::{Archetype, Entity, MapData, MapTypes};
pub use meta::Meta;
pub use res::{Block, Resource};
pub use texture::{Format, Texture, TextureDictionary};
