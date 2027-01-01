//! The `.ytyp` files of a project as they are edited: their archetypes, what saving changes,
//! and the text of the archetype document's fields, as CodeWalker's ytyp and archetype panels
//! show them.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use athanor_crypto::hash::joaat;
use athanor_formats::map::{ArchetypeKind, MapTypes};
use athanor_formats::map_write::{ArchetypeFields, REQUIRED_TYPES, YtypChanges, write_ytyp};
use athanor_formats::meta::Meta;
use athanor_formats::meta_write::Schema;
use athanor_formats::res::Resource;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// One archetype of a ytyp.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchEntry {
    /// Stays the same while the file is open, whatever is added or removed around it.
    pub id: u64,
    pub fields: ArchetypeFields,
    pub kind: ArchetypeKind,
    /// The index in the file as last read or saved; none for one added since.
    pub source: Option<usize>,
    /// Changed since the file was last read or saved.
    pub edited: bool,
}

/// A ytyp file of the project, open for editing.
#[derive(Debug, Clone)]
pub struct YtypDoc {
    pub id: u64,
    /// The file as last read or saved; none for a new file.
    pub source: Option<Arc<Vec<u8>>>,
    /// The archetypes in `source`.
    source_count: usize,
    /// Kept ones first, in the file's order, then the added ones: the order saving writes.
    pub archetypes: Vec<ArchEntry>,
    /// `CMapTypes.name`, for a new file.
    pub name: u32,
    /// A write is under way.
    pub saving: bool,
}

/// What a save was made from, to mark the file saved once it is written.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub doc: u64,
    pub source: Option<Arc<Vec<u8>>>,
    pub changes: YtypChanges,
    pub name: u32,
    written: Vec<(u64, ArchetypeFields)>,
}

/// The hash of a file's name without its extension, as a ytyp's name.
pub fn name_hash(file: &str) -> u32 {
    let name = file.rsplit(['\\', '/']).next().unwrap_or(file);
    let stem = name.split('.').next().unwrap_or(name);
    joaat(stem.to_ascii_lowercase().as_bytes())
}

impl YtypDoc {
    /// A new, empty file.
    pub fn new(file: &str) -> Self {
        Self {
            id: next_id(),
            source: None,
            source_count: 0,
            archetypes: Vec::new(),
            name: name_hash(file),
            saving: false,
        }
    }

    /// Reads a file's bytes.
    pub fn read(bytes: Vec<u8>) -> Result<Self, String> {
        let res = Resource::from_file(&bytes).map_err(|e| e.to_string())?;
        let types = MapTypes::from_ytyp(&res).ok_or("not a ytyp: its root is not CMapTypes")?;
        let archetypes: Vec<ArchEntry> = types
            .archetypes()
            .enumerate()
            .map(|(i, a)| ArchEntry {
                id: next_id(),
                fields: a.fields(),
                kind: a.kind(),
                source: Some(i),
                edited: false,
            })
            .collect();
        let name = types.name();
        Ok(Self {
            id: next_id(),
            source_count: archetypes.len(),
            source: Some(Arc::new(bytes)),
            archetypes,
            name,
            saving: false,
        })
    }

    /// Unsaved changes: a new file, or archetypes edited, added or removed.
    pub fn has_changes(&self) -> bool {
        let kept = self.archetypes.iter().filter(|a| a.source.is_some()).count();
        self.source.is_none()
            || kept < self.source_count
            || self.archetypes.iter().any(|a| a.edited || a.source.is_none())
    }

    /// The changes to write over `source`.
    pub fn changes(&self) -> YtypChanges {
        let kept: std::collections::HashSet<usize> =
            self.archetypes.iter().filter_map(|a| a.source).collect();
        YtypChanges {
            edits: self
                .archetypes
                .iter()
                .filter(|a| a.edited)
                .filter_map(|a| a.source.map(|i| (i, a.fields)))
                .collect(),
            deleted: (0..self.source_count).filter(|i| !kept.contains(i)).collect(),
            added: self
                .archetypes
                .iter()
                .filter(|a| a.source.is_none())
                .map(|a| a.fields)
                .collect(),
            ..Default::default()
        }
    }

    pub fn get(&self, id: u64) -> Option<&ArchEntry> {
        self.archetypes.iter().find(|a| a.id == id)
    }

