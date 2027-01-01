//! A ped as CodeWalker's ped viewer loads it (`Ped.Init`, `SetComponentDrawable`): the
//! skeleton from the ped's `.yft`, its variation file, and for each of the twelve components a
//! drawable from the ped's `.ydd` or its folder of component files, with the chosen texture in
//! place of the drawable's diffuse. Props hang from their anchor bones.

use std::sync::Arc;

use athanor_crypto::hash::joaat_lower;
use athanor_formats::anim::{BoneClip, ClipInfo, Sample};
use athanor_formats::drawable::{Drawable, DrawableDictionary};
use athanor_formats::fragment::Fragment;
use athanor_formats::pedvar::{ANCHOR_BONES, ANCHORS, COMPONENTS, VariationInfo};
use athanor_formats::texture::TextureDictionary;
use athanor_game::{FileKind, GameFs};
use athanor_world::mesh::{convert_skinned, place};

use crate::catalog::{Catalog, Note, PedFiles};
use crate::meta::PedInit;
use crate::pose::{Rows, Skel};
use crate::scene::{Files, Piece, Scene, TexGather, first_drawable, lods, note_missing};

/// The groups of a ped scene: components 0 to 11, then props by anchor.
pub const PROP_GROUP: u32 = 12;

/// The synthetic texture hash a component's chosen diffuse is drawn under.
const OVERRIDE: u32 = 0x5EDC_0000;

/// A component's choice: drawable, alternate, texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompSel {
    pub drawable: usize,
    pub alt: u8,
    pub texture: usize,
}

/// What the viewer shows of a ped.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PedSel {
    pub comps: [Option<CompSel>; 12],
    /// Per anchor: an index into the variation's props and a texture.
    pub props: [Option<(usize, usize)>; 13],
}

pub struct Ped {
    pub init: PedInit,
    /// Where the ped was defined.
    pub source: String,
    pub skel: Arc<Skel>,
    pub info: Option<VariationInfo>,
    pub files: PedFiles,
    yft: Option<Arc<athanor_formats::Resource<'static>>>,
    ydd: Option<Arc<athanor_formats::Resource<'static>>>,
    ytd: Option<Arc<athanor_formats::Resource<'static>>>,
    cache: Files,
    pub notes: Vec<Note>,
}

impl Ped {
    /// Loads ped `index` of the catalog's tables.
    pub fn load(cat: &Catalog, fs: Option<&GameFs>, index: usize) -> Result<Ped, String> {
        let (init, source) = cat.tables.peds.get(index).cloned().ok_or("No such ped")?;
        let name = init.name.to_ascii_lowercase();
        let h = joaat_lower(name.as_bytes());
        let cache = Files::default();
        let mut notes = Vec::new();
        let yft = cache.find(cat, fs, h, FileKind::Yft, &mut notes);
        let ydd = cache.find(cat, fs, h, FileKind::Ydd, &mut notes);
        let ytd = cache.find(cat, fs, h, FileKind::Ytd, &mut notes);
        let skel = yft
            .as_deref()
            .and_then(|r| Fragment::from_yft(r).drawable())
            .and_then(|d| d.drawable().skeleton())
            .map(|s| Skel::from_skeleton(&s));
        let skel = match skel {
            Some(s) => s,
            None => {
                notes.push(Note {
                    warning: true,
                    text: format!(
                        "{name}.yft (the ped's skeleton) was not found or has no skeleton; components draw in their bind pose and animations do nothing"
                    ),
                });
                Skel::default()
            }
        };
        let files = cat.peds.get(&h).cloned().unwrap_or_default();
        let info = match &files.ymt {
            Some(loc) => match Catalog::resource(fs, loc) {
                Some(r) => {
                    let v = VariationInfo::from_meta(&r);
                    if v.is_none() {
                        notes.push(Note {
                            warning: true,
                            text: format!(
                                "{}: not a ped variation file (CPedVariationInfo)",
                                Catalog::describe(fs, loc)
                            ),
                        });
                    }
                    v
                }
                None => {
                    notes.push(Note { warning: true, text: Catalog::why_unreadable(fs, loc) });
                    None
                }
            },
            None => {
                notes.push(Note {
                    warning: false,
                    text: format!(
                        "{name} has no variation file ({name}.ymt); every drawable of {name}.ydd is shown"
                    ),
                });
                None
            }
        };
        if ydd.is_none() && files.ydd.is_empty() {
            notes.push(Note {
                warning: true,
                text: format!(
                    "{name} has no drawables: neither {name}.ydd nor a {name} folder of component files was found in the game or the FiveM resources"
                ),
            });
        }
        Ok(Ped { init, source, skel: Arc::new(skel), info, files, yft, ydd, ytd, cache, notes })
    }

