//! Interior authoring, as CodeWalker's project window does it: an interior's rooms, portals and
//! entity sets edited, added and removed, entities added to, moved within and removed from the
//! interior, room bounds fitted to what the rooms hold. The interior's definition is changed,
//! so every placement of it shows the edit, and saving writes its `.ytyp` whole.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use athanor_formats::map::EntityFields;
use athanor_formats::mlo::{
    EntitySetFields, MloContents, MloEntity, Place, PortalFields, RoomFields,
};

use super::{Project, own_path};
use crate::assets::{Assets, EntityInst, MloData, child_local_fields, child_world_fields};
use crate::math::Vec3;
use crate::stream::{EntityRef, Streamer};

/// An interior being edited.
#[derive(Debug, Clone)]
pub(super) struct MloEdit {
    pub contents: MloContents,
    /// Changed since the last save.
    pub changed: bool,
}

/// The interiors being edited, by archetype, and the bytes of the project's own `.ytyp` files
/// as first read: entities are kept against those, so saving twice writes the same file.
#[derive(Debug, Clone, Default)]
pub(super) struct Interiors {
    pub edits: BTreeMap<u32, MloEdit>,
    bases: BTreeMap<(u32, u32), Arc<[u8]>>,
    /// Edits made, for the editor's count.
    pub count: usize,
}

/// One change to an interior.
#[derive(Debug, Clone, PartialEq)]
pub enum MloOp {
    /// Places an archetype at a point of the world in the interior: in `place`, or the room
    /// the point is in.
    AddEntity {
        archetype: u32,
        position: [f32; 3],
        place: Option<Place>,
    },
    /// Removes an entity, by its index in the interior (own entities, then each set's).
    RemoveEntity(u32),
    /// Moves an entity to another room, portal or entity set.
    MoveEntity(u32, Place),
    /// Adds a room: a copy of the one given (without its entities), or a new one.
    AddRoom(Option<usize>),
    SetRoom(usize, RoomFields),
    RemoveRoom(usize),
    /// Adds a portal: a copy of the one given (without its entities), or a new one.
    AddPortal(Option<usize>),
    SetPortal(usize, PortalFields),
    RemovePortal(usize),
    /// Adds an entity set by name hash.
    AddSet(u32),
    /// Renames an entity set.
    SetSetName(usize, u32),
    RemoveSet(usize),
    /// Fits every room's bounds around its entities, and the interior's around its rooms.
    RecomputeBounds,
}

/// What an interior change did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MloOutcome {
    /// The entity to select afterwards: one added or moved, by its new reference.
    pub select: Option<EntityRef>,
    /// The new item's index, for a room, portal or set added.
    pub index: Option<usize>,
    /// What happened beyond the change itself, for the editor to show.
    pub note: String,
}

/// The interior a selection is in or is, as the editor's Interior page shows it.
#[derive(Debug, Clone)]
pub struct InteriorView {
    /// The interior instance.
    pub instance: EntityRef,
    pub archetype: u32,
    pub name: String,
    pub contents: Arc<MloContents>,
    /// The selected entity's index in the interior, when it is one of its entities.
    pub child: Option<u32>,
    /// Where that entity is.
    pub place: Option<Place>,
    pub problems: Vec<String>,
    /// Changed since the last save.
    pub unsaved: bool,
}

impl Interiors {
    fn load(&mut self, assets: &Assets, arch: u32) -> Option<&mut MloEdit> {
        if !self.edits.contains_key(&arch) {
            let file = *assets.world.mlo.get(&arch)?;
            let contents = match own_path(assets, file) {
                Some(_) => {
                    let base = match self.bases.get(&(file.archive, file.entry)) {
                        Some(b) => b.clone(),
                        None => {
                            let b: Arc<[u8]> = assets.fs.read(file)?.into_owned().into();
                            self.bases.insert((file.archive, file.entry), b.clone());
                            b
                        }
                    };
                    let res = athanor_formats::Resource::from_file(&base).ok()?;
                    let t = athanor_formats::map::MapTypes::from_ytyp(&res)?;
                    let a = t.archetypes().find(|a| a.name() == arch)?;
                    MloContents::read(&a.mlo()?)
                }
                None => assets.read_mlo(arch)?,
            };
            self.edits.insert(arch, MloEdit { contents, changed: false });
        }
        self.edits.get_mut(&arch)
    }

    /// The file an interior's `.ytyp` is read from when saving: the project's own file as first
    /// read, else the game's.
    fn source(
        &self,
        assets: &Assets,
        file: athanor_game::FileRef,
    ) -> Option<athanor_formats::Resource<'static>> {
        match self.bases.get(&(file.archive, file.entry)) {
            Some(b) => athanor_formats::Resource::from_file(b).ok(),
            None => assets.fs.resource(file),
        }
    }
}

