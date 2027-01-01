//! The model viewer window, after CodeWalker's ModelForm: a `.ydr`, `.ydd` or `.yft` drawn on
//! its own and turned with the mouse, with its drawables, textures and details beside it, and
//! the file, its textures or an OBJ of the shown LOD saved out.
//!
//! Textures the model does not embed are looked up as CodeWalker does: in the archetype's
//! texture dictionary and its parents once the game is open, else in a `.ytd` of the model's
//! name found in the explorer.
//!
//! Controls: drag with the left button to turn about the model, with the right or middle button
//! to pan, the wheel to zoom; F or Home frames the model again.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use athanor_crypto::hash::joaat_lower;
use athanor_formats::drawable::{Drawable, DrawableDictionary, Lod};
use athanor_formats::fragment::Fragment;
use athanor_formats::texture::{Texture, TextureDictionary};
use athanor_formats::{Resource, dds};
use athanor_game::{FileKind, FileRef};
use athanor_render::{ModelOptions, ModelScene, ModelViewport, RenderMode, SceneMesh};
use athanor_theme::{Theme, theme, to_rgba_f32};
use athanor_world::Assets;
use athanor_world::mesh::{Blend, convert};
use athanor_world::texture::TextureData;
use gpui::{
    Context, DirectXRenderer, DirectXSource, FocusHandle, Global, Image, ImageFormat, ImageSource,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, PathPromptOptions, Pixels, Point, Render, RenderImage, ScrollWheelEvent,
    SharedDirectXFence, SharedDirectXSurface, SharedString, StyledImage, SurfaceSource, Task,
    Window, div, gpu_canvas, img, prelude::*, px,
};
use windows::Win32::Foundation::HANDLE;

use super::{Section, Source, model, names, pixels, png, sections_element};
use crate::explorer::index::Index;
use crate::state::state;
use crate::ui::form::{caption, checkbox, hint, tabs};
use crate::ui::widgets::{ButtonStyle, button, empty_state, segmented, thousands};

/// The opened game, once the world view has opened it, for textures a model does not embed.
pub struct GameAssets(pub Assets);

impl Global for GameAssets {}

/// Where an opened file sits in the explorer, for saving it whole.
#[derive(Clone)]
pub struct Origin {
    pub index: Arc<Index>,
    pub node: u32,
}

/// A texture dictionary a texture was found in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dict {
    Game(FileRef),
    Explorer(u32),
}

#[derive(Clone)]
enum Found {
    Embedded,
    In(Dict, SharedString),
    Missing,
}

#[derive(Clone)]
struct TexRow {
    name: SharedString,
    hash: u32,
    size: Option<(u32, u32, &'static str)>,
    found: Found,
}

#[derive(Clone)]
struct DrawableRow {
    name: SharedString,
    /// Triangles at each LOD it has.
    lods: [Option<u64>; 4],
}

struct Built {
    scene: Arc<ModelScene>,
    drawables: Vec<DrawableRow>,
    textures: Vec<TexRow>,
    details: Vec<Section>,
}

/// What texture lookups may read.
#[derive(Clone)]
struct Lookup {
    assets: Option<Assets>,
    index: Option<Arc<Index>>,
}

fn label(h: u32) -> String {
    names::name(h).map_or_else(|| format!("0x{h:08X}"), str::to_string)
}

/// The drawables of a file, named, with the bone pose that places a fragment's parts.
fn drawables_of<'r>(
    res: &'r Resource<'r>,
    ext: &str,
    stem: &str,
) -> Vec<(String, u32, Drawable<'r>, Option<Vec<[[f32; 4]; 3]>>)> {
    let mut v = Vec::new();
    match ext {
        "ydr" => {
            v.push((stem.to_string(), joaat_lower(stem.as_bytes()), Drawable::from_ydr(res), None))
        }
        "ydd" => {
            for (h, d) in DrawableDictionary::from_ydd(res).entries() {
                let name = if d.name().is_empty() { label(h) } else { d.name().to_string() };
                v.push((name, h, d, None));
            }
        }
        "yft" => {
            let f = Fragment::from_yft(res);
            let pose = f.bone_pose();
            if let Some(d) = f.drawable() {
                v.push((stem.to_string(), joaat_lower(stem.as_bytes()), d.drawable(), pose));
            }
            for (name, d) in f.extra_drawables() {
                v.push((name.to_string(), joaat_lower(name.as_bytes()), d.drawable(), None));
            }
            if let Some(d) = f.cloth_drawable() {
                v.push(("cloth".into(), 0, d.drawable(), None));
            }
        }
        _ => {}
    }
    v
}

