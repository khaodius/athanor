//! Interior (MLO) archetype contents as CodeWalker's project window edits them: the interior's
//! own entities, its rooms, portals and entity sets, read out of a `CMloArchetypeDef` and
//! written back whole by [`crate::map_write::write_ytyp`].
//!
//! Entities are addressed as the game and CodeWalker number them: the interior's own entities
//! first, then each entity set's in set order ("child" indices). Rooms and portals refer to the
//! own entities by their index in that list (`attachedObjects`), entity sets give each of their
//! entities a room (`locations`). Every edit here keeps those cross references right, which
//! CodeWalker leaves to the user in a few places (removing a room orphans its entities and
//! leaves portals pointing at it).

use athanor_crypto::hash::joaat;

use crate::map::{CENTITYDEF, Entity, EntityFields, LodLevel, Mlo};
use crate::meta::{MStruct, Meta};
use crate::meta_write::{MetaWriter, Schema, UINT, write_array};

pub const CMLOROOMDEF: u32 = joaat(b"CMloRoomDef");
pub const CMLOPORTALDEF: u32 = joaat(b"CMloPortalDef");
pub const CMLOENTITYSET: u32 = joaat(b"CMloEntitySet");
/// Block type of 16-byte vectors (portal corners).
pub const VECTOR4: u32 = 0x33;

const ROOM_SIZE: usize = 112;
const PORTAL_SIZE: usize = 64;
const SET_SIZE: usize = 48;
const ENTITY_SIZE: usize = 128;

/// `CMloArchetypeDef` array offsets.
pub(crate) const AT_ENTITIES: usize = 152;
pub(crate) const AT_ROOMS: usize = 168;
pub(crate) const AT_PORTALS: usize = 184;
pub(crate) const AT_SETS: usize = 200;

/// The types writing edited interior contents needs infos for.
pub const MLO_TYPES: [u32; 4] = [CENTITYDEF, CMLOROOMDEF, CMLOPORTALDEF, CMLOENTITYSET];

/// `CEntityDef.flags` CodeWalker gives a new interior entity.
pub const NEW_ENTITY_FLAGS: u32 = 1_572_872;

/// One entity of an interior: its editable fields, and where it came from in the file as read
/// (its child index), so everything else it holds (guid, LOD level, extensions) is kept.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MloEntity {
    pub fields: EntityFields,
    pub source: Option<u32>,
    /// Read for showing the entity; written from the source's bytes, not from these.
    pub guid: u32,
    pub lod_level: LodLevel,
    pub tint: u32,
}

impl MloEntity {
    fn from_entity(e: &Entity<'_>, source: u32) -> Self {
        Self {
            fields: e.fields(),
            source: Some(source),
            guid: e.guid(),
            lod_level: e.lod_level(),
            tint: e.tint(),
        }
    }
}

impl MloEntity {
    /// A new interior entity with CodeWalker's defaults.
    pub fn new(archetype: u32, position: [f32; 3]) -> Self {
        Self {
            fields: EntityFields {
                archetype,
                flags: NEW_ENTITY_FLAGS,
                position,
                rotation: [0., 0., 0., 1.],
                scale_xy: 1.,
                scale_z: 1.,
                lod_dist: 200.,
                child_lod_dist: 0.,
            },
            source: None,
            guid: 0,
            lod_level: LodLevel::OrphanHd,
            tint: 0,
        }
    }
}

/// `CMloRoomDef`.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomFields {
    pub name: String,
    pub bb_min: [f32; 3],
    pub bb_max: [f32; 3],
    pub blend: f32,
    pub timecycle: u32,
    pub secondary_timecycle: u32,
    pub flags: u32,
    pub portal_count: u32,
    pub floor_id: i32,
    pub exterior_visibility_depth: i32,
    /// Own entities in the room, by index.
    pub attached: Vec<u32>,
}

impl RoomFields {
    /// A new room with CodeWalker's defaults.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            bb_min: [0.; 3],
            bb_max: [0.; 3],
            blend: 1.,
            timecycle: 0,
            secondary_timecycle: 0,
            flags: 96,
            portal_count: 0,
            floor_id: 0,
            exterior_visibility_depth: -1,
            attached: Vec::new(),
        }
    }

    pub fn read(r: &MStruct<'_>) -> Self {
        Self {
            name: r.char_ptr(8).to_string(),
            bb_min: r.vec3(32),
            bb_max: r.vec3(48),
            blend: r.f32(64),
            timecycle: r.u32(68),
            secondary_timecycle: r.u32(72),
            flags: r.u32(76),
            portal_count: r.u32(80),
            floor_id: r.i32(84),
            exterior_visibility_depth: r.i32(88),
            attached: r.u32s(96).collect(),
        }
    }

    /// Whether the bounds are a box (min below max on every axis, all finite).
    pub fn has_bounds(&self) -> bool {
        (0..3).all(|k| {
            self.bb_min[k].is_finite()
                && self.bb_max[k].is_finite()
                && self.bb_min[k] <= self.bb_max[k]
        }) && self.bb_min != self.bb_max
    }

    pub fn contains(&self, p: [f32; 3]) -> bool {
        self.has_bounds() && (0..3).all(|k| p[k] >= self.bb_min[k] && p[k] <= self.bb_max[k])
    }

    fn volume(&self) -> f32 {
        (0..3).map(|k| self.bb_max[k] - self.bb_min[k]).product()
    }

    fn write(&self, w: &mut MetaWriter, d: &mut [u8]) {
        put_f3(d, 32, self.bb_min);
        put_f3(d, 48, self.bb_max);
        put(d, 64, self.blend.to_le_bytes());
        put(d, 68, self.timecycle.to_le_bytes());
        put(d, 72, self.secondary_timecycle.to_le_bytes());
        put(d, 76, self.flags.to_le_bytes());
        put(d, 80, self.portal_count.to_le_bytes());
        put(d, 84, self.floor_id.to_le_bytes());
        put(d, 88, self.exterior_visibility_depth.to_le_bytes());
        if self.name.is_empty() {
            write_array(d, 8, 0, 0);
        } else {
            let p = w.add_string(&self.name);
            write_array(d, 8, p, self.name.len() + 1);
        }
        write_u32s(w, d, 96, &self.attached);
    }
}

