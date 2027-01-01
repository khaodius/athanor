//! Map editing: entity edits kept per map file, applied to the loaded world at once and written
//! out as patched `.ymap` files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use athanor_formats::map::{EntityFields, LodLevel, MapData, YmapChanges, rebuild_ymap};

use athanor_formats::map_write::{GrassBatchFields, LodLightFields};

use crate::assets::{Assets, EntityInst, YmapData};
use crate::math::{Mat4, Vec3};
use crate::stream::{EntityRef, Streamer};

mod mlo;
mod nav_scenario;
pub use mlo::{InteriorView, MloOp, MloOutcome};
mod collision_edit;
pub use collision_edit::{CollisionDone, CollisionOp};

/// The unsaved and saved edits of a session.
#[derive(Debug, Default, Clone)]
pub struct Project {
    edits: BTreeMap<u32, BTreeMap<u32, EntityFields>>,
    /// Interiors edited: their entities (in the interior's own space), rooms, portals and
    /// entity sets. Saved into the interior's `.ytyp`, so every instance shows them.
    interiors: mlo::Interiors,
    /// Map files changed since the last save.
    dirty: std::collections::BTreeSet<u32>,
    /// Entities deleted, by map file and index.
    deleted: std::collections::BTreeSet<(u32, u32)>,
    /// The editor's own map file that new entities go into.
    new_ymap: Option<u32>,
    added: usize,
    /// Edits and removals of the map items the editor saves (car generators, time cycle
    /// modifiers, box occluders), by map file, kind and index among that kind.
    items: BTreeMap<(u32, u8, u32), crate::items::ItemData>,
    items_deleted: std::collections::BTreeSet<(u32, u8, u32)>,
    /// Structure infos gathered from the game's map files, for writing files whole.
    schema: athanor_formats::meta_write::Schema,
    /// The file name the editor's own map file saves as.
    new_map_name: Option<String>,
    /// LOD lights of distant light files being edited, by file; `None` marks a removed one,
    /// kept so indices stay stable.
    lights: BTreeMap<u32, Vec<Option<LodLightFields>>>,
    /// Grass batches of map files being edited, by file; `None` marks a removed one.
    grass: BTreeMap<u32, Vec<Option<GrassBatchFields>>>,
    grass_version: u32,
    /// Map files whose grass changed.
    grass_changed: std::collections::BTreeSet<u32>,
    /// Occlusion meshes of map files being edited, by file.
    occluders: BTreeMap<u32, OccludeEdit>,
    /// Path areas as edited: every loaded area once any is edited, since links cross them.
    paths: crate::paths::Areas,
    /// Path areas changed since loading, and since the last save.
    paths_changed: std::collections::BTreeSet<u16>,
    paths_unsaved: bool,
    /// Nav mesh cells as edited, by area; each is written whole.
    navmeshes: BTreeMap<u32, athanor_formats::navmesh::NavMesh>,
    navmeshes_unsaved: bool,
    /// Scenario regions edited, by index among the loaded ones; each is written whole.
    scenarios: std::collections::BTreeSet<u32>,
    scenarios_unsaved: bool,
    /// The game's scenario types, for telling vehicle model sets from ped ones.
    scenario_types: Option<std::sync::Arc<crate::scenarios::ScenarioTypes>>,
    /// Train tracks changed, by index.
    trains: std::collections::BTreeSet<u32>,
    trains_unsaved: bool,
    /// A project's map files as they were before the first save over them, by map file. A
    /// project's own file (a FiveM resource's) is saved back over itself, and the edits, kept
    /// against the file as it was loaded, are applied to these bytes each time rather than to
    /// their own output: removals would otherwise take out the entities after the removed ones.
    bases: BTreeMap<u32, std::sync::Arc<[u8]>>,
    /// What the last save did beyond writing the edits, for the editor to show.
    save_notes: Vec<String>,
    /// Collision files moved, by name: how far from where the game or the project holds them.
    collision: BTreeMap<u32, Vec3>,
    /// Collision files moved since the last save.
    collision_unsaved: std::collections::BTreeSet<u32>,
    /// Collision files as they were before the first save over them, by name: moves are
    /// written over these bytes, so saving twice does not move a file twice.
    collision_bases: BTreeMap<u32, std::sync::Arc<[u8]>>,
    /// Whether the main map's and the island's water changed since the last save.
    water_changed: [bool; 2],
    /// Collision files' states recorded by changes to their makeup, for undo.
    collision_history: Vec<std::sync::Arc<athanor_formats::ybn::Ybn>>,
}

/// A map file the save has made, before the steps a server needs run over it.
struct MapOut {
    /// The map file's id (index into the world's map files, or a project file's).
    id: u32,
    path: PathBuf,
    bytes: Vec<u8>,
    /// Each old entity's new index, when entities were removed.
    remap: Option<Vec<Option<u32>>>,
}

/// A map file's occlusion meshes as the editor keeps them: each mesh's flags, and every
/// triangle in item order with its mesh; `None` marks a removed one, kept so indices stay.
#[derive(Debug, Clone, Default)]
struct OccludeEdit {
    flags: Vec<u32>,
    tris: Vec<Option<(u16, [[f32; 3]; 3])>>,
    changed: bool,
}

type Corners = [[f32; 3]; 3];

/// How many game map files are read at most to find a structure info.
const SCHEMA_SCAN: usize = 4000;

fn item_key(r: crate::items::ItemRef) -> (u32, u8, u32) {
    (r.ymap, r.kind as u8, r.index)
}

/// What [`Project::delete_items`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ItemsDeleted {
    /// The collision files' changes, for undo.
    pub collision: Vec<CollisionDone>,
    /// How many went that no undo step brings back: all but collision parts.
    pub lasting: usize,
    /// How many stayed: of a kind no file edit removes, or a collision file's only bound.
    pub kept: usize,
}

impl Project {
    /// Sets an entity's fields and updates the loaded world.
    pub fn set(&mut self, streamer: &mut Streamer, r: EntityRef, f: EntityFields) {
        let world = streamer.assets.world.clone();
        if let Some((_, k)) = r.interior_parts() {
            // An interior's entity: moved in the world, recorded in the interior's own space.
            let Some(inst) = streamer.entity(r.instance()).copied() else { return };
            if let Some(e) = streamer.entity_mut(r) {
                let lod = e.lod_dist;
                e.apply(f, &world);
                e.lod_dist = lod;
            }
            let local = crate::assets::child_local_fields(&inst, f);
            streamer.set_interior_entity(r, local);
            streamer.pin(r.ymap);
            self.set_interior_child(&streamer.assets.clone(), inst.archetype, k, local);
            return;
        }
        if let Some(e) = streamer.entity_mut(r) {
            e.apply(f, &world);
            if e.is_mlo {
                streamer.replace_interior(r);
            }
        }
        streamer.pin(r.ymap);
        self.edits.entry(r.ymap).or_default().insert(r.index, f);
        self.dirty.insert(r.ymap);
    }

    /// Sets a car generator's fields and updates the loaded world.
    pub fn set_car_gen(
        &mut self,
        streamer: &mut Streamer,
        r: crate::items::ItemRef,
        f: crate::items::CarGenInfo,
    ) {
        self.set_item(streamer, r, crate::items::ItemData::CarGenerator(f));
    }

    /// Sets a map item's data (car generator, time cycle modifier or box occluder) and updates
    /// the loaded world.
    pub fn set_item(
        &mut self,
        streamer: &mut Streamer,
        r: crate::items::ItemRef,
        data: crate::items::ItemData,
    ) {
        if matches!(
            data,
            crate::items::ItemData::NavPoly { .. }
                | crate::items::ItemData::NavPoint { .. }
                | crate::items::ItemData::NavPortal { .. }
        ) {
            self.set_nav_item(streamer, r, data);
            return;
        }
        if let crate::items::ItemData::PathNode(n) = data {
            self.set_path_node(streamer, r, n);
            return;
        }
        if let crate::items::ItemData::Grass { min, .. } = data {
            return self.move_grass_batch(streamer, r, Vec3::from_array(min));
        }
        if let crate::items::ItemData::Water(kind, q) = data {
            return self.set_water_quad(streamer, kind, r.index, q);
        }
        if let crate::items::ItemData::Collision(b) = data {
            return self.move_collision(streamer, r, b);
        }
        if matches!(
            data,
            crate::items::ItemData::CollisionBound { .. }
                | crate::items::ItemData::CollisionPoly { .. }
                | crate::items::ItemData::CollisionVertex { .. }
        ) {
            return self.set_collision_part(streamer, data);
        }
        if let crate::items::ItemData::TrainNode { kind, position, .. } = data {
            self.train_edit(streamer, r.ymap, |t| {
                if let Some(n) = t.nodes.get_mut(r.index as usize) {
                    *n = (position, kind);
                }
            });
            return;
        }
        if let crate::items::ItemData::Scenario { point, cluster, .. } = data {
            self.set_scenario_point(streamer, r, point, cluster);
            return;
        }
        if let crate::items::ItemData::ScenarioNode { node, edge, .. } = data {
            self.set_scenario_node(streamer, r, node, edge);
            return;
        }
        if let crate::items::ItemData::OccludeTriangle { corners, .. } = data {
            return self.set_occlude_triangle(streamer, r, corners);
        }
        if let crate::items::ItemData::LodLight { colour, position } = data {
            let assets = streamer.assets.clone();
            if let Some(mut f) = self.lod_light(&assets, r) {
                (f.rgbi, f.position) = (colour, position);
                self.set_lod_light(streamer, r, f);
            }
            return;
        }
        let Some(new) = crate::items::editable_item(data).filter(|n| n.kind() == r.kind) else {
            return;
        };
        if let Some(it) = streamer.map_item_mut(r) {
            *it = new;
            streamer.pin(r.ymap);
            self.items.insert(item_key(r), data);
            self.dirty.insert(r.ymap);
        }
    }

    /// Removes a car generator from the saved file; see [`Project::delete_item`].
    pub fn delete_car_gen(&mut self, streamer: &mut Streamer, r: crate::items::ItemRef) {
        self.delete_item(streamer, r);
    }