/// The dictionaries to search, nearest first, for a model's textures that are not embedded.
fn dicts(lookup: &Lookup, stem: &str, keys: &[u32]) -> Vec<(Dict, String)> {
    let mut out: Vec<(Dict, String)> = Vec::new();
    if let Some(a) = &lookup.assets {
        let mut chain: Vec<u32> = Vec::new();
        let add = |txd: u32, chain: &mut Vec<u32>| {
            if txd != 0 && !chain.contains(&txd) {
                chain.push(txd);
                for p in a.world.txd.parents_of(txd) {
                    if !chain.contains(&p) {
                        chain.push(p);
                    }
                }
            }
        };
        for &k in keys {
            if let Some(i) = a.world.archetype(k) {
                add(i.texture_dictionary, &mut chain);
            }
        }
        // Vehicles and peds keep their textures in a dictionary of the model's name; a vehicle's
        // high detail fragment (`name_hi`) uses `name+hi`, then the vehicle's own.
        let lower = stem.to_ascii_lowercase();
        if let Some(base) = lower.strip_suffix("_hi") {
            add(joaat_lower(format!("{base}+hi").as_bytes()), &mut chain);
            add(joaat_lower(base.as_bytes()), &mut chain);
        }
        add(joaat_lower(lower.as_bytes()), &mut chain);
        for h in chain {
            if let Some(f) = a.fs.find(h, FileKind::Ytd) {
                out.push((Dict::Game(f), a.fs.name(f).into_owned()));
            }
        }
    } else if let Some(ix) = &lookup.index {
        let want = format!("{stem}.ytd");
        for n in ix.search(&want, false, false, None) {
            if ix.name(n).eq_ignore_ascii_case(&want) {
                out.push((Dict::Explorer(n), ix.path(n)));
            }
        }
    }
    out
}

/// Runs `f` over dictionary `d`.
fn with_dict<R>(
    lookup: &Lookup,
    d: Dict,
    f: impl FnOnce(&TextureDictionary<'_>) -> R,
) -> Option<R> {
    match d {
        Dict::Game(file) => {
            let res = lookup.assets.as_ref()?.fs.resource(file)?;
            Some(f(&TextureDictionary::from_ytd(&res)))
        }
        Dict::Explorer(node) => {
            let ix = lookup.index.as_ref()?;
            let data = ix.read(node, false).ok()?;
            let s = Source::new(ix, node, Arc::new(data));
            s.with_resource(|res| f(&TextureDictionary::from_ytd(res))).ok()
        }
    }
}

fn build(src: &Source, lookup: &Lookup) -> Result<Built, String> {
    struct Partial {
        meshes: Vec<SceneMesh>,
        drawables: Vec<DrawableRow>,
        rows: Vec<TexRow>,
        textures: Vec<(u32, TextureData)>,
        keys: Vec<u32>,
        details: Vec<Section>,
    }
    let p = src.with_resource(|res| -> Result<Partial, String> {
        let list = drawables_of(res, &src.ext, &src.stem);
        if list.is_empty() {
            return Err("No drawable in this file".into());
        }
        let mut p = Partial {
            meshes: Vec::new(),
            drawables: Vec::new(),
            rows: Vec::new(),
            textures: Vec::new(),
            keys: Vec::new(),
            details: model::summarize(res, &src.ext).unwrap_or_default(),
        };
        let mut seen: HashMap<u32, usize> = HashMap::new();
        for (g, (name, key, d, pose)) in list.iter().enumerate() {
            p.keys.push(*key);
            let mut row = DrawableRow { name: name.clone().into(), lods: [None; 4] };
            for lod in Lod::ALL {
                if let Some(mesh) = convert(d, lod, pose.as_deref()) {
                    row.lods[lod as usize] = Some(
                        mesh.parts
                            .iter()
                            .filter(|p| !p.cable)
                            .map(|p| p.index_count as u64 / 3)
                            .sum(),
                    );
                    p.meshes.push(SceneMesh::new(g as u32, lod as u8, mesh));
                }
            }
            p.drawables.push(row);
            let Some(sg) = d.shader_group() else { continue };
            if let Some(td) = sg.texture_dictionary() {
                for t in td.textures() {
                    let h = t.name_hash();
                    if seen.contains_key(&h) {
                        continue;
                    }
                    seen.insert(h, p.rows.len());
                    p.rows.push(TexRow {
                        name: t.name().to_string().into(),
                        hash: h,
                        size: Some((t.width(), t.height(), t.format().name())),
                        found: Found::Embedded,
                    });
                    if let Some(data) = TextureData::from_texture(&t, u32::MAX) {
                        p.textures.push((h, data));
                    }
                }
            }
            for shader in sg.shaders() {
                for (_, t) in shader.textures() {
                    let h = t.name_hash();
                    if t.name().is_empty() || seen.contains_key(&h) {
                        continue;
                    }
                    seen.insert(h, p.rows.len());
                    p.rows.push(TexRow {
                        name: t.name().to_string().into(),
                        hash: h,
                        size: None,
                        found: Found::Missing,
                    });
                }
            }
        }
        Ok(p)
    })??;
    let Partial { meshes, drawables, mut rows, mut textures, keys, details } = p;
    // Textures not embedded, from the dictionaries nearest first.
    if rows.iter().any(|r| matches!(r.found, Found::Missing)) {
        for (d, name) in dicts(lookup, &src.stem, &keys) {
            let name: SharedString = name.into();
            with_dict(lookup, d, |td| {
                for r in rows.iter_mut().filter(|r| matches!(r.found, Found::Missing)) {
                    if let Some(t) = td.get(r.hash) {
                        r.size = Some((t.width(), t.height(), t.format().name()));
                        r.found = Found::In(d, name.clone());
                        if let Some(data) = TextureData::from_texture(&t, u32::MAX) {
                            textures.push((r.hash, data));
                        }
                    }
                }
            });
            if !rows.iter().any(|r| matches!(r.found, Found::Missing)) {
                break;
            }
        }
    }
    // Frame the highest LOD of everything.
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    let best = meshes.iter().map(|m| m.lod).min().unwrap_or(0);
    for m in meshes.iter().filter(|m| m.lod == best) {
        for v in &m.mesh.vertices {
            for k in 0..3 {
                lo[k] = lo[k].min(v.position[k]);
                hi[k] = hi[k].max(v.position[k]);
            }
        }
    }
    let (centre, radius) = if lo[0] <= hi[0] {
        let c = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5];
        let d = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
        (c, (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() * 0.5)
    } else {
        ([0.; 3], 1.)
    };
    Ok(Built {
        scene: Arc::new(ModelScene { meshes, textures, centre, radius: radius.max(0.05) }),
        drawables,
        textures: rows,
        details,
    })
}

/// Runs `f` over texture `row` wherever it was found.
fn with_texture<R>(
    src: &Source,
    lookup: &Lookup,
    row: &TexRow,
    f: impl FnOnce(&Texture<'_>) -> R,
) -> Option<R> {
    match &row.found {
        Found::Embedded => src
            .with_resource(|res| {
                drawables_of(res, &src.ext, &src.stem)
                    .into_iter()
                    .find_map(|(_, _, d, _)| d.shader_group()?.texture_dictionary()?.get(row.hash))
                    .map(|t| f(&t))
            })
            .ok()
            .flatten(),
        Found::In(d, _) => with_dict(lookup, *d, |td| td.get(row.hash).map(|t| f(&t))).flatten(),
        Found::Missing => None,
    }
}

/// A texture as a file: PNG where its pixels decode, else DDS.
fn texture_file(t: &Texture<'_>, prefer_dds: bool) -> Option<(&'static str, Vec<u8>)> {
    if !t.has_data() {
        return None;
    }
    if !prefer_dds
        && pixels::can_decode(t.format())
        && let Some(m) = t.mips().next()
        && let Some(bytes) = t.data().get(m.offset..m.offset + m.len)
        && let Some(px) = pixels::decode(t.format(), m.width, m.height, bytes)
    {
        return Some(("png", png::encode(m.width.max(1), m.height.max(1), &px)));
    }
    Some(("dds", dds::write(t)))
}

/// A file name without characters Windows refuses.
fn safe(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c }
        })
        .collect();
    if s.is_empty() { "texture".into() } else { s }
}

