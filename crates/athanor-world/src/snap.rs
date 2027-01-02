//! What a dragged selection can stand on besides the map's collision files: the collision that
//! placed models carry (props, the floors of many custom interiors) and interiors' own files.
//! It is read whether or not the collision view is on.

use std::sync::Arc;

use athanor_formats::map::LodLevel;

use crate::assets::Assets;
use crate::collision::{NO_EMBEDDED_COLLISION, TriTree, collision_mesh, embedded_mesh};
use crate::gizmo::LineVertex;
use crate::math::Vec3;
use crate::stream::{EntityRef, Streamer};

/// Trees kept before all go and those in use are read again.
const MAX_TREES: usize = 512;
/// How far sideways (metres) an interior reaches past its archetype's sphere, which most custom
/// ones leave at zero.
const INTERIOR_REACH: f32 = 150.;

/// Placed models' collision in their own space, by archetype; `None` for those without any.
#[derive(Default)]
pub struct SolidTrees(athanor_game::HashMap<u32, Option<Arc<TriTree>>>);

impl SolidTrees {
    /// Forgets what was read, after the project's files changed.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    fn tree(&mut self, a: &Assets, archetype: u32, interior: bool) -> Option<Arc<TriTree>> {
        if let Some(t) = self.0.get(&archetype) {
            return t.clone();
        }
        let mesh = if interior {
            a.fs.find(archetype, athanor_game::FileKind::Ybn)
                .and_then(|f| a.fs.resource(f))
                .map(|r| collision_mesh(&r))
        } else {
            a.world.archetype(archetype).and_then(|i| embedded_mesh(&a.fs, i))
        };
        let tree = mesh.filter(|m| !m.is_empty()).map(|m| Arc::new(tree_of(&m)));
        if self.0.len() >= MAX_TREES {
            self.0.clear();
        }
        self.0.insert(archetype, tree.clone());
        tree
    }
}

fn tree_of(mesh: &[LineVertex]) -> TriTree {
    let v = |x: &LineVertex| Vec3::from_array(x.position);
    TriTree::new(mesh.as_chunks::<3>().0.iter().map(|t| [v(&t[0]), v(&t[1]), v(&t[2])]).collect())
}

/// A placed model's collision that a vertical line may cross.
pub struct Solid {
    tree: Arc<TriTree>,
    inverse: crate::Mat4,
}

impl Solid {
    /// The first surface straight below `from` within `max`: how far down it is.
    pub fn below(&self, from: Vec3, max: f32) -> Option<f32> {
        let d = self.inverse.transform_dir(Vec3::new(0., 0., -1.));
        self.tree.ray(self.inverse.transform_point(from), d, max).map(|h| h.0)
    }
}

impl Streamer {
    /// The placed models' collision above and below a point, without the entities in `skip`
    /// (what is being moved, and everything inside a moved interior).
    pub fn solids_at(&self, trees: &mut SolidTrees, at: Vec3, skip: &[EntityRef]) -> Vec<Solid> {
        let mut out = Vec::new();
        self.each_loaded(|r, e| {
            let reach = e.radius + if e.is_mlo { INTERIOR_REACH } else { 0. };
            let (dx, dy) = (e.centre.x - at.x, e.centre.y - at.y);
            if dx * dx + dy * dy > reach * reach
                || e.hidden
                || skip.contains(&r)
                || skip.contains(&r.instance())
            {
                return;
            }
            let solid = if e.is_mlo {
                // An edited one is hit through its edit, with the map's collision files.
                self.collision_model(e.archetype).is_none()
            } else {
                e.flags & NO_EMBEDDED_COLLISION == 0
                    && matches!(e.lod_level, LodLevel::Hd | LodLevel::OrphanHd)
            };
            if solid && let Some(tree) = trees.tree(&self.assets, e.archetype, e.is_mlo) {
                out.push(Solid { tree, inverse: e.transform.inverse_affine() });
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turned_and_scaled_table_is_hit_at_its_top() {
        let v = |x: f32, y: f32| LineVertex { position: [x, y, 1.], colour: 0 };
        let top = [v(-1., -1.), v(1., -1.), v(1., 1.), v(-1., -1.), v(1., 1.), v(-1., 1.)];
        let place = crate::Mat4::from_trs(
            Vec3::new(10., 20., 5.),
            crate::gizmo::qaxis_angle(Vec3::new(0., 0., 1.), 0.7),
            Vec3::new(2., 2., 2.),
        );
        let s = Solid { tree: Arc::new(tree_of(&top)), inverse: place.inverse_affine() };
        // The top is at 5 + 2 * 1.
        let h = s.below(Vec3::new(10.5, 20.3, 10.), 100.).expect("on the table");
        assert!((h - 3.).abs() < 1e-3, "{h}");
        assert!(s.below(Vec3::new(10.5, 20.3, 10.), 2.).is_none());
        assert!(s.below(Vec3::new(10.5, 20.3, 6.), 100.).is_none());
        assert!(s.below(Vec3::new(14., 20., 10.), 100.).is_none());
    }
}