    /// Sets an archetype's fields. Returns whether anything changed.
    pub fn set(&mut self, id: u64, f: ArchetypeFields) -> bool {
        match self.archetypes.iter_mut().find(|a| a.id == id) {
            Some(a) if a.fields != f => {
                a.fields = f;
                a.edited = true;
                true
            }
            _ => false,
        }
    }

    /// Adds an archetype at the end; returns its id.
    pub fn add(&mut self, fields: ArchetypeFields) -> u64 {
        let id = next_id();
        self.archetypes.push(ArchEntry {
            id,
            fields,
            kind: ArchetypeKind::Base,
            source: None,
            edited: false,
        });
        id
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let n = self.archetypes.len();
        self.archetypes.retain(|a| a.id != id);
        self.archetypes.len() != n
    }

    /// What to write now.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            doc: self.id,
            source: self.source.clone(),
            changes: self.changes(),
            name: self.name,
            written: self.archetypes.iter().map(|a| (a.id, a.fields)).collect(),
        }
    }

    /// Marks what `snap` wrote as saved in `bytes`. Changes made while it was written stay
    /// unsaved.
    pub fn saved(&mut self, snap: &Snapshot, bytes: Arc<Vec<u8>>) {
        self.source = Some(bytes);
        self.source_count = snap.written.len();
        for a in &mut self.archetypes {
            match snap.written.iter().position(|(id, _)| *id == a.id) {
                Some(i) => {
                    a.source = Some(i);
                    a.edited = a.fields != snap.written[i].1;
                }
                None => a.source = None,
            }
        }
    }
}

/// Whether a schema has what writing a ytyp needs.
pub fn schema_complete(s: &Schema) -> bool {
    REQUIRED_TYPES.iter().all(|n| s.has(*n))
}

/// Whether `schema` with the source file's own infos is enough to write `snap`.
pub fn covered(snap: &Snapshot, schema: &Schema) -> bool {
    if schema_complete(schema) {
        return true;
    }
    let mut s = schema.clone();
    if let Some(b) = &snap.source
        && let Ok(r) = Resource::from_file(b)
    {
        s.absorb(&Meta::new(&r));
    }
    schema_complete(&s)
}

/// Writes `snap` to `path`, with `schema` (gathered from the game, if at all) and the source
/// file's own infos. Returns the bytes written.
pub fn write(snap: &Snapshot, schema: &Schema, path: &Path) -> Result<Vec<u8>, String> {
    let res = match &snap.source {
        Some(b) => Some(Resource::from_file(b).map_err(|e| e.to_string())?),
        None => None,
    };
    let mut s = schema.clone();
    if let Some(r) = &res {
        s.absorb(&Meta::new(r));
    }
    if !schema_complete(&s) {
        return Err(
            "the structure infos for CMapTypes and CBaseArchetypeDef were not found; open the game first"
                .into(),
        );
    }
    let bytes = write_ytyp(res.as_ref(), &s, &snap.changes, snap.name)
        .ok_or("the ytyp could not be written")?;
    athanor_settings::write_atomic(path, &bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// Archetypes for `.ydr` files, as CodeWalker's "New archetypes from YDR" makes them. Files
/// that cannot be read are listed with why.
pub fn from_ydrs(paths: &[std::path::PathBuf]) -> (Vec<(String, ArchetypeFields)>, Vec<String>) {
    let mut out = Vec::new();
    let mut failed = Vec::new();
    for p in paths {
        let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let read = std::fs::read(p).map_err(|e| e.to_string()).and_then(|b| {
            let res = Resource::from_file(&b).map_err(|e| e.to_string())?;
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let d = athanor_formats::drawable::Drawable::from_ydr(&res);
                ArchetypeFields::from_drawable(&stem, &d)
            }))
            .map_err(|_| "not a readable drawable".to_string())
        });
        match read {
            Ok(f) => out.push((stem.to_ascii_lowercase(), f)),
            Err(e) => failed.push(format!("{}: {e}", p.display())),
        }
    }
    (out, failed)
}

/// A hash as the archetype panel shows it: its name when known, else `0x` and its hex.
pub fn hash_text(hash: u32, known: Option<&str>) -> String {
    match (hash, known) {
        (0, _) => String::new(),
        (_, Some(n)) => n.to_string(),
        _ => format!("0x{hash:08X}"),
    }
}

