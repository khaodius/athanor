//! A vehicle as CodeWalker's vehicle viewer loads it (`Vehicle.Init`, `RenderFragment`): its
//! fragment (`name_hi.yft` for high detail), the physics children's drawables placed by the
//! fragment transforms, wheels copied to every wheel bone and mirrored on the right, and the
//! convertible roof clip. Beyond CodeWalker: mod kit parts on their bones, extras, liveries
//! from the sign textures and paint by layer.

use std::collections::HashMap;
use std::sync::Arc;

use athanor_crypto::hash::joaat_lower;
use athanor_formats::Resource;
use athanor_formats::anim::BoneClip;
use athanor_formats::drawable::{Drawable, Lod};
use athanor_formats::fragment::Fragment;
use athanor_formats::texture::TextureDictionary;
use athanor_game::{FileKind, GameFs};
use athanor_world::mesh::{convert_skinned, paint_layer, place};

use crate::catalog::{Catalog, Note};
use crate::meta::{Colour, Kit, MOD_TYPE_LABELS, ModVisible, VehicleInit};
use crate::pose::{Rows, Skel, invert};
use crate::scene::{Files, Piece, Scene, TexGather, lods, note_missing};
use crate::{FRONT_WHEELS, REAR_WHEELS, RIGHT_WHEELS};

/// An extra (`extra_N` bone) the vehicle has.
#[derive(Debug, Clone)]
pub struct Extra {
    pub number: u32,
    pub bone: usize,
}

/// The mods of one type a kit offers.
#[derive(Debug, Clone)]
pub struct ModSlot {
    pub kind: u8,
    pub label: &'static str,
    /// Indices into the kit's mods.
    pub mods: Vec<usize>,
}

/// What the viewer shows of a vehicle.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VehSel {
    pub hi: bool,
    /// The kit in use, by index into [`Vehicle::kits`].
    pub kit: Option<usize>,
    /// Per mod type, the kit's mod chosen.
    pub mods: Vec<(u8, usize)>,
    /// Extras switched off, by extra number.
    pub extras_off: Vec<u32>,
    /// A sign texture, by index into [`Vehicle::liveries`].
    pub livery: Option<usize>,
}

pub struct Vehicle {
    pub init: VehicleInit,
    pub source: String,
    pub skel: Arc<Skel>,
    pub extras: Vec<Extra>,
    pub kits: Vec<Kit>,
    /// Sign textures, the liveries: (name, hash), in number order.
    pub liveries: Vec<(String, u32)>,
    /// Colour combinations from carvariations: indices into the colour table.
    pub colours: Vec<[u8; 6]>,
    pub has_hi: bool,
    pub conv_roof: Option<Arc<BoneClip>>,
    cache: Files,
    pub notes: Vec<Note>,
}

fn extra_number(name: &str) -> Option<u32> {
    name.strip_prefix("extra_")?.parse().ok()
}

/// `name_sign_N`: N.
fn sign_number(name: &str) -> Option<u32> {
    let (_, n) = name.rsplit_once("_sign_")?;
    n.parse().ok()
}

/// A fragment transform (SharpDX row-major, translation in the last row) as rows.
fn frag_rows(m: [f32; 16], offset: [f32; 3], mirror: bool) -> Rows {
    let mut r: Rows = std::array::from_fn(|i| [m[i], m[4 + i], m[8 + i], m[12 + i] + offset[i]]);
    if mirror {
        // CodeWalker's right hand side wheel flip: the rotation becomes diag(-1, 1, -1).
        for (i, row) in r.iter_mut().enumerate() {
            row[0] = if i == 0 { -1. } else { 0. };
            row[1] = if i == 1 { 1. } else { 0. };
            row[2] = if i == 2 { -1. } else { 0. };
        }
    }
    r
}

