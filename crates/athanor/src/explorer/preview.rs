//! The preview under the file list: hex, text and details of the selected entry. Rows are drawn
//! only while on screen, so a 200 MB file opens as fast as a small one.

use std::borrow::Cow;
use std::sync::Arc;

use athanor_theme::{Theme, theme};
use gpui::{
    Context, FontWeight, IntoElement, Render, ScrollStrategy, SharedString, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use crate::explorer::index::{Index, describe, looks_like_text, sniff};
use crate::explorer::viewers::gxt2_view::SaveFile;
use crate::explorer::viewers::{self, Source, Viewers};
use crate::state::state;
use crate::ui::icons::{Icon, icon};
use crate::ui::widgets::{empty_state, human_size};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Hex,
    Text,
    Details,
    Textures,
    Xml,
    Audio,
    Model,
    Strings,
    Sound,
}

impl Mode {
    const ALL: [Self; 3] = [Self::Hex, Self::Text, Self::Details];

    fn label(self) -> &'static str {
        match self {
            Self::Hex => "Hex",
            Self::Text => "Text",
            Self::Details => "Details",
            Self::Textures => "Textures",
            Self::Xml => "XML",
            Self::Audio => "Audio",
            Self::Model => "Model",
            Self::Strings => "Strings",
            Self::Sound => "Sound",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Hex => Icon::Hex,
            Self::Text => Icon::FileText,
            Self::Details => Icon::Info,
            Self::Textures => Icon::Grid,
            Self::Xml => Icon::Code,
            Self::Audio => Icon::Database,
            Self::Model => Icon::Cube,
            Self::Strings => Icon::FileText,
            Self::Sound => Icon::Volume,
        }
    }
}

struct Loaded {
    node: u32,
    /// Keeps the mapping alive while `data` borrows it.
    _index: Arc<Index>,
    data: Arc<Cow<'static, [u8]>>,
    /// The text, decoded once on first use, with each line's start.
    text: Option<(String, Vec<u32>)>,
    details: Vec<(&'static str, String)>,
    format: Option<&'static str>,
}

pub struct Preview {
    loaded: Option<Loaded>,
    loading: Option<(u32, Task<()>)>,
    error: Option<String>,
    pub mode: Mode,
    /// Set when the person picked a mode, so the next file keeps it.
    pinned: bool,
    scroll: UniformListScrollHandle,
    /// The file viewers, and the ones the file on show gets as extra tabs.
    viewers: Viewers,
    extra: Vec<Mode>,
    _subs: Vec<gpui::Subscription>,
}

impl gpui::EventEmitter<SaveFile> for Preview {}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

impl Preview {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let viewers = Viewers::new(cx);
        let subs = vec![cx.subscribe(&viewers.gxt2, |_, _, e: &SaveFile, cx| cx.emit(e.clone()))];
        Self {
            loaded: None,
            loading: None,
            error: None,
            mode: Mode::Hex,
            pinned: false,
            scroll: UniformListScrollHandle::new(),
            viewers,
            extra: Vec::new(),
            _subs: subs,
        }
    }

