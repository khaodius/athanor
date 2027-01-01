//! The app's own title bar, drawn as deltos draws it: the mark, the window's title in the
//! middle, then minimize, maximize and close. The buttons and the drag area are handed to
//! Windows, which keeps snap layouts and double-click to maximize.
//!
//! Controls in the bar occlude the drag area beneath them; otherwise Windows would report the
//! whole bar as caption and a press on a button would move the window.

use athanor_theme::Theme;
use gpui::{
    AnyElement, App, IntoElement, SharedString, TitlebarOptions, Window, WindowControlArea, div,
    prelude::*, px,
};

use crate::ui::icons::{Icon, icon};

pub const HEIGHT: f32 = 34.;

fn window_buttons(window: &Window, t: &Theme) -> AnyElement {
    let maximized = window.is_maximized();
    let button = |id: &'static str, which: Icon, area: WindowControlArea, danger: bool| {
        div()
            .id(id)
            .group(id)
            .occlude()
            .flex_none()
            .w(px(44.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .when(danger, |el| el.hover(|s| s.bg(gpui::rgb(0xe81123))))
            .when(!danger, |el| el.hover(|s| s.bg(t.hover)))
            .window_control_area(area)
            .child(
                icon(which)
                    .size(px(14.))
                    .text_color(t.text_muted)
                    .group_hover(id, |s| s.text_color(if danger { gpui::white() } else { t.text })),
            )
    };
    div()
        .flex()
        .flex_none()
        .h_full()
        .child(button("win-min", Icon::Minimize, WindowControlArea::Min, false))
        .child(button(
            "win-max",
            if maximized { Icon::Restore } else { Icon::Maximize },
            WindowControlArea::Max,
            false,
        ))
        .child(button("win-close", Icon::Close, WindowControlArea::Close, true))
        .into_any_element()
}

pub fn title_bar(title: &str, right: AnyElement, window: &Window, t: &Theme) -> AnyElement {
    div()
        .id("title-bar")
        .flex_none()
        .h(px((HEIGHT * t.scale).round()))
        .w_full()
        .relative()
        .flex()
        .items_center()
        .bg(t.title_bar)
        .border_b_1()
        .border_color(t.border)
        .when_some(t.title_bar_line, |el, line| el.border_b_2().border_color(line))
        .child(
            div()
                .id("title-drag")
                .absolute()
                .inset_0()
                .window_control_area(WindowControlArea::Drag),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .pl(px(12.))
                .child(icon(Icon::Logo).size(px(15.)).text_color(t.accent))
                .child(div().text_color(t.text).text_size(t.ui_size).child("Athanor")),
        )
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(220.))
                .right(px(220.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.text_muted)
                .text_size(t.small_size)
                .child(title.to_string()),
        )
        .child(div().flex_1())
        .child(
            div()
                .id("title-right")
                .occlude()
                .flex()
                .items_center()
                .gap(px(2.))
                .pr(px(8.))
                .child(right),
        )
        .child(window_buttons(window, t))
        .into_any_element()
}

/// Whether new windows draw the app's own title bar, as the settings say.
pub fn own_bar(cx: &App) -> bool {
    crate::state::state(cx).read(cx).settings.appearance.custom_title_bar
}

/// The title bar options of a window the app opens besides the main one: the system's bar, or
/// none under the app's own when the settings ask for it.
pub fn options(title: impl Into<SharedString>, own: bool) -> TitlebarOptions {
    TitlebarOptions { title: Some(title.into()), appears_transparent: own, ..Default::default() }
}

/// The title bar of a window torn off the main one, or of a viewer: its icon and title on the
/// left, `right` beside the window buttons. The same bar as the main window's, sized for small
/// windows: nothing is centred, so a narrow panel window keeps its title and buttons.
pub fn window_bar(
    which: Icon,
    title: SharedString,
    right: AnyElement,
    window: &Window,
    t: &Theme,
) -> AnyElement {
    div()
        .id("title-bar")
        .flex_none()
        .h(px((HEIGHT * t.scale).round()))
        .w_full()
        .relative()
        .flex()
        .items_center()
        .bg(t.title_bar)
        .border_b_1()
        .border_color(t.border)
        .when_some(t.title_bar_line, |el, line| el.border_b_2().border_color(line))
        .child(
            div()
                .id("title-drag")
                .absolute()
                .inset_0()
                .window_control_area(WindowControlArea::Drag),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.))
                .pl(px(12.))
                .child(icon(which).size(px(14.)).flex_none().text_color(t.accent))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(t.text_muted)
                        .text_size(t.small_size)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(title),
                ),
        )
        .child(
            div()
                .id("title-right")
                .occlude()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.))
                .px(px(6.))
                .child(right),
        )
        .child(window_buttons(window, t))
        .into_any_element()
}

/// The bar of a window the app opens besides the main one: [`window_bar`] when the window has
/// the app's own bar, otherwise the strip under the system's bar that holds `right`.
pub fn secondary_bar(
    own: bool,
    which: Icon,
    title: SharedString,
    right: AnyElement,
    window: &Window,
    t: &Theme,
) -> AnyElement {
    if own {
        return window_bar(which, title, right, window, t);
    }
    div()
        .flex_none()
        .h(t.s(30.))
        .pl(px(12.))
        .pr(px(6.))
        .flex()
        .items_center()
        .gap(px(8.))
        .bg(t.title_bar)
        .border_b_1()
        .border_color(t.border)
        .child(icon(which).size(px(13.)).flex_none().text_color(t.accent))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(t.small_size)
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(t.text_muted)
                .child(title),
        )
        .child(right)
        .into_any_element()
}