/// `CMloPortalDef`.
#[derive(Debug, Clone, PartialEq)]
pub struct PortalFields {
    pub room_from: u32,
    pub room_to: u32,
    pub flags: u32,
    pub mirror_priority: u32,
    pub opacity: u32,
    pub audio_occlusion: u32,
    /// The portal's outline, usually four corners, in the interior's space.
    pub corners: Vec<[f32; 3]>,
    /// Own entities in the portal (doors, windows), by index.
    pub attached: Vec<u32>,
}

impl PortalFields {
    /// A new portal from room 1 to the limbo, a 1 m square, as CodeWalker makes one.
    pub fn new() -> Self {
        Self {
            room_from: 1,
            room_to: 0,
            flags: 0,
            mirror_priority: 0,
            opacity: 0,
            audio_occlusion: 0,
            corners: vec![[0., 0., 0.], [0., 0., 1.], [0., 1., 1.], [0., 1., 0.]],
            attached: Vec::new(),
        }
    }

    pub fn read(p: &MStruct<'_>) -> Self {
        let b = p.array_bytes(32, 16);
        let f = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        Self {
            room_from: p.u32(8),
            room_to: p.u32(12),
            flags: p.u32(16),
            mirror_priority: p.u32(20),
            opacity: p.u32(24),
            audio_occlusion: p.u32(28),
            corners: (0..b.len() / 16).map(|i| [f(i * 16), f(i * 16 + 4), f(i * 16 + 8)]).collect(),
            attached: p.u32s(48).collect(),
        }
    }

    /// The middle of the corners.
    pub fn centre(&self) -> [f32; 3] {
        let n = self.corners.len().max(1) as f32;
        let s = self.corners.iter().fold([0.; 3], |a, c| [a[0] + c[0], a[1] + c[1], a[2] + c[2]]);
        [s[0] / n, s[1] / n, s[2] / n]
    }

    fn write(&self, w: &mut MetaWriter, d: &mut [u8]) {
        put(d, 8, self.room_from.to_le_bytes());
        put(d, 12, self.room_to.to_le_bytes());
        put(d, 16, self.flags.to_le_bytes());
        put(d, 20, self.mirror_priority.to_le_bytes());
        put(d, 24, self.opacity.to_le_bytes());
        put(d, 28, self.audio_occlusion.to_le_bytes());
        // Padded to 16 bytes, the fourth float NaN, as CodeWalker writes them.
        let v: Vec<u8> = self
            .corners
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], f32::NAN])
            .flat_map(f32::to_le_bytes)
            .collect();
        let p = if v.is_empty() { 0 } else { w.add(VECTOR4, &v) };
        write_array(d, 32, p, self.corners.len());
        write_u32s(w, d, 48, &self.attached);
    }
}

impl Default for PortalFields {
    fn default() -> Self {
        Self::new()
    }
}

/// `CMloEntitySet`: entities an interior instance shows when it names the set.
#[derive(Debug, Clone, PartialEq)]
pub struct EntitySetFields {
    pub name: u32,
    /// Each entity's room.
    pub locations: Vec<u32>,
    pub entities: Vec<MloEntity>,
}

impl EntitySetFields {
    pub fn new(name: u32) -> Self {
        Self { name, locations: Vec::new(), entities: Vec::new() }
    }
}

/// Where an interior entity goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Room(usize),
    Portal(usize),
    /// An entity set, and the room the entity is in.
    Set(usize, u32),
}

/// What a child index refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Child {
    Own(usize),
    Set(usize, usize),
}

/// What removing a room, portal or set did to the rest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Removal {
    /// Entities moved to another room (the limbo, or a removed portal's room).
    pub entities_moved: usize,
    /// Entities removed with an entity set.
    pub entities_removed: usize,
    /// Portals removed with a room they led from or to.
    pub portals_removed: usize,
}

/// What recomputing room bounds did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BoundsReport {
    /// Rooms whose bounds changed.
    pub rooms: usize,
    /// Archetypes whose bounds were not known, by hash: their entities were left out.
    pub missing: Vec<u32>,
    /// The interior's bounds: every room's together.
    pub extent: Option<([f32; 3], [f32; 3])>,
}