    /// Removes a saved kind of map item from its file. It stays in the loaded list, so indices
    /// stay stable, but turns into a zero-sized box.
    pub fn delete_item(&mut self, streamer: &mut Streamer, r: crate::items::ItemRef) {
        use crate::items::ItemKind as K;
        if r.kind == K::LodLight {
            return self.delete_lod_light(streamer, r);
        }
        if r.kind == K::Grass {
            return self.delete_grass_batch(streamer, r);
        }
        if matches!(r.kind, K::WaterQuad | K::WaterCalming | K::WaterWave) {
            // Kept with no area, so the others keep their indices; saving leaves it out.
            let gone = crate::water::WaterQuad::default();
            return self.set_water_quad(streamer, r.kind, r.index, gone);
        }
        if r.kind == K::OccludeTriangle {
            return self.delete_occlude_triangle(streamer, r);
        }
        if r.kind == K::Path {
            self.delete_path_node(streamer, r);
            return;
        }
        if matches!(r.kind, K::NavMesh | K::NavPoint | K::NavPortal) {
            return self.delete_nav_item(streamer, r);
        }
        if matches!(r.kind, K::Scenario | K::ScenarioNode) {
            return self.delete_scenario_item(streamer, r);
        }
        if r.kind == K::TrainTrack {
            self.train_edit(streamer, r.ymap, |t| {
                if (r.index as usize) < t.nodes.len() {
                    t.nodes.remove(r.index as usize);
                }
            });
            return;
        }
        if !matches!(r.kind, K::CarGenerator | K::TimeCycleModifier | K::Occlusion) {
            return;
        }
        if let Some(it) = streamer.map_item_mut(r) {
            it.min = Vec3::ZERO;
            it.max = Vec3::ZERO;
            streamer.pin(r.ymap);
            self.items_deleted.insert(item_key(r));
            self.dirty.insert(r.ymap);
        }
    }

    /// Removes several map items, all named by their numbers before any went: where removing
    /// one renumbers the rest, they go last first or together.
    pub fn delete_items(
        &mut self,
        streamer: &mut Streamer,
        refs: &[crate::items::ItemRef],
    ) -> ItemsDeleted {
        use crate::items::ItemKind as K;
        // A nav polygon takes its portals with it, so portals go before polygons.
        let rank = |k: K| match k {
            K::NavPortal => 0,
            K::NavPoint => 1,
            K::NavMesh => 2,
            k if k.is_collision_part() => 3,
            K::Scenario | K::ScenarioNode => 4,
            K::Path => 5,
            k => 6 + k as u32,
        };
        let mut refs = refs.to_vec();
        refs.sort_unstable_by_key(|r| {
            (rank(r.kind), r.ymap, r.kind as u32, std::cmp::Reverse(r.index))
        });
        refs.dedup();
        let mut out = ItemsDeleted::default();
        for g in refs.chunk_by(|a, b| rank(a.kind) == rank(b.kind) && a.ymap == b.ymap) {
            match g[0].kind {
                k if k.is_collision_part() => {
                    let (d, kept) = self.delete_collision_parts(streamer, g[0].ymap, g);
                    out.collision.extend(d);
                    out.kept += kept;
                }
                K::Scenario | K::ScenarioNode => {
                    self.delete_scenario_items(streamer, g[0].ymap, g);
                    out.lasting += g.len();
                }
                // All areas together, below.
                K::Path => out.lasting += g.len(),
                K::EntityExtension
                | K::ArchetypeExtension
                | K::Collision
                | K::Interior
                | K::Audio => out.kept += g.len(),
                _ => {
                    for &r in g {
                        self.delete_item(streamer, r);
                    }
                    out.lasting += g.len();
                }
            }
        }
        if refs.iter().any(|r| r.kind == K::Path) {
            self.path_edit(streamer, |w| {
                for r in refs.iter().filter(|r| r.kind == K::Path) {
                    w.delete_node(r.ymap as u16, r.index as usize);
                }
            });
        }
        out
    }

    /// Removes several entities from their interiors, all named by their numbers before any
    /// went. Two placements of one interior share its entities, so one selected in both goes
    /// once. Returns how many could not be removed.
    pub fn delete_interior_entities(
        &mut self,
        streamer: &mut Streamer,
        refs: &[EntityRef],
    ) -> usize {
        let mut list: Vec<(u32, u32, EntityRef)> = Vec::with_capacity(refs.len());
        for &r in refs {
            if let (Some((_, k)), Some(e)) = (r.interior_parts(), streamer.entity(r.instance())) {
                list.push((e.archetype, k, r));
            }
        }
        let mut failed = refs.len() - list.len();
        list.sort_unstable_by_key(|&(a, k, _)| (a, std::cmp::Reverse(k)));
        list.dedup_by_key(|&mut (a, k, _)| (a, k));
        for (_, k, r) in list {
            if let Err(e) = self.mlo_edit(streamer, r, MloOp::RemoveEntity(k)) {
                log::warn!(target: "athanor::mlo", "the interior entity could not be removed: {e}");
                failed += 1;
            }
        }
        failed
    }

    /// Hides an entity and records the deletion.
    pub fn delete(&mut self, streamer: &mut Streamer, r: EntityRef) {
        if let Some((_, k)) = r.interior_parts() {
            if let Err(e) = self.mlo_edit(streamer, r, MloOp::RemoveEntity(k)) {
                log::warn!(target: "athanor::mlo", "the interior entity could not be removed: {e}");
            }
            return;
        }
        if let Some(e) = streamer.entity_mut(r) {
            e.hidden = true;
            streamer.pin(r.ymap);
            self.deleted.insert((r.ymap, r.index));
            self.dirty.insert(r.ymap);
        }
    }

    /// Shows a deleted entity again and drops the deletion. Not for one already left out of a
    /// saved file, whose links were moved then.
    pub fn undelete(&mut self, streamer: &mut Streamer, r: EntityRef) {
        if !self.deleted.remove(&(r.ymap, r.index)) {
            return;
        }
        if let Some(e) = streamer.entity_mut(r) {
            e.hidden = false;
        }
        self.dirty.insert(r.ymap);
    }

    /// The smallest loaded game map file whose entity extents hold a position: the most local
    /// one.
    /// With `drawn`, only among those an added entity shows in.
    fn map_around(streamer: &Streamer, position: Vec3, drawn: bool) -> Option<u32> {
        let world = streamer.assets.world.clone();
        let mut best: Option<(f32, u32)> = None;
        for (i, d) in streamer.loaded() {
            let Some(info) = world.ymaps.get(i as usize) else { continue };
            if d.entities.is_empty() || (drawn && !streamer.takes_entities(i)) {
                continue;
            }
            let e = &info.entities;
            let inside = position.x >= e.min[0]
                && position.x <= e.max[0]
                && position.y >= e.min[1]
                && position.y <= e.max[1];
            let area = (e.max[0] - e.min[0]) * (e.max[1] - e.min[1]);
            if inside && best.is_none_or(|(a, _)| area < a) {
                best = Some((area, i));
            }
        }
        best.map(|(_, i)| i)
    }

    /// Places a new car generator with CodeWalker's defaults at a position; see
    /// [`Project::add_item`].
    pub fn add_car_gen(
        &mut self,
        streamer: &mut Streamer,
        position: Vec3,
        target: Option<u32>,
    ) -> Option<crate::items::ItemRef> {
        self.add_item(streamer, crate::items::ItemKind::CarGenerator, position, target)
    }

    /// Places a new map item of a saved kind at a position, in `target` when it is a game map
    /// file, else the loaded one around the position. `None` when neither is loaded or the
    /// kind is not one the editor saves. Car generators take CodeWalker's defaults; time cycle
    /// modifiers a 20 m box at full strength all day; box occluders a 4 m cube.
    pub fn add_item(
        &mut self,
        streamer: &mut Streamer,
        kind: crate::items::ItemKind,
        position: Vec3,
        target: Option<u32>,
    ) -> Option<crate::items::ItemRef> {
        self.add_item_like(streamer, kind, position, target, None)
    }

    /// [`Project::add_item`], taking the selected item's fields and place where the kind
    /// builds on it: a nav mesh polygon grows from the selected one, a chain node continues
    /// the selected node's chain, a scenario point joins the selected point's cluster.
    pub fn add_item_like(
        &mut self,
        streamer: &mut Streamer,
        kind: crate::items::ItemKind,
        position: Vec3,
        target: Option<u32>,
        selected: Option<crate::items::ItemData>,
    ) -> Option<crate::items::ItemRef> {
        use crate::items::{ItemData, ItemKind as K};
        if matches!(kind, K::NavMesh | K::NavPoint | K::NavPortal) {
            return self.add_nav_item(streamer, kind, position, selected);
        }
        if matches!(kind, K::Scenario | K::ScenarioNode) {
            return self.add_scenario_item(streamer, kind, position, selected);
        }
        if kind == K::LodLight {
            return self.add_lod_light(streamer, position, target);
        }
        if kind == K::OccludeTriangle {
            return self.add_occlude_triangle(streamer, position, target, None);
        }
        if kind == K::Path {
            return self.add_path_node(streamer, position, None);
        }
        if kind == K::TrainTrack {
            return self.add_train_node(streamer, position, None);
        }
        if matches!(kind, K::WaterQuad | K::WaterCalming | K::WaterWave) {
            let p = position;
            let q = crate::water::WaterQuad {
                min: [p.x - 10., p.y - 10.],
                max: [p.x + 10., p.y + 10.],
                z: if kind == K::WaterQuad { p.z } else { 0. },
                alpha: [26.; 4],
                dampening: 0.5,
                amplitude: 1.,
                direction: [1., 0.],
                ..Default::default()
            };
            return self.add_water_quad(streamer, kind, q);
        }
        let game_maps = streamer.assets.world.ymaps.len() as u32;
        let ymap = target
            .filter(|&t| t < game_maps)
            .or_else(|| Self::map_around(streamer, position, false))?;
        let p = position.to_array();
        let data = match kind {
            K::CarGenerator => ItemData::CarGenerator(crate::items::CarGenInfo {
                position: p,
                orient: [5., 0.],
                perpendicular_length: 2.6,
                model: 0,
                flags: 3680,
                body_colours: [-1; 4],
                pop_group: 0,
                livery: -1,
            }),
            K::TimeCycleModifier => {
                ItemData::TimeCycleModifier(athanor_formats::map::TimeCycleModifier {
                    name: 0,
                    aabb: athanor_formats::drawable::Aabb {
                        min: [p[0] - 10., p[1] - 10., p[2] - 10.],
                        max: [p[0] + 10., p[1] + 10., p[2] + 10.],
                    },
                    percentage: 100.,
                    range: 50.,
                    hours: [0, 23],
                })
            }
            K::Occlusion => ItemData::Occlusion(athanor_formats::map::BoxOccluder {
                centre: p,
                size: [4., 4., 4.],
                rotation: [1., 0.],
            }),
            _ => return None,
        };
        self.place_item(streamer, ymap, data)
    }

