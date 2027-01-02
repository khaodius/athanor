//! Model geometry for generation, read from the game and project files: an archetype's
//! drawable converted at the detail wanted, as triangles with their materials, each material
//! named after its diffuse texture and given that texture's average colour.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use athanor_formats::drawable::{Drawable, DrawableDictionary, Lod};
use athanor_formats::fragment::Fragment;
use athanor_formats::texture::{Format, Texture, TextureDictionary};
use athanor_game::{FileKind, GameFs, WorldIndex};
use athanor_world::mesh::{Blend, Water, convert};

use crate::simplify::TriMesh;

/// A material of a model: what the proxy keeps of a shader.
#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    /// The diffuse texture's name, or its hash in hex when the name is not known.
    pub texture: String,
    pub texture_hash: u32,
    /// The texture's average colour, sRGB with alpha; grey when it could not be read.
    pub colour: [u8; 4],
    /// Drawn without blending or cut-outs: what occluders may be made from.
    pub opaque: bool,
}

/// A model in its own space.
#[derive(Debug, Clone, Default)]
pub struct Model {
    pub mesh: TriMesh,
    pub materials: Vec<Material>,
    /// The archetype's texture dictionary.
    pub txd: u32,
}

/// Which of a drawable's LODs to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Detail {
    /// The most detailed: for occluders.
    High,
    /// The least detailed there is: for proxies, which are simplified further anyway.
    Low,
}

/// Where models come from: anything that can give one by archetype.
pub trait ModelSource: Sync {
    fn model(&self, archetype: u32, detail: Detail) -> Option<Arc<Model>>;
}

/// Models read from the game's (and a project's loose) files, cached.
pub struct GameModels<'a> {
    pub fs: &'a GameFs,
    pub world: &'a WorldIndex,
    cache: Mutex<HashMap<(u32, Detail), Option<Arc<Model>>>>,
    colours: Mutex<HashMap<(u32, u32), [u8; 4]>>,
}

impl<'a> GameModels<'a> {
    pub fn new(fs: &'a GameFs, world: &'a WorldIndex) -> Self {
        Self { fs, world, cache: Default::default(), colours: Default::default() }
    }

    fn load(&self, archetype: u32, detail: Detail) -> Option<Model> {
        let a = *self.world.archetype(archetype)?;
        let (kind, file) = a.asset(self.fs)?;
        let res = self.fs.resource(file)?;
        let pose = (kind == FileKind::Yft).then(|| Fragment::from_yft(&res).bone_pose()).flatten();
        let drawable = match kind {
            FileKind::Ydr => Some(Drawable::from_ydr(&res)),
            FileKind::Ydd => DrawableDictionary::from_ydd(&res).get(archetype),
            FileKind::Yft => Fragment::from_yft(&res).drawable().map(|d| d.drawable()),
            _ => None,
        }?;
        let order: [Lod; 4] = match detail {
            Detail::High => [Lod::High, Lod::Medium, Lod::Low, Lod::VeryLow],
            Detail::Low => [Lod::VeryLow, Lod::Low, Lod::Medium, Lod::High],
        };
        let mesh = order.iter().find_map(|&l| convert(&drawable, l, pose.as_deref()))?;

        // Texture names and pixels the drawable carries.
        let mut names: HashMap<u32, String> = HashMap::new();
        if let Some(sg) = drawable.shader_group() {
            for s in sg.shaders() {
                for (_, t) in s.textures() {
                    let n = t.name();
                    if !n.is_empty() {
                        names.entry(t.name_hash()).or_insert_with(|| n.to_ascii_lowercase());
                    }
                }
            }
        }
        let embedded = drawable.shader_group().and_then(|g| g.texture_dictionary());

        let mut model = Model { txd: a.texture_dictionary, ..Default::default() };
        let mut by_key: HashMap<(u32, bool), u16> = HashMap::new();
        for p in &mesh.parts {
            if p.cable || p.billboard || p.water != Water::None || p.index_count < 3 {
                continue;
            }
            let hash = p.diffuse.map_or(0, |t| t.hash);
            let opaque = p.blend == Blend::Opaque && p.decal == 0;
            let mat = *by_key.entry((hash, opaque)).or_insert_with(|| {
                let texture = names.get(&hash).cloned().unwrap_or_else(|| format!("{hash:08x}"));
                let colour = embedded
                    .and_then(|d| d.get(hash))
                    .and_then(|t| average_colour(&t))
                    .unwrap_or_else(|| self.colour(a.texture_dictionary, hash));
                model.materials.push(Material { texture, texture_hash: hash, colour, opaque });
                (model.materials.len() - 1) as u16
            });
            let base = model.mesh.positions.len() as u32;
            let range = p.base_vertex as usize..;
            let verts = &mesh.vertices[range];
            let idx =
                &mesh.indices[p.first_index as usize..(p.first_index + p.index_count) as usize];
            let max = idx.iter().copied().max().unwrap_or(0) as usize + 1;
            let verts = &verts[..max.min(verts.len())];
            model.mesh.positions.extend(verts.iter().map(|v| v.position));
            for t in idx.as_chunks::<3>().0 {
                if t.iter().any(|&i| i as usize >= verts.len()) {
                    continue;
                }
                for &i in t {
                    model.mesh.corners.push((base + i as u32, verts[i as usize].uv));
                }
                model.mesh.materials.push(mat);
            }
        }
        model.mesh.weld();
        (model.mesh.triangle_count() > 0).then_some(model)
    }

