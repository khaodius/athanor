//! Path node editing across `.ynd` areas, as CodeWalker's path editor does it: nodes moved
//! (into the area they land in), added, removed and linked, with every area kept sorted vehicle
//! nodes first, ids equal to indices, and links in other areas renumbered to match.

use std::collections::{BTreeMap, BTreeSet};

use athanor_formats::nodes::{Junction, NodeDictionary, PathLink, PathNode};

use crate::stream::path_area;

/// Loaded areas by id.
pub type Areas = BTreeMap<u16, NodeDictionary>;

/// A node with its own links, while areas are being changed.
#[derive(Debug, Clone)]
struct ENode {
    node: PathNode,
    links: Vec<PathLink>,
    junction: Option<Junction>,
    /// Its links' lengths are measured again.
    touched: bool,
}

/// Areas taken apart into nodes, by old id; `None` marks a removed node.
pub struct Work {
    areas: BTreeMap<u16, Vec<Option<ENode>>>,
    /// Nodes that came from another area: (new area, index there) from (old area, old id).
    moved: BTreeMap<(u16, u16), (u16, usize)>,
}

impl Work {
    pub fn new(areas: &Areas) -> Self {
        let mut out = BTreeMap::new();
        for (&a, d) in areas {
            let mut juncs: BTreeMap<u16, Junction> =
                d.junctions.iter().map(|j| (j.node, j.clone())).collect();
            let nodes = d
                .nodes
                .iter()
                .map(|n| {
                    Some(ENode {
                        node: *n,
                        links: d.links_of(n).to_vec(),
                        junction: juncs.remove(&n.id),
                        touched: false,
                    })
                })
                .collect();
            out.insert(a, nodes);
        }
        Self { areas: out, moved: BTreeMap::new() }
    }

    fn get(&mut self, area: u16, i: usize) -> Option<&mut ENode> {
        self.areas.get_mut(&area)?.get_mut(i)?.as_mut()
    }

    /// Sets a node's position, street and flags; one landing in another area moves there.
    pub fn set_node(&mut self, area: u16, i: usize, f: &PathNode) -> bool {
        let Some(n) = self.get(area, i) else { return false };
        n.node.position = f.position;
        n.node.street = f.street;
        n.node.flags = f.flags;
        n.touched = true;
        if let Some(to) = path_area(f.position[0], f.position[1]).filter(|&t| t != area) {
            let n = self.areas.get_mut(&area).and_then(|v| v[i].take());
            if let Some(n) = n {
                let list = self.areas.entry(to).or_default();
                list.push(Some(n));
                self.moved.insert((area, i as u16), (to, list.len() - 1));
            }
        }
        true
    }

    pub fn delete_node(&mut self, area: u16, i: usize) -> bool {
        self.areas.get_mut(&area).and_then(|v| v.get_mut(i)).and_then(Option::take).is_some()
    }

    /// Adds a node at a position, in the area there; returns the area and its index.
    pub fn add_node(&mut self, position: [f32; 3], flags: [u8; 6]) -> Option<(u16, usize)> {
        let area = path_area(position[0], position[1])?;
        let node =
            PathNode { area, id: 0, street: 0, first_link: 0, link_count: 0, position, flags };
        let list = self.areas.entry(area).or_default();
        list.push(Some(ENode { node, links: Vec::new(), junction: None, touched: true }));
        Some((area, list.len() - 1))
    }

    /// Adds a link from one node to another, with flags; returns its index among the first
    /// node's links. Old ids name nodes in both.
    pub fn add_link(
        &mut self,
        from: (u16, usize),
        to: (u16, usize),
        flags: [u8; 3],
    ) -> Option<usize> {
        self.get(to.0, to.1)?;
        let n = self.get(from.0, from.1)?;
        if n.links.iter().any(|l| l.area == to.0 && l.node as usize == to.1) {
            return None;
        }
        // Ids are fixed up when the areas are put back; until then the old ids stand.
        n.links.push(PathLink { area: to.0, node: to.1 as u16, flags, length: 0 });
        n.touched = true;
        Some(n.links.len() - 1)
    }

    pub fn delete_link(&mut self, from: (u16, usize), link: usize) -> bool {
        let Some(n) = self.get(from.0, from.1) else { return false };
        if link >= n.links.len() {
            return false;
        }
        n.links.remove(link);
        true
    }

    pub fn set_link(&mut self, from: (u16, usize), link: usize, flags: [u8; 3]) -> bool {
        let Some(l) = self.get(from.0, from.1).and_then(|n| n.links.get_mut(link)) else {
            return false;
        };
        l.flags = flags;
        true
    }

