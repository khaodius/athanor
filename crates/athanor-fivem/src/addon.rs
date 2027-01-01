//! Vehicle and weapon packs: their data files read across a workspace and checked against one
//! another and the streamed files, the way the game links them when a resource starts.
//!
//! A vehicle is a `vehicles.meta` entry naming its model (`<model>.yft`, `<model>_hi.yft`), its
//! texture dictionary, its handling (`handling.meta`) and, through `carvariations.meta`, its
//! colours, mod kits (`carcols.meta`) and siren settings. A weapon is a `weapons.meta` entry
//! naming its model (`.ydr`), which `weaponarchetypes.meta` must register, and the components
//! (`weaponcomponents.meta`) it takes. A broken link fails quietly in game: the model does not
//! exist, the car drives on default handling, spawns black, shows another car's mods, or the
//! weapon is invisible. Each finding says which, and how to fix it.
//!
//! Nothing here needs the game; given a lookup into it, names the game itself provides are not
//! reported as missing.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::Severity;
use crate::manifest;
use crate::workspace::Workspace;
use crate::xml::{self, Doc, El};

/// What a data file holds, by its root element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Table {
    VehicleLayouts,
    Handling,
    Vehicles,
    Carcols,
    Variations,
    WeaponComponents,
    WeaponArchetypes,
    WeaponAnimations,
    Weapons,
    Loadouts,
    Pickups,
    Explosions,
    Peds,
}

impl Table {
    pub const ALL: [Table; 13] = [
        Self::VehicleLayouts,
        Self::Handling,
        Self::Vehicles,
        Self::Carcols,
        Self::Variations,
        Self::WeaponComponents,
        Self::WeaponArchetypes,
        Self::WeaponAnimations,
        Self::Weapons,
        Self::Loadouts,
        Self::Pickups,
        Self::Explosions,
        Self::Peds,
    ];

    /// The table a root element names.
    pub fn of_root(root: &str) -> Option<Self> {
        let r = root.to_ascii_lowercase();
        Some(match r.as_str() {
            "cvehiclemetadatamgr" => Self::VehicleLayouts,
            "chandlingdatamgr" => Self::Handling,
            "cvehiclemodelinfo__initdatalist" => Self::Vehicles,
            "cvehiclemodelinfovarglobal" => Self::Carcols,
            "cvehiclemodelinfovariation" => Self::Variations,
            "cweaponcomponentinfoblob" => Self::WeaponComponents,
            "cweaponmodelinfo__initdatalist" => Self::WeaponArchetypes,
            "cweaponanimationssets" => Self::WeaponAnimations,
            "cweaponinfoblob" => Self::Weapons,
            "cpedinventoryloadoutmanager" => Self::Loadouts,
            "cpickupdatamanager" => Self::Pickups,
            "cexplosioninfomanager" => Self::Explosions,
            "cpedmodelinfo__initdatalist" => Self::Peds,
            _ => return None,
        })
    }

    /// The `data_file` type that loads it.
    pub const fn data_kind(self) -> &'static str {
        match self {
            Self::VehicleLayouts => "VEHICLE_LAYOUTS_FILE",
            Self::Handling => "HANDLING_FILE",
            Self::Vehicles => "VEHICLE_METADATA_FILE",
            Self::Carcols => "CARCOLS_FILE",
            Self::Variations => "VEHICLE_VARIATION_FILE",
            Self::WeaponComponents => "WEAPONCOMPONENTSINFO_FILE",
            Self::WeaponArchetypes => "WEAPON_METADATA_FILE",
            Self::WeaponAnimations => "WEAPON_ANIMATIONS_FILE",
            Self::Weapons => "WEAPONINFO_FILE",
            Self::Loadouts => "LOADOUTS_FILE",
            Self::Pickups => "DLC_WEAPON_PICKUPS",
            Self::Explosions => "EXPLOSION_INFO_FILE",
            Self::Peds => "PED_METADATA_FILE",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::VehicleLayouts => "vehicle layouts",
            Self::Handling => "handling",
            Self::Vehicles => "vehicles",
            Self::Carcols => "carcols",
            Self::Variations => "carvariations",
            Self::WeaponComponents => "weapon components",
            Self::WeaponArchetypes => "weapon archetypes",
            Self::WeaponAnimations => "weapon animations",
            Self::Weapons => "weapons",
            Self::Loadouts => "loadouts",
            Self::Pickups => "pickups",
            Self::Explosions => "explosions",
            Self::Peds => "peds",
        }
    }

    pub const fn is_vehicle(self) -> bool {
        matches!(
            self,
            Self::VehicleLayouts
                | Self::Handling
                | Self::Vehicles
                | Self::Carcols
                | Self::Variations
        )
    }

    pub const fn is_weapon(self) -> bool {
        matches!(
            self,
            Self::WeaponComponents
                | Self::WeaponArchetypes
                | Self::WeaponAnimations
                | Self::Weapons
                | Self::Loadouts
                | Self::Pickups
        )
    }
}

/// The table a data file holds, read from its root element. `None` for anything else.
pub fn sniff(bytes: &[u8]) -> Option<Table> {
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)).ok()?;
    Table::of_root(xml::root_name(text)?)
}

/// Where a definition is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct At {
    /// Index into the workspace's resources.
    pub resource: usize,
    pub path: PathBuf,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub struct VehicleDef {
    pub model: String,
    pub txd: String,
    pub handling: String,
    pub game_name: String,
    pub class: String,
    pub layout: String,
    pub at: At,
}

#[derive(Debug, Clone)]
pub struct HandlingDef {
    pub name: String,
    pub at: At,
}

