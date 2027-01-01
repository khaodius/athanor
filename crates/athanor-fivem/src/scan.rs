//! The duplicate and conflict scanner: what map packs get wrong when stacked on one server.
//!
//! - one `.ymap` name streamed by two resources (only the one started last loads);
//! - one archetype defined by more than one `.ytyp` (the last registered wins, and the others'
//!   models may draw with the wrong bounds or LOD distances);
//! - stacked entities: the same archetype placed twice at one spot, within a tolerance, in one
//!   file or across files, which z-fights and doubles collisions (a billboard pack and a map
//!   that each place the same board, or one prop listed twice in a file).
//!
//! Only the copy of each map file that loads is scanned for stacks, so an overridden copy is
//! reported once, as the override, and not again as a stack of every entity in it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use athanor_formats::{MapData, MapTypes, Resource};
use rayon::prelude::*;

use crate::Severity;
use crate::workspace::Workspace;

/// What a finding is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    SameYmap,
    DuplicateArchetype,
    StackedEntities,
    Unreadable,
}

impl Kind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::SameYmap => "same ymap name",
            Self::DuplicateArchetype => "duplicate archetype",
            Self::StackedEntities => "stacked entities",
            Self::Unreadable => "unreadable",
        }
    }
    /// What the finding does in game and how to fix it.
    pub const fn detail(self) -> &'static str {
        match self {
            Self::SameYmap => {
                "The game streams one map file per name: only the copy from the resource started last loads, and everything the other copy adds or removes is silently lost (often why a building or prop seems to have vanished). Fix: merge the two files into one, rename one of them (a new name is a new map), or order the resources so the one you want loads last."
            }
            Self::DuplicateArchetype => {
                "Two type files define one model name: the last registered wins, so the other's bounds, LOD distance, flags or texture dictionary are replaced. Props then pop out early, draw with the wrong textures or have broken collision. Fix: keep one definition (usually the newest pack's) and delete the archetype from the other .ytyp."
            }
            Self::StackedEntities => {
                "The same model is placed twice at the same spot: the surfaces z-fight (flicker), collision is doubled and the draw cost doubles. Inside one file it is usually a copy-paste slip; across resources, two packs placing the same object. Fix: Remove stacked copies for copies inside one file; for copies across resources, delete the one you do not want (Go there shows it)."
            }
            Self::Unreadable => {
                "The map or type file could not be read: escrowed (only FiveM's client can decrypt it) or corrupt. Escrowed files are fine in game but cannot be scanned."
            }
        }
    }
}

/// A place a finding points at.
#[derive(Debug, Clone, PartialEq)]
pub struct Location {
    /// Index into the workspace's resources.
    pub resource: usize,
    pub path: PathBuf,
    /// The entity's index in its map file.
    pub entity: Option<usize>,
    pub position: Option<[f32; 3]>,
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub severity: Severity,
    pub kind: Kind,
    pub message: String,
    pub at: Vec<Location>,
}

/// How near two entities of one archetype count as stacked.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Metres between positions.
    pub distance: f32,
    /// Degrees between rotations.
    pub angle: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self { distance: 0.05, angle: 2. }
    }
}

/// An entity as the scanner sees it.
#[derive(Debug, Clone, Copy)]
struct Ent {
    file: u32,
    index: u32,
    archetype: u32,
    p: [f32; 3],
    q: [f32; 4],
}

/// A map file's entities: archetype, position and stored rotation.
pub fn read_entities(bytes: &[u8]) -> Option<Vec<(u32, [f32; 3], [f32; 4])>> {
    let res = Resource::from_file(bytes).ok()?;
    let m = MapData::from_ymap(&res)?;
    Some(m.entities().map(|e| (e.archetype(), e.position(), e.rotation())).collect())
}

/// A type file's archetype names.
pub fn read_archetypes(bytes: &[u8]) -> Option<Vec<u32>> {
    let res = Resource::from_file(bytes).ok()?;
    let t = MapTypes::from_ytyp(&res)?;
    Some(t.archetypes().map(|a| a.name()).collect())
}

