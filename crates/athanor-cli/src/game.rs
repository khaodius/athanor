//! Finding the game folder and loading keys, with a local cache.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};
use athanor_crypto::Keys;
use athanor_rpf::Mapping;

pub const EXE: &str = "GTA5.exe";

/// Where the game might be, in the order they are tried: an explicit folder, `ATHANOR_GAME_DIR`,
/// then the places the installers and OpenIV record it.
pub fn find_game_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if is_game_dir(p) {
            return Ok(p.to_path_buf());
        }
        bail!("{} has no {EXE}", p.display());
    }
    if let Some(p) = std::env::var_os("ATHANOR_GAME_DIR").map(PathBuf::from)
        && is_game_dir(&p)
    {
        return Ok(p);
    }
    for p in registry_candidates() {
        if is_game_dir(&p) {
            return Ok(p);
        }
    }
    for p in [
        r"C:\Program Files (x86)\Steam\steamapps\common\Grand Theft Auto V",
        r"C:\Program Files\Rockstar Games\Grand Theft Auto V",
        r"C:\Program Files\Epic Games\GTAV",
    ] {
        let p = PathBuf::from(p);
        if is_game_dir(&p) {
            return Ok(p);
        }
    }
    bail!("the GTA V folder was not found; pass --game <folder> or set ATHANOR_GAME_DIR")
}

/// The game folder for a folder the person chose, as CodeWalker accepts it: the folder holding
/// GTA5.exe. A folder inside the game (`x64`, `update`, `mods\x64`) or the executable itself
/// resolves to that folder, so the explorer roots at the whole game. `None` finds it as
/// [`find_game_dir`] does.
pub fn resolve_game_dir(chosen: Option<&Path>) -> Result<PathBuf> {
    let Some(p) = chosen else { return find_game_dir(None) };
    if p.is_file()
        && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(EXE))
        && let Some(d) = p.parent()
    {
        return Ok(d.to_path_buf());
    }
    if let Some(d) = p.ancestors().find(|a| is_game_dir(a)) {
        return Ok(d.to_path_buf());
    }
    if !p.is_dir() {
        bail!("{} is not a folder", p.display());
    }
    bail!("{} is not the GTA V folder: neither it nor a folder above it holds {EXE}", p.display())
}

pub fn is_game_dir(p: &Path) -> bool {
    p.join(EXE).is_file()
}

fn registry_candidates() -> Vec<PathBuf> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let mut out = Vec::new();
    if let Some(mut s) =
        reg_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\Rockstar Games\GTAV", "InstallFolderSteam")
    {
        // Steam records `...\Grand Theft Auto V\GTAV`.
        if s.to_ascii_lowercase().ends_with("\\gtav") {
            s.truncate(s.len() - 5);
        }
        out.push(PathBuf::from(s));
    }
    for (key, value) in [
        (r"SOFTWARE\Rockstar Games\Grand Theft Auto V", "InstallFolder"),
        (r"SOFTWARE\Rockstar Games\Grand Theft Auto V", "InstallFolderEpic"),
    ] {
        if let Some(s) = reg_string(HKEY_LOCAL_MACHINE, key, value) {
            out.push(PathBuf::from(s));
        }
    }
    if let Some(s) = reg_string(
        HKEY_CURRENT_USER,
        r"Software\NewTechnologyStudio\OpenIV.exe\BrowseForFolder",
        "game_path_Five_pc",
    ) {
        out.push(PathBuf::from(s));
    }
    out
}

/// A `REG_SZ` from the 32-bit view, where the game's installers write.
fn reg_string(
    root: windows_sys::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY, RegGetValueW,
    };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (k, v) = (wide(key), wide(value));
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: both names are NUL-terminated, and `len` is the buffer's size in bytes.
    let rc = unsafe {
        RegGetValueW(
            root,
            k.as_ptr(),
            v.as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6432KEY,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    let n = (len as usize / 2).saturating_sub(1);
    let s = String::from_utf16_lossy(&buf[..n]);
    let s = s.trim_end_matches(['\0', '\\']).to_string();
    (!s.is_empty()).then_some(s)
}

pub use athanor_settings::data_dir;

/// Options for [`load_keys`].
#[derive(Debug, Default, Clone)]
pub struct KeyOptions {
    pub exe: Option<PathBuf>,
    pub magic: Option<PathBuf>,
    pub no_cache: bool,
    pub rescan: bool,
}

fn fingerprint(exe: &Path) -> Result<u64> {
    let m = std::fs::metadata(exe).with_context(|| format!("reading {}", exe.display()))?;
    let t = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64);
    Ok(m.len().rotate_left(32) ^ t)
}

