//! Key material and ciphers for GTA V (legacy PC) archives.
//!
//! As in CodeWalker, [`Keys`] is built at run time: the AES key is found in the user's own
//! `GTA5.exe`, and the NG keys, decryption tables and lookup table come from [`MAGIC`], the
//! `magic.dat` blob CodeWalker ships, which is encrypted with that AES key
//! ([`Keys::from_exe_and_magic`]). The executable alone can also be scanned for the whole set
//! ([`Keys::from_exe`]). Every value is checked against its SHA-1 digest.
//!
//! Every hot routine works in place on caller-owned buffers: no allocation per block, tables laid
//! out so one round touches 16 KiB, and large inputs split across cores.

mod aes_ecb;
mod dotnet_random;
pub mod hash;
mod hashes;
mod keys;
mod ng;
mod search;
mod util;

/// CodeWalker's `magic.dat`: the NG key set, encrypted with the executable's AES key and masked.
pub const MAGIC: &[u8] = include_bytes!("../data/magic.dat");

pub use aes_ecb::{decrypt_aes, encrypt_aes};
pub use dotnet_random::DotNetRandom;
pub use keys::{Error, KeySource, Keys, MAGIC_PAYLOAD_LEN, ScanReport};
pub use ng::{
    NG_KEY_COUNT, NG_KEY_WORDS, NG_ROUNDS, NgKey, NgTables, decrypt_ng, decrypt_ng_block,
};
pub use search::{Found, scan_exe};
