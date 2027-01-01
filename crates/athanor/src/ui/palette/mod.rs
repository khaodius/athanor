//! The command palette, as deltos has it: a box at the top of the window that finds and runs
//! anything by typing a few letters. The shell lists the items when it opens (pages, world
//! commands, panels, markers, weathers, settings sections) and runs the one picked.
//!
//! Items are matched with [`Pattern`] on every keystroke; only the best
//! [`MAX_HITS`] are ordered, and only the visible rows are drawn.

use std::rc::Rc;

use athanor_theme::Theme;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, HighlightStyle,
    IntoElement, KeyBinding, Render, ScrollStrategy, SharedString, StyledText, Subscription,
    UniformListScrollHandle, Window, actions, div, prelude::*, px, uniform_list,
};

use crate::ui::icons::{Icon, icon};
use crate::ui::text_input::{InputEvent, TextInput};
use athanor_catalog::fuzzy::Pattern;

actions!(palette, [SelectNext, SelectPrevious]);

/// The palette's own keys. Enter and Escape come from the text field.
pub fn bind_keys(cx: &mut App) {
    let ctx = Some("Palette");
    cx.bind_keys([
        KeyBinding::new("up", SelectPrevious, ctx),
        KeyBinding::new("down", SelectNext, ctx),
    ]);
}

/// The most items listed for one query.
pub const MAX_HITS: usize = 300;
/// Rows shown before the list scrolls.
const VISIBLE_ROWS: f32 = 12.;

/// One thing the palette offers.
#[derive(Clone)]
pub struct Item {
    pub title: SharedString,
    /// A word on the right: where the item belongs.
    pub group: &'static str,
    pub icon: Icon,
}

/// The items matching `query`, best first: score, then shorter titles, then list order.
pub fn rank(items: &[Item], query: &str) -> Vec<(usize, Vec<std::ops::Range<usize>>)> {
    let pattern = Pattern::new(query.trim());
    if pattern.is_empty() {
        return (0..items.len().min(MAX_HITS)).map(|i| (i, Vec::new())).collect();
    }
    let mut hits: Vec<(i32, usize, usize, Vec<std::ops::Range<usize>>)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let m = pattern.matches(&item.title)?;
            Some((-m.score, item.title.len(), i, m.ranges(&item.title)))
        })
        .collect();
    if hits.len() > MAX_HITS {
        hits.select_nth_unstable_by_key(MAX_HITS, |h| (h.0, h.1, h.2));
        hits.truncate(MAX_HITS);
    }
    hits.sort_unstable_by_key(|h| (h.0, h.1, h.2));
    hits.into_iter().map(|h| (h.2, h.3)).collect()
}

pub enum PaletteEvent {
    /// Run the item at this index of the list the palette was given.
    Run(usize),
    Dismissed,
}

pub struct Palette {
    items: Rc<Vec<Item>>,
    hits: Rc<Vec<(usize, Vec<std::ops::Range<usize>>)>>,
    selected: usize,
    input: Entity<TextInput>,
    scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    pub fn new(items: Vec<Item>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new("Type a command, page, panel or marker…", cx));
        let subs = vec![cx.subscribe(&input, |this, _, e: &InputEvent, cx| match e {
            InputEvent::Changed => this.refilter(cx),
            InputEvent::Submit => this.run(cx),
            InputEvent::Cancel => cx.emit(PaletteEvent::Dismissed),
        })];
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        let items = Rc::new(items);
        let hits = Rc::new(rank(&items, ""));
        Self {
            items,
            hits,
            selected: 0,
            input,
            scroll: UniformListScrollHandle::new(),
            _subs: subs,
        }
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).text().to_string();
        self.hits = Rc::new(rank(&self.items, &query));
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        match self.hits.get(self.selected) {
            Some(&(item, _)) => cx.emit(PaletteEvent::Run(item)),
            None => cx.emit(PaletteEvent::Dismissed),
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let n = self.hits.len();
        if n == 0 {
            return;
        }
        self.selected = (self.selected as isize + by).rem_euclid(n as isize) as usize;
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Center);
        cx.notify();
    }
}

impl Focusable for Palette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.global::<Theme>().clone();
        let row_h = t.list_row + t.s(4.);
        let (items, hits, selected) = (self.items.clone(), self.hits.clone(), self.selected);
        let view = cx.entity().downgrade();
        let rows = hits.len();
        let list = uniform_list("palette-rows", rows, {
            let t = t.clone();
            move |range, _, _| {
                range
                    .map(|i| {
                        let (ix, ranges) = &hits[i];
                        let item = &items[*ix];
                        let active = i == selected;
                        let highlight = HighlightStyle {
                            color: Some(t.accent),
                            font_weight: Some(FontWeight::SEMIBOLD),
                            ..Default::default()
                        };
                        let title = StyledText::new(item.title.clone()).with_highlights(
                            ranges.iter().map(|r| (r.clone(), highlight)).collect::<Vec<_>>(),
                        );
                        let view = view.clone();
                        div()
                            .id(("palette-row", i))
                            .h(row_h)
                            .mx(px(6.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .rounded(t.radius_small)
                            .cursor_pointer()
                            .text_color(if active { t.text } else { t.text_muted })
                            .when(active, |el| el.bg(t.selected))
                            .when(!active, |el| el.hover(|s| s.bg(t.hover)))
                            .on_click(move |_, _, cx| {
                                view.update(cx, |p, cx| {
                                    p.selected = i;
                                    p.run(cx);
                                })
                                .ok();
                            })
                            .child(icon(item.icon).size(px(14.)).text_color(if active {
                                t.accent
                            } else {
                                t.text_faint
                            }))
                            .child(div().flex_1().min_w_0().truncate().child(title))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(t.small_size)
                                    .text_color(t.text_faint)
                                    .child(item.group),
                            )
                    })
                    .collect()
            }
        })
        .track_scroll(&self.scroll)
        .h(row_h * (rows as f32).clamp(1., VISIBLE_ROWS));
        div()
            .id("palette")
            .key_context("Palette")
            .occlude()
            .w(px(580.))
            .max_w_full()
            .flex()
            .flex_col()
            .bg(t.floating)
            .border_1()
            .border_color(t.border_strong)
            .rounded(t.radius)
            .shadow_lg()
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(-1, cx)))
            .child(
                div()
                    .p(px(8.))
                    .border_b_1()
                    .border_color(t.border)
                    .child(crate::ui::widgets::field(&self.input, &t, window, cx)),
            )
            .child(div().py(px(6.)).child(if rows == 0 {
                div()
                    .px(px(16.))
                    .py(px(8.))
                    .text_color(t.text_faint)
                    .child("Nothing matches")
                    .into_any_element()
            } else {
                list.into_any_element()
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(title: &'static str) -> Item {
        Item { title: title.into(), group: "", icon: Icon::Search }
    }

    #[test]
    fn ranks_best_first() {
        let items = [item("Show the Markers panel"), item("Go to Explorer"), item("Move tool")];
        let hits = rank(&items, "expl");
        assert_eq!(hits.first().map(|h| h.0), Some(1));
        assert_eq!(rank(&items, "").len(), 3);
        assert!(rank(&items, "zzzz").is_empty());
    }
}
