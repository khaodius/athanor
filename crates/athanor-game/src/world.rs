//! The world index: every archetype and every map file, read once at startup.

use athanor_formats::drawable::Aabb;
use athanor_formats::map::{ArchetypeKind, MapData, MapTypes};
use rayon::prelude::*;

use crate::fs::{FileKind, FileRef, GameFs};
use crate::hasher::HashMap;
use crate::txd::TxdRelations;

/// What the renderer and editor need from an archetype definition, copied out of its `.ytyp`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArchetypeInfo {
    pub name: u32,
    pub kind: ArchetypeKind,
    pub lod_dist: f32,
    pub flags: u32,
    pub aabb: Aabb,
    pub sphere_centre: [f32; 3],
    pub sphere_radius: f32,
    pub hd_texture_dist: f32,
    pub texture_dictionary: u32,
    pub drawable_dictionary: u32,
    pub physics_dictionary: u32,
    pub clip_dictionary: u32,
    pub asset_type: i32,
    pub asset_name: u32,
    pub time_flags: u32,
    pub ytyp: FileRef,
}

impl ArchetypeInfo {
    /// The asset holding the model: fragment, drawable or drawable dictionary, by type. When no
    /// file has the asset name, the archetype's own name is tried: a renamed custom map can
    /// leave its old asset name in the `.ytyp`, and the game still shows the model.
    pub fn asset(&self, fs: &GameFs) -> Option<(FileKind, FileRef)> {
        self.asset_in(|h, k| fs.find(h, k))
    }

    fn asset_in<F>(&self, find: impl Fn(u32, FileKind) -> Option<F>) -> Option<(FileKind, F)> {
        let name = if self.asset_name != 0 { self.asset_name } else { self.name };
        let try_ = |k: FileKind, h: u32| find(h, k).map(|f| (k, f));
        match self.asset_type {
            1 => try_(FileKind::Yft, name),
            2 => try_(FileKind::Ydr, name),
            3 => try_(FileKind::Ydd, self.drawable_dictionary),
            _ => None,
        }
        .or_else(|| try_(FileKind::Ydr, name))
        .or_else(|| try_(FileKind::Yft, name))
        .or_else(|| {
            (self.drawable_dictionary != 0)
                .then(|| try_(FileKind::Ydd, self.drawable_dictionary))
                .flatten()
        })
        .or_else(|| {
            if name == self.name {
                return None;
            }
            let (a, b) = match self.asset_type {
                1 => (FileKind::Yft, FileKind::Ydr),
                _ => (FileKind::Ydr, FileKind::Yft),
            };
            try_(a, self.name).or_else(|| try_(b, self.name))
        })
    }
}

/// A map file's header.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YmapInfo {
    pub name: u32,
    pub parent: u32,
    pub file: FileRef,
    pub flags: u32,
    pub content_flags: u32,
    pub streaming: Aabb,
    pub entities: Aabb,
    pub entity_count: u32,
}

/// The archetypes one `.ytyp` defines.
pub fn ytyp_archetypes(fs: &GameFs, f: FileRef) -> Vec<ArchetypeInfo> {
    let Some(res) = fs.resource(f) else { return Vec::new() };
    let Some(t) = MapTypes::from_ytyp(&res) else { return Vec::new() };
    t.archetypes()
        .map(|a| {
            let (c, r) = a.sphere();
            ArchetypeInfo {
                name: a.name(),
                kind: a.kind(),
                lod_dist: a.lod_dist(),
                flags: a.flags(),
                aabb: a.aabb(),
                sphere_centre: c,
                sphere_radius: r,
                hd_texture_dist: a.hd_texture_dist(),
                texture_dictionary: a.texture_dictionary(),
                drawable_dictionary: a.drawable_dictionary(),
                physics_dictionary: a.physics_dictionary(),
                clip_dictionary: a.clip_dictionary(),
                asset_type: a.asset_type(),
                asset_name: a.asset_name(),
                time_flags: a.time_flags().unwrap_or(0),
                ytyp: f,
            }
        })
        .collect()
}

/// Every archetype and map file of the game.
#[derive(Default, Clone)]
pub struct WorldIndex {
    pub archetypes: HashMap<u32, ArchetypeInfo>,
    pub ymaps: Vec<YmapInfo>,
    pub ymap_by_name: HashMap<u32, u32>,
    /// Interior archetypes and the `.ytyp` that defines them, for reading their contents.
    pub mlo: HashMap<u32, FileRef>,
    /// HD and parent texture dictionaries.
    pub txd: TxdRelations,
}

