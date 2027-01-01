//! JenkGen: the hash of typed text, as unsigned and signed decimal and as hex, live as it is
//! typed. As CodeWalker, the text is read as UTF-8 or ASCII; lowercasing first, as the game does
//! for names, is a choice of its own.

use athanor_theme::Theme;
use gpui::{AnyElement, Context, Entity, Subscription, Window, div, prelude::*, px};

use super::logic::{Encoding, hash_forms, hash_text};
use super::{ToolsView, on_view, value_row};
use crate::ui::form::{caption, hint, labelled};
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::widgets::{field, segmented};

pub(super) struct JenkGen {
    input: Entity<TextInput>,
    encoding: Encoding,
    lower: bool,
}

impl JenkGen {
    pub fn new(cx: &mut Context<ToolsView>) -> Self {
        Self {
            input: cx.new(|cx| TextInput::new("Text to hash", cx)),
            encoding: Encoding::Utf8,
            lower: false,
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
    pub(super) fn render_jenkgen(
        &mut self,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let g = &self.hashgen;
        let text = g.input.read(cx).text().to_string();
        let h = hash_text(&text, g.encoding, g.lower);
        let (unsigned, signed, hex) = hash_forms(h);
        let view = cx.entity().downgrade();
        let encoding = segmented(
            "jg-enc",
            &[("UTF-8", Encoding::Utf8), ("ASCII", Encoding::Ascii)],
            g.encoding,
            on_view(view.clone(), |this, v, _| this.hashgen.encoding = v),
            t,
        );
        let case = segmented(
            "jg-case",
            &[("As typed", false), ("Lowercase", true)],
            g.lower,
            on_view(view, |this, v, _| this.hashgen.lower = v),
            t,
        );
        div()
            .id("jenkgen")
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .max_w(px(640.))
                    .px(px(28.))
                    .py(px(16.))
                    .flex()
                    .flex_col()
                    .child(caption("Input", t))
                    .child(labelled("Text", field(&g.input, t, window, cx), t))
                    .child(labelled("Encoding", div().flex().child(encoding), t))
                    .child(labelled("Case", div().flex().child(case), t))
                    .child(hint("Most names in the game's data are hashed lowercase.", t))
                    .child(caption("Hash", t))
                    .child(value_row("jg-unsigned", "Unsigned", unsigned, t))
                    .child(value_row("jg-signed", "Signed", signed, t))
                    .child(value_row("jg-hex", "Hex", hex, t)),
            )
            .into_any_element()
    }
}
