//! Checks a set of map files' LOD links the way the game follows them, and says what is wrong
//! in words: parents that point past the end of their file, levels in the wrong order, child
//! counts that do not match, draw distances that leave a gap where nothing draws, map files
//! whose parent is missing.

use std::collections::HashMap;

use athanor_formats::map::{LOD_IN_PARENT_MAP, LodLevel, MapData};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Breaks in game: entities that never draw, or the wrong ones swapping in.
    Error,
    /// Works, but likely not as meant: pop-in, gaps or wasted draw distance.
    Warning,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub severity: Severity,
    /// The map file and entity index, when about one entity.
    pub map: String,
    pub entity: Option<usize>,
    pub text: String,
}

/// A map file to check, by name (without extension).
pub struct Named<'r> {
    pub name: String,
    pub map: MapData<'r>,
}

/// Checks every entity's link to its parent. `names` names hashes where it can.
pub fn check(maps: &[Named<'_>], names: &dyn Fn(u32) -> Option<String>) -> Vec<Issue> {
    let name = |h: u32| names(h).unwrap_or_else(|| format!("0x{h:08x}"));
    let by_name: HashMap<u32, usize> =
        maps.iter().enumerate().map(|(i, m)| (m.map.name(), i)).collect();
    let ents: Vec<Vec<athanor_formats::map::Entity<'_>>> =
        maps.iter().map(|m| m.map.entities().collect()).collect();
    let mut issues = Vec::new();
    // Children found for each parent: (map, index) -> count.
    let mut counted: HashMap<(usize, usize), u32> = HashMap::new();
    let push = |issues: &mut Vec<Issue>, sev, m: usize, e: Option<usize>, text: String| {
        issues.push(Issue { severity: sev, map: maps[m].name.clone(), entity: e, text });
    };

    for (mi, m) in maps.iter().enumerate() {
        let parent_map = m.map.parent();
        let pm = (parent_map != 0).then(|| by_name.get(&parent_map).copied()).flatten();
        if parent_map != 0 && pm.is_none() {
            push(
                &mut issues,
                Severity::Warning,
                mi,
                None,
                format!(
                    "parent map file {} is not among the files checked; links into it were not followed",
                    name(parent_map)
                ),
            );
        }
        for (ei, e) in ents[mi].iter().enumerate() {
            let pi = e.parent_index();
            let level = e.lod_level();
            if pi < 0 {
                if level == LodLevel::Hd {
                    push(
                        &mut issues,
                        Severity::Warning,
                        mi,
                        Some(ei),
                        format!(
                            "{} is an HD entity with no LOD parent; set its level to ORPHANHD, or it may never draw",
                            name(e.archetype())
                        ),
                    );
                }
                continue;
            }
            let pi = pi as usize;
            let own = &ents[mi];
            let in_own = e.flags() & LOD_IN_PARENT_MAP == 0
                && pi < own.len()
                && code(own[pi].lod_level()) > code(level)
                && own[pi].lod_level() != LodLevel::OrphanHd;
            let target = if in_own { Some(mi) } else { pm };
            let Some(tm) = target else {
                if parent_map == 0 {
                    push(
                        &mut issues,
                        Severity::Error,
                        mi,
                        Some(ei),
                        format!(
                            "{} names parent {pi}, but its map file has no parent map file and its own entity {pi} cannot be its parent",
                            name(e.archetype())
                        ),
                    );
                }
                continue;
            };
            let Some(p) = ents[tm].get(pi) else {
                push(
                    &mut issues,
                    Severity::Error,
                    mi,
                    Some(ei),
                    format!(
                        "{} names parent {pi}, but {} has only {} entities",
                        name(e.archetype()),
                        maps[tm].name,
                        ents[tm].len()
                    ),
                );
                continue;
            };
            *counted.entry((tm, pi)).or_default() += 1;
            if code(p.lod_level()) <= code(level) || p.lod_level() == LodLevel::OrphanHd {
                push(
                    &mut issues,
                    Severity::Error,
                    mi,
                    Some(ei),
                    format!(
                        "{} ({}) has parent {} in {} at level {}, which is not above it",
                        name(e.archetype()),
                        level.name(),
                        name(p.archetype()),
                        maps[tm].name,
                        p.lod_level().name()
                    ),
                );
            }
            if !in_own && e.flags() & LOD_IN_PARENT_MAP == 0 && tm != mi {
                push(
                    &mut issues,
                    Severity::Warning,
                    mi,
                    Some(ei),
                    format!(
                        "{} links into the parent map file without the LOD-in-parent flag (8); the game may look in its own file",
                        name(e.archetype())
                    ),
                );
            }
            let child_lod = p.child_lod_dist();
            if child_lod > 0. && e.lod_dist() > child_lod * 1.05 + 1. {
                push(
                    &mut issues,
                    Severity::Warning,
                    mi,
                    Some(ei),
                    format!(
                        "{} draws to {:.0} m but its parent {} hands over to its children at {:.0} m; the last {:.0} m are never seen",
                        name(e.archetype()),
                        e.lod_dist(),
                        name(p.archetype()),
                        child_lod,
                        e.lod_dist() - child_lod
                    ),
                );
            }
            if child_lod > 0. && e.lod_dist() > 0. && e.lod_dist() < child_lod * 0.95 - 1. {
                push(
                    &mut issues,
                    Severity::Warning,
                    mi,
                    Some(ei),
                    format!(
                        "{} stops drawing at {:.0} m, before its parent {} takes over at {:.0} m: it leaves a gap",
                        name(e.archetype()),
                        e.lod_dist(),
                        name(p.archetype()),
                        child_lod
                    ),
                );
            }
            if p.lod_dist() > 0. && p.lod_dist() <= child_lod {
                push(
                    &mut issues,
                    Severity::Error,
                    tm,
                    Some(pi),
                    format!(
                        "{} draws to {:.0} m, no further than where it hands over to its children ({:.0} m): it never draws",
                        name(p.archetype()),
                        p.lod_dist(),
                        child_lod
                    ),
                );
            }
        }
    }
    for (mi, list) in ents.iter().enumerate() {
        for (ei, e) in list.iter().enumerate() {
            let n = e.num_children();
            let found = counted.get(&(mi, ei)).copied().unwrap_or(0);
            let parents_checked =
                maps.iter().any(|m| m.map.parent() == maps[mi].map.name()) || found > 0;
            if n != found && parents_checked {
                push(
                    &mut issues,
                    Severity::Error,
                    mi,
                    Some(ei),
                    format!(
                        "{} ({}) says it has {n} children, but {found} entities among the files checked name it",
                        name(e.archetype()),
                        e.lod_level().name()
                    ),
                );
            }
        }
    }
    issues.sort_by(|a, b| {
        a.severity.cmp(&b.severity).then(a.map.cmp(&b.map)).then(a.entity.cmp(&b.entity))
    });
    issues
}

/// Levels from detailed (0) to coarse, with orphans as HD.
fn code(l: LodLevel) -> i32 {
    match l {
        LodLevel::Hd | LodLevel::OrphanHd => 0,
        LodLevel::Lod => 1,
        LodLevel::Slod1 => 2,
        LodLevel::Slod2 => 3,
        LodLevel::Slod3 => 4,
        LodLevel::Slod4 => 5,
        LodLevel::Unknown(c) => c,
    }
}