fn read(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

/// A name for a hash: from `names`, else `0x…`.
fn name(names: &HashMap<u32, String>, h: u32) -> String {
    names.get(&h).cloned().unwrap_or_else(|| format!("0x{h:08X}"))
}

/// Adds `lookup`'s names for the hashes `names` lacks.
fn learn(
    names: &mut HashMap<u32, String>,
    hashes: impl IntoIterator<Item = u32>,
    lookup: &dyn Fn(u32) -> Option<String>,
) {
    for h in hashes {
        if !names.contains_key(&h)
            && let Some(n) = lookup(h)
        {
            names.insert(h, n);
        }
    }
}

/// The names the workspace's own files give: every streamed file's name, without extension.
pub fn workspace_names(ws: &Workspace) -> HashMap<u32, String> {
    let mut m = HashMap::new();
    for r in &ws.resources {
        for a in &r.assets {
            let stem = a.name.rsplit_once('.').map_or(a.name.as_str(), |s| s.0);
            m.entry(athanor_crypto::hash::joaat_lower(stem.as_bytes()))
                .or_insert_with(|| stem.to_string());
        }
    }
    m
}

/// Groups of `ents` (indices) that sit on each other: one archetype, positions within
/// `o.distance` and rotations within `o.angle`.
fn stacks(ents: &[Ent], o: &Options) -> Vec<Vec<usize>> {
    let cell = o.distance.max(1e-3);
    let key = |e: &Ent| {
        let c = |v: f32| (v / cell).floor() as i32;
        (e.archetype, c(e.p[0]), c(e.p[1]), c(e.p[2]))
    };
    let mut grid: HashMap<(u32, i32, i32, i32), Vec<usize>> = HashMap::with_capacity(ents.len());
    for (i, e) in ents.iter().enumerate() {
        grid.entry(key(e)).or_default().push(i);
    }
    // Union-find over neighbouring cells.
    let mut parent: Vec<usize> = (0..ents.len()).collect();
    fn find(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    let d2 = o.distance * o.distance;
    let cos = (o.angle.to_radians() * 0.5).cos();
    for (i, e) in ents.iter().enumerate() {
        let (a, x, y, z) = key(e);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let Some(v) = grid.get(&(a, x + dx, y + dy, z + dz)) else { continue };
                    for &j in v {
                        if j <= i {
                            continue;
                        }
                        let f = &ents[j];
                        let dist2: f32 = (0..3).map(|k| (e.p[k] - f.p[k]).powi(2)).sum();
                        let dot: f32 = (0..4).map(|k| e.q[k] * f.q[k]).sum::<f32>().abs();
                        if dist2 <= d2 && dot >= cos {
                            let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                            if ri != rj {
                                parent[rj] = ri;
                            }
                        }
                    }
                }
            }
        }
    }
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..ents.len() {
        let r = find(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }
    let mut v: Vec<Vec<usize>> = groups.into_values().filter(|g| g.len() > 1).collect();
    v.sort_unstable_by_key(|g| g[0]);
    v
}

