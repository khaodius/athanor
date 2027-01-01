//! Nav mesh and scenario editing, as CodeWalker's project window does it: nav mesh polygons,
//! points and portals moved, set, added and removed, cells written whole; scenario points,
//! chain nodes and edges, clusters and regions set, added and removed, regions written whole.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use athanor_formats::navmesh::{self as nav, NavMesh, NavPoint, NavPortal};

use super::{Project, own_path};
use crate::assets::Assets;
use crate::items::{ItemData, ItemKind, ItemRef};
use crate::math::Vec3;
use crate::scenarios::{ScenarioPoint, ScenarioRegion, ScenarioTypes};
use crate::stream::Streamer;

/// The file a new scenario region is saved as, when no region holds a new point.
const NEW_REGION: &str = "athanor_scenarios.ymt";

fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn near(a: [f32; 3], b: [f32; 3]) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() < 1e-4)
}

/// The cell holding a position.
fn cell_of(p: [f32; 3]) -> u32 {
    let (x, y) = nav::cell_at(p[0], p[1]);
    nav::area_of(x, y)
}

/// A quad grown from the side of polygon `c` (anticlockwise corners) nearest `to`, straight
/// out from it as far as `to` lies (2 m when `to` is on the side), its corners anticlockwise.
fn extrude_corners(c: &[[f32; 3]], to: [f32; 3]) -> Option<[[f32; 3]; 4]> {
    let n = c.len();
    if n < 3 {
        return None;
    }
    let mid = |k: usize| {
        let (a, b) = (c[k], c[(k + 1) % n]);
        [(a[0] + b[0]) / 2., (a[1] + b[1]) / 2., (a[2] + b[2]) / 2.]
    };
    let d2 = |q: [f32; 3]| (q[0] - to[0]).powi(2) + (q[1] - to[1]).powi(2);
    let k = (0..n).min_by(|&x, &y| d2(mid(x)).total_cmp(&d2(mid(y))))?;
    let (a, b) = (c[k], c[(k + 1) % n]);
    let m0 = mid(k);
    // Outward from an anticlockwise polygon is to the side's right.
    let (sx, sy) = (b[0] - a[0], b[1] - a[1]);
    let len = (sx * sx + sy * sy).sqrt().max(1e-3);
    let (nx, ny) = (sy / len, -sx / len);
    let dist = (to[0] - m0[0]) * nx + (to[1] - m0[1]) * ny;
    let dist = if dist.abs() < 0.25 { 2. } else { dist };
    let off = [nx * dist, ny * dist, to[2] - m0[2]];
    // The shared side runs the other way in the new polygon, so both stay anticlockwise.
    Some([b, a, add3(a, off), add3(b, off)])
}

impl Project {
    /// The nav mesh of a cell as edited, as loaded, or read from its file; `None` when the
    /// cell has no file and `create` is false.
    fn nav_mesh_of(&self, streamer: &Streamer, area: u32, create: bool) -> Option<NavMesh> {
        if let Some(m) = self.navmeshes.get(&area) {
            return Some(m.clone());
        }
        if let Some(m) = streamer.navmesh(area) {
            return Some((*m).clone());
        }
        let fs = &streamer.assets.fs;
        if let Some(res) = fs.find_name(&nav::file_name(area)).and_then(|f| fs.resource(f)) {
            return Some(NavMesh::from_ynv(&res));
        }
        create.then(|| NavMesh::new(area, false))
    }

    /// Runs `f` over a cell's nav mesh and shows the result.
    fn nav_edit<R>(
        &mut self,
        streamer: &mut Streamer,
        area: u32,
        create: bool,
        f: impl FnOnce(&mut NavMesh) -> R,
    ) -> Option<R> {
        let mut m = self.nav_mesh_of(streamer, area, create)?;
        let r = f(&mut m);
        streamer.set_navmesh(area, m.clone());
        self.navmeshes.insert(area, m);
        self.navmeshes_unsaved = true;
        Some(r)
    }