/// An interior archetype's contents.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MloContents {
    pub entities: Vec<MloEntity>,
    pub rooms: Vec<RoomFields>,
    pub portals: Vec<PortalFields>,
    pub sets: Vec<EntitySetFields>,
    /// New archetype bounds (min, max) to write, once recomputed.
    pub archetype_bounds: Option<([f32; 3], [f32; 3])>,
}

impl MloContents {
    pub fn read(m: &Mlo<'_>) -> Self {
        let mut k = 0u32;
        let mut next = || {
            k += 1;
            k - 1
        };
        let entities: Vec<MloEntity> =
            m.entities().map(|e| MloEntity::from_entity(&e, next())).collect();
        let sets = m
            .entity_sets()
            .map(|s| EntitySetFields {
                name: s.u32(8),
                locations: s.u32s(16).collect(),
                entities: s
                    .struct_ptrs(32)
                    .map(|e| MloEntity::from_entity(&Entity(e), next()))
                    .collect(),
            })
            .collect();
        Self {
            entities,
            rooms: m.rooms().map(|r| RoomFields::read(&r)).collect(),
            portals: m.portals().map(|p| PortalFields::read(&p)).collect(),
            sets,
            archetype_bounds: None,
        }
    }

    /// Own entities and every set's.
    pub fn child_count(&self) -> usize {
        self.entities.len() + self.sets.iter().map(|s| s.entities.len()).sum::<usize>()
    }

    pub fn locate(&self, k: usize) -> Option<Child> {
        if k < self.entities.len() {
            return Some(Child::Own(k));
        }
        let mut k = k - self.entities.len();
        for (s, set) in self.sets.iter().enumerate() {
            if k < set.entities.len() {
                return Some(Child::Set(s, k));
            }
            k -= set.entities.len();
        }
        None
    }

    /// The child index of an entity.
    pub fn child_index(&self, c: Child) -> usize {
        match c {
            Child::Own(i) => i,
            Child::Set(s, i) => {
                self.entities.len()
                    + self.sets[..s].iter().map(|s| s.entities.len()).sum::<usize>()
                    + i
            }
        }
    }

    pub fn child(&self, k: usize) -> Option<&MloEntity> {
        match self.locate(k)? {
            Child::Own(i) => self.entities.get(i),
            Child::Set(s, i) => self.sets[s].entities.get(i),
        }
    }

    pub fn child_mut(&mut self, k: usize) -> Option<&mut MloEntity> {
        match self.locate(k)? {
            Child::Own(i) => self.entities.get_mut(i),
            Child::Set(s, i) => self.sets[s].entities.get_mut(i),
        }
    }

    /// Where a child is: its room, portal or set.
    pub fn place_of(&self, k: usize) -> Option<Place> {
        match self.locate(k)? {
            Child::Own(i) => {
                let i = i as u32;
                if let Some(r) = self.rooms.iter().position(|r| r.attached.contains(&i)) {
                    return Some(Place::Room(r));
                }
                self.portals.iter().position(|p| p.attached.contains(&i)).map(Place::Portal)
            }
            Child::Set(s, i) => {
                Some(Place::Set(s, self.sets[s].locations.get(i).copied().unwrap_or(0)))
            }
        }
    }