    fn place_item(
        &mut self,
        streamer: &mut Streamer,
        ymap: u32,
        data: crate::items::ItemData,
    ) -> Option<crate::items::ItemRef> {
        let r = streamer.push_map_item(ymap, crate::items::editable_item(data)?)?;
        streamer.pin(ymap);
        self.items.insert(item_key(r), data);
        self.dirty.insert(ymap);
        Some(r)
    }

    /// Places a copy of an item's data as a new item of its kind: in the same map file for
    /// those kept in map files (car generators, time cycle modifiers, box occluders), as a
    /// new quad for water. `None` for kinds that cannot be copied this way.
    pub fn add_item_data(
        &mut self,
        streamer: &mut Streamer,
        data: crate::items::ItemData,
        target: Option<u32>,
    ) -> Option<crate::items::ItemRef> {
        use crate::items::ItemData as D;
        match data {
            D::Water(kind, q) => self.add_water_quad(streamer, kind, q),
            D::CarGenerator(_) | D::TimeCycleModifier(_) | D::Occlusion(_) => {
                // Into the original's file, a project's own included, while it is loaded.
                if let Some(r) = target.and_then(|t| self.place_item(streamer, t, data)) {
                    return Some(r);
                }
                let at = crate::items::editable_item(data)?.centre;
                let ymap = Self::map_around(streamer, at, false)?;
                self.place_item(streamer, ymap, data)
            }
            D::NavPoly { .. } | D::NavPoint { .. } | D::NavPortal { .. } => {
                self.add_nav_copy(streamer, data)
            }
            D::Scenario { .. } | D::ScenarioNode { .. } => self.add_scenario_copy(streamer, data),
            D::LodLight { position, colour } => {
                let r = self.add_lod_light(streamer, Vec3::from_array(position), target)?;
                self.set_item(streamer, r, D::LodLight { position, colour });
                Some(r)
            }
            _ => None,
        }
    }

    /// Appends a water quad of a kind; the island's when it lies past the main map's water.
    fn add_water_quad(
        &mut self,
        streamer: &mut Streamer,
        kind: crate::items::ItemKind,
        mut q: crate::water::WaterQuad,
    ) -> Option<crate::items::ItemRef> {
        let w = streamer.water_mut()?;
        let list = water_list(w, kind)?;
        q.island = list.iter().filter(|o| o.island).any(|o| {
            q.min[0] < o.max[0] + 500.
                && q.max[0] > o.min[0] - 500.
                && q.min[1] < o.max[1] + 500.
                && q.max[1] > o.min[1] - 500.
        });
        list.push(q);
        let index = list.len() as u32 - 1;
        self.water_changed[q.island as usize] = true;
        Some(crate::items::ItemRef { ymap: 0, kind, index })
    }

    /// Sets a water quad's fields; it stays in the file it came from.
    fn set_water_quad(
        &mut self,
        streamer: &mut Streamer,
        kind: crate::items::ItemKind,
        index: u32,
        mut q: crate::water::WaterQuad,
    ) {
        let Some(w) = streamer.water_mut() else { return };
        let Some(slot) = water_list(w, kind).and_then(|l| l.get_mut(index as usize)) else {
            return;
        };
        q.island = slot.island;
        if *slot != q {
            *slot = q;
            self.water_changed[q.island as usize] = true;
        }
    }

    /// Moves a grass batch, its instances with it (they are stored relative to its box), so
    /// its box starts at `min`.
    fn move_grass_batch(&mut self, streamer: &mut Streamer, r: crate::items::ItemRef, min: Vec3) {
        let assets = streamer.assets.clone();
        let Some(Some(b)) =
            self.grass_of(&assets, r.ymap).and_then(|l| l.get_mut(r.index as usize))
        else {
            return;
        };
        let d = (min - Vec3::from_array(b.min)).to_array();
        if d == [0.; 3] {
            return;
        }
        for k in 0..3 {
            b.min[k] += d[k];
            b.max[k] += d[k];
        }
        self.show_grass(streamer, r.ymap);
    }

    /// Moves a whole collision file so its box starts at `b.min`.
    fn move_collision(
        &mut self,
        streamer: &mut Streamer,
        r: crate::items::ItemRef,
        b: athanor_formats::cachedat::BoundsItem,
    ) {
        let Some(cur) = streamer.bounds.as_ref().and_then(|l| l.get(r.ymap as usize)).copied()
        else {
            return;
        };
        if cur.name != b.name {
            return;
        }
        let d = Vec3::from_array(b.min) - Vec3::from_array(cur.min);
        if d.to_array() == [0.; 3] {
            return;
        }
        // An interior's file is moved as an edit of it: the edit is placed by the interior's
        // instance, and the move lands in the interior's own space.
        if streamer.collision_model(b.name).is_none()
            && streamer.is_interior_collision(b.name)
            && let Some(y) = streamer.collision_ybn(b.name)
        {
            streamer.set_collision_model(b.name, Some(y));
        }
        if self.move_collision_model(streamer, b.name, d) {
            return;
        }
        let total = self.collision.get(&b.name).copied().unwrap_or(Vec3::ZERO) + d;
        self.collision.insert(b.name, total);
        self.collision_unsaved.insert(b.name);
        streamer.set_collision_offset(b.name, total);
    }

    /// Writes each moved or edited collision file: a project's back over itself, the game's
    /// into `dir`. An edited file is written whole from its edit; one only moved is the file
    /// as it was with the move written in. Returns the files written, each with its name and
    /// the move written into it.
    pub fn save_collisions(
        &mut self,
        streamer: &Streamer,
        dir: &Path,
    ) -> std::io::Result<Vec<(u32, PathBuf, Vec3)>> {
        let assets = &streamer.assets;
        let mut written = Vec::new();
        for name in std::mem::take(&mut self.collision_unsaved) {
            let Some(file) = assets.fs.find(name, athanor_game::FileKind::Ybn) else { continue };
            let own = own_path(assets, file);
            let file_name = assets.fs.name(file).into_owned();
            let path = own.unwrap_or_else(|| dir.join(&file_name));
            if let Some(m) = streamer.collision_model(name) {
                std::fs::create_dir_all(path.parent().unwrap_or(dir))?;
                std::fs::write(&path, m.write())?;
                written.push((name, path, streamer.collision_offset(name)));
                continue;
            }
            let total = self.collision.get(&name).copied().unwrap_or(Vec3::ZERO);
            let base = match self.collision_bases.get(&name) {
                Some(b) => b.clone(),
                None => {
                    // As a standalone file: one in an archive is read as its pages alone.
                    let b = if file.is_loose() {
                        assets.fs.read(file).map(std::borrow::Cow::into_owned)
                    } else {
                        assets.fs.resource(file).map(|r| r.to_file(9))
                    };
                    let Some(b) = b else { continue };
                    let b: std::sync::Arc<[u8]> = b.into();
                    self.collision_bases.insert(name, b.clone());
                    b
                }
            };
            let bytes = athanor_formats::bounds::translate_ybn(&base, total.to_array())
                .ok_or_else(|| std::io::Error::other(format!("{file_name} could not be moved")))?;
            std::fs::write(&path, bytes)?;
            written.push((name, path, total));
        }
        Ok(written)
    }

    /// Writes the edited water: the main map's as `water.xml` and the island's as
    /// `water_heistisland.xml`, into `dir`.
    pub fn save_water(
        &mut self,
        water: Option<&crate::water::Water>,
        dir: &Path,
    ) -> std::io::Result<Vec<PathBuf>> {
        let mut written = Vec::new();
        let Some(w) = water else { return Ok(written) };
        for (island, name) in [(false, "water.xml"), (true, "water_heistisland.xml")] {
            if !self.water_changed[island as usize] {
                continue;
            }
            std::fs::create_dir_all(dir)?;
            let path = dir.join(name);
            std::fs::write(&path, w.to_xml(island))?;
            written.push(path);
            self.water_changed[island as usize] = false;
        }
        Ok(written)
    }

    /// Places a new entity of an archetype (by name hash) at a position. It joins `target` when
    /// given (a game or project map file, or the editor's own), else the loaded map file whose
    /// entity extents hold the position, else the editor's own map file, saved as a new map
    /// file. A map file that is loaded but not drawn (a scripted one that is hidden, one whose
    /// parent is not loaded) is passed over: the new entity would not show.
    pub fn add(
        &mut self,
        streamer: &mut Streamer,
        archetype: u32,
        position: Vec3,
        target: Option<u32>,
    ) -> EntityRef {
        let saved = |t: u32| Some(t) == self.new_ymap || streamer.assets.ymap_file(t).is_some();
        let target = target.filter(|&t| saved(t) && streamer.takes_entities(t));
        let ymap = match target.or_else(|| Self::map_around(streamer, position, true)) {
            Some(y) => y,
            None => *self.new_ymap.get_or_insert_with(|| streamer.add_ymap(YmapData::default())),
        };
        let world = streamer.assets.world.clone();
        // An archetype with no draw distance would never show.
        let lod_dist =
            world.archetype(archetype).map(|a| a.lod_dist).filter(|&d| d > 0.).unwrap_or(100.);
        let f = EntityFields {
            archetype,
            flags: 0,
            position: position.to_array(),
            rotation: [0., 0., 0., 1.],
            scale_xy: 1.,
            scale_z: 1.,
            lod_dist,
            child_lod_dist: 0.,
        };
        let mut inst = EntityInst {
            archetype,
            transform: Mat4::IDENTITY,
            centre: position,
            radius: 1.,
            lod_dist,
            child_lod_dist: 0.,
            num_children: 0,
            lod_level: LodLevel::OrphanHd,
            parent_index: -1,
            flags: 0,
            guid: 0,
            fields: f,
            is_mlo: false,
            local_min: Vec3::ZERO,
            local_max: Vec3::ZERO,
            hidden: false,
            timed: None,
            proxy: false,
            tint: 0,
        };
        inst.apply(f, &world);
        self.added += 1;
        self.dirty.insert(ymap);
        let r = streamer.push_entity(ymap, inst).expect("the map file is loaded");
        streamer.pin(ymap);
        self.edits.entry(ymap).or_default().insert(r.index, f);
        r
    }

