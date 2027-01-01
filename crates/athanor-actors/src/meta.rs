//! The data tables that describe peds and vehicles, as CodeWalker's `GameFileCache.InitPeds`
//! and `InitVehicles` gather them: `peds.ymt`/`peds.meta`, `vehicles.meta`, `carcols.ymt`/
//! `.meta` and `carvariations.ymt`/`.meta`, from the base game, each DLC pack and each FiveM
//! resource. Each table is read through [`Node`], so XML and PSO share one parser.

use athanor_crypto::hash::joaat_lower;
use athanor_formats::pso::Pso;

use crate::node::{Node, hash_text};

/// A ped model (`CPedModelInfo__InitData`).
#[derive(Debug, Clone, Default)]
pub struct PedInit {
    pub name: String,
    pub props_name: String,
    pub clip_dictionary: String,
    pub expression_dictionary: String,
    pub expression_name: String,
    pub ped_type: String,
    pub movement_clip_set: String,
}

/// A vehicle model (`CVehicleModelInfo__InitData`).
#[derive(Debug, Clone, Default)]
pub struct VehicleInit {
    pub model: String,
    pub txd: String,
    pub handling: String,
    pub game_name: String,
    pub make_name: String,
    pub kind: String,
    pub class: String,
    pub layout: String,
    pub conv_roof_dict: String,
    pub conv_roof_clip: String,
}

/// A visible mod of a kit (`CVehicleModVisible`).
#[derive(Debug, Clone, Default)]
pub struct ModVisible {
    /// The mod's model name hash: a `.yft` or `.ydr` of that name.
    pub model: u32,
    pub label: String,
    /// Its `eVehicleModType`.
    pub kind: u8,
    /// The bone it attaches to, by name hash.
    pub bone: u32,
    /// Bones of the stock vehicle it hides, by name hash.
    pub turn_off_bones: Vec<u32>,
    /// Further models shown with it.
    pub linked: Vec<u32>,
    pub turn_off_extra: bool,
}

/// A mod kit (`CVehicleKit`).
#[derive(Debug, Clone, Default)]
pub struct Kit {
    pub name: u32,
    pub label: String,
    pub id: u32,
    pub mods: Vec<ModVisible>,
    /// Livery names the kit gives the vehicle's `sign` textures, if any.
    pub liveries: Vec<String>,
}

/// A paint colour of the global table (`CVehicleModelColor`).
#[derive(Debug, Clone, Default)]
pub struct Colour {
    /// 0xAARRGGBB.
    pub argb: u32,
    pub name: String,
}

impl Colour {
    pub fn rgba(&self) -> [f32; 4] {
        let c = |s: u32| ((self.argb >> s) & 0xFF) as f32 / 255.;
        [c(16), c(8), c(0), 1.]
    }
}

/// A vehicle's colour combinations, kits and livery switches (`CVehicleModelInfoVariation`).
#[derive(Debug, Clone, Default)]
pub struct Variation {
    pub model: u32,
    /// Each combination: primary, secondary, pearlescent, wheel, interior, dashboard, as indices
    /// into the global colour table.
    pub colours: Vec<[u8; 6]>,
    /// Kits by name hash.
    pub kits: Vec<u32>,
}

/// Every table gathered.
#[derive(Debug, Clone, Default)]
pub struct Tables {
    pub peds: Vec<(PedInit, String)>,
    pub vehicles: Vec<(VehicleInit, String)>,
    pub kits: Vec<Kit>,
    pub colours: Vec<Colour>,
    pub variations: Vec<Variation>,
    /// Texture dictionary parents: (child, parent) by name hash, from `txdRelationships`.
    pub txd_parents: Vec<(u32, u32)>,
}

