//! What the viewers draw: meshes with their bones and paint layers, the textures they sample,
//! and a frame around them. The ped and vehicle builders fill one; the app hands it to the model
//! view as it is.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use athanor_formats::Resource;
use athanor_formats::drawable::{Drawable, DrawableDictionary, Lod};
use athanor_formats::texture::{Texture, TextureDictionary};
use athanor_game::{FileKind, GameFs};
use athanor_world::mesh::{Mesh, SkinVertex};
use athanor_world::texture::TextureData;

use crate::catalog::{Catalog, Loc, Note};

/// One LOD of one piece: a component, a prop, the body, a wheel or a mod.
pub struct Piece {
    /// The viewer's group, for hiding.
    pub group: u32,
    pub lod: u8,
    pub mesh: Mesh,
    pub skin: Vec<SkinVertex>,
    /// Per part, its vehicle paint layer (0 for none).
    pub paint: Vec<u8>,
}

#[derive(Default)]
pub struct Scene {
    pub pieces: Vec<Piece>,
    pub textures: Vec<(u32, TextureData)>,
    pub centre: [f32; 3],
    pub radius: f32,
    /// What building found: missing files, escrow, textures not found.
    pub notes: Vec<Note>,
}

impl Scene {
    /// Frames the high LOD of everything.
    pub fn frame(&mut self) {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        let best = self.pieces.iter().map(|p| p.lod).min().unwrap_or(0);
        for p in self.pieces.iter().filter(|p| p.lod == best) {
            for v in &p.mesh.vertices {
                for k in 0..3 {
                    lo[k] = lo[k].min(v.position[k]);
                    hi[k] = hi[k].max(v.position[k]);
                }
            }
        }
        if lo[0] <= hi[0] {
            self.centre = std::array::from_fn(|k| (lo[k] + hi[k]) * 0.5);
            let d: [f32; 3] = std::array::from_fn(|k| hi[k] - lo[k]);
            self.radius = ((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() * 0.5).max(0.05);
        } else {
            self.centre = [0.; 3];
            self.radius = 1.;
        }
    }

    pub fn note(&mut self, warning: bool, text: impl Into<String>) {
        let text = text.into();
        if warning {
            log::warn!("{text}");
        }
        self.notes.push(Note { warning, text });
    }

    pub fn triangles(&self, lod: u8) -> u64 {
        self.pieces
            .iter()
            .filter(|p| p.lod == lod)
            .flat_map(|p| &p.mesh.parts)
            .map(|p| p.index_count as u64 / 3)
            .sum()
    }
}

/// Resources read once per model and kept while it is shown, so changing a component or mod
/// reads only the new file.
#[derive(Default)]
pub struct Files {
    map: Mutex<HashMap<(u32, FileKind), Option<Arc<Resource<'static>>>>>,
}

impl Files {
    /// The resource at `loc`, cached under `key`. Reasons it could not be read go to `notes`.
    pub fn get(
        &self,
        fs: Option<&GameFs>,
        key: (u32, FileKind),
        loc: Option<&Loc>,
        notes: &mut Vec<Note>,
    ) -> Option<Arc<Resource<'static>>> {
        if let Some(r) = self.map.lock().ok()?.get(&key) {
            return r.clone();
        }
        let r = loc.and_then(|l| {
            let r = Catalog::resource(fs, l).map(Arc::new);
            if r.is_none() {
                notes.push(Note { warning: true, text: Catalog::why_unreadable(fs, l) });
            }
            r
        });
        self.map.lock().ok()?.insert(key, r.clone());
        r
    }

    /// A file by name hash and type, found through the catalog.
    pub fn find(
        &self,
        cat: &Catalog,
        fs: Option<&GameFs>,
        hash: u32,
        kind: FileKind,
        notes: &mut Vec<Note>,
    ) -> Option<Arc<Resource<'static>>> {
        if let Some(r) = self.map.lock().ok()?.get(&(hash, kind)) {
            return r.clone();
        }
        let loc = cat.find(fs, hash, kind);
        self.get(fs, (hash, kind), loc.as_ref(), notes)
    }
}

/// The first drawable of a `.ydd` holding one, as a ped's component files do.
pub fn first_drawable<'r>(res: &'r Resource<'r>) -> Option<Drawable<'r>> {
    DrawableDictionary::from_ydd(res).entries().next().map(|(_, d)| d)
}

