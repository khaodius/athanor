//! Picking by what is on screen: a ray against the drawn models' own triangles. Archetype boxes
//! alone never pick a building's LOD shell, whose box holds the camera and every smaller thing
//! around it.

use std::sync::{Arc, Mutex};

use crate::assets::Assets;
use crate::collision::TriTree;
use crate::math::Vec3;
use crate::ramcache::{Entry, model_key};
use crate::stream::{DrawItem, EntityRef, Streamer, ray_box};

/// Triangles kept in trees, about 200 MB; past it all go and those under the mouse come back.
const MAX_TRIANGLES: usize = 4 << 20;
/// Up to this bounding radius (metres) a prop is still picked by its box, so thin ones (wires,
/// railings, handles) need no exact aim.
const SMALL: f32 = 1.5;
/// Surfaces this close along the ray count as one, and the smaller entity's is taken: a decal
/// or poster over its wall.
const TIE: f32 = 0.01;
/// How far a model may reach past its archetype's box, which custom maps often have wrong.
const BOX_PAD: f32 = 0.5;

enum State {
    Building,
    /// `None` for a model that cannot be read.
    Ready(Option<Arc<TriTree>>),
}

#[derive(Default)]
struct Inner {
    trees: athanor_game::HashMap<u32, State>,
    triangles: usize,
    /// The model cache's generation the trees were made in: they go when the files change.
    generation: u64,
}

/// Models' triangles in their own space, by archetype, made when first under the mouse.
#[derive(Clone, Default)]
pub struct PickMeshes(Arc<Mutex<Inner>>);

impl PickMeshes {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn put(&self, archetype: u32, tree: Option<Arc<TriTree>>, generation: u64) {
        let mut g = self.lock();
        if g.generation != generation {
            return;
        }
        if g.triangles > MAX_TRIANGLES {
            g.trees.retain(|_, s| matches!(s, State::Building));
            g.triangles = 0;
        }
        g.triangles += tree.as_ref().map_or(0, |t| t.len());
        g.trees.insert(archetype, State::Ready(tree));
    }

    /// A model's tree, made now with `wait`. Without it a missing one is made in the
    /// background and `Err` returned.
    fn get(&self, assets: &Assets, archetype: u32, wait: bool) -> Result<Option<Arc<TriTree>>, ()> {
        let generation = assets.ram.generation();
        {
            let mut g = self.lock();
            if g.generation != generation {
                *g = Inner { generation, ..Default::default() };
            }
            match g.trees.get(&archetype) {
                Some(State::Ready(t)) => return Ok(t.clone()),
                Some(State::Building) if !wait => return Err(()),
                _ => {}
            }
            if !wait {
                g.trees.insert(archetype, State::Building);
            }
        }
        if wait {
            let t = build(assets, archetype);
            self.put(archetype, t.clone(), generation);
            return Ok(t);
        }
        let (me, a) = (self.clone(), assets.clone());
        crate::stream::pool().spawn(move || {
            let t = build(&a, archetype);
            me.put(archetype, t, generation);
        });
        Err(())
    }
}

/// The triangles the renderer draws up close, from the model kept in memory when it is there.
fn build(assets: &Assets, archetype: u32) -> Option<Arc<TriTree>> {
    let all = assets.all_lods.load(std::sync::atomic::Ordering::Relaxed);
    let m = match assets.ram.get(model_key(archetype, all)) {
        Some(Entry::Model(m)) => m?,
        _ => Arc::new(assets.load_model(archetype, all)?),
    };
    let mesh = m.mesh_for(0.)?;
    let mut tris = Vec::with_capacity(mesh.indices.len() / 3);
    for p in &mesh.parts {
        let (a, n) = (p.first_index as usize, p.index_count as usize);
        let Some(ix) = mesh.indices.get(a..a + n) else { continue };
        for t in ix.as_chunks::<3>().0.iter() {
            let v = |k: usize| {
                mesh.vertices
                    .get(p.base_vertex as usize + t[k] as usize)
                    .map(|v| Vec3::from_array(v.position))
            };
            if let (Some(a), Some(b), Some(c)) = (v(0), v(1), v(2)) {
                tris.push([a, b, c]);
            }
        }
    }
    Some(Arc::new(TriTree::new(tris)))
}

/// A surface under the ray: the distance and its entity's radius.
type Hit = (EntityRef, f32, f32);

/// Whether a surface at `t` of an entity of radius `r` is taken over the one held.
#[inline]
fn nearer(t: f32, r: f32, best: Option<Hit>) -> bool {
    best.is_none_or(|(_, bt, br)| t < bt - TIE || (t < bt + TIE && r < br))
}

