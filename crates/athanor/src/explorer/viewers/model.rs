//! The Model tab, after CodeWalker's ModelForm side panel: what a `.ydr`, `.ydd` or `.yft`
//! holds, drawable by drawable: LODs, models, geometries, vertex counts, shaders and the textures
//! they sample. Built in the background from the format crate's views.

use std::fmt::Write as _;
use std::sync::Arc;

use athanor_formats::Resource;
use athanor_formats::drawable::{Drawable, DrawableDictionary, Lod};
use athanor_formats::fragment::Fragment;
use athanor_theme::theme;
use gpui::{Context, IntoElement, Render, SharedString, Task, Window, div, prelude::*, px};

use super::{Section, Source, names, same, sections_element};
use crate::ui::widgets::{ButtonStyle, button, empty_state, thousands};

fn hash_label(h: u32) -> String {
    match names::name(h) {
        Some(n) => n.to_string(),
        None => format!("0x{h:08X}"),
    }
}

fn v3(v: [f32; 3]) -> String {
    format!("{:.2}, {:.2}, {:.2}", v[0], v[1], v[2])
}

/// The sections for one drawable.
fn drawable(out: &mut Vec<Section>, title: String, d: &Drawable<'_>) {
    let mut s = Section::new(title);
    if !d.name().is_empty() {
        s.row("Name", d.name());
    }
    let (c, r) = d.sphere();
    s.row("Bounding sphere", format!("{}  r {:.2}", v3(c), r));
    let bb = d.aabb();
    s.row("Bounding box", format!("{}  to  {}", v3(bb.min), v3(bb.max)));
    let (mut all_v, mut all_t) = (0usize, 0usize);
    for lod in Lod::ALL {
        if !d.has_lod(lod) {
            continue;
        }
        let (mut models, mut geoms, mut tris, mut verts, mut skinned) = (0, 0, 0, 0, 0);
        for m in d.models(lod) {
            models += 1;
            if m.is_skinned() {
                skinned += 1;
            }
            for g in m.geometries() {
                geoms += 1;
                tris += g.triangle_count();
                verts += g.vertex_count();
            }
        }
        all_v += verts;
        all_t += tris;
        let mut v = format!(
            "{models} models, {geoms} geometries, {} vertices, {} triangles, distance {:.1}",
            thousands(verts as u64),
            thousands(tris as u64),
            d.lod_distance(lod)
        );
        if skinned > 0 {
            let _ = write!(v, ", {skinned} skinned");
        }
        s.row(format!("LOD {}", lod.name()), v);
    }
    s.row(
        "All LODs",
        format!("{} vertices, {} triangles", thousands(all_v as u64), thousands(all_t as u64)),
    );
    if let Some(sk) = d.skeleton() {
        s.row("Bones", sk.bone_count().to_string());
    }
    let lights = d.lights().len();
    if lights > 0 {
        s.row("Lights", lights.to_string());
    }
    if d.bound().is_some() {
        s.row("Collision", "embedded bound");
    }
    let sg = d.shader_group();
    if let Some(td) = sg.and_then(|g| g.texture_dictionary()) {
        s.row("Embedded textures", td.len().to_string());
    }
    out.push(s);
    let Some(sg) = sg else { return };
    let mut sh = Section::new(format!("Shaders ({})", sg.len()));
    for (i, shader) in sg.shaders().enumerate() {
        let mut v = format!(
            "{}  ({} params, bucket {})",
            hash_label(shader.name_hash()),
            shader.param_count(),
            shader.render_bucket()
        );
        let tex: Vec<String> = shader
            .textures()
            .map(|(p, t)| {
                let name = if t.name().is_empty() { "?".to_string() } else { t.name().to_string() };
                let kind = if t.has_data() { "" } else { " (ref)" };
                format!("{}={name}{kind}", hash_label(p))
            })
            .collect();
        if !tex.is_empty() {
            let _ = write!(v, "  {}", tex.join(", "));
        }
        sh.row(format!("#{i}"), v);
    }
    out.push(sh);
}