/// The mod types (`eVehicleModType`), by value.
pub const MOD_TYPES: [&str; 50] = [
    "VMT_SPOILER",
    "VMT_BUMPER_F",
    "VMT_BUMPER_R",
    "VMT_SKIRT",
    "VMT_EXHAUST",
    "VMT_CHASSIS",
    "VMT_GRILL",
    "VMT_BONNET",
    "VMT_WING_L",
    "VMT_WING_R",
    "VMT_ROOF",
    "VMT_PLTHOLDER",
    "VMT_PLTVANITY",
    "VMT_INTERIOR1",
    "VMT_INTERIOR2",
    "VMT_INTERIOR3",
    "VMT_INTERIOR4",
    "VMT_INTERIOR5",
    "VMT_SEATS",
    "VMT_STEERING",
    "VMT_KNOB",
    "VMT_PLAQUE",
    "VMT_ICE",
    "VMT_TRUNK",
    "VMT_HYDRO",
    "VMT_ENGINEBAY1",
    "VMT_ENGINEBAY2",
    "VMT_ENGINEBAY3",
    "VMT_CHASSIS2",
    "VMT_CHASSIS3",
    "VMT_CHASSIS4",
    "VMT_CHASSIS5",
    "VMT_DOOR_L",
    "VMT_DOOR_R",
    "VMT_LIVERY_MOD",
    "VMT_LIGHTBAR",
    "VMT_ENGINE",
    "VMT_BRAKES",
    "VMT_GEARBOX",
    "VMT_HORN",
    "VMT_SUSPENSION",
    "VMT_ARMOUR",
    "VMT_NITROUS",
    "VMT_TURBO",
    "VMT_SUBWOOFER",
    "VMT_TYRE_SMOKE",
    "VMT_HYDRAULICS",
    "VMT_XENON_LIGHTS",
    "VMT_WHEELS",
    "VMT_WHEELS_REAR_OR_HYDRAULICS",
];

/// The mod types as a mod shop names them.
pub const MOD_TYPE_LABELS: [&str; 50] = [
    "Spoiler",
    "Front bumper",
    "Rear bumper",
    "Skirts",
    "Exhaust",
    "Chassis",
    "Grille",
    "Bonnet",
    "Left wing",
    "Right wing",
    "Roof",
    "Plate holder",
    "Vanity plate",
    "Interior 1",
    "Interior 2",
    "Interior 3",
    "Interior 4",
    "Interior 5",
    "Seats",
    "Steering wheel",
    "Gear knob",
    "Plaque",
    "Speakers",
    "Trunk",
    "Hydraulics (visual)",
    "Engine bay 1",
    "Engine bay 2",
    "Engine bay 3",
    "Chassis 2",
    "Chassis 3",
    "Chassis 4",
    "Chassis 5",
    "Left door",
    "Right door",
    "Livery",
    "Light bar",
    "Engine",
    "Brakes",
    "Gearbox",
    "Horn",
    "Suspension",
    "Armour",
    "Nitrous",
    "Turbo",
    "Subwoofer",
    "Tyre smoke",
    "Hydraulics",
    "Xenon lights",
    "Wheels",
    "Rear wheels",
];

/// A mod bone's name hash from its PSO value or XML name.
fn mod_bone(n: &Node<'_, '_>, name: &str) -> Option<u32> {
    match n {
        Node::Xml(e) => e.child_text(name).filter(|t| !t.is_empty()).map(hash_text),
        Node::Pso(p) => {
            let v = p.u32(name)? as usize;
            crate::mod_bones::MOD_BONES.get(v).copied().filter(|&h| h != 0)
        }
    }
}

fn mod_bones(n: &Node<'_, '_>, name: &str) -> Vec<u32> {
    match n {
        Node::Xml(e) => e
            .child(name)
            .map(|c| c.children_named("Item").map(|i| hash_text(i.text)).collect())
            .unwrap_or_default(),
        Node::Pso(p) => p
            .u32s(name)
            .into_iter()
            .filter_map(|v| crate::mod_bones::MOD_BONES.get(v as usize).copied())
            .filter(|&h| h != 0)
            .collect(),
    }
}