impl Project {
    /// An interior's contents as edited so far, read from its `.ytyp` the first time.
    pub fn mlo_contents(&mut self, assets: &Assets, arch: u32) -> Option<&MloContents> {
        self.interiors.load(assets, arch).map(|e| &e.contents)
    }

    /// Bumped by every interior edit, so views of the interiors know to be made again.
    pub fn interior_version(&self) -> usize {
        self.interiors.count
    }

    /// The Interior page's view of the interior `r` is in or is; `None` when it is neither, or
    /// the interior's definition cannot be read.
    pub fn interior_view(&self, streamer: &Streamer, r: EntityRef) -> Option<InteriorView> {
        let instance = r.instance();
        let inst = streamer.entity(instance).filter(|e| e.is_mlo)?;
        let arch = inst.archetype;
        let edit = self.interiors.edits.get(&arch);
        let contents = match edit {
            Some(e) => e.contents.clone(),
            None => streamer.assets.read_mlo(arch)?,
        };
        let child = r.interior_parts().map(|(_, k)| k);
        let place = child.and_then(|k| contents.place_of(k as usize));
        let name =
            streamer.assets.fs.name_of(arch).map_or_else(|| format!("{arch:#010x}"), str::to_owned);
        Some(InteriorView {
            instance,
            archetype: arch,
            name,
            problems: contents.problems(),
            contents: Arc::new(contents),
            child,
            place,
            unsaved: edit.is_some_and(|e| e.changed),
        })
    }

    /// Whether an interior has been edited.
    pub fn mlo_edited(&self, arch: u32) -> bool {
        self.interiors.edits.contains_key(&arch)
    }

    /// Records an interior entity's new fields, in the interior's own space.
    pub(super) fn set_interior_child(
        &mut self,
        assets: &Assets,
        arch: u32,
        k: u32,
        local: EntityFields,
    ) {
        if let Some(e) = self.interiors.load(assets, arch)
            && let Some(c) = e.contents.child_mut(k as usize)
        {
            c.fields = local;
            e.changed = true;
            self.interiors.count += 1;
        }
    }

    /// The loaded interior instance and room a point of the world is in: the instance whose
    /// rooms (past the limbo) hold it, the smallest room winning.
    pub fn interior_at(&self, streamer: &Streamer, p: Vec3) -> Option<(EntityRef, u32)> {
        let mut best: Option<(f32, EntityRef, u32)> = None;
        for (r, inst) in streamer.interior_instances() {
            let Some(m) = streamer.mlo(inst.archetype) else { continue };
            if m.rooms.is_empty() {
                continue;
            }
            let local = inst.transform.inverse_affine().transform_point(p);
            for room in &m.rooms {
                let inside = local.x >= room.min.x
                    && local.y >= room.min.y
                    && local.z >= room.min.z
                    && local.x <= room.max.x
                    && local.y <= room.max.y
                    && local.z <= room.max.z;
                let d = room.max - room.min;
                let v = d.x * d.y * d.z;
                if inside && best.is_none_or(|(bv, ..)| v < bv) {
                    best = Some((v, r, room.index));
                }
            }
        }
        best.map(|(_, r, i)| (r, i))
    }