    /// The room a point of the interior's space is in: the smallest room past the limbo whose
    /// bounds hold it, else the limbo. `None` when there are no rooms.
    pub fn room_at(&self, p: [f32; 3]) -> Option<usize> {
        if self.rooms.is_empty() {
            return None;
        }
        let best = self
            .rooms
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, r)| r.contains(p))
            .min_by(|a, b| a.1.volume().total_cmp(&b.1.volume()))
            .map(|(i, _)| i);
        Some(best.unwrap_or(0))
    }

    /// Adds an entity; returns its child index.
    pub fn add_entity(&mut self, e: MloEntity, place: Place) -> Result<usize, String> {
        match place {
            Place::Room(r) => {
                if r >= self.rooms.len() {
                    return Err(format!(
                        "room {r} does not exist: the interior has {} rooms",
                        self.rooms.len()
                    ));
                }
                let i = self.entities.len();
                self.entities.push(e);
                self.rooms[r].attached.push(i as u32);
                Ok(i)
            }
            Place::Portal(p) => {
                if p >= self.portals.len() {
                    return Err(format!(
                        "portal {p} does not exist: the interior has {} portals",
                        self.portals.len()
                    ));
                }
                let i = self.entities.len();
                self.entities.push(e);
                self.portals[p].attached.push(i as u32);
                Ok(i)
            }
            Place::Set(s, room) => {
                if s >= self.sets.len() {
                    return Err(format!(
                        "entity set {s} does not exist: the interior has {} sets",
                        self.sets.len()
                    ));
                }
                let set = &mut self.sets[s];
                set.entities.push(e);
                set.locations.resize(set.entities.len() - 1, 0);
                set.locations.push(room);
                Ok(self.child_index(Child::Set(s, self.sets[s].entities.len() - 1)))
            }
        }
    }

    /// Removes an entity, keeping room and portal references to the others right.
    pub fn remove_child(&mut self, k: usize) -> Option<MloEntity> {
        match self.locate(k)? {
            Child::Own(i) => {
                let e = self.entities.remove(i);
                let i = i as u32;
                let fix = |v: &mut Vec<u32>| {
                    v.retain(|&o| o != i);
                    for o in v.iter_mut() {
                        if *o > i {
                            *o -= 1;
                        }
                    }
                };
                self.rooms.iter_mut().for_each(|r| fix(&mut r.attached));
                self.portals.iter_mut().for_each(|p| fix(&mut p.attached));
                Some(e)
            }
            Child::Set(s, i) => {
                let set = &mut self.sets[s];
                if i < set.locations.len() {
                    set.locations.remove(i);
                }
                Some(set.entities.remove(i))
            }
        }
    }

    /// Moves an entity to another room, portal or set; returns its new child index.
    pub fn move_child(&mut self, k: usize, place: Place) -> Result<usize, String> {
        if self.place_of(k) == Some(place) {
            return Ok(k);
        }
        let check = match place {
            Place::Room(r) => r < self.rooms.len(),
            Place::Portal(p) => p < self.portals.len(),
            Place::Set(s, _) => s < self.sets.len(),
        };
        if !check {
            return Err(format!("{place:?} does not exist in the interior"));
        }
        // Within the own list only the references move, so the index stays.
        if let (Some(Child::Own(i)), Place::Room(_) | Place::Portal(_)) = (self.locate(k), place) {
            let i = i as u32;
            self.rooms.iter_mut().for_each(|r| r.attached.retain(|&o| o != i));
            self.portals.iter_mut().for_each(|p| p.attached.retain(|&o| o != i));
            match place {
                Place::Room(r) => self.rooms[r].attached.push(i),
                Place::Portal(p) => self.portals[p].attached.push(i),
                Place::Set(..) => {}
            }
            return Ok(k);
        }
        let e = self.remove_child(k).ok_or("no such entity")?;
        self.add_entity(e, place)
    }

    pub fn add_room(&mut self, r: RoomFields) -> usize {
        self.rooms.push(r);
        self.update_portal_counts();
        self.rooms.len() - 1
    }

    /// Removes a room. Its entities move to the limbo (room 0), portals to or from it go, and
    /// later rooms' indices in portals and entity sets move down.
    pub fn remove_room(&mut self, r: usize) -> Option<Removal> {
        if r >= self.rooms.len() {
            return None;
        }
        let gone = self.rooms.remove(r);
        let mut out = Removal::default();
        if let Some(limbo) = self.rooms.first_mut() {
            out.entities_moved += gone.attached.len();
            limbo.attached.extend(gone.attached);
        }
        let r32 = r as u32;
        let before = self.portals.len();
        let mut kept = Vec::with_capacity(before);
        for mut p in std::mem::take(&mut self.portals) {
            if p.room_from == r32 || p.room_to == r32 {
                // The portal's entities stay in the interior, in the limbo.
                if let Some(limbo) = self.rooms.first_mut() {
                    out.entities_moved += p.attached.len();
                    limbo.attached.extend(&p.attached);
                }
                continue;
            }
            for x in [&mut p.room_from, &mut p.room_to] {
                if *x > r32 {
                    *x -= 1;
                }
            }
            kept.push(p);
        }
        out.portals_removed = before - kept.len();
        self.portals = kept;
        for s in &mut self.sets {
            for l in &mut s.locations {
                if *l == r32 {
                    *l = 0;
                    out.entities_moved += 1;
                } else if *l > r32 {
                    *l -= 1;
                }
            }
        }
        self.update_portal_counts();
        Some(out)
    }

    pub fn add_portal(&mut self, p: PortalFields) -> usize {
        self.portals.push(p);
        self.update_portal_counts();
        self.portals.len() - 1
    }

    /// Removes a portal; its entities move into the room it leads from.
    pub fn remove_portal(&mut self, i: usize) -> Option<Removal> {
        if i >= self.portals.len() {
            return None;
        }
        let p = self.portals.remove(i);
        let mut out = Removal::default();
        let room = (p.room_from as usize).min(self.rooms.len().saturating_sub(1));
        if let Some(r) = self.rooms.get_mut(room) {
            out.entities_moved = p.attached.len();
            r.attached.extend(p.attached);
        }
        self.update_portal_counts();
        Some(out)
    }

    pub fn add_set(&mut self, s: EntitySetFields) -> usize {
        self.sets.push(s);
        self.sets.len() - 1
    }

    /// Removes an entity set with its entities, as CodeWalker does.
    pub fn remove_set(&mut self, s: usize) -> Option<Removal> {
        (s < self.sets.len()).then(|| {
            let gone = self.sets.remove(s);
            Removal { entities_removed: gone.entities.len(), ..Default::default() }
        })
    }

    /// Sets each room's portal count from the portals that lead from or to it.
    pub fn update_portal_counts(&mut self) {
        for (i, r) in self.rooms.iter_mut().enumerate() {
            let i = i as u32;
            r.portal_count =
                self.portals.iter().filter(|p| p.room_from == i || p.room_to == i).count() as u32;
        }
    }

    /// Fits each room's bounds around its entities (own ones attached to it and set ones
    /// located in it), as CodeWalker's room bounds are made, and the interior's bounds around
    /// every room. `bounds_of` gives an archetype's model bounds. Rooms with no entities of
    /// known bounds keep theirs.
    pub fn recompute_bounds(
        &mut self,
        bounds_of: &dyn Fn(u32) -> Option<([f32; 3], [f32; 3])>,
    ) -> BoundsReport {
        let mut rep = BoundsReport::default();
        let mut boxes: Vec<Option<([f32; 3], [f32; 3])>> = vec![None; self.rooms.len()];
        let mut grow = |room: usize, e: &MloEntity, rep: &mut BoundsReport| {
            let Some(slot) = boxes.get_mut(room) else { return };
            let Some((mn, mx)) = bounds_of(e.fields.archetype) else {
                if !rep.missing.contains(&e.fields.archetype) {
                    rep.missing.push(e.fields.archetype);
                }
                return;
            };
            let (a, b) = entity_box(&e.fields, mn, mx);
            *slot = Some(match *slot {
                None => (a, b),
                Some((c, d)) => (min3(a, c), max3(b, d)),
            });
        };
        for (ri, r) in self.rooms.iter().enumerate() {
            for &k in &r.attached {
                if let Some(e) = self.entities.get(k as usize) {
                    grow(ri, e, &mut rep);
                }
            }
        }
        for s in &self.sets {
            for (i, e) in s.entities.iter().enumerate() {
                grow(s.locations.get(i).copied().unwrap_or(0) as usize, e, &mut rep);
            }
        }
        for (r, b) in self.rooms.iter_mut().zip(boxes) {
            if let Some((mn, mx)) = b
                && (r.bb_min != mn || r.bb_max != mx)
            {
                r.bb_min = mn;
                r.bb_max = mx;
                rep.rooms += 1;
            }
        }
        rep.extent = self.rooms.iter().filter(|r| r.has_bounds()).fold(None, |acc, r| {
            Some(match acc {
                None => (r.bb_min, r.bb_max),
                Some((a, b)) => (min3(a, r.bb_min), max3(b, r.bb_max)),
            })
        });
        if rep.extent.is_some() {
            self.archetype_bounds = rep.extent;
        }
        rep
    }

    /// Problems the game would trip on: references past the ends of the lists, and own
    /// entities in no room or portal (the game does not draw them).
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let n = self.entities.len() as u32;
        let rooms = self.rooms.len() as u32;
        for (i, r) in self.rooms.iter().enumerate() {
            for &k in r.attached.iter().filter(|&&k| k >= n) {
                out.push(format!(
                    "room {i} ({}) lists entity {k}, but the interior has {n}",
                    r.name
                ));
            }
        }
        for (i, p) in self.portals.iter().enumerate() {
            if p.room_from >= rooms || p.room_to >= rooms {
                out.push(format!(
                    "portal {i} leads from room {} to room {}, but the interior has {rooms} rooms",
                    p.room_from, p.room_to
                ));
            }
            if p.corners.len() < 3 {
                out.push(format!(
                    "portal {i} has {} corners; it needs at least 3",
                    p.corners.len()
                ));
            }
        }
        for (s, set) in self.sets.iter().enumerate() {
            if set.locations.len() != set.entities.len() {
                out.push(format!(
                    "entity set {s} has {} entities but {} locations",
                    set.entities.len(),
                    set.locations.len()
                ));
            }
            for &l in set.locations.iter().filter(|&&l| l >= rooms) {
                out.push(format!(
                    "entity set {s} places an entity in room {l}, past the last room"
                ));
            }
        }
        let mut placed = vec![false; self.entities.len()];
        for k in self
            .rooms
            .iter()
            .flat_map(|r| &r.attached)
            .chain(self.portals.iter().flat_map(|p| &p.attached))
        {
            if let Some(p) = placed.get_mut(*k as usize) {
                *p = true;
            }
        }
        let loose = placed.iter().filter(|p| !**p).count();
        if loose > 0 {
            out.push(format!(
                "{loose} entities are in no room or portal, so the game does not draw them"
            ));
        }
        out
    }

    /// Writes the contents over a `CMloArchetypeDef`'s bytes `d` (already copied into `w` with
    /// these arrays skipped). `src`'s entities (in child order) supply each kept entity's other
    /// bytes.
    pub(crate) fn write(
        &self,
        w: &mut MetaWriter,
        schema: &Schema,
        meta: Option<&Meta<'_>>,
        originals: &[MStruct<'_>],
        d: &mut [u8],
    ) {
        let entity = |w: &mut MetaWriter, e: &MloEntity| -> u32 {
            let src = e.source.and_then(|k| originals.get(k as usize));
            let (name, mut b) = match (src, meta) {
                (Some(o), Some(m)) => {
                    (o.name, w.copy_struct(schema, m, o.name, o.data, &|_| false))
                }
                _ => (CENTITYDEF, new_entity_bytes()),
            };
            e.fields.write(&mut b, 0);
            w.add(name, &b)
        };
        let own: Vec<u32> = self.entities.iter().map(|e| entity(w, e)).collect();
        let p = if own.is_empty() { 0 } else { w.add_pointers(&own) };
        write_array(d, AT_ENTITIES, p, own.len());

        let mut rooms = Vec::with_capacity(self.rooms.len() * ROOM_SIZE);
        for r in &self.rooms {
            let mut b = vec![0u8; ROOM_SIZE];
            r.write(w, &mut b);
            rooms.extend(b);
        }
        let p = if rooms.is_empty() { 0 } else { w.add(CMLOROOMDEF, &rooms) };
        write_array(d, AT_ROOMS, p, self.rooms.len());

        let mut portals = Vec::with_capacity(self.portals.len() * PORTAL_SIZE);
        for pt in &self.portals {
            let mut b = vec![0u8; PORTAL_SIZE];
            pt.write(w, &mut b);
            portals.extend(b);
        }
        let p = if portals.is_empty() { 0 } else { w.add(CMLOPORTALDEF, &portals) };
        write_array(d, AT_PORTALS, p, self.portals.len());

        let mut sets = Vec::with_capacity(self.sets.len() * SET_SIZE);
        for s in &self.sets {
            let mut b = vec![0u8; SET_SIZE];
            put(&mut b, 8, s.name.to_le_bytes());
            let mut locs = s.locations.clone();
            locs.resize(s.entities.len(), 0);
            write_u32s(w, &mut b, 16, &locs);
            let ents: Vec<u32> = s.entities.iter().map(|e| entity(w, e)).collect();
            let p = if ents.is_empty() { 0 } else { w.add_pointers(&ents) };
            write_array(&mut b, 32, p, ents.len());
            sets.extend(b);
        }
        let p = if sets.is_empty() { 0 } else { w.add(CMLOENTITYSET, &sets) };
        write_array(d, AT_SETS, p, self.sets.len());

        if let Some((mn, mx)) = self.archetype_bounds {
            let c = [(mn[0] + mx[0]) * 0.5, (mn[1] + mx[1]) * 0.5, (mn[2] + mx[2]) * 0.5];
            let r =
                ((mx[0] - c[0]).powi(2) + (mx[1] - c[1]).powi(2) + (mx[2] - c[2]).powi(2)).sqrt();
            put_f3(d, 32, mn);
            put_f3(d, 48, mx);
            put_f3(d, 64, c);
            put(d, 80, r.to_le_bytes());
        }
    }
}

