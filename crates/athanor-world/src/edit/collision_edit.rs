//! Editing collision files part by part, as CodeWalker's collision editing does: bounds
//! placed, turned and scaled; polygons and vertices moved; materials and flags set; bounds and
//! polygons added and removed. The file is held whole while edited and written whole on save.

use std::sync::Arc;

use athanor_formats::bounds::BoundType;
use athanor_formats::ybn::{self, Node, Ybn, inverse, poly, poly_vertices};

use super::Project;
use crate::items::{ItemData, ItemKind, ItemRef};
use crate::math::Vec3;
use crate::stream::Streamer;

/// A change to a collision file's makeup.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CollisionOp {
    /// Removes a vertex (and the polygons on it), a polygon (and the vertices only it used),
    /// or a bound.
    Delete(ItemRef),
    /// Copies a polygon or bound, moved by the distance.
    Duplicate(ItemRef, [f32; 3]),
    /// Adds a polygon of a type (see [`ybn::poly`]) to the selected part's mesh, at a point.
    AddPoly(ItemRef, u8, [f32; 3]),
    /// Adds a bound of a type code beside the selected part (or to the file), at a point.
    AddBound(ItemRef, u8, [f32; 3]),
    /// Gives a polygon vertices of its own, so moving it does not stretch the polygons that
    /// shared them. Does not apply (`None`) when it shares none.
    Detach(ItemRef),
}

/// A change made: the file, its state before and after (for undo), and what to select.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CollisionDone {
    pub name: u32,
    pub before: u32,
    pub after: u32,
    pub select: Option<ItemRef>,
}

fn translation(p: [f32; 3]) -> [f32; 16] {
    let mut m = athanor_formats::bounds::IDENTITY;
    m[12..15].copy_from_slice(&p);
    m
}

impl Project {
    fn commit_collision(&mut self, streamer: &mut Streamer, name: u32, y: Ybn) {
        streamer.set_collision_model(name, Some(Arc::new(y)));
        self.collision_unsaved.insert(name);
    }

    /// Applies a part's fields from the panel or the widget.
    pub(super) fn set_collision_part(&mut self, streamer: &mut Streamer, data: ItemData) {
        match data {
            ItemData::CollisionBound {
                file,
                part,
                world,
                min,
                max,
                sphere_centre,
                radius,
                margin,
                material,
                flags,
                ..
            } => {
                let Some(cur) = streamer.collision_ybn(file) else { return };
                let mut y = (*cur).clone();
                let Some((n, w)) = y.part(part) else { return };
                let simple = n.geometry().is_none();
                let same = w == world
                    && n.material_bytes() == material
                    && n.margin() == margin
                    && (!simple
                        || (n.box_min() == min
                            && n.box_max() == max
                            && n.sphere_centre() == sphere_centre
                            && n.sphere_radius() == radius))
                    && y.part_flags(part) == flags;
                if same {
                    return;
                }
                if w != world {
                    y.set_part_world(part, world);
                }
                if let Some((f1, f2)) = flags {
                    y.set_part_flags(part, f1, f2);
                }
                let Some((n, _)) = y.part_mut(part) else { return };
                n.set_material_bytes(material);
                n.set_margin(margin);
                if simple {
                    n.set_box(min, max);
                    n.set_sphere(sphere_centre, radius);
                    n.set_box_centre([
                        (min[0] + max[0]) * 0.5,
                        (min[1] + max[1]) * 0.5,
                        (min[2] + max[2]) * 0.5,
                    ]);
                } else if let Some(g) = n.geometry_mut() {
                    // A mesh's box follows its polygons, and the margin changes it.
                    g.dirty = true;
                }
                self.commit_collision(streamer, file, y);
            }
            ItemData::CollisionPoly {
                file,
                part,
                poly,
                count,
                verts,
                vertex_ids,
                radius,
                material,
                ..
            } => {
                let Some(cur) = streamer.collision_ybn(file) else { return };
                let mut y = (*cur).clone();
                let Some((n, _)) = y.part(part) else { return };
                let Some(raw) = n.geometry().and_then(|g| g.polys.get(poly as usize)) else {
                    return;
                };
                let (vi, c) = poly_vertices(raw);
                if c != count as usize || (0..c).any(|k| vi[k] != vertex_ids[k] as usize) {
                    return;
                }
                let moves: Vec<(usize, [f32; 3])> = (0..c).map(|k| (vi[k], verts[k])).collect();
                y.set_vertices_world(part, &moves);
                if let Some((n, _)) = y.part_mut(part)
                    && let Some(g) = n.geometry_mut()
                {
                    g.set_radius(poly as usize, radius);
                    if let Some(m) = g.mats.get_mut(poly as usize) {
                        *m = material;
                    }
                }
                self.commit_collision(streamer, file, y);
            }
            ItemData::CollisionVertex { file, part, vertex, position } => {
                let Some(cur) = streamer.collision_ybn(file) else { return };
                let mut y = (*cur).clone();
                if y.vertex_world(part, vertex as usize) == Some(position) {
                    return;
                }
                y.set_vertices_world(part, &[(vertex as usize, position)]);
                self.commit_collision(streamer, file, y);
            }
            _ => {}
        }
    }