    /// The first link's flags of a node, for copying onto a new one.
    pub fn link_flags(&mut self, area: u16, i: usize) -> Option<[u8; 3]> {
        self.get(area, i)?.links.first().map(|l| l.flags)
    }

    /// Puts the areas back: each sorted vehicle nodes first, ids renumbered, links everywhere
    /// renumbered (to removed nodes dropped), touched links measured again. Returns the areas
    /// that changed, and where each old node now is.
    pub fn finish(self, areas: &mut Areas) -> (BTreeSet<u16>, BTreeMap<(u16, u16), (u16, u16)>) {
        // New ids: vehicle nodes first, then pedestrian ones, each in their old order.
        let mut map: BTreeMap<(u16, u16), (u16, u16)> = BTreeMap::new();
        let mut index_map: BTreeMap<(u16, usize), u16> = BTreeMap::new();
        for (&a, list) in &self.areas {
            let order = list
                .iter()
                .enumerate()
                .filter(|(_, n)| n.as_ref().is_some_and(|n| !n.node.is_ped()))
                .chain(
                    list.iter()
                        .enumerate()
                        .filter(|(_, n)| n.as_ref().is_some_and(|n| n.node.is_ped())),
                );
            for (new, (old, _)) in order.enumerate() {
                index_map.insert((a, old), new as u16);
            }
        }
        // Old (area, id) to new. A node's old id is its index in the work list, which also
        // names nodes added or moved in this time; moved nodes answer to where they were.
        for (&(a, idx), &new) in &index_map {
            map.insert((a, idx as u16), (a, new));
        }
        for (&from, &(to, at)) in &self.moved {
            if let Some(&new) = index_map.get(&(to, at)) {
                map.insert(from, (to, new));
            }
        }
        let known: BTreeSet<u16> = self.areas.keys().copied().collect();
        // Positions by new place, for link lengths.
        let mut pos: BTreeMap<(u16, u16), [f32; 3]> = BTreeMap::new();
        for (&a, list) in &self.areas {
            for (old, n) in list.iter().enumerate() {
                if let (Some(n), Some(&new)) = (n, index_map.get(&(a, old))) {
                    pos.insert((a, new), n.node.position);
                }
            }
        }
        // Links into areas not loaded keep their ids; links to removed nodes go.
        let resolve = |l: &PathLink| -> Option<(u16, u16)> {
            if !known.contains(&l.area) {
                return Some((l.area, l.node));
            }
            map.get(&(l.area, l.node)).copied()
        };
        let mut changed = BTreeSet::new();
        for (&a, list) in &self.areas {
            let mut nodes: Vec<(u16, ENode)> = list
                .iter()
                .enumerate()
                .filter_map(|(old, n)| Some((*index_map.get(&(a, old))?, n.clone()?)))
                .collect();
            nodes.sort_by_key(|(id, _)| *id);
            let mut d = areas.get(&a).cloned().unwrap_or_default();
            let (mut out_nodes, mut out_links, mut juncs) = (Vec::new(), Vec::new(), Vec::new());
            for (id, mut e) in nodes {
                let here = e.node.position;
                let mut links = Vec::with_capacity(e.links.len());
                for l in &e.links {
                    let Some((ta, tn)) = resolve(l) else { continue };
                    let mut l = *l;
                    (l.area, l.node) = (ta, tn);
                    if let Some(p) = pos.get(&(ta, tn)).filter(|_| e.touched) {
                        let dd = [p[0] - here[0], p[1] - here[1], p[2] - here[2]];
                        l.length =
                            (dd[0] * dd[0] + dd[1] * dd[1] + dd[2] * dd[2]).sqrt().min(255.) as u8;
                    }
                    links.push(l);
                }
                e.node.area = a;
                e.node.id = id;
                e.node.first_link = out_links.len() as u16;
                e.node.link_count = links.len().min(31) as u8;
                links.truncate(31);
                out_links.extend(links);
                if let Some(mut j) = e.junction.take() {
                    j.node = id;
                    juncs.push(j);
                }
                out_nodes.push(e.node);
            }
            let peds = out_nodes.iter().filter(|n| n.is_ped()).count() as u32;
            let new = NodeDictionary {
                vehicle_nodes: out_nodes.len() as u32 - peds,
                ped_nodes: peds,
                nodes: out_nodes,
                links: out_links,
                junctions: juncs,
                vft: d.vft,
            };
            if new != d {
                d = new;
                changed.insert(a);
                areas.insert(a, d);
            }
        }
        // Lengths of links into touched nodes from untouched ones.
        let touched: BTreeSet<(u16, u16)> = self
            .areas
            .iter()
            .flat_map(|(&a, list)| {
                list.iter()
                    .enumerate()
                    .filter_map(move |(old, n)| n.as_ref().filter(|n| n.touched).map(|_| (a, old)))
            })
            .filter_map(|(a, old)| index_map.get(&(a, old)).map(|&n| (a, n)))
            .collect();
        for (&a, d) in areas.iter_mut() {
            let mut any = false;
            let nodes = d.nodes.clone();
            for n in &nodes {
                let s = n.first_link as usize;
                for l in d.links.iter_mut().skip(s).take(n.link_count as usize) {
                    if touched.contains(&(l.area, l.node))
                        && let Some(p) = pos.get(&(l.area, l.node))
                    {
                        let q = n.position;
                        let dd = [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
                        let len =
                            (dd[0] * dd[0] + dd[1] * dd[1] + dd[2] * dd[2]).sqrt().min(255.) as u8;
                        if l.length != len {
                            l.length = len;
                            any = true;
                        }
                    }
                }
            }
            if any {
                changed.insert(a);
            }
        }
        (changed, map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(area: u16, id: u16, x: f32, ped: bool) -> PathNode {
        PathNode {
            area,
            id,
            street: 0,
            first_link: 0,
            link_count: 0,
            position: [x, 0., 0.],
            flags: [0, if ped { 10 << 3 } else { 0 }, 0, 0, 0, 0],
        }
    }

    /// Two areas side by side (x from -8192 in 512 m cells: area 528 holds x in [0, 512),
    /// 529 holds [512, 1024)).
    #[allow(clippy::field_reassign_with_default)]
    fn areas() -> Areas {
        let mut a = Areas::new();
        let mut d = NodeDictionary::default();
        d.nodes = vec![node(528, 0, 10., false), node(528, 1, 20., false), node(528, 2, 30., true)];
        d.nodes[0].link_count = 1;
        d.nodes[1].first_link = 1;
        d.nodes[1].link_count = 1;
        d.links = vec![
            PathLink { area: 528, node: 1, flags: [1, 2, 3], length: 10 },
            PathLink { area: 529, node: 0, flags: [0; 3], length: 255 },
        ];
        d.vehicle_nodes = 2;
        d.ped_nodes = 1;
        a.insert(528, d);
        let mut e = NodeDictionary::default();
        e.nodes = vec![node(529, 0, 600., false)];
        e.nodes[0].link_count = 1;
        e.links = vec![PathLink { area: 528, node: 2, flags: [0; 3], length: 255 }];
        e.vehicle_nodes = 1;
        a.insert(529, e);
        a
    }

    #[test]
    fn deleting_renumbers_links_in_other_areas() {
        let mut a = areas();
        let mut w = Work::new(&a);
        assert!(w.delete_node(528, 0));
        let (changed, map) = w.finish(&mut a);
        assert!(changed.contains(&528) && changed.contains(&529));
        assert_eq!(map[&(528, 1)], (528, 0));
        assert_eq!(map[&(528, 2)], (528, 1));
        assert_eq!(a[&528].nodes.len(), 2);
        assert_eq!(a[&529].links[0].node, 1);
        assert_eq!(a[&528].links.len(), 1);
    }

    #[test]
    fn adding_sorts_and_moving_migrates() {
        let mut a = areas();
        let mut w = Work::new(&a);
        let (area, at) = w.add_node([40., 0., 0.], [0; 6]).unwrap();
        assert_eq!(area, 528);
        w.add_link((528, 1), (area, at), [7, 7, 7]).unwrap();
        let (_, _) = w.finish(&mut a);
        // The new vehicle node comes before the pedestrian one.
        assert_eq!(a[&528].nodes[2].position, [40., 0., 0.]);
        assert!(a[&528].nodes[3].is_ped());
        assert_eq!(a[&529].links[0].node, 3);
        let n1 = a[&528].nodes[1];
        let l = a[&528].links_of(&n1);
        assert_eq!((l[1].node, l[1].length), (2, 20));

        // Node 1 moves over into area 529.
        let mut w = Work::new(&a);
        let mut f = a[&528].nodes[1];
        f.position = [700., 0., 0.];
        w.set_node(528, 1, &f);
        let (_, map) = w.finish(&mut a);
        assert_eq!(map[&(528, 1)], (529, 1));
        assert_eq!(a[&529].nodes[1].position, [700., 0., 0.]);
        // Node 0's link to it follows it.
        let n0 = a[&528].nodes[0];
        assert_eq!(a[&528].links_of(&n0)[0].area, 529);
        assert_eq!(a[&528].links_of(&n0)[0].node, 1);
    }
}