/// Scans the enabled resources. `lookup` names hashes (archetypes) the workspace's own file
/// names do not.
pub fn scan(ws: &Workspace, lookup: &dyn Fn(u32) -> Option<String>, o: &Options) -> Vec<Finding> {
    let mut names = workspace_names(ws);
    let mut out = Vec::new();
    let conflicts = ws.conflicts();

    // Map files: the loading copy of each name.
    let mut winners: HashMap<&str, (usize, &Path)> = HashMap::new();
    for (i, r) in ws.resources.iter().enumerate().filter(|(_, r)| r.enabled) {
        for a in r.assets.iter().filter(|a| a.kind == "ymap") {
            winners.insert(a.name.as_str(), (i, a.path.as_path()));
        }
    }
    for c in conflicts.iter().filter(|c| c.kind == "ymap") {
        let w = c.winner();
        let losers: Vec<&str> = c.providers[..c.providers.len() - 1]
            .iter()
            .map(|(i, _)| ws.resources[*i].name.as_str())
            .collect();
        out.push(Finding {
            severity: Severity::Warning,
            kind: Kind::SameYmap,
            message: format!(
                "{} is in {} resources: {} loads, {} never does",
                c.name,
                c.providers.len(),
                ws.resources[w].name,
                losers.join(", ")
            ),
            at: c
                .providers
                .iter()
                .map(|(i, p)| Location {
                    resource: *i,
                    path: p.clone(),
                    entity: None,
                    position: None,
                })
                .collect(),
        });
    }

    let mut files: Vec<(usize, &Path)> = winners.into_values().collect();
    files.sort_unstable_by(|a, b| a.1.cmp(b.1));
    let read_maps: Vec<Option<Vec<(u32, [f32; 3], [f32; 4])>>> =
        files.par_iter().map(|(_, p)| read(p).and_then(|b| read_entities(&b))).collect();
    let mut ents = Vec::new();
    for (fi, (f, list)) in files.iter().zip(&read_maps).enumerate() {
        match list {
            Some(list) => ents.extend(list.iter().enumerate().map(|(k, &(archetype, p, q))| Ent {
                file: fi as u32,
                index: k as u32,
                archetype,
                p,
                q,
            })),
            None => out.push(Finding {
                severity: Severity::Warning,
                kind: Kind::Unreadable,
                message: format!("{} could not be read (escrowed or corrupt)", f.1.display()),
                at: vec![Location {
                    resource: f.0,
                    path: f.1.to_path_buf(),
                    entity: None,
                    position: None,
                }],
            }),
        }
    }
    let groups = stacks(&ents, o);
    learn(&mut names, groups.iter().map(|g| ents[g[0]].archetype), lookup);
    for g in groups {
        let e0 = ents[g[0]];
        let at: Vec<Location> = g
            .iter()
            .map(|&i| {
                let e = ents[i];
                let (r, p) = files[e.file as usize];
                Location {
                    resource: r,
                    path: p.to_path_buf(),
                    entity: Some(e.index as usize),
                    position: Some(e.p),
                }
            })
            .collect();
        let same_file = at.iter().all(|l| l.path == at[0].path);
        let where_ = if same_file {
            format!(
                "in {}",
                at[0]
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            )
        } else {
            let mut rs: Vec<&str> =
                at.iter().map(|l| ws.resources[l.resource].name.as_str()).collect();
            rs.dedup();
            format!("across {}", rs.join(", "))
        };
        out.push(Finding {
            severity: Severity::Warning,
            kind: Kind::StackedEntities,
            message: format!(
                "{} placed {} times at {:.2}, {:.2}, {:.2} {where_}",
                name(&names, e0.archetype),
                g.len(),
                e0.p[0],
                e0.p[1],
                e0.p[2]
            ),
            at,
        });
    }

    // Archetypes defined twice.
    let types: Vec<(usize, &Path)> = ws
        .resources
        .iter()
        .enumerate()
        .filter(|(_, r)| r.enabled)
        .flat_map(|(i, r)| {
            r.assets.iter().filter(|a| a.kind == "ytyp").map(move |a| (i, a.path.as_path()))
        })
        .collect();
    let read_types: Vec<Option<Vec<u32>>> =
        types.par_iter().map(|(_, p)| read(p).and_then(|b| read_archetypes(&b))).collect();
    let mut defs: HashMap<u32, Vec<usize>> = HashMap::new();
    for (ti, list) in read_types.iter().enumerate() {
        for &a in list.iter().flatten() {
            let v = defs.entry(a).or_default();
            if v.last() != Some(&ti) {
                v.push(ti);
            }
        }
    }
    let mut dup: Vec<(u32, Vec<usize>)> = defs.into_iter().filter(|(_, v)| v.len() > 1).collect();
    learn(&mut names, dup.iter().map(|d| d.0), lookup);
    dup.sort_unstable_by_key(|(h, _)| name(&names, *h));
    for (h, v) in dup {
        let at: Vec<Location> = v
            .iter()
            .map(|&t| Location {
                resource: types[t].0,
                path: types[t].1.to_path_buf(),
                entity: None,
                position: None,
            })
            .collect();
        let files: Vec<String> = at
            .iter()
            .map(|l| {
                format!(
                    "{}:{}",
                    ws.resources[l.resource].name,
                    l.path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                )
            })
            .collect();
        out.push(Finding {
            severity: Severity::Warning,
            kind: Kind::DuplicateArchetype,
            message: format!(
                "archetype {} is defined {} times: {}",
                name(&names, h),
                v.len(),
                files.join(", ")
            ),
            at,
        });
    }
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.message.cmp(&b.message)));
    out
}