    /// Moves a whole collision file being edited.
    pub(super) fn move_collision_model(
        &mut self,
        streamer: &mut Streamer,
        name: u32,
        d: Vec3,
    ) -> bool {
        let Some(cur) = streamer.collision_model(name) else { return false };
        let mut y = (*cur).clone();
        y.translate(d.to_array());
        self.commit_collision(streamer, name, y);
        true
    }

    fn snapshot(&mut self, y: Arc<Ybn>) -> u32 {
        self.collision_history.push(y);
        (self.collision_history.len() - 1) as u32
    }

    /// Records a collision file as it is now, for undo: the state to go back or forward to.
    pub fn collision_state(&mut self, streamer: &mut Streamer, name: u32) -> Option<u32> {
        let y = streamer.collision_ybn(name)?;
        Some(self.snapshot(y))
    }

    /// Puts a collision file back to a state an earlier change recorded.
    pub fn restore_collision(&mut self, streamer: &mut Streamer, name: u32, state: u32) {
        if let Some(y) = self.collision_history.get(state as usize).cloned() {
            streamer.set_collision_model(name, Some(y));
            self.collision_unsaved.insert(name);
        }
    }

    /// Removes several parts of one collision file as one change: vertices and polygons from
    /// their meshes, then whole bounds. Returns the change, if any part went, and how many
    /// stayed (the file's only bound, or parts no longer there).
    pub fn delete_collision_parts(
        &mut self,
        streamer: &mut Streamer,
        name: u32,
        parts: &[ItemRef],
    ) -> (Option<CollisionDone>, usize) {
        let Some(before) = streamer.collision_ybn(name) else { return (None, parts.len()) };
        let mut y = (*before).clone();
        let mut meshes: std::collections::BTreeMap<u16, (Vec<usize>, Vec<usize>)> =
            Default::default();
        let mut bounds: Vec<u16> = Vec::new();
        for r in parts {
            let (part, sub) = ((r.index >> 16) as u16, (r.index & 0xFFFF) as usize);
            match r.kind {
                ItemKind::CollisionPoly => meshes.entry(part).or_default().0.push(sub),
                ItemKind::CollisionVertex => meshes.entry(part).or_default().1.push(sub),
                ItemKind::CollisionBound => bounds.push(part),
                _ => {}
            }
        }
        let mut gone = 0;
        for (part, (polys, verts)) in meshes {
            if let Some(g) = y.part_mut(part).and_then(|(n, _)| n.geometry_mut())
                && g.delete_many(&polys, &verts)
            {
                gone += polys.len() + verts.len();
            }
        }
        // Last part first: the numbers before it stay as they are.
        bounds.sort_unstable();
        gone += bounds.iter().rev().filter(|&&p| y.delete_part(p)).count();
        let kept = parts.len().saturating_sub(gone);
        if gone == 0 {
            return (None, kept);
        }
        let before = self.snapshot(before);
        let y = Arc::new(y);
        let after = self.snapshot(y.clone());
        self.collision_unsaved.insert(name);
        streamer.set_collision_model(name, Some(y));
        (Some(CollisionDone { name, before, after, select: None }), kept)
    }