    pub fn name(&self) -> &str {
        &self.init.name
    }

    /// Every component's first drawable, alternate and texture, as CodeWalker's
    /// `LoadDefaultComponents`.
    pub fn default_selection(&self) -> PedSel {
        let mut s = PedSel::default();
        if let Some(v) = &self.info {
            for (c, comp) in v.components.iter().enumerate() {
                if !comp.drawables.is_empty() {
                    s.comps[c] = Some(CompSel::default());
                }
            }
        }
        s
    }

    /// Builds the scene for a selection.
    pub fn build(&self, cat: &Catalog, fs: Option<&GameFs>, sel: &PedSel) -> Scene {
        let mut scene = Scene::default();
        let mut notes = Vec::new();
        let mut tex = TexGather::default();
        if let Some(ytd) = &self.ytd {
            tex.take_all(&TextureDictionary::from_ytd(ytd));
        }
        let base = self.ydd.as_deref().map(DrawableDictionary::from_ydd);
        match &self.info {
            Some(info) => {
                for (c, cs) in sel.comps.iter().enumerate() {
                    let Some(cs) = cs else { continue };
                    let Some(dr) = info.components[c].drawables.get(cs.drawable) else { continue };
                    let name = dr.name(c, cs.alt);
                    let tname = dr.texture_name(c, cs.texture);
                    self.add_component(
                        cat,
                        fs,
                        base.as_ref(),
                        c as u32,
                        &name,
                        &tname,
                        None,
                        &mut scene,
                        &mut tex,
                        &mut notes,
                    );
                }
                for (a, ps) in sel.props.iter().enumerate() {
                    let Some((pi, ti)) = *ps else { continue };
                    let Some(p) = info.props.get(pi) else { continue };
                    let bone = self.skel.by_tag(ANCHOR_BONES[a]).map(|b| b as u16);
                    self.add_component(
                        cat,
                        fs,
                        None,
                        PROP_GROUP + a as u32,
                        &p.name(),
                        &p.texture_name(ti),
                        Some(bone),
                        &mut scene,
                        &mut tex,
                        &mut notes,
                    );
                }
            }
            None => {
                // No variation file: every drawable of the ped's dictionary, one group each.
                if let Some(dict) = &base {
                    for (g, (_, d)) in dict.entries().enumerate().take(PROP_GROUP as usize) {
                        self.add_drawable(&d, g as u32, None, None, &mut scene, &mut tex);
                    }
                } else if let Some(d) =
                    self.yft.as_deref().and_then(|r| Fragment::from_yft(r).drawable())
                {
                    self.add_drawable(&d.drawable(), 0, None, None, &mut scene, &mut tex);
                }
            }
        }
        // Shared ped textures the components do not carry.
        if tex.missing() {
            let dicts = [joaat_lower(self.init.name.to_ascii_lowercase().as_bytes())];
            tex.search_dicts(cat, fs, &self.cache, &dicts, &mut notes);
        }
        let (textures, missing) = tex.finish();
        scene.textures = textures;
        // Overrides stand in for the drawables' own diffuse names, which never resolve.
        note_missing(&mut notes, &missing);
        scene.notes = notes;
        scene.frame();
        scene
    }