impl Vehicle {
    /// Loads vehicle `index` of the catalog's tables.
    pub fn load(cat: &Catalog, fs: Option<&GameFs>, index: usize) -> Result<Vehicle, String> {
        let (init, source) = cat.tables.vehicles.get(index).cloned().ok_or("No such vehicle")?;
        let name = init.model.to_ascii_lowercase();
        let h = joaat_lower(name.as_bytes());
        let cache = Files::default();
        let mut notes = Vec::new();
        let has_hi =
            cat.find(fs, joaat_lower(format!("{name}_hi").as_bytes()), FileKind::Yft).is_some();
        let yft = cache.find(cat, fs, h, FileKind::Yft, &mut notes).ok_or_else(|| {
            let mut why = format!("{name}.yft was not found in the game");
            if cat.fivem_root.is_some() {
                why.push_str(" or in any enabled FiveM resource's stream folder");
            }
            if let Some(n) = notes.first() {
                why = n.text.clone();
            }
            why
        })?;
        let frag = Fragment::from_yft(&yft);
        let skel = frag
            .drawable()
            .and_then(|d| d.drawable().skeleton())
            .map(|s| Skel::from_skeleton(&s))
            .unwrap_or_default();
        let mut skel = skel;
        // Vehicle parts are rigid and placed at rest: skin relative to the rest pose, so an
        // unanimated bone is exactly where the fragment put it.
        let rest = skel.rest_world();
        for (b, r) in skel.bones.iter_mut().zip(&rest) {
            b.bind_inv = invert(r);
        }
        let mut extras: Vec<Extra> = skel
            .bones
            .iter()
            .enumerate()
            .filter_map(|(i, b)| Some(Extra { number: extra_number(&b.name)?, bone: i }))
            .collect();
        extras.sort_by_key(|e| e.number);
        // Kits from carvariations, in its order.
        let mut kits = Vec::new();
        if let Some(v) = cat.tables.variation(h) {
            for k in &v.kits {
                match cat.tables.kit(*k) {
                    Some(kit) => kits.push(kit.clone()),
                    None if *k != joaat_lower(b"0_default_modkit") => notes.push(Note {
                        warning: true,
                        text: format!(
                            "{name}: kit 0x{k:08X} named in carvariations is not in any carcols file"
                        ),
                    }),
                    None => {}
                }
            }
        } else {
            notes.push(Note {
                warning: false,
                text: format!(
                    "{name} has no carvariations entry: no colour combinations or mod kits"
                ),
            });
        }
        let colours = cat.tables.variation(h).map(|v| v.colours.clone()).unwrap_or_default();
        // Liveries: the sign textures of the vehicle's dictionaries.
        let mut liveries: Vec<(String, u32)> = Vec::new();
        let mut add_signs = |td: &TextureDictionary<'_>| {
            for t in td.textures() {
                let n = t.name().to_ascii_lowercase();
                if sign_number(&n).is_some() && !liveries.iter().any(|(x, _)| *x == n) {
                    liveries.push((n, t.name_hash()));
                }
            }
        };
        if let Some(td) =
            frag.drawable().and_then(|d| d.drawable().shader_group()?.texture_dictionary())
        {
            add_signs(&td);
        }
        let txd = joaat_lower(init.txd.to_ascii_lowercase().as_bytes());
        for t in [h, txd] {
            if let Some(r) = cache.find(cat, fs, t, FileKind::Ytd, &mut notes) {
                add_signs(&TextureDictionary::from_ytd(&r));
            }
        }
        liveries.sort_by_key(|(n, _)| sign_number(n).unwrap_or(0));
        let conv_roof = if !init.conv_roof_dict.is_empty()
            && !init.conv_roof_dict.eq_ignore_ascii_case("null")
        {
            let clip = joaat_lower(init.conv_roof_clip.to_ascii_lowercase().as_bytes());
            match crate::ped::load_clip(cat, fs, &init.conv_roof_dict, clip) {
                Ok(c) => Some(Arc::new(c)),
                Err(e) => {
                    notes.push(Note {
                        warning: true,
                        text: format!("Convertible roof {}: {e}", init.conv_roof_clip),
                    });
                    None
                }
            }
        } else {
            None
        };
        Ok(Vehicle {
            init,
            source,
            skel: Arc::new(skel),
            extras,
            kits,
            liveries,
            colours,
            has_hi,
            conv_roof,
            cache,
            notes,
        })
    }

    pub fn name(&self) -> &str {
        &self.init.model
    }

    /// The mod types a kit offers, in type order.
    pub fn slots(&self, kit: usize) -> Vec<ModSlot> {
        let Some(k) = self.kits.get(kit) else { return Vec::new() };
        let mut by: HashMap<u8, Vec<usize>> = HashMap::new();
        for (i, m) in k.mods.iter().enumerate() {
            by.entry(m.kind).or_default().push(i);
        }
        let mut v: Vec<ModSlot> = by
            .into_iter()
            .map(|(kind, mods)| ModSlot {
                kind,
                label: MOD_TYPE_LABELS.get(kind as usize).copied().unwrap_or("Other"),
                mods,
            })
            .collect();
        v.sort_by_key(|s| s.kind);
        v
    }

    pub fn default_selection(&self) -> VehSel {
        VehSel { hi: self.has_hi, kit: (!self.kits.is_empty()).then_some(0), ..Default::default() }
    }

    fn chosen_mods<'a>(&'a self, sel: &VehSel) -> Vec<&'a ModVisible> {
        let Some(kit) = sel.kit.and_then(|k| self.kits.get(k)) else { return Vec::new() };
        sel.mods.iter().filter_map(|&(_, i)| kit.mods.get(i)).collect()
    }

    /// Bones hidden: extras switched off and the stock parts chosen mods replace.
    pub fn hidden(&self, sel: &VehSel) -> Vec<bool> {
        let mut hidden = vec![false; self.skel.len()];
        for e in &self.extras {
            if sel.extras_off.contains(&e.number) {
                hidden[e.bone] = true;
            }
        }
        for m in self.chosen_mods(sel) {
            for b in &m.turn_off_bones {
                if let Some(i) = self.skel.by_name(*b) {
                    hidden[i] = true;
                }
            }
        }
        hidden
    }

    /// The paint colours of a combination, by layer (1 primary to 7 dashboard).
    pub fn paint(&self, colours: &[Colour], combo: Option<usize>) -> [[f32; 4]; 8] {
        let mut p = [[1.; 4]; 8];
        let Some(c) = combo.and_then(|i| self.colours.get(i)) else { return p };
        // Primary, secondary, pearlescent, wheel; then interior trim and dashboard.
        let layer = [1usize, 2, 3, 4, 6, 7];
        for (k, &l) in layer.iter().enumerate() {
            if let Some(col) = colours.get(c[k] as usize) {
                p[l] = col.rgba();
            }
        }
        p
    }

    /// Builds the scene for a selection. Pieces use the doubled palette: bone `i` for stock
    /// parts, `n + i` for mods, which never hide.
    pub fn build(&self, cat: &Catalog, fs: Option<&GameFs>, sel: &VehSel) -> Scene {
        let mut scene = Scene::default();
        let mut notes = Vec::new();
        let name = self.init.model.to_ascii_lowercase();
        let h = joaat_lower(name.as_bytes());
        let hi_h = joaat_lower(format!("{name}_hi").as_bytes());
        let yft = if sel.hi && self.has_hi {
            self.cache.find(cat, fs, hi_h, FileKind::Yft, &mut notes)
        } else {
            None
        }
        .or_else(|| self.cache.find(cat, fs, h, FileKind::Yft, &mut notes));
        let Some(yft) = yft else {
            scene.note(true, format!("{name}.yft could not be read"));
            return scene;
        };
        let mut tex = TexGather::default();
        self.add_fragment(&yft, None, &mut scene, &mut tex);
        // Mods.
        let n = self.skel.len() as u16;
        for m in self.chosen_mods(sel) {
            for model in std::iter::once(m.model).chain(m.linked.iter().copied()) {
                let mut found = false;
                if let Some(r) = self.cache.find(cat, fs, model, FileKind::Yft, &mut notes) {
                    self.add_fragment(&r, Some((m, n)), &mut scene, &mut tex);
                    found = true;
                } else if let Some(r) = self.cache.find(cat, fs, model, FileKind::Ydr, &mut notes) {
                    let d = Drawable::from_ydr(&r);
                    self.add_drawable(&d, None, Some((m, n)), &mut scene, &mut tex);
                    found = true;
                }
                if !found {
                    let label =
                        if m.label.is_empty() { format!("0x{model:08X}") } else { m.label.clone() };
                    notes.push(Note {
                        warning: true,
                        text: format!(
                            "Mod {label} ({}): its model 0x{model:08X} was not found as a .yft or .ydr in the game or the FiveM resources",
                            MOD_TYPE_LABELS.get(m.kind as usize).copied().unwrap_or("?")
                        ),
                    });
                }
            }
        }
        // Livery: every sign texture the model samples draws as the chosen one.
        if let Some(&(_, chosen)) = sel.livery.and_then(|l| self.liveries.get(l)) {
            let signs: Vec<u32> =
                tex.wanted().filter(|(_, n)| sign_number(n).is_some()).map(|(h, _)| h).collect();
            for s in signs {
                if s != chosen {
                    tex.redirect.insert(s, chosen);
                }
            }
            // The chosen sign may not be referenced; take it from the dictionaries.
            for t in self.dicts(cat, sel) {
                if let Some(r) = self.cache.find(cat, fs, t, FileKind::Ytd, &mut notes)
                    && let Some(tx) = TextureDictionary::from_ytd(&r).get(chosen)
                {
                    tex.take(chosen, &tx);
                    break;
                }
            }
            if let Some(td) = Fragment::from_yft(&yft)
                .drawable()
                .and_then(|d| d.drawable().shader_group()?.texture_dictionary())
                && let Some(tx) = td.get(chosen)
            {
                tex.take(chosen, &tx);
            }
        }
        let dicts = self.dicts(cat, sel);
        tex.search_dicts(cat, fs, &self.cache, &dicts, &mut notes);
        let (textures, missing) = tex.finish();
        scene.textures = textures;
        note_missing(&mut notes, &missing);
        scene.notes = notes;
        scene.frame();
        scene
    }

    /// The texture dictionaries a vehicle's textures come from, nearest first: `name+hi` for
    /// the high detail model, its own, its `txdName` and the parents `vehicles.meta` gives, then
    /// `vehshare`.
    fn dicts(&self, cat: &Catalog, sel: &VehSel) -> Vec<u32> {
        let name = self.init.model.to_ascii_lowercase();
        let mut v = Vec::new();
        let push = |h: u32, v: &mut Vec<u32>| {
            if h != 0 && !v.contains(&h) {
                v.push(h);
            }
        };
        if sel.hi && self.has_hi {
            push(joaat_lower(format!("{name}+hi").as_bytes()), &mut v);
        }
        push(joaat_lower(name.as_bytes()), &mut v);
        let txd = joaat_lower(self.init.txd.to_ascii_lowercase().as_bytes());
        push(txd, &mut v);
        for p in cat.tables.txd_chain(txd) {
            push(p, &mut v);
        }
        push(joaat_lower(b"vehshare"), &mut v);
        v
    }

    /// Adds a fragment: its drawable posed by its default pose, and its physics children
    /// placed by the fragment transforms, wheels copied as CodeWalker copies them.
    fn add_fragment(
        &self,
        res: &Resource<'_>,
        m: Option<(&ModVisible, u16)>,
        scene: &mut Scene,
        tex: &mut TexGather,
    ) {
        let f = Fragment::from_yft(res);
        let pose = f.bone_pose();
        if let Some(d) = f.drawable() {
            self.add_drawable(&d.drawable(), pose.as_deref(), m, scene, tex);
        }
        let Some(pl) = f.physics_lod(0) else { return };
        let offset = pl.position_offset();
        let children: Vec<_> = pl.children().collect();
        let has_models = |d: &Drawable<'_>| d.has_lod(Lod::High);
        let (mut wheel_f, mut wheel_r) = (None, None);
        for c in &children {
            let Some(fd) = c.drawable() else { continue };
            let d = fd.drawable();
            if !has_models(&d) {
                continue;
            }
            let tag = c.bone_tag();
            if FRONT_WHEELS.contains(&tag) {
                wheel_f = Some(d);
            } else if REAR_WHEELS.contains(&tag) {
                wheel_r = Some(d);
            }
        }
        for (i, c) in children.iter().enumerate() {
            let tag = c.bone_tag();
            let own = c.drawable().map(|fd| fd.drawable()).filter(|d| has_models(d));
            let wheel = FRONT_WHEELS.contains(&tag) || REAR_WHEELS.contains(&tag);
            let d = if wheel {
                own.or(if FRONT_WHEELS.contains(&tag) {
                    wheel_f.or(wheel_r)
                } else {
                    wheel_r.or(wheel_f)
                })
            } else {
                own
            };
            let Some(d) = d else { continue };
            let Some(t) = pl.transform(i) else { continue };
            let at = frag_rows(t, offset, RIGHT_WHEELS.contains(&tag));
            let bone = self.skel.by_tag(tag).map(|b| b as u16);
            self.add_child(&d, &at, bone, m.map(|(_, n)| n), scene, tex);
        }
        if let Some(d) = f.cloth_drawable() {
            self.add_drawable(&d.drawable(), pose.as_deref(), m, scene, tex);
        }
    }

    fn add_child(
        &self,
        d: &Drawable<'_>,
        at: &Rows,
        bone: Option<u16>,
        shift: Option<u16>,
        scene: &mut Scene,
        tex: &mut TexGather,
    ) {
        tex.add_drawable(d);
        let remap = |_: u16| bone.map(|b| b + shift.unwrap_or(0));
        for lod in lods(d) {
            let Some(s) = convert_skinned(d, lod, None, &remap) else { continue };
            let mut mesh = s.mesh;
            place(&mut mesh.vertices, at);
            let paint = s.shaders.iter().map(|&sh| paint_layer(d, sh as usize)).collect();
            scene.pieces.push(Piece { group: 0, lod: lod as u8, mesh, skin: s.skin, paint });
        }
    }

    /// Adds a drawable of the vehicle (or of a mod, then on the never-hidden palette).
    fn add_drawable(
        &self,
        d: &Drawable<'_>,
        pose: Option<&[Rows]>,
        m: Option<(&ModVisible, u16)>,
        scene: &mut Scene,
        tex: &mut TexGather,
    ) {
        tex.add_drawable(d);
        let own = d.skeleton();
        let skel = &self.skel;
        let attach = m.and_then(|(mv, _)| skel.by_name(mv.bone)).map(|b| b as u16);
        let shift = m.map_or(0, |(_, n)| n);
        let remap = |b: u16| -> Option<u16> {
            let mapped = match &own {
                Some(s) if m.is_some() => {
                    s.bones().nth(b as usize).and_then(|x| skel.by_tag(x.tag())).map(|i| i as u16)
                }
                _ => (usize::from(b) < skel.len()).then_some(b),
            };
            // A mod's single root bone goes where the kit attaches it.
            let mapped = match (mapped, attach) {
                (Some(0), Some(a)) | (None, Some(a)) => Some(a),
                (x, _) => x,
            };
            mapped.map(|i| i + shift)
        };
        for lod in lods(d) {
            let Some(s) = convert_skinned(d, lod, pose, &remap) else { continue };
            let paint = s.shaders.iter().map(|&sh| paint_layer(d, sh as usize)).collect();
            scene.pieces.push(Piece {
                group: 0,
                lod: lod as u8,
                mesh: s.mesh,
                skin: s.skin,
                paint,
            });
        }
    }
}

