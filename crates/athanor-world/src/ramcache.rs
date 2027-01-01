//! Models and texture dictionaries kept in system memory after they are read, as CodeWalker
//! keeps a 2 GB cache of loaded files: video memory frees what goes out of view under pressure,
//! and flying back finds it here, parsed, so it only needs copying to the GPU again instead of
//! reading, inflating and parsing. Least recently used goes first past the budget.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::assets::ModelData;
use crate::texture::TextureData;

pub type Txd = Arc<Vec<(u32, TextureData)>>;

#[derive(Clone)]
pub enum Entry {
    Model(Option<Arc<ModelData>>),
    Txd(Txd),
}

struct Slot {
    entry: Entry,
    bytes: usize,
    used: u64,
}

#[derive(Default)]
struct Inner {
    map: athanor_game::HashMap<u64, Slot>,
    bytes: usize,
}

/// The cache, shared by the loader threads.
pub struct RamCache {
    inner: Mutex<Inner>,
    budget: std::sync::atomic::AtomicUsize,
    tick: AtomicU64,
    /// Raised by [`clear`](Self::clear): a load that began before is not kept, since it may
    /// have read the files the clear was for.
    generation: AtomicU64,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
}

impl Default for RamCache {
    fn default() -> Self {
        // ATHANOR_RAM_CACHE_MB sets the budget; 4 GB otherwise, twice CodeWalker's.
        let mb = std::env::var("ATHANOR_RAM_CACHE_MB").ok().and_then(|v| v.parse::<usize>().ok());
        Self::new(mb.unwrap_or(4096) << 20)
    }
}

/// A model's key: its archetype, and whether every LOD was loaded.
pub fn model_key(archetype: u32, all_lods: bool) -> u64 {
    (1 << 63) | ((all_lods as u64) << 62) | archetype as u64
}

pub fn txd_key(txd: u32) -> u64 {
    txd as u64
}

/// Takes out the longest unused entries until `target` bytes are left, for the caller to free
/// after the lock.
fn shrink(g: &mut Inner, target: usize) -> Vec<Slot> {
    let mut by_age: Vec<(u64, u64)> = g.map.iter().map(|(k, s)| (s.used, *k)).collect();
    by_age.sort_unstable();
    let mut victims = Vec::new();
    for (_, k) in by_age {
        if g.bytes <= target {
            break;
        }
        if let Some(s) = g.map.remove(&k) {
            g.bytes -= s.bytes;
            victims.push(s);
        }
    }
    victims
}

impl RamCache {
    pub fn new(budget: usize) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            budget: budget.into(),
            tick: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, key: u64) -> Option<Entry> {
        let t = self.tick.fetch_add(1, Ordering::Relaxed);
        let mut g = self.lock();
        match g.map.get_mut(&key) {
            Some(s) => {
                s.used = t;
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(s.entry.clone())
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Sets the budget, unless `ATHANOR_RAM_CACHE_MB` set it.
    pub fn set_budget(&self, bytes: usize) {
        if std::env::var_os("ATHANOR_RAM_CACHE_MB").is_none() {
            self.budget.store(bytes, Ordering::Relaxed);
        }
    }

    pub fn budget(&self) -> usize {
        self.budget.load(Ordering::Relaxed)
    }

    /// Read before a load starts, and passed to [`put`](Self::put) with its result.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Marks an entry used now: the video memory copy of it was freed, so it is the one most
    /// likely to be wanted again, not the one read longest ago.
    pub fn touch(&self, key: u64) {
        let t = self.tick.fetch_add(1, Ordering::Relaxed);
        if let Some(s) = self.lock().map.get_mut(&key) {
            s.used = t;
        }
    }

    pub fn put(&self, key: u64, entry: Entry, bytes: usize, generation: u64) {
        let budget = self.budget();
        if bytes > budget / 8 {
            return;
        }
        let t = self.tick.fetch_add(1, Ordering::Relaxed);
        let mut victims = Vec::new();
        let mut g = self.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            return;
        }
        let bytes = bytes + 64;
        if let Some(old) = g.map.insert(key, Slot { entry, bytes, used: t }) {
            g.bytes -= old.bytes;
        }
        g.bytes += bytes;
        if g.bytes > budget {
            // Down to nine tenths at once, so the sort runs rarely.
            victims = shrink(&mut g, budget / 10 * 9);
        }
        // Freed after the lock: dropping hundreds of megabytes of meshes takes a while.
        drop(g);
        drop(victims);
    }

    /// Lets go of what is over the budget now, for a budget just lowered; `put` does so only
    /// when something new comes in.
    pub fn trim(&self) {
        let budget = self.budget();
        let mut g = self.lock();
        let victims = if g.bytes > budget { shrink(&mut g, budget) } else { Vec::new() };
        drop(g);
        drop(victims);
    }

    /// Everything goes: the files it was read from changed.
    pub fn clear(&self) {
        let mut g = self.lock();
        self.generation.fetch_add(1, Ordering::AcqRel);
        let old = std::mem::take(&mut g.map);
        g.bytes = 0;
        drop(g);
        drop(old);
    }

    /// Bytes held and entries.
    pub fn usage(&self) -> (usize, usize) {
        let g = self.lock();
        (g.bytes, g.map.len())
    }
}