    /// A texture's average colour from the archetype's dictionary or its parents.
    fn colour(&self, txd: u32, hash: u32) -> [u8; 4] {
        const GREY: [u8; 4] = [128, 128, 128, 255];
        if hash == 0 {
            return GREY;
        }
        if let Some(c) = self.colours.lock().unwrap_or_else(|e| e.into_inner()).get(&(txd, hash)) {
            return *c;
        }
        let chain = std::iter::once(txd).chain(self.world.txd.parents_of(txd));
        let mut found = None;
        for d in chain {
            if d == 0 {
                continue;
            }
            let Some(f) = self.fs.find(d, FileKind::Ytd) else { continue };
            let Some(res) = self.fs.resource(f) else { continue };
            if let Some(t) = TextureDictionary::from_ytd(&res).get(hash) {
                found = average_colour(&t);
                break;
            }
        }
        let c = found.unwrap_or(GREY);
        self.colours.lock().unwrap_or_else(|e| e.into_inner()).insert((txd, hash), c);
        c
    }
}

impl ModelSource for GameModels<'_> {
    fn model(&self, archetype: u32, detail: Detail) -> Option<Arc<Model>> {
        if let Some(m) =
            self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(&(archetype, detail))
        {
            return m.clone();
        }
        let m = self.load(archetype, detail).map(Arc::new);
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).insert((archetype, detail), m.clone());
        m
    }
}

/// The average colour of a texture, from its smallest mip of at least 4 by 4: block formats
/// DXT1, DXT3 and DXT5, and the 32-bit ones. `None` for others.
pub fn average_colour(t: &Texture<'_>) -> Option<[u8; 4]> {
    let f = t.format();
    let data = t.data();
    let mip = t
        .mips()
        .filter(|m| m.width >= 4 && m.height >= 4 && m.offset + m.len <= data.len())
        .last()?;
    let bytes = &data[mip.offset..mip.offset + mip.len];
    let mut sum = [0u64; 4];
    let mut n = 0u64;
    let mut add = |c: [u8; 4]| {
        for k in 0..4 {
            sum[k] += c[k] as u64;
        }
        n += 1;
    };
    match f {
        Format::Dxt1 | Format::Dxt3 | Format::Dxt5 => {
            let stride = if f == Format::Dxt1 { 8 } else { 16 };
            for b in bytes.chunks_exact(stride) {
                let colour = &b[stride - 8..];
                let alpha = match f {
                    Format::Dxt5 => Some(((b[0] as u32 + b[1] as u32) / 2) as u8),
                    Format::Dxt3 => {
                        let s: u32 =
                            b[..8].iter().map(|&x| (x & 15) as u32 + (x >> 4) as u32).sum();
                        Some((s * 17 / 16) as u8)
                    }
                    _ => None,
                };
                for c in bc1_texels(colour) {
                    add([c[0], c[1], c[2], alpha.unwrap_or(c[3])]);
                }
            }
        }
        Format::A8R8G8B8 | Format::X8R8G8B8 => {
            for p in bytes.as_chunks::<4>().0 {
                add([p[2], p[1], p[0], if f == Format::X8R8G8B8 { 255 } else { p[3] }]);
            }
        }
        Format::A8B8G8R8 => {
            for p in bytes.as_chunks::<4>().0 {
                add([p[0], p[1], p[2], p[3]]);
            }
        }
        _ => return None,
    }
    (n > 0).then(|| sum.map(|s| (s / n) as u8))
}

/// The sixteen texels of a BC1 colour block.
fn bc1_texels(b: &[u8]) -> [[u8; 4]; 16] {
    let c0 = u16::from_le_bytes([b[0], b[1]]);
    let c1 = u16::from_le_bytes([b[2], b[3]]);
    let rgb = |c: u16| {
        let r = ((c >> 11) & 31) as u32;
        let g = ((c >> 5) & 63) as u32;
        let b = (c & 31) as u32;
        [r * 255 / 31, g * 255 / 63, b * 255 / 31]
    };
    let (a, z) = (rgb(c0), rgb(c1));
    let mix = |wa: u32, wb: u32, d: u32| -> [u8; 4] {
        let c = [0, 1, 2].map(|k| ((a[k] * wa + z[k] * wb) / d) as u8);
        [c[0], c[1], c[2], 255]
    };
    let palette = if c0 > c1 {
        [mix(1, 0, 1), mix(0, 1, 1), mix(2, 1, 3), mix(1, 2, 3)]
    } else {
        [mix(1, 0, 1), mix(0, 1, 1), mix(1, 1, 2), [0, 0, 0, 0]]
    };
    let bits = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    std::array::from_fn(|i| palette[((bits >> (i * 2)) & 3) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bc1_block_of_one_colour() {
        // Pure red in both endpoints.
        let red = 31u16 << 11;
        let mut b = [0u8; 8];
        b[0..2].copy_from_slice(&red.to_le_bytes());
        b[2..4].copy_from_slice(&red.to_le_bytes());
        let t = bc1_texels(&b);
        assert!(t.iter().all(|c| *c == [255, 0, 0, 255]));
    }
}
