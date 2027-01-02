//! Scenario regions: the ped and vehicle scenario points, clusters and chaining paths, from the
//! regions `sp_manifest.ymt` lists, as CodeWalker loads, edits and saves them.
//!
//! A region is a resource meta document rooted at `CScenarioPointRegion`:
//!
//! ```text
//! region (376): 0x00 i32 version  0x08 points container  0x48 entity overrides
//!         0x60 chaining graph  0xB8 accel grid  0xF8 u16 cell ends  0x108 clusters
//!         0x118 look-ups: type names, ped model sets, vehicle model sets, groups, interiors,
//!         required map files
//! container (48): 0x00 load/save points (96 each)  0x10 points
//! point (64): 0x15 u8 type  0x16 model set  0x17 interior  0x18 required map  0x19 probability
//!         0x1A available in  0x1B start hour  0x1C end hour  0x1D radius  0x1E time till leaves
//!         0x20 u16 group  0x24 u32 flags  0x30 vec4 position and heading
//! chaining graph (88): 0x00 nodes  0x10 edges  0x20 chains
//! chaining node (32): 0x00 vec3  0x10 prop hash  0x14 type hash  0x18 has incoming
//!         0x19 has outgoing
//! chaining edge (8): 0x0 u16 from  0x2 u16 to  0x4 u8 action  0x5 nav mode  0x6 nav speed
//! chain (40): 0x00 u8 flags  0x08 u16 edge ids
//! cluster (80): 0x00 container  0x30 vec4 sphere  0x40 f32 next spawn delay
//!         0x44 bool all points required
//! accel grid (64): 0x0C i32 min x  0x10 max x  0x14 min y  0x18 max y  0x2C f32 cell x
//!         0x30 cell y
//! ```
//!
//! Each look-up table but the types starts with `none`; a point's indices name entries there.
//! Whether a point's model set is a vehicle one depends on its type, which `scenarios.meta`
//! says.

use athanor_crypto::hash::{joaat, joaat_lower};
use athanor_formats::meta::{FieldType, MStruct, Meta};
use athanor_formats::meta_write::{HASH, MetaWriter, Schema, write_array};
use athanor_formats::pso::Pso;
use athanor_game::{FileKind, GameFs};

pub const REGION: u32 = joaat(b"CScenarioPointRegion");
/// `none`, the first entry of every look-up table but the types.
pub const NONE_HASH: u32 = 493038497;
/// A point flag: seen from farther away; cells holding one are marked in the accel grid.
pub const EXTENDED_RANGE: u32 = 1 << 22;
const USHORT: u32 = 0x13;
const ARRAY_INFO: u32 = 0x100;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScenarioPoint {
    pub position: [f32; 3],
    /// Radians about Z.
    pub heading: f32,
    /// Names from the region's look-up tables; 0 when none.
    pub kind: u32,
    pub model_set: u32,
    pub interior: u32,
    pub required_map: u32,
    pub group: u32,
    pub probability: u8,
    pub available_in: u8,
    pub start_hour: u8,
    pub end_hour: u8,
    pub radius: u8,
    pub time_till_leaves: u8,
    pub flags: u32,
    /// The cluster it spawns with, if any.
    pub cluster: Option<u16>,
}

