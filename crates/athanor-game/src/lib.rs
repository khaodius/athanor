//! The game as one file system, and the indexes the world viewer and map editor run on.
//!
//! [`GameFs`] maps every archive under the game folder once, opens the archives nested in them,
//! and indexes every file by the hash of its name and its type. Later archives in load order
//! (the update archive, then DLC packs in `dlclist.xml` order) replace earlier files of the same
//! name, which is how the game itself resolves them.
//!
//! [`WorldIndex`] reads every `.ytyp` and `.ymap` header in parallel: archetypes by name hash,
//! and map files with their extents and parents, so the viewer can stream by position.

mod fs;
mod hasher;
pub mod timecycle;
mod txd;
mod world;

pub use fs::{
    FileKind, FileRef, GameFs, LoadReport, OpenError, OpenOptions, is_escrowed, renamed_from,
};
pub use hasher::{HashMap, HashSet};
pub use txd::{TxdRelations, vehicle_txd_parents};
pub use world::{ArchetypeInfo, WorldIndex, YmapInfo, ytyp_archetypes};