    /// Sets a nav mesh polygon's flags and moves it to its centre, or sets a point's or
    /// portal's fields, and redraws the cell.
    pub fn set_nav_item(&mut self, streamer: &mut Streamer, r: ItemRef, data: ItemData) {
        let i = r.index as usize;
        self.nav_edit(streamer, r.ymap, false, |m| match data {
            ItemData::NavPoly { poly, centre, .. } if i < m.polys.len() => {
                let p = &mut m.polys[i];
                // The portal link bits are the writer's; the part and the rest are the user's.
                let links = p.part_flags & !0xFFF;
                (p.flags0, p.flags1, p.flags2) = (poly.flags0, poly.flags1, poly.flags2);
                p.part_flags = (poly.part_flags & 0xFFF) | links;
                if let Some(c) = m.poly_centre(i) {
                    let d = sub3(centre, c);
                    if d.iter().any(|x| x.abs() > 1e-4) {
                        m.move_poly(i, d);
                    }
                }
            }
            ItemData::NavPoint { point, .. } if i < m.points.len() => m.points[i] = point,
            ItemData::NavPortal { portal, .. } if i < m.portals.len() => m.portals[i] = portal,
            _ => {}
        });
    }

    /// Removes a nav mesh polygon, point or portal. A polygon's removal renumbers the sides of
    /// the cells around that lead into its cell.
    pub(super) fn delete_nav_item(&mut self, streamer: &mut Streamer, r: ItemRef) {
        let (area, i) = (r.ymap, r.index as usize);
        match r.kind {
            ItemKind::NavMesh => {
                let Some(Some(map)) = self.nav_edit(streamer, area, false, |m| m.remove_poly(i))
                else {
                    return;
                };
                let (x, y) = ((area % 100) as i32, (area / 100) as i32);
                for (dx, dy) in
                    [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)]
                {
                    let (nx, ny) = (x + dx, y + dy);
                    if !(0..nav::CELL_COUNT).contains(&nx) || !(0..nav::CELL_COUNT).contains(&ny) {
                        continue;
                    }
                    let n = nav::area_of(nx as u32, ny as u32);
                    let Some(m) = self.nav_mesh_of(streamer, n, false) else { continue };
                    let a = area as u16;
                    if m.edges.iter().any(|e| e.area.contains(&a)) {
                        self.nav_edit(streamer, n, false, |m| m.renumber_links(area, &map));
                    }
                }
            }
            ItemKind::NavPoint => {
                self.nav_edit(streamer, area, false, |m| m.remove_point(i));
            }
            ItemKind::NavPortal => {
                self.nav_edit(streamer, area, false, |m| m.remove_portal(i));
            }
            _ => {}
        }
    }

    /// Adds a nav mesh item at a position: a point or portal like the selected one; a polygon
    /// grown from the selected polygon's side nearest the position out to it, or else a 2 m
    /// square. New cells are made where none exist.
    pub fn add_nav_item(
        &mut self,
        streamer: &mut Streamer,
        kind: ItemKind,
        position: Vec3,
        selected: Option<ItemData>,
    ) -> Option<ItemRef> {
        let p = position.to_array();
        match kind {
            ItemKind::NavPoint => {
                let like = match selected {
                    Some(ItemData::NavPoint { point, .. }) => point,
                    _ => NavPoint::default(),
                };
                let area = cell_of(p);
                let index = self.nav_edit(streamer, area, true, |m| {
                    m.points.push(NavPoint { position: p, ..like });
                    m.update_content_flags();
                    m.points.len() - 1
                })?;
                Some(ItemRef { ymap: area, kind, index: index as u32 })
            }
            ItemKind::NavPortal => {
                let like = match selected {
                    Some(ItemData::NavPortal { portal, .. }) => portal,
                    _ => NavPortal { kind: 1, ..Default::default() },
                };
                let area = cell_of(p);
                let d = sub3(like.to, like.from);
                let d = if d.iter().all(|x| x.abs() < 0.01) { [2., 0., 0.] } else { d };
                let index = self.nav_edit(streamer, area, true, |m| {
                    let (from, to) = (p, add3(p, d));
                    let poly = |m: &NavMesh, at| m.poly_at(at).unwrap_or(0) as u16;
                    let (pf, pt) = (poly(m, from), poly(m, to));
                    let a = area & 0x3FFF;
                    m.portals.push(NavPortal {
                        from,
                        to,
                        poly_from: pf,
                        poly_to: pt,
                        area_flags: a | (a << 14) | (like.area_flags & 0xF000_0000),
                        ..like
                    });
                    m.update_content_flags();
                    m.portals.len() - 1
                })?;
                Some(ItemRef { ymap: area, kind, index: index as u32 })
            }
            ItemKind::NavMesh => {
                if let Some(ItemData::NavPoly { area, index, poly, .. }) = selected
                    && let Some(i) = self.extrude_nav_poly(streamer, area, index, poly, p)
                {
                    return Some(ItemRef { ymap: area, kind, index: i as u32 });
                }
                let area = cell_of(p);
                let s = 1.;
                let corners = [
                    [p[0] - s, p[1] - s, p[2]],
                    [p[0] + s, p[1] - s, p[2]],
                    [p[0] + s, p[1] + s, p[2]],
                    [p[0] - s, p[1] + s, p[2]],
                ];
                let like = match selected {
                    Some(ItemData::NavPoly { poly, .. }) => Some(poly),
                    _ => None,
                };
                let i = self.nav_edit(streamer, area, true, |m| {
                    let i = m.add_poly(&corners, like);
                    m.update_content_flags();
                    i
                })??;
                Some(ItemRef { ymap: area, kind, index: i as u32 })
            }
            _ => None,
        }
    }

    /// A quad grown from polygon `index`'s side nearest `to` out to it, linked to that side.
    fn extrude_nav_poly(
        &mut self,
        streamer: &mut Streamer,
        area: u32,
        index: u32,
        like: nav::NavPoly,
        to: [f32; 3],
    ) -> Option<usize> {
        self.nav_edit(streamer, area, false, |m| {
            let p = *m.polys.get(index as usize)?;
            let c: Vec<[f32; 3]> = m.poly_vertices(&p).collect();
            let corners = extrude_corners(&c, to)?;
            let i = m.add_poly(&corners, Some(like));
            m.update_content_flags();
            i
        })?
    }

    /// Places a copy of a nav mesh item 2 m along x (or where its data says, when moved).
    pub(super) fn add_nav_copy(
        &mut self,
        streamer: &mut Streamer,
        data: ItemData,
    ) -> Option<ItemRef> {
        match data {
            ItemData::NavPoint { area, point, .. } => {
                let index = self.nav_edit(streamer, area, false, |m| {
                    let moved = m.points.iter().any(|q| near(q.position, point.position));
                    let at =
                        if moved { add3(point.position, [2., 0., 0.]) } else { point.position };
                    m.points.push(NavPoint { position: at, ..point });
                    m.points.len() - 1
                })?;
                Some(ItemRef { ymap: area, kind: ItemKind::NavPoint, index: index as u32 })
            }
            ItemData::NavPortal { area, portal, .. } => {
                let index = self.nav_edit(streamer, area, false, |m| {
                    let d = [2., 0., 0.];
                    m.portals.push(NavPortal {
                        from: add3(portal.from, d),
                        to: add3(portal.to, d),
                        ..portal
                    });
                    m.update_content_flags();
                    m.portals.len() - 1
                })?;
                Some(ItemRef { ymap: area, kind: ItemKind::NavPortal, index: index as u32 })
            }
            ItemData::NavPoly { area, index, poly, centre } => {
                let i = self.nav_edit(streamer, area, false, |m| {
                    let p = *m.polys.get(index as usize)?;
                    let now = m.poly_centre(index as usize)?;
                    let d = sub3(centre, now);
                    let d = if d.iter().all(|x| x.abs() < 1e-3) { [2., 0., 0.] } else { d };
                    let corners: Vec<[f32; 3]> = m.poly_vertices(&p).map(|v| add3(v, d)).collect();
                    m.add_poly(&corners, Some(poly))
                })??;
                Some(ItemRef { ymap: area, kind: ItemKind::NavMesh, index: i as u32 })
            }
            _ => None,
        }
    }

    /// A cell's nav mesh as edited or loaded, as CodeWalker's XML.
    pub fn nav_xml(&self, streamer: &Streamer, area: u32) -> Option<String> {
        self.nav_mesh_of(streamer, area, false).map(|m| crate::navmesh::to_xml(&m))
    }

    /// Replaces a cell's nav mesh with one from CodeWalker's XML; the cell is the one the XML
    /// names. Returns the cell.
    pub fn import_nav_xml(&mut self, streamer: &mut Streamer, xml: &str) -> Result<u32, String> {
        let m = crate::navmesh::from_xml(xml)?;
        let area = m.area;
        if area >= nav::VEHICLE_AREA {
            return Err(format!(
                "the XML is a vehicle nav mesh (area {area}); only map cells can be placed in \
                 the world"
            ));
        }
        streamer.set_navmesh(area, m.clone());
        self.navmeshes.insert(area, m);
        self.navmeshes_unsaved = true;
        Ok(area)
    }

    /// Nav mesh cells edited, for the editor's list.
    pub fn edited_nav_cells(&self) -> impl Iterator<Item = u32> + '_ {
        self.navmeshes.keys().copied()
    }

    /// Runs `f` over a scenario region, with the game's scenario types.
    fn scenario_edit<R>(
        &mut self,
        streamer: &mut Streamer,
        ri: u32,
        f: impl FnOnce(&mut ScenarioRegion, Option<&ScenarioTypes>) -> R,
    ) -> Option<R> {
        if self.scenario_types.is_none() {
            self.scenario_types = streamer.scenario_types.clone();
        }
        let types = self.scenario_types.clone();
        let list = streamer.scenarios.as_mut()?;
        let g = Arc::make_mut(list).get_mut(ri as usize)?;
        let r = f(g, types.as_deref());
        self.scenarios.insert(ri);
        self.scenarios_unsaved = true;
        Some(r)
    }

    /// Whether a type is a vehicle one: by the game's types, else as `fallback`.
    fn vehicle_kind(types: Option<&ScenarioTypes>, kind: u32, fallback: bool) -> bool {
        match types.filter(|t| t.is_loaded()) {
            Some(t) => t.is_vehicle(kind),
            None => fallback,
        }
    }

    /// Sets a scenario point's position (its chain node moves with it), heading and fields,
    /// and its cluster's fields when it is in one. Names the region does not list yet are
    /// added to its look-ups on save.
    pub fn set_scenario_point(
        &mut self,
        streamer: &mut Streamer,
        r: ItemRef,
        point: ScenarioPoint,
        cluster: Option<crate::scenarios::ClusterFields>,
    ) {
        let i = r.index as usize;
        self.scenario_edit(streamer, r.ymap, |g, types| {
            let Some(old) = g.points.get(i).copied() else { return };
            if !near(old.position, point.position) {
                g.move_point(i, point.position);
            }
            // The cluster is where the point is stored; it stays.
            g.points[i] = ScenarioPoint { cluster: old.cluster, ..point };
            if g.vehicle_sets.len() < g.points.len() {
                g.vehicle_sets.resize(g.points.len(), false);
            }
            let was = g.vehicle_sets[i];
            g.vehicle_sets[i] = Self::vehicle_kind(types, point.kind, was);
            if let (Some(c), Some(f)) = (old.cluster, cluster)
                && let Some(c) = g.clusters.get_mut(c as usize)
            {
                c.set_fields(f);
            }
        });
    }

    /// Sets a chain node's position (the point at its place moves with it), type and prop,
    /// and the action, nav mode and speed of the edges leaving it (arriving, for a chain's
    /// last node).
    pub fn set_scenario_node(
        &mut self,
        streamer: &mut Streamer,
        r: ItemRef,
        node: crate::scenarios::ChainNode,
        edge: crate::scenarios::ChainEdge,
    ) {
        let i = r.index as usize;
        self.scenario_edit(streamer, r.ymap, |g, _| {
            let Some(old) = g.nodes.get(i).copied() else { return };
            if !near(old.position, node.position) {
                match g.points.iter().position(|p| near(p.position, old.position)) {
                    Some(p) => g.move_point(p, node.position),
                    None => g.nodes[i].position = node.position,
                }
            }
            let n = &mut g.nodes[i];
            (n.kind, n.prop) = (node.kind, node.prop);
            let k = i as u16;
            let leaving = g.edges.iter().any(|e| e.from == k);
            for e in &mut g.edges {
                if (leaving && e.from == k) || (!leaving && e.to == k) {
                    (e.action, e.nav_mode, e.nav_speed) =
                        (edge.action, edge.nav_mode, edge.nav_speed);
                }
            }
            g.update_bounds();
        });
    }

    /// Removes a scenario point (with the chain node at its place), a cluster's last point
    /// with the cluster, or a chain node with its edges.
    pub(super) fn delete_scenario_item(&mut self, streamer: &mut Streamer, r: ItemRef) {
        let i = r.index as usize;
        self.scenario_edit(streamer, r.ymap, |g, _| match r.kind {
            ItemKind::Scenario => {
                let Some(c) = g.points.get(i).map(|p| p.cluster) else { return };
                let alone = c.is_some() && g.points.iter().filter(|p| p.cluster == c).count() == 1;
                match c {
                    Some(c) if alone => {
                        g.remove_cluster(c);
                    }
                    _ => {
                        g.remove_point(i);
                    }
                }
            }
            ItemKind::ScenarioNode => {
                let Some(at) = g.nodes.get(i).map(|n| n.position) else { return };
                match g.points.iter().position(|p| near(p.position, at)) {
                    Some(p) => g.remove_point(p),
                    None => g.remove_node(i),
                };
            }
            _ => {}
        });
    }

    /// Removes several scenario points and chain nodes of a region, all named by their numbers
    /// before any went; see [`Self::delete_scenario_item`].
    pub(super) fn delete_scenario_items(
        &mut self,
        streamer: &mut Streamer,
        region: u32,
        refs: &[ItemRef],
    ) {
        let Some(g) = streamer.scenarios.as_ref().and_then(|l| l.get(region as usize)) else {
            return;
        };
        // A point takes the chain node at its place with it, which moves the nodes after it:
        // a node with a point goes as its point, one without is found again by its place.
        let mut points: Vec<u32> = Vec::new();
        let mut nodes: Vec<[f32; 3]> = Vec::new();
        for r in refs {
            if r.kind == ItemKind::Scenario {
                points.push(r.index);
            } else if let Some(at) = g.nodes.get(r.index as usize).map(|n| n.position) {
                match g.points.iter().position(|p| near(p.position, at)) {
                    Some(p) => points.push(p as u32),
                    None => nodes.push(at),
                }
            }
        }
        points.sort_unstable();
        points.dedup();
        for &index in points.iter().rev() {
            let r = ItemRef { ymap: region, kind: ItemKind::Scenario, index };
            self.delete_scenario_item(streamer, r);
        }
        if !nodes.is_empty() {
            self.scenario_edit(streamer, region, |g, _| {
                for at in nodes {
                    if let Some(i) = g.nodes.iter().position(|n| n.position == at) {
                        g.remove_node(i);
                    }
                }
            });
        }
    }

    /// The region a new point at a position goes into: the selected item's, else the smallest
    /// whose box holds it (a project's own first), else a new region file.
    fn region_for(&mut self, streamer: &mut Streamer, p: [f32; 3]) -> Option<u32> {
        let list = streamer.scenarios.as_mut()?;
        let mut best: Option<(bool, f32, usize)> = None;
        for (k, g) in list.iter().enumerate() {
            let inside = (0..2).all(|a| p[a] >= g.min[a] - 1. && p[a] <= g.max[a] + 1.);
            if !inside {
                continue;
            }
            let area = (g.max[0] - g.min[0]) * (g.max[1] - g.min[1]);
            let key = (g.path.is_none(), area, k);
            if best.is_none_or(|b| (key.0, key.1) < (b.0, b.1)) {
                best = Some(key);
            }
        }
        if let Some((_, _, k)) = best {
            return Some(k as u32);
        }
        let regions = Arc::make_mut(list);
        if let Some(k) = regions.iter().position(|g| g.file == NEW_REGION && g.source.is_none()) {
            return Some(k as u32);
        }
        regions.push(ScenarioRegion::new(NEW_REGION));
        Some(regions.len() as u32 - 1)
    }

    /// Adds a scenario item at a position. A chain node continues the selected node's chain,
    /// or starts a new chain of two; a point joins the selected point's cluster and takes its
    /// fields, or is a new point with CodeWalker's defaults.
    pub fn add_scenario_item(
        &mut self,
        streamer: &mut Streamer,
        kind: ItemKind,
        position: Vec3,
        selected: Option<ItemData>,
    ) -> Option<ItemRef> {
        let p = position.to_array();
        let (ri, like, from) = match selected {
            Some(ItemData::Scenario { region, point, .. }) => (region, Some(point), None),
            Some(ItemData::ScenarioNode { region, index, .. }) => {
                let like = streamer.scenarios.as_ref().and_then(|l| {
                    let g = l.get(region as usize)?;
                    let at = g.nodes.get(index as usize)?.position;
                    g.points.iter().find(|q| near(q.position, at)).copied()
                });
                (region, like, Some(index as usize))
            }
            _ => (self.region_for(streamer, p)?, None, None),
        };
        let like = like.unwrap_or_else(|| ScenarioPoint::new(p));
        let index = self.scenario_edit(streamer, ri, |g, types| {
            let vehicle = Self::vehicle_kind(types, like.kind, false);
            match kind {
                ItemKind::ScenarioNode => {
                    let from = from.filter(|&f| f < g.nodes.len());
                    Some(g.add_chain_node(p, from, like, vehicle))
                }
                ItemKind::Scenario => {
                    let pt = ScenarioPoint { position: p, ..like };
                    Some(g.add_point(pt, vehicle))
                }
                _ => None,
            }
        })??;
        Some(ItemRef { ymap: ri, kind, index: index as u32 })
    }

    /// Adds a cluster around a position, in the selected item's region or the one around the
    /// position, with one point at its middle like the selected point. Returns the point.
    pub fn add_scenario_cluster(
        &mut self,
        streamer: &mut Streamer,
        position: Vec3,
        selected: Option<ItemData>,
    ) -> Option<ItemRef> {
        let p = position.to_array();
        let (ri, like) = match selected {
            Some(ItemData::Scenario { region, point, .. }) => (region, point),
            Some(ItemData::ScenarioNode { region, .. }) => (region, ScenarioPoint::new(p)),
            _ => (self.region_for(streamer, p)?, ScenarioPoint::new(p)),
        };
        let index = self.scenario_edit(streamer, ri, |g, types| {
            let vehicle = Self::vehicle_kind(types, like.kind, false);
            g.add_cluster(p, like, vehicle)
        })?;
        Some(ItemRef { ymap: ri, kind: ItemKind::Scenario, index: index as u32 })
    }

    /// Adds a new, empty scenario region file to the project and returns its index.
    pub fn add_scenario_region(&mut self, streamer: &mut Streamer, file: &str) -> Option<u32> {
        let mut name = file.trim().to_ascii_lowercase();
        if name.is_empty() {
            name = NEW_REGION.to_string();
        }
        if !name.ends_with(".ymt") {
            name.push_str(".ymt");
        }
        let list = streamer.scenarios.as_mut()?;
        let regions = Arc::make_mut(list);
        regions.push(ScenarioRegion::new(&name));
        let ri = regions.len() as u32 - 1;
        self.scenarios.insert(ri);
        self.scenarios_unsaved = true;
        Some(ri)
    }

    /// Places a copy of a scenario point (in its cluster) or continues a chain from a node,
    /// 1 m along x.
    pub(super) fn add_scenario_copy(
        &mut self,
        streamer: &mut Streamer,
        data: ItemData,
    ) -> Option<ItemRef> {
        match data {
            ItemData::Scenario { region, point, .. } => {
                let index = self.scenario_edit(streamer, region, |g, types| {
                    let vehicle = Self::vehicle_kind(types, point.kind, false);
                    let at = add3(point.position, [1., 0., 0.]);
                    g.add_point(ScenarioPoint { position: at, ..point }, vehicle)
                })?;
                Some(ItemRef { ymap: region, kind: ItemKind::Scenario, index: index as u32 })
            }
            ItemData::ScenarioNode { region, index, node, .. } => {
                let at = Vec3::from_array(add3(node.position, [1., 0., 0.]));
                let sel = ItemData::ScenarioNode { region, index, node, edge: Default::default() };
                self.add_scenario_item(streamer, ItemKind::ScenarioNode, at, Some(sel))
            }
            _ => None,
        }
    }

    /// Writes the edited nav mesh cells and scenario regions: a project's own files back over
    /// themselves, the game's into `dir`. Says what was written and what needs a hand.
    pub(super) fn save_nav_scenarios(
        &mut self,
        assets: &Assets,
        dir: &Path,
        scenarios: Option<&[ScenarioRegion]>,
        written: &mut Vec<PathBuf>,
    ) -> std::io::Result<()> {
        if self.navmeshes_unsaved {
            for (&area, m) in &self.navmeshes {
                let name = nav::file_name(area);
                let own = assets.fs.find_name(&name).and_then(|f| own_path(assets, f));
                let fresh = own.is_none() && assets.fs.find_name(&name).is_none();
                let path = own.unwrap_or_else(|| dir.join(&name));
                let mut m = m.clone();
                m.update_content_flags();
                let mut note = format!(
                    "{name} (cell {}, {}): {} polygons, {} points, {} portals written",
                    area % 100,
                    area / 100,
                    m.polys.len(),
                    m.points.len(),
                    m.portals.len()
                );
                if m.out_of_box() > 0 {
                    m.fit_height();
                    note.push_str("; the cell's height was fitted to the edited corners");
                }
                let out = m.out_of_box();
                if out > 0 {
                    note.push_str(&format!(
                        ". Warning: {out} corners, points or portal ends lie outside the cell's \
                         150 m square and were pulled to its edge; split polygons that cross a \
                         cell edge so each cell holds its own part"
                    ));
                }
                if fresh {
                    note.push_str(
                        ". This cell had no file in the game; peds only use it once it is \
                         streamed (a FiveM resource's stream folder, or the game's navmesh \
                         archive)",
                    );
                }
                std::fs::write(&path, m.write_ynv())?;
                self.save_notes.push(note);
                written.push(path);
            }
            self.navmeshes_unsaved = false;
        }
        let Some(regions) = scenarios else { return Ok(()) };
        let types = self.scenario_types.clone();
        for &ri in &self.scenarios {
            let Some(g) = regions.get(ri as usize) else { continue };
            let res = g.source.and_then(|f| assets.fs.resource(f));
            crate::scenarios::gather_schema(&assets.fs, &mut self.schema, res.as_ref());
            let bytes = g.write(res.as_ref(), &self.schema, types.as_deref()).map_err(|e| {
                std::io::Error::other(format!(
                    "{}: the scenario region could not be written: {e}. Its points stay edited; \
                     save again once the game's scenario files are readable",
                    g.file
                ))
            })?;
            let path = g.path.clone().unwrap_or_else(|| dir.join(&g.file));
            std::fs::write(&path, bytes)?;
            let own = g.points.iter().filter(|p| p.cluster.is_none()).count();
            let mut note = format!(
                "{}: {own} points, {} clusters ({} points), {} chains ({} nodes) written",
                g.file,
                g.clusters.len(),
                g.points.len() - own,
                g.chains.len(),
                g.nodes.len()
            );
            if !types.as_deref().is_some_and(ScenarioTypes::is_loaded) {
                note.push_str(
                    ". Warning: scenarios.meta was not found, so vehicle model sets were taken \
                     from the file as read; check vehicle points' model sets in game",
                );
            }
            if g.source.is_none() && g.path.is_none() {
                note.push_str(
                    ". This is a new region: the game only loads it once sp_manifest.ymt lists \
                     it (or a FiveM resource streams it with its manifest)",
                );
            }
            self.save_notes.push(note);
            written.push(path);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extrude_links() {
        let mut m = NavMesh::new(nav::area_of(40, 40), false);
        let o = nav::cell_min(m.area);
        let at = |x: f32, y: f32| [o[0] + x, o[1] + y, 10.];
        let sq = [at(10., 10.), at(12., 10.), at(12., 12.), at(10., 12.)];
        let p0 = m.add_poly(&sq, None).unwrap();
        let c: Vec<[f32; 3]> = m.poly_vertices(&m.polys[p0]).collect();
        // Out from the east side, to x = 15.
        let q = extrude_corners(&c, at(15., 11.)).unwrap();
        assert_eq!(q[0], at(12., 12.));
        assert_eq!(q[1], at(12., 10.));
        assert!((q[2][0] - (o[0] + 15.)).abs() < 1e-3);
        let p1 = m.add_poly(&q, None).unwrap();
        let linked =
            |a: usize, b: usize| m.poly_edges(&m.polys[a]).iter().any(|e| e.poly[0] as usize == b);
        assert!(linked(p0, p1) && linked(p1, p0));
        // Anticlockwise: positive area seen from above.
        let area: f32 =
            (0..4).map(|k| q[k][0] * q[(k + 1) % 4][1] - q[(k + 1) % 4][0] * q[k][1]).sum();
        assert!(area > 0.);
    }
}