    /// The child (`lodlights_*`) file of a distant lights file: the one whose parent it is.
    fn lod_child(assets: &Assets, distant: u32) -> Option<u32> {
        let name = assets.world.ymaps.get(distant as usize)?.name;
        assets.world.ymaps.iter().position(|y| y.parent == name).map(|i| i as u32)
    }

    /// The LOD lights of a distant lights file, read on first use.
    fn lights_of(
        &mut self,
        assets: &Assets,
        ymap: u32,
    ) -> Option<&mut Vec<Option<LodLightFields>>> {
        if let std::collections::btree_map::Entry::Vacant(slot) = self.lights.entry(ymap) {
            let res = assets.fs.resource(assets.ymap_file(ymap)?)?;
            let m = MapData::from_ymap(&res)?;
            let child_res = Self::lod_child(assets, ymap)
                .and_then(|c| assets.world.ymaps.get(c as usize))
                .and_then(|c| assets.fs.resource(c.file));
            let child = child_res.as_ref().and_then(MapData::from_ymap);
            let lights = athanor_formats::map_write::read_lod_lights(&m, child.as_ref());
            slot.insert(lights.into_iter().map(Some).collect());
        }
        self.lights.get_mut(&ymap)
    }

    /// A LOD light's fields (both halves), for editing.
    pub fn lod_light(
        &mut self,
        assets: &Assets,
        r: crate::items::ItemRef,
    ) -> Option<LodLightFields> {
        self.lights_of(assets, r.ymap)?.get(r.index as usize).copied().flatten()
    }

    fn show_light(streamer: &mut Streamer, r: crate::items::ItemRef, f: Option<LodLightFields>) {
        if let Some(v) = streamer.distant_lights_mut(r.ymap) {
            let vertex = match f {
                Some(f) => {
                    let [b, g, rr, i] = f.rgbi.to_le_bytes();
                    crate::gizmo::LineVertex {
                        position: f.position,
                        colour: crate::gizmo::rgba(rr, g, b, i),
                    }
                }
                // Removed: drawn nowhere, picked never.
                None => {
                    crate::gizmo::LineVertex { position: [f32::MAX, f32::MAX, f32::MAX], colour: 0 }
                }
            };
            match v.get_mut(r.index as usize) {
                Some(slot) => *slot = vertex,
                None => v.push(vertex),
            }
        }
        streamer.pin(r.ymap);
    }

    /// Sets a LOD light's fields and updates the loaded world.
    pub fn set_lod_light(
        &mut self,
        streamer: &mut Streamer,
        r: crate::items::ItemRef,
        f: LodLightFields,
    ) {
        let assets = streamer.assets.clone();
        let Some(slot) = self.lights_of(&assets, r.ymap).and_then(|l| l.get_mut(r.index as usize))
        else {
            return;
        };
        *slot = Some(f);
        Self::show_light(streamer, r, Some(f));
        self.dirty.insert(r.ymap);
    }

    /// Removes a LOD light from its two files.
    pub fn delete_lod_light(&mut self, streamer: &mut Streamer, r: crate::items::ItemRef) {
        let assets = streamer.assets.clone();
        let Some(slot) = self.lights_of(&assets, r.ymap).and_then(|l| l.get_mut(r.index as usize))
        else {
            return;
        };
        *slot = None;
        Self::show_light(streamer, r, None);
        self.dirty.insert(r.ymap);
    }

    /// Adds a LOD light with CodeWalker's defaults at a position, to `target` when it is a
    /// loaded distant lights file, else the nearest loaded one that has lights.
    pub fn add_lod_light(
        &mut self,
        streamer: &mut Streamer,
        position: Vec3,
        target: Option<u32>,
    ) -> Option<crate::items::ItemRef> {
        let ymap = target
            .filter(|&t| streamer.distant_lights_mut(t).is_some_and(|v| !v.is_empty()))
            .or_else(|| {
                let mut best: Option<(f32, u32)> = None;
                for (i, d) in streamer.loaded() {
                    for l in &d.distant_lights {
                        let dist = (Vec3::from_array(l.position) - position).length();
                        if best.is_none_or(|(b, _)| dist < b) {
                            best = Some((dist, i));
                        }
                    }
                }
                best.map(|(_, i)| i)
            })?;
        let assets = streamer.assets.clone();
        let lights = self.lights_of(&assets, ymap)?;
        let index = lights.len() as u32;
        let f = LodLightFields::new(position.to_array());
        lights.push(Some(f));
        let r = crate::items::ItemRef { ymap, kind: crate::items::ItemKind::LodLight, index };
        Self::show_light(streamer, r, Some(f));
        self.dirty.insert(ymap);
        Some(r)
    }

    /// The grass batches of a map file, read on first use.
    fn grass_of(
        &mut self,
        assets: &Assets,
        ymap: u32,
    ) -> Option<&mut Vec<Option<GrassBatchFields>>> {
        if let std::collections::btree_map::Entry::Vacant(slot) = self.grass.entry(ymap) {
            let res = assets.fs.resource(assets.ymap_file(ymap)?)?;
            let m = MapData::from_ymap(&res)?;
            slot.insert(m.grass_batches().map(|b| Some(b.fields())).collect());
        }
        self.grass.get_mut(&ymap)
    }

    /// Shows a map file's edited grass: the drawn batches and their item boxes.
    fn show_grass(&mut self, streamer: &mut Streamer, ymap: u32) {
        use crate::items::{ItemKind, ItemRef};
        self.grass_version += 1;
        let version = self.grass_version;
        let Some(list) = self.grass.get(&ymap) else { return };
        let empty = GrassBatchFields::default();
        if let Some(drawn) = streamer.grass_mut(ymap) {
            drawn.clear();
            drawn.extend(list.iter().map(|b| {
                crate::assets::GrassData::from_fields(b.as_ref().unwrap_or(&empty), version)
            }));
        }
        for (i, b) in list.iter().enumerate() {
            let it = match b {
                Some(b) => crate::items::grass_item(b),
                None => {
                    let mut it = crate::items::grass_item(&empty);
                    (it.min, it.max) = (Vec3::ZERO, Vec3::ZERO);
                    it
                }
            };
            let r = ItemRef { ymap, kind: ItemKind::Grass, index: i as u32 };
            match streamer.map_item_mut(r) {
                Some(slot) => *slot = it,
                None => {
                    streamer.push_map_item(ymap, it);
                }
            }
        }
        streamer.pin(ymap);
        self.dirty.insert(ymap);
        self.grass_changed.insert(ymap);
    }

    /// A grass batch's fields, instances included.
    pub fn grass_batch(
        &mut self,
        assets: &Assets,
        r: crate::items::ItemRef,
    ) -> Option<&GrassBatchFields> {
        self.grass_of(assets, r.ymap)?.get(r.index as usize)?.as_ref()
    }

    /// Sets a grass batch's own fields (archetype, distances, scale range, orientation); its
    /// box and instances stay as they are.
    pub fn set_grass_batch(
        &mut self,
        streamer: &mut Streamer,
        r: crate::items::ItemRef,
        f: &GrassBatchFields,
    ) {
        let assets = streamer.assets.clone();
        let Some(Some(b)) =
            self.grass_of(&assets, r.ymap).and_then(|l| l.get_mut(r.index as usize))
        else {
            return;
        };
        b.archetype = f.archetype;
        b.lod_dist = f.lod_dist;
        b.lod_fade_start_dist = f.lod_fade_start_dist;
        b.lod_inst_fade_range = f.lod_inst_fade_range;
        b.orient_to_terrain = f.orient_to_terrain;
        b.scale_range = f.scale_range;
        self.show_grass(streamer, r.ymap);
    }

    /// Adds an empty grass batch of an archetype with CodeWalker's defaults, to `target` when
    /// it is a game map file, else the loaded one around the position.
    pub fn add_grass_batch(
        &mut self,
        streamer: &mut Streamer,
        archetype: u32,
        position: Vec3,
        target: Option<u32>,
    ) -> Option<crate::items::ItemRef> {
        let game_maps = streamer.assets.world.ymaps.len() as u32;
        let ymap = target
            .filter(|&t| t < game_maps)
            .or_else(|| Self::map_around(streamer, position, false))?;
        let assets = streamer.assets.clone();
        let list = self.grass_of(&assets, ymap)?;
        let mut b = crate::grass::new_batch(archetype);
        (b.min, b.max) = (position.to_array(), position.to_array());
        list.push(Some(b));
        let index = list.len() as u32 - 1;
        self.show_grass(streamer, ymap);
        Some(crate::items::ItemRef { ymap, kind: crate::items::ItemKind::Grass, index })
    }

    /// Removes a grass batch from its file.
    pub fn delete_grass_batch(&mut self, streamer: &mut Streamer, r: crate::items::ItemRef) {
        let assets = streamer.assets.clone();
        let Some(slot) = self.grass_of(&assets, r.ymap).and_then(|l| l.get_mut(r.index as usize))
        else {
            return;
        };
        *slot = None;
        self.show_grass(streamer, r.ymap);
    }

