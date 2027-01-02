//! How texture dictionaries relate, as the game and CodeWalker resolve them: HD versions bound to
//! assets by each map archive's `_manifest.ymf`, and parent dictionaries from `gtxd` files, which
//! a lookup falls back through when a texture is not in the asset's own dictionary.

use athanor_crypto::hash::joaat_lower;
use athanor_formats::{pso, rbf};
use rayon::prelude::*;

use crate::fs::{FileKind, GameFs};
use crate::hasher::HashMap;

/// Texture dictionary relations, by name hash.
#[derive(Debug, Default, Clone)]
pub struct TxdRelations {
    /// An asset (texture dictionary or drawable) to the dictionary holding its HD textures.
    pub hd: HashMap<u32, u32>,
    /// A texture dictionary to its parent.
    pub parents: HashMap<u32, u32>,
    /// Map files that switch on by hour: one bit per hour, from the manifests' map data groups.
    pub ymap_hours: HashMap<u32, u32>,
    /// Map files that show only in some weathers, by weather name hash.
    pub ymap_weathers: HashMap<u32, Vec<u32>>,
    /// Collision files that come and go with map files, from the manifests' map data groups:
    /// the map files each belongs to, by name hash. A collision file in no group is always on.
    pub ybn_ymaps: HashMap<u32, Vec<u32>>,
    /// Interiors' collision files, which are in the interior's own space.
    pub interior_ybns: crate::HashSet<u32>,
}

impl TxdRelations {
    pub fn build(fs: &GameFs) -> Self {
        let manifests = fs.copies(joaat_lower(b"_manifest"), FileKind::Ymf);
        let read: Vec<(Vec<(u32, u32)>, Vec<MapGroup>, Vec<u32>)> = manifests
            .par_iter()
            .map(|&f| {
                let (mut out, mut groups, mut inner) = (Vec::new(), Vec::new(), Vec::new());
                if let Some(data) = fs.read(f) {
                    hd_bindings(&data, &mut out);
                    map_groups(&data, &mut groups, &mut inner);
                }
                (out, groups, inner)
            })
            .collect();
        let mut rel = Self::default();
        // Later manifests replace earlier ones.
        let mut bounds: HashMap<u32, Vec<u32>> = HashMap::default();
        for (bindings, groups, inner) in read {
            rel.interior_ybns.extend(inner);
            rel.hd.extend(bindings);
            for g in groups {
                if g.hours != 0 {
                    rel.ymap_hours.insert(g.name, g.hours);
                }
                if !g.weathers.is_empty() {
                    rel.ymap_weathers.insert(g.name, g.weathers);
                }
                // A later group without collision leaves an earlier one's, as in CodeWalker.
                if !g.bounds.is_empty() {
                    bounds.insert(g.name, g.bounds);
                }
            }
        }
        for (map, ybns) in bounds {
            for b in ybns {
                rel.ybn_ymaps.entry(b).or_default().push(map);
            }
        }

        let mut pairs = Vec::new();
        for (name, kind) in [
            (&b"gtxd"[..], FileKind::Ymt),
            (b"mph4_gtxd", FileKind::Ymt),
            (b"gtxd", FileKind::Meta),
        ] {
            for &f in fs.copies(joaat_lower(name), kind) {
                if let Some(data) = fs.read(f) {
                    parent_pairs(&data, &mut pairs);
                }
            }
        }
        // The first relationship for a child wins, as in CodeWalker.
        for (child, parent) in pairs {
            if child != parent {
                rel.parents.entry(child).or_insert(parent);
            }
        }
        rel
    }

    /// The HD dictionary for an asset, if one is bound.
    pub fn hd_of(&self, asset: u32) -> Option<u32> {
        self.hd.get(&asset).copied().filter(|&h| h != asset)
    }

    /// A dictionary's parent chain, nearest first, stopping at a cycle.
    pub fn parents_of(&self, txd: u32) -> impl Iterator<Item = u32> + '_ {
        let mut cur = txd;
        let mut n = 0;
        std::iter::from_fn(move || {
            n += 1;
            if n > 16 {
                return None;
            }
            cur = *self.parents.get(&cur)?;
            Some(cur)
        })
    }
}

fn hash_name(s: &str) -> u32 {
    joaat_lower(s.trim().as_bytes())
}