#[derive(Debug, Clone)]
pub struct KitDef {
    pub name: String,
    pub id: Option<u32>,
    /// Visible mods' model names.
    pub mods: Vec<String>,
    pub at: At,
}

#[derive(Debug, Clone)]
pub struct SirenDef {
    pub id: u32,
    pub name: String,
    pub at: At,
}

#[derive(Debug, Clone)]
pub struct VariationDef {
    pub model: String,
    pub kits: Vec<String>,
    pub siren: Option<u32>,
    pub colours: usize,
    pub at: At,
}

#[derive(Debug, Clone)]
pub struct WeaponDef {
    pub name: String,
    pub model: String,
    /// Component names its attach points take.
    pub components: Vec<String>,
    pub at: At,
}

#[derive(Debug, Clone)]
pub struct ComponentDef {
    pub name: String,
    pub model: String,
    pub at: At,
}

#[derive(Debug, Clone)]
pub struct WeaponModelDef {
    pub model: String,
    pub txd: String,
    pub at: At,
}

/// A data file read.
#[derive(Debug, Clone)]
pub struct DataFile {
    pub resource: usize,
    pub path: PathBuf,
    /// Relative to the resource, `/` separated, lowercase.
    pub rel: String,
    pub table: Table,
    /// The XML does not close cleanly: the game stops reading it at the break.
    pub broken: bool,
}

/// Every vehicle and weapon definition of a workspace, in load order.
#[derive(Debug, Clone, Default)]
pub struct Defs {
    pub files: Vec<DataFile>,
    pub vehicles: Vec<VehicleDef>,
    pub handling: Vec<HandlingDef>,
    pub kits: Vec<KitDef>,
    pub sirens: Vec<SirenDef>,
    pub variations: Vec<VariationDef>,
    pub weapons: Vec<WeaponDef>,
    pub components: Vec<ComponentDef>,
    pub weapon_models: Vec<WeaponModelDef>,
    /// `.meta` files that hold no table read here, or are not text.
    pub skipped: usize,
}

fn s(v: Option<&str>) -> String {
    v.unwrap_or("").trim().to_string()
}

fn num(v: Option<&str>) -> Option<u32> {
    let v = v?.trim();
    match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => v.parse::<i64>().ok().map(|n| n as u32),
    }
}

impl Defs {
    /// Reads one data file's definitions. Returns its table, or `None` when it holds none of
    /// the tables read here.
    pub fn add(&mut self, resource: usize, path: &Path, rel: &str, bytes: &[u8]) -> Option<Table> {
        let text =
            std::str::from_utf8(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)).ok()?;
        let table = Table::of_root(xml::root_name(text)?)?;
        let doc = Doc::parse(text);
        self.files.push(DataFile {
            resource,
            path: path.to_path_buf(),
            rel: rel.to_string(),
            table,
            broken: doc.broken,
        });
        let Some(root) = doc.root() else { return Some(table) };
        let at = |e: &El| At { resource, path: path.to_path_buf(), line: e.line() };
        match table {
            Table::Vehicles => {
                for i in root.items("InitDatas") {
                    let model = s(i.child_text("modelName"));
                    if model.is_empty() {
                        continue;
                    }
                    self.vehicles.push(VehicleDef {
                        txd: s(i.child_text("txdName")),
                        handling: s(i.child_text("handlingId")),
                        game_name: s(i.child_text("gameName")),
                        class: s(i.child_text("vehicleClass")),
                        layout: s(i.child_text("layout")),
                        model,
                        at: at(&i),
                    });
                }
            }
            Table::Handling => {
                for i in root.items("HandlingData") {
                    let name = s(i.child_text("handlingName"));
                    if !name.is_empty() {
                        self.handling.push(HandlingDef { name, at: at(&i) });
                    }
                }
            }
            Table::Carcols => {
                for k in root.items("Kits") {
                    let name = s(k.child_text("kitName"));
                    if name.is_empty() {
                        continue;
                    }
                    let mods = k
                        .items("visibleMods")
                        .iter()
                        .map(|m| s(m.child_text("modelName")))
                        .filter(|m| !m.is_empty())
                        .collect();
                    self.kits.push(KitDef { name, id: num(k.child_value("id")), mods, at: at(&k) });
                }
                for r in root.items("Sirens") {
                    if let Some(id) = num(r.child_value("id")) {
                        self.sirens.push(SirenDef {
                            id,
                            name: s(r.child_text("name")),
                            at: at(&r),
                        });
                    }
                }
            }
            Table::Variations => {
                for v in root.items("variationData") {
                    let model = s(v.child_text("modelName"));
                    if model.is_empty() {
                        continue;
                    }
                    let kits = v
                        .items("kits")
                        .iter()
                        .map(|k| k.text().trim().to_string())
                        .filter(|k| !k.is_empty())
                        .collect();
                    self.variations.push(VariationDef {
                        model,
                        kits,
                        siren: num(v.child_value("sirenSettings")),
                        colours: v.items("colors").len(),
                        at: at(&v),
                    });
                }
            }
            Table::Weapons => {
                for e in root.descendants() {
                    if !e.name().eq_ignore_ascii_case("Item")
                        || !e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("CWeaponInfo"))
                    {
                        continue;
                    }
                    let name = s(e.child_text("Name"));
                    if name.is_empty() {
                        continue;
                    }
                    let mut components = Vec::new();
                    for ap in e.items("AttachPoints") {
                        for c in ap.items("Components") {
                            if let Some(n) = c.child_text("Name") {
                                components.push(n.trim().to_string());
                            }
                        }
                    }
                    self.weapons.push(WeaponDef {
                        name,
                        model: s(e.child_text("Model")),
                        components,
                        at: at(&e),
                    });
                }
            }
            Table::WeaponComponents => {
                for e in root.descendants() {
                    let is_component = e.name().eq_ignore_ascii_case("Item")
                        && e.attr("type").is_some_and(|t| t.starts_with("CWeaponComponent"));
                    if !is_component {
                        continue;
                    }
                    let name = s(e.child_text("Name"));
                    if !name.is_empty() {
                        self.components.push(ComponentDef {
                            name,
                            model: s(e.child_text("Model")),
                            at: at(&e),
                        });
                    }
                }
            }
            Table::WeaponArchetypes => {
                for i in root.items("InitDatas") {
                    let model = s(i.child_text("modelName"));
                    if !model.is_empty() {
                        self.weapon_models.push(WeaponModelDef {
                            model,
                            txd: s(i.child_text("txdName")),
                            at: at(&i),
                        });
                    }
                }
            }
            _ => {}
        }
        Some(table)
    }

    fn extend(&mut self, o: Defs) {
        self.files.extend(o.files);
        self.vehicles.extend(o.vehicles);
        self.handling.extend(o.handling);
        self.kits.extend(o.kits);
        self.sirens.extend(o.sirens);
        self.variations.extend(o.variations);
        self.weapons.extend(o.weapons);
        self.components.extend(o.components);
        self.weapon_models.extend(o.weapon_models);
        self.skipped += o.skipped;
    }

    /// The data files of one resource: every `.meta` and `.xml` outside `stream/`.
    pub fn read_resource(resource: usize, root: &Path) -> Defs {
        let items: Vec<manifest::Item> = manifest::list(root)
            .into_iter()
            .filter(|i| !i.rel.starts_with("stream/") && !i.rel.contains("/stream/"))
            .filter(|i| i.rel.ends_with(".meta") || i.rel.ends_with(".xml"))
            .collect();
        let parts: Vec<Defs> = items
            .par_iter()
            .map(|i| {
                let mut d = Defs::default();
                match std::fs::read(&i.path) {
                    Ok(b) => {
                        if d.add(resource, &i.path, &i.rel, &b).is_none()
                            && i.rel.ends_with(".meta")
                        {
                            d.skipped += 1;
                        }
                    }
                    Err(_) => d.skipped += 1,
                }
                d
            })
            .collect();
        let mut out = Defs::default();
        for p in parts {
            out.extend(p);
        }
        out
    }

    /// The data files of every enabled resource, in load order.
    pub fn read(ws: &Workspace) -> Defs {
        let parts: Vec<Defs> = ws
            .resources
            .par_iter()
            .enumerate()
            .filter(|(_, r)| r.enabled)
            .map(|(i, r)| Defs::read_resource(i, &r.root))
            .collect();
        let mut out = Defs::default();
        for p in parts {
            out.extend(p);
        }
        out
    }

    /// The vehicles and weapons a resource defines.
    pub fn counts(&self, resource: usize) -> (usize, usize) {
        (
            self.vehicles.iter().filter(|v| v.at.resource == resource).count(),
            self.weapons.iter().filter(|w| w.at.resource == resource).count(),
        )
    }
}

