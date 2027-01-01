//! Ped variation info (`CPedVariationInfo`), the `.ymt` beside every ped model: which
//! drawables each of the twelve components has, their alternates and textures, and the props
//! (hats, glasses, watches) by anchor. Read from the resource meta the game ships, with
//! CodeWalker's naming of the drawable and texture files.

use crate::meta::{MStruct, Meta};
use crate::res::Resource;

/// The twelve components, by index, as their files are named.
pub const COMPONENTS: [&str; 12] = [
    "head", "berd", "hair", "uppr", "lowr", "hand", "feet", "teef", "accs", "task", "decl", "jbib",
];

/// What each component is, for the viewer's labels.
pub const COMPONENT_LABELS: [&str; 12] = [
    "Head",
    "Beard / mask",
    "Hair",
    "Upper body",
    "Lower body",
    "Hands",
    "Feet",
    "Teeth",
    "Accessories",
    "Task / armour",
    "Decals",
    "Jacket / bib",
];

/// Prop anchors (`eAnchorPoints`), as prop files are named.
pub const ANCHORS: [&str; 13] = [
    "p_head",
    "p_eyes",
    "p_ears",
    "p_mouth",
    "p_lhand",
    "p_rhand",
    "p_lwrist",
    "p_rwrist",
    "p_hip",
    "p_lfoot",
    "p_rfoot",
    "p_ph_l_hand",
    "p_ph_r_hand",
];

/// The bone each anchor attaches to, by tag (SKEL_Head, SKEL_L_Hand, PH_L_Hand, ...).
pub const ANCHOR_BONES: [u16; 13] =
    [31086, 31086, 31086, 31086, 18905, 57005, 18905, 57005, 11816, 14201, 52301, 60309, 28422];

/// A texture variant of a drawable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TexVariant {
    /// The race id (`uni`, `whi`, `bla`, ...).
    pub tex_id: u8,
    pub distribution: u8,
}

/// One drawable of a component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drawable {
    pub index: u32,
    pub prop_mask: u8,
    pub alternatives: u8,
    pub textures: Vec<TexVariant>,
    /// Whether the drawable has cloth (a `.yld`).
    pub cloth: bool,
}

/// A component's drawables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Component {
    pub drawables: Vec<Drawable>,
}

/// One prop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prop {
    pub anchor: u8,
    pub prop_id: u8,
    /// Texture ids, one per variant.
    pub textures: Vec<u8>,
}

/// A ped's variation info.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VariationInfo {
    /// Per component, its drawables (empty when the ped lacks it).
    pub components: [Component; 12],
    pub props: Vec<Prop>,
    pub dlc_name: u32,
}

fn race(tex_id: u8) -> &'static str {
    match tex_id {
        0 => "uni",
        1 => "whi",
        2 => "bla",
        3 => "chi",
        4 => "lat",
        5 => "ara",
        8 => "kor",
        10 => "pak",
        _ => "whi",
    }
}

impl Drawable {
    /// The drawable's file name (`MCPVDrawblData.GetDrawableName`), e.g. `uppr_002_u` or, for
    /// an alternate, `uppr_002_u_1`.
    pub fn name(&self, component: usize, alt: u8) -> String {
        let kind = match (self.prop_mask >> 4) & 3 {
            0 => "u",
            1 => "r",
            _ => "m",
        };
        let c = COMPONENTS.get(component).copied().unwrap_or("error");
        if alt > 0 {
            format!("{c}_{:03}_{kind}_{alt}", self.index)
        } else {
            format!("{c}_{:03}_{kind}", self.index)
        }
    }

    /// A texture's name (`GetTextureName`), e.g. `uppr_diff_002_b_whi`.
    pub fn texture_name(&self, component: usize, tex: usize) -> String {
        let c = COMPONENTS.get(component).copied().unwrap_or("error");
        let id = self.textures.get(tex).map_or(1, |t| t.tex_id);
        let letter = (b'a' + (tex % 26) as u8) as char;
        format!("{c}_diff_{:03}_{letter}_{}", self.index, race(id))
    }
}

impl Prop {
    /// The prop's drawable name, e.g. `p_head_003`.
    pub fn name(&self) -> String {
        let a = ANCHORS.get(self.anchor as usize).copied().unwrap_or("p_head");
        format!("{a}_{:03}", self.prop_id)
    }

    /// A texture's name, e.g. `p_head_diff_003_b`.
    pub fn texture_name(&self, tex: usize) -> String {
        let a = ANCHORS.get(self.anchor as usize).copied().unwrap_or("p_head");
        let letter = (b'a' + (tex % 26) as u8) as char;
        format!("{a}_diff_{:03}_{letter}", self.prop_id)
    }
}

fn drawable(d: MStruct<'_>, index: u32) -> Drawable {
    let textures =
        d.structs(8, 3).map(|t| TexVariant { tex_id: t.u8(0), distribution: t.u8(1) }).collect();
    Drawable {
        index,
        prop_mask: d.u8(0),
        alternatives: d.u8(1),
        textures,
        // clothData.ownsCloth.
        cloth: d.u8(24) != 0,
    }
}

impl VariationInfo {
    /// Reads a `CPedVariationInfo` resource meta.
    pub fn from_meta(res: &Resource<'_>) -> Option<Self> {
        let meta = Meta::new(res);
        let root = meta.root()?;
        let mut out = VariationInfo { dlc_name: root.u32(104), ..Default::default() };
        let comps: Vec<MStruct<'_>> = root.structs(16, 24).collect();
        for c in 0..12 {
            let i = root.u8(4 + c);
            // 255: the ped has no such component.
            if i == 255 {
                continue;
            }
            let Some(cd) = comps.get(i as usize) else { continue };
            out.components[c].drawables =
                cd.structs(8, 48).enumerate().map(|(k, d)| drawable(d, k as u32)).collect();
        }
        let prop_info = root.sub(64, 0);
        // Props are numbered within their anchor, in file order.
        let mut per_anchor = [0u8; 16];
        for p in prop_info.structs(8, 56) {
            let anchor = p.u8(50);
            // Files are numbered by order within the anchor, which `propId` repeats.
            let slot = &mut per_anchor[(anchor as usize).min(15)];
            let prop_id = *slot;
            *slot = slot.saturating_add(1);
            out.props.push(Prop {
                anchor,
                prop_id,
                textures: p.structs(24, 12).map(|t| t.u8(8)).collect(),
            });
        }
        Some(out)
    }

    /// Whether any component has a drawable.
    pub fn is_empty(&self) -> bool {
        self.components.iter().all(|c| c.drawables.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_codewalker() {
        let d = Drawable {
            index: 2,
            prop_mask: 0x10,
            alternatives: 1,
            textures: vec![
                TexVariant { tex_id: 0, distribution: 0 },
                TexVariant { tex_id: 1, distribution: 0 },
            ],
            cloth: false,
        };
        assert_eq!(d.name(3, 0), "uppr_002_r");
        assert_eq!(d.name(3, 1), "uppr_002_r_1");
        assert_eq!(d.texture_name(3, 1), "uppr_diff_002_b_whi");
        let p = Prop { anchor: 1, prop_id: 4, textures: vec![0] };
        assert_eq!(p.name(), "p_eyes_004");
        assert_eq!(p.texture_name(0), "p_eyes_diff_004_a");
    }
}
