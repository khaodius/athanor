//! File viewers beside the preview's Hex, Text and Details: textures, meta as XML, audio game data
//! and a model summary, after CodeWalker's YtdForm, MetaForm, RelForm and ModelForm. Each shows
//! only for the files it reads and does its work off the UI thread, starting when its tab opens.

pub mod awc_view;
pub mod gxt2_view;
pub mod model;
pub mod model_window;
pub mod names;
pub mod pixels;
pub mod png;
pub mod rel;
pub mod textures;
pub mod window;
pub mod xml;
pub mod xml_view;

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use athanor_formats::Resource;
use athanor_rpf::PageFlags;
use athanor_theme::Theme;
use gpui::{AnyElement, App, AppContext, Entity, FontWeight, IntoElement, SharedString, div};
use gpui::{prelude::*, px};

use crate::explorer::index::{Index, Kind};
use crate::explorer::preview::Mode;

/// The bytes of the file on show, shared with the viewers' background jobs.
pub struct Source {
    /// The lowercased extension.
    pub ext: String,
    /// The file's name without its extension.
    pub stem: String,
    pub data: Arc<Cow<'static, [u8]>>,
    /// The page sizes of a resource read from an archive, whose bytes are its inflated pages.
    pages: Option<(PageFlags, PageFlags)>,
    /// A loose `RSC7` file, inflated on first use.
    loose: OnceLock<Result<Resource<'static>, String>>,
    /// The audio key, for encrypted sound banks.
    pub awc_key: Option<[u32; 4]>,
    /// The explorer entry the bytes came from.
    pub node: Option<u32>,
}

impl Source {
    pub fn new(ix: &Index, node: u32, data: Arc<Cow<'static, [u8]>>) -> Self {
        Self {
            ext: String::from_utf8_lossy(ix.ext(node)).to_ascii_lowercase(),
            stem: {
                let name = ix.name(node);
                match name.rfind('.') {
                    Some(i) => name[..i].to_string(),
                    None => name.into_owned(),
                }
            },
            data,
            pages: ix.resource_pages(node),
            loose: OnceLock::new(),
            awc_key: ix.keys.as_ref().and_then(|k| k.awc),
            node: Some(node),
        }
    }

    /// A loose file read from disk, such as a project's.
    pub fn from_path(path: &std::path::Path, data: Vec<u8>) -> Self {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (stem, ext) = match name.rfind('.') {
            Some(i) => (name[..i].to_string(), name[i + 1..].to_ascii_lowercase()),
            None => (name, String::new()),
        };
        Self {
            ext,
            stem,
            data: Arc::new(Cow::Owned(data)),
            pages: None,
            loose: OnceLock::new(),
            awc_key: None,
            node: None,
        }
    }

    /// Whether the bytes are a resource: pages from an archive or a loose `RSC7` file.
    pub fn is_resource(&self) -> bool {
        self.pages.is_some() || self.data.starts_with(b"RSC7")
    }

    /// Runs `f` over the file as a resource. Call it off the UI thread: a loose file is
    /// inflated the first time.
    pub fn with_resource<R>(&self, f: impl FnOnce(&Resource<'_>) -> R) -> Result<R, String> {
        match self.pages {
            Some((s, g)) => Ok(f(&Resource::from_pages(Cow::Borrowed(&self.data[..]), s, g))),
            None => {
                let r = self.loose.get_or_init(|| {
                    Resource::from_file(&self.data).map_err(|e| format!("not a resource: {e}"))
                });
                r.as_ref().map(f).map_err(Clone::clone)
            }
        }
    }
}

/// The viewer tabs a file gets, from its extension and first bytes.
pub fn modes_for(ext: &[u8], kind: Kind, head: &[u8]) -> Vec<Mode> {
    let resource = kind == Kind::Resource || head.starts_with(b"RSC7");
    let binary_meta = head.starts_with(b"PSIN") || head.starts_with(b"RBF0");
    let mut v = Vec::new();
    match ext {
        b"ytd" if resource => v.push(Mode::Textures),
        b"ydr" | b"ydd" | b"yft" if resource => v.extend([Mode::Model, Mode::Textures]),
        b"ymap" | b"ytyp" | b"ymt" | b"pso" | b"meta" if resource || binary_meta => {
            v.push(Mode::Xml)
        }
        b"rel" => v.push(Mode::Audio),
        b"gxt2" if athanor_formats::gxt2::is_gxt2(head) => v.push(Mode::Strings),
        b"awc" => v.push(Mode::Sound),
        _ if binary_meta => v.push(Mode::Xml),
        _ => {}
    }
    v
}

/// The viewer panes, kept for the life of the preview and pointed at each file in turn.
pub struct Viewers {
    textures: Entity<textures::TexturesView>,
    xml: Entity<xml_view::XmlView>,
    rel: Entity<rel::RelView>,
    model: Entity<model::ModelView>,
    pub gxt2: Entity<gxt2_view::Gxt2View>,
    awc: Entity<awc_view::AwcView>,
    source: Option<Arc<Source>>,
}

impl Viewers {
    pub fn new(cx: &mut App) -> Self {
        Self {
            textures: cx.new(textures::TexturesView::new),
            xml: cx.new(xml_view::XmlView::new),
            rel: cx.new(rel::RelView::new),
            model: cx.new(model::ModelView::new),
            gxt2: cx.new(gxt2_view::Gxt2View::new),
            awc: cx.new(awc_view::AwcView::new),
            source: None,
        }
    }