/// What a finding is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    BrokenFile,
    MissingModel,
    UndeclaredVehicle,
    MissingHiModel,
    MissingTextures,
    MissingHandling,
    MissingVariation,
    UnknownKit,
    KitIdClash,
    SirenIdClash,
    MissingModPart,
    DuplicateVehicle,
    DuplicateHandling,
    OrphanVariation,
    MissingWeaponModel,
    MissingWeaponArchetype,
    UnknownComponent,
    MissingComponentModel,
    DuplicateWeapon,
    DuplicateComponent,
}

impl Kind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::BrokenFile => "broken data file",
            Self::MissingModel => "missing model",
            Self::UndeclaredVehicle => "vehicle without metadata",
            Self::MissingHiModel => "no high-detail model",
            Self::MissingTextures => "missing textures",
            Self::MissingHandling => "missing handling",
            Self::MissingVariation => "no carvariations entry",
            Self::UnknownKit => "unknown mod kit",
            Self::KitIdClash => "mod kit id clash",
            Self::SirenIdClash => "siren id clash",
            Self::MissingModPart => "missing mod part",
            Self::DuplicateVehicle => "vehicle defined twice",
            Self::DuplicateHandling => "handling defined twice",
            Self::OrphanVariation => "carvariations for no vehicle",
            Self::MissingWeaponModel => "missing weapon model",
            Self::MissingWeaponArchetype => "weapon model not registered",
            Self::UnknownComponent => "unknown component",
            Self::MissingComponentModel => "missing component model",
            Self::DuplicateWeapon => "weapon defined twice",
            Self::DuplicateComponent => "component defined twice",
        }
    }

    /// Whether the finding is about vehicles (else weapons, or a file).
    pub const fn is_vehicle(self) -> bool {
        matches!(
            self,
            Self::MissingModel
                | Self::UndeclaredVehicle
                | Self::MissingHiModel
                | Self::MissingTextures
                | Self::MissingHandling
                | Self::MissingVariation
                | Self::UnknownKit
                | Self::KitIdClash
                | Self::SirenIdClash
                | Self::MissingModPart
                | Self::DuplicateVehicle
                | Self::DuplicateHandling
                | Self::OrphanVariation
        )
    }

    pub const fn is_weapon(self) -> bool {
        matches!(
            self,
            Self::MissingWeaponModel
                | Self::MissingWeaponArchetype
                | Self::UnknownComponent
                | Self::MissingComponentModel
                | Self::DuplicateWeapon
                | Self::DuplicateComponent
        )
    }

    /// What it does in game and how to fix it.
    pub const fn detail(self) -> &'static str {
        match self {
            Self::BrokenFile => {
                "The XML does not close cleanly (a missing or mistyped closing tag). The game stops reading the file at the break, so every entry after it is lost: vehicles that do not exist, default handling, missing weapons. Fix: correct the tag on the line named (an XML-aware editor shows it)."
            }
            Self::MissingModel => {
                "vehicles.meta names a model that no enabled resource streams and the game does not have: spawning it fails with \"model does not exist\" and it never appears in traffic or menus. Fix: put <model>.yft (and <model>_hi.yft, <model>.ytd) in the resource's stream folder, or correct modelName to the file's name."
            }
            Self::UndeclaredVehicle => {
                "A vehicle model (<model>.yft with its _hi.yft) is streamed, but no vehicles.meta defines it and the game has no vehicle of that name: the files load into memory and nothing can spawn them. Fix: add the pack's vehicles.meta, handling.meta and carvariations.meta with data_file lines (Manifest > Add what is missing), or delete the files if they are leftovers."
            }
            Self::MissingHiModel => {
                "Only the low-detail model is streamed: the vehicle draws the same mesh up close, and some packs ship a _hi.yft the game falls back from with visible popping. Not an error: many small vehicles ship only one. Fix if the pack had one: add <model>_hi.yft to stream."
            }
            Self::MissingTextures => {
                "The texture dictionary vehicles.meta or weaponarchetypes.meta names is not streamed by any enabled resource and the game does not have it: the model shows white or checkered surfaces unless its textures are embedded. Fix: stream <txd>.ytd beside the model, or set txdName to the dictionary that is streamed."
            }
            Self::MissingHandling => {
                "The vehicle's handlingId is defined by no handling.meta in the workspace and does not match a game vehicle: the game falls back to a default handling (the car drives like a stock car, or not at all on some builds). Fix: add the pack's handling.meta with data_file 'HANDLING_FILE', or set handlingId to the handlingName it defines. Ignore it if the id is a stock handling the game has under another name."
            }
            Self::MissingVariation => {
                "No carvariations.meta entry for the vehicle: it spawns with no colour combinations (often black or white), no mod kit (mod shops show nothing) and no livery or siren settings. Fix: add an entry for the model to the pack's carvariations.meta and load it with data_file 'VEHICLE_VARIATION_FILE'."
            }
            Self::UnknownKit => {
                "carvariations.meta gives the vehicle a mod kit no carcols.meta in the workspace defines. Fine for stock kits the game has (0_default_modkit and the like); for an addon kit, the vehicle has no mods in the shop. Fix: load the pack's carcols.meta with data_file 'CARCOLS_FILE', or correct the kit name."
            }
            Self::KitIdClash => {
                "Two different mod kits share one id. The game keys kits by id, so whichever loads last replaces the other: vehicles of the first pack show the second pack's spoilers and bumpers, or crash the mod shop. This is the most common cause of wrong tuning parts on FiveM servers. Fix: give one kit an unused id in its carcols.meta (and leave the kitName as it is)."
            }
            Self::SirenIdClash => {
                "Two siren settings share one id. Vehicles of one pack flash with the other's pattern and colours, and emergency lights stop matching the car. Fix: give one an unused id in its carcols.meta Sirens list and the same number in that pack's carvariations.meta sirenSettings."
            }
            Self::MissingModPart => {
                "A visible mod in the kit names a model that no enabled resource streams and the game does not have: picking the part in a mod shop shows nothing, or the stock part disappears with nothing in its place. Fix: stream the part's .yft or .ydr, or remove the mod from the kit."
            }
            Self::DuplicateVehicle => {
                "Two resources define one vehicle model: the last loaded definition wins, so its handling id, texture dictionary and layout replace the other's. Packs that bundle the same car often differ slightly. Fix: remove the vehicle from one of the packs (all its meta entries and stream files)."
            }
            Self::DuplicateHandling => {
                "One handlingName is defined more than once: the last loaded wins, so a vehicle tuned by one pack drives with another's values. Fix: rename one (and the handlingId of the vehicles using it), or remove the copy you do not want."
            }
            Self::OrphanVariation => {
                "A carvariations entry for a model that no vehicles.meta defines and the game does not have. Harmless, usually a leftover of a removed vehicle. Fix: delete the entry."
            }
            Self::MissingWeaponModel => {
                "weapons.meta names a model that no enabled resource streams and the game does not have: the weapon fires but is invisible in hand and on the ground. Fix: stream <model>.ydr (with its .ytd), or correct Model to the file's name."
            }
            Self::MissingWeaponArchetype => {
                "The weapon's model is not registered by any weaponarchetypes.meta and the game does not have it: the game never treats the .ydr as a weapon model, so the weapon is invisible. Fix: add an entry for the model to the pack's weaponarchetypes.meta and load it with data_file 'WEAPON_METADATA_FILE'."
            }
            Self::UnknownComponent => {
                "An attach point names a component no weaponcomponents.meta in the workspace defines. Fine for stock components (COMPONENT_AT_PI_FLSH and the like); for an addon component, giving it fails and the clip, scope or suppressor never shows. Fix: load the pack's weaponcomponents.meta with data_file 'WEAPONCOMPONENTSINFO_FILE', or correct the name."
            }
            Self::MissingComponentModel => {
                "A component names a model no enabled resource streams and the game does not have: the attachment works but is invisible. Fix: stream its .ydr, or correct Model."
            }
            Self::DuplicateWeapon => {
                "One weapon name is defined more than once: the last loaded wins, so its damage, model and components replace the other's. Fix: rename one weapon (WEAPON_ names are free to choose) or remove the copy you do not want."
            }
            Self::DuplicateComponent => {
                "One component name is defined more than once: the last loaded wins, so weapons of one pack get the other's clip or scope. Fix: rename one, and its uses in that pack's weapons.meta."
            }
        }
    }
}