/// A new `CEntityDef`'s bytes, as CodeWalker fills one in for an interior: no parent, an
/// orphan HD entity, required priority, full ambient occlusion.
fn new_entity_bytes() -> Vec<u8> {
    let mut e = vec![0u8; ENTITY_SIZE];
    put(&mut e, 72, (-1i32).to_le_bytes());
    put(&mut e, 84, 5u32.to_le_bytes());
    put(&mut e, 112, 255u32.to_le_bytes());
    put(&mut e, 116, 255u32.to_le_bytes());
    e
}

/// An entity's box in its parent's space: the archetype's box scaled, turned and moved. The
/// stored rotation of a non-interior entity is the inverse of its orientation.
pub fn entity_box(f: &EntityFields, mn: [f32; 3], mx: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let s = if f.scale_xy == 0. || f.scale_z == 0. {
        [1.; 3]
    } else {
        [f.scale_xy, f.scale_xy, f.scale_z]
    };
    let [x, y, z, w] = f.rotation;
    let q = [-x, -y, -z, w];
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for c in 0..8 {
        let p = [
            if c & 1 == 0 { mn[0] } else { mx[0] } * s[0],
            if c & 2 == 0 { mn[1] } else { mx[1] } * s[1],
            if c & 4 == 0 { mn[2] } else { mx[2] } * s[2],
        ];
        let r = rotate(q, p);
        let r = [r[0] + f.position[0], r[1] + f.position[1], r[2] + f.position[2]];
        lo = min3(lo, r);
        hi = max3(hi, r);
    }
    (lo, hi)
}