/// The surface, unless the box pick is a small prop in front of it.
fn choose(surface: Option<Hit>, boxed: Option<Hit>) -> Option<(EntityRef, f32)> {
    match (surface, boxed) {
        (Some(s), Some(b)) if b.2 <= SMALL && b.1 > 0. && b.1 < s.1 => Some((b.0, b.1)),
        (Some(s), _) => Some((s.0, s.1)),
        (None, b) => b.map(|b| (b.0, b.1)),
    }
}

impl Streamer {
    /// The drawn entity whose surface a ray meets first, and whether models are still being
    /// read for it (never with `wait`, which reads them now).
    fn pick_surface(
        &self,
        drawn: &[DrawItem],
        origin: Vec3,
        dir: Vec3,
        wait: bool,
    ) -> (Option<Hit>, bool) {
        let mut near: Vec<(f32, EntityRef, u32, Vec3, Vec3)> = Vec::new();
        let mut last = None;
        for it in drawn {
            if last == Some(it.entity) {
                continue;
            }
            last = Some(it.entity);
            let Some(e) = self.entity(it.entity) else { continue };
            let oc = e.centre - origin;
            let t = oc.dot(dir);
            let reach = e.radius + BOX_PAD;
            if (t < 0. && oc.length() > reach) || oc.dot(oc) - t * t > reach * reach {
                continue;
            }
            let inv = e.transform.inverse_affine();
            let (o, d) = (inv.transform_point(origin), inv.transform_dir(dir));
            let pad = Vec3::splat(BOX_PAD);
            let Some(enter) = ray_box(o, d, e.local_min - pad, e.local_max + pad) else { continue };
            near.push((enter, it.entity, e.archetype, o, d));
        }
        // Nearest boxes first, so models behind a surface already met are not read.
        near.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut best: Option<Hit> = None;
        let mut pending = false;
        for (enter, r, archetype, o, d) in near {
            if best.is_some_and(|b| enter > b.1 + TIE) {
                break;
            }
            let tree = match self.pick_meshes.get(&self.assets, archetype, wait) {
                Ok(Some(t)) => t,
                Ok(None) => continue,
                Err(()) => {
                    pending = true;
                    continue;
                }
            };
            let limit = best.map_or(f32::MAX, |b| b.1 + TIE);
            if let Some((t, _)) = tree.ray(o, d, limit) {
                let radius = self.entity(r).map_or(0., |e| e.radius);
                if nearer(t, radius, best) {
                    best = Some((r, t, radius));
                }
            }
        }
        (best, pending)
    }