    /// Paints instances into a batch around `centre`: rays cast down from the brush's scatter
    /// through `ground`, which gives a hit's position and normal. Returns how many were added.
    pub fn paint_grass(
        &mut self,
        streamer: &mut Streamer,
        r: crate::items::ItemRef,
        centre: Vec3,
        brush: &crate::grass::GrassBrush,
        rng: &mut crate::grass::Scatter,
        mut ground: impl FnMut(Vec3) -> Option<(Vec3, Vec3)>,
    ) -> usize {
        let assets = streamer.assets.clone();
        let Some(Some(b)) =
            self.grass_of(&assets, r.ymap).and_then(|l| l.get_mut(r.index as usize))
        else {
            return 0;
        };
        let hits: Vec<(Vec3, Vec3)> = crate::grass::stroke_origins(centre, brush, rng)
            .into_iter()
            .filter_map(&mut ground)
            .collect();
        let n = crate::grass::paint(b, &hits, brush, rng);
        if n > 0 {
            self.show_grass(streamer, r.ymap);
        }
        n
    }

    /// Erases the instances within `radius` of `centre`: of one batch when given, else of
    /// every loaded batch the sphere reaches. Returns whether any went.
    pub fn erase_grass(
        &mut self,
        streamer: &mut Streamer,
        centre: Vec3,
        radius: f32,
        only: Option<crate::items::ItemRef>,
    ) -> bool {
        let assets = streamer.assets.clone();
        let maps: Vec<u32> = match only {
            Some(r) => vec![r.ymap],
            None => streamer
                .loaded()
                .filter(|(_, d)| {
                    d.grass.iter().any(|g| {
                        !g.instances.is_empty()
                            && centre.clamp(g.min, g.max).distance(centre) <= radius + 1.
                    })
                })
                .map(|(i, _)| i)
                .collect(),
        };
        let mut any = false;
        for ymap in maps {
            let Some(list) = self.grass_of(&assets, ymap) else { continue };
            let mut changed = false;
            for (i, b) in list.iter_mut().enumerate() {
                if only.is_some_and(|r| r.index as usize != i) {
                    continue;
                }
                if let Some(b) = b {
                    changed |= crate::grass::erase(b, centre, radius);
                }
            }
            if changed {
                self.show_grass(streamer, ymap);
                any = true;
            }
        }
        any
    }

    /// Splits a batch into parts no wider than `min_radius`, as CodeWalker's optimizer does:
    /// the first part takes the batch's place, the rest are appended.
    pub fn split_grass_batch(
        &mut self,
        streamer: &mut Streamer,
        r: crate::items::ItemRef,
        min_radius: f32,
    ) -> usize {
        let assets = streamer.assets.clone();
        let Some(list) = self.grass_of(&assets, r.ymap) else { return 0 };
        let Some(Some(b)) = list.get(r.index as usize) else { return 0 };
        let mut parts = crate::grass::split(b, min_radius).into_iter();
        let Some(first) = parts.next() else { return 0 };
        list[r.index as usize] = Some(first);
        let n = 1 + parts.len();
        list.extend(parts.map(Some));
        self.show_grass(streamer, r.ymap);
        n
    }

    /// The occlusion meshes of a map file, read on first use.
    fn occluders_of(&mut self, assets: &Assets, ymap: u32) -> Option<&mut OccludeEdit> {
        if let std::collections::btree_map::Entry::Vacant(slot) = self.occluders.entry(ymap) {
            let res = assets.fs.resource(assets.ymap_file(ymap)?)?;
            let m = MapData::from_ymap(&res)?;
            let mut e = OccludeEdit::default();
            for (i, o) in m.occlude_model_fields().enumerate() {
                e.flags.push(o.flags);
                e.tris.extend(o.triangles().into_iter().map(|t| Some((i as u16, t))));
            }
            slot.insert(e);
        }
        self.occluders.get_mut(&ymap)
    }

    /// Shows one triangle as edited: its item box, or none once removed.
    fn show_occluder(streamer: &mut Streamer, r: crate::items::ItemRef, t: Option<(u16, Corners)>) {
        let it = match t {
            Some((m, c)) => crate::items::occlude_item(m, c),
            None => {
                let mut it = crate::items::occlude_item(0, [[0.; 3]; 3]);
                (it.min, it.max) = (Vec3::ZERO, Vec3::ZERO);
                it
            }
        };
        match streamer.map_item_mut(r) {
            Some(slot) => *slot = it,
            None => {
                streamer.push_map_item(r.ymap, it);
            }
        }
        streamer.pin(r.ymap);
    }

    /// Moves an occlusion triangle's corners.
    pub fn set_occlude_triangle(
        &mut self,
        streamer: &mut Streamer,
        r: crate::items::ItemRef,
        corners: Corners,
    ) {
        let assets = streamer.assets.clone();
        let Some(e) = self.occluders_of(&assets, r.ymap) else { return };
        let Some(Some((m, c))) = e.tris.get_mut(r.index as usize) else { return };
        *c = corners;
        let t = Some((*m, corners));
        e.changed = true;
        Self::show_occluder(streamer, r, t);
        self.dirty.insert(r.ymap);
    }

    /// Removes an occlusion triangle from its mesh.
    pub fn delete_occlude_triangle(&mut self, streamer: &mut Streamer, r: crate::items::ItemRef) {
        let assets = streamer.assets.clone();
        let Some(e) = self.occluders_of(&assets, r.ymap) else { return };
        let Some(slot) = e.tris.get_mut(r.index as usize) else { return };
        *slot = None;
        e.changed = true;
        Self::show_occluder(streamer, r, None);
        self.dirty.insert(r.ymap);
    }

    /// Removes every triangle of the mesh an occlusion triangle belongs to.
    pub fn delete_occlude_model(&mut self, streamer: &mut Streamer, r: crate::items::ItemRef) {
        let assets = streamer.assets.clone();
        let Some(e) = self.occluders_of(&assets, r.ymap) else { return };
        let Some(Some((model, _))) = e.tris.get(r.index as usize).copied() else { return };
        let gone: Vec<u32> = e
            .tris
            .iter()
            .enumerate()
            .filter(|(_, t)| t.is_some_and(|(m, _)| m == model))
            .map(|(i, _)| i as u32)
            .collect();
        for &i in &gone {
            e.tris[i as usize] = None;
        }
        e.changed = true;
        for index in gone {
            Self::show_occluder(streamer, crate::items::ItemRef { index, ..r }, None);
        }
        self.dirty.insert(r.ymap);
    }

    /// Adds a triangle with CodeWalker's default corners (the position, a metre along y, a
    /// metre along x). It joins `like`'s mesh when that is an occlusion triangle, else a new
    /// mesh when `new_model`, else the file's last mesh; the file is `like`'s, else `target`
    /// when it is a game map file, else the loaded one around the position.
    pub fn add_occlude_triangle(
        &mut self,
        streamer: &mut Streamer,
        position: Vec3,
        target: Option<u32>,
        like: Option<crate::items::ItemRef>,
    ) -> Option<crate::items::ItemRef> {
        self.add_occluder(streamer, position, target, like, false)
    }

    /// Adds a new occlusion mesh holding one default triangle; see
    /// [`Project::add_occlude_triangle`].
    pub fn add_occlude_model(
        &mut self,
        streamer: &mut Streamer,
        position: Vec3,
        target: Option<u32>,
    ) -> Option<crate::items::ItemRef> {
        self.add_occluder(streamer, position, target, None, true)
    }

    fn add_occluder(
        &mut self,
        streamer: &mut Streamer,
        position: Vec3,
        target: Option<u32>,
        like: Option<crate::items::ItemRef>,
        new_model: bool,
    ) -> Option<crate::items::ItemRef> {
        use crate::items::{ItemKind, ItemRef};
        let like = like.filter(|r| r.kind == ItemKind::OccludeTriangle);
        let game_maps = streamer.assets.world.ymaps.len() as u32;
        let ymap = match like {
            Some(r) => r.ymap,
            None => target
                .filter(|&t| t < game_maps)
                .or_else(|| Self::map_around(streamer, position, false))?,
        };
        let assets = streamer.assets.clone();
        let e = self.occluders_of(&assets, ymap)?;
        let model = match like.and_then(|r| e.tris.get(r.index as usize).copied().flatten()) {
            Some((m, _)) => m,
            None if new_model || e.flags.is_empty() => {
                e.flags.push(0);
                e.flags.len() as u16 - 1
            }
            None => e.flags.len() as u16 - 1,
        };
        let p = position.to_array();
        let corners = [p, [p[0], p[1] + 1., p[2]], [p[0] + 1., p[1], p[2]]];
        e.tris.push(Some((model, corners)));
        e.changed = true;
        let r = ItemRef { ymap, kind: ItemKind::OccludeTriangle, index: e.tris.len() as u32 - 1 };
        Self::show_occluder(streamer, r, Some((model, corners)));
        self.dirty.insert(ymap);
        Some(r)
    }

    /// Runs a path edit over every loaded area, then shows the areas it changed. Returns the
    /// edit's result and where each old node went.
    fn path_edit<R>(
        &mut self,
        streamer: &mut Streamer,
        f: impl FnOnce(&mut crate::paths::Work) -> R,
    ) -> (R, BTreeMap<(u16, u16), (u16, u16)>) {
        for (&a, d) in &streamer.paths {
            if let Some(d) = d {
                self.paths.entry(a).or_insert_with(|| (**d).clone());
            }
        }
        let mut w = crate::paths::Work::new(&self.paths);
        let r = f(&mut w);
        let (changed, map) = w.finish(&mut self.paths);
        for a in changed {
            if let Some(d) = self.paths.get(&a) {
                streamer.paths.insert(a, Some(std::sync::Arc::new(d.clone())));
            }
            self.paths_changed.insert(a);
            self.paths_unsaved = true;
        }
        (r, map)
    }

    fn train_edit(
        &mut self,
        streamer: &mut Streamer,
        track: u32,
        f: impl FnOnce(&mut crate::trains::TrainTrack),
    ) -> bool {
        let Some(list) = streamer.trains.as_mut() else { return false };
        let Some(t) = std::sync::Arc::make_mut(list).get_mut(track as usize) else { return false };
        f(t);
        self.trains.insert(track);
        self.trains_unsaved = true;
        true
    }