/// The entities to delete so each stack inside one file keeps one entity (its first), by file.
/// Stacks across files are left alone: which copy should stay is the user's call.
pub fn in_file_fixes(findings: &[Finding]) -> HashMap<PathBuf, Vec<usize>> {
    let mut m: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    for f in findings.iter().filter(|f| f.kind == Kind::StackedEntities) {
        let mut by_file: HashMap<&Path, Vec<usize>> = HashMap::new();
        for l in &f.at {
            if let Some(i) = l.entity {
                by_file.entry(&l.path).or_default().push(i);
            }
        }
        for (p, mut v) in by_file {
            v.sort_unstable();
            if v.len() > 1 {
                m.entry(p.to_path_buf()).or_default().extend(&v[1..]);
            }
        }
    }
    for v in m.values_mut() {
        v.sort_unstable();
        v.dedup();
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(file: u32, index: u32, archetype: u32, p: [f32; 3]) -> Ent {
        Ent { file, index, archetype, p, q: [0., 0., 0., 1.] }
    }

    #[test]
    fn finds_stacks() {
        let ents = [
            e(0, 0, 1, [10., 10., 10.]),
            e(0, 1, 1, [10.01, 10., 10.]),
            e(1, 0, 1, [10., 10.02, 10.]),
            e(1, 1, 2, [10., 10., 10.]),
            e(1, 2, 1, [11., 10., 10.]),
            // On a cell edge.
            e(2, 0, 3, [-0.0001, 0., 0.]),
            e(2, 1, 3, [0.0001, 0., 0.]),
        ];
        let g = stacks(&ents, &Options::default());
        assert_eq!(g, vec![vec![0, 1, 2], vec![5, 6]]);
        let mut turned = ents;
        let h = std::f32::consts::FRAC_1_SQRT_2;
        turned[1].q = [0., 0., h, h];
        assert_eq!(stacks(&turned, &Options::default())[0], vec![0, 2]);
    }

    /// A map file placing `ents` (archetype, position).
    fn ymap(ents: &[(u32, [f32; 3])]) -> Vec<u8> {
        use athanor_formats::map::{CENTITYDEF, CMAPDATA, EntityFields, YmapChanges};
        use athanor_formats::map_write::{NewMap, write_ymap};
        use athanor_formats::meta::{Field, FieldType};
        use athanor_formats::meta_write::{Schema, StructDef};
        let f = |name: &str, offset, ty, ref_index| Field {
            name: if name.is_empty() {
                0x100
            } else {
                athanor_crypto::hash::joaat(name.as_bytes())
            },
            offset,
            ty: FieldType::from_code(ty),
            sub: 0,
            ref_index,
            ref_key: 0,
        };
        let mut s = Schema::default();
        let fields = vec![f("entities", 96, 0x52, 1), f("", 0, 0x07, 0)];
        s.structs.insert(
            CMAPDATA,
            StructDef { name: CMAPDATA, key: 1, unknown: 0x400, size: 512, fields },
        );
        let fields = vec![f("archetypeName", 8, 0x4A, 0)];
        s.structs.insert(
            CENTITYDEF,
            StructDef { name: CENTITYDEF, key: 2, unknown: 0x400, size: 128, fields },
        );
        let added = ents
            .iter()
            .map(|&(archetype, position)| EntityFields {
                archetype,
                position,
                rotation: [0., 0., 0., 1.],
                scale_xy: 1.,
                scale_z: 1.,
                lod_dist: 100.,
                ..Default::default()
            })
            .collect();
        write_ymap(None, &s, &YmapChanges { added, ..Default::default() }, NewMap::default())
            .unwrap()
    }

    #[test]
    fn scans_a_server_folder() {
        let base = std::env::temp_dir().join(format!("athanor-scan-{}", std::process::id()));
        let table = athanor_crypto::hash::joaat_lower(b"prop_table_01");
        let board = athanor_crypto::hash::joaat_lower(b"billboard_01");
        let put = |res: &str, file: &str, bytes: Vec<u8>| {
            let d = base.join("[MLO]").join(res);
            std::fs::create_dir_all(d.join("stream")).unwrap();
            std::fs::write(d.join("fxmanifest.lua"), "fx_version 'cerulean'\n").unwrap();
            std::fs::write(d.join("stream").join(file), bytes).unwrap();
        };
        // One prop twice in one file; one board placed by two packs; one file in two packs.
        put(
            "zzzMileHigh",
            "dt1_21_milehigh_upper.ymap",
            ymap(&[(table, [1., 2., 3.]), (table, [1., 2., 3.]), (7, [0., 0., 0.])]),
        );
        put("DoItDigital", "power_st_boards.ymap", ymap(&[(board, [100., 50., 30.])]));
        put("PowerStreet", "power_st.ymap", ymap(&[(board, [100.01, 50., 30.])]));
        put("PowerStreet", "shared.ymap", ymap(&[(9, [5., 5., 5.])]));
        put("Other", "shared.ymap", ymap(&[(9, [5., 5., 5.])]));
        // Name the prop with a model file, as a pack ships it.
        put("zzzMileHigh", "prop_table_01.ydr", b"RSC7".to_vec());

        let ws = Workspace::open(&base);
        let found = scan(&ws, &|_| None, &Options::default());
        let msgs: Vec<&str> = found.iter().map(|f| f.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.starts_with("shared.ymap is in 2 resources")), "{msgs:#?}");
        assert!(
            msgs.iter().any(|m| m.contains("prop_table_01 placed 2 times")
                && m.contains("in dt1_21_milehigh_upper.ymap")),
            "{msgs:#?}"
        );
        assert!(
            msgs.iter().any(|m| m.contains("placed 2 times") && m.contains("across")),
            "{msgs:#?}"
        );
        // The overridden shared.ymap is not also a stack.
        assert_eq!(found.iter().filter(|f| f.kind == Kind::StackedEntities).count(), 2);

        // Fixing keeps one table and leaves the cross-pack board alone.
        let fixes = in_file_fixes(&found);
        assert_eq!(fixes.len(), 1);
        let (path, del) = fixes.iter().next().unwrap();
        assert_eq!(del, &vec![1]);
        let r =
            crate::mapmod::remove_entities(&std::fs::read(path).unwrap(), del, &[], false).unwrap();
        assert_eq!(read_entities(&r.bytes).unwrap().len(), 2);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn fixes_keep_the_first_in_a_file() {
        let loc = |p: &str, i| Location {
            resource: 0,
            path: PathBuf::from(p),
            entity: Some(i),
            position: None,
        };
        let f = Finding {
            severity: Severity::Warning,
            kind: Kind::StackedEntities,
            message: String::new(),
            at: vec![loc("a", 3), loc("a", 7), loc("b", 1)],
        };
        let m = in_file_fixes(&[f]);
        assert_eq!(m.len(), 1);
        assert_eq!(m[Path::new("a")], vec![7]);
    }
}