    /// The drawn entity under a ray: the first surface met, small props by their boxes. True
    /// when models are still being read for the answer, which may then change.
    pub fn pick_drawn(
        &self,
        drawn: &[DrawItem],
        origin: Vec3,
        dir: Vec3,
        wait: bool,
    ) -> (Option<(EntityRef, f32)>, bool) {
        let boxed =
            self.pick(drawn, origin, dir).and_then(|(r, t)| Some((r, t, self.entity(r)?.radius)));
        let (surface, pending) = self.pick_surface(drawn, origin, dir, wait);
        (choose(surface, boxed), pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(index: u32) -> EntityRef {
        EntityRef { ymap: 0, index }
    }

    #[test]
    fn a_shell_around_the_camera_wins_over_the_ground_behind_it() {
        // The box pick takes the smaller ground; the shell's wall is what is on screen.
        let shell = Some((at(1), 4., 40.));
        assert_eq!(choose(shell, Some((at(2), 3., 25.))), Some((at(1), 4.)));
        // With no surface met, the box pick stands.
        assert_eq!(choose(None, Some((at(2), 3., 25.))), Some((at(2), 3.)));
    }

    #[test]
    fn small_props_in_front_are_picked_by_their_boxes() {
        let wall = Some((at(1), 4., 40.));
        assert_eq!(choose(wall, Some((at(2), 3., 0.4))), Some((at(2), 3.)));
        assert_eq!(choose(wall, Some((at(2), 5., 0.4))), Some((at(1), 4.)));
        // A box around the camera is not in front of anything.
        assert_eq!(choose(wall, Some((at(2), 0., 0.4))), Some((at(1), 4.)));
    }

    #[test]
    fn surfaces_in_one_place_go_to_the_smaller_entity() {
        let wall = Some((at(1), 4., 40.));
        assert!(nearer(4.005, 1., wall));
        assert!(!nearer(3.995, 50., wall));
        assert!(nearer(3.9, 50., wall));
        assert!(!nearer(4.1, 1., wall));
    }

    /// A streamer over an empty game folder.
    fn streamer(name: &str) -> Streamer {
        let dir = std::env::temp_dir().join(format!("athanor-pick-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("GTA5.exe"), []).unwrap();
        let keys = athanor_crypto::Keys {
            aes: [0; 32],
            ng_keys: vec![[0; 17 * 4]; 101].into_boxed_slice().try_into().unwrap(),
            ng_tables: vec![[[0; 256]; 16]; 17].into_boxed_slice().try_into().unwrap(),
            lut: [0; 256],
            awc: None,
            source: athanor_crypto::KeySource::Executable,
        };
        let fs = athanor_game::GameFs::open(&dir, keys, false).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        Streamer::new(Assets::new(Arc::new(fs), Arc::new(athanor_game::WorldIndex::default())))
    }

    /// An entity at the origin with a box of half size `half`.
    fn entity(
        archetype: u32,
        half: f32,
        lod_level: crate::LodLevel,
        parent_index: i32,
        num_children: u32,
    ) -> crate::assets::EntityInst {
        crate::assets::EntityInst {
            archetype,
            transform: crate::Mat4::IDENTITY,
            centre: Vec3::ZERO,
            radius: half * 1.8,
            lod_dist: 500.,
            child_lod_dist: 100.,
            num_children,
            lod_level,
            is_mlo: false,
            parent_index,
            flags: 0,
            guid: 0,
            fields: Default::default(),
            local_min: Vec3::splat(-half),
            local_max: Vec3::splat(half),
            hidden: false,
            timed: None,
            proxy: false,
            tint: 0,
        }
    }

    /// A model of one large wall across the view, `y` metres ahead of the origin.
    fn wall(s: &Streamer, archetype: u32, y: f32) {
        use crate::mesh::{Mesh, Vertex};
        let v = |x: f32, z: f32| Vertex { position: [x, y, z], ..Default::default() };
        let part = crate::mesh::Part { index_count: 3, ..Default::default() };
        let mesh = Mesh {
            vertices: vec![v(-90., -30.), v(90., -30.), v(0., 90.)],
            indices: vec![0, 1, 2],
            parts: vec![part],
        };
        let m = crate::assets::ModelData {
            archetype,
            lods: [Some(mesh), None, None, None],
            ..Default::default()
        };
        let g = s.assets.ram.generation();
        s.assets.ram.put(model_key(archetype, false), Entry::Model(Some(Arc::new(m))), 1, g);
    }

    fn drawn(s: &mut Streamer) -> Vec<DrawItem> {
        let cam = crate::Camera { position: Vec3::ZERO, pitch: 0., ..Default::default() };
        let mut out = Vec::new();
        s.update(&cam, &cam.frustum(1.), &mut out);
        out
    }

    #[test]
    fn a_shell_left_by_its_deleted_building_is_drawn_picked_and_removed() {
        use crate::LodLevel::*;
        let mut s = streamer("shell");
        let mut p = crate::edit::Project::default();
        // A LOD over one building, and ground whose smaller box starts ahead of the camera.
        let mut ground = entity(3, 40., OrphanHd, -1, 0);
        ground.local_min.y = 5.;
        let id = s.add_ymap(crate::assets::YmapData {
            entities: vec![entity(1, 60., Lod, -1, 1), entity(2, 50., Hd, 0, 0), ground],
            ..Default::default()
        });
        wall(&s, 1, 10.);
        wall(&s, 2, 11.);
        wall(&s, 3, 30.);
        let r = |index| EntityRef { ymap: id, index };
        let on = |s: &mut Streamer| {
            let mut v: Vec<u32> = drawn(s).iter().map(|i| i.entity.index).collect();
            v.sort_unstable();
            v
        };
        let ahead = Vec3::new(0., 1., 0.);
        assert_eq!(on(&mut s), [1, 2]);

        p.delete(&mut s, r(1));
        assert_eq!(on(&mut s), [0, 2]);
        let items = drawn(&mut s);
        // The boxes give the ground; the surface on screen is the shell's.
        assert_eq!(s.pick(&items, Vec3::ZERO, ahead).map(|h| h.0), Some(r(2)));
        let (hit, pending) = s.pick_drawn(&items, Vec3::ZERO, ahead, true);
        assert_eq!(hit.map(|h| h.0), Some(r(0)));
        assert!((hit.unwrap().1 - 10.).abs() < 1e-3 && !pending);
        // A click again goes on to the ground.
        assert_eq!(s.pick_all(&items, Vec3::ZERO, ahead, Some(r(0))), [r(0), r(2)]);

        p.delete(&mut s, r(0));
        assert_eq!(on(&mut s), [2]);
        p.undelete(&mut s, r(1));
        // Without its LOD the building stands on its own.
        assert_eq!(on(&mut s), [1, 2]);
        p.undelete(&mut s, r(0));
        assert_eq!(on(&mut s), [1, 2]);
        assert_eq!(p.structural_changes(), 0);
    }

    #[test]
    fn deleting_several_items_takes_the_ones_named() {
        use crate::items::{ItemKind as K, ItemRef};
        use crate::scenarios::{ChainNode, ScenarioPoint, ScenarioRegion};
        use athanor_formats::bounds::IDENTITY;
        use athanor_formats::ybn::{Node, Ybn};
        let mut s = streamer("items");
        let mut p = crate::edit::Project::default();
        let at = |x: usize| [x as f32, 0., 0.];
        let r = |kind, ymap, index| ItemRef { ymap, kind, index };
        s.trains = Some(Arc::new(vec![crate::trains::TrainTrack {
            nodes: (0..6).map(|i| (at(i), 0)).collect(),
            ..Default::default()
        }]));
        // Points at 0 to 4, chain nodes with the points at 1 and 3 and on their own at 8, 9.
        let mut g = ScenarioRegion::new("test");
        for i in 0..5 {
            g.add_point(ScenarioPoint::new(at(i)), false);
        }
        g.nodes =
            [1, 3, 8, 9].map(|i| ChainNode { position: at(i), ..Default::default() }).to_vec();
        s.scenarios = Some(Arc::new(vec![g]));
        // A collision file of four boxes.
        let boxed = || Node::new(athanor_formats::bounds::BoundType::Box).unwrap();
        let mut y = Ybn { root: boxed(), root_matrix: IDENTITY, place: IDENTITY };
        for i in 1..4 {
            let mut m = IDENTITY;
            m[12] = i as f32;
            y.add_part(boxed(), None, m).unwrap();
        }
        s.set_collision_model(77, Some(Arc::new(y)));

        let d = p.delete_items(
            &mut s,
            &[
                r(K::TrainTrack, 0, 1),
                r(K::Scenario, 0, 1),
                r(K::CollisionBound, 77, 1 << 16),
                r(K::TrainTrack, 0, 4),
                r(K::ScenarioNode, 0, 1),
                r(K::ScenarioNode, 0, 2),
                r(K::TrainTrack, 0, 2),
                r(K::CollisionBound, 77, 2 << 16),
                r(K::Scenario, 0, 4),
                r(K::Interior, 0, 0),
            ],
        );
        let x = |v: &[[f32; 3]]| v.iter().map(|p| p[0] as i32).collect::<Vec<_>>();
        let track: Vec<_> = s.trains.as_ref().unwrap()[0].nodes.iter().map(|n| n.0).collect();
        assert_eq!(x(&track), [0, 3, 5]);
        let g = &s.scenarios.as_ref().unwrap()[0];
        assert_eq!(x(&g.points.iter().map(|p| p.position).collect::<Vec<_>>()), [0, 2]);
        assert_eq!(x(&g.nodes.iter().map(|n| n.position).collect::<Vec<_>>()), [9]);
        assert_eq!((d.lasting, d.kept, d.collision.len()), (7, 1, 1));
        let left = |s: &mut Streamer| {
            let y = s.collision_ybn(77).unwrap();
            (0..y.part_count() as u16).map(|i| y.part(i).unwrap().1[12] as i32).collect::<Vec<_>>()
        };
        assert_eq!(left(&mut s), [0, 3]);
        // The file's change is one step back.
        p.restore_collision(&mut s, 77, d.collision[0].before);
        assert_eq!(left(&mut s), [0, 1, 2, 3]);
    }

    #[test]
    fn hovering_reads_models_in_the_background() {
        let mut s = streamer("hover");
        let id = s.add_ymap(crate::assets::YmapData {
            entities: vec![entity(1, 60., crate::LodLevel::OrphanHd, -1, 0)],
            ..Default::default()
        });
        wall(&s, 1, 10.);
        let items = drawn(&mut s);
        let ahead = Vec3::new(0., 1., 0.);
        assert!(s.pick_drawn(&items, Vec3::ZERO, ahead, false).1);
        let t = std::time::Instant::now();
        loop {
            let (hit, pending) = s.pick_drawn(&items, Vec3::ZERO, ahead, false);
            if !pending {
                assert_eq!(hit.map(|h| h.0), Some(EntityRef { ymap: id, index: 0 }));
                break;
            }
            assert!(t.elapsed().as_secs() < 10);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}