/// One finding; [`Kind::detail`] explains it.
#[derive(Debug, Clone)]
pub struct Finding {
    pub severity: Severity,
    pub kind: Kind,
    pub message: String,
    pub at: Vec<At>,
}

/// What the game itself provides, when it is open: whether it has a file of a name (lowercase
/// stem) and extension.
pub type GameLookup<'a> = &'a dyn Fn(&str, &str) -> bool;

/// Texture dictionaries every vehicle may name, shared by the game's own vehicles.
const SHARED_TXDS: [&str; 7] = [
    "vehshare",
    "vehshare_army",
    "vehshare_truck",
    "vehshare_worn",
    "vehshare_tint",
    "vehshare_emergency",
    "vehshare_bike",
];

/// Checks the definitions against each other and the workspace's streamed files.
pub fn check(ws: &Workspace, defs: &Defs, game: Option<GameLookup<'_>>) -> Vec<Finding> {
    use Severity::{Error, Info, Warning};
    // Streamed stems by extension, across enabled resources.
    let mut streamed: HashSet<(String, &str)> = HashSet::new();
    for r in ws.resources.iter().filter(|r| r.enabled) {
        for a in &r.assets {
            let stem = a.name.rsplit_once('.').map_or(a.name.as_str(), |s| s.0);
            streamed.insert((stem.to_string(), a.kind.as_str()));
        }
    }
    let have = |stem: &str, ext: &str| -> bool {
        let stem = stem.to_ascii_lowercase();
        streamed.contains(&(stem.clone(), ext)) || game.is_some_and(|g| g(&stem, ext))
    };
    let in_game = |stem: &str, ext: &str| game.is_some_and(|g| g(&stem.to_ascii_lowercase(), ext));
    // Without the game, something missing from the workspace may still be a stock asset.
    let missing_sev = if game.is_some() { Error } else { Warning };
    let unsure = if game.is_some() { "" } else { " (open the game to rule out a stock model)" };
    let res = |a: &At| ws.resources.get(a.resource).map_or("?", |r| r.name.as_str());
    let mut out = Vec::new();
    let mut push = |severity, kind, message: String, at: Vec<At>| {
        out.push(Finding { severity, kind, message, at });
    };

    for f in defs.files.iter().filter(|f| f.broken) {
        push(
            Error,
            Kind::BrokenFile,
            format!("{}: {} does not close cleanly", ws.resources[f.resource].name, f.rel),
            vec![At { resource: f.resource, path: f.path.clone(), line: 0 }],
        );
    }

    // Vehicles.
    let lower = |s: &str| s.to_ascii_lowercase();
    let handling: HashMap<String, Vec<&HandlingDef>> =
        defs.handling.iter().fold(HashMap::new(), |mut m, h| {
            m.entry(lower(&h.name)).or_default().push(h);
            m
        });
    let variations: HashMap<String, &VariationDef> =
        defs.variations.iter().map(|v| (lower(&v.model), v)).collect();
    let kits_by_name: HashMap<String, Vec<&KitDef>> =
        defs.kits.iter().fold(HashMap::new(), |mut m, k| {
            m.entry(lower(&k.name)).or_default().push(k);
            m
        });
    let mut by_model: HashMap<String, Vec<&VehicleDef>> = HashMap::new();
    for v in &defs.vehicles {
        by_model.entry(lower(&v.model)).or_default().push(v);
    }
    let mut models: Vec<&String> = by_model.keys().collect();
    models.sort_unstable();
    for m in models {
        let list = &by_model[m];
        let v = list.last().unwrap();
        let name = &v.model;
        if list.len() > 1 {
            let mut where_: Vec<&str> = list.iter().map(|d| res(&d.at)).collect();
            where_.dedup();
            push(
                Warning,
                Kind::DuplicateVehicle,
                format!(
                    "vehicle {name} is defined {} times ({}); {} wins",
                    list.len(),
                    where_.join(", "),
                    res(&v.at)
                ),
                list.iter().map(|d| d.at.clone()).collect(),
            );
        }
        if !have(m, "yft") {
            push(
                missing_sev,
                Kind::MissingModel,
                format!("vehicle {name} ({}): no {m}.yft is streamed{unsure}", res(&v.at)),
                vec![v.at.clone()],
            );
        } else if !have(&format!("{m}_hi"), "yft") && !in_game(m, "yft") {
            push(
                Info,
                Kind::MissingHiModel,
                format!("vehicle {name} ({}): no {m}_hi.yft", res(&v.at)),
                vec![v.at.clone()],
            );
        }
        let txd = lower(&v.txd);
        if !txd.is_empty()
            && !SHARED_TXDS.contains(&txd.as_str())
            && !have(&txd, "ytd")
            && !in_game(m, "yft")
        {
            push(
                Warning,
                Kind::MissingTextures,
                format!(
                    "vehicle {name} ({}): texture dictionary {txd}.ytd is not streamed",
                    res(&v.at)
                ),
                vec![v.at.clone()],
            );
        }
        let hid = lower(&v.handling);
        if !hid.is_empty() && !handling.contains_key(&hid) && !in_game(&hid, "yft") {
            push(
                Warning,
                Kind::MissingHandling,
                format!(
                    "vehicle {name} ({}): handlingId {} is not defined by any handling.meta",
                    res(&v.at),
                    v.handling
                ),
                vec![v.at.clone()],
            );
        }
        match variations.get(m) {
            None if !in_game(m, "yft") => push(
                Warning,
                Kind::MissingVariation,
                format!("vehicle {name} ({}): no carvariations.meta entry", res(&v.at)),
                vec![v.at.clone()],
            ),
            Some(var) => {
                for k in &var.kits {
                    let kl = lower(k);
                    if !kits_by_name.contains_key(&kl) && kl != "0_default_modkit" {
                        push(
                            Info,
                            Kind::UnknownKit,
                            format!("vehicle {name}: kit {k} is not defined by any carcols.meta"),
                            vec![var.at.clone()],
                        );
                    }
                }
            }
            None => {}
        }
    }
    for v in &defs.variations {
        let m = lower(&v.model);
        if !by_model.contains_key(&m) && !in_game(&m, "yft") && game.is_some() {
            push(
                Info,
                Kind::OrphanVariation,
                format!(
                    "{}: carvariations entry for {}, which is not a vehicle",
                    res(&v.at),
                    v.model
                ),
                vec![v.at.clone()],
            );
        }
    }
    // Streamed vehicle models nothing defines: a base and a _hi model.
    for r in ws.resources.iter().enumerate().filter(|(_, r)| r.enabled) {
        let (ri, r) = r;
        for a in r.assets.iter().filter(|a| a.kind == "yft") {
            let Some(base) = a.name.strip_suffix("_hi.yft") else { continue };
            if by_model.contains_key(base) || in_game(base, "yft") || !have(base, "yft") {
                continue;
            }
            // Without the game, a replacement of a stock vehicle looks the same.
            push(
                if game.is_some() { Warning } else { Info },
                Kind::UndeclaredVehicle,
                format!(
                    "{}: streams {base}.yft and {base}_hi.yft but no vehicles.meta defines {base}",
                    r.name
                ),
                vec![At { resource: ri, path: a.path.clone(), line: 0 }],
            );
        }
    }
    for (_, list) in handling.iter().filter(|(_, l)| l.len() > 1) {
        let mut where_: Vec<&str> = list.iter().map(|h| res(&h.at)).collect();
        where_.dedup();
        push(
            Warning,
            Kind::DuplicateHandling,
            format!(
                "handling {} is defined {} times ({}); the last loaded wins",
                list[0].name,
                list.len(),
                where_.join(", ")
            ),
            list.iter().map(|h| h.at.clone()).collect(),
        );
    }
    // Kit ids: one id, several kit names.
    let mut by_id: HashMap<u32, Vec<&KitDef>> = HashMap::new();
    for k in &defs.kits {
        if let Some(id) = k.id {
            by_id.entry(id).or_default().push(k);
        }
    }
    let mut ids: Vec<&u32> = by_id.keys().collect();
    ids.sort_unstable();
    for id in ids {
        let list = &by_id[id];
        let mut names: Vec<String> = list.iter().map(|k| lower(&k.name)).collect();
        names.sort_unstable();
        names.dedup();
        if names.len() > 1 {
            let desc: Vec<String> =
                list.iter().map(|k| format!("{} ({})", k.name, res(&k.at))).collect();
            push(
                Error,
                Kind::KitIdClash,
                format!("mod kit id {id} is used by {}", desc.join(", ")),
                list.iter().map(|k| k.at.clone()).collect(),
            );
        }
    }
    let mut sirens: HashMap<u32, Vec<&SirenDef>> = HashMap::new();
    for s in &defs.sirens {
        sirens.entry(s.id).or_default().push(s);
    }
    let mut sids: Vec<&u32> = sirens.keys().collect();
    sids.sort_unstable();
    for id in sids {
        let list = &sirens[id];
        let mut files: Vec<&Path> = list.iter().map(|s| s.at.path.as_path()).collect();
        files.sort_unstable();
        files.dedup();
        if files.len() > 1 {
            let desc: Vec<String> = list
                .iter()
                .map(|s| {
                    if s.name.is_empty() {
                        res(&s.at).to_string()
                    } else {
                        format!("{} ({})", s.name, res(&s.at))
                    }
                })
                .collect();
            push(
                Warning,
                Kind::SirenIdClash,
                format!("siren settings id {id} is used by {}", desc.join(", ")),
                list.iter().map(|s| s.at.clone()).collect(),
            );
        }
    }
    for k in &defs.kits {
        for m in &k.mods {
            if !have(m, "yft") && !have(m, "ydr") {
                push(
                    missing_sev,
                    Kind::MissingModPart,
                    format!(
                        "kit {} ({}): mod part {m} is not streamed{unsure}",
                        k.name,
                        res(&k.at)
                    ),
                    vec![k.at.clone()],
                );
            }
        }
    }

    // Weapons.
    let archetypes: HashMap<String, &WeaponModelDef> =
        defs.weapon_models.iter().map(|w| (lower(&w.model), w)).collect();
    let components: HashMap<String, Vec<&ComponentDef>> =
        defs.components.iter().fold(HashMap::new(), |mut m, c| {
            m.entry(lower(&c.name)).or_default().push(c);
            m
        });
    let mut weapons: HashMap<String, Vec<&WeaponDef>> = HashMap::new();
    for w in &defs.weapons {
        weapons.entry(lower(&w.name)).or_default().push(w);
    }
    let mut names: Vec<&String> = weapons.keys().collect();
    names.sort_unstable();
    for n in names {
        let list = &weapons[n];
        let w = list.last().unwrap();
        if list.len() > 1 {
            let mut where_: Vec<&str> = list.iter().map(|d| res(&d.at)).collect();
            where_.dedup();
            push(
                Warning,
                Kind::DuplicateWeapon,
                format!(
                    "weapon {} is defined {} times ({})",
                    w.name,
                    list.len(),
                    where_.join(", ")
                ),
                list.iter().map(|d| d.at.clone()).collect(),
            );
        }
        let m = lower(&w.model);
        if !m.is_empty() {
            if !have(&m, "ydr") {
                push(
                    missing_sev,
                    Kind::MissingWeaponModel,
                    format!("weapon {} ({}): no {m}.ydr is streamed{unsure}", w.name, res(&w.at)),
                    vec![w.at.clone()],
                );
            } else if !archetypes.contains_key(&m) && !in_game(&m, "ydr") {
                push(
                    missing_sev,
                    Kind::MissingWeaponArchetype,
                    format!(
                        "weapon {} ({}): model {m} is not in any weaponarchetypes.meta",
                        w.name,
                        res(&w.at)
                    ),
                    vec![w.at.clone()],
                );
            }
        }
        let mut seen = HashSet::new();
        for c in &w.components {
            let cl = lower(c);
            if seen.insert(cl.clone()) && !components.contains_key(&cl) {
                push(
                    Info,
                    Kind::UnknownComponent,
                    format!(
                        "weapon {}: component {c} is not defined by any weaponcomponents.meta",
                        w.name
                    ),
                    vec![w.at.clone()],
                );
            }
        }
    }
    let mut cnames: Vec<&String> = components.keys().collect();
    cnames.sort_unstable();
    for n in cnames {
        let list = &components[n];
        let c = list.last().unwrap();
        if list.len() > 1 {
            let mut where_: Vec<&str> = list.iter().map(|d| res(&d.at)).collect();
            where_.dedup();
            push(
                Warning,
                Kind::DuplicateComponent,
                format!(
                    "component {} is defined {} times ({})",
                    c.name,
                    list.len(),
                    where_.join(", ")
                ),
                list.iter().map(|d| d.at.clone()).collect(),
            );
        }
        let m = lower(&c.model);
        if !m.is_empty() && !have(&m, "ydr") {
            push(
                missing_sev,
                Kind::MissingComponentModel,
                format!("component {} ({}): no {m}.ydr is streamed{unsure}", c.name, res(&c.at)),
                vec![c.at.clone()],
            );
        }
    }
    for a in &defs.weapon_models {
        let txd = lower(&a.txd);
        if !txd.is_empty() && !have(&txd, "ytd") && !in_game(&lower(&a.model), "ydr") {
            push(
                Warning,
                Kind::MissingTextures,
                format!("weapon model {} ({}): {txd}.ytd is not streamed", a.model, res(&a.at)),
                vec![a.at.clone()],
            );
        }
    }

    out.sort_by(|a, b| {
        b.severity.cmp(&a.severity).then(a.kind.cmp(&b.kind)).then(a.message.cmp(&b.message))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const VEHICLES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<CVehicleModelInfo__InitDataList>
  <InitDatas>
    <Item>
      <modelName>mycar</modelName>
      <txdName>mycar</txdName>
      <handlingId>MYCAR</handlingId>
      <gameName>MYCAR</gameName>
    </Item>
    <Item>
      <modelName>ghost</modelName>
      <txdName>ghost</txdName>
      <handlingId>NOPE</handlingId>
    </Item>
  </InitDatas>
</CVehicleModelInfo__InitDataList>"#;

    const CARCOLS_A: &str = r#"<CVehicleModelInfoVarGlobal>
  <Kits>
    <Item><kitName>1337_mycar_modkit</kitName><id value="1337" />
      <visibleMods><Item><modelName>mycar_spoiler</modelName></Item><Item><modelName>mycar_wing</modelName></Item></visibleMods>
    </Item>
  </Kits>
  <Sirens><Item><id value="200" /><name>mycar lights</name></Item></Sirens>
</CVehicleModelInfoVarGlobal>"#;

    const CARCOLS_B: &str = r#"<CVehicleModelInfoVarGlobal>
  <Kits><Item><kitName>1337_other_modkit</kitName><id value="1337" /></Item></Kits>
  <Sirens><Item><id value="200" /></Item></Sirens>
</CVehicleModelInfoVarGlobal>"#;

    const VARIATIONS: &str = r#"<CVehicleModelInfoVariation><variationData>
  <Item><modelName>mycar</modelName><colors><Item><indices content="char_array">0 0 0 0</indices></Item></colors>
    <kits><Item>1337_mycar_modkit</Item><Item>999_missing_modkit</Item></kits><sirenSettings value="200" /></Item>
</variationData></CVehicleModelInfoVariation>"#;

    const HANDLING: &str = r#"<CHandlingDataMgr><HandlingData>
  <Item type="CHandlingData"><handlingName>MYCAR</handlingName></Item>
</HandlingData></CHandlingDataMgr>"#;

    const WEAPONS: &str = r#"<CWeaponInfoBlob><Infos><Item><Infos>
  <Item type="CWeaponInfo"><Name>WEAPON_MYGUN</Name><Model>w_pi_mygun</Model>
    <AttachPoints><Item><AttachBone>WAPClip</AttachBone><Components>
      <Item><Name>COMPONENT_MYGUN_CLIP_01</Name></Item>
      <Item><Name>COMPONENT_MYGUN_CLIP_02</Name></Item>
    </Components></Item></AttachPoints>
  </Item>
  <Item type="CWeaponInfo"><Name>WEAPON_NOARCH</Name><Model>w_pi_noarch</Model></Item>
</Infos></Item></Infos></CWeaponInfoBlob>"#;

    const COMPONENTS: &str = r#"<CWeaponComponentInfoBlob><Infos>
  <Item type="CWeaponComponentClipInfo"><Name>COMPONENT_MYGUN_CLIP_01</Name><Model>w_pi_mygun_mag1</Model></Item>
</Infos></CWeaponComponentInfoBlob>"#;

    const ARCHETYPES: &str = r#"<CWeaponModelInfo__InitDataList><InitDatas>
  <Item><modelName>w_pi_mygun</modelName><txdName>w_pi_mygun</txdName></Item>
</InitDatas></CWeaponModelInfo__InitDataList>"#;

    fn put(base: &Path, res: &str, rel: &str, bytes: &[u8]) {
        let p = base.join(res).join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(base.join(res).join("fxmanifest.lua"), "fx_version 'cerulean'\n").unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    #[test]
    fn sniffs_tables() {
        assert_eq!(sniff(VEHICLES.as_bytes()), Some(Table::Vehicles));
        assert_eq!(sniff(WEAPONS.as_bytes()), Some(Table::Weapons));
        assert_eq!(sniff(b"\xEF\xBB\xBF<CHandlingDataMgr/>"), Some(Table::Handling));
        assert_eq!(sniff(b"<Other/>"), None);
    }

    #[test]
    fn checks_a_vehicle_and_weapon_pack() {
        let base = std::env::temp_dir().join(format!("athanor-addon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        put(&base, "mycar", "data/vehicles.meta", VEHICLES.as_bytes());
        put(&base, "mycar", "data/carcols.meta", CARCOLS_A.as_bytes());
        put(&base, "mycar", "data/carvariations.meta", VARIATIONS.as_bytes());
        put(&base, "mycar", "data/handling.meta", HANDLING.as_bytes());
        put(&base, "mycar", "stream/mycar.yft", b"RSC7");
        put(&base, "mycar", "stream/mycar.ytd", b"RSC7");
        put(&base, "mycar", "stream/mycar_spoiler.yft", b"RSC7");
        put(&base, "other", "carcols.meta", CARCOLS_B.as_bytes());
        put(&base, "other", "stream/lost.yft", b"RSC7");
        put(&base, "other", "stream/lost_hi.yft", b"RSC7");
        put(&base, "gun", "meta/weapons.meta", WEAPONS.as_bytes());
        put(&base, "gun", "meta/weaponcomponents.meta", COMPONENTS.as_bytes());
        put(&base, "gun", "meta/weaponarchetypes.meta", ARCHETYPES.as_bytes());
        put(&base, "gun", "meta/broken.meta", b"<CWeaponInfoBlob><Infos></Item>");
        put(&base, "gun", "stream/w_pi_mygun.ydr", b"RSC7");
        put(&base, "gun", "stream/w_pi_noarch.ydr", b"RSC7");

        let ws = Workspace::open(&base);
        let defs = Defs::read(&ws);
        assert_eq!(defs.vehicles.len(), 2);
        assert_eq!(defs.weapons.len(), 2);
        assert_eq!(defs.weapons[0].components.len(), 2);
        assert_eq!(defs.kits.len(), 2);
        assert_eq!(defs.vehicles[0].at.line, 4);

        let f = check(&ws, &defs, None);
        let has = |k: Kind, s: &str| f.iter().any(|x| x.kind == k && x.message.contains(s));
        let dump = format!("{f:#?}");
        assert!(has(Kind::KitIdClash, "1337"), "{dump}");
        assert!(has(Kind::SirenIdClash, "200"), "{dump}");
        assert!(has(Kind::MissingModel, "ghost"), "{dump}");
        assert!(has(Kind::MissingHandling, "NOPE"), "{dump}");
        assert!(has(Kind::MissingVariation, "ghost"), "{dump}");
        assert!(has(Kind::MissingHiModel, "mycar_hi"), "{dump}");
        assert!(has(Kind::UnknownKit, "999_missing_modkit"), "{dump}");
        assert!(has(Kind::MissingModPart, "mycar_wing"), "{dump}");
        assert!(!has(Kind::MissingModPart, "mycar_spoiler"), "{dump}");
        assert!(has(Kind::UndeclaredVehicle, "lost"), "{dump}");
        assert!(has(Kind::MissingWeaponArchetype, "w_pi_noarch"), "{dump}");
        assert!(has(Kind::UnknownComponent, "COMPONENT_MYGUN_CLIP_02"), "{dump}");
        assert!(!has(Kind::UnknownComponent, "CLIP_01"), "{dump}");
        assert!(has(Kind::MissingComponentModel, "w_pi_mygun_mag1"), "{dump}");
        assert!(has(Kind::MissingTextures, "w_pi_mygun.ytd"), "{dump}");
        assert!(has(Kind::BrokenFile, "broken.meta"), "{dump}");
        assert!(!has(Kind::MissingTextures, "mycar.ytd"), "{dump}");

        // With the game open, its own models are not missing.
        let game = |stem: &str, ext: &str| stem == "ghost" && ext == "yft";
        let f = check(&ws, &defs, Some(&game));
        assert!(!f.iter().any(|x| x.kind == Kind::MissingModel && x.message.contains("ghost")));
        assert!(f.iter().any(|x| x.kind == Kind::MissingModPart && x.severity == Severity::Error));
        std::fs::remove_dir_all(&base).ok();
    }
}