/// `magic.dat` files that override the one built in.
fn magic_candidates(explicit: Option<&Path>, game: Option<&Path>) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = explicit {
        v.push(p.to_path_buf());
    }
    if let Some(p) = std::env::var_os("ATHANOR_MAGIC") {
        v.push(PathBuf::from(p));
    }
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        v.push(d.join("magic.dat"));
    }
    if let Some(d) = data_dir() {
        v.push(d.join("magic.dat"));
    }
    if let Some(g) = game {
        v.push(g.join("magic.dat"));
    }
    v
}

/// Builds the key set the way CodeWalker does: the AES key from the executable, then the NG set
/// from `magic.dat` decrypted with it. The `magic.dat` CodeWalker ships is built in; a file found
/// in [`magic_candidates`] overrides it. If neither decodes, the executable itself is scanned for
/// the NG set.
fn extract(exe: &Path, opts: &KeyOptions) -> Result<(Keys, String)> {
    let map = Mapping::open(exe).with_context(|| format!("opening {}", exe.display()))?;
    let found = athanor_crypto::scan_exe(map.bytes(), false);
    let Some(aes) = found.aes else {
        bail!("{} holds no AES key; is it the legacy GTA V executable?", exe.display());
    };
    // Every magic.dat on disk in order, then the built-in one; the first that decodes wins, so
    // a stale or foreign file cannot hide the good one.
    let mut errors = Vec::new();
    for p in magic_candidates(opts.magic.as_deref(), exe.parent()) {
        let Ok(bytes) = std::fs::read(&p) else { continue };
        match Keys::from_aes_and_magic(aes, &bytes) {
            Ok(k) => {
                let how = format!("AES key from {}, NG set from {}", exe.display(), p.display());
                return Ok((k, how));
            }
            Err(e) => errors.push(format!("{} is not usable: {e}", p.display())),
        }
    }
    match Keys::from_aes_and_magic(aes, athanor_crypto::MAGIC) {
        Ok(k) => {
            let how = format!("AES key from {}, NG set from the built-in magic.dat", exe.display());
            return Ok((k, how));
        }
        Err(e) => errors.push(format!("the built-in magic.dat is not usable: {e}")),
    }
    let magic_err = errors.join("; ");
    // A magic.dat that does not match this executable: look for the NG set in the executable.
    match Keys::from_exe(map.bytes()) {
        Ok(k) => Ok((k, format!("keys from {}", exe.display()))),
        Err(e) => Err(anyhow::anyhow!("{e}; {magic_err}"))
            .with_context(|| format!("extracting keys from {}", exe.display())),
    }
}

/// Loads keys: from the cache when it matches the executable, else by extracting them, then
/// writes the cache. Returns the keys and a line saying where they came from.
pub fn load_keys(game: Option<&Path>, opts: &KeyOptions) -> Result<(Keys, String)> {
    let exe = match (&opts.exe, game) {
        (Some(e), _) => e.clone(),
        (None, Some(g)) => g.join(EXE),
        (None, None) => find_game_dir(None)?.join(EXE),
    };
    let fp = fingerprint(&exe)?;
    let cache = data_dir().map(|d| d.join("keys.bin"));

    if !opts.no_cache
        && !opts.rescan
        && let Some(c) = &cache
        && let Ok(bytes) = std::fs::read(c)
        && let Ok(Some(k)) = Keys::from_cache(&bytes, fp)
    {
        return Ok((k, format!("keys from cache {}", c.display())));
    }

    let (keys, how) = extract(&exe, opts)?;

    if !opts.no_cache
        && let Some(c) = &cache
    {
        if let Some(dir) = c.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // The cache holds key material, so it stays in the user's own profile.
        let _ = std::fs::write(c, keys.to_cache(fp));
    }
    Ok((keys, how))
}