/// A hash typed into a field: a number is taken as the hash itself, as CodeWalker does (`0x`
/// or `hash_` for hex), anything else is hashed lowercased. Returns the name when it was one.
pub fn parse_hash(text: &str) -> (u32, Option<String>) {
    let s = text.trim();
    if s.is_empty() {
        return (0, None);
    }
    let lower = s.to_ascii_lowercase();
    for prefix in ["0x", "hash_"] {
        if let Some(hex) = lower.strip_prefix(prefix)
            && let Ok(h) = u32::from_str_radix(hex, 16)
        {
            return (h, None);
        }
    }
    if let Ok(h) = s.parse::<u32>() {
        return (h, None);
    }
    (joaat(lower.as_bytes()), Some(lower))
}

pub fn float_text(v: f32) -> String {
    format!("{v}")
}

pub fn parse_float(text: &str) -> Result<f32, String> {
    text.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("\"{}\" is not a number", text.trim()))
}

pub fn vec3_text(v: [f32; 3]) -> String {
    format!("{}, {}, {}", v[0], v[1], v[2])
}

/// Three numbers, split by commas or spaces.
pub fn parse_vec3(text: &str) -> Result<[f32; 3], String> {
    let parts: Vec<&str> =
        text.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()).collect();
    if parts.len() != 3 {
        return Err(format!("\"{}\" is not three numbers", text.trim()));
    }
    let mut v = [0.; 3];
    for (o, p) in v.iter_mut().zip(parts) {
        *o = parse_float(p)?;
    }
    Ok(v)
}

pub fn flags_text(flags: u32) -> String {
    format!("0x{flags:08X}")
}

/// Flags in hex, with or without `0x`.
pub fn parse_flags(text: &str) -> Result<u32, String> {
    let s = text.trim();
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    if hex.is_empty() {
        return Ok(0);
    }
    u32::from_str_radix(hex, 16).map_err(|_| format!("\"{s}\" is not a hex number"))
}

/// `rage__fwArchetypeDef__eAssetType`, by value.
pub const ASSET_TYPES: [(i32, &str); 5] = [
    (0, "ASSET_TYPE_UNINITIALIZED"),
    (1, "ASSET_TYPE_FRAGMENT"),
    (2, "ASSET_TYPE_DRAWABLE"),
    (3, "ASSET_TYPE_DRAWABLEDICTIONARY"),
    (4, "ASSET_TYPE_ASSETLESS"),
];

pub fn asset_type_text(t: i32) -> String {
    ASSET_TYPES
        .iter()
        .find(|(v, _)| *v == t)
        .map_or_else(|| t.to_string(), |(_, n)| (*n).to_string())
}

pub fn kind_text(k: ArchetypeKind) -> &'static str {
    match k {
        ArchetypeKind::Base => "CBaseArchetypeDef",
        ArchetypeKind::Time => "CTimeArchetypeDef",
        ArchetypeKind::Mlo => "CMloArchetypeDef",
    }
}

/// The text fields of the archetype document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchField {
    Name,
    AssetName,
    TextureDict,
    DrawableDict,
    PhysicsDict,
    ClipDict,
    LodDist,
    HdTextureDist,
    Flags,
    SpecialAttribute,
    BbMin,
    BbMax,
    BsCentre,
    BsRadius,
}