    pub fn node(&self) -> Option<u32> {
        self.loaded.as_ref().map(|l| l.node).or(self.loading.as_ref().map(|l| l.0))
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.loaded = None;
        self.loading = None;
        self.error = None;
        self.extra.clear();
        self.viewers.set_source(None, cx);
        cx.notify();
    }

    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.pinned = true;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        if mode == Mode::Text {
            self.ensure_text();
        }
        self.viewers.activate(mode, cx);
        cx.notify();
    }

    /// Reads `node` off the main thread and shows it.
    pub fn show(&mut self, ix: Arc<Index>, node: u32, cx: &mut Context<Self>) {
        if self.node() == Some(node) {
            return;
        }
        let n = *ix.node(node);
        let details = ix.details(node);
        self.error = None;
        self.extra.clear();
        self.viewers.set_source(None, cx);
        if n.kind.is_container() {
            self.loading = None;
            self.loaded = Some(Loaded {
                node,
                _index: ix,
                data: Arc::new(Cow::Borrowed(&[])),
                text: None,
                details,
                format: None,
            });
            if !self.pinned || self.mode != Mode::Details {
                self.mode = Mode::Details;
            }
            cx.notify();
            return;
        }
        let limit = state(cx).read(cx).settings.explorer.text_preview_mib as u64 * 1024 * 1024;
        let ext = ix.ext(node).to_vec();
        let reader = ix.clone();
        let task = cx.spawn(async move |this, cx| {
            let data =
                cx.background_executor().spawn(async move { reader.read(node, false) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.loading.as_ref().map(|l| l.0) != Some(node) {
                    return;
                }
                this.loading = None;
                match data {
                    Ok(data) => {
                        let format = sniff(&data);
                        let text = data.len() as u64 <= limit && looks_like_text(&ext, &data);
                        let data = Arc::new(data);
                        this.extra = viewers::modes_for(&ext, n.kind, &data);
                        let fallback = this.extra.first().copied().unwrap_or(if text {
                            Mode::Text
                        } else {
                            Mode::Hex
                        });
                        let viewer = !Mode::ALL.contains(&this.mode);
                        if !this.pinned
                            || (viewer && !this.extra.contains(&this.mode))
                            || (this.mode == Mode::Text && !text)
                        {
                            this.mode = fallback;
                        }
                        if !this.extra.is_empty() {
                            let src = Source::new(&ix, node, data.clone());
                            this.viewers.set_source(Some(Arc::new(src)), cx);
                            this.viewers.activate(this.mode, cx);
                        }
                        let mut details = details;
                        details.push((
                            "Decoded",
                            format!("{} ({} bytes)", human_size(data.len() as u64), data.len()),
                        ));
                        if let Some(f) = format {
                            details.push(("Format", f.into()));
                        }
                        this.loaded =
                            Some(Loaded { node, _index: ix, data, text: None, details, format });
                        if this.mode == Mode::Text {
                            this.ensure_text();
                        }
                    }
                    Err(e) => {
                        this.error = Some(e);
                        this.loaded = Some(Loaded {
                            node,
                            _index: ix,
                            data: Arc::new(Cow::Borrowed(&[])),
                            text: None,
                            details,
                            format: None,
                        });
                        this.mode = Mode::Details;
                    }
                }
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            });
        });
        self.loading = Some((node, task));
        cx.notify();
    }

    fn ensure_text(&mut self) {
        let Some(l) = self.loaded.as_mut() else { return };
        if l.text.is_some() {
            return;
        }
        let d: &[u8] = &l.data;
        let s = if d.starts_with(&[0xFF, 0xFE]) {
            let units: Vec<u16> = d[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            let d = d.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(d);
            String::from_utf8_lossy(d).into_owned()
        };
        let starts = line_starts(&s);
        l.text = Some((s, starts));
    }

    fn hex_rows(
        &self,
        range: std::ops::Range<usize>,
        cols: usize,
        t: &Theme,
    ) -> Vec<gpui::AnyElement> {
        let Some(l) = self.loaded.as_ref() else { return Vec::new() };
        let d: &[u8] = &l.data;
        let mut out = Vec::with_capacity(range.len());
        let mut hex = String::with_capacity(cols * 3);
        let mut ascii = String::with_capacity(cols);
        for r in range {
            let at = r * cols;
            let row = &d[at.min(d.len())..(at + cols).min(d.len())];
            hex.clear();
            ascii.clear();
            for (i, &b) in row.iter().enumerate() {
                if i > 0 {
                    hex.push(if i % 8 == 0 { '\u{2009}' } else { ' ' });
                    if i % 8 == 0 {
                        hex.push(' ');
                    }
                }
                hex.push(HEX[(b >> 4) as usize] as char);
                hex.push(HEX[(b & 15) as usize] as char);
                ascii.push(if (0x20..0x7F).contains(&b) { b as char } else { '.' });
            }
            out.push(
                div()
                    .h(t.row_height)
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .whitespace_nowrap()
                    .when(t.zebra && r % 2 == 1, |el| el.bg(t.surface_alt))
                    .child(div().flex_none().text_color(t.syntax_number).child(format!("{at:08X}")))
                    .child(
                        div().flex_none().text_color(t.text).child(SharedString::from(hex.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.syntax_string)
                            .child(SharedString::from(ascii.clone())),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    fn text_rows(&self, range: std::ops::Range<usize>, t: &Theme) -> Vec<gpui::AnyElement> {
        match self.loaded.as_ref().and_then(|l| l.text.as_ref()) {
            Some((s, starts)) => text_line_rows(s, starts, range, t),
            None => Vec::new(),
        }
    }
}

/// Where each line of `s` starts.
pub fn line_starts(s: &str) -> Vec<u32> {
    let mut starts = Vec::with_capacity(s.len() / 40 + 1);
    starts.push(0u32);
    starts.extend(memchr::memchr_iter(b'\n', s.as_bytes()).map(|i| i as u32 + 1));
    if starts.len() > 1 && *starts.last().unwrap() as usize == s.len() {
        starts.pop();
    }
    starts
}

/// The rows of text lines `range`, numbered and lightly coloured.
pub fn text_line_rows(
    s: &str,
    starts: &[u32],
    range: std::ops::Range<usize>,
    t: &Theme,
) -> Vec<gpui::AnyElement> {
    let digits = starts.len().to_string().len();
    range
        .map(|i| {
            let a = starts[i] as usize;
            let b = starts.get(i + 1).map_or(s.len(), |&e| e as usize);
            let mut line = s[a..b].trim_end_matches(['\n', '\r']);
            if line.len() > 4000 {
                let mut cut = 4000;
                while !line.is_char_boundary(cut) {
                    cut -= 1;
                }
                line = &line[..cut];
            }
            let trimmed = line.trim_start();
            let c = if trimmed.starts_with("<!--")
                || trimmed.starts_with("//")
                || trimmed.starts_with('#')
            {
                t.syntax_comment
            } else if trimmed.starts_with('<') {
                t.syntax_keyword
            } else {
                t.text
            };
            div()
                .h(t.row_height)
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(14.))
                .whitespace_nowrap()
                .child(
                    div()
                        .flex_none()
                        .w(px(9. * digits as f32))
                        .text_color(t.text_faint)
                        .child(format!("{:>digits$}", i + 1)),
                )
                .child(div().text_color(c).child(SharedString::from(line.replace('\t', "    "))))
                .into_any_element()
        })
        .collect()
}

impl Render for Preview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let cols = state(cx).read(cx).settings.explorer.hex_columns as usize;
        let mut tabs = div()
            .flex_none()
            .h(t.s(28.))
            .flex()
            .items_center()
            .bg(t.base)
            .border_b_1()
            .border_color(t.border);
        for (i, m) in Mode::ALL.iter().chain(&self.extra).copied().enumerate() {
            let active = m == self.mode;
            let el = div()
                .id(("preview-tab", i))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .text_size(t.small_size)
                .text_color(if active { t.text } else { t.text_muted })
                .hover(|s| s.text_color(t.text))
                .child(icon(m.icon()).size(px(12.)).text_color(if active {
                    t.accent
                } else {
                    t.text_faint
                }))
                .child(m.label())
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(m, cx)));
            let el = match (t.tab_style, active) {
                (athanor_theme::TabStyle::Card, true) => {
                    el.h_full().bg(t.surface).border_r_1().border_color(t.border)
                }
                (athanor_theme::TabStyle::Card, false) => {
                    el.h_full().border_r_1().border_color(t.border)
                }
                (athanor_theme::TabStyle::Underline, true) => {
                    el.h_full().border_b_2().border_color(t.accent)
                }
                (athanor_theme::TabStyle::Underline, false) => el.h_full(),
                (athanor_theme::TabStyle::Pill, true) => {
                    el.h(t.s(20.)).mx(px(2.)).rounded(t.radius).bg(t.selected)
                }
                (athanor_theme::TabStyle::Pill, false) => el.h(t.s(20.)).mx(px(2.)),
            };
            tabs = tabs.child(el);
        }
        let title = self.loaded.as_ref().and_then(|l| l.details.first().map(|d| d.1.clone()));
        let size = self.loaded.as_ref().map(|l| l.data.len()).filter(|&n| n > 0);
        tabs = tabs
            .child(div().flex_1())
            .children(self.loaded.as_ref().and_then(|l| l.format).map(|f| {
                div().px(px(8.)).text_size(t.small_size).text_color(t.text_faint).child(f)
            }))
            .children(size.map(|n| {
                div()
                    .px(px(10.))
                    .text_size(t.small_size)
                    .text_color(t.text_faint)
                    .child(human_size(n as u64))
            }))
            .children(title.map(|n| {
                div().pr(px(10.)).text_size(t.small_size).text_color(t.text_muted).child(n)
            }));

        let body = if self.loading.is_some()
            && self.loaded.as_ref().map(|l| l.node) != self.loading.as_ref().map(|l| l.0)
        {
            empty_state("Reading…", None, &t).into_any_element()
        } else if self.loaded.is_none() {
            empty_state(
                "Nothing selected",
                Some("Pick a file to see its bytes, its text or its details.".into()),
                &t,
            )
            .into_any_element()
        } else {
            match self.mode {
                m @ (Mode::Textures
                | Mode::Xml
                | Mode::Audio
                | Mode::Model
                | Mode::Strings
                | Mode::Sound) => {
                    self.viewers.element(m).unwrap_or_else(|| div().into_any_element())
                }
                Mode::Hex => {
                    let len = self.loaded.as_ref().map_or(0, |l| l.data.len());
                    if len == 0 {
                        empty_state("No bytes to show", self.error.clone().map(Into::into), &t)
                            .into_any_element()
                    } else {
                        let rows = len.div_ceil(cols);
                        let tt = t.clone();
                        uniform_list(
                            "hex-rows",
                            rows,
                            cx.processor(move |this, range, _, _| this.hex_rows(range, cols, &tt)),
                        )
                        .track_scroll(&self.scroll)
                        .size_full()
                        .font_family(t.mono_font.clone())
                        .text_size(t.mono_size)
                        .into_any_element()
                    }
                }
                Mode::Text => {
                    self.ensure_text();
                    let lines =
                        self.loaded.as_ref().and_then(|l| l.text.as_ref()).map_or(0, |t| t.1.len());
                    let tt = t.clone();
                    uniform_list(
                        "text-rows",
                        lines,
                        cx.processor(move |this, range, _, _| this.text_rows(range, &tt)),
                    )
                    .track_scroll(&self.scroll)
                    .size_full()
                    .font_family(t.mono_font.clone())
                    .text_size(t.mono_size)
                    .into_any_element()
                }
                Mode::Details => {
                    let mut list = div()
                        .id("details")
                        .size_full()
                        .overflow_y_scroll()
                        .p(px(12.))
                        .flex()
                        .flex_col()
                        .gap(px(2.));
                    if let Some(e) = &self.error {
                        list = list.child(
                            div()
                                .pb(px(8.))
                                .text_size(t.ui_size)
                                .text_color(t.danger)
                                .child(e.clone()),
                        );
                    }
                    for (k, v) in
                        self.loaded.as_ref().map(|l| l.details.clone()).unwrap_or_default()
                    {
                        list = list.child(
                            div()
                                .flex()
                                .gap(px(12.))
                                .py(px(3.))
                                .border_b_1()
                                .border_color(t.grid_line)
                                .child(
                                    div()
                                        .w(px(130.))
                                        .flex_none()
                                        .text_size(t.small_size)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text_muted)
                                        .child(k),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(t.mono_font.clone())
                                        .text_size(t.mono_size)
                                        .text_color(t.text)
                                        .child(v),
                                ),
                        );
                    }
                    list.into_any_element()
                }
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.surface)
            .child(tabs)
            .child(div().flex_1().min_h_0().child(body))
    }
}

/// The type label for a node.
pub fn type_label(ix: &Index, id: u32) -> &'static str {
    describe(ix.ext(id), ix.node(id).kind)
}