    /// Adds a train track node at a position: after `after` when it is a track node (of type
    /// 0, as CodeWalker adds one), else at the end of the track with the nearest node.
    pub fn add_train_node(
        &mut self,
        streamer: &mut Streamer,
        position: Vec3,
        after: Option<crate::items::ItemRef>,
    ) -> Option<crate::items::ItemRef> {
        use crate::items::{ItemKind, ItemRef};
        let tracks = streamer.trains.as_ref()?;
        let (track, at) = match after.filter(|r| r.kind == ItemKind::TrainTrack) {
            Some(r) => (r.ymap, r.index as usize + 1),
            None => {
                let mut best: Option<(f32, usize)> = None;
                for (ti, t) in tracks.iter().enumerate() {
                    for (p, _) in &t.nodes {
                        let d = (Vec3::from_array(*p) - position).length();
                        if best.is_none_or(|(b, _)| d < b) {
                            best = Some((d, ti));
                        }
                    }
                }
                let ti = best?.1;
                (ti as u32, tracks[ti].nodes.len())
            }
        };
        let p = position.to_array();
        let mut placed = None;
        self.train_edit(streamer, track, |t| {
            let at = at.min(t.nodes.len());
            t.nodes.insert(at, (p, 0));
            placed = Some(at);
        });
        placed.map(|i| ItemRef { ymap: track, kind: ItemKind::TrainTrack, index: i as u32 })
    }

    fn path_ref(area: u16, id: u16) -> crate::items::ItemRef {
        crate::items::ItemRef {
            ymap: area as u32,
            kind: crate::items::ItemKind::Path,
            index: id as u32,
        }
    }

    /// Sets a path node's position, street and flags. A node moved into another area joins
    /// it; returns where the node is now.
    pub fn set_path_node(
        &mut self,
        streamer: &mut Streamer,
        r: crate::items::ItemRef,
        n: athanor_formats::nodes::PathNode,
    ) -> Option<crate::items::ItemRef> {
        let (a, i) = (r.ymap as u16, r.index as usize);
        let (ok, map) = self.path_edit(streamer, |w| w.set_node(a, i, &n));
        ok.then(|| map.get(&(a, i as u16)).map(|&(a, id)| Self::path_ref(a, id))).flatten()
    }

    /// Removes a path node and every link to it in the loaded areas.
    pub fn delete_path_node(&mut self, streamer: &mut Streamer, r: crate::items::ItemRef) -> bool {
        let (a, i) = (r.ymap as u16, r.index as usize);
        self.path_edit(streamer, |w| w.delete_node(a, i)).0
    }

    /// Adds a path node at a position, in the area there, as CodeWalker does: with `like`'s
    /// flags and linked both ways to it when given.
    pub fn add_path_node(
        &mut self,
        streamer: &mut Streamer,
        position: Vec3,
        like: Option<crate::items::ItemRef>,
    ) -> Option<crate::items::ItemRef> {
        let like = like.filter(|r| r.kind == crate::items::ItemKind::Path);
        let base = like.and_then(|r| {
            streamer.paths.get(&(r.ymap as u16))?.as_ref()?.nodes.get(r.index as usize).copied()
        });
        let p = position.to_array();
        let (added, map) = self.path_edit(streamer, |w| {
            let flags = base.map_or([0; 6], |b| b.flags);
            let at = w.add_node(p, flags)?;
            if let Some(r) = like {
                let from = (r.ymap as u16, r.index as usize);
                let lf = w.link_flags(from.0, from.1).unwrap_or([0; 3]);
                w.add_link(at, from, lf);
                w.add_link(from, at, lf);
            }
            Some(at)
        });
        let (a, i) = added?;
        map.get(&(a, i as u16)).map(|&(a, id)| Self::path_ref(a, id))
    }

    /// Adds a one-way link between two path nodes; false when one is missing or the link is
    /// already there.
    pub fn add_path_link(
        &mut self,
        streamer: &mut Streamer,
        from: crate::items::ItemRef,
        to: crate::items::ItemRef,
    ) -> bool {
        let f = (from.ymap as u16, from.index as usize);
        let t = (to.ymap as u16, to.index as usize);
        self.path_edit(streamer, |w| {
            let flags = w.link_flags(f.0, f.1).unwrap_or([0; 3]);
            w.add_link(f, t, flags).is_some()
        })
        .0
    }

    /// Removes one of a path node's links, by its index among them.
    pub fn delete_path_link(
        &mut self,
        streamer: &mut Streamer,
        from: crate::items::ItemRef,
        link: usize,
    ) -> bool {
        let f = (from.ymap as u16, from.index as usize);
        self.path_edit(streamer, |w| w.delete_link(f, link)).0
    }

    /// Sets the flags of one of a path node's links.
    pub fn set_path_link(
        &mut self,
        streamer: &mut Streamer,
        from: crate::items::ItemRef,
        link: usize,
        flags: [u8; 3],
    ) -> bool {
        let f = (from.ymap as u16, from.index as usize);
        self.path_edit(streamer, |w| w.set_link(f, link, flags)).0
    }

    /// Names the editor's own map file (without extension); `new_map` by default.
    pub fn set_new_map_name(&mut self, name: &str) {
        self.new_map_name = map_stem(name);
    }

    /// The editor's own map file's name, without extension.
    pub fn new_map_name(&self) -> &str {
        self.new_map_name.as_deref().unwrap_or("new_map")
    }

    /// Reads game map and type files until the schema has every structure in `need`. False
    /// when some are still missing.
    fn ensure_schema(&mut self, assets: &Assets, need: &[u32]) -> bool {
        let missing = |s: &athanor_formats::meta_write::Schema| need.iter().any(|n| !s.has(*n));
        if !missing(&self.schema) {
            return true;
        }
        let ymaps = assets.world.ymaps.iter().map(|i| i.file);
        let ytyps = assets.fs.files_of(athanor_game::FileKind::Ytyp).map(|(_, f)| f);
        let types_first = need.contains(&athanor_formats::map::CMAPTYPES);
        let files: Vec<_> = if types_first {
            ytyps.take(SCHEMA_SCAN).chain(ymaps.take(SCHEMA_SCAN)).collect()
        } else {
            ymaps.take(SCHEMA_SCAN).chain(ytyps.take(SCHEMA_SCAN)).collect()
        };
        for f in files {
            if let Some(res) = assets.fs.resource(f) {
                self.schema.absorb(&athanor_formats::meta::Meta::new(&res));
                if !missing(&self.schema) {
                    return true;
                }
            }
        }
        false
    }

    /// The structure infos gathered from the game's files, read further until they cover
    /// `need`; for writing `.ytyp` and other meta files with [`athanor_formats::map_write`].
    pub fn schema(
        &mut self,
        assets: &Assets,
        need: &[u32],
    ) -> Option<&athanor_formats::meta_write::Schema> {
        self.ensure_schema(assets, need).then_some(&self.schema)
    }

    /// The structures a set of changes adds records of.
    fn needed(ch: &YmapChanges) -> Vec<u32> {
        use athanor_formats::map::{CENTITYDEF, CMAPDATA};
        let mut v = vec![CMAPDATA];
        if !ch.added.is_empty() {
            v.push(CENTITYDEF);
        }
        if !ch.car_gen_added.is_empty() {
            v.push(athanor_formats::map::CCARGEN);
        }
        if !ch.tcm_added.is_empty() {
            v.push(athanor_formats::map::CTIMECYCLEMODIFIER);
        }
        if !ch.box_added.is_empty() {
            v.push(athanor_formats::map::BOXOCCLUDER);
        }
        if ch.lod_lights.is_some() {
            v.push(athanor_formats::map_write::CLODLIGHT);
        }
        if ch.distant_lights.is_some() {
            v.push(athanor_formats::map_write::CDISTANTLODLIGHT);
        }
        if ch.grass.is_some() {
            v.extend([
                athanor_formats::map_write::GRASS_BATCH,
                athanor_formats::map_write::GRASS_INSTANCE,
            ]);
        }
        if ch.occlude_models.is_some() {
            v.push(athanor_formats::map_write::OCCLUDE_MODEL);
        }
        v
    }

    /// Entities added or deleted.
    pub fn structural_changes(&self) -> usize {
        self.deleted.len() + self.added
    }

    pub fn is_dirty(&self) -> bool {
        !self.dirty.is_empty()
            || self.interiors_unsaved()
            || self.paths_unsaved
            || self.navmeshes_unsaved
            || self.scenarios_unsaved
            || self.trains_unsaved
            || !self.collision_unsaved.is_empty()
            || self.water_changed.iter().any(|&c| c)
    }

