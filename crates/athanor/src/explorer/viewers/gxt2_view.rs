//! The Strings tab for game text tables (`.gxt2`), after CodeWalker's Gxt2Form and OpenIV's
//! text editor: every label hash and its text, filtered as you type, edited in place and saved
//! back into the archive (through the explorer's edit mode, so a game archive is copied to the
//! mods folder first).

use std::sync::Arc;

use athanor_formats::gxt2::{Gxt2, parse_label};
use athanor_theme::theme;
use gpui::{
    ClipboardItem, Context, Entity, EventEmitter, IntoElement, PathPromptOptions, Render,
    ScrollStrategy, SharedString, Subscription, UniformListScrollHandle, Window, div, prelude::*,
    px, uniform_list,
};

use super::{Source, same, toolbar};
use crate::ui::icons::{Icon, icon};
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::widgets::{ButtonStyle, Tooltip, button, empty_state, field, thousands};

/// Asks the explorer to write new bytes over an entry.
#[derive(Debug, Clone)]
pub struct SaveFile {
    pub node: u32,
    pub bytes: Arc<Vec<u8>>,
    pub what: String,
}

pub struct Gxt2View {
    source: Option<Arc<Source>>,
    table: Option<Result<Gxt2<'static>, String>>,
    /// Indices into the table that pass the filter.
    rows: Vec<u32>,
    selected: Option<u32>,
    dirty: bool,
    filter: Entity<TextInput>,
    label: Entity<TextInput>,
    text: Entity<TextInput>,
    note: Option<(bool, String)>,
    scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SaveFile> for Gxt2View {}

impl Gxt2View {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| TextInput::new("Filter by text or 0xHASH", cx));
        let label = cx.new(|cx| TextInput::new("Label or 0xHASH", cx));
        let text = cx.new(|cx| TextInput::new("Text", cx));
        let subs = vec![
            cx.subscribe(&filter, |this, _, e, cx| {
                if matches!(e, InputEvent::Changed | InputEvent::Submit) {
                    this.refilter(cx);
                }
            }),
            cx.subscribe(&text, |this, _, e, cx| {
                if *e == InputEvent::Submit {
                    this.apply_edit(cx);
                }
            }),
        ];
        Self {
            source: None,
            table: None,
            rows: Vec::new(),
            selected: None,
            dirty: false,
            filter,
            label,
            text,
            note: None,
            scroll: UniformListScrollHandle::new(),
            _subs: subs,
        }
    }

    pub fn release(&mut self, cx: &mut Context<Self>) {
        self.source = None;
        self.table = None;
        self.rows.clear();
        self.selected = None;
        self.dirty = false;
        self.note = None;
        cx.notify();
    }

    pub fn load(&mut self, s: Arc<Source>, cx: &mut Context<Self>) {
        if same(&self.source, &s) {
            return;
        }
        self.release(cx);
        self.table = Some(Gxt2::parse(&s.data).map(Gxt2::into_owned).map_err(|e| e.to_string()));
        self.source = Some(s);
        self.refilter(cx);
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let q = self.filter.read(cx).text().trim().to_lowercase();
        let Some(Ok(t)) = &self.table else {
            self.rows.clear();
            cx.notify();
            return;
        };
        let hash = parse_label(&q).filter(|_| q.starts_with("0x"));
        self.rows = t
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                q.is_empty()
                    || hash == Some(e.hash)
                    || format!("{:08x}", e.hash).contains(q.trim_start_matches("0x"))
                    || e.text.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i as u32)
            .collect();
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn pick(&mut self, i: u32, cx: &mut Context<Self>) {
        self.selected = Some(i);
        if let Some(Ok(t)) = &self.table
            && let Some(e) = t.entries.get(i as usize)
        {
            let (h, s) = (format!("0x{:08X}", e.hash), e.text.to_string());
            self.label.update(cx, |l, cx| l.set_text(h, cx));
            self.text.update(cx, |l, cx| l.set_text(s.replace('\n', "\\n"), cx));
        }
        cx.notify();
    }

    fn apply_edit(&mut self, cx: &mut Context<Self>) {
        let label = self.label.read(cx).text().to_owned();
        let text = self.text.read(cx).text().replace("\\n", "\n");
        let Some(h) = parse_label(&label) else {
            self.note = Some((false, "Type a label or a 0xHASH first.".into()));
            cx.notify();
            return;
        };
        let Some(Ok(t)) = &mut self.table else { return };
        let added = t.set(h, text);
        self.dirty = true;
        self.note = Some((
            true,
            if added { format!("Added 0x{h:08X}") } else { format!("Changed 0x{h:08X}") },
        ));
        let at = t.entries.iter().position(|e| e.hash == h).map(|i| i as u32);
        self.refilter(cx);
        if let Some(i) = at {
            self.selected = Some(i);
            if let Some(r) = self.rows.iter().position(|&r| r == i) {
                self.scroll.scroll_to_item(r, ScrollStrategy::Center);
            }
        }
        cx.notify();
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.selected else { return };
        let Some(Ok(t)) = &mut self.table else { return };
        if (i as usize) < t.entries.len() {
            let h = t.entries.remove(i as usize).hash;
            self.note = Some((true, format!("Removed 0x{h:08X}")));
            self.dirty = true;
            self.selected = None;
            self.refilter(cx);
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let (Some(Ok(t)), Some(src)) = (&self.table, &self.source) else { return };
        let Some(node) = src.node else {
            self.note = Some((false, "This table is not from the explorer.".into()));
            cx.notify();
            return;
        };
        cx.emit(SaveFile {
            node,
            bytes: Arc::new(t.write()),
            what: format!("{}.{}", src.stem, src.ext),
        });
        self.dirty = false;
        self.note = Some((true, "Saving…".into()));
        cx.notify();
    }

    fn export_text(&mut self, cx: &mut Context<Self>) {
        let (Some(Ok(t)), Some(src)) = (&self.table, &self.source) else { return };
        let text = t.to_text();
        let name = format!("{}.txt", src.stem);
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Export here".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut dirs))) = rx.await else { return };
            let Some(dir) = dirs.pop() else { return };
            let f = dir.join(&name);
            let r = std::fs::write(&f, text);
            let _ = this.update(cx, |this, cx| {
                this.note = Some(match r {
                    Ok(()) => (true, format!("Wrote {}", f.display())),
                    Err(e) => (false, format!("{}: {e}", f.display())),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn row(&self, r: usize, t: &athanor_theme::Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(Ok(table)) = &self.table else { return div().into_any_element() };
        let i = self.rows[r];
        let e = &table.entries[i as usize];
        let sel = self.selected == Some(i);
        let line: SharedString = e.text.replace('\n', " ⏎ ").into();
        div()
            .id(("gxt-row", r))
            .h(t.row_height)
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(14.))
            .whitespace_nowrap()
            .when(t.zebra && r % 2 == 1, |el| el.bg(t.surface_alt))
            .when(sel, |el| el.bg(t.selected))
            .when(!sel, |el| el.hover(|s| s.bg(t.hover)))
            .on_click(cx.listener(move |this, _, _, cx| this.pick(i, cx)))
            .child(
                div()
                    .flex_none()
                    .w(px(96.))
                    .font_family(t.mono_font.clone())
                    .text_size(t.mono_size)
                    .text_color(t.syntax_number)
                    .child(format!("0x{:08X}", e.hash)),
            )
            .child(div().flex_1().min_w_0().truncate().text_color(t.text).child(line))
            .into_any_element()
    }
}

impl Render for Gxt2View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let table = match &self.table {
            None => return empty_state("No text table", None, &t).into_any_element(),
            Some(Err(e)) => {
                return empty_state("This text table would not read", Some(e.clone().into()), &t)
                    .into_any_element();
            }
            Some(Ok(table)) => table,
        };
        let count = table.entries.len();
        let bar = toolbar(&t)
            .child(icon(Icon::FileText).size(px(13.)).text_color(t.text_faint))
            .child(div().text_color(t.text).child(if self.rows.len() == count {
                format!("{} strings", thousands(count as u64))
            } else {
                format!("{} of {} strings", thousands(self.rows.len() as u64), thousands(count as u64))
            }))
            .child(div().w(px(260.)).child(
                field(&self.filter, &t, window, cx)
                    .child(icon(Icon::Search).size(px(12.)).text_color(t.text_faint)),
            ))
            .child(div().flex_1())
            .children(self.note.as_ref().map(|(ok, n)| {
                div().min_w_0().truncate().text_color(if *ok { t.success } else { t.danger }).child(n.clone())
            }))
            .child(button("gxt-copy", "Copy all", ButtonStyle::Ghost, &t).on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(Ok(t)) = &this.table {
                        cx.write_to_clipboard(ClipboardItem::new_string(t.to_text()));
                    }
                },
            )))
            .child(
                button("gxt-export", "Export .txt…", ButtonStyle::Ghost, &t)
                    .on_click(cx.listener(|this, _, _, cx| this.export_text(cx))),
            )
            .when(self.dirty, |el| {
                el.child(
                    button("gxt-save", "Save into archive", ButtonStyle::Primary, &t)
                        .tooltip(|_, cx| {
                            Tooltip::view(
                                "Writes the table back through edit mode. A game archive is copied to the mods folder first.",
                                cx,
                            )
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                )
            });
        let edit = div()
            .flex_none()
            .px(px(8.))
            .py(px(6.))
            .flex()
            .items_center()
            .gap(px(6.))
            .border_b_1()
            .border_color(t.border)
            .child(div().w(px(150.)).flex_none().child(field(&self.label, &t, window, cx)))
            .child(div().flex_1().min_w_0().child(field(&self.text, &t, window, cx)))
            .child(
                button("gxt-set", "Set", ButtonStyle::Secondary, &t)
                    .tooltip(|_, cx| {
                        Tooltip::view("Change the label's text, or add it (Enter)", cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.apply_edit(cx))),
            )
            .child(
                button("gxt-remove", "Remove", ButtonStyle::Ghost, &t)
                    .when(self.selected.is_none(), |el| el.opacity(0.4))
                    .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
            );
        let tt = t.clone();
        let list = uniform_list(
            "gxt-rows",
            self.rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range.map(|r| this.row(r, &tt, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full()
        .text_size(t.ui_size);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(edit)
            .child(div().flex_1().min_h_0().child(list))
            .into_any_element()
    }
}