    #[allow(clippy::too_many_arguments)]
    fn add_component(
        &self,
        cat: &Catalog,
        fs: Option<&GameFs>,
        base: Option<&DrawableDictionary<'_>>,
        group: u32,
        name: &str,
        tname: &str,
        anchor: Option<Option<u16>>,
        scene: &mut Scene,
        tex: &mut TexGather,
        notes: &mut Vec<Note>,
    ) {
        let h = joaat_lower(name.as_bytes());
        let th = joaat_lower(tname.as_bytes());
        // The texture: the ped's dictionary, else its own file.
        let mut chosen = None;
        if let Some(ytd) = &self.ytd
            && let Some(t) = TextureDictionary::from_ytd(ytd).get(th)
        {
            tex.take(th, &t);
            chosen = Some(th);
        }
        if chosen.is_none() {
            let loc = self.files.ytd.get(&th);
            if let Some(r) = self.cache.get(fs, (th, FileKind::Ytd), loc, notes)
                && let Some(t) = TextureDictionary::from_ytd(&r).textures().next()
            {
                tex.take(th, &t);
                chosen = Some(th);
            }
        }
        if chosen.is_none() {
            notes.push(Note {
                warning: false,
                text: format!("{tname}: texture not found; {name} keeps its own"),
            });
        }
        // The drawable: the ped's dictionary, else its own file.
        if let Some(d) = base.and_then(|b| b.get(h)) {
            self.add_drawable(&d, group, chosen, anchor, scene, tex);
            return;
        }
        let loc = self.files.ydd.get(&h);
        let Some(res) = self.cache.get(fs, (h, FileKind::Ydd), loc, notes) else {
            if loc.is_none() {
                let what = if group >= PROP_GROUP {
                    format!("prop {name}")
                } else {
                    format!("{} drawable {name}", COMPONENTS[group as usize])
                };
                notes.push(Note {
                    warning: true,
                    text: format!(
                        "{what} is listed in the variation file but no {name}.ydd was found for {} (looked in {}.ydd and the {} folder{})",
                        self.init.name,
                        self.init.name,
                        self.init.name,
                        if cat.fivem_root.is_some() {
                            ", and as ped^file names in the FiveM resources"
                        } else {
                            ""
                        }
                    ),
                });
            }
            return;
        };
        if let Some(d) = first_drawable(&res) {
            self.add_drawable(&d, group, chosen, anchor, scene, tex);
        }
        // Cloth: CodeWalker simulates it; here it stays in its bind pose.
        if self.files.yld.contains_key(&h) {
            notes.push(Note {
                warning: false,
                text: format!("{name} has cloth (.yld), shown in its rest shape"),
            });
        }
    }

    /// Adds a drawable's LODs, posed by the ped's skeleton: each bone by its tag, or all of it
    /// on `anchor` for a prop.
    fn add_drawable(
        &self,
        d: &Drawable<'_>,
        group: u32,
        diffuse: Option<u32>,
        anchor: Option<Option<u16>>,
        scene: &mut Scene,
        tex: &mut TexGather,
    ) {
        tex.add_drawable(d);
        let own = d.skeleton();
        let skel = &self.skel;
        let remap = |b: u16| -> Option<u16> {
            if let Some(a) = anchor {
                return a;
            }
            match &own {
                Some(s) => {
                    let tag = s.bones().nth(b as usize)?.tag();
                    skel.by_tag(tag).map(|i| i as u16)
                }
                None => (usize::from(b) < skel.len()).then_some(b),
            }
        };
        let over = OVERRIDE | group;
        // A prop is modelled about its anchor: put it there at rest, so the anchor's skinning
        // carries it.
        let at = anchor.flatten().map(|b| self.skel.rest_world()[b as usize]);
        for lod in lods(d) {
            let Some(s) = convert_skinned(d, lod, None, &remap) else { continue };
            let mut mesh = s.mesh;
            if let Some(m) = &at {
                place(&mut mesh.vertices, m);
            }
            if diffuse.is_some() {
                // As CodeWalker sets every geometry's DiffuseSampler to the chosen texture.
                for p in &mut mesh.parts {
                    if let Some(t) = &mut p.diffuse {
                        t.hash = over;
                        t.embedded = false;
                    }
                }
            }
            scene.pieces.push(Piece {
                group,
                lod: lod as u8,
                mesh,
                skin: s.skin,
                paint: Vec::new(),
            });
        }
        if let Some(t) = diffuse {
            tex.redirect.insert(over, t);
        }
    }