impl ArchField {
    pub const ALL: [Self; 14] = [
        Self::Name,
        Self::AssetName,
        Self::TextureDict,
        Self::DrawableDict,
        Self::PhysicsDict,
        Self::ClipDict,
        Self::LodDist,
        Self::HdTextureDist,
        Self::Flags,
        Self::SpecialAttribute,
        Self::BbMin,
        Self::BbMax,
        Self::BsCentre,
        Self::BsRadius,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::AssetName => "Asset name",
            Self::TextureDict => "Texture dict",
            Self::DrawableDict => "Drawable dict",
            Self::PhysicsDict => "Physics dict",
            Self::ClipDict => "Clip dict",
            Self::LodDist => "LOD dist",
            Self::HdTextureDist => "HD texture dist",
            Self::Flags => "Flags (hex)",
            Self::SpecialAttribute => "Special attribute",
            Self::BbMin => "BB min",
            Self::BbMax => "BB max",
            Self::BsCentre => "BS centre",
            Self::BsRadius => "BS radius",
        }
    }

    fn hash(self, f: &mut ArchetypeFields) -> Option<&mut u32> {
        Some(match self {
            Self::Name => &mut f.name,
            Self::AssetName => &mut f.asset_name,
            Self::TextureDict => &mut f.texture_dictionary,
            Self::DrawableDict => &mut f.drawable_dictionary,
            Self::PhysicsDict => &mut f.physics_dictionary,
            Self::ClipDict => &mut f.clip_dictionary,
            _ => return None,
        })
    }

    /// The field's text; `name_of` names hashes.
    pub fn text(self, f: &ArchetypeFields, name_of: &dyn Fn(u32) -> Option<String>) -> String {
        let mut f = *f;
        if let Some(h) = self.hash(&mut f) {
            let h = *h;
            return hash_text(h, name_of(h).as_deref());
        }
        match self {
            Self::LodDist => float_text(f.lod_dist),
            Self::HdTextureDist => float_text(f.hd_texture_dist),
            Self::Flags => flags_text(f.flags),
            Self::SpecialAttribute => f.special_attribute.to_string(),
            Self::BbMin => vec3_text(f.bb_min),
            Self::BbMax => vec3_text(f.bb_max),
            Self::BsCentre => vec3_text(f.bs_centre),
            Self::BsRadius => float_text(f.bs_radius),
            _ => String::new(),
        }
    }

    /// Sets the field from its text. Returns a name the text hashed, to show it by later.
    pub fn apply(
        self,
        f: &mut ArchetypeFields,
        text: &str,
    ) -> Result<Option<(u32, String)>, String> {
        if let Some(slot) = self.hash(f) {
            let (h, name) = parse_hash(text);
            *slot = h;
            return Ok(name.map(|n| (h, n)));
        }
        match self {
            Self::LodDist => f.lod_dist = parse_float(text)?,
            Self::HdTextureDist => f.hd_texture_dist = parse_float(text)?,
            Self::Flags => f.flags = parse_flags(text)?,
            Self::SpecialAttribute => {
                f.special_attribute = text
                    .trim()
                    .parse()
                    .map_err(|_| format!("\"{}\" is not a whole number", text.trim()))?;
            }
            Self::BbMin => f.bb_min = parse_vec3(text)?,
            Self::BbMax => f.bb_max = parse_vec3(text)?,
            Self::BsCentre => f.bs_centre = parse_vec3(text)?,
            Self::BsRadius => f.bs_radius = parse_float(text)?,
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_from_text() {
        assert_eq!(parse_hash(""), (0, None));
        assert_eq!(parse_hash("0x0000002A"), (42, None));
        assert_eq!(parse_hash("hash_2a"), (42, None));
        assert_eq!(parse_hash("1234"), (1234, None));
        let (h, n) = parse_hash("Prop_Alien_Egg_01");
        assert_eq!(h, joaat(b"prop_alien_egg_01"));
        assert_eq!(n.as_deref(), Some("prop_alien_egg_01"));
        assert_eq!(hash_text(42, None), "0x0000002A");
        assert_eq!(hash_text(42, Some("x")), "x");
        assert_eq!(hash_text(0, None), "");
        assert_eq!(parse_hash(&hash_text(0xDEAD_BEEF, None)).0, 0xDEAD_BEEF);
    }

    #[test]
    fn numbers_from_text() {
        assert_eq!(parse_flags("0x20"), Ok(32));
        assert_eq!(parse_flags("20"), Ok(32));
        assert_eq!(parse_flags(&flags_text(0x8001_0020)), Ok(0x8001_0020));
        assert!(parse_flags("zz").is_err());
        assert_eq!(parse_vec3("1, -2.5 3"), Ok([1., -2.5, 3.]));
        assert_eq!(parse_vec3(&vec3_text([0.1, 2., -3.])), Ok([0.1, 2., -3.]));
        assert!(parse_vec3("1, 2").is_err());
        assert!(parse_float("nan").is_err());
        assert_eq!(parse_float(&float_text(60.)), Ok(60.));
    }

    #[test]
    fn fields_round_trip_through_text() {
        let mut f = ArchetypeFields::new(joaat(b"egg"));
        f.flags = 0x20;
        f.bb_min = [-1., -2., -3.];
        f.bs_radius = 4.5;
        f.special_attribute = 7;
        let names = |h: u32| (h == joaat(b"egg")).then(|| "egg".to_string());
        let mut g = ArchetypeFields::default();
        for k in ArchField::ALL {
            k.apply(&mut g, &k.text(&f, &names)).unwrap();
        }
        g.asset_type = f.asset_type;
        assert_eq!(f, g);
        let learned = ArchField::TextureDict.apply(&mut g, "My_Txd").unwrap();
        assert_eq!(learned, Some((joaat(b"my_txd"), "my_txd".into())));
        assert!(ArchField::LodDist.apply(&mut g, "far").is_err());
        assert_eq!(asset_type_text(2), "ASSET_TYPE_DRAWABLE");
    }

    fn schema() -> Schema {
        use athanor_formats::map::{CBASEARCHETYPEDEF, CMAPTYPES};
        use athanor_formats::meta::{Field, FieldType};
        use athanor_formats::meta_write::StructDef;
        let f = |name: &str, offset: u32, ty: u8| Field {
            name: if name.is_empty() { 0x100 } else { joaat(name.as_bytes()) },
            offset,
            ty: FieldType::from_code(ty),
            sub: 0,
            ref_index: 0,
            ref_key: 0,
        };
        let mut s = Schema::default();
        let fields = vec![f("", 0, 0x07), f("archetypes", 24, 0x52), f("name", 40, 0x4A)];
        s.structs.insert(
            CMAPTYPES,
            StructDef { name: CMAPTYPES, key: 1, unknown: 0x400, size: 80, fields },
        );
        s.structs.insert(
            CBASEARCHETYPEDEF,
            StructDef {
                name: CBASEARCHETYPEDEF,
                key: 2,
                unknown: 0x400,
                size: 144,
                fields: vec![],
            },
        );
        s
    }

    #[test]
    fn saves_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("athanor-ytyp-{}", std::process::id()));
        let path = dir.join("types1.ytyp");
        let mut d = YtypDoc::new("types1.ytyp");
        let a = d.add(ArchetypeFields::new(1));
        d.add(ArchetypeFields::new(2));
        let snap = d.snapshot();
        assert!(!covered(&snap, &Schema::default()));
        let bytes = write(&snap, &schema(), &path).unwrap();
        d.saved(&snap, Arc::new(bytes));

        let mut f = ArchetypeFields::new(9);
        f.flags = 0x20;
        d.set(a, f);
        let snap = d.snapshot();
        // The file's own infos are enough the second time.
        assert!(covered(&snap, &Schema::default()));
        let bytes = write(&snap, &Schema::default(), &path).unwrap();
        let back = YtypDoc::read(std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back.name, name_hash("types1"));
        let got: Vec<_> = back.archetypes.iter().map(|a| a.fields).collect();
        assert_eq!(got, [f, ArchetypeFields::new(2)]);
        assert_eq!(bytes, std::fs::read(&path).unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn names_from_files() {
        assert_eq!(name_hash("maps\\Types1.ytyp"), joaat(b"types1"));
    }

    #[test]
    fn changes_follow_edits() {
        let mut d = YtypDoc::new("types1.ytyp");
        assert!(d.has_changes());
        let a = d.add(ArchetypeFields::new(1));
        let b = d.add(ArchetypeFields::new(2));
        let ch = d.changes();
        assert_eq!(ch.added.len(), 2);
        assert!(ch.edits.is_empty() && ch.deleted.is_empty());

        // Saved: both are in the file now.
        let snap = d.snapshot();
        d.saved(&snap, Arc::new(Vec::new()));
        assert!(!d.has_changes());
        assert_eq!(d.get(b).unwrap().source, Some(1));

        let mut f = ArchetypeFields::new(3);
        f.lod_dist = 200.;
        assert!(d.set(b, f));
        assert!(!d.set(b, f));
        assert!(d.remove(a));
        let c = d.add(ArchetypeFields::new(4));
        let ch = d.changes();
        assert_eq!(ch.deleted, [0]);
        assert_eq!(ch.edits, [(1, f)]);
        assert_eq!(ch.added, [ArchetypeFields::new(4)]);

        // A change made while saving stays unsaved.
        let snap = d.snapshot();
        let mut g = f;
        g.lod_dist = 300.;
        d.set(c, g);
        let late = d.add(ArchetypeFields::new(5));
        d.saved(&snap, Arc::new(Vec::new()));
        assert_eq!(d.get(b).unwrap().source, Some(0));
        assert!(!d.get(b).unwrap().edited);
        assert_eq!(d.get(c).unwrap().source, Some(1));
        assert!(d.get(c).unwrap().edited);
        assert_eq!(d.get(late).unwrap().source, None);
        let ch = d.changes();
        assert_eq!(ch.edits, [(1, g)]);
        assert_eq!(ch.added.len(), 1);
        assert!(ch.deleted.is_empty());
    }
}