impl ScenarioPoint {
    /// A new point as CodeWalker adds one: all day, names `none`.
    pub fn new(position: [f32; 3]) -> Self {
        Self {
            position,
            interior: NONE_HASH,
            group: NONE_HASH,
            required_map: NONE_HASH,
            model_set: NONE_HASH,
            start_hour: 0,
            end_hour: 24,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ChainNode {
    pub position: [f32; 3],
    /// The prop it is used with (a bench, a meter), if any.
    pub prop: u32,
    pub kind: u32,
    pub incoming: bool,
    pub outgoing: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChainEdge {
    pub from: u16,
    pub to: u16,
    /// Move, move into a vehicle as passenger, follow master.
    pub action: u8,
    /// Direct, nav mesh, roads.
    pub nav_mode: u8,
    /// 5 mph up to 200 mph, then walk.
    pub nav_speed: u8,
}

pub const EDGE_ACTIONS: [&str; 3] = ["Move", "MoveIntoVehicleAsPassenger", "MoveFollowMaster"];
pub const NAV_MODES: [&str; 3] = ["Direct", "NavMesh", "Roads"];
pub const NAV_SPEEDS: [&str; 14] = [
    "5 mph", "10 mph", "15 mph", "25 mph", "35 mph", "45 mph", "55 mph", "65 mph", "80 mph",
    "100 mph", "125 mph", "150 mph", "200 mph", "Walk",
];

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Chain {
    pub flags: u8,
    pub edges: Vec<u16>,
}

/// A cluster's own fields, as the editor sets them.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ClusterFields {
    /// Centre and radius.
    pub sphere: [f32; 4],
    pub next_spawn_delay: f32,
    pub all_required: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Cluster {
    /// Centre and radius.
    pub sphere: [f32; 4],
    pub next_spawn_delay: f32,
    pub all_required: bool,
    /// Load and save points (`CExtensionDefSpawnPoint`), kept as they were read.
    pub load_save: Vec<[u8; 96]>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScenarioRegion {
    pub file: String,
    /// The archive file it was read from, for saving.
    pub source: Option<athanor_game::FileRef>,
    /// A loose file it was read from (a project's own), saved back over itself.
    pub path: Option<std::path::PathBuf>,
    pub version: i32,
    /// Every point: the region's own first, then each cluster's in cluster order.
    pub points: Vec<ScenarioPoint>,
    /// Whether each point's model set is a vehicle one, as its type says.
    pub vehicle_sets: Vec<bool>,
    pub load_save: Vec<[u8; 96]>,
    pub nodes: Vec<ChainNode>,
    pub edges: Vec<ChainEdge>,
    pub chains: Vec<Chain>,
    pub clusters: Vec<Cluster>,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

/// Scenario types and model sets from the game's `scenarios.meta`, `ambientpedmodelsets.meta`
/// and `vehiclemodelsets.meta`, as CodeWalker loads them: which types are vehicle ones, and
/// the names the editor offers.
#[derive(Debug, Clone, Default)]
pub struct ScenarioTypes {
    /// Type and type group names, each with whether it is a vehicle type.
    pub types: Vec<(String, bool)>,
    pub ped_sets: Vec<String>,
    pub vehicle_sets: Vec<String>,
    vehicle: athanor_game::HashSet<u32>,
}

impl ScenarioTypes {
    pub fn load(fs: &GameFs) -> Self {
        let read = |name: &str| {
            [
                format!("update\\update.rpf\\common\\data\\ai\\{name}"),
                format!("common.rpf\\data\\ai\\{name}"),
            ]
            .iter()
            .find_map(|p| fs.read_path(p))
        };
        let mut out = Self::default();
        if let Some(d) = read("scenarios.meta") {
            for (kind, name) in meta_items(&d, &["Scenarios", "ScenarioTypeGroups"]) {
                let vehicle =
                    matches!(kind.as_str(), "CScenarioVehicleInfo" | "CScenarioVehicleParkInfo");
                if vehicle {
                    out.vehicle.insert(joaat_lower(name.as_bytes()));
                }
                out.types.push((name, vehicle));
            }
        }
        for (file, list) in [
            ("ambientpedmodelsets.meta", &mut out.ped_sets),
            ("vehiclemodelsets.meta", &mut out.vehicle_sets),
        ] {
            if let Some(d) = read(file) {
                list.extend(meta_items(&d, &["ModelSets"]).into_iter().map(|(_, n)| n));
            }
        }
        out
    }

    pub fn is_vehicle(&self, kind: u32) -> bool {
        self.vehicle.contains(&kind)
    }

    /// Whether types are known at all (the game's files were found).
    pub fn is_loaded(&self) -> bool {
        !self.types.is_empty()
    }
}

/// Each `Item`'s `type` and `Name` under the lists named, from a `.meta` as XML or RBF.
fn meta_items(data: &[u8], lists: &[&str]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if athanor_formats::rbf::is_rbf(data) {
        let Some(root) = athanor_formats::rbf::parse(data) else { return out };
        for l in lists {
            for item in root.child(l).into_iter().flat_map(|c| c.children_named("Item")) {
                let name = item.text("Name").unwrap_or("").trim().to_string();
                let kind = item.text("type").unwrap_or("").to_string();
                if !name.is_empty() {
                    out.push((kind, name));
                }
            }
        }
        return out;
    }
    let text = String::from_utf8_lossy(data);
    let Some(root) = crate::xml::parse(text.trim_start_matches('\u{feff}')) else { return out };
    for l in lists {
        for item in root.child(l).into_iter().flat_map(|c| c.children_named("Item")) {
            let name = item.child_text("Name").unwrap_or("").to_string();
            let kind = item.attr("type").unwrap_or("").to_string();
            if !name.is_empty() {
                out.push((kind, name));
            }
        }
    }
    out
}

fn points(
    c: MStruct<'_>,
    look: &[Vec<u32>; 6],
    types: Option<&ScenarioTypes>,
    cluster: Option<u16>,
    out: &mut ScenarioRegion,
) {
    let name = |table: usize, i: usize| look[table].get(i).copied().unwrap_or(0);
    for p in c.structs(0x10, 64) {
        let v = p.vec4(0x30);
        let kind = name(0, p.u8(0x15) as usize);
        let ms = p.u8(0x16) as usize;
        // A vehicle type's model set is from the vehicle table. Without the types, the ped
        // table is taken unless only the vehicle one has the entry.
        let vehicle = match types.filter(|t| t.is_loaded()) {
            Some(t) => t.is_vehicle(kind),
            None => look[1].get(ms).is_none() && look[2].get(ms).is_some(),
        };
        out.vehicle_sets.push(vehicle);
        out.points.push(ScenarioPoint {
            position: [v[0], v[1], v[2]],
            heading: v[3],
            kind,
            model_set: name(if vehicle { 2 } else { 1 }, ms),
            interior: name(4, p.u8(0x17) as usize),
            required_map: name(5, p.u8(0x18) as usize),
            group: name(3, p.u16(0x20) as usize),
            probability: p.u8(0x19),
            available_in: p.u8(0x1A),
            start_hour: p.u8(0x1B),
            end_hour: p.u8(0x1C),
            radius: p.u8(0x1D),
            time_till_leaves: p.u8(0x1E),
            flags: p.u32(0x24),
            cluster,
        });
    }
}

fn load_save(c: &MStruct<'_>) -> Vec<[u8; 96]> {
    c.array_bytes(0, 96).as_chunks::<96>().0.to_vec()
}

/// Reads a region from its resource.
pub fn parse_region(
    res: &athanor_formats::res::Resource<'_>,
    file: String,
    types: Option<&ScenarioTypes>,
) -> Option<ScenarioRegion> {
    let meta = Meta::new(res);
    let r = meta.root()?;
    if r.name != REGION {
        return None;
    }
    let look: [Vec<u32>; 6] = std::array::from_fn(|i| r.u32s(0x118 + i * 16).collect());
    let mut out = ScenarioRegion { file, version: r.i32(0), ..Default::default() };
    let own = r.sub(0x08, 0);
    out.load_save = load_save(&own);
    points(own, &look, types, None, &mut out);
    for (ci, c) in r.structs(0x108, 80).enumerate() {
        points(c, &look, types, Some(ci as u16), &mut out);
        out.clusters.push(Cluster {
            sphere: c.vec4(0x30),
            next_spawn_delay: c.f32(0x40),
            all_required: c.u8(0x44) != 0,
            load_save: load_save(&c),
        });
    }
    out.nodes = r
        .structs(0x60, 32)
        .map(|n| ChainNode {
            position: n.vec3(0),
            prop: n.u32(0x10),
            kind: n.u32(0x14),
            incoming: n.u8(0x18) != 0,
            outgoing: n.u8(0x19) != 0,
        })
        .collect();
    out.edges = r
        .structs(0x70, 8)
        .map(|e| ChainEdge {
            from: e.u16(0),
            to: e.u16(2),
            action: e.u8(4),
            nav_mode: e.u8(5),
            nav_speed: e.u8(6),
        })
        .collect();
    out.chains = r
        .structs(0x80, 40)
        .map(|c| Chain {
            flags: c.u8(0),
            edges: c
                .array_bytes(8, 2)
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect(),
        })
        .collect();
    out.update_bounds();
    Some(out)
}

/// A field's element struct, for an array field at `offset` of `ty`.
fn array_elem(schema: &Schema, ty: u32, offset: u32) -> Option<u32> {
    let def = schema.structs.get(&ty)?;
    let f = def
        .fields
        .iter()
        .find(|f| f.offset == offset && f.name != ARRAY_INFO && f.ty == FieldType::Array)?;
    def.fields.get(f.ref_index.max(0) as usize).map(|e| e.ref_key)
}

/// The struct embedded at `offset` of `ty`.
fn embedded(schema: &Schema, ty: u32, offset: u32) -> Option<u32> {
    let def = schema.structs.get(&ty)?;
    def.fields
        .iter()
        .find(|f| f.offset == offset && f.name != ARRAY_INFO && f.ty == FieldType::Structure)
        .map(|f| f.ref_key)
}

/// The type names a region's parts take, from the structure infos.
struct Names {
    point: u32,
    spawn: u32,
    node: u32,
    edge: u32,
    chain: u32,
    cluster: u32,
    /// The root's fields rebuilt rather than copied, by name.
    rebuilt: Vec<u32>,
}

impl Names {
    fn of(schema: &Schema) -> Result<Self, String> {
        let missing = |what: &str| format!("no structure info for {what}; open the game first");
        let container = embedded(schema, REGION, 0x08).ok_or_else(|| missing("scenario points"))?;
        let graph = embedded(schema, REGION, 0x60).ok_or_else(|| missing("chaining graphs"))?;
        let names = Self {
            point: array_elem(schema, container, 0x10).ok_or_else(|| missing("points"))?,
            spawn: array_elem(schema, container, 0).ok_or_else(|| missing("spawn points"))?,
            node: array_elem(schema, graph, 0).ok_or_else(|| missing("chaining nodes"))?,
            edge: array_elem(schema, graph, 0x10).ok_or_else(|| missing("chaining edges"))?,
            chain: array_elem(schema, graph, 0x20).ok_or_else(|| missing("chains"))?,
            cluster: array_elem(schema, REGION, 0x108).ok_or_else(|| missing("clusters"))?,
            rebuilt: schema.structs[&REGION]
                .fields
                .iter()
                .filter(|f| [0x08, 0x60, 0xB8, 0xF8, 0x108, 0x118].contains(&f.offset))
                .filter(|f| f.name != ARRAY_INFO)
                .map(|f| f.name)
                .collect(),
        };
        for t in [names.point, names.spawn, names.node, names.edge, names.chain, names.cluster] {
            if !schema.has(t) {
                return Err(missing("a scenario part"));
            }
        }
        Ok(names)
    }
}

/// Whether a schema has what writing a region takes.
pub fn schema_ready(schema: &Schema) -> bool {
    schema.has(REGION) && Names::of(schema).is_ok()
}

/// Look-up tables being rebuilt: each name's index, `none` first where the game puts it.
struct Tables {
    t: [Vec<u32>; 6],
}

impl Tables {
    fn new() -> Self {
        Self { t: std::array::from_fn(|i| if i == 0 { Vec::new() } else { vec![NONE_HASH] }) }
    }

    fn index(&mut self, table: usize, h: u32) -> usize {
        let h = if table > 0 && h == 0 { NONE_HASH } else { h };
        let t = &mut self.t[table];
        match t.iter().position(|&x| x == h) {
            Some(i) => i,
            None => {
                t.push(h);
                t.len() - 1
            }
        }
    }
}

impl Cluster {
    pub fn fields(&self) -> ClusterFields {
        ClusterFields {
            sphere: self.sphere,
            next_spawn_delay: self.next_spawn_delay,
            all_required: self.all_required,
        }
    }

    pub fn set_fields(&mut self, f: ClusterFields) {
        (self.sphere, self.next_spawn_delay, self.all_required) =
            (f.sphere, f.next_spawn_delay, f.all_required);
    }
}

impl ScenarioRegion {
    /// A new, empty region file.
    pub fn new(file: &str) -> Self {
        Self { file: file.to_string(), version: 80, ..Default::default() }
    }

    /// Sets the box around the points and chain nodes.
    pub fn update_bounds(&mut self) {
        let (mut mn, mut mx) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in self.points.iter().map(|p| p.position).chain(self.nodes.iter().map(|n| n.position))
        {
            for i in 0..3 {
                mn[i] = mn[i].min(p[i]);
                mx[i] = mx[i].max(p[i]);
            }
        }
        (self.min, self.max) = (mn, mx);
    }

    /// Adds a point (into `cluster` when given) and returns its index.
    pub fn add_point(&mut self, p: ScenarioPoint, vehicle: bool) -> usize {
        // A cluster's points come after the region's own, in cluster order.
        let at = match p.cluster {
            None => {
                self.points.iter().position(|q| q.cluster.is_some()).unwrap_or(self.points.len())
            }
            Some(c) => self
                .points
                .iter()
                .position(|q| q.cluster.is_some_and(|k| k > c))
                .unwrap_or(self.points.len()),
        };
        self.points.insert(at, p);
        self.vehicle_sets.insert(at, vehicle);
        self.update_bounds();
        at
    }

    /// Removes a point, and the chain node at its place, as CodeWalker removes a scenario node
    /// with both.
    pub fn remove_point(&mut self, i: usize) -> bool {
        if i >= self.points.len() {
            return false;
        }
        let p = self.points.remove(i);
        if i < self.vehicle_sets.len() {
            self.vehicle_sets.remove(i);
        }
        if let Some(n) = self.node_at(p.position) {
            self.remove_node(n);
        }
        self.update_bounds();
        true
    }

    /// The chain node at a position (within a centimetre).
    pub fn node_at(&self, at: [f32; 3]) -> Option<usize> {
        self.nodes.iter().position(|n| (0..3).all(|k| (n.position[k] - at[k]).abs() < 0.01))
    }

    /// Moves a point, and the chain node with it.
    pub fn move_point(&mut self, i: usize, to: [f32; 3]) {
        let Some(p) = self.points.get_mut(i) else { return };
        let from = p.position;
        p.position = to;
        if let Some(n) = self.node_at(from) {
            self.nodes[n].position = to;
        }
        self.update_bounds();
    }

    /// Removes a chain node, the edges to and from it, and those edges from their chains;
    /// empty chains go too.
    pub fn remove_node(&mut self, i: usize) -> bool {
        if i >= self.nodes.len() {
            return false;
        }
        self.nodes.remove(i);
        let i = i as u16;
        let mut edge_map: Vec<Option<u16>> = Vec::with_capacity(self.edges.len());
        let mut kept = Vec::with_capacity(self.edges.len());
        for e in &self.edges {
            if e.from == i || e.to == i {
                edge_map.push(None);
                continue;
            }
            let fix = |n: u16| if n > i { n - 1 } else { n };
            edge_map.push(Some(kept.len() as u16));
            kept.push(ChainEdge { from: fix(e.from), to: fix(e.to), ..*e });
        }
        self.edges = kept;
        for c in &mut self.chains {
            c.edges = c
                .edges
                .iter()
                .filter_map(|&e| edge_map.get(e as usize).copied().flatten())
                .collect();
        }
        self.chains.retain(|c| !c.edges.is_empty());
        self.update_chain_flags();
        self.update_bounds();
        true
    }

    /// Sets each node's incoming and outgoing flags from the edges.
    pub fn update_chain_flags(&mut self) {
        for n in &mut self.nodes {
            n.incoming = false;
            n.outgoing = false;
        }
        for e in &self.edges {
            if let Some(n) = self.nodes.get_mut(e.from as usize) {
                n.outgoing = true;
            }
            if let Some(n) = self.nodes.get_mut(e.to as usize) {
                n.incoming = true;
            }
        }
    }

    /// Adds a node (with a point at the same place, as CodeWalker's scenario nodes have one)
    /// and an edge to it from `from`, in `from`'s chain; with no `from`, a new chain of two
    /// nodes a metre apart, as CodeWalker's "Add Chain" makes one. Returns the new node (the
    /// first of a new chain).
    pub fn add_chain_node(
        &mut self,
        at: [f32; 3],
        from: Option<usize>,
        like: ScenarioPoint,
        vehicle: bool,
    ) -> usize {
        let node_like = from.and_then(|f| self.nodes.get(f).copied()).unwrap_or_default();
        let edge_like = from
            .and_then(|f| {
                self.edges.iter().find(|e| e.to as usize == f || e.from as usize == f).copied()
            })
            .unwrap_or_default();
        let push_node = |s: &mut Self, p: [f32; 3]| {
            s.nodes.push(ChainNode { position: p, kind: like.kind, ..node_like });
            s.add_point(ScenarioPoint { position: p, cluster: None, ..like }, vehicle);
            (s.nodes.len() - 1) as u16
        };
        let (a, b, chain) = match from.filter(|&f| f < self.nodes.len()) {
            Some(f) => {
                let b = push_node(self, at);
                let chain = self.chains.iter().position(|c| {
                    c.edges.iter().any(|&e| {
                        self.edges
                            .get(e as usize)
                            .is_some_and(|e| e.from as usize == f || e.to as usize == f)
                    })
                });
                (f as u16, b, chain)
            }
            None => {
                let a = push_node(self, at);
                let b = push_node(self, [at[0] + 1., at[1], at[2]]);
                (a, b, None)
            }
        };
        self.edges.push(ChainEdge { from: a, to: b, ..edge_like });
        let e = (self.edges.len() - 1) as u16;
        match chain {
            Some(c) => self.chains[c].edges.push(e),
            None => self.chains.push(Chain { flags: 1, edges: vec![e] }),
        }
        self.update_chain_flags();
        self.update_bounds();
        if from.is_some() { b as usize } else { a as usize }
    }

    /// Adds a cluster around a position with one point at its middle; returns the point.
    pub fn add_cluster(&mut self, at: [f32; 3], like: ScenarioPoint, vehicle: bool) -> usize {
        self.clusters.push(Cluster {
            sphere: [at[0], at[1], at[2], 5.],
            next_spawn_delay: 30.,
            all_required: false,
            load_save: Vec::new(),
        });
        let c = (self.clusters.len() - 1) as u16;
        self.add_point(ScenarioPoint { position: at, cluster: Some(c), ..like }, vehicle)
    }

    /// Removes a cluster and its points; later clusters move down one.
    pub fn remove_cluster(&mut self, c: u16) -> bool {
        if c as usize >= self.clusters.len() {
            return false;
        }
        self.clusters.remove(c as usize);
        self.vehicle_sets.resize(self.points.len(), false);
        let keep: Vec<bool> = self.points.iter().map(|p| p.cluster != Some(c)).collect();
        let mut k = keep.iter();
        self.vehicle_sets.retain(|_| *k.next().unwrap_or(&true));
        self.points.retain(|p| p.cluster != Some(c));
        for p in &mut self.points {
            if let Some(pc) = p.cluster.as_mut()
                && *pc > c
            {
                *pc -= 1;
            }
        }
        self.update_bounds();
        true
    }

    /// The region file written whole, as CodeWalker saves one: look-ups rebuilt from the
    /// points, the region's own points sorted into the accel grid's cells, chains and clusters
    /// as edited. Entity overrides and anything else are copied from `src` when given.
    /// `schema` must know the region's structures; `types` says which types are vehicle ones.
    pub fn write(
        &self,
        src: Option<&athanor_formats::res::Resource<'_>>,
        schema: &Schema,
        types: Option<&ScenarioTypes>,
    ) -> Result<Vec<u8>, String> {
        let names = Names::of(schema)?;
        let size = schema.size_of(REGION).ok_or("no structure info for scenario regions")?;
        let src_meta = src.map(Meta::new);
        let mut w = MetaWriter::new(REGION, size);
        let mut root = vec![0u8; size];
        if let Some(m) = &src_meta
            && let Some(r) = m.root().filter(|r| r.name == REGION)
        {
            let skip = |n: u32| names.rebuilt.contains(&n);
            root = w.copy_struct(schema, m, REGION, r.data, &skip);
            root.resize(size, 0);
        }
        root[0..4].copy_from_slice(&self.version.to_le_bytes());

        let vehicle = |i: usize, p: &ScenarioPoint| match types.filter(|t| t.is_loaded()) {
            Some(t) => t.is_vehicle(p.kind),
            None => self.vehicle_sets.get(i).copied().unwrap_or(false),
        };
        let mut tables = Tables::new();
        let point_bytes = |tables: &mut Tables, i: usize, p: &ScenarioPoint| -> [u8; 64] {
            let mut b = [0u8; 64];
            b[0x15] = tables.index(0, p.kind) as u8;
            b[0x16] = tables.index(if vehicle(i, p) { 2 } else { 1 }, p.model_set) as u8;
            b[0x17] = tables.index(4, p.interior) as u8;
            b[0x18] = tables.index(5, p.required_map) as u8;
            b[0x19] = p.probability;
            b[0x1A] = p.available_in;
            b[0x1B] = p.start_hour;
            b[0x1C] = p.end_hour;
            b[0x1D] = p.radius;
            b[0x1E] = p.time_till_leaves;
            let g = tables.index(3, p.group) as u16;
            b[0x20..0x22].copy_from_slice(&g.to_le_bytes());
            b[0x24..0x28].copy_from_slice(&p.flags.to_le_bytes());
            let v = [p.position[0], p.position[1], p.position[2], p.heading];
            for (k, x) in v.iter().enumerate() {
                b[0x30 + k * 4..0x34 + k * 4].copy_from_slice(&x.to_le_bytes());
            }
            b
        };

        // The region's own points, sorted into the accel grid's cells as CodeWalker does:
        // 32 m cells, doubled until there are at most 999.
        let own: Vec<usize> =
            (0..self.points.len()).filter(|&i| self.points[i].cluster.is_none()).collect();
        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        for &i in &own {
            let p = self.points[i].position;
            for k in 0..2 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        if own.is_empty() {
            (lo, hi) = ([0.; 2], [0.; 2]);
        }
        let mut cell = 32f32;
        let grid = |cell: f32| {
            let imin = [(lo[0] / cell) as i32, (lo[1] / cell) as i32];
            let imax = [(hi[0] / cell) as i32, (hi[1] / cell) as i32];
            let rng = [imax[0] - imin[0] + 1, imax[1] - imin[1] + 1];
            (imin, imax, rng)
        };
        let (mut imin, mut imax, mut rng) = grid(cell);
        while rng[0] * rng[1] > 999 {
            cell *= 2.;
            (imin, imax, rng) = grid(cell);
        }
        let count = (rng[0] * rng[1]) as usize;
        let mut cells: Vec<Vec<usize>> = vec![Vec::new(); count];
        for &i in &own {
            let p = self.points[i].position;
            let x = ((p[0] / cell) as i32 - imin[0]).clamp(0, rng[0] - 1);
            let y = ((p[1] / cell) as i32 - imin[1]).clamp(0, rng[1] - 1);
            cells[(x + y * rng[0]) as usize].push(i);
        }
        let mut ends: Vec<u16> = Vec::with_capacity(count);
        let mut mine = Vec::with_capacity(own.len() * 64);
        let mut n = 0u16;
        for c in &cells {
            let mut far = false;
            for &i in c {
                mine.extend_from_slice(&point_bytes(&mut tables, i, &self.points[i]));
                far |= self.points[i].flags & EXTENDED_RANGE != 0;
                n += 1;
            }
            ends.push(n | if far { 0x8000 } else { 0 });
        }
        let ls: Vec<u8> = self.load_save.iter().flatten().copied().collect();
        let p = if ls.is_empty() { 0 } else { w.add(names.spawn, &ls) };
        write_array(&mut root, 0x08, p, self.load_save.len());
        let p = if own.is_empty() { 0 } else { w.add(names.point, &mine) };
        write_array(&mut root, 0x18, p, own.len());
        root[0xB8..0xF8].fill(0);
        for (k, v) in [imin[0], imax[0], imin[1], imax[1]].iter().enumerate() {
            root[0xB8 + 0x0C + k * 4..0xB8 + 0x10 + k * 4].copy_from_slice(&v.to_le_bytes());
        }
        root[0xB8 + 0x2C..0xB8 + 0x30].copy_from_slice(&cell.to_le_bytes());
        root[0xB8 + 0x30..0xB8 + 0x34].copy_from_slice(&cell.to_le_bytes());
        let eb: Vec<u8> = ends.iter().flat_map(|e| e.to_le_bytes()).collect();
        let p = if ends.is_empty() { 0 } else { w.add(USHORT, &eb) };
        write_array(&mut root, 0xF8, p, ends.len());

        // Clusters, each with its own points.
        let mut cl = Vec::with_capacity(self.clusters.len() * 80);
        for (ci, c) in self.clusters.iter().enumerate() {
            let mut b = [0u8; 80];
            let ls: Vec<u8> = c.load_save.iter().flatten().copied().collect();
            let p = if ls.is_empty() { 0 } else { w.add(names.spawn, &ls) };
            write_array(&mut b, 0, p, c.load_save.len());
            let mut pts = Vec::new();
            let mut np = 0;
            for (i, q) in
                self.points.iter().enumerate().filter(|(_, q)| q.cluster == Some(ci as u16))
            {
                pts.extend_from_slice(&point_bytes(&mut tables, i, q));
                np += 1;
            }
            let p = if np == 0 { 0 } else { w.add(names.point, &pts) };
            write_array(&mut b, 0x10, p, np);
            for (k, v) in c.sphere.iter().enumerate() {
                b[0x30 + k * 4..0x34 + k * 4].copy_from_slice(&v.to_le_bytes());
            }
            b[0x40..0x44].copy_from_slice(&c.next_spawn_delay.to_le_bytes());
            b[0x44] = c.all_required as u8;
            cl.extend_from_slice(&b);
        }
        let p = if cl.is_empty() { 0 } else { w.add(names.cluster, &cl) };
        write_array(&mut root, 0x108, p, self.clusters.len());

        // The chaining graph.
        let graph = 0x60;
        root[graph..graph + 88].fill(0);
        let nb: Vec<u8> = self
            .nodes
            .iter()
            .flat_map(|n| {
                let mut b = [0u8; 32];
                for k in 0..3 {
                    b[k * 4..k * 4 + 4].copy_from_slice(&n.position[k].to_le_bytes());
                }
                b[0x10..0x14].copy_from_slice(&n.prop.to_le_bytes());
                b[0x14..0x18].copy_from_slice(&n.kind.to_le_bytes());
                b[0x18] = n.incoming as u8;
                b[0x19] = n.outgoing as u8;
                b
            })
            .collect();
        let p = if nb.is_empty() { 0 } else { w.add(names.node, &nb) };
        write_array(&mut root, graph, p, self.nodes.len());
        let eb: Vec<u8> = self
            .edges
            .iter()
            .flat_map(|e| {
                let mut b = [0u8; 8];
                b[0..2].copy_from_slice(&e.from.to_le_bytes());
                b[2..4].copy_from_slice(&e.to.to_le_bytes());
                b[4] = e.action;
                b[5] = e.nav_mode;
                b[6] = e.nav_speed;
                b
            })
            .collect();
        let p = if eb.is_empty() { 0 } else { w.add(names.edge, &eb) };
        write_array(&mut root, graph + 0x10, p, self.edges.len());
        let mut chains = Vec::with_capacity(self.chains.len() * 40);
        for c in &self.chains {
            let mut b = [0u8; 40];
            b[0] = c.flags;
            let ids: Vec<u8> = c.edges.iter().flat_map(|e| e.to_le_bytes()).collect();
            let p = if ids.is_empty() { 0 } else { w.add(USHORT, &ids) };
            write_array(&mut b, 8, p, c.edges.len());
            chains.extend_from_slice(&b);
        }
        let p = if chains.is_empty() { 0 } else { w.add(names.chain, &chains) };
        write_array(&mut root, graph + 0x20, p, self.chains.len());

        // Look-ups.
        for (k, t) in tables.t.iter().enumerate() {
            let b: Vec<u8> = t.iter().flat_map(|h| h.to_le_bytes()).collect();
            let p = if b.is_empty() { 0 } else { w.add(HASH, &b) };
            write_array(&mut root, 0x118 + k * 16, p, t.len());
        }
        if tables.t.iter().any(|t| t.len() > 255) {
            return Err("more than 255 names in a look-up table".into());
        }
        w.set_root(&root);
        Ok(w.finish(schema, src_meta.as_ref().map_or("", |m| m.name())))
    }
}

/// `platform:/levels/...` without the extension, from an archive path, hashed as the manifest
/// names its regions.
fn platform_hash(path: &str) -> Option<u32> {
    let lower = path.to_ascii_lowercase().replace('\\', "/");
    let at = lower.find("/levels/")?;
    let rest = lower[at + 1..].strip_suffix(".ymt")?;
    Some(joaat_lower(format!("platform:/{rest}").as_bytes()))
}

/// Every region `sp_manifest.ymt` lists, preferring the update's copies; when there is no
/// manifest, every scenario region in the archives. Then a project's own region files.
pub fn load(fs: &GameFs) -> (Vec<ScenarioRegion>, ScenarioTypes) {
    let types = ScenarioTypes::load(fs);
    let manifest = joaat_lower(b"sp_manifest");
    let copies = fs.copies(manifest, FileKind::Ymt);
    let pick = copies
        .iter()
        .rev()
        .find(|&&f| fs.path(f).to_ascii_lowercase().contains("update.rpf"))
        .or(copies.last())
        .copied()
        .or_else(|| fs.find(manifest, FileKind::Ymt));
    let mut wanted: Vec<u32> = Vec::new();
    if let Some(data) = pick.and_then(|f| fs.read(f))
        && let Some(pso) = Pso::parse(&data)
        && let Some(root) = pso.root()
    {
        wanted = root.struct_ptrs("RegionDefs").iter().filter_map(|d| d.hash("Name")).collect();
    }
    // The newest copy of each scenario file, by the name the manifest would use.
    let mut found: athanor_game::HashMap<u32, athanor_game::FileRef> = Default::default();
    let mut loose: Vec<athanor_game::FileRef> = Vec::new();
    for (stem, _) in fs.files_of(FileKind::Ymt) {
        for &f in fs.copies(stem, FileKind::Ymt) {
            if f.is_loose() {
                loose.push(f);
                continue;
            }
            let path = fs.path(f);
            if !path.to_ascii_lowercase().contains("\\scenario\\") {
                continue;
            }
            if let Some(h) = platform_hash(&path) {
                found.insert(h, f);
            }
        }
    }
    let mut files: Vec<athanor_game::FileRef> = if wanted.is_empty() {
        found.values().copied().collect()
    } else {
        wanted.iter().filter_map(|h| found.get(h).copied()).collect()
    };
    files.sort_unstable_by_key(|f| (f.archive, f.entry));
    files.dedup();
    let n_game = files.len();
    files.extend(loose);
    use rayon::prelude::*;
    let regions = files
        .par_iter()
        .enumerate()
        .filter_map(|(k, &f)| {
            let res = fs.resource(f)?;
            let mut r = parse_region(&res, fs.name(f).into_owned(), Some(&types))?;
            r.source = Some(f);
            if k >= n_game {
                r.path = Some(std::path::PathBuf::from(fs.path(f)));
            }
            Some(r)
        })
        .collect();
    (regions, types)
}

/// Structure infos for writing regions: from `res` and, while some are missing, the game's
/// region files.
pub fn gather_schema(
    fs: &GameFs,
    schema: &mut Schema,
    res: Option<&athanor_formats::res::Resource<'_>>,
) {
    if let Some(r) = res {
        schema.absorb(&Meta::new(r));
    }
    if schema_ready(schema) {
        return;
    }
    for (stem, f) in fs.files_of(FileKind::Ymt) {
        let _ = stem;
        if !fs.path(f).to_ascii_lowercase().contains("\\scenario\\") {
            continue;
        }
        if let Some(r) = fs.resource(f) {
            schema.absorb(&Meta::new(&r));
            if schema_ready(schema) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use athanor_formats::meta::Field;
    use athanor_formats::meta_write::StructDef;

    #[test]
    fn manifest_names() {
        assert_eq!(
            super::platform_hash(
                "update\\update.rpf\\x64\\levels\\gta5\\scenario\\Sc_Region_01.ymt"
            ),
            Some(athanor_crypto::hash::joaat_lower(b"platform:/levels/gta5/scenario/sc_region_01"))
        );
        assert_eq!(super::platform_hash("x64a.rpf\\data\\a.ymt"), None);
    }

    /// Structure infos shaped as the game's, for a region and its parts.
    fn schema() -> Schema {
        let f = |name: u32, offset: u32, ty: FieldType, ref_index: i16, ref_key: u32| Field {
            name,
            offset,
            ty,
            sub: 0,
            ref_index,
            ref_key,
        };
        let mut s = Schema::default();
        let mut def = |name: &[u8], size: u32, fields: Vec<Field>| {
            let n = joaat(name);
            s.structs.insert(n, StructDef { name: n, key: n, unknown: 0, size, fields });
        };
        let (pt, sp, ct) = (
            joaat(b"CScenarioPoint"),
            joaat(b"CExtensionDefSpawnPoint"),
            joaat(b"CScenarioPointContainer"),
        );
        let (nd, ed, ch) = (
            joaat(b"CScenarioChainingNode"),
            joaat(b"CScenarioChainingEdge"),
            joaat(b"CScenarioChain"),
        );
        let (gr, cl, lu) = (
            joaat(b"CScenarioChainingGraph"),
            joaat(b"CScenarioPointCluster"),
            joaat(b"CScenarioPointLookUps"),
        );
        let ai = |k: u32| f(ARRAY_INFO, 0, FieldType::Structure, 0, k);
        def(b"CScenarioPoint", 64, vec![f(1, 0x30, FieldType::FloatXyzw, 0, 0)]);
        def(b"CExtensionDefSpawnPoint", 96, vec![f(2, 8, FieldType::Hash, 0, 0)]);
        def(
            b"CScenarioPointContainer",
            48,
            vec![
                ai(sp),
                f(3, 0, FieldType::Array, 0, 0),
                ai(pt),
                f(4, 0x10, FieldType::Array, 2, 0),
            ],
        );
        def(b"CScenarioChainingNode", 32, vec![f(5, 0, FieldType::FloatXyz, 0, 0)]);
        def(b"CScenarioChainingEdge", 8, vec![f(6, 0, FieldType::UnsignedShort, 0, 0)]);
        def(b"CScenarioChain", 40, vec![f(7, 0, FieldType::UnsignedByte, 0, 0)]);
        def(
            b"CScenarioChainingGraph",
            88,
            vec![
                ai(nd),
                f(8, 0, FieldType::Array, 0, 0),
                ai(ed),
                f(9, 0x10, FieldType::Array, 2, 0),
                ai(ch),
                f(10, 0x20, FieldType::Array, 4, 0),
            ],
        );
        def(b"CScenarioPointCluster", 80, vec![f(11, 0, FieldType::Structure, 0, ct)]);
        def(b"CScenarioPointLookUps", 96, vec![]);
        def(
            b"CScenarioPointRegion",
            376,
            vec![
                f(12, 0, FieldType::SignedInt, 0, 0),
                f(13, 0x08, FieldType::Structure, 0, ct),
                f(14, 0x60, FieldType::Structure, 0, gr),
                ai(cl),
                f(15, 0x108, FieldType::Array, 3, 0),
                f(16, 0x118, FieldType::Structure, 0, lu),
            ],
        );
        s
    }

    #[test]
    fn write_read_edit() {
        let s = schema();
        assert!(schema_ready(&s));
        let mut r = ScenarioRegion::new("test.ymt");
        let walk = joaat_lower(b"world_human_stand_impatient");
        let mut like = ScenarioPoint::new([0.; 3]);
        like.kind = walk;
        like.group = joaat_lower(b"some_group");
        like.flags = EXTENDED_RANGE;
        r.add_point(ScenarioPoint { position: [100., 200., 30.], heading: 1.5, ..like }, false);
        r.add_point(ScenarioPoint { position: [-500., 200., 30.], ..like }, false);
        let c = r.add_cluster([10., 10., 10.], like, false);
        assert_eq!(r.points[c].cluster, Some(0));
        let n0 = r.add_chain_node([50., 50., 5.], None, like, false);
        let n2 = r.add_chain_node([53., 50., 5.], Some(n0 + 1), like, false);
        assert_eq!(r.nodes.len(), 3);
        assert_eq!(r.edges.len(), 2);
        assert_eq!(r.chains, vec![Chain { flags: 1, edges: vec![0, 1] }]);
        assert!(r.nodes[n0].outgoing && !r.nodes[n0].incoming);
        assert!(r.nodes[n2].incoming && !r.nodes[n2].outgoing);
        r.edges[1].nav_speed = 13;

        let file = r.write(None, &s, None).unwrap();
        let res = athanor_formats::res::Resource::from_file(&file).unwrap();
        let back = parse_region(&res, "test.ymt".into(), None).unwrap();
        assert_eq!(back.points.len(), r.points.len());
        // Own points are sorted by grid cell, rows by y: the chain's (y = 50) first, then the
        // one at x = -500 before the one at x = 100.
        let own: Vec<[f32; 3]> =
            back.points.iter().filter(|p| p.cluster.is_none()).map(|p| p.position).collect();
        assert_eq!(own[3..], [[-500., 200., 30.], [100., 200., 30.]]);
        assert!(own[..3].iter().all(|p| p[1] == 50.));
        assert_eq!(back.points[4].heading, 1.5);
        for p in &back.points {
            assert_eq!((p.kind, p.group, p.flags), (walk, like.group, EXTENDED_RANGE));
            assert_eq!((p.interior, p.model_set, p.end_hour), (NONE_HASH, NONE_HASH, 24));
        }
        assert_eq!(back.points.iter().filter(|p| p.cluster == Some(0)).count(), 1);
        assert_eq!(back.clusters[0].sphere, [10., 10., 10., 5.]);
        assert_eq!(back.nodes, r.nodes);
        assert_eq!(back.edges, r.edges);
        assert_eq!(back.chains, r.chains);

        // Written again from the file itself, its own infos taken.
        let mut s2 = Schema::default();
        s2.absorb(&Meta::new(&res));
        let again = back.write(Some(&res), &s2, None).unwrap();
        let back2 = parse_region(
            &athanor_formats::res::Resource::from_file(&again).unwrap(),
            String::new(),
            None,
        )
        .unwrap();
        assert_eq!(back2, ScenarioRegion { file: String::new(), ..back.clone() });

        // A node removed: its edge goes, the chain keeps the other.
        let mut r2 = back;
        let first = r2.node_at([50., 50., 5.]).unwrap();
        let pi = r2.points.iter().position(|p| p.position == [50., 50., 5.]).unwrap();
        assert!(r2.remove_point(pi));
        assert_eq!(r2.nodes.len(), 2);
        assert_eq!(first, 0);
        assert_eq!(
            r2.edges,
            vec![ChainEdge { from: 0, to: 1, nav_speed: 13, ..Default::default() }]
        );
        assert_eq!(r2.chains[0].edges, vec![0]);
        assert!(r2.remove_cluster(0));
        assert!(r2.clusters.is_empty() && r2.points.iter().all(|p| p.cluster.is_none()));
    }
}
