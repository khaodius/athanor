//! RPF7 archives: the package format of GTA V on PC.
//!
//! An archive is read straight out of a memory-mapped file. Only the table of contents is copied,
//! because it has to be decrypted; entries are then decoded from their packed 16-byte records on
//! demand, names are borrowed from the decrypted name block, and file data is a slice of the
//! mapping until it has to be decrypted or inflated. Archives inside archives are sub-slices of
//! the same mapping, so opening `update.rpf\x64\...\dlc.rpf` reads nothing but two tables.
//!
//! Layout (all little-endian):
//!
//! ```text
//! 0x00  u32 magic "RPF7"      0x04 u32 entry count
//! 0x08  u32 names length      0x0C u32 encryption (OPEN, AES, NG or 0)
//! 0x10  entry count x 16-byte entries, then the name block; both encrypted together with the
//!       archive's own key. File data is addressed in 512-byte blocks from the archive start.
//! ```

mod archive;
mod entry;
mod inflate;
#[cfg(windows)]
mod mapping;
mod resource;
mod write;

pub use archive::{Archive, Encryption, Error, Stats};
pub use entry::{Entry, EntryKind};
pub use inflate::{deflate, inflate};
#[cfg(windows)]
pub use mapping::Mapping;
pub use resource::{PageFlags, RSC7_MAGIC, resource_header};
pub use write::{Data, Dir, File, Tree, WriteError};

/// Archive data is addressed in blocks of this many bytes.
pub const BLOCK: u64 = 512;
pub const RPF7_MAGIC: u32 = 0x5250_4637;
