//! The XML tab, after CodeWalker's MetaForm: binary meta (resource meta, PSO, RBF) converted
//! in the background and shown as text, with the lines drawn only while on screen.

use std::sync::Arc;

use athanor_formats::meta::{META_VERSION, Meta};
use athanor_formats::pso::{Pso, is_pso};
use athanor_formats::rbf;
use athanor_theme::theme;
use gpui::{
    ClipboardItem, Context, IntoElement, Render, SharedString, Task, UniformListScrollHandle,
    Window, div, prelude::*, px, uniform_list,
};

use super::{Source, same, toolbar, xml};
use crate::explorer::preview::{line_starts, text_line_rows};
use crate::ui::widgets::{ButtonStyle, button, empty_state, thousands};

struct Converted {
    /// What the bytes were, for the bar.
    kind: &'static str,
    text: String,
    starts: Vec<u32>,
}

pub struct XmlView {
    source: Option<Arc<Source>>,
    result: Option<Result<Converted, String>>,
    task: Option<Task<()>>,
    scroll: UniformListScrollHandle,
}

/// Converts the file to XML, or to a summary of its parts when the walk finds no root.
pub fn convert(s: &Source) -> Result<(&'static str, String), String> {
    let d: &[u8] = &s.data;
    if is_pso(d) {
        let p = Pso::parse(d).ok_or("the PSO sections would not read")?;
        return Ok(match xml::pso_to_xml(&p) {
            Some(x) => ("PSO as XML", x),
            None => ("PSO summary", xml::pso_summary(&p)),
        });
    }
    if rbf::is_rbf(d) {
        let r = rbf::parse(d).ok_or("the RBF stream would not read")?;
        return Ok(("RBF as XML", xml::rbf_to_xml(&r)));
    }
    if s.is_resource() {
        return s.with_resource(|res| {
            if res.version != META_VERSION {
                return Err(format!(
                    "resource version {} is not a meta document (version {META_VERSION})",
                    res.version
                ));
            }
            let m = Meta::new(res);
            Ok(match xml::meta_to_xml(&m) {
                Some(x) => ("Meta as XML", x),
                None => ("Meta summary", xml::meta_summary(&m)),
            })
        })?;
    }
    Err("no XML form for this file".into())
}

impl XmlView {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self { source: None, result: None, task: None, scroll: UniformListScrollHandle::new() }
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
        let job = cx.background_executor().spawn(async move {
            convert(&s).map(|(kind, text)| {
                let starts = line_starts(&text);
                Converted { kind, text, starts }
            })
        });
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

impl Render for XmlView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let body = match &self.result {
            None => empty_state("Converting…", None, &t).into_any_element(),
            Some(Err(e)) => {
                empty_state("No XML", Some(SharedString::from(e.clone())), &t).into_any_element()
            }
            Some(Ok(c)) => {
                let tt = t.clone();
                uniform_list(
                    "xml-rows",
                    c.starts.len(),
                    cx.processor(move |this, range, _, _| match &this.result {
                        Some(Ok(c)) => text_line_rows(&c.text, &c.starts, range, &tt),
                        _ => Vec::new(),
                    }),
                )
                .track_scroll(&self.scroll)
                .size_full()
                .font_family(t.mono_font.clone())
                .text_size(t.mono_size)
                .into_any_element()
            }
        };
        let bar = match &self.result {
            Some(Ok(c)) => Some(
                toolbar(&t)
                    .child(div().child(c.kind))
                    .child(
                        div()
                            .text_color(t.text_faint)
                            .child(format!("{} lines", thousands(c.starts.len() as u64))),
                    )
                    .child(div().flex_1())
                    .child(button("xml-copy", "Copy XML", ButtonStyle::Ghost, &t).on_click(
                        cx.listener(|this, _, _, cx| {
                            if let Some(Ok(c)) = &this.result {
                                cx.write_to_clipboard(ClipboardItem::new_string(c.text.clone()));
                            }
                        }),
                    )),
            ),
            _ => None,
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(bar)
            .child(div().flex_1().min_h_0().px(px(0.)).child(body))
    }
}