    pub fn edited_maps(&self) -> impl Iterator<Item = u32> + '_ {
        self.edits.keys().copied()
    }

    pub fn edit_count(&self) -> usize {
        self.edits.values().map(BTreeMap::len).sum::<usize>() + self.interiors.count
    }

    /// Writes every edited map file into `dir` under its own name. Returns the files written.
    pub fn save(&mut self, assets: &Assets, dir: &Path) -> std::io::Result<Vec<PathBuf>> {
        self.save_with(assets, dir, None, &[])
    }

    /// What the last save did beyond writing the edits: flags, extents and LOD links brought
    /// up to date, and what still needs a hand.
    pub fn take_save_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.save_notes)
    }

    /// [`Project::save`], with the loaded scenario regions, so edited ones are written too, and
    /// each map file's parent file by id (`u32::MAX` for none), as the streamer links them, so
    /// LOD links across files are kept right.
    pub fn save_with(
        &mut self,
        assets: &Assets,
        dir: &Path,
        loaded: Option<(&[crate::scenarios::ScenarioRegion], &[crate::trains::TrainTrack])>,
        parents: &[u32],
    ) -> std::io::Result<Vec<PathBuf>> {
        let scenarios = loaded.map(|l| l.0);
        let trains = loaded.map(|l| l.1);
        std::fs::create_dir_all(dir)?;
        let mut written = Vec::new();
        let mut out: Vec<MapOut> = Vec::new();
        let maps: std::collections::BTreeSet<u32> = self
            .edits
            .keys()
            .copied()
            .chain(self.deleted.iter().map(|(y, _)| *y))
            .chain(self.items.keys().map(|k| k.0))
            .chain(self.items_deleted.iter().map(|k| k.0))
            .chain(self.lights.keys().copied())
            .chain(self.lights.keys().filter_map(|&d| Self::lod_child(assets, d)))
            .chain(self.grass.keys().copied().filter(|y| self.dirty_grass(*y)))
            .chain(self.occluders.iter().filter(|(_, e)| e.changed).map(|(y, _)| *y))
            .collect();
        for ymap in maps {
            let Some(file) = assets.ymap_file(ymap) else { continue };
            // A project's file is written back where it is, from its bytes before the first
            // save; the game's go into `dir` under their own names.
            let own = own_path(assets, file);
            let res = if own.is_some() {
                let base = match self.bases.get(&ymap) {
                    Some(b) => b.clone(),
                    None => {
                        let Some(b) = assets.fs.read(file) else { continue };
                        let b: std::sync::Arc<[u8]> = b.into_owned().into();
                        self.bases.insert(ymap, b.clone());
                        b
                    }
                };
                let Ok(res) = athanor_formats::Resource::from_file(&base) else { continue };
                res
            } else {
                let Some(res) = assets.fs.resource(file) else { continue };
                res
            };
            let (count, counts) = MapData::from_ymap(&res).map_or((0, [0; 3]), |m| {
                (
                    m.entity_count(),
                    [
                        m.car_generators().len(),
                        m.time_cycle_modifiers().len(),
                        m.box_occluders().len(),
                    ],
                )
            });
            let mut ch = YmapChanges::default();
            if let Some(edits) = self.edits.get(&ymap) {
                for (&i, f) in edits {
                    let i = i as usize;
                    if self.deleted.contains(&(ymap, i as u32)) {
                        continue;
                    }
                    if i < count {
                        ch.edits.push((i, *f));
                    } else {
                        ch.added.push(*f);
                    }
                }
            }
            ch.deleted = self
                .deleted
                .iter()
                .filter(|(y, i)| *y == ymap && (*i as usize) < count)
                .map(|(_, i)| *i as usize)
                .collect();
            self.item_changes(ymap, counts, &mut ch);
            let remap = (!ch.deleted.is_empty()).then(|| {
                let mut n = 0u32;
                (0..count)
                    .map(|i| {
                        (!ch.deleted.contains(&i)).then(|| {
                            n += 1;
                            n - 1
                        })
                    })
                    .collect::<Vec<_>>()
            });
            // LOD lights: the distant file takes positions and colours, its child the rest.
            let kept = |v: &Vec<Option<LodLightFields>>| v.iter().flatten().copied().collect();
            if let Some(v) = self.lights.get(&ymap) {
                ch.distant_lights = Some(kept(v));
            }
            if let Some(v) = self
                .lights
                .iter()
                .find(|(d, _)| Self::lod_child(assets, **d) == Some(ymap))
                .map(|(_, v)| v)
            {
                ch.lod_lights = Some(kept(v));
            }
            if self.dirty_grass(ymap)
                && let Some(list) = self.grass.get(&ymap)
            {
                // Empty batches are left out, as the game has none.
                ch.grass = Some(
                    list.iter().flatten().filter(|b| !b.instances.is_empty()).cloned().collect(),
                );
            }
            if let Some(e) = self.occluders.get(&ymap).filter(|e| e.changed) {
                // Each mesh from its kept triangles; meshes left with none are dropped.
                let models = (0..e.flags.len())
                    .filter_map(|m| {
                        let tris: Vec<Corners> = e
                            .tris
                            .iter()
                            .flatten()
                            .filter(|(k, _)| *k as usize == m)
                            .map(|(_, c)| *c)
                            .collect();
                        (!tris.is_empty()).then(|| {
                            athanor_formats::map_write::OccludeModelFields::from_triangles(
                                &tris, e.flags[m],
                            )
                        })
                    })
                    .collect();
                ch.occlude_models = Some(models);
            }
            let name = assets.fs.name(file);
            // Files that grow are written whole, with the infos of what they gain; edits and
            // removals patch the file in place.
            let growing = ch.distant_lights.is_some()
                || ch.lod_lights.is_some()
                || ch.grass.is_some()
                || ch.occlude_models.is_some()
                || !ch.added.is_empty()
                || !ch.car_gen_added.is_empty()
                || !ch.tcm_added.is_empty()
                || !ch.box_added.is_empty();
            if growing {
                self.schema.absorb(&athanor_formats::meta::Meta::new(&res));
                let need = Self::needed(&ch);
                if self.ensure_schema(assets, &need)
                    && let Some(bytes) = athanor_formats::map_write::write_ymap(
                        Some(&res),
                        &self.schema,
                        &ch,
                        Default::default(),
                    )
                {
                    let path = own.clone().unwrap_or_else(|| dir.join(name.as_ref()));
                    out.push(MapOut { id: ymap, path, bytes, remap });
                    continue;
                }
            }
            let Some(bytes) = rebuild_ymap(res, &ch) else {
                return Err(std::io::Error::other(format!("{name} could not be rebuilt")));
            };
            let path = own.unwrap_or_else(|| dir.join(name.as_ref()));
            out.push(MapOut { id: ymap, path, bytes, remap });
        }
        if let Some((path, bytes)) = self.save_new_map(assets, dir)? {
            out.push(MapOut { id: self.new_ymap.unwrap_or(u32::MAX), path, bytes, remap: None });
        }
        self.save_notes.clear();
        self.server_ready(assets, dir, parents, &mut out);
        for m in out {
            std::fs::write(&m.path, &m.bytes)?;
            written.push(m.path);
        }
        written.extend(self.save_interiors(assets, dir)?);
        for &a in &self.paths_changed {
            let Some(d) = self.paths.get(&a) else { continue };
            let path = dir.join(format!("nodes{a}.ynd"));
            std::fs::write(&path, d.write_ynd(a))?;
            written.push(path);
        }
        self.paths_unsaved = false;
        self.save_nav_scenarios(assets, dir, scenarios, &mut written)?;
        for &ti in &self.trains {
            let Some(t) = trains.and_then(|t| t.get(ti as usize)) else { continue };
            let path = dir.join(&t.file);
            std::fs::write(&path, crate::trains::write_nodes(&t.nodes))?;
            written.push(path);
        }
        if loaded.is_some() {
            self.scenarios_unsaved = false;
            self.trains_unsaved = false;
        }
        self.dirty.clear();
        Ok(written)
    }

    /// The map files whose LOD parent file is `id`: from the streamer's links when given, else
    /// from the names the game's files carry.
    fn children_of(assets: &Assets, parents: &[u32], id: u32) -> Vec<u32> {
        if !parents.is_empty() {
            return (0..parents.len() as u32).filter(|&k| parents[k as usize] == id).collect();
        }
        let Some(name) = assets.world.ymaps.get(id as usize).map(|y| y.name) else {
            return Vec::new();
        };
        (0..assets.world.ymaps.len() as u32)
            .filter(|&k| assets.world.ymaps[k as usize].parent == name)
            .collect()
    }

    /// A map file's id's parent file, as [`Project::children_of`] links them.
    fn parent_of(assets: &Assets, parents: &[u32], id: u32) -> Option<u32> {
        if !parents.is_empty() {
            return parents.get(id as usize).copied().filter(|&p| p != u32::MAX);
        }
        let y = assets.world.ymaps.get(id as usize)?;
        (y.parent != 0).then(|| assets.world.ymap_by_name.get(&y.parent).copied())?
    }

    /// A map file's pages as this save leaves them: its new bytes when it is being written,
    /// else the file as it is.
    fn map_pages(
        assets: &Assets,
        out: &[MapOut],
        id: u32,
    ) -> Option<athanor_formats::Resource<'static>> {
        match out.iter().find(|m| m.id == id) {
            Some(m) => athanor_formats::Resource::from_file(&m.bytes).ok(),
            None => assets.fs.resource(assets.ymap_file(id)?),
        }
    }

    /// The steps a server needs that CodeWalker leaves to the user, run over every map file
    /// the save makes:
    ///
    /// - child files of a LOD file that lost entities point at their parents' new indices
    ///   (children of removed parents become orphans), and are saved with it;
    /// - flags and content flags are set from what each file holds, and its entities and
    ///   streaming extents from what it places, as CodeWalker's auto options do on save;
    /// - each LOD entity's child count matches the entities that name it as parent, in the
    ///   parent files of those that lost entities too: the game draws a LOD at any distance
    ///   while it has fewer children than it counts.
    fn server_ready(
        &mut self,
        assets: &Assets,
        dir: &Path,
        parents: &[u32],
        out: &mut Vec<MapOut>,
    ) {
        use athanor_formats::map_fix::{
            ArchetypeBounds, FixInputs, add_child_counts, finalize_ymap, remap_parents,
        };
        let lost: Vec<u32> = out.iter().filter(|m| m.remap.is_some()).map(|m| m.id).collect();
        // Parent links across files, after removals.
        let mut relinked = 0usize;
        let mut i = 0;
        while i < out.len() {
            let Some(remap) = out[i].remap.take() else {
                i += 1;
                continue;
            };
            for kid in Self::children_of(assets, parents, out[i].id) {
                if let Some(j) = out.iter().position(|m| m.id == kid) {
                    let Ok(res) = athanor_formats::Resource::from_file(&out[j].bytes) else {
                        continue;
                    };
                    if let Some((Some(b), n)) = remap_parents(res, &remap) {
                        out[j].bytes = b;
                        relinked += n;
                    }
                    continue;
                }
                let Some(file) = assets.ymap_file(kid) else { continue };
                let own = own_path(assets, file);
                // A project's file is patched from its bytes before the first save, as edits
                // are, so saving again does not move its links twice.
                let res = if own.is_some() {
                    let base = match self.bases.get(&kid) {
                        Some(b) => b.clone(),
                        None => {
                            let Some(b) = assets.fs.read(file) else { continue };
                            let b: std::sync::Arc<[u8]> = b.into_owned().into();
                            self.bases.insert(kid, b.clone());
                            b
                        }
                    };
                    athanor_formats::Resource::from_file(&base).ok()
                } else {
                    assets.fs.resource(file)
                };
                let Some(res) = res else { continue };
                if let Some((Some(bytes), n)) = remap_parents(res, &remap) {
                    let path = own.unwrap_or_else(|| dir.join(assets.fs.name(file).as_ref()));
                    relinked += n;
                    out.push(MapOut { id: kid, path, bytes, remap: None });
                }
            }
            i += 1;
        }
        if relinked > 0 {
            self.save_notes.push(format!(
                "Pointed {relinked} child entit{} in other map files at their LOD parents' new places",
                if relinked == 1 { "y" } else { "ies" }
            ));
        }

        // Parent files, written only when a child count in them changes.
        let first_parent = out.len();
        for id in lost {
            let Some(p) = (!parents.is_empty())
                .then(|| Self::parent_of(assets, parents, id))
                .flatten()
                .filter(|&p| out.iter().all(|m| m.id != p))
            else {
                continue;
            };
            let Some(file) = assets.ymap_file(p) else { continue };
            let own = own_path(assets, file);
            // A project's own file as earlier saves left it, the game's from the archives.
            let bytes = match &own {
                Some(path) => std::fs::read(path).ok(),
                None => assets.fs.resource(file).map(|r| r.to_file(9)),
            };
            let Some(bytes) = bytes else { continue };
            let path = own.unwrap_or_else(|| dir.join(assets.fs.name(file).as_ref()));
            out.push(MapOut { id: p, path, bytes, remap: None });
        }
        let mut unchanged: Vec<u32> = Vec::new();

        let bounds = |a: u32| {
            assets
                .world
                .archetype(a)
                .map(|i| ArchetypeBounds { aabb: i.aabb, lod_dist: i.lod_dist })
        };
        let (mut flagged, mut extended, mut counted) = (0usize, 0usize, 0usize);
        let mut missing: Vec<u32> = Vec::new();
        for k in 0..out.len() {
            let id = out[k].id;
            let Ok(res) = athanor_formats::Resource::from_file(&out[k].bytes) else { continue };
            let (count, has_lod_lights) = match MapData::from_ymap(&res) {
                Some(m) => (m.entity_count(), m.lod_lights().array(8).1 > 0),
                None => continue,
            };
            // The lights' positions are in the parent distant lights file.
            let positions: Option<Vec<[f32; 3]>> = has_lod_lights
                .then(|| Self::parent_of(assets, parents, id))
                .flatten()
                .and_then(|p| match self.lights.get(&p) {
                    Some(v) => Some(v.iter().flatten().map(|l| l.position).collect()),
                    None => {
                        let r = Self::map_pages(assets, out, p)?;
                        let m = MapData::from_ymap(&r)?;
                        Some(
                            athanor_formats::map_write::read_lod_lights(&m, None)
                                .iter()
                                .map(|l| l.position)
                                .collect(),
                        )
                    }
                });
            // Child counts only where every child file is known.
            let kids: Option<Vec<u32>> = (!parents.is_empty()).then(|| {
                let mut n = vec![0u32; count];
                for kid in Self::children_of(assets, parents, id) {
                    if let Some(r) = Self::map_pages(assets, out, kid)
                        && let Some(m) = MapData::from_ymap(&r)
                    {
                        add_child_counts(&m, &mut n);
                    }
                }
                n
            });
            let inp = FixInputs {
                archetype: Some(&bounds),
                lod_light_positions: positions.as_deref(),
                child_counts: kids.as_deref(),
            };
            let done = finalize_ymap(res, &inp);
            if k >= first_parent && done.as_ref().is_none_or(|(_, r)| r.child_counts == 0) {
                unchanged.push(id);
                continue;
            }
            let Some((bytes, rep)) = done else { continue };
            let name = out[k].path.file_name().map(|n| n.to_string_lossy().into_owned());
            let name = name.unwrap_or_default();
            if let Some((a, b)) = rep.flags {
                log::info!("{name}: flags {a} -> {b}");
            }
            if let Some((a, b)) = rep.content_flags {
                log::info!("{name}: content flags {a} -> {b}");
            }
            flagged += (rep.flags.is_some() || rep.content_flags.is_some()) as usize;
            extended += rep.extents as usize;
            counted += rep.child_counts;
            for a in &rep.missing_archetypes {
                log::warn!("{name}: archetype {a:#010x} is in no loaded ytyp and will not show");
            }
            missing.extend(rep.missing_archetypes);
            if let Some(b) = bytes {
                out[k].bytes = b;
            }
        }
        out.retain(|m| !unchanged.contains(&m.id));
        if extended > 0 {
            self.save_notes.push(format!(
                "Recalculated extents of {extended} map file{}",
                if extended == 1 { "" } else { "s" }
            ));
        }
        if flagged > 0 {
            self.save_notes.push(format!(
                "Set flags of {flagged} map file{}",
                if flagged == 1 { "" } else { "s" }
            ));
        }
        if counted > 0 {
            self.save_notes.push(format!(
                "Corrected the child count of {counted} LOD entit{}",
                if counted == 1 { "y" } else { "ies" }
            ));
        }
        missing.sort_unstable();
        missing.dedup();
        if !missing.is_empty() {
            self.save_notes.push(format!(
                "{} archetype{} placed but defined in no loaded ytyp: add {} to the resource or the entities stay invisible (names in the log)",
                missing.len(),
                if missing.len() == 1 { " is" } else { "s are" },
                if missing.len() == 1 { "its ytyp" } else { "their ytyps" }
            ));
        }
    }

    /// Writes the editor's own map file, made from nothing, when it holds entities.
    fn save_new_map(
        &mut self,
        assets: &Assets,
        dir: &Path,
    ) -> std::io::Result<Option<(PathBuf, Vec<u8>)>> {
        let Some(y) = self.new_ymap else { return Ok(None) };
        let added: Vec<EntityFields> = self
            .edits
            .get(&y)
            .into_iter()
            .flatten()
            .filter(|(i, _)| !self.deleted.contains(&(y, **i)))
            .map(|(_, f)| *f)
            .collect();
        if added.is_empty() {
            return Ok(None);
        }
        let ch = YmapChanges { added, ..Default::default() };
        if !self.ensure_schema(assets, &Self::needed(&ch)) {
            return Err(std::io::Error::other(
                "no game map file holds the structure infos a new map file needs",
            ));
        }
        let stem = self.new_map_name.clone().unwrap_or_else(|| "new_map".into());
        let header = athanor_formats::map_write::NewMap {
            name: athanor_crypto::hash::joaat(stem.as_bytes()),
            ..Default::default()
        };
        let bytes = athanor_formats::map_write::write_ymap(None, &self.schema, &ch, header)
            .ok_or_else(|| std::io::Error::other("the new map file could not be written"))?;
        Ok(Some((dir.join(format!("{stem}.ymap")), bytes)))
    }

    /// Whether a map file's grass changed.
    fn dirty_grass(&self, ymap: u32) -> bool {
        self.grass_changed.contains(&ymap)
    }

    /// Fills in a map file's item edits, removals and additions; `counts` are how many car
    /// generators, time cycle modifiers and box occluders the file holds.
    fn item_changes(&self, ymap: u32, counts: [usize; 3], ch: &mut YmapChanges) {
        use crate::items::{ItemData, ItemKind as K};
        let count_of = |k: u8| match k {
            k if k == K::CarGenerator as u8 => counts[0],
            k if k == K::TimeCycleModifier as u8 => counts[1],
            _ => counts[2],
        };
        let lo = (ymap, 0u8, 0u32);
        let hi = (ymap, u8::MAX, u32::MAX);
        for (&(_, k, i), data) in self.items.range(lo..=hi) {
            if self.items_deleted.contains(&(ymap, k, i)) {
                continue;
            }
            let i = i as usize;
            let old = i < count_of(k);
            match *data {
                ItemData::CarGenerator(f) if old => ch.car_gen_edits.push((i, f)),
                ItemData::CarGenerator(f) => ch.car_gen_added.push(f),
                ItemData::TimeCycleModifier(t) if old => ch.tcm_edits.push((i, t)),
                ItemData::TimeCycleModifier(t) => ch.tcm_added.push(t),
                ItemData::Occlusion(b) if old => ch.box_edits.push((i, b)),
                ItemData::Occlusion(b) => ch.box_added.push(b),
                _ => {}
            }
        }
        for &(_, k, i) in self.items_deleted.range(lo..=hi) {
            let i = i as usize;
            if i >= count_of(k) {
                continue;
            }
            match k {
                k if k == K::CarGenerator as u8 => ch.car_gen_deleted.push(i),
                k if k == K::TimeCycleModifier as u8 => ch.tcm_deleted.push(i),
                k if k == K::Occlusion as u8 => ch.box_deleted.push(i),
                _ => {}
            }
        }
    }
}

/// The list of water quads of a kind.
fn water_list(
    w: &mut crate::water::Water,
    kind: crate::items::ItemKind,
) -> Option<&mut Vec<crate::water::WaterQuad>> {
    use crate::items::ItemKind as K;
    match kind {
        K::WaterQuad => Some(&mut w.quads),
        K::WaterCalming => Some(&mut w.calming),
        K::WaterWave => Some(&mut w.waves),
        _ => None,
    }
}

/// Where a project's loose file is on disk, to save it back over itself as CodeWalker saves a
/// project's files; none for the game's own files, which are saved into the project folder.
fn own_path(assets: &Assets, file: athanor_game::FileRef) -> Option<PathBuf> {
    if !file.is_loose() {
        return None;
    }
    let p = assets.fs.path(file);
    (!p.is_empty()).then(|| PathBuf::from(p))
}

/// A map file name as the editor keeps it: trimmed, lowercase, without `.ymap`; `None` when
/// nothing is left.
pub fn map_stem(name: &str) -> Option<String> {
    let stem = name.trim().trim_end_matches(".ymap").trim();
    (!stem.is_empty()).then(|| stem.to_ascii_lowercase())
}
