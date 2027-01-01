//! The LOD hierarchy over a set of HD entities: a LOD level above them, then SLOD levels
//! above that, each level's entities parents of groups of the level below.
//!
//! The game links levels by index: an entity's `parentIndex` names an entity of the map file
//! its own file's `parent` names (with `LOD_IN_PARENT_MAPDATA` set in its flags), the parent
//! counts its children in `numChildren`, swaps to them inside its `childLodDist`, and draws
//! out to its own `lodDist`. Each level here becomes one map file whose parent is the next.

use athanor_formats::map::EntityFields;

use crate::cluster::cluster;

/// An HD entity to put under the hierarchy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdEntity {
    pub fields: EntityFields,
    /// World bounds.
    pub min: [f32; 3],
    pub max: [f32; 3],
}

/// How one level above the HD entities groups the level below and how far it draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LevelSpec {
    /// Width of the square cells children are grouped by, in metres.
    pub cell: f32,
    /// Most children one parent takes.
    pub max_children: usize,
    /// Draw distance of this level's entities; raised where the children need more.
    pub lod_dist: f32,
}

impl LevelSpec {
    /// Defaults in the range the game's own map uses: LODs grouped by 80 m out to 750 m,
    /// SLOD1 by 300 m to 1500 m, SLOD2 by 900 m to 3000 m, SLOD3 by 2500 m to 6000 m.
    pub const DEFAULTS: [Self; 4] = [
        Self { cell: 80., max_children: 32, lod_dist: 750. },
        Self { cell: 300., max_children: 32, lod_dist: 1500. },
        Self { cell: 900., max_children: 32, lod_dist: 3000. },
        Self { cell: 2500., max_children: 32, lod_dist: 6000. },
    ];
}

/// What a level's entity draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    /// An existing archetype: a LOD model made for its one HD child, placed as the child is.
    Existing(u32),
    /// A proxy made from its children's geometry, named and built later.
    Proxy,
}

/// One entity of a level above the HD entities.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// Indices into the level below (the HD entities for the first level).
    pub children: Vec<u32>,
    pub model: Model,
    pub position: [f32; 3],
    /// As stored, like [`EntityFields::rotation`].
    pub rotation: [f32; 4],
    pub scale_xy: f32,
    pub scale_z: f32,
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub lod_dist: f32,
    pub child_lod_dist: f32,
    /// Index into the level above, when there is one.
    pub parent: Option<u32>,
}

impl Node {
    pub fn centre(&self) -> [f32; 3] {
        std::array::from_fn(|k| (self.min[k] + self.max[k]) * 0.5)
    }

    pub fn radius(&self) -> f32 {
        let d: [f32; 3] = std::array::from_fn(|k| self.max[k] - self.min[k]);
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() * 0.5
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    /// One entry per level above HD: LOD, SLOD1, SLOD2, SLOD3. At most four.
    pub levels: Vec<LevelSpec>,
    /// A draw distance for every HD entity put under a LOD; else each keeps its own.
    pub hd_lod_dist: Option<f32>,
    /// HD entities with no LOD model of their own are grouped under proxies made from their
    /// geometry; without this they stay as they are.
    pub proxies: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { levels: LevelSpec::DEFAULTS[..2].to_vec(), hd_lod_dist: None, proxies: true }
    }
}

/// The hierarchy built over a list of HD entities.
#[derive(Debug, Clone, Default)]
pub struct Hierarchy {
    /// Each HD entity's parent in the first level, and its draw distance under it.
    pub hd_parent: Vec<Option<u32>>,
    pub hd_lod_dist: Vec<f32>,
    /// Levels from LOD upward.
    pub levels: Vec<Vec<Node>>,
}

impl Hierarchy {
    /// How many HD entities a LOD covers.
    pub fn linked(&self) -> usize {
        self.hd_parent.iter().filter(|p| p.is_some()).count()
    }
}

/// Builds the hierarchy. `lod_model` names an existing LOD archetype for an HD archetype, if
/// it has one (`foo` drawn far away as `foo_lod`, for instance): those HD entities each get
/// that model as their own parent, placed as they are. The rest are grouped under proxies
/// when [`Options::proxies`] is on. Levels above the first group the level below.
pub fn build(hd: &[HdEntity], opt: &Options, lod_model: impl Fn(u32) -> Option<u32>) -> Hierarchy {
    let mut h = Hierarchy {
        hd_parent: vec![None; hd.len()],
        hd_lod_dist: hd
            .iter()
            .map(|e| opt.hd_lod_dist.unwrap_or(e.fields.lod_dist).max(1.))
            .collect(),
        levels: Vec::new(),
    };
    let Some(first) = opt.levels.first() else { return h };

    let mut level = Vec::new();
    let mut loose = Vec::new();
    for (i, e) in hd.iter().enumerate() {
        match lod_model(e.fields.archetype) {
            Some(lod) => {
                let f = &e.fields;
                let mut n = Node {
                    children: vec![i as u32],
                    model: Model::Existing(lod),
                    position: f.position,
                    rotation: f.rotation,
                    scale_xy: f.scale_xy,
                    scale_z: f.scale_z,
                    min: e.min,
                    max: e.max,
                    lod_dist: 0.,
                    child_lod_dist: 0.,
                    parent: None,
                };
                distances(&mut n, h.hd_lod_dist[i], first);
                h.hd_parent[i] = Some(level.len() as u32);
                level.push(n);
            }
            None if opt.proxies => loose.push(i as u32),
            None => {}
        }
    }
    let centres: Vec<[f32; 3]> = loose
        .iter()
        .map(|&i| {
            let e = &hd[i as usize];
            std::array::from_fn(|k| (e.min[k] + e.max[k]) * 0.5)
        })
        .collect();
    for group in cluster(&centres, first.cell, first.max_children) {
        let children: Vec<u32> = group.iter().map(|&g| loose[g as usize]).collect();
        let bounds: Vec<_> =
            children.iter().map(|&c| (hd[c as usize].min, hd[c as usize].max)).collect();
        let child_lod = children.iter().map(|&c| h.hd_lod_dist[c as usize]).fold(0f32, f32::max);
        let idx = level.len() as u32;
        for &c in &children {
            h.hd_parent[c as usize] = Some(idx);
        }
        level.push(proxy(children, bounds.into_iter(), child_lod, first));
    }
    if level.is_empty() {
        return h;
    }
    h.levels.push(level);

    for spec in opt.levels.iter().skip(1).take(3) {
        let below = h.levels.last_mut().expect("a level was pushed");
        let centres: Vec<[f32; 3]> = below.iter().map(Node::centre).collect();
        let mut next = Vec::new();
        for group in cluster(&centres, spec.cell, spec.max_children) {
            let idx = next.len() as u32;
            for &c in &group {
                below[c as usize].parent = Some(idx);
            }
            let bounds: Vec<_> =
                group.iter().map(|&c| (below[c as usize].min, below[c as usize].max)).collect();
            let child_lod = group.iter().map(|&c| below[c as usize].lod_dist).fold(0f32, f32::max);
            next.push(proxy(group, bounds.into_iter(), child_lod, spec));
        }
        h.levels.push(next);
    }
    h
}