    /// Points the viewers at a new file, or at none. Each drops what it showed of the last one.
    pub fn set_source(&mut self, s: Option<Arc<Source>>, cx: &mut App) {
        self.source = s;
        self.textures.update(cx, |v, cx| v.release(cx));
        self.xml.update(cx, |v, cx| v.release(cx));
        self.rel.update(cx, |v, cx| v.release(cx));
        self.model.update(cx, |v, cx| v.release(cx));
        self.gxt2.update(cx, |v, cx| v.release(cx));
        self.awc.update(cx, |v, cx| v.release(cx));
    }

    /// Starts the viewer for `mode` on the current file, if it has not already.
    pub fn activate(&self, mode: Mode, cx: &mut App) {
        let Some(s) = self.source.clone() else { return };
        match mode {
            Mode::Textures => self.textures.update(cx, |v, cx| v.load(s, cx)),
            Mode::Xml => self.xml.update(cx, |v, cx| v.load(s, cx)),
            Mode::Audio => self.rel.update(cx, |v, cx| v.load(s, cx)),
            Mode::Model => self.model.update(cx, |v, cx| v.load(s, cx)),
            Mode::Strings => self.gxt2.update(cx, |v, cx| v.load(s, cx)),
            Mode::Sound => self.awc.update(cx, |v, cx| v.load(s, cx)),
            Mode::Hex | Mode::Text | Mode::Details => {}
        }
    }

    pub fn element(&self, mode: Mode) -> Option<AnyElement> {
        Some(match mode {
            Mode::Textures => self.textures.clone().into_any_element(),
            Mode::Xml => self.xml.clone().into_any_element(),
            Mode::Audio => self.rel.clone().into_any_element(),
            Mode::Model => self.model.clone().into_any_element(),
            Mode::Strings => self.gxt2.clone().into_any_element(),
            Mode::Sound => self.awc.clone().into_any_element(),
            Mode::Hex | Mode::Text | Mode::Details => return None,
        })
    }
}

/// Whether a view's loaded file is `s`.
pub fn same(a: &Option<Arc<Source>>, s: &Arc<Source>) -> bool {
    a.as_ref().is_some_and(|a| Arc::ptr_eq(a, s))
}

/// A section of label and value rows, as the Details tab draws them.
pub struct Section {
    pub title: String,
    pub rows: Vec<(String, String)>,
}

impl Section {
    pub fn new(title: impl Into<String>) -> Self {
        Self { title: title.into(), rows: Vec::new() }
    }

    pub fn row(&mut self, k: impl Into<String>, v: impl Into<String>) {
        self.rows.push((k.into(), v.into()));
    }
}

/// Draws sections in the Details style.
pub fn sections_element(
    id: &'static str,
    sections: &[Section],
    t: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let mut list =
        div().id(id).size_full().overflow_y_scroll().p(px(12.)).flex().flex_col().gap(px(2.));
    for s in sections {
        if !s.title.is_empty() {
            list = list.child(
                div()
                    .pt(px(10.))
                    .pb(px(4.))
                    .text_size(t.ui_size)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(SharedString::from(s.title.clone())),
            );
        }
        for (k, v) in &s.rows {
            list = list.child(kv_row(k, v, t));
        }
    }
    list
}

pub fn kv_row(k: &str, v: &str, t: &Theme) -> gpui::Div {
    div()
        .flex()
        .gap(px(12.))
        .py(px(3.))
        .border_b_1()
        .border_color(t.grid_line)
        .child(
            div()
                .w(px(150.))
                .flex_none()
                .text_size(t.small_size)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_muted)
                .child(SharedString::from(k.to_string())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(t.mono_font.clone())
                .text_size(t.mono_size)
                .text_color(t.text)
                .child(SharedString::from(v.to_string())),
        )
}

/// A thin bar above a viewer's body, for its controls.
pub fn toolbar(t: &Theme) -> gpui::Div {
    div()
        .flex_none()
        .h(t.s(32.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(8.))
        .border_b_1()
        .border_color(t.border)
        .text_size(t.small_size)
        .text_color(t.text_muted)
}