/// Turns `v` by the unit quaternion `q` (x, y, z, w).
pub fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = q;
    let n = (x * x + y * y + z * z + w * w).sqrt();
    let (x, y, z, w) = if n > 0. { (x / n, y / n, z / n, w / n) } else { (0., 0., 0., 1.) };
    // t = 2 (q.xyz x v); v' = v + w t + q.xyz x t
    let t = [2. * (y * v[2] - z * v[1]), 2. * (z * v[0] - x * v[2]), 2. * (x * v[1] - y * v[0])];
    [
        v[0] + w * t[0] + (y * t[2] - z * t[1]),
        v[1] + w * t[1] + (z * t[0] - x * t[2]),
        v[2] + w * t[2] + (x * t[1] - y * t[0]),
    ]
}

fn min3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])]
}

fn max3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])]
}

#[inline]
fn put<const N: usize>(d: &mut [u8], at: usize, b: [u8; N]) {
    if let Some(s) = d.get_mut(at..at + N) {
        s.copy_from_slice(&b);
    }
}

fn put_f3(d: &mut [u8], at: usize, v: [f32; 3]) {
    for k in 0..3 {
        put(d, at + k * 4, v[k].to_le_bytes());
    }
}

fn write_u32s(w: &mut MetaWriter, d: &mut [u8], at: usize, v: &[u32]) {
    let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
    let p = if v.is_empty() { 0 } else { w.add(UINT, &bytes) };
    write_array(d, at, p, v.len());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ent(a: u32, p: [f32; 3]) -> MloEntity {
        MloEntity::new(a, p)
    }

    fn contents() -> MloContents {
        let mut m = MloContents::default();
        m.add_room(RoomFields::new("limbo"));
        m.add_room(RoomFields::new("hall"));
        m.add_room(RoomFields::new("kitchen"));
        m.add_portal(PortalFields { room_from: 1, room_to: 0, ..PortalFields::new() });
        m.add_portal(PortalFields { room_from: 1, room_to: 2, ..PortalFields::new() });
        for (k, r) in [0usize, 1, 2, 1].into_iter().enumerate() {
            m.add_entity(ent(10 + k as u32, [k as f32, 0., 0.]), Place::Room(r)).unwrap();
        }
        m
    }

    #[test]
    fn portal_counts_follow_portals() {
        let m = contents();
        let c: Vec<u32> = m.rooms.iter().map(|r| r.portal_count).collect();
        assert_eq!(c, [1, 2, 1]);
    }

    #[test]
    fn removing_an_entity_fixes_room_references() {
        let mut m = contents();
        assert_eq!(m.rooms[1].attached, [1, 3]);
        m.remove_child(1).unwrap();
        assert_eq!(m.rooms[1].attached, [2]);
        assert_eq!(m.rooms[2].attached, [1]);
        assert_eq!(m.entities[2].fields.archetype, 13);
        assert!(m.problems().is_empty());
    }

    #[test]
    fn removing_a_room_keeps_entities_and_drops_its_portals() {
        let mut m = contents();
        m.add_set(EntitySetFields::new(7));
        m.add_entity(ent(99, [0.; 3]), Place::Set(0, 2)).unwrap();
        let r = m.remove_room(2).unwrap();
        assert_eq!(r.portals_removed, 1);
        assert_eq!(r.entities_moved, 2);
        assert_eq!(m.rooms.len(), 2);
        assert!(m.rooms[0].attached.contains(&2));
        assert_eq!(m.portals.len(), 1);
        assert_eq!(m.sets[0].locations, [0]);
        assert_eq!(m.rooms[1].portal_count, 1);
        assert!(m.problems().is_empty());
    }

    #[test]
    fn child_indices_cover_sets() {
        let mut m = contents();
        m.add_set(EntitySetFields::new(1));
        m.add_set(EntitySetFields::new(2));
        assert_eq!(m.add_entity(ent(50, [0.; 3]), Place::Set(1, 1)).unwrap(), 4);
        assert_eq!(m.add_entity(ent(51, [0.; 3]), Place::Set(0, 2)).unwrap(), 4);
        assert_eq!(m.child(5).unwrap().fields.archetype, 50);
        assert_eq!(m.place_of(4), Some(Place::Set(0, 2)));
        // Into a room from a set: the entity joins the own list.
        let k = m.move_child(5, Place::Room(2)).unwrap();
        assert_eq!(k, 4);
        assert_eq!(m.child(4).unwrap().fields.archetype, 50);
        assert_eq!(m.place_of(4), Some(Place::Room(2)));
        assert_eq!(m.child(5).unwrap().fields.archetype, 51);
        // Between rooms the index stays.
        assert_eq!(m.move_child(0, Place::Room(2)).unwrap(), 0);
        assert_eq!(m.place_of(0), Some(Place::Room(2)));
    }

    #[test]
    fn rooms_hold_points_and_bounds_fit_entities() {
        let mut m = contents();
        let unit = |_: u32| Some(([-0.5f32; 3], [0.5f32; 3]));
        let rep = m.recompute_bounds(&unit);
        assert_eq!(rep.rooms, 3);
        assert_eq!(m.rooms[1].bb_min, [0.5, -0.5, -0.5]);
        assert_eq!(m.rooms[1].bb_max, [3.5, 0.5, 0.5]);
        assert_eq!(m.room_at([2., 0., 0.]), Some(2));
        assert_eq!(m.room_at([3., 0., 0.]), Some(1));
        assert_eq!(m.room_at([30., 0., 0.]), Some(0));
        assert_eq!(rep.extent, Some(([-0.5, -0.5, -0.5], [3.5, 0.5, 0.5])));
        // A turned entity: 90 degrees about z, stored inverted.
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let mut e = ent(1, [0.; 3]);
        e.fields.rotation = [0., 0., -h, h];
        let (a, b) = entity_box(&e.fields, [-2., -1., 0.], [2., 1., 1.]);
        assert!((a[0] + 1.).abs() < 1e-5 && (b[1] - 2.).abs() < 1e-5);
        let missing = m.recompute_bounds(&|_| None);
        assert_eq!(missing.missing.len(), 4);
    }

    #[test]
    fn problems_are_named() {
        let mut m = contents();
        m.entities.push(ent(1, [0.; 3]));
        m.portals[0].room_to = 9;
        let p = m.problems();
        assert_eq!(p.len(), 2, "{p:?}");
    }

    #[test]
    fn writes_and_reads_back_through_a_ytyp() {
        use crate::map::{CMAPTYPES, CMLOARCHETYPEDEF, MapTypes};
        use crate::map_write::{YtypChanges, write_ytyp};
        use crate::meta::{Field, FieldType};
        use crate::meta_write::StructDef;
        use crate::res::Resource;

        let f = |name: &str, offset: u32, ty: u8, ref_index: i16, ref_key: u32| Field {
            name: if name.is_empty() { 0x100 } else { joaat(name.as_bytes()) },
            offset,
            ty: FieldType::from_code(ty),
            sub: 0,
            ref_index,
            ref_key,
        };
        let mut s = Schema::default();
        let mut def = |name: u32, key: u32, size: u32, fields: Vec<Field>| {
            s.structs.insert(name, StructDef { name, key, unknown: 0x400, size, fields });
        };
        def(
            CMAPTYPES,
            1,
            80,
            vec![f("", 0, 0x07, 0, 0), f("archetypes", 24, 0x52, 0, 0), f("name", 40, 0x4A, 0, 0)],
        );
        def(
            CMLOARCHETYPEDEF,
            2,
            240,
            vec![
                f("name", 88, 0x4A, 0, 0),
                f("", 0, 0x07, 0, 0),
                f("entities", 152, 0x52, 1, 0),
                f("", 0, 0x05, 0, CMLOROOMDEF),
                f("rooms", 168, 0x52, 3, 0),
                f("", 0, 0x05, 0, CMLOPORTALDEF),
                f("portals", 184, 0x52, 5, 0),
                f("", 0, 0x05, 0, CMLOENTITYSET),
                f("entitySets", 200, 0x52, 7, 0),
            ],
        );
        def(CENTITYDEF, 3, 128, vec![f("archetypeName", 8, 0x4A, 0, 0)]);
        def(CMLOROOMDEF, 4, 112, vec![]);
        def(CMLOPORTALDEF, 5, 64, vec![]);
        def(CMLOENTITYSET, 6, 48, vec![]);

        // An empty interior archetype to start from.
        let mut w = MetaWriter::new(CMAPTYPES, 80);
        let mut arch = vec![0u8; 240];
        put(&mut arch, 88, 777u32.to_le_bytes());
        let p = w.add(CMLOARCHETYPEDEF, &arch);
        let ptrs = w.add_pointers(&[p]);
        let mut root = vec![0u8; 80];
        write_array(&mut root, 24, ptrs, 1);
        w.set_root(&root);
        let src = w.finish(&s, "");

        let mut m = contents();
        m.add_set(EntitySetFields::new(joaat(b"set_a")));
        m.add_entity(ent(60, [1., 2., 3.]), Place::Set(0, 2)).unwrap();
        m.rooms[1].timecycle = 42;
        m.recompute_bounds(&|_| Some(([-0.5; 3], [0.5; 3])));
        let ch = YtypChanges { mlo_edits: vec![(0, m.clone())], ..Default::default() };
        let res = Resource::from_file(&src).unwrap();
        let out = write_ytyp(Some(&res), &s, &ch, 0).unwrap();

        let read = |bytes: &[u8]| {
            let res = Resource::from_file(bytes).unwrap();
            let t = MapTypes::from_ytyp(&res).unwrap();
            let a = t.archetypes().next().unwrap();
            assert_eq!(a.name(), 777);
            (MloContents::read(&a.mlo().unwrap()), a.aabb())
        };
        let (back, aabb) = read(&out);
        assert_eq!(back.rooms, m.rooms);
        assert_eq!(back.portals, m.portals);
        assert_eq!(back.sets[0].name, joaat(b"set_a"));
        assert_eq!(back.sets[0].locations, [2]);
        let arch: Vec<u32> =
            (0..back.child_count()).map(|k| back.child(k).unwrap().fields.archetype).collect();
        assert_eq!(arch, [10, 11, 12, 13, 60]);
        assert_eq!(back.entities[0].fields, m.entities[0].fields);
        assert_eq!((aabb.min, aabb.max), m.archetype_bounds.unwrap());

        // Edited again from itself: the kept entities' other bytes come across.
        let mut again = back.clone();
        again.remove_child(0).unwrap();
        let ch = YtypChanges { mlo_edits: vec![(0, again.clone())], ..Default::default() };
        let res = Resource::from_file(&out).unwrap();
        let out2 = write_ytyp(Some(&res), &s, &ch, 0).unwrap();
        let (b2, _) = read(&out2);
        assert_eq!(b2.entities.len(), 3);
        assert_eq!(b2.rooms[1].attached, [0, 2]);
        let res = Resource::from_file(&out2).unwrap();
        let t = MapTypes::from_ytyp(&res).unwrap();
        let e = t.archetypes().next().unwrap().mlo().unwrap().entities().next().unwrap();
        assert_eq!(e.0.i32(72), -1);
        assert_eq!(e.0.u32(112), 255);
    }
}
