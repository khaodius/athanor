//! The assembled key set, how it is built from the user's executable, and its cache format.

use sha1::{Digest, Sha1};

use crate::hash::{joaat, ng_name_hash};
use crate::ng::{NG_KEY_COUNT, NG_KEY_WORDS, NgKey, NgTables, decrypt_ng};
use crate::search::{Found, scan_exe};
use crate::util::{le_u32, zeroed_box};
use crate::{DotNetRandom, decrypt_aes, hashes};

const NG_KEYS_LEN: usize = NG_KEY_COUNT * NG_KEY_WORDS * 4; // 27 472
const NG_TABLES_LEN: usize = std::mem::size_of::<NgTables>(); // 278 528
/// The decoded size of a `magic.dat` payload: NG keys, decryption tables, name lookup table and
/// the 16-byte audio key.
pub const MAGIC_PAYLOAD_LEN: usize = NG_KEYS_LEN + NG_TABLES_LEN + 256 + 16;

const CACHE_MAGIC: &[u8; 4] = b"RCWK";
const CACHE_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the AES key was not found; is this the legacy GTA5.exe?")]
    AesKeyNotFound,
    #[error(
        "the executable holds {keys} of 101 NG keys, {tables} of 272 decryption tables and {lut} \
         lookup table; supply magic.dat to complete the set"
    )]
    NgIncomplete { keys: usize, tables: usize, lut: u8 },
    #[error("magic.dat could not be decoded: {0}")]
    Magic(&'static str),
    #[error("{0} does not match its known digest")]
    Digest(&'static str),
    #[error("the key cache is not valid: {0}")]
    Cache(&'static str),
}

/// Where a key set came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    /// Every value was found in the executable.
    Executable,
    /// The AES key came from the executable and the NG set from `magic.dat`.
    ExecutableAndMagic,
    /// Read back from a cache written earlier.
    Cache,
}

/// Counts from a scan, for a status line.
#[derive(Debug, Clone, Copy)]
pub struct ScanReport {
    pub aes: bool,
    pub lut: bool,
    pub ng_keys: usize,
    pub ng_tables: usize,
}

/// The full key set for legacy PC archives.
pub struct Keys {
    pub aes: [u8; 32],
    pub ng_keys: Box<[NgKey; NG_KEY_COUNT]>,
    pub ng_tables: Box<NgTables>,
    /// Folds archive and file names before they pick an NG key.
    pub lut: [u8; 256],
    /// The audio (AWC) key, present when the set came from `magic.dat`.
    pub awc: Option<[u32; 4]>,
    pub source: KeySource,
}

impl Clone for Keys {
    /// Copies the tables heap to heap; a plain `Box::clone` would build the 272 KiB table on
    /// the stack first.
    fn clone(&self) -> Self {
        // SAFETY: all-zero is a valid array of integers.
        let mut ng_keys: Box<[NgKey; NG_KEY_COUNT]> = unsafe { zeroed_box() };
        ng_keys[..].copy_from_slice(&self.ng_keys[..]);
        // SAFETY: as above.
        let mut ng_tables: Box<NgTables> = unsafe { zeroed_box() };
        ng_tables[..].copy_from_slice(&self.ng_tables[..]);
        Self {
            aes: self.aes,
            ng_keys,
            ng_tables,
            lut: self.lut,
            awc: self.awc,
            source: self.source,
        }
    }
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print key material.
        f.debug_struct("Keys").field("source", &self.source).finish_non_exhaustive()
    }
}

fn empty_keys() -> Box<[NgKey; NG_KEY_COUNT]> {
    // SAFETY: integer arrays are valid when zeroed.
    unsafe { zeroed_box() }
}

fn empty_tables() -> Box<NgTables> {
    // SAFETY: integer arrays are valid when zeroed.
    unsafe { zeroed_box() }
}

fn fill_keys(dst: &mut [NgKey; NG_KEY_COUNT], src: &[u8]) {
    for (k, chunk) in dst.iter_mut().zip(src.as_chunks::<{ NG_KEY_WORDS * 4 }>().0.iter()) {
        for (w, b) in k.iter_mut().zip(chunk.as_chunks::<4>().0.iter()) {
            *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        }
    }
}

fn fill_tables(dst: &mut NgTables, src: &[u8]) {
    let flat = dst.as_flattened_mut().as_flattened_mut();
    for (w, b) in flat.iter_mut().zip(src.as_chunks::<4>().0.iter()) {
        *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    }
}