/// Textures a scene samples, gathered from the drawables' own dictionaries and then from the
/// texture dictionaries given, nearest first.
#[derive(Default)]
pub struct TexGather {
    /// Referenced textures by name hash, with their names.
    want: HashMap<u32, String>,
    have: HashMap<u32, TextureData>,
    /// Texture name hash -> the hash it is drawn as (a livery's sign texture, a ped
    /// component's chosen diffuse).
    pub redirect: HashMap<u32, u32>,
}

impl TexGather {
    /// Notes the textures `d` samples and takes those it embeds.
    pub fn add_drawable(&mut self, d: &Drawable<'_>) {
        let Some(sg) = d.shader_group() else { return };
        if let Some(td) = sg.texture_dictionary() {
            self.take_all(&td);
        }
        for s in sg.shaders() {
            for (_, t) in s.textures() {
                if !t.name().is_empty() {
                    self.want.entry(t.name_hash()).or_insert_with(|| t.name().to_ascii_lowercase());
                }
            }
        }
    }

    /// Takes every texture of `td` not already had.
    pub fn take_all(&mut self, td: &TextureDictionary<'_>) {
        for t in td.textures() {
            self.take(t.name_hash(), &t);
        }
    }

    pub fn take(&mut self, hash: u32, t: &Texture<'_>) {
        if !self.have.contains_key(&hash)
            && let Some(data) = TextureData::from_texture(t, u32::MAX)
        {
            self.have.insert(hash, data);
        }
    }

    /// Whether any referenced texture is still missing.
    pub fn missing(&self) -> bool {
        self.want.keys().any(|h| !self.have.contains_key(h))
    }

    /// Takes the referenced textures `td` holds.
    pub fn search(&mut self, td: &TextureDictionary<'_>) {
        let want: Vec<u32> =
            self.want.keys().copied().filter(|h| !self.have.contains_key(h)).collect();
        for h in want {
            if let Some(t) = td.get(h) {
                self.take(h, &t);
            }
        }
    }

    /// Referenced texture names, for matching (sign textures).
    pub fn wanted(&self) -> impl Iterator<Item = (u32, &str)> {
        self.want.iter().map(|(h, n)| (*h, n.as_str()))
    }

    /// Searches the dictionaries named, nearest first, through the catalog.
    pub fn search_dicts(
        &mut self,
        cat: &Catalog,
        fs: Option<&GameFs>,
        files: &Files,
        dicts: &[u32],
        notes: &mut Vec<Note>,
    ) {
        for &h in dicts {
            if !self.missing() {
                break;
            }
            if let Some(res) = files.find(cat, fs, h, FileKind::Ytd, notes) {
                self.search(&TextureDictionary::from_ytd(&res));
            }
        }
    }

    /// The textures, with redirects applied, and the names of those not found.
    pub fn finish(mut self) -> (Vec<(u32, TextureData)>, Vec<String>) {
        for (from, to) in std::mem::take(&mut self.redirect) {
            if let Some(d) = self.have.get(&to).cloned() {
                self.have.insert(from, d);
            }
        }
        let mut missing: Vec<String> = self
            .want
            .iter()
            .filter(|(h, _)| !self.have.contains_key(h))
            .map(|(_, n)| n.clone())
            .collect();
        missing.sort_unstable();
        (self.have.into_iter().collect(), missing)
    }
}

/// Notes the textures not found, in one line.
pub fn note_missing(notes: &mut Vec<Note>, missing: &[String]) {
    if missing.is_empty() {
        return;
    }
    let shown: Vec<&str> = missing.iter().take(12).map(String::as_str).collect();
    let more = missing.len().saturating_sub(shown.len());
    notes.push(Note {
        warning: true,
        text: format!(
            "{} textures were not found in the model, its texture dictionary or their parents (they draw grey): {}{}",
            missing.len(),
            shown.join(", "),
            if more > 0 { format!(" and {more} more") } else { String::new() }
        ),
    });
}

/// The LODs a drawable has.
pub fn lods(d: &Drawable<'_>) -> Vec<Lod> {
    Lod::ALL.into_iter().filter(|&l| d.has_lod(l)).collect()
}
