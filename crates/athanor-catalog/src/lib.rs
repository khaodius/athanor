//! Every archetype that can be placed in a map: its name, a fuzzy search over all of them, and a
//! picture of each, drawn on the CPU so that browsing takes nothing from the GPU's frame.

pub mod fuzzy;
pub mod raster;
pub mod thumb;

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use athanor_crypto::hash::joaat_lower;
use athanor_formats::drawable::DrawableDictionary;
use athanor_formats::map::ArchetypeKind;
use athanor_game::{FileKind, FileRef};
use athanor_world::Assets;
use rayon::prelude::*;

use fuzzy::Pattern;

/// One placeable archetype.
#[derive(Debug, Clone)]
pub struct Entry {
    pub hash: u32,
    pub name: Arc<str>,
    /// Which of a-z, 0-9 and `_` the name has, one bit each: a search looks no further at a
    /// name without all of its own.
    mask: u64,
    /// The name is known; else it is the hash written out.
    pub named: bool,
    /// Defined, or its model replaced, by the project's own files.
    pub custom: bool,
    /// The archetype's box, in metres.
    pub size: [f32; 3],
    /// The model dictionary it is in, when it is in one: where an unknown name can be read.
    ydd: Option<FileRef>,
}

fn mask_of(s: &str) -> u64 {
    s.bytes().fold(0, |m, b| {
        m | match b {
            b'a'..=b'z' => 1 << (b - b'a'),
            b'A'..=b'Z' => 1 << (b - b'A'),
            b'0'..=b'9' => 1 << (26 + b - b'0'),
            b'_' => 1 << 36,
            _ => 0,
        }
    })
}

/// What a search looks through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    All,
    /// The movable and dressing models: names starting with `prop_`, or with it after a pack's
    /// prefix (`ch_prop_`, `v_ilev_`, `p_`).
    Props,
    /// The project's own.
    Custom,
}

fn is_prop(name: &str) -> bool {
    let has = |p: &[u8]| name.as_bytes().windows(p.len()).any(|w| w.eq_ignore_ascii_case(p));
    let starts = |p: &str| name.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p));
    has(b"prop_") || starts("p_") || starts("v_ilev_") || starts("v_ret_") || starts("v_res_")
}

/// The archetypes, in name order, those without a known name last.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub entries: Vec<Entry>,
}

/// One search result: the entry's index and how well it matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub index: u32,
    pub score: i32,
}

impl Catalog {
    /// Lists every archetype with a model. Interiors are left out: they are placed as interior
    /// instances, not entities. `known` adds names the archives' file names do not give.
    pub fn build(assets: &Assets, known: &HashMap<u32, Arc<str>>) -> Self {
        let list: Vec<_> = assets.world.archetypes.values().collect();
        let mut entries: Vec<Entry> = list
            .par_iter()
            .filter(|a| a.kind != ArchetypeKind::Mlo)
            .filter_map(|a| {
                let (kind, file) = a.asset(&assets.fs)?;
                let name = assets
                    .fs
                    .name_of(a.name)
                    .map(Arc::from)
                    .or_else(|| known.get(&a.name).cloned())
                    .or_else(|| {
                        // A project's files are not among the archives' names.
                        let n = assets.fs.name(file);
                        let stem = n.rsplit_once('.').map_or(&*n, |(s, _)| s);
                        (joaat_lower(stem.as_bytes()) == a.name).then(|| Arc::from(stem))
                    });
                let named = name.is_some();
                let name = name.unwrap_or_else(|| format!("{:#010x}", a.name).into());
                Some(Entry {
                    hash: a.name,
                    mask: mask_of(&name),
                    name,
                    named,
                    custom: a.ytyp.is_loose() || file.is_loose(),
                    size: std::array::from_fn(|i| (a.aabb.max[i] - a.aabb.min[i]).max(0.)),
                    ydd: (kind == FileKind::Ydd).then_some(file),
                })
            })
            .collect();
        entries.par_sort_unstable_by(|a, b| {
            (!a.named, &a.name, a.hash).cmp(&(!b.named, &b.name, b.hash))
        });
        Self { entries }
    }

    /// The model dictionaries holding archetypes whose names are not known.
    pub fn unnamed_dictionaries(&self) -> Vec<FileRef> {
        let mut v: Vec<FileRef> =
            self.entries.iter().filter(|e| !e.named).filter_map(|e| e.ydd).collect();
        v.sort_unstable_by_key(|f| (f.archive, f.entry));
        v.dedup();
        v
    }

