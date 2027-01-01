//! Peds and vehicles, as CodeWalker's ped and vehicle viewers show them: the models the game,
//! its DLC packs and FiveM resources define, a ped's components, textures and props, a
//! vehicle's mod kits and colours, and skeletons posed by clip dictionaries.
//!
//! Nothing here draws: the viewers turn what this crate finds into scenes for the model view,
//! and the command line lists it.

pub mod catalog;
pub mod meta;
mod mod_bones;
pub mod node;
pub mod ped;
pub mod pose;
pub mod scene;
pub mod vehicle;

pub use catalog::{Catalog, Loc, Note, PedFiles};
pub use meta::{Colour, Kit, ModVisible, PedInit, Tables, Variation, VehicleInit};
pub use ped::{CompSel, Ped, PedSel, Poser};
pub use pose::{Rows, Skel};
pub use scene::{Piece, Scene};
pub use vehicle::{VehSel, Vehicle};

/// The bone tags of a vehicle's wheels: front, then middle and rear.
pub const FRONT_WHEELS: [u16; 2] = [27922, 26418];
pub const REAR_WHEELS: [u16; 8] = [29921, 29922, 29923, 27902, 5857, 5858, 5859, 26398];
/// Right-hand wheels, which CodeWalker mirrors.
pub const RIGHT_WHEELS: [u16; 5] = [26418, 5857, 5858, 5859, 26398];