/// A manifest's `CMapDataGroup`: a map file switched on by script, hour or weather, and the
/// collision files that switch with it.
struct MapGroup {
    name: u32,
    hours: u32,
    weathers: Vec<u32>,
    bounds: Vec<u32>,
}

/// A manifest's map data groups, and its interiors' collision files.
fn map_groups(data: &[u8], out: &mut Vec<MapGroup>, inner: &mut Vec<u32>) {
    let Some(p) = pso::Pso::parse(data) else { return };
    let Some(root) = p.root() else { return };
    for i in root.structs("Interiors") {
        inner.extend(i.u32s("Bounds"));
    }
    for g in root.structs("MapDataGroups") {
        let Some(name) = g.hash("Name") else { continue };
        out.push(MapGroup {
            name,
            hours: g.u32("HoursOnOff").unwrap_or(0),
            weathers: g.u32s("WeatherTypes"),
            bounds: g.u32s("Bounds"),
        });
    }
}

/// HD bindings of a `_manifest.ymf`, in PSO or RBF form.
fn hd_bindings(data: &[u8], out: &mut Vec<(u32, u32)>) {
    if let Some(p) = pso::Pso::parse(data) {
        if let Some(root) = p.root() {
            for b in root.structs("HDTxdBindingArray") {
                if let (Some(t), Some(h)) = (b.string("targetAsset"), b.string("HDTxd"))
                    && !t.is_empty()
                    && !h.is_empty()
                {
                    out.push((hash_name(t), hash_name(h)));
                }
            }
        }
    } else if let Some(root) = rbf::parse(data)
        && let Some(arr) = root.child("HDTxdBindingArray")
    {
        for item in arr.children_named("Item").chain(arr.children_named("item")) {
            if let (Some(t), Some(h)) = (item.text("targetAsset"), item.text("HDTxd")) {
                out.push((hash_name(t), hash_name(h)));
            }
        }
    }
}

/// Child and parent pairs of a `gtxd` file, in RBF or XML form.
fn parent_pairs(data: &[u8], out: &mut Vec<(u32, u32)>) {
    if let Some(root) = rbf::parse(data) {
        if let Some(rels) = root.child("txdRelationships") {
            for item in rels.children_named("item").chain(rels.children_named("Item")) {
                if let (Some(p), Some(c)) = (item.text("parent"), item.text("child"))
                    && !p.is_empty()
                    && !c.is_empty()
                {
                    out.push((hash_name(c), hash_name(p)));
                }
            }
        }
        return;
    }
    let text = String::from_utf8_lossy(data);
    for item in text.split("<Item").skip(1) {
        let item = item.split("</Item>").next().unwrap_or(item);
        if let (Some(p), Some(c)) = (xml_text(item, "parent"), xml_text(item, "child")) {
            out.push((hash_name(c), hash_name(p)));
        }
    }
}

/// Every vehicle texture dictionary's parent, by name hash, from the `txdRelationships` of the
/// game's `vehicles.meta` files.
pub fn vehicle_txd_parents(fs: &GameFs) -> HashMap<u32, u32> {
    let mut pairs = Vec::new();
    for &f in fs.copies(joaat_lower(b"vehicles"), FileKind::Meta) {
        if let Some(data) = fs.read(f) {
            let at =
                data.windows(18).position(|w| w == b"<txdRelationships>").unwrap_or(data.len());
            parent_pairs(&data[at..], &mut pairs);
        }
    }
    let mut out = HashMap::default();
    for (child, parent) in pairs {
        if child != parent {
            out.entry(child).or_insert(parent);
        }
    }
    out
}

fn xml_text<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let a = s.find(&open)? + open.len();
    let b = a + s[a..].find(&close)?;
    Some(s[a..b].trim()).filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_parents() {
        let xml = b"<CMapParentTxds><txdRelationships>\
            <Item><parent>vehshare</parent><child>vehshare_truck</child></Item>\
            <Item><parent>a</parent><child>b</child></Item>\
            </txdRelationships></CMapParentTxds>";
        let mut v = Vec::new();
        parent_pairs(xml, &mut v);
        assert_eq!(
            v,
            vec![
                (hash_name("vehshare_truck"), hash_name("vehshare")),
                (hash_name("b"), hash_name("a"))
            ]
        );
    }
}