/// A short list of what a kit's mods are, for the log and the command line.
pub fn describe_kit(k: &Kit) -> String {
    let mut by: HashMap<u8, usize> = HashMap::new();
    for m in &k.mods {
        *by.entry(m.kind).or_default() += 1;
    }
    let mut v: Vec<(u8, usize)> = by.into_iter().collect();
    v.sort_unstable();
    v.iter()
        .map(|(t, n)| format!("{} {n}", MOD_TYPE_LABELS.get(*t as usize).copied().unwrap_or("?")))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_transforms() {
        assert_eq!(sign_number("adder_sign_3"), Some(3));
        assert_eq!(sign_number("adder_sign"), None);
        assert_eq!(extra_number("extra_12"), Some(12));
        let mut m = [0f32; 16];
        m[0] = 1.;
        m[5] = 1.;
        m[10] = 1.;
        m[15] = 1.;
        m[12] = 2.;
        m[13] = 3.;
        let r = frag_rows(m, [0., 0., 1.], false);
        assert_eq!(r[0], [1., 0., 0., 2.]);
        assert_eq!(r[2], [0., 0., 1., 1.]);
        let f = frag_rows(m, [0.; 3], true);
        assert_eq!([f[0][0], f[1][1], f[2][2]], [-1., 1., -1.]);
        assert_eq!(f[1][3], 3.);
    }
}