    /// The ped's default clip dictionary.
    pub fn clip_dictionary(&self) -> &str {
        &self.init.clip_dictionary
    }
}

/// The clips of a dictionary, by name.
pub fn clip_list(cat: &Catalog, fs: Option<&GameFs>, dict: &str) -> Result<Vec<ClipInfo>, String> {
    let h = joaat_lower(dict.to_ascii_lowercase().as_bytes());
    let loc = cat.find(fs, h, FileKind::Ycd).ok_or_else(|| format!("{dict}.ycd was not found"))?;
    let res = Catalog::resource(fs, &loc).ok_or_else(|| Catalog::why_unreadable(fs, &loc))?;
    Ok(athanor_formats::anim::clips(&res))
}

/// A clip of a dictionary, decoded.
pub fn load_clip(
    cat: &Catalog,
    fs: Option<&GameFs>,
    dict: &str,
    clip: u32,
) -> Result<BoneClip, String> {
    let h = joaat_lower(dict.to_ascii_lowercase().as_bytes());
    let loc = cat.find(fs, h, FileKind::Ycd).ok_or_else(|| format!("{dict}.ycd was not found"))?;
    let res = Catalog::resource(fs, &loc).ok_or_else(|| Catalog::why_unreadable(fs, &loc))?;
    athanor_formats::anim::bone_clip(&res, clip)
        .ok_or_else(|| format!("{dict}: the clip has no bone animation"))
}

/// Poses a skeleton over time: skinning matrices at `t` seconds.
pub struct Poser {
    pub skel: Arc<Skel>,
    pub clip: Option<Arc<BoneClip>>,
    pub root_motion: bool,
    /// Bones whose skinning collapses (hidden extras, parts a mod replaces).
    pub hidden: Vec<bool>,
    /// A second palette after the first that is never hidden, for mods that follow bones the
    /// stock parts of which are hidden.
    pub doubled: bool,
}

impl Poser {
    pub fn pose(&self, t: f64) -> Vec<Rows> {
        let world = match &self.clip {
            Some(c) => {
                let mut samples: Vec<Sample> = Vec::with_capacity(256);
                c.sample(t, &mut samples);
                self.skel.posed_world(&samples, self.root_motion)
            }
            None => self.skel.rest_world(),
        };
        let mut skin = self.skel.skin(&world, &self.hidden);
        if self.doubled {
            let all = self.skel.skin(&world, &[]);
            skin.extend(all);
        }
        skin
    }
}

/// The anchors' names, for the viewer.
pub fn anchor_label(a: usize) -> &'static str {
    match ANCHORS.get(a).copied().unwrap_or("") {
        "p_head" => "Hats",
        "p_eyes" => "Glasses",
        "p_ears" => "Ears",
        "p_mouth" => "Mouth",
        "p_lhand" => "Left hand",
        "p_rhand" => "Right hand",
        "p_lwrist" => "Left wrist",
        "p_rwrist" => "Right wrist",
        "p_hip" => "Hip",
        "p_lfoot" => "Left foot",
        "p_rfoot" => "Right foot",
        "p_ph_l_hand" => "Left hand (phone)",
        "p_ph_r_hand" => "Right hand (phone)",
        _ => "Prop",
    }
}
