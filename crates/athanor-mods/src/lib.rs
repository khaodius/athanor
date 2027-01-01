//! Modding GTA V legacy the way OpenIV does, without touching the game's own files.
//!
//! - [`oiv`] reads `.oiv` packages and [`install`] runs them, into the `mods` folder (which a
//!   mod loader reads over the game's files) or into the game folder, every change kept in a
//!   [`journal`] so it can be undone;
//! - [`xml`] edits XML by splicing text, so layout and comments survive, with the XPath subset
//!   packages use; [`text`] edits lines;
//! - [`asi`] finds the ASI loader, Script Hook V, OpenIV.asi and the `.asi` plugins, and turns
//!   plugins on and off;
//! - [`zip`] reads the packages.

pub mod asi;
pub mod install;
pub mod journal;
pub mod oiv;
pub mod text;
pub mod xml;
pub use athanor_zip as zip;

pub use install::{Destination, Installer, Report, Step};
pub use oiv::Package;
