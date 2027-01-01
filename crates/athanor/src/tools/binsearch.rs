//! Binary Search: every file in the game's archives, decoded, scanned for a hex byte pattern or
//! a text string in ASCII or UTF-16, as CodeWalker's "Search RPF contents" does. Files are read
//! on every core in the background; results list as they are found, with the bytes around the
//! selected one.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use athanor_theme::Theme;
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, SharedString, Subscription, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use rayon::prelude::*;

use super::logic::{PatternKind, Searcher, build_pattern, ext_allowed, hex_and_text, parse_exts};
use super::{GameIndex, IndexState, ToolsView, on_view};
use crate::explorer::index::Kind;
use crate::ui::form::{checkbox, hint};
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::widgets::{
    ButtonStyle, button, empty_state, field, human_size, segmented, thousands,
};

/// Results kept; the search still counts past it.
const MAX_HITS: usize = 100_000;
/// Bytes shown either side of a match.
const CONTEXT: usize = 16;

#[derive(Debug, Clone, Copy)]
struct Hit {
    node: u32,
    offset: u64,
}

/// What a running search shares with the window.
#[derive(Default)]
struct Shared {
    total: AtomicU64,
    done: AtomicU64,
    bytes: AtomicU64,
    found: AtomicU64,
    /// The file most recently started.
    current: AtomicU32,
    cancel: AtomicBool,
    hits: Mutex<Vec<Hit>>,
}

struct Run {
    shared: Arc<Shared>,
    started: Instant,
}

pub(super) struct BinarySearch {
    input: Entity<TextInput>,
    kind: PatternKind,
    case_sensitive: bool,
    both_directions: bool,
    only_on: bool,
    only: Entity<TextInput>,
    ignore_on: bool,
    ignore: Entity<TextInput>,
    run: Option<Run>,
    run_task: Option<Task<()>>,
    /// The index the results point into.
    game: Option<Arc<GameIndex>>,
    hits: Vec<Hit>,
    pattern_len: usize,
    /// The last search's outcome, or why it could not start.
    note: Option<String>,
    selected: Option<usize>,
    /// The selected result's surrounding bytes, as hex and as text.
    context: Option<(usize, Result<(String, String), String>)>,
    context_task: Option<Task<()>>,
    scroll: UniformListScrollHandle,
}