    /// Makes a change to the interior an instance places. The instance is an interior instance,
    /// or an entity inside one.
    pub fn mlo_edit(
        &mut self,
        streamer: &mut Streamer,
        instance: EntityRef,
        op: MloOp,
    ) -> Result<MloOutcome, String> {
        let from_child = instance.interior_parts().map(|(_, k)| k as usize);
        let instance = instance.instance();
        let inst: EntityInst = *streamer
            .entity(instance)
            .filter(|e| e.is_mlo)
            .ok_or("the selection is not an interior or inside one")?;
        let arch = inst.archetype;
        let world = streamer.assets.world.clone();
        let name =
            streamer.assets.fs.name_of(arch).map_or_else(|| format!("{arch:#010x}"), str::to_owned);
        let assets = streamer.assets.clone();
        let edit = self.interiors.load(&assets, arch).ok_or_else(|| {
            format!("{name}: its definition (the .ytyp holding the interior) could not be read")
        })?;
        let c = &mut edit.contents;
        let at = |k: usize| EntityRef::interior(instance.ymap, instance.index, k as u32);
        let mut out = MloOutcome::default();
        match op {
            MloOp::AddEntity { archetype, position, place } => {
                let lod = world.archetype(archetype).map_or(200., |a| a.lod_dist.max(1.));
                let mut e = MloEntity::new(archetype, [0.; 3]);
                e.fields.lod_dist = lod;
                let wf = EntityFields { position, ..e.fields };
                e.fields = child_local_fields(&inst, wf);
                // New entities face the interior's way: no turn relative to it.
                e.fields.rotation = [0., 0., 0., 1.];
                // The room the point is in; else, as CodeWalker does, where the selected
                // entity of the interior is; else the limbo.
                let place = match place {
                    Some(p) => p,
                    None => match c.room_at(e.fields.position) {
                        Some(r) if r > 0 => Place::Room(r),
                        Some(r) => from_child.and_then(|k| c.place_of(k)).unwrap_or(Place::Room(r)),
                        None => {
                            return Err(format!(
                                "{name} has no rooms: add a room before adding entities"
                            ));
                        }
                    },
                };
                let k = c.add_entity(e, place)?;
                out.select = at(k);
                out.note = format!("added to {}", place_name(c, place));
            }
            MloOp::RemoveEntity(k) => {
                c.remove_child(k as usize).ok_or_else(|| format!("{name} has no entity {k}"))?;
            }
            MloOp::MoveEntity(k, place) => {
                let k = c.move_child(k as usize, place)?;
                out.select = at(k);
                out.note = format!("moved to {}", place_name(c, place));
            }
            MloOp::AddRoom(copy) => {
                let room = match copy.and_then(|i| c.rooms.get(i)) {
                    Some(r) => RoomFields { attached: Vec::new(), ..r.clone() },
                    None => RoomFields::new(&format!("NewRoom{}", c.rooms.len())),
                };
                out.index = Some(c.add_room(room));
            }
            MloOp::SetRoom(i, mut r) => {
                let old = c.rooms.get(i).ok_or_else(|| format!("{name} has no room {i}"))?;
                // Entities and portal counts are kept by the other operations.
                r.attached = old.attached.clone();
                c.rooms[i] = r;
                c.update_portal_counts();
            }
            MloOp::RemoveRoom(i) => {
                let r = c.remove_room(i).ok_or_else(|| format!("{name} has no room {i}"))?;
                out.note = removal_note(&r);
            }
            MloOp::AddPortal(copy) => {
                let p = match copy.and_then(|i| c.portals.get(i)) {
                    Some(p) => PortalFields { attached: Vec::new(), ..p.clone() },
                    None => {
                        // Between room 1 and the limbo, or the limbo and itself while there
                        // is no other room.
                        let mut p = PortalFields::new();
                        if c.rooms.len() < 2 {
                            p.room_from = 0;
                        }
                        p
                    }
                };
                out.index = Some(c.add_portal(p));
            }
            MloOp::SetPortal(i, mut p) => {
                let old = c.portals.get(i).ok_or_else(|| format!("{name} has no portal {i}"))?;
                p.attached = old.attached.clone();
                c.portals[i] = p;
                c.update_portal_counts();
            }
            MloOp::RemovePortal(i) => {
                let r = c.remove_portal(i).ok_or_else(|| format!("{name} has no portal {i}"))?;
                out.note = removal_note(&r);
            }
            MloOp::AddSet(n) => out.index = Some(c.add_set(EntitySetFields::new(n))),
            MloOp::SetSetName(i, n) => {
                c.sets.get_mut(i).ok_or_else(|| format!("{name} has no entity set {i}"))?.name = n;
            }
            MloOp::RemoveSet(i) => {
                let r = c.remove_set(i).ok_or_else(|| format!("{name} has no entity set {i}"))?;
                out.note = removal_note(&r);
            }
            MloOp::RecomputeBounds => {
                let rep =
                    c.recompute_bounds(&|h| world.archetype(h).map(|a| (a.aabb.min, a.aabb.max)));
                out.note = format!("{} rooms' bounds fitted", rep.rooms);
                if !rep.missing.is_empty() {
                    let names: Vec<String> = rep
                        .missing
                        .iter()
                        .take(8)
                        .map(|&h| {
                            assets.fs.name_of(h).map_or_else(|| format!("{h:#010x}"), str::to_owned)
                        })
                        .collect();
                    out.note += &format!(
                        "; {} archetypes have no known bounds and were left out: {}{}",
                        rep.missing.len(),
                        names.join(", "),
                        if rep.missing.len() > 8 { ", ..." } else { "" }
                    );
                }
                if let Some((mn, mx)) = rep.extent {
                    out.note += &format!(
                        "; interior bounds {:.1}, {:.1}, {:.1} to {:.1}, {:.1}, {:.1}",
                        mn[0], mn[1], mn[2], mx[0], mx[1], mx[2]
                    );
                }
            }
        }
        let problems = c.problems();
        if !problems.is_empty() {
            if !out.note.is_empty() {
                out.note += ". ";
            }
            out.note += &format!("Still to fix: {}", problems.join("; "));
        }
        edit.changed = true;
        let data = MloData::build(&edit.contents, &world);
        self.interiors.count += 1;
        streamer.replace_mlo(arch, data);
        streamer.pin(instance.ymap);
        log::info!(target: "athanor::mlo", "{name}: {}", if out.note.is_empty() { "edited" } else { &out.note });
        Ok(out)
    }

