//! FiveM resource tooling, as an optional layer over the GTA V tools: a server's `resources`
//! folder opened as a workspace (enable, disable and order resources, see which resource's
//! files override which), `fxmanifest.lua` generation and validation, streaming budget checks,
//! a duplicate and conflict scanner, vehicle and weapon pack checks, map-mod helpers (entity sets, interior proxies and
//! vanilla-entity removal ymaps), and coordinates as Lua for scripts.
//!
//! Nothing here needs the game: everything reads the files on disk, so the command line and the
//! app share it.

pub mod addon;
pub mod audit;
pub mod budget;
pub mod compress;
pub mod coords;
pub mod glob;
pub mod ipl;
pub mod lua;
pub(crate) mod luafix;
pub mod manifest;
pub mod mapmod;
pub mod merge;
pub mod scan;
pub mod workspace;
pub mod xml;

pub use manifest::{Issue, Severity};
pub use workspace::{Resource, Workspace};

use std::path::{Path, PathBuf};

/// `new` in `dir`, or `old` when only that is there: what the app wrote before it was Athanor
/// stays in use under the name it has.
pub fn existing_or_new(dir: &Path, new: &str, old: &str) -> PathBuf {
    let (n, o) = (dir.join(new), dir.join(old));
    if !n.exists() && o.exists() { o } else { n }
}

/// The asset kinds FiveM streams from a resource's `stream` folder.
pub const STREAMED: [&str; 15] = [
    "ydr", "ydd", "yft", "ytd", "ymap", "ytyp", "ybn", "ynv", "ycd", "ypt", "ynd", "ymt", "yld",
    "yed", "ysc",
];

/// Whether a lowercase extension is one FiveM streams.
#[inline]
pub fn is_streamed(ext: &str) -> bool {
    STREAMED.contains(&ext)
}

/// The lowercase extension of a file name, without the dot.
#[inline]
pub fn ext_of(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}