/// A proxy over children with these bounds, placed at their centre.
fn proxy(
    children: Vec<u32>,
    bounds: impl Iterator<Item = ([f32; 3], [f32; 3])>,
    child_lod: f32,
    spec: &LevelSpec,
) -> Node {
    let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
    for (lo, hi) in bounds {
        for k in 0..3 {
            min[k] = min[k].min(lo[k]);
            max[k] = max[k].max(hi[k]);
        }
    }
    let mut n = Node {
        children,
        model: Model::Proxy,
        position: std::array::from_fn(|k| ((min[k] + max[k]) * 0.5 * 4.).round() / 4.),
        rotation: [0., 0., 0., 1.],
        scale_xy: 1.,
        scale_z: 1.,
        min,
        max,
        lod_dist: 0.,
        child_lod_dist: 0.,
        parent: None,
    };
    distances(&mut n, child_lod, spec);
    n
}

/// A parent swaps to its children inside the farthest of their draw distances, and draws out
/// to its level's distance, or further when its children reach further plus its own size.
fn distances(n: &mut Node, child_lod: f32, spec: &LevelSpec) {
    n.child_lod_dist = child_lod;
    n.lod_dist = spec.lod_dist.max(child_lod + n.radius()).max(child_lod * 1.5).round();
}

/// The game's LOD level codes (`rage__eLodType`) for the levels above HD.
pub const fn level_code(level: usize) -> i32 {
    match level {
        0 => 1, // LOD
        1 => 2, // SLOD1
        2 => 3, // SLOD2
        _ => 4, // SLOD3
    }
}

/// The levels' names, as their map files and proxies are named.
pub const LEVEL_NAMES: [&str; 4] = ["lod", "slod1", "slod2", "slod3"];

#[cfg(test)]
mod tests {
    use super::*;

    fn hd(archetype: u32, x: f32, y: f32) -> HdEntity {
        HdEntity {
            fields: EntityFields {
                archetype,
                position: [x, y, 0.],
                rotation: [0., 0., 0., 1.],
                scale_xy: 1.,
                scale_z: 1.,
                lod_dist: 120.,
                ..Default::default()
            },
            min: [x - 5., y - 5., 0.],
            max: [x + 5., y + 5., 20.],
        }
    }

    #[test]
    fn existing_lods_pair_up_and_the_rest_group() {
        let ents = [hd(1, 0., 0.), hd(2, 10., 0.), hd(2, 20., 0.), hd(3, 1000., 0.)];
        let h = build(&ents, &Options::default(), |a| (a == 1).then_some(100));
        assert_eq!(h.linked(), 4);
        let lods = &h.levels[0];
        assert_eq!(lods[0].model, Model::Existing(100));
        assert_eq!(lods[0].children, [0]);
        assert_eq!(lods[0].position, [0., 0., 0.]);
        // Two near ones under one proxy, the far one under its own.
        assert_eq!(lods.len(), 3);
        assert_eq!(lods[1].children, [1, 2]);
        assert_eq!(lods[2].children, [3]);
        assert_eq!(lods[1].child_lod_dist, 120.);
        assert!(lods[1].lod_dist >= 750.);
        // Every LOD has a SLOD1 parent, and the SLODs count them.
        let slods = &h.levels[1];
        assert!(lods.iter().all(|n| n.parent.is_some()));
        assert_eq!(slods.iter().map(|n| n.children.len()).sum::<usize>(), 3);
        assert!(slods.iter().all(|s| s.child_lod_dist >= 750. && s.lod_dist > s.child_lod_dist));
    }

    #[test]
    fn without_proxies_only_matched_entities_link() {
        let ents = [hd(1, 0., 0.), hd(2, 10., 0.)];
        let opt = Options { proxies: false, hd_lod_dist: Some(80.), ..Default::default() };
        let h = build(&ents, &opt, |a| (a == 1).then_some(100));
        assert_eq!(h.hd_parent, [Some(0), None]);
        assert_eq!(h.hd_lod_dist, [80., 80.]);
        assert_eq!(h.levels[0].len(), 1);
    }
}
