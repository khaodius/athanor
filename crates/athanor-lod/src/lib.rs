//! LOD and occluder generation for map files, as heavy custom maps need to run well in game:
//! a LOD hierarchy (LOD and SLOD map files with their parent links, child counts and draw
//! distances) over a set of HD entities, proxy meshes for the levels made from the entities'
//! own geometry (written as `.ydr`), and box and mesh occluders filled from the solid parts of buildings.

pub mod check;
pub mod cluster;
pub mod generate;
pub mod hierarchy;
pub mod occlude;
pub mod proxy;
pub mod simplify;
pub mod source;