    /// An interior entity's fields in the world, for an entity just added or moved.
    pub fn interior_child_world(
        &mut self,
        streamer: &Streamer,
        r: EntityRef,
    ) -> Option<EntityFields> {
        let (_, k) = r.interior_parts()?;
        let inst = *streamer.entity(r.instance())?;
        let c = self.interiors.load(&streamer.assets, inst.archetype)?;
        Some(child_world_fields(&inst, c.contents.child(k as usize)?.fields))
    }

    /// Writes the `.ytyp` of every changed interior, all of a file's interiors together.
    pub(super) fn save_interiors(
        &mut self,
        assets: &Assets,
        dir: &Path,
    ) -> std::io::Result<Vec<PathBuf>> {
        let mut written = Vec::new();
        let mut by_file: BTreeMap<(u32, u32), Vec<u32>> = BTreeMap::new();
        for (&arch, e) in &self.interiors.edits {
            if !e.changed {
                continue;
            }
            let Some(&file) = assets.world.mlo.get(&arch) else { continue };
            by_file.entry((file.archive, file.entry)).or_default().push(arch);
        }
        let mut need = athanor_formats::map_write::REQUIRED_TYPES.to_vec();
        need.extend(athanor_formats::mlo::MLO_TYPES);
        for ((archive, entry), archs) in by_file {
            let file = athanor_game::FileRef { archive, entry };
            let name = assets.fs.name(file).into_owned();
            let Some(res) = self.interiors.source(assets, file) else {
                return Err(std::io::Error::other(format!("{name} could not be read")));
            };
            let Some(types) = athanor_formats::map::MapTypes::from_ytyp(&res) else {
                return Err(std::io::Error::other(format!("{name} is not a .ytyp")));
            };
            let mut ch = athanor_formats::map_write::YtypChanges::default();
            for (ai, a) in types.archetypes().enumerate() {
                if archs.contains(&a.name())
                    && let Some(e) = self.interiors.edits.get(&a.name())
                {
                    ch.mlo_edits.push((ai, e.contents.clone()));
                }
            }
            self.schema.absorb(&athanor_formats::meta::Meta::new(&res));
            if !self.ensure_schema(assets, &need) {
                return Err(std::io::Error::other(format!(
                    "{name}: the structure infos for interiors (rooms, portals, entity sets) were not found in the game's files"
                )));
            }
            let bytes = athanor_formats::map_write::write_ytyp(Some(&res), &self.schema, &ch, 0)
                .ok_or_else(|| std::io::Error::other(format!("{name} could not be written")))?;
            let path = own_path(assets, file).unwrap_or_else(|| dir.join(&name));
            std::fs::write(&path, bytes)?;
            for a in archs {
                if let Some(e) = self.interiors.edits.get_mut(&a) {
                    e.changed = false;
                    let problems = e.contents.problems();
                    if !problems.is_empty() {
                        let n = assets
                            .fs
                            .name_of(a)
                            .map_or_else(|| format!("{a:#010x}"), str::to_owned);
                        self.save_notes.push(format!("{n}: {}", problems.join("; ")));
                    }
                }
            }
            written.push(path);
        }
        Ok(written)
    }

    pub(super) fn interiors_unsaved(&self) -> bool {
        self.interiors.edits.values().any(|e| e.changed)
    }
}

fn place_name(c: &MloContents, p: Place) -> String {
    match p {
        Place::Room(r) => {
            let n = c.rooms.get(r).map_or("", |r| r.name.as_str());
            format!("room {r} ({n})")
        }
        Place::Portal(i) => format!("portal {i}"),
        Place::Set(s, r) => format!("entity set {s}, room {r}"),
    }
}

fn removal_note(r: &athanor_formats::mlo::Removal) -> String {
    let mut v = Vec::new();
    if r.entities_moved > 0 {
        v.push(format!("{} entities moved to the limbo or the portal's room", r.entities_moved));
    }
    if r.entities_removed > 0 {
        v.push(format!("{} entities removed with the set", r.entities_removed));
    }
    if r.portals_removed > 0 {
        v.push(format!("{} portals to or from the room removed", r.portals_removed));
    }
    v.join(", ")
}
