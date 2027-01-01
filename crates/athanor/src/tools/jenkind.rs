//! JenkInd: a hash, typed as hex, unsigned or signed decimal, looked up against every string
//! the game's index knows (archive, folder and file names, with and without extension, which
//! name most archetypes too) and any strings loaded from a text file, as CodeWalker does.

use std::collections::HashMap;

use athanor_crypto::hash::joaat;
use athanor_theme::Theme;
use gpui::{
    AnyElement, Context, Entity, PathPromptOptions, SharedString, Subscription, Task, Window, div,
    prelude::*, px,
};

use super::logic::{Radix, match_score, parse_hash, parse_string_lines};
use super::{IndexState, ToolsView, copy_button, on_view};
use crate::ui::form::{caption, hint, labelled};
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::widgets::{ButtonStyle, button, field, segmented, thousands};

pub(super) struct JenkInd {
    input: Entity<TextInput>,
    radix: Radix,
    /// Strings loaded from files, by hash.
    extra: HashMap<u32, Vec<String>>,
    extra_count: usize,
    /// What the last load did.
    load_note: Option<String>,
    load_task: Option<Task<()>>,
}

impl JenkInd {
    pub fn new(cx: &mut Context<ToolsView>) -> Self {
        Self {
            input: cx.new(|cx| TextInput::new("0x12345678", cx)),
            radix: Radix::Hex,
            extra: HashMap::new(),
            extra_count: 0,
            load_note: None,
            load_task: None,
        }
    }

    pub fn subscriptions(&self, cx: &mut Context<ToolsView>) -> Vec<Subscription> {
        vec![cx.subscribe(&self.input, |_, _, e: &InputEvent, cx| {
            if *e == InputEvent::Changed {
                cx.notify();
            }
        })]
    }
}

impl ToolsView {
    /// Asks for a text file of strings, one per line, and adds them, read off the main thread.
    fn load_strings(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Load strings".into()),
        });
        self.ind.load_task = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = rx.await else { return };
            let Some(path) = paths.pop() else { return };
            let read = cx
                .background_executor()
                .spawn(async move {
                    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
                    let lines = parse_string_lines(&String::from_utf8_lossy(&bytes));
                    let hashed: Vec<(u32, String)> =
                        lines.into_iter().map(|s| (joaat(s.as_bytes()), s)).collect();
                    Ok::<_, String>((hashed, path))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let ind = &mut this.ind;
                ind.load_note = Some(match read {
                    Ok((hashed, path)) => {
                        let n = hashed.len();
                        for (h, s) in hashed {
                            let v = ind.extra.entry(h).or_default();
                            if !v.contains(&s) {
                                v.push(s);
                                ind.extra_count += 1;
                            }
                        }
                        format!("{} strings read from {}", thousands(n as u64), path.display())
                    }
                    Err(e) => format!("The file could not be read: {e}"),
                });
                cx.notify();
            });
        }));
    }

    pub(super) fn render_jenkind(
        &mut self,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ind = &self.ind;
        let text = ind.input.read(cx).text().to_string();
        let view = cx.entity().downgrade();
        let radix = segmented(
            "ji-radix",
            &[("Hex", Radix::Hex), ("Unsigned", Radix::Unsigned), ("Signed", Radix::Signed)],
            ind.radix,
            on_view(view, |this, v, _| this.ind.radix = v),
            t,
        );

        let parsed = (!text.trim().is_empty()).then(|| parse_hash(&text, ind.radix));
        let game = self.game();
        let mut matches: Vec<(&str, &'static str)> = Vec::new();
        if let Some(Ok(h)) = parsed {
            if let Some(g) = &game {
                matches.extend(g.names.get(h).map(|s| (s, "Game")));
            }
            if let Some(v) = ind.extra.get(&h) {
                matches.extend(v.iter().map(|s| (s.as_str(), "Loaded")));
            }
            matches.sort_by(|a, b| match_score(b.0).total_cmp(&match_score(a.0)));
        }

        let hash_line: SharedString = match parsed {
            None => "Type a hash to look up".into(),
            Some(Err(e)) => e.into(),
            Some(Ok(h)) => format!("0x{h:08X}  ·  {h}  ·  {}", h as i32).into(),
        };
        let index_note = match &self.index {
            IndexState::Ready(_) => None,
            _ => Some(self.index_line()),
        };

        let mut list = div().flex().flex_col().gap(px(2.));
        match parsed {
            Some(Ok(_)) if matches.is_empty() => {
                list =
                    list.child(div().py(px(4.)).text_color(t.text_faint).child("[No match found]"));
            }
            Some(Ok(_)) => {
                for (i, (s, from)) in matches.iter().enumerate() {
                    list = list.child(
                        div()
                            .min_h(t.s(28.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded(t.radius_small)
                            .bg(t.base)
                            .border_1()
                            .border_color(t.border)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(t.mono_font.clone())
                                    .text_size(t.mono_size)
                                    .text_color(t.text)
                                    .truncate()
                                    .child(s.to_string()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(t.small_size)
                                    .text_color(t.text_faint)
                                    .child(*from),
                            )
                            .child(copy_button(("ji-copy", i), s.to_string(), t)),
                    );
                }
            }
            _ => {}
        }

        let failed = matches!(self.index, IndexState::Failed(_));
        let extra_line = (ind.extra_count > 0)
            .then(|| format!("{} loaded strings", thousands(ind.extra_count as u64)));
        div()
            .id("jenkind")
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .max_w(px(640.))
                    .px(px(28.))
                    .py(px(16.))
                    .flex()
                    .flex_col()
                    .child(caption("Hash", t))
                    .child(labelled("Hash", field(&ind.input, t, window, cx), t))
                    .child(labelled("Typed as", div().flex().child(radix), t))
                    .child(
                        div()
                            .py(px(4.))
                            .font_family(t.mono_font.clone())
                            .text_size(t.small_size)
                            .text_color(if matches!(parsed, Some(Err(_))) {
                                t.danger
                            } else {
                                t.text_muted
                            })
                            .child(hash_line),
                    )
                    .child(caption("Matches", t))
                    .child(list)
                    .children(index_note.map(|n| hint(n, t)))
                    .when(failed, |el| {
                        el.child(
                            div().pt(px(6.)).flex().child(
                                button("ji-retry", "Index again", ButtonStyle::Secondary, t)
                                    .on_click(cx.listener(|this, _, _, cx| this.build_index(cx))),
                            ),
                        )
                    })
                    .child(caption("Strings", t))
                    .child(hint(
                        "Add strings from a text file, one per line, to look up beside the game's \
                         own names.",
                        t,
                    ))
                    .child(
                        div().flex().items_center().gap(px(8.)).child(
                            button("ji-load", "Load strings…", ButtonStyle::Secondary, t)
                                .on_click(cx.listener(|this, _, _, cx| this.load_strings(cx))),
                        ),
                    )
                    .children(ind.load_note.clone().map(|n| hint(n, t)))
                    .children(extra_line.map(|n| hint(n, t))),
            )
            .into_any_element()
    }
}