impl BinarySearch {
    pub fn new(cx: &mut Context<ToolsView>) -> Self {
        let ignore = cx.new(|cx| {
            let mut i = TextInput::new(".ydr, .ytd", cx);
            i.set_text(".ydr, .ydd, .ytd, .yft, .ybn, .ycd, .awc, .bik", cx);
            i
        });
        let only = cx.new(|cx| {
            let mut i = TextInput::new(".ysc, .rel", cx);
            i.set_text(".ysc, .rel", cx);
            i
        });
        Self {
            input: cx.new(|cx| TextInput::new("4a03746e, or text", cx)),
            kind: PatternKind::Hex,
            case_sensitive: false,
            both_directions: false,
            only_on: false,
            only,
            ignore_on: false,
            ignore,
            run: None,
            run_task: None,
            game: None,
            hits: Vec::new(),
            pattern_len: 0,
            note: None,
            selected: None,
            context: None,
            context_task: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn subscriptions(&self, cx: &mut Context<ToolsView>) -> Vec<Subscription> {
        vec![cx.subscribe(&self.input, |this, _, e: &InputEvent, cx| match e {
            InputEvent::Submit => this.start_search(cx),
            InputEvent::Changed => cx.notify(),
            InputEvent::Cancel => this.search.cancel(),
        })]
    }

    pub fn running(&self) -> bool {
        self.run.is_some()
    }

    /// Asks a running search to stop; what it found stays.
    pub fn cancel(&self) {
        if let Some(r) = &self.run {
            r.shared.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Moves what the search found since the last call into the list.
    pub fn collect(&mut self) {
        let Some(r) = &self.run else { return };
        let mut got = std::mem::take(&mut *r.shared.hits.lock().unwrap_or_else(|e| e.into_inner()));
        self.hits.append(&mut got);
    }

    /// The search's progress for the status bar, while one runs or after one ran.
    pub fn status(&self) -> Option<String> {
        if let Some(r) = &self.run {
            let s = &r.shared;
            let current = match &self.game {
                Some(g) => g.index.path(s.current.load(Ordering::Relaxed)),
                None => String::new(),
            };
            return Some(format!(
                "{} · Searching {} of {} files, {}, {} found · {current}",
                clock(r.started.elapsed().as_secs()),
                thousands(s.done.load(Ordering::Relaxed)),
                thousands(s.total.load(Ordering::Relaxed)),
                human_size(s.bytes.load(Ordering::Relaxed)),
                thousands(s.found.load(Ordering::Relaxed)),
            ));
        }
        self.note.clone()
    }
}

fn clock(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

impl ToolsView {
    fn start_search(&mut self, cx: &mut Context<Self>) {
        if self.search.running() {
            return;
        }
        let Some(game) = self.game() else {
            self.search.note = Some("Wait for the index to finish before searching".into());
            self.ensure_index(cx);
            cx.notify();
            return;
        };
        let s = &mut self.search;
        let text = s.input.read(cx).text().to_string();
        let ignore_case = !s.case_sensitive && s.kind != PatternKind::Hex;
        let pattern = match build_pattern(&text, s.kind, ignore_case) {
            Ok(p) => p,
            Err(e) => {
                s.note = Some(e.into());
                cx.notify();
                return;
            }
        };
        let only = if s.only_on { parse_exts(s.only.read(cx).text()) } else { Vec::new() };
        let ignore = if s.ignore_on { parse_exts(s.ignore.read(cx).text()) } else { Vec::new() };
        let searcher = Searcher::new(&pattern, s.both_directions, ignore_case);
        s.pattern_len = pattern.len();
        s.hits.clear();
        s.selected = None;
        s.context = None;
        s.note = None;
        s.game = Some(game.clone());
        let shared = Arc::new(Shared::default());
        let work = shared.clone();
        let job = cx.background_executor().spawn(async move {
            let ix = &game.index;
            let files: Vec<u32> = (1..ix.len() as u32)
                .into_par_iter()
                .filter(|&id| {
                    matches!(ix.node(id).kind, Kind::Binary | Kind::Resource)
                        && ext_allowed(ix.lower_name(id), &only, &ignore)
                })
                .collect();
            work.total.store(files.len() as u64, Ordering::Relaxed);
            files.par_iter().for_each_init(Vec::new, |scratch, &id| {
                if work.cancel.load(Ordering::Relaxed) {
                    return;
                }
                work.current.store(id, Ordering::Relaxed);
                if let Ok(data) = ix.read(id, false) {
                    let found = searcher.find(&data, scratch, MAX_HITS);
                    if !found.is_empty() {
                        let before = work.found.fetch_add(found.len() as u64, Ordering::Relaxed);
                        let room = MAX_HITS.saturating_sub(before as usize);
                        if room > 0 {
                            let mut hits = work.hits.lock().unwrap_or_else(|e| e.into_inner());
                            hits.extend(
                                found.iter().take(room).map(|&offset| Hit { node: id, offset }),
                            );
                        }
                    }
                    work.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                }
                // Keep scratch from holding on to the largest file ever read.
                if scratch.capacity() > 64 << 20 {
                    *scratch = Vec::new();
                }
                work.done.fetch_add(1, Ordering::Relaxed);
            });
        });
        self.search.run_task = Some(cx.spawn(async move |this, cx| {
            job.await;
            let _ = this.update(cx, |this, cx| this.finish_search(cx));
        }));
        self.search.run = Some(Run { shared, started: Instant::now() });
        self.ensure_ticking(cx);
        cx.notify();
    }

    fn finish_search(&mut self, cx: &mut Context<Self>) {
        let s = &mut self.search;
        s.collect();
        let Some(run) = s.run.take() else { return };
        s.hits.sort_unstable_by_key(|h| (h.node, h.offset));
        let found = run.shared.found.load(Ordering::Relaxed);
        let how = if run.shared.cancel.load(Ordering::Relaxed) {
            "Search aborted"
        } else {
            "Search complete"
        };
        let kept = if found as usize > s.hits.len() {
            format!(", the first {} listed", thousands(s.hits.len() as u64))
        } else {
            String::new()
        };
        s.note = Some(format!(
            "{} · {how}. {} results found in {} files{kept}.",
            clock(run.started.elapsed().as_secs()),
            thousands(found),
            thousands(run.shared.done.load(Ordering::Relaxed)),
        ));
        cx.notify();
    }

    fn hit_path(&self, i: usize) -> Option<String> {
        let h = self.search.hits.get(i)?;
        Some(self.search.game.as_ref()?.index.path(h.node))
    }

    /// Selects a result and reads the bytes around it, off the main thread.
    fn select_hit(&mut self, i: usize, cx: &mut Context<Self>) {
        let s = &mut self.search;
        s.selected = Some(i);
        let (Some(h), Some(game)) = (s.hits.get(i).copied(), s.game.clone()) else { return };
        let len = s.pattern_len;
        s.context = None;
        let job = cx.background_executor().spawn(async move {
            let data = game.index.read(h.node, false)?;
            let at = h.offset as usize;
            let from = at.saturating_sub(CONTEXT);
            let to = (at + len + CONTEXT).min(data.len());
            Ok::<_, String>(hex_and_text(data.get(from..to).unwrap_or_default()))
        });
        s.context_task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.search.selected == Some(i) {
                    this.search.context = Some((i, r));
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn copy_selected_path(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.search.selected.and_then(|i| self.hit_path(i)) {
            cx.write_to_clipboard(ClipboardItem::new_string(p));
        }
    }

    /// Every result as `path, offset`, as CodeWalker saves them.
    fn copy_all_results(&mut self, cx: &mut Context<Self>) {
        let Some(game) = &self.search.game else { return };
        let mut out = String::from("[File path], [Byte offset]\r\n");
        for h in &self.search.hits {
            out.push_str(&game.index.path(h.node));
            out.push_str(&format!(", {}\r\n", h.offset));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(out));
    }

    fn hit_row(&self, i: usize, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(h) = self.search.hits.get(i).copied() else { return div().into_any_element() };
        let path: SharedString = self.hit_path(i).unwrap_or_default().into();
        let on = self.search.selected == Some(i);
        div()
            .id(("bs-row", i))
            .h(t.row_height)
            .w_full()
            .flex()
            .items_center()
            .text_color(t.text)
            .when(t.zebra && i % 2 == 1, |el| el.bg(t.surface_alt))
            .when(on, |el| el.bg(t.selected))
            .when(!on, |el| el.hover(|s| s.bg(t.hover)))
            .when(t.grid_lines, |el| el.border_b_1().border_color(t.grid_line))
            .on_click(cx.listener(move |this, _, _, cx| this.select_hit(i, cx)))
            .child(div().flex_1().min_w_0().px(px(8.)).truncate().child(path))
            .child(
                div()
                    .flex_none()
                    .w(t.s(180.))
                    .px(px(8.))
                    .flex()
                    .justify_end()
                    .whitespace_nowrap()
                    .child(format!("{} (0x{:X})", h.offset, h.offset)),
            )
            .into_any_element()
    }

    pub(super) fn render_binsearch(
        &mut self,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity().downgrade();
        let s = &self.search;
        let running = s.running();
        let ready = matches!(self.index, IndexState::Ready(_));
        let kind = segmented(
            "bs-kind",
            &[
                ("Hex", PatternKind::Hex),
                ("ASCII", PatternKind::Ascii),
                ("UTF-16", PatternKind::Utf16),
            ],
            s.kind,
            on_view(view.clone(), |this, v, _| this.search.kind = v),
            t,
        );
        let toggle = |id: &'static str, label: &'static str, on: bool, f: fn(&mut BinarySearch)| {
            let v = view.clone();
            checkbox(
                id,
                label,
                on,
                move |_, _, cx| {
                    let _ = v.update(cx, |this, cx| {
                        f(&mut this.search);
                        cx.notify();
                    });
                },
                t,
            )
        };
        let text_mode = s.kind != PatternKind::Hex;
        let search_button = if running {
            button("bs-abort", "Abort", ButtonStyle::Danger, t)
                .on_click(cx.listener(|this, _, _, _| this.search.cancel()))
        } else {
            button("bs-go", "Search", ButtonStyle::Primary, t)
                .when(!ready, |el| el.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.start_search(cx)))
        };

        let form = div()
            .flex_none()
            .px(px(16.))
            .py(px(10.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_none().text_color(t.text_muted).child("Search for"))
                    .child(div().flex_1().min_w_0().child(field(&s.input, t, window, cx)))
                    .child(kind)
                    .child(search_button),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(16.))
                    .child(
                        toggle("bs-case", "Case-sensitive", s.case_sensitive || !text_mode, |b| {
                            b.case_sensitive = !b.case_sensitive
                        })
                        .when(!text_mode, |el| el.opacity(0.5)),
                    )
                    .child(toggle("bs-both", "Both directions", s.both_directions, |b| {
                        b.both_directions = !b.both_directions
                    }))
                    .child(toggle("bs-only", "Only:", s.only_on, |b| {
                        b.only_on = !b.only_on;
                        if b.only_on {
                            b.ignore_on = false;
                        }
                    }))
                    .child(
                        div()
                            .w(t.s(160.))
                            .when(!s.only_on, |el| el.opacity(0.5))
                            .child(field(&s.only, t, window, cx)),
                    )
                    .child(toggle("bs-ignore", "Ignore:", s.ignore_on, |b| {
                        b.ignore_on = !b.ignore_on;
                        if b.ignore_on {
                            b.only_on = false;
                        }
                    }))
                    .child(
                        div()
                            .w(t.s(300.))
                            .when(!s.ignore_on, |el| el.opacity(0.5))
                            .child(field(&s.ignore, t, window, cx)),
                    ),
            );

        let progress = s.run.as_ref().map(|r| {
            let done = r.shared.done.load(Ordering::Relaxed) as f32;
            let total = r.shared.total.load(Ordering::Relaxed).max(1) as f32;
            div()
                .flex_none()
                .h(px(3.))
                .w_full()
                .bg(t.border)
                .child(div().h_full().bg(t.accent).w(gpui::relative((done / total).min(1.0))))
        });

        let list: AnyElement = if s.hits.is_empty() {
            let (title, detail): (&str, Option<SharedString>) = if running {
                ("Searching…", None)
            } else if !ready {
                ("Indexing the game…", Some(self.index_line().into()))
            } else {
                (
                    "No results",
                    Some(
                        s.note
                            .clone()
                            .unwrap_or_else(|| "Type a pattern and press Search.".into())
                            .into(),
                    ),
                )
            };
            empty_state(title, detail, t).into_any_element()
        } else {
            let tl = t.clone();
            uniform_list(
                "bs-list",
                s.hits.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range.map(|i| this.hit_row(i, &tl, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&s.scroll)
            .size_full()
            .font_family(t.list_font.clone())
            .text_size(t.mono_size)
            .into_any_element()
        };

        let header = div()
            .flex_none()
            .h(t.s(24.))
            .flex()
            .items_center()
            .bg(t.base)
            .border_b_1()
            .border_color(t.border)
            .text_size(t.small_size)
            .text_color(t.text_faint)
            .child(div().flex_1().px(px(8.)).child("File"))
            .child(div().flex_none().w(t.s(180.)).px(px(8.)).flex().justify_end().child("Offset"));

        let selected = s.selected.and_then(|i| self.hit_path(i).map(|p| (i, p)));
        let detail = div()
            .flex_none()
            .px(px(16.))
            .py(px(8.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .border_t_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if selected.is_some() { t.text } else { t.text_faint })
                            .child(match &selected {
                                Some((i, p)) => {
                                    let off = s.hits[*i].offset;
                                    format!("{p} at {off} (0x{off:X})")
                                }
                                None => "Nothing selected".into(),
                            }),
                    )
                    .child(
                        button("bs-copy", "Copy path", ButtonStyle::Secondary, t)
                            .when(selected.is_none(), |el| el.opacity(0.5))
                            .on_click(cx.listener(|this, _, _, cx| this.copy_selected_path(cx))),
                    )
                    .child(
                        button("bs-copy-all", "Copy all results", ButtonStyle::Ghost, t)
                            .when(s.hits.is_empty(), |el| el.opacity(0.5))
                            .on_click(cx.listener(|this, _, _, cx| this.copy_all_results(cx))),
                    ),
            )
            .children(s.context.as_ref().filter(|c| Some(c.0) == s.selected).map(|(_, r)| {
                match r {
                    Ok((hex, text)) => div()
                        .flex()
                        .flex_col()
                        .font_family(t.mono_font.clone())
                        .text_size(t.mono_size)
                        .text_color(t.text_muted)
                        .child(div().truncate().child(hex.clone()))
                        .child(div().truncate().child(text.clone()))
                        .into_any_element(),
                    Err(e) => {
                        hint(format!("The file could not be read: {e}"), t).into_any_element()
                    }
                }
            }));

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(form)
            .children(progress)
            .child(header)
            .child(div().flex_1().min_h_0().bg(t.surface).child(list))
            .child(detail)
            .into_any_element()
    }
}