    /// Adds, copies or removes a part of a collision file. `None` when the part is gone or
    /// the change does not apply to it (a polygon into a bound that is no mesh, the file's
    /// only bound removed).
    pub fn collision_op(
        &mut self,
        streamer: &mut Streamer,
        op: CollisionOp,
    ) -> Option<CollisionDone> {
        let r = match op {
            CollisionOp::Delete(r)
            | CollisionOp::Duplicate(r, _)
            | CollisionOp::AddPoly(r, ..)
            | CollisionOp::AddBound(r, ..)
            | CollisionOp::Detach(r) => r,
        };
        let name = r.ymap;
        let before = streamer.collision_ybn(name)?;
        let mut y = (*before).clone();
        let part = (r.index >> 16) as u16;
        let sub = (r.index & 0xFFFF) as usize;
        let is_part = r.kind.is_collision_part();
        let at = |kind: ItemKind, index: u32| Some(ItemRef { ymap: name, kind, index });
        let select = match op {
            CollisionOp::Delete(_) => {
                match r.kind {
                    ItemKind::CollisionVertex => {
                        y.part_mut(part)?.0.geometry_mut()?.delete_vertex(sub).then_some(())?
                    }
                    ItemKind::CollisionPoly => {
                        y.part_mut(part)?.0.geometry_mut()?.delete_poly(sub).then_some(())?
                    }
                    ItemKind::CollisionBound => y.delete_part(part).then_some(())?,
                    _ => return None,
                }
                None
            }
            CollisionOp::Duplicate(_, by) => match r.kind {
                ItemKind::CollisionPoly => {
                    let (n, w) = y.part(part)?;
                    let g = n.geometry()?;
                    let raw = *g.polys.get(sub)?;
                    let (vi, c) = poly_vertices(&raw);
                    let inv = inverse(&w);
                    let local: Vec<[f32; 3]> = (0..c)
                        .map(|k| {
                            let p = ybn::apply(&w, g.verts[vi[k]]);
                            ybn::apply(&inv, [p[0] + by[0], p[1] + by[1], p[2] + by[2]])
                        })
                        .collect();
                    let mat = g.mats.get(sub).copied().unwrap_or_default();
                    let radius = ybn::poly_radius(&raw).unwrap_or(0.);
                    let g = y.part_mut(part)?.0.geometry_mut()?;
                    let i = g.add_poly(raw[0] & 7, &local, radius, mat);
                    at(ItemKind::CollisionPoly, (part as u32) << 16 | i as u32)
                }
                ItemKind::CollisionBound => {
                    let (n, mut w) = y.part(part).map(|(n, w)| (n.clone(), w))?;
                    for k in 0..3 {
                        w[12 + k] += by[k];
                    }
                    let id = y.add_part(n, Some(part), w)?;
                    at(ItemKind::CollisionBound, (id as u32) << 16)
                }
                _ => return None,
            },
            CollisionOp::AddPoly(_, ty, p) => {
                // Into the selected part's mesh, else the file's first mesh.
                let mut target = is_part
                    .then_some(part)
                    .filter(|&id| y.part(id).is_some_and(|(n, _)| n.geometry().is_some()));
                if target.is_none() {
                    let mut first = None;
                    y.for_each_part(|id, n, _| {
                        if first.is_none() && n.geometry().is_some() {
                            first = Some(id);
                        }
                    });
                    target = first;
                }
                let target = target?;
                let (n, w) = y.part(target)?;
                let g = n.geometry()?;
                let mat = match r.kind {
                    ItemKind::CollisionPoly if target == part => g.mats.get(sub).copied(),
                    _ => None,
                }
                .or_else(|| g.mats.first().copied())
                .unwrap_or_default();
                // CodeWalker's new polygons: a metre triangle, unit sphere, two-metre capsule
                // and cylinder along x, and a two-metre box.
                let (x, yv, z) = ([1., 0., 0.], [0., 1., 0.], [0., 0., 1.]);
                let o = |a: [f32; 3], s: [f32; 3]| [a[0] + s[0], a[1] + s[1], a[2] + s[2]];
                let neg = |a: [f32; 3]| [-a[0], -a[1], -a[2]];
                let world: Vec<[f32; 3]> = match ty {
                    poly::TRIANGLE => vec![p, o(p, x), o(p, yv)],
                    poly::SPHERE => vec![p],
                    poly::CAPSULE | poly::CYLINDER => vec![o(p, neg(x)), o(p, x)],
                    poly::BOX => vec![
                        o(o(o(p, neg(x)), yv), neg(z)),
                        o(o(o(p, neg(x)), neg(yv)), z),
                        o(o(o(p, x), yv), z),
                        o(o(o(p, x), neg(yv)), neg(z)),
                    ],
                    _ => return None,
                };
                let inv = inverse(&w);
                let local: Vec<[f32; 3]> = world.iter().map(|&v| ybn::apply(&inv, v)).collect();
                let g = y.part_mut(target)?.0.geometry_mut()?;
                let i = g.add_poly(ty, &local, 1., mat);
                at(ItemKind::CollisionPoly, (target as u32) << 16 | i as u32)
            }
            CollisionOp::Detach(_) => {
                if r.kind != ItemKind::CollisionPoly {
                    return None;
                }
                y.part_mut(part)?.0.geometry_mut()?.detach_poly(sub).then_some(())?;
                Some(r)
            }
            CollisionOp::AddBound(_, code, p) => {
                let node = Node::new(BoundType::from_code(code))?;
                let near = is_part.then_some(part);
                let id = y.add_part(node, near, translation(p))?;
                at(ItemKind::CollisionBound, (id as u32) << 16)
            }
        };
        let before = self.snapshot(before);
        let y = Arc::new(y);
        let after = self.snapshot(y.clone());
        streamer.set_collision_model(name, Some(y));
        self.collision_unsaved.insert(name);
        Some(CollisionDone { name, before, after, select })
    }
}