fn key_bytes(k: &NgKey) -> [u8; NG_KEY_WORDS * 4] {
    let mut out = [0u8; NG_KEY_WORDS * 4];
    for (i, w) in k.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn table_bytes(t: &[u32; 256]) -> [u8; 1024] {
    let mut out = [0u8; 1024];
    for (i, w) in t.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

impl Keys {
    /// Builds the whole set from the executable alone.
    pub fn from_exe(exe: &[u8]) -> Result<Self, Error> {
        Self::from_found(scan_exe(exe, true))
    }

    /// Finds the AES key in the executable and decodes the NG set from `magic.dat` with it. This
    /// only hashes 32-byte windows, so it is the fast path.
    pub fn from_exe_and_magic(exe: &[u8], magic: &[u8]) -> Result<Self, Error> {
        let found = scan_exe(exe, false);
        let aes = found.aes.ok_or(Error::AesKeyNotFound)?;
        Self::from_aes_and_magic(aes, magic)
    }

    /// Tries the executable alone first and falls back to `magic.dat` for whatever it lacks.
    pub fn from_exe_auto(exe: &[u8], magic: Option<&[u8]>) -> Result<(Self, ScanReport), Error> {
        let found = scan_exe(exe, magic.is_none());
        let report = ScanReport {
            aes: found.aes.is_some(),
            lut: found.lut.is_some(),
            ng_keys: found.ng_keys_found(),
            ng_tables: found.ng_tables_found(),
        };
        match magic {
            Some(m) => {
                let aes = found.aes.ok_or(Error::AesKeyNotFound)?;
                Ok((Self::from_aes_and_magic(aes, m)?, report))
            }
            None => Ok((Self::from_found(found)?, report)),
        }
    }

    fn from_found(found: Found) -> Result<Self, Error> {
        let aes = found.aes.ok_or(Error::AesKeyNotFound)?;
        let (keys, tables) = (found.ng_keys_found(), found.ng_tables_found());
        let (Some(lut), true, true) = (found.lut, keys == NG_KEY_COUNT, tables == 272) else {
            return Err(Error::NgIncomplete { keys, tables, lut: found.lut.is_some() as u8 });
        };
        let mut ng_keys = empty_keys();
        for (dst, src) in ng_keys.iter_mut().zip(&found.ng_keys) {
            let src = src.as_deref().unwrap_or_default();
            for (w, b) in dst.iter_mut().zip(src.as_chunks::<4>().0.iter()) {
                *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
        }
        let mut ng_tables = empty_tables();
        for (i, src) in found.ng_tables.iter().enumerate() {
            let t = &mut ng_tables[i / 16][i % 16];
            let src = src.as_deref().unwrap_or_default();
            for (w, b) in t.iter_mut().zip(src.as_chunks::<4>().0.iter()) {
                *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
        }
        Ok(Self { aes, ng_keys, ng_tables, lut, awc: None, source: KeySource::Executable })
    }

    /// Decodes `magic.dat`: unmask with the .NET random stream seeded by the AES key's hash,
    /// AES-decrypt, inflate, then split. Every part is checked against its digest.
    pub fn from_aes_and_magic(aes: [u8; 32], magic: &[u8]) -> Result<Self, Error> {
        let digest: [u8; 20] = Sha1::digest(aes).into();
        if digest != hashes::AES_KEY {
            return Err(Error::Digest("the AES key"));
        }
        let mut db = magic.to_vec();
        let mut rnd = DotNetRandom::new(joaat(&aes) as i32);
        for _ in 0..4 {
            rnd.sub_bytes_from(&mut db);
        }
        decrypt_aes(&aes, &mut db);
        let b = miniz_oxide::inflate::decompress_to_vec(&db)
            .map_err(|_| Error::Magic("the payload does not inflate"))?;
        if b.len() < MAGIC_PAYLOAD_LEN {
            return Err(Error::Magic("the payload is shorter than expected"));
        }
        let (k, rest) = b.split_at(NG_KEYS_LEN);
        let (t, rest) = rest.split_at(NG_TABLES_LEN);
        let (l, a) = rest.split_at(256);
        let mut ng_keys = empty_keys();
        fill_keys(&mut ng_keys, k);
        let mut ng_tables = empty_tables();
        fill_tables(&mut ng_tables, t);
        let keys = Self {
            aes,
            ng_keys,
            ng_tables,
            lut: l.try_into().unwrap(),
            awc: Some([le_u32(a, 0), le_u32(a, 4), le_u32(a, 8), le_u32(a, 12)]),
            source: KeySource::ExecutableAndMagic,
        };
        keys.verify()?;
        Ok(keys)
    }

    /// Checks every value against its known digest.
    pub fn verify(&self) -> Result<(), Error> {
        let d = |b: &[u8]| -> [u8; 20] { Sha1::digest(b).into() };
        if d(&self.aes) != hashes::AES_KEY {
            return Err(Error::Digest("the AES key"));
        }
        if d(&self.lut) != hashes::LUT {
            return Err(Error::Digest("the name lookup table"));
        }
        for (k, want) in self.ng_keys.iter().zip(&hashes::NG_KEYS) {
            if &d(&key_bytes(k)) != want {
                return Err(Error::Digest("an NG key"));
            }
        }
        for (i, want) in hashes::NG_TABLES.iter().enumerate() {
            if &d(&table_bytes(&self.ng_tables[i / 16][i % 16])) != want {
                return Err(Error::Digest("an NG decryption table"));
            }
        }
        Ok(())
    }

    /// The NG key for a file or archive of this name and size.
    #[inline]
    pub fn ng_key(&self, name: &[u8], length: u32) -> &NgKey {
        let h = ng_name_hash(&self.lut, name);
        let i = h.wrapping_add(length).wrapping_add(61) % NG_KEY_COUNT as u32;
        &self.ng_keys[i as usize]
    }

    #[inline]
    pub fn decrypt_ng(&self, data: &mut [u8], name: &[u8], length: u32) {
        decrypt_ng(&self.ng_tables, self.ng_key(name, length), data);
    }

    #[inline]
    pub fn decrypt_aes(&self, data: &mut [u8]) {
        decrypt_aes(&self.aes, data);
    }

    /// Serializes the set for a local cache, tagged with an opaque fingerprint of the executable
    /// it came from (size and modification time, say) so a game update invalidates it.
    pub fn to_cache(&self, fingerprint: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + MAGIC_PAYLOAD_LEN);
        out.extend_from_slice(CACHE_MAGIC);
        out.extend_from_slice(&CACHE_VERSION.to_le_bytes());
        out.extend_from_slice(&fingerprint.to_le_bytes());
        out.extend_from_slice(&self.aes);
        for k in self.ng_keys.iter() {
            out.extend_from_slice(&key_bytes(k));
        }
        for w in self.ng_tables.as_flattened().as_flattened() {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out.extend_from_slice(&self.lut);
        let awc = self.awc.unwrap_or_default();
        out.push(self.awc.is_some() as u8);
        for w in awc {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }

    /// Reads a cache written by [`Keys::to_cache`]. `Ok(None)` means it belongs to another
    /// executable.
    pub fn from_cache(data: &[u8], fingerprint: u64) -> Result<Option<Self>, Error> {
        let want = 16 + 32 + NG_KEYS_LEN + NG_TABLES_LEN + 256 + 1 + 16;
        if data.len() != want || &data[0..4] != CACHE_MAGIC {
            return Err(Error::Cache("wrong size or tag"));
        }
        if le_u32(data, 4) != CACHE_VERSION {
            return Err(Error::Cache("older format"));
        }
        if u64::from_le_bytes(data[8..16].try_into().unwrap()) != fingerprint {
            return Ok(None);
        }
        let mut p = 16;
        let aes: [u8; 32] = data[p..p + 32].try_into().unwrap();
        p += 32;
        let mut ng_keys = empty_keys();
        fill_keys(&mut ng_keys, &data[p..p + NG_KEYS_LEN]);
        p += NG_KEYS_LEN;
        let mut ng_tables = empty_tables();
        fill_tables(&mut ng_tables, &data[p..p + NG_TABLES_LEN]);
        p += NG_TABLES_LEN;
        let lut: [u8; 256] = data[p..p + 256].try_into().unwrap();
        p += 256;
        let has_awc = data[p] != 0;
        p += 1;
        let awc = has_awc.then(|| {
            [le_u32(data, p), le_u32(data, p + 4), le_u32(data, p + 8), le_u32(data, p + 12)]
        });
        let keys = Self { aes, ng_keys, ng_tables, lut, awc, source: KeySource::Cache };
        keys.verify()?;
        Ok(Some(keys))
    }
}
