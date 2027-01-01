//! Compact controls for tool panels, where the settings screen's wide rows do not fit: check
//! boxes, drop-down pickers, tab strips and labelled lines.

use athanor_theme::{TabStyle, Theme};
use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, FontWeight, SharedString, Stateful, Window, div,
    prelude::*, px,
};

use crate::ui::icons::{Icon, icon};

/// A check box with its label; the whole line toggles.
pub fn checkbox(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    t: &Theme,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .h(t.s(24.))
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .text_size(t.ui_size)
        .text_color(t.text)
        .child(
            div()
                .flex_none()
                .size(t.s(14.))
                .rounded(px(3.))
                .border_1()
                .flex()
                .items_center()
                .justify_center()
                .when(on, |el| el.bg(t.accent).border_color(t.accent))
                .when(!on, |el| el.bg(t.input).border_color(t.border_strong))
                .when(on, |el| {
                    el.child(icon(Icon::Check).size(t.s(10.)).text_color(t.accent_text))
                }),
        )
        .child(div().min_w_0().truncate().child(label.into()))
        .on_click(on_click)
}

/// The face of a drop-down: the current value and a chevron. The owner opens a
/// [`crate::ui::widgets::menu`] below it on click.
pub fn select(
    id: impl Into<ElementId>,
    shown: impl Into<SharedString>,
    t: &Theme,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .relative()
        .w_full()
        .min_w(px(80.))
        .h(t.s(26.))
        .px(px(8.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .rounded(t.radius_small)
        .bg(t.input)
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .text_size(t.ui_size)
        .text_color(t.text)
        .hover(|s| s.border_color(t.accent))
        .child(div().min_w_0().truncate().child(shown.into()))
        .child(icon(Icon::ChevronDown).size(px(12.)).text_color(t.text_faint))
}

/// A label on the left and a control filling the rest.
pub fn labelled(label: impl Into<SharedString>, control: impl IntoElement, t: &Theme) -> Div {
    div()
        .min_h(t.s(30.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .flex_none()
                .w(t.s(96.))
                .text_size(t.ui_size)
                .text_color(t.text_muted)
                .truncate()
                .child(label.into()),
        )
        .child(div().flex_1().min_w_0().child(control))
}

/// A small heading over a group of controls.
pub fn caption(text: &'static str, t: &Theme) -> Div {
    div()
        .pt(px(10.))
        .pb(px(4.))
        .text_size(t.small_size)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text_faint)
        .child(t.header_text(text))
}

/// A note in the faint color, wrapping.
pub fn hint(text: impl Into<SharedString>, t: &Theme) -> Div {
    div().py(px(4.)).text_size(t.small_size).text_color(t.text_faint).child(text.into())
}

/// A tab strip drawn in the theme's tab style. `on_pick` gets the tab's index.
pub fn tabs(
    id: &'static str,
    labels: &[&'static str],
    current: usize,
    on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
    t: &Theme,
) -> Div {
    let on_pick = std::rc::Rc::new(on_pick);
    let mut strip =
        div().flex_none().flex().items_end().gap(px(2.)).border_b_1().border_color(t.border);
    if t.tab_style == TabStyle::Pill {
        strip = strip.p(px(3.)).gap(px(3.)).items_center();
    }
    for (ix, label) in labels.iter().copied().enumerate() {
        let active = ix == current;
        let pick = on_pick.clone();
        let tab = div()
            .id(ElementId::NamedInteger(id.into(), ix as u64))
            .px(px(10.))
            .h(t.s(28.))
            .flex()
            .items_center()
            .text_size(t.ui_size)
            .cursor_pointer()
            .on_click(move |_, window, cx| pick(ix, window, cx))
            .child(label);
        let tab = match t.tab_style {
            TabStyle::Pill => tab
                .h(t.s(24.))
                .rounded(t.radius_small)
                .when(active, |el| el.bg(t.selected).text_color(t.text))
                .when(!active, |el| {
                    el.text_color(t.text_muted).hover(|s| s.bg(t.hover).text_color(t.text))
                }),
            TabStyle::Card => tab
                .rounded_t(t.radius_small)
                .border_1()
                .when(active, |el| {
                    el.bg(t.surface).border_color(t.border).text_color(t.text).mb(px(-1.))
                })
                .when(!active, |el| {
                    el.border_color(gpui::transparent_black())
                        .text_color(t.text_muted)
                        .hover(|s| s.text_color(t.text))
                }),
            _ => tab
                .border_b_2()
                .when(active, |el| el.border_color(t.accent).text_color(t.text))
                .when(!active, |el| {
                    el.border_color(gpui::transparent_black())
                        .text_color(t.text_muted)
                        .hover(|s| s.text_color(t.text))
                }),
        };
        strip = strip.child(tab);
    }
    strip
}

/// A toolbar button: an icon, optionally pressed, optionally with a chevron for its menu.
pub fn tool(
    id: impl Into<ElementId>,
    which: Icon,
    pressed: bool,
    chevron: bool,
    enabled: bool,
    t: &Theme,
) -> Stateful<Div> {
    // An svg takes no color from its parent, so each icon is tinted itself.
    let color = if !enabled {
        t.text_faint
    } else if pressed {
        t.accent
    } else {
        t.text_muted
    };
    div()
        .id(id.into())
        .flex_none()
        .h(t.s(26.))
        .px(px(5.))
        .flex()
        .items_center()
        .gap(px(2.))
        .rounded(t.radius_small)
        .group("tool")
        .when(pressed, |el| el.bg(t.selected))
        .when(!enabled, |el| el.opacity(0.5))
        .when(enabled, |el| el.cursor_pointer().hover(|s| s.bg(t.hover)))
        .child(tinted(icon(which).size(t.s(15.)), color, enabled && !pressed, t))
        .when(chevron, |el| {
            el.child(tinted(icon(Icon::ChevronDown).size(t.s(9.)), color, enabled && !pressed, t))
        })
}

/// An icon in `color`, brightening when its tool is hovered.
fn tinted(svg: gpui::Svg, color: gpui::Hsla, hover: bool, t: &Theme) -> gpui::Svg {
    let bright = t.text;
    svg.text_color(color).when(hover, |s| s.group_hover("tool", |s| s.text_color(bright)))
}

/// A thin upright line between toolbar groups.
pub fn tool_separator(t: &Theme) -> Div {
    div().flex_none().w(px(1.)).h(t.s(16.)).mx(px(4.)).bg(t.border)
}

/// A key and value on one line, the value selectable in the mono font.
pub fn info_line(
    key: impl Into<SharedString>,
    value: impl Into<SharedString>,
    t: &Theme,
) -> AnyElement {
    div()
        .flex()
        .gap(px(8.))
        .py(px(2.))
        .text_size(t.small_size)
        .child(div().flex_none().w(t.s(96.)).text_color(t.text_faint).child(key.into()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(t.mono_font.clone())
                .text_color(t.text)
                .whitespace_normal()
                .child(value.into()),
        )
        .into_any_element()
}