impl Tables {
    /// Reads one table file of any kind, by its root, into the tables. `source` names where it
    /// came from (an archive path or a resource), for the viewer's lists. Returns what it was.
    pub fn add_file(&mut self, bytes: &[u8], source: &str) -> Option<&'static str> {
        if athanor_formats::pso::is_pso(bytes) {
            let pso = Pso::parse(bytes)?;
            let root = pso.root()?;
            return self.add_root(Node::Pso(root), root.name(), source);
        }
        let text =
            std::str::from_utf8(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)).ok()?;
        let el = athanor_world::xml::parse(text)?;
        let name = athanor_crypto::hash::joaat(el.name.as_bytes());
        self.add_root(Node::Xml(&el), name, source)
    }

    fn add_root(&mut self, root: Node<'_, '_>, name: u32, source: &str) -> Option<&'static str> {
        const PEDS: u32 = athanor_crypto::hash::joaat(b"CPedModelInfo__InitDataList");
        const VEHICLES: u32 = athanor_crypto::hash::joaat(b"CVehicleModelInfo__InitDataList");
        const CARCOLS: u32 = athanor_crypto::hash::joaat(b"CVehicleModelInfoVarGlobal");
        const VARIATIONS: u32 = athanor_crypto::hash::joaat(b"CVehicleModelInfoVariation");
        match name {
            PEDS => {
                for i in root.items("InitDatas") {
                    let t = |n: &str| i.text(n).unwrap_or_default();
                    let p = PedInit {
                        name: t("Name"),
                        props_name: t("PropsName"),
                        clip_dictionary: t("ClipDictionaryName"),
                        expression_dictionary: t("ExpressionDictionaryName"),
                        expression_name: t("ExpressionName"),
                        ped_type: t("Pedtype"),
                        movement_clip_set: t("MovementClipSet"),
                    };
                    if !p.name.is_empty() {
                        self.peds.push((p, source.to_string()));
                    }
                }
                self.add_txd_parents(&root);
                Some("peds")
            }
            VEHICLES => {
                for i in root.items("InitDatas") {
                    let t = |n: &str| i.text(n).unwrap_or_default();
                    let v = VehicleInit {
                        model: t("modelName"),
                        txd: t("txdName"),
                        handling: t("handlingId"),
                        game_name: t("gameName"),
                        make_name: t("vehicleMakeName"),
                        kind: t("type"),
                        class: t("vehicleClass"),
                        layout: t("layout"),
                        conv_roof_dict: t("animConvRoofDictName"),
                        conv_roof_clip: t("animConvRoofName"),
                    };
                    if !v.model.is_empty() {
                        self.vehicles.push((v, source.to_string()));
                    }
                }
                self.add_txd_parents(&root);
                Some("vehicles")
            }
            CARCOLS => {
                for c in root.items("Colors") {
                    let argb = c.num("color").unwrap_or(0.) as u32;
                    self.colours
                        .push(Colour { argb, name: c.text("colorName").unwrap_or_default() });
                }
                for k in root.items("Kits") {
                    let label = k.text("kitName").unwrap_or_default();
                    let name = k.hash("kitName").unwrap_or(0);
                    let mods = k
                        .items("visibleMods")
                        .into_iter()
                        .map(|m| ModVisible {
                            model: m.hash("modelName").unwrap_or(0),
                            label: m.text("modShopLabel").unwrap_or_default(),
                            kind: m.enum_index("type", &MOD_TYPES).unwrap_or(255) as u8,
                            bone: mod_bone(&m, "bone").unwrap_or(0),
                            turn_off_bones: mod_bones(&m, "turnOffBones"),
                            linked: m.hashes("linkedModels"),
                            turn_off_extra: m.num("turnOffExtra").unwrap_or(0.) != 0.,
                        })
                        .filter(|m| m.model != 0)
                        .collect();
                    self.kits.push(Kit {
                        name,
                        label,
                        id: k.num("id").unwrap_or(0.) as u32,
                        mods,
                        liveries: k.strings("liveryNames"),
                    });
                }
                Some("carcols")
            }
            VARIATIONS => {
                for v in root.items("variationData") {
                    let Some(model) = v.hash("modelName") else { continue };
                    let colours = v
                        .items("colors")
                        .into_iter()
                        .map(|c| {
                            let b = c.bytes("indices");
                            std::array::from_fn(|k| b.get(k).copied().unwrap_or(0))
                        })
                        .collect();
                    self.variations.push(Variation { model, colours, kits: v.hashes("kits") });
                }
                Some("carvariations")
            }
            _ => None,
        }
    }

    fn add_txd_parents(&mut self, root: &Node<'_, '_>) {
        for r in root.items("txdRelationships") {
            if let (Some(p), Some(c)) = (r.hash("parent"), r.hash("child")) {
                self.txd_parents.push((c, p));
            }
        }
    }

    /// The vehicle variation of a model, the latest read.
    pub fn variation(&self, model: u32) -> Option<&Variation> {
        self.variations.iter().rev().find(|v| v.model == model)
    }

    /// A kit by name hash, the latest read.
    pub fn kit(&self, name: u32) -> Option<&Kit> {
        self.kits.iter().rev().find(|k| k.name == name)
    }

    /// A texture dictionary's parents, nearest first.
    pub fn txd_chain(&self, txd: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut cur = txd;
        for _ in 0..16 {
            let Some(&(_, p)) = self.txd_parents.iter().rev().find(|(c, _)| *c == cur) else {
                break;
            };
            if out.contains(&p) {
                break;
            }
            out.push(p);
            cur = p;
        }
        out
    }
}