/// The summary of a model file, by extension.
pub fn summarize(res: &Resource<'_>, ext: &str) -> Result<Vec<Section>, String> {
    let mut out = Vec::new();
    let mut head = Section::new("");
    head.row("Resource version", res.version.to_string());
    head.row(
        "Pages",
        format!(
            "{} system, {} graphics bytes",
            thousands(res.system().len() as u64),
            thousands(res.graphics().len() as u64)
        ),
    );
    match ext {
        "ydr" => {
            out.push(head);
            drawable(&mut out, "Drawable".into(), &Drawable::from_ydr(res));
        }
        "ydd" => {
            let dd = DrawableDictionary::from_ydd(res);
            head.row("Drawables", dd.len().to_string());
            out.push(head);
            for (i, (h, d)) in dd.entries().enumerate() {
                let name = if d.name().is_empty() { hash_label(h) } else { d.name().to_string() };
                drawable(&mut out, format!("Drawable {i}: {name}"), &d);
            }
        }
        "yft" => {
            let f = Fragment::from_yft(res);
            if !f.name().is_empty() {
                head.row("Fragment", f.name());
            }
            let (c, r) = f.sphere();
            head.row("Bounding sphere", format!("{}  r {:.2}", v3(c), r));
            if let Some(l) = f.physics_lod(0) {
                head.row(
                    "Physics",
                    format!("{} children, {} groups", l.child_count(), l.group_count()),
                );
            }
            let extra: Vec<_> = f.extra_drawables().collect();
            if !extra.is_empty() {
                head.row("Extra drawables", extra.len().to_string());
            }
            if f.cloth_drawable().is_some() {
                head.row("Cloth", "yes");
            }
            out.push(head);
            if let Some(d) = f.drawable() {
                drawable(&mut out, "Drawable".into(), &d.drawable());
            }
            for (name, d) in extra {
                drawable(&mut out, format!("Extra drawable: {name}"), &d.drawable());
            }
            if let Some(d) = f.cloth_drawable() {
                drawable(&mut out, "Cloth drawable".into(), &d.drawable());
            }
        }
        e => return Err(format!(".{e} files are not models")),
    }
    Ok(out)
}

pub struct ModelView {
    source: Option<Arc<Source>>,
    result: Option<Result<Vec<Section>, String>>,
    task: Option<Task<()>>,
}

impl ModelView {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self { source: None, result: None, task: None }
    }

    pub fn release(&mut self, cx: &mut Context<Self>) {
        self.source = None;
        self.result = None;
        self.task = None;
        cx.notify();
    }

    pub fn load(&mut self, s: Arc<Source>, cx: &mut Context<Self>) {
        if same(&self.source, &s) {
            return;
        }
        self.source = Some(s.clone());
        self.result = None;
        let job = cx
            .background_executor()
            .spawn(async move { s.with_resource(|res| summarize(res, &s.ext)).and_then(|r| r) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                this.result = Some(r);
                this.task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for ModelView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        match &self.result {
            None => empty_state("Reading the model…", None, &t).into_any_element(),
            Some(Err(e)) => {
                empty_state("No model", Some(SharedString::from(e.clone())), &t).into_any_element()
            }
            Some(Ok(s)) => {
                let stem = self.source.as_ref().map(|s| s.stem.clone()).unwrap_or_default();
                let src = self.source.clone();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_none()
                            .p(px(8.))
                            .flex()
                            .gap(px(8.))
                            .child(
                                button(
                                    "model-open-viewer",
                                    "Open viewer",
                                    ButtonStyle::Primary,
                                    &t,
                                )
                                .on_click(move |_, _, cx| {
                                    if let Some(s) = src.clone() {
                                        super::window::open_source(s, None, cx);
                                    }
                                }),
                            )
                            .child(
                                button(
                                    "model-open-3d",
                                    "Open in 3D view",
                                    ButtonStyle::Secondary,
                                    &t,
                                )
                                .on_click(move |_, _, cx| {
                                    let name = stem.clone();
                                    crate::state::state(cx)
                                        .update(cx, |s, cx| s.show_model(name, cx));
                                }),
                            ),
                    )
                    .child(div().flex_1().min_h_0().child(sections_element("model", s, &t)))
                    .into_any_element()
            }
        }
    }
}