    /// The entries matching `query`, best first; all of them in order for an empty one. Words
    /// match on their own, in any order; a name's hash finds it too.
    pub fn search(&self, query: &str, scope: Scope) -> Vec<Hit> {
        let within = |e: &Entry| match scope {
            Scope::All => true,
            Scope::Props => is_prop(&e.name),
            Scope::Custom => e.custom,
        };
        let words: Vec<(Pattern, u64)> =
            query.split_whitespace().map(|w| (Pattern::new(w), mask_of(w))).collect();
        if words.is_empty() {
            return self
                .entries
                .par_iter()
                .enumerate()
                .filter(|(_, e)| within(e))
                .map(|(i, _)| Hit { index: i as u32, score: 0 })
                .collect();
        }
        let need = words.iter().fold(0, |m, w| m | w.1);
        let hash = parse_hash(query.trim());
        let mut hits: Vec<Hit> = self
            .entries
            .par_iter()
            .enumerate()
            .filter_map(|(i, e)| {
                if hash == Some(e.hash) {
                    return within(e).then_some(Hit { index: i as u32, score: i32::MAX });
                }
                if e.mask & need != need || !within(e) {
                    return None;
                }
                let mut score = 0;
                for (p, _) in &words {
                    score += p.matches(&e.name)?.score;
                }
                Some(Hit { index: i as u32, score })
            })
            .collect();
        // Equal matches: the shorter name first, then name order.
        hits.par_sort_unstable_by_key(|h| {
            (-(h.score as i64), self.entries[h.index as usize].name.len(), h.index)
        });
        hits
    }
}

/// The byte ranges of `name` that `query` matched, to highlight.
pub fn matched(query: &str, name: &str) -> Vec<Range<usize>> {
    let mut v: Vec<Range<usize>> = query
        .split_whitespace()
        .filter_map(|w| Pattern::new(w).matches(name))
        .flat_map(|m| m.ranges(name))
        .collect();
    v.sort_unstable_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(l) if r.start <= l.end => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// A hash typed as `0x` hex or as a decimal number.
pub fn parse_hash(s: &str) -> Option<u32> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse::<u32>().ok().or_else(|| s.parse::<i32>().ok().map(|v| v as u32)),
    }
}

/// Reads the names of the models in dictionaries, which the archives do not list. Several
/// threads can share `next`, each taking the next dictionary, until `stop`.
pub fn read_names(
    assets: &Assets,
    files: &[FileRef],
    next: &AtomicUsize,
    stop: impl Fn() -> bool,
    out: &mut Vec<(u32, Arc<str>)>,
) {
    while !stop() {
        let Some(&f) = files.get(next.fetch_add(1, Ordering::Relaxed)) else { return };
        let Some(res) = assets.fs.resource(f) else { continue };
        for (h, d) in DrawableDictionary::from_ydd(&res).entries() {
            // `name.#dr`, or the name alone.
            let n = d.name();
            let n = n.split_once('.').map_or(n, |(s, _)| s);
            if !n.is_empty() && joaat_lower(n.as_bytes()) == h {
                out.push((h, n.into()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(names: &[&str]) -> Catalog {
        Catalog {
            entries: names
                .iter()
                .map(|n| Entry {
                    hash: joaat_lower(n.as_bytes()),
                    name: (*n).into(),
                    mask: mask_of(n),
                    named: true,
                    custom: n.starts_with("my_"),
                    size: [1.; 3],
                    ydd: None,
                })
                .collect(),
        }
    }

    fn found<'a>(c: &'a Catalog, q: &str, s: Scope) -> Vec<&'a str> {
        c.search(q, s).iter().map(|h| &*c.entries[h.index as usize].name).collect()
    }

    #[test]
    fn finds_by_words_in_any_order() {
        let c = catalog(&["prop_bench_01a", "prop_wooden_bench", "prop_bin_01a", "my_bench"]);
        assert_eq!(found(&c, "bench wood", Scope::All), ["prop_wooden_bench"]);
        assert_eq!(found(&c, "bnch1", Scope::All), ["prop_bench_01a"]);
        assert_eq!(found(&c, "", Scope::All).len(), 4);
        assert_eq!(found(&c, "bench", Scope::Custom), ["my_bench"]);
        assert_eq!(found(&c, "", Scope::Props).len(), 3);
        assert!(found(&c, "zebra", Scope::All).is_empty());
    }

    #[test]
    fn a_whole_word_comes_before_scattered_letters() {
        let c = catalog(&["prop_barrel_exp_01a", "prop_big_enchilada_shop", "prop_bench_05"]);
        assert_eq!(found(&c, "bench", Scope::All)[0], "prop_bench_05");
    }

    #[test]
    fn finds_by_hash() {
        let c = catalog(&["prop_bench_01a", "prop_bin_01a"]);
        let h = c.entries[1].hash;
        assert_eq!(found(&c, &format!("{h:#x}"), Scope::All), ["prop_bin_01a"]);
        assert_eq!(found(&c, &(h as i32).to_string(), Scope::All), ["prop_bin_01a"]);
    }

    #[test]
    fn highlights_join() {
        assert_eq!(matched("bench prop", "prop_bench"), vec![0..4, 5..10]);
        assert_eq!(matched("ben nch", "prop_bench"), vec![5..10]);
    }
}