/// The lowercase hash of a model name.
pub fn model_hash(name: &str) -> u32 {
    joaat_lower(name.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_vehicles_meta() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<CVehicleModelInfo__InitDataList>
  <InitDatas>
    <Item>
      <modelName>myaddon</modelName>
      <txdName>myaddon</txdName>
      <gameName>MYADDON</gameName>
      <vehicleMakeName>BRAVADO</vehicleMakeName>
      <animConvRoofDictName>va_myaddon</animConvRoofDictName>
      <animConvRoofName>roof</animConvRoofName>
    </Item>
  </InitDatas>
  <txdRelationships>
    <Item><parent>vehshare</parent><child>myaddon</child></Item>
  </txdRelationships>
</CVehicleModelInfo__InitDataList>"#;
        let mut t = Tables::default();
        assert_eq!(t.add_file(xml.as_bytes(), "res"), Some("vehicles"));
        assert_eq!(t.vehicles[0].0.model, "myaddon");
        assert_eq!(t.vehicles[0].0.conv_roof_clip, "roof");
        assert_eq!(t.txd_chain(model_hash("myaddon")), vec![model_hash("vehshare")]);
    }

    #[test]
    fn reads_carcols_and_variations() {
        let carcols = r#"<CVehicleModelInfoVarGlobal>
  <Kits>
    <Item>
      <kitName>999_myaddon_modkit</kitName>
      <id value="999" />
      <visibleMods>
        <Item>
          <modelName>myaddon_wing_1</modelName>
          <modShopLabel>MYADDON_WING1</modShopLabel>
          <linkedModels />
          <turnOffBones><Item>misc_a</Item></turnOffBones>
          <type>VMT_SPOILER</type>
          <bone>chassis</bone>
          <turnOffExtra value="false" />
        </Item>
      </visibleMods>
    </Item>
  </Kits>
</CVehicleModelInfoVarGlobal>"#;
        let vars = r#"<CVehicleModelInfoVariation><variationData><Item>
  <modelName>myaddon</modelName>
  <colors><Item><indices content="char_array">0 1 2 3</indices><liveries /></Item></colors>
  <kits><Item>999_myaddon_modkit</Item></kits>
</Item></variationData></CVehicleModelInfoVariation>"#;
        let mut t = Tables::default();
        assert_eq!(t.add_file(carcols.as_bytes(), "res"), Some("carcols"));
        assert_eq!(t.add_file(vars.as_bytes(), "res"), Some("carvariations"));
        let k = t.kit(model_hash("999_myaddon_modkit")).unwrap();
        assert_eq!(k.mods[0].kind, 0);
        assert_eq!(k.mods[0].turn_off_bones, vec![model_hash("misc_a")]);
        let v = t.variation(model_hash("myaddon")).unwrap();
        assert_eq!(v.colours[0][..4], [0, 1, 2, 3]);
        assert_eq!(v.kits, vec![model_hash("999_myaddon_modkit")]);
    }
}
