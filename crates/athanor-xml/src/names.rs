//! Names for the hashes in meta and PSO files: structure, field and enum names, so XML shows
//! `<CMapData>` instead of `<hash_D3593FA6>`. The list is built on first use. Callers that know
//! more names (archetypes, textures, files from the game's index, as CodeWalker's `JenkIndex`
//! holds them) add them with [`add_names`], so hashes in exported XML read as names too.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use athanor_crypto::hash::{joaat, joaat_lower};

/// One known name a line.
const NAMES: &str = include_str!("meta_names.txt");

fn table() -> &'static HashMap<u32, &'static str> {
    static TABLE: OnceLock<HashMap<u32, &'static str>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut m = HashMap::with_capacity(NAMES.len() / 10);
        for n in NAMES.lines().filter(|l| !l.is_empty()) {
            m.entry(joaat(n.as_bytes())).or_insert(n);
        }
        for n in NAMES.lines().filter(|l| !l.is_empty()) {
            m.entry(joaat_lower(n.as_bytes())).or_insert(n);
        }
        m
    })
}

fn extra() -> &'static RwLock<HashMap<u32, &'static str>> {
    static EXTRA: OnceLock<RwLock<HashMap<u32, &'static str>>> = OnceLock::new();
    EXTRA.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Adds names to look hashes up by, under both their exact and lowercased hashes. Names stay
/// for the life of the process.
pub fn add_names<S: AsRef<str>>(names: impl IntoIterator<Item = S>) {
    let mut m = extra().write().unwrap_or_else(|e| e.into_inner());
    for n in names {
        let n = n.as_ref();
        if n.is_empty() {
            continue;
        }
        let (a, b) = (joaat(n.as_bytes()), joaat_lower(n.as_bytes()));
        if m.contains_key(&a) && m.contains_key(&b) {
            continue;
        }
        let s: &'static str = Box::leak(n.to_string().into_boxed_str());
        m.entry(a).or_insert(s);
        m.entry(b).or_insert(s);
    }
}

/// The name behind a hash, when known.
pub fn name(h: u32) -> Option<&'static str> {
    table()
        .get(&h)
        .copied()
        .or_else(|| extra().read().unwrap_or_else(|e| e.into_inner()).get(&h).copied())
}

/// The hash a name in XML stands for: `hash_XXXXXXXX` read as hex, a bare number as itself
/// where CodeWalker writes one, anything else hashed as written.
pub fn hash_of(s: &str) -> u32 {
    let s = s.trim();
    if s.is_empty() {
        return 0;
    }
    if let Some(h) = s.strip_prefix("hash_").and_then(|x| u32::from_str_radix(x, 16).ok()) {
        return h;
    }
    joaat(s.as_bytes())
}

/// The name, or `hash_XXXXXXXX` as CodeWalker writes unknown hashes. Zero is the empty name.
pub fn hash_str(h: u32) -> Cow<'static, str> {
    if h == 0 {
        return Cow::Borrowed("");
    }
    match name(h) {
        Some(n) => Cow::Borrowed(n),
        None => Cow::Owned(format!("hash_{h:08X}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_unknown() {
        assert_eq!(hash_str(joaat(b"CMapData")), "CMapData");
        assert_eq!(hash_str(0), "");
        assert!(hash_str(1).starts_with("hash_"));
    }
}