/// Writes the textures `rows` into `dir`; the count written and the first error.
fn save_textures(
    src: &Source,
    lookup: &Lookup,
    rows: &[TexRow],
    dir: &Path,
    prefer_dds: bool,
) -> (usize, Option<String>) {
    let (mut n, mut err) = (0, None);
    for r in rows {
        let Some(Some((ext, bytes))) =
            with_texture(src, lookup, r, |t| texture_file(t, prefer_dds))
        else {
            continue;
        };
        match std::fs::write(dir.join(format!("{}.{ext}", safe(&r.name))), bytes) {
            Ok(()) => n += 1,
            Err(e) => {
                err.get_or_insert_with(|| e.to_string());
            }
        }
    }
    (n, err)
}

/// Writes the shown LOD of the visible drawables as OBJ, with an MTL and the diffuse textures
/// beside it. Positions stay in the game's space, Z up.
fn export_obj(
    src: &Source,
    lookup: &Lookup,
    built: &Built,
    options: &ModelOptions,
    path: &Path,
) -> Result<String, String> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "model".into());
    let names: HashMap<u32, &TexRow> = built.textures.iter().map(|r| (r.hash, r)).collect();
    let mut obj = String::with_capacity(1 << 20);
    let _ = writeln!(obj, "# {}.{} exported by Athanor\nmtllib {stem}.mtl", src.stem, src.ext);
    let mut mtl = String::new();
    let mut materials: HashMap<Option<u32>, String> = HashMap::new();
    let mut base = 1usize;
    let unpack = |u: u32| -> [f32; 3] {
        std::array::from_fn(|k| ((u >> (k * 8)) as u8 as i8) as f32 / 127.)
    };
    let mut tris = 0usize;
    for (g, row) in built.drawables.iter().enumerate() {
        if options.hidden.get(g).copied().unwrap_or(false) {
            continue;
        }
        let have = |l: u8| row.lods[l as usize].is_some();
        let Some(lod) = (options.lod..4).chain((0..options.lod).rev()).find(|&l| have(l)) else {
            continue;
        };
        let Some(m) = built.scene.meshes.iter().find(|m| m.group == g as u32 && m.lod == lod)
        else {
            continue;
        };
        let _ = writeln!(obj, "o {}", safe(&row.name));
        for v in &m.mesh.vertices {
            let [x, y, z] = v.position;
            let _ = writeln!(obj, "v {x} {y} {z}");
        }
        for v in &m.mesh.vertices {
            let _ = writeln!(obj, "vt {} {}", v.uv[0], 1.0 - v.uv[1]);
        }
        for v in &m.mesh.vertices {
            let [x, y, z] = unpack(v.normal);
            let _ = writeln!(obj, "vn {x} {y} {z}");
        }
        for p in m.mesh.parts.iter().filter(|p| !p.cable) {
            let key = p.diffuse.map(|d| d.hash);
            let next = materials.len();
            let mat = materials.entry(key).or_insert_with(|| {
                let name = match key.and_then(|h| names.get(&h)) {
                    Some(r) => safe(&r.name),
                    None => format!("material{next}"),
                };
                let _ = writeln!(mtl, "newmtl {name}\nKa 1 1 1\nKd 1 1 1\nKs 0 0 0\nd 1\nillum 1");
                if let Some(r) = key.and_then(|h| names.get(&h))
                    && let Some(Some((ext, bytes))) =
                        with_texture(src, lookup, r, |t| texture_file(t, false))
                {
                    let file = format!("{}.{ext}", safe(&r.name));
                    if std::fs::write(dir.join(&file), bytes).is_ok() {
                        let _ = writeln!(mtl, "map_Kd {file}");
                        if p.blend != Blend::Opaque {
                            let _ = writeln!(mtl, "map_d {file}");
                        }
                    }
                }
                mtl.push('\n');
                name
            });
            let _ = writeln!(obj, "usemtl {mat}");
            let idx =
                &m.mesh.indices[p.first_index as usize..(p.first_index + p.index_count) as usize];
            for t in idx.chunks_exact(3) {
                let [a, b, c] =
                    [t[0], t[1], t[2]].map(|i| base + p.base_vertex as usize + i as usize);
                let _ = writeln!(obj, "f {a}/{a}/{a} {b}/{b}/{b} {c}/{c}/{c}");
                tris += 1;
            }
        }
        base += m.mesh.vertices.len();
    }
    std::fs::write(path, obj).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(format!("{stem}.mtl")), mtl).map_err(|e| e.to_string())?;
    Ok(format!("Exported {} triangles to {}", thousands(tris as u64), path.display()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Models,
    Textures,
    Details,
    Options,
}

const TABS: [(&str, Tab); 4] = [
    ("Models", Tab::Models),
    ("Textures", Tab::Textures),
    ("Details", Tab::Details),
    ("Options", Tab::Options),
];

const MODES: [(&str, RenderMode); 8] = [
    ("Default", RenderMode::Default),
    ("Diffuse only", RenderMode::Diffuse),
    ("Normals", RenderMode::Normals),
    ("Tangents", RenderMode::Tangents),
    ("Vertex colour 1", RenderMode::Colour0),
    ("Vertex colour 2", RenderMode::Colour1),
    ("Texture coords 1", RenderMode::TexCoord0),
    ("Texture coords 2", RenderMode::TexCoord1),
];

pub struct ModelWindow {
    source: Arc<Source>,
    origin: Option<Origin>,
    lookup: Lookup,
    built: Option<Result<Arc<Built>, String>>,
    _build: Option<Task<()>>,
    viewport: Rc<RefCell<Option<ModelViewport>>>,
    error: Rc<RefCell<Option<String>>>,
    scene_sent: bool,
    options: ModelOptions,
    tab: Tab,
    drag: Option<(MouseButton, Point<Pixels>)>,
    bounds: Rc<Cell<[f32; 4]>>,
    notice: Option<String>,
    focus: FocusHandle,
    picked: Option<usize>,
    preview: Option<(usize, Result<Arc<RenderImage>, String>)>,
    preview_task: Option<Task<()>>,
}

impl ModelWindow {
    pub fn new(source: Arc<Source>, origin: Option<Origin>, cx: &mut Context<Self>) -> Self {
        let lookup = Lookup {
            assets: cx.try_global::<GameAssets>().map(|a| a.0.clone()),
            index: origin.as_ref().map(|o| o.index.clone()),
        };
        let t = cx.global::<Theme>();
        let options = ModelOptions {
            clear: to_rgba_f32(t.viewport),
            grid_colour: {
                let mut c = to_rgba_f32(t.text_faint);
                c[3] = 0.6;
                c
            },
            ..Default::default()
        };
        let (s, l) = (source.clone(), lookup.clone());
        let job = cx.background_executor().spawn(async move { build(&s, &l).map(Arc::new) });
        let task = cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(b) = &r {
                    this.options.hidden = vec![false; b.drawables.len()];
                    // The highest LOD the file has.
                    this.options.lod = (0..4u8)
                        .find(|&l| b.drawables.iter().any(|d| d.lods[l as usize].is_some()))
                        .unwrap_or(0);
                    let s = b.scene.radius;
                    this.options.grid_unit = if s > 40. {
                        10.
                    } else if s > 4. {
                        1.
                    } else {
                        0.1
                    };
                }
                this.built = Some(r);
                this.push_options();
                cx.notify();
            });
        });
        Self {
            source,
            origin,
            lookup,
            built: None,
            _build: Some(task),
            viewport: Rc::default(),
            error: Rc::default(),
            scene_sent: false,
            options,
            tab: Tab::Models,
            drag: None,
            bounds: Rc::new(Cell::new([0., 0., 1., 1.])),
            notice: None,
            focus: cx.focus_handle(),
            picked: None,
            preview: None,
            preview_task: None,
        }
    }

    fn built(&self) -> Option<Arc<Built>> {
        self.built.as_ref()?.as_ref().ok().cloned()
    }

    fn with(&self, f: impl FnOnce(&ModelViewport)) {
        if let Some(vp) = self.viewport.borrow().as_ref() {
            f(vp);
        }
    }

    fn push_options(&self) {
        let o = self.options.clone();
        self.with(|vp| vp.set_options(o));
    }

    fn set(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut ModelOptions)) {
        f(&mut self.options);
        self.push_options();
        cx.notify();
    }

    fn default_dir(cx: &Context<Self>) -> PathBuf {
        state(cx).read(cx).settings.explorer.extract_folder.clone().unwrap_or_else(|| {
            std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from("."), PathBuf::from)
        })
    }

    fn finish(&mut self, r: Result<String, String>, cx: &mut Context<Self>) {
        self.notice = Some(match r {
            Ok(s) => s,
            Err(e) => format!("Failed: {e}"),
        });
        cx.notify();
    }

    /// Runs `job` in the background and shows its outcome.
    fn run(
        &mut self,
        job: impl FnOnce() -> Result<String, String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some("Working…".into());
        let task = cx.background_executor().spawn(async move { job() });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| this.finish(r, cx));
        })
        .detach();
        cx.notify();
    }

    /// CodeWalker's Save As: the file itself, standalone.
    fn save_as(&mut self, cx: &mut Context<Self>) {
        let name = format!("{}.{}", self.source.stem, self.source.ext);
        let rx = cx.prompt_for_new_path(&Self::default_dir(cx), Some(&name));
        let (src, origin) = (self.source.clone(), self.origin.clone());
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.run(
                    move || {
                        let bytes = match &origin {
                            Some(o) => o.index.read(o.node, true)?.into_owned(),
                            None => src.data.to_vec(),
                        };
                        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
                        Ok(format!("Saved {}", path.display()))
                    },
                    cx,
                )
            });
        })
        .detach();
    }

    fn export_obj(&mut self, cx: &mut Context<Self>) {
        let Some(built) = self.built() else { return };
        let name = format!("{}.obj", self.source.stem);
        let rx = cx.prompt_for_new_path(&Self::default_dir(cx), Some(&name));
        let (src, lookup, options) =
            (self.source.clone(), self.lookup.clone(), self.options.clone());
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.run(move || export_obj(&src, &lookup, &built, &options, &path), cx)
            });
        })
        .detach();
    }

    /// CodeWalker's Save All Textures, or Save Shared Textures: those not embedded.
    fn save_textures(&mut self, shared_only: bool, cx: &mut Context<Self>) {
        let Some(built) = self.built() else { return };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Save textures here".into()),
        });
        let (src, lookup) = (self.source.clone(), self.lookup.clone());
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut dirs))) = rx.await else { return };
            let Some(dir) = dirs.pop() else { return };
            let _ = this.update(cx, |this, cx| {
                this.run(
                    move || {
                        let rows: Vec<TexRow> = built
                            .textures
                            .iter()
                            .filter(|r| !shared_only || matches!(r.found, Found::In(..)))
                            .cloned()
                            .collect();
                        let (n, err) = save_textures(&src, &lookup, &rows, &dir, true);
                        match err {
                            Some(e) if n == 0 => Err(e),
                            _ => Ok(format!("Saved {n} textures as DDS to {}", dir.display())),
                        }
                    },
                    cx,
                )
            });
        })
        .detach();
    }

    fn pick_texture(&mut self, i: usize, cx: &mut Context<Self>) {
        self.picked = Some(i);
        let Some(built) = self.built() else { return };
        let Some(row) = built.textures.get(i).cloned() else { return };
        let (src, lookup) = (self.source.clone(), self.lookup.clone());
        let svg = cx.svg_renderer();
        let job = cx.background_executor().spawn(async move {
            let rgba = with_texture(&src, &lookup, &row, |t| {
                if !t.has_data() {
                    return Err("No pixels".to_string());
                }
                if !pixels::can_decode(t.format()) {
                    return Err(format!("{} is not decoded here", t.format().name()));
                }
                // The largest mip that fits 512 pixels, for a quick preview.
                let m = t
                    .mips()
                    .find(|m| m.width <= 512 && m.height <= 512)
                    .or_else(|| t.mips().last());
                let m = m.ok_or("no mips")?;
                let bytes = t.data().get(m.offset..m.offset + m.len).ok_or("cut short")?;
                let px = pixels::decode(t.format(), m.width, m.height, bytes)
                    .ok_or("could not decode")?;
                Ok((m.width, m.height, px))
            })
            .ok_or_else(|| "The texture was not found".to_string())??;
            let bmp = pixels::bmp(rgba.0, rgba.1, &rgba.2);
            Image::from_bytes(ImageFormat::Bmp, bmp).to_image_data(svg).map_err(|e| e.to_string())
        });
        self.preview_task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.picked != Some(i) {
                    return;
                }
                if let Some((_, Ok(old))) = this.preview.take() {
                    cx.defer(move |cx| cx.drop_image(old, None));
                }
                this.preview = Some((i, r));
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn norm_delta(&self, d: Point<Pixels>) -> (f32, f32) {
        let [_, _, w, h] = self.bounds.get();
        (f32::from(d.x) / w.max(1.), f32::from(d.y) / h.max(1.))
    }

    fn models_tab(&self, b: &Built, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let have: Vec<u8> = (0..4u8)
            .filter(|&l| b.drawables.iter().any(|d| d.lods[l as usize].is_some()))
            .collect();
        let all = [("High", 0u8), ("Medium", 1), ("Low", 2), ("Very low", 3)];
        let opts: Vec<(&'static str, u8)> =
            all.iter().copied().filter(|(_, l)| have.contains(l)).collect();
        let this = cx.entity().downgrade();
        let mut col = div().flex().flex_col().gap(px(2.)).child(caption("Level of detail", t));
        if opts.len() > 1 {
            col = col.child(segmented(
                "model-lod",
                &opts,
                self.options.lod,
                move |l, _, cx| {
                    let _ = this.update(cx, |v, cx| v.set(cx, |o| o.lod = l));
                },
                t,
            ));
        } else {
            col = col.child(hint("This file has one level of detail.", t));
        }
        col = col.child(caption("Drawables", t));
        for (i, d) in b.drawables.iter().enumerate() {
            let on = !self.options.hidden.get(i).copied().unwrap_or(false);
            let lod = self.options.lod as usize;
            let tris = d.lods[lod].or_else(|| d.lods.iter().flatten().next().copied()).unwrap_or(0);
            let this = cx.entity().downgrade();
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(checkbox(
                        ("model-drawable", i),
                        d.name.clone(),
                        on,
                        move |_, _, cx| {
                            let _ = this.update(cx, |v, cx| {
                                v.set(cx, |o| {
                                    if let Some(h) = o.hidden.get_mut(i) {
                                        *h = !*h;
                                    }
                                })
                            });
                        },
                        t,
                    )))
                    .child(
                        div()
                            .flex_none()
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .child(format!("{} tris", thousands(tris))),
                    ),
            );
        }
        if b.drawables.len() > 1 {
            let (a, n) = (cx.entity().downgrade(), cx.entity().downgrade());
            col = col.child(
                div()
                    .pt(px(6.))
                    .flex()
                    .gap(px(6.))
                    .child(button("model-all", "Show all", ButtonStyle::Ghost, t).on_click(
                        move |_, _, cx| {
                            let _ = a.update(cx, |v, cx| v.set(cx, |o| o.hidden.fill(false)));
                        },
                    ))
                    .child(button("model-none", "Hide all", ButtonStyle::Ghost, t).on_click(
                        move |_, _, cx| {
                            let _ = n.update(cx, |v, cx| v.set(cx, |o| o.hidden.fill(true)));
                        },
                    )),
            );
        }
        col.into_any_element()
    }

    fn textures_tab(&self, b: &Built, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut col = div().flex().flex_col();
        let found = b.textures.iter().filter(|r| !matches!(r.found, Found::Missing)).count();
        col = col.child(hint(
            format!(
                "{found} of {} textures found{}",
                b.textures.len(),
                if self.lookup.assets.is_none() {
                    ". Open the world view once to look up shared textures by archetype."
                } else {
                    ""
                }
            ),
            t,
        ));
        for (i, r) in b.textures.iter().enumerate() {
            let on = self.picked == Some(i);
            let mut sub = match &r.found {
                Found::Embedded => "embedded".to_string(),
                Found::In(_, d) => d.to_string(),
                Found::Missing => "not found".to_string(),
            };
            if let Some((w, h, f)) = r.size {
                sub = format!("{w} x {h}  {f}  {sub}");
            }
            let missing = matches!(r.found, Found::Missing);
            col = col.child(
                div()
                    .id(("model-tex", i))
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(t.radius_small)
                    .cursor_pointer()
                    .when(on, |el| el.bg(t.selected))
                    .when(!on, |el| el.hover(|s| s.bg(t.hover)))
                    .child(
                        div()
                            .truncate()
                            .text_color(if missing { t.text_faint } else { t.text })
                            .child(r.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .child(SharedString::from(sub)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_texture(i, cx))),
            );
        }
        if let Some((i, r)) = &self.preview
            && Some(*i) == self.picked
        {
            col = col.child(match r {
                Ok(im) => div()
                    .mt(px(8.))
                    .h(px(220.))
                    .rounded(t.radius_small)
                    .bg(t.viewport)
                    .p(px(4.))
                    .child(
                        img(ImageSource::Render(im.clone()))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .into_any_element(),
                Err(e) => hint(e.clone(), t).into_any_element(),
            });
        }
        let src = self.source.clone();
        col = col.child(
            div()
                .pt(px(8.))
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .child(
                    button("model-save-tex", "Save all textures…", ButtonStyle::Secondary, t)
                        .on_click(cx.listener(|this, _, _, cx| this.save_textures(false, cx))),
                )
                .child(
                    button("model-save-shared", "Save shared textures…", ButtonStyle::Secondary, t)
                        .on_click(cx.listener(|this, _, _, cx| this.save_textures(true, cx))),
                )
                .when(b.textures.iter().any(|r| matches!(r.found, Found::Embedded)), |el| {
                    el.child(
                        button("model-tex-window", "Open embedded textures", ButtonStyle::Ghost, t)
                            .on_click(move |_, _, cx| {
                                super::window::open_textures(src.clone(), cx)
                            }),
                    )
                }),
        );
        col.into_any_element()
    }

    fn options_tab(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let o = &self.options;
        let toggle = |id: &'static str, label: &'static str, on: bool, f: fn(&mut ModelOptions)| {
            let this = cx.entity().downgrade();
            checkbox(
                id,
                label,
                on,
                move |_, _, cx| {
                    let _ = this.update(cx, |v, cx| v.set(cx, f));
                },
                t,
            )
        };
        let mut col = div()
            .flex()
            .flex_col()
            .child(caption("Render", t))
            .child(toggle("model-textures", "Textures", o.textures, |o| o.textures = !o.textures))
            .child(toggle("model-wire", "Wireframe", o.wireframe, |o| o.wireframe = !o.wireframe))
            .child(toggle("model-spin", "Turntable", o.spin, |o| o.spin = !o.spin))
            .child(toggle("model-grid", "Grid", o.grid, |o| o.grid = !o.grid));
        if o.grid {
            let this = cx.entity().downgrade();
            col = col.child(
                div().flex().items_center().gap(px(8.)).child(hint("Grid unit", t)).child(
                    segmented(
                        "model-grid-unit",
                        &[("0.1 m", 0u8), ("1 m", 1), ("10 m", 2)],
                        if o.grid_unit < 0.5 {
                            0
                        } else if o.grid_unit < 5. {
                            1
                        } else {
                            2
                        },
                        move |u, _, cx| {
                            let _ = this.update(cx, |v, cx| {
                                v.set(cx, |o| o.grid_unit = [0.1, 1., 10.][u as usize])
                            });
                        },
                        t,
                    ),
                ),
            );
        }
        col = col.child(caption("Render mode", t));
        for (k, (label, m)) in MODES.iter().copied().enumerate() {
            let this = cx.entity().downgrade();
            col = col.child(checkbox(
                ("model-mode", k),
                label,
                o.mode == m,
                move |_, _, cx| {
                    let _ = this.update(cx, |v, cx| v.set(cx, |o| o.mode = m));
                },
                t,
            ));
        }
        col = col.child(caption("Controls", t)).child(hint(
            "Left drag turns, right or middle drag pans, the wheel zooms, F frames the model.",
            t,
        ));
        col.into_any_element()
    }
}

impl Render for ModelWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let busy = self.viewport.borrow().as_ref().is_none_or(ModelViewport::busy);
        if busy && self.error.borrow().is_none() {
            window.request_animation_frame();
        }
        if !self.scene_sent
            && let Some(b) = self.built()
            && self.viewport.borrow().is_some()
        {
            self.scene_sent = true;
            let o = self.options.clone();
            self.with(|vp| {
                vp.set_options(o);
                vp.set_scene(b.scene.clone());
            });
        }

        let viewport = self.viewport.clone();
        let error = self.error.clone();
        let bounds = self.bounds.clone();
        let options = self.options.clone();
        let canvas = gpu_canvas(move |gpu| {
            let mut vp = viewport.borrow_mut();
            if vp.is_none() && error.borrow().is_none() {
                let started = gpu
                    .try_device::<DirectXRenderer>()
                    .ok_or_else(|| anyhow::anyhow!("the window is not drawn with Direct3D 11"))
                    .and_then(|device| ModelViewport::start(&device, options.clone()));
                match started {
                    Ok(v) => *vp = Some(v),
                    Err(e) => {
                        *error.borrow_mut() = Some(format!("{e:#}"));
                        return;
                    }
                }
            }
            let Some(vp) = vp.as_ref() else { return };
            let b = gpu.bounds();
            bounds.set([
                f32::from(b.origin.x),
                f32::from(b.origin.y),
                f32::from(b.size.width).max(1.),
                f32::from(b.size.height).max(1.),
            ]);
            let s = gpu.scale_factor();
            vp.resize((f32::from(b.size.width) * s) as u32, (f32::from(b.size.height) * s) as u32);
            if let Some(f) = vp.frame() {
                gpu.paint_surface(SurfaceSource::DirectX(DirectXSource::Shared(
                    SharedDirectXSurface {
                        texture: HANDLE(f.texture as *mut _),
                        fence: Some(SharedDirectXFence {
                            handle: HANDLE(f.fence as *mut _),
                            value: f.fence_value,
                        }),
                        width: f.width,
                        height: f.height,
                    },
                )));
            }
        })
        .size_full();

        let press = |button: MouseButton| {
            cx.listener(move |this: &mut Self, e: &MouseDownEvent, window: &mut Window, cx| {
                window.focus(&this.focus, cx);
                this.drag = Some((button, e.position));
            })
        };
        let stage_error = self
            .error
            .borrow()
            .clone()
            .or_else(|| self.viewport.borrow().as_ref().and_then(|v| v.stats().error));
        let overlay = match (&self.built, &stage_error) {
            (_, Some(e)) => {
                Some(empty_state("The 3D view is unavailable", Some(e.clone().into()), &t))
            }
            (None, _) => Some(empty_state("Reading the model…", None, &t)),
            (Some(Err(e)), _) => Some(empty_state("No model", Some(e.clone().into()), &t)),
            _ => None,
        };
        let stage = div()
            .id("model-stage")
            .key_context("ModelViewer")
            .track_focus(&self.focus)
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(t.viewport)
            .on_mouse_down(MouseButton::Left, press(MouseButton::Left))
            .on_mouse_down(MouseButton::Right, press(MouseButton::Right))
            .on_mouse_down(MouseButton::Middle, press(MouseButton::Middle))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| this.drag = None),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, _: &MouseUpEvent, _, _| this.drag = None),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, _: &MouseUpEvent, _, _| this.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| this.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Right,
                cx.listener(|this, _: &MouseUpEvent, _, _| this.drag = None),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, _| {
                let Some((button, from)) = this.drag else { return };
                this.drag = Some((button, e.position));
                let (dx, dy) = this.norm_delta(e.position - from);
                match button {
                    MouseButton::Left => this.with(|vp| vp.orbit(-dx * 6.0, dy * 4.0)),
                    _ => this.with(|vp| vp.pan(dx, dy)),
                }
                window.refresh();
            }))
            .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, window, _| {
                let dy = f32::from(e.delta.pixel_delta(px(20.)).y);
                this.with(|vp| vp.zoom((-dy * 0.002).exp()));
                window.refresh();
            }))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, _| {
                if matches!(e.keystroke.key.as_str(), "f" | "home") {
                    this.with(ModelViewport::reset_camera);
                    window.refresh();
                }
            }))
            .child(canvas)
            .children(overlay.map(|o| div().absolute().inset_0().bg(t.viewport).child(o)));

        let this = cx.entity().downgrade();
        let side_body = match self.built() {
            Some(b) => match self.tab {
                Tab::Models => self.models_tab(&b, &t, cx),
                Tab::Textures => self.textures_tab(&b, &t, cx),
                Tab::Details => {
                    sections_element("model-details", &b.details, &t).into_any_element()
                }
                Tab::Options => self.options_tab(&t, cx),
            },
            None => match self.tab {
                Tab::Options => self.options_tab(&t, cx),
                _ => div().into_any_element(),
            },
        };
        let current = TABS.iter().position(|(_, x)| *x == self.tab).unwrap_or(0);
        let side = div()
            .w(t.s(320.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(t.border)
            .bg(t.surface)
            .child(tabs(
                "model-tabs",
                &TABS.map(|(l, _)| l),
                current,
                move |i, _, cx| {
                    let _ = this.update(cx, |v, cx| {
                        v.tab = TABS[i].1;
                        cx.notify();
                    });
                },
                &t,
            ))
            .child(
                div()
                    .id("model-side")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(self.tab != Tab::Details, |el| el.p(px(10.)))
                    .child(side_body),
            );

        let stats = self.viewport.borrow().as_ref().map(ModelViewport::stats);
        let ready = self.built().is_some();
        let toolbar = super::toolbar(&t)
            .child(
                button("model-reset", "Frame", ButtonStyle::Ghost, &t)
                    .on_click(cx.listener(|this, _, _, _| this.with(ModelViewport::reset_camera))),
            )
            .child(div().flex_1())
            .children(stats.map(|s| {
                div().text_color(t.text_faint).child(format!(
                    "{} triangles · {} draws · {}",
                    thousands(s.triangles),
                    s.draws,
                    s.adapter
                ))
            }))
            .when(ready, |el| {
                el.child(
                    button("model-save", "Save as…", ButtonStyle::Secondary, &t)
                        .on_click(cx.listener(|this, _, _, cx| this.save_as(cx))),
                )
                .child(
                    button("model-obj", "Export OBJ…", ButtonStyle::Primary, &t)
                        .on_click(cx.listener(|this, _, _, cx| this.export_obj(cx))),
                )
            });

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(div().flex_1().min_h_0().flex().child(stage).child(side))
            .children(self.notice.clone().map(|n| {
                div()
                    .flex_none()
                    .px(px(10.))
                    .py(px(4.))
                    .border_t_1()
                    .border_color(t.border)
                    .text_size(t.small_size)
                    .text_color(t.text_muted)
                    .child(n)
            }))
    }
}