impl WorldIndex {
    /// Reads all `.ytyp` and `.ymap` files in parallel.
    pub fn build(fs: &GameFs) -> Self {
        let ytyps: Vec<(u32, FileRef)> = fs.files_of(FileKind::Ytyp).collect();
        let ymaps: Vec<(u32, FileRef)> = fs.files_of(FileKind::Ymap).collect();

        let archetypes: Vec<ArchetypeInfo> =
            ytyps.par_iter().flat_map_iter(|&(_, f)| ytyp_archetypes(fs, f)).collect();

        let mut ymap_infos: Vec<YmapInfo> = ymaps
            .par_iter()
            .filter_map(|&(_, f)| {
                let res = fs.resource(f)?;
                let m = MapData::from_ymap(&res)?;
                Some(YmapInfo {
                    name: m.name(),
                    parent: m.parent(),
                    file: f,
                    flags: m.flags(),
                    content_flags: m.content_flags(),
                    streaming: m.streaming_extents(),
                    entities: m.entities_extents(),
                    entity_count: m.entity_count() as u32,
                })
            })
            .collect();
        ymap_infos.sort_by_key(|y| y.name);

        let mut idx = WorldIndex::default();
        idx.archetypes.reserve(archetypes.len());
        for a in archetypes {
            if a.kind == ArchetypeKind::Mlo {
                idx.mlo.insert(a.name, a.ytyp);
            }
            idx.archetypes.insert(a.name, a);
        }
        // Archetypes that only older copies of a `.ytyp` define, for entities that still name
        // them. A patch can replace a `.ytyp` with one that drops archetypes along with the
        // maps placing them (the 2025 rework of the Vinewood hills mansion dropped
        // `hei_ch1_06e_mansion_1`); the game's own maps no longer place those, but FiveM
        // resources built against the earlier files do, ship their models and leave the
        // definitions to the game. Without them those models never loaded and the resource's
        // building and ground were missing. The current files' archetypes always win.
        let shadowed: Vec<FileRef> = ytyps
            .iter()
            .flat_map(|&(h, _)| {
                let c = fs.copies(h, FileKind::Ytyp);
                c[..c.len().saturating_sub(1)].iter().copied()
            })
            .collect();
        let older: Vec<ArchetypeInfo> =
            shadowed.par_iter().flat_map_iter(|&f| ytyp_archetypes(fs, f)).collect();
        for a in older.into_iter().rev() {
            if let std::collections::hash_map::Entry::Vacant(v) = idx.archetypes.entry(a.name) {
                if a.kind == ArchetypeKind::Mlo {
                    idx.mlo.entry(a.name).or_insert(a.ytyp);
                }
                v.insert(a);
            }
        }
        for (i, y) in ymap_infos.iter().enumerate() {
            idx.ymap_by_name.insert(y.name, i as u32);
        }
        idx.ymaps = ymap_infos;
        idx.txd = TxdRelations::build(fs);
        idx
    }

    /// This index with the archetypes of more `.ytyp` files over the game's, interiors
    /// included, as a project's loose files add them.
    pub fn with_ytyps(&self, fs: &GameFs, ytyps: &[FileRef]) -> Self {
        use rayon::prelude::*;
        let mut idx = self.clone();
        // A project can bring hundreds of ytyp files: read them in parallel, then apply them
        // in order so later files still win.
        let read: Vec<_> = ytyps.par_iter().map(|&f| ytyp_archetypes(fs, f)).collect();
        for list in read {
            for a in list {
                if a.kind == ArchetypeKind::Mlo {
                    idx.mlo.insert(a.name, a.ytyp);
                }
                idx.archetypes.insert(a.name, a);
            }
        }
        idx
    }

    pub fn archetype(&self, name: u32) -> Option<&ArchetypeInfo> {
        self.archetypes.get(&name)
    }

    pub fn ymap(&self, name: u32) -> Option<&YmapInfo> {
        self.ymap_by_name.get(&name).map(|&i| &self.ymaps[i as usize])
    }

    /// Map files whose streaming extents contain a point (horizontal test), parents included.
    pub fn ymaps_at(&self, p: [f32; 3]) -> impl Iterator<Item = &YmapInfo> {
        self.ymaps.iter().filter(move |y| {
            let s = &y.streaming;
            p[0] >= s.min[0] && p[0] <= s.max[0] && p[1] >= s.min[1] && p[1] <= s.max[1]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_falls_back_to_the_archetype_name() {
        // neox_sandypark_land: its `.ytyp` names an asset no file has, and the model is under
        // the archetype's name.
        let a = ArchetypeInfo {
            name: 0x56DC_3A28,
            kind: ArchetypeKind::Base,
            lod_dist: 5000.,
            flags: 32,
            aabb: Aabb { min: [0.; 3], max: [0.; 3] },
            sphere_centre: [0.; 3],
            sphere_radius: 0.,
            hd_texture_dist: 0.,
            texture_dictionary: 0,
            drawable_dictionary: 0,
            physics_dictionary: 0,
            clip_dictionary: 0,
            asset_type: 2,
            asset_name: 0x4CAE_7E6F,
            time_flags: 0,
            ytyp: FileRef { archive: 0, entry: 0 },
        };
        let files = |have: &'static [(u32, FileKind)]| {
            move |h: u32, k: FileKind| have.contains(&(h, k)).then_some(h)
        };
        assert_eq!(
            a.asset_in(files(&[(0x56DC_3A28, FileKind::Ydr)])),
            Some((FileKind::Ydr, a.name))
        );
        // The asset name wins while a file has it, whatever its kind.
        assert_eq!(
            a.asset_in(files(&[(0x56DC_3A28, FileKind::Ydr), (0x4CAE_7E6F, FileKind::Ydr)])),
            Some((FileKind::Ydr, a.asset_name))
        );
        assert_eq!(
            a.asset_in(files(&[(0x56DC_3A28, FileKind::Ydr), (0x4CAE_7E6F, FileKind::Yft)])),
            Some((FileKind::Yft, a.asset_name))
        );
        assert_eq!(a.asset_in(files(&[])), None);
    }
}
