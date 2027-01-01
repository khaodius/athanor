//! A page of the main window opened in a window of its own, as deltos tears off its panels:
//! the explorer, the project window or the settings. Its Dock button, or closing it, puts the
//! page back in the main window.

use std::rc::Rc;

use athanor_theme::Theme;
use gpui::{
    AnyView, AnyWindowHandle, App, Bounds, Context, IntoElement, Pixels, Point, Render,
    SharedString, Window, WindowBounds, WindowOptions, div, point, prelude::*, px, size,
};

use crate::ui::icons::Icon;
use crate::ui::title_bar;
use crate::ui::widgets::{ButtonStyle, Tooltip, button};

type Dock = Rc<dyn Fn(&mut App)>;

pub struct PageWindow {
    view: AnyView,
    title: SharedString,
    which: Icon,
    on_dock: Dock,
    /// Draws the app's own title bar, as the main window does.
    own_bar: bool,
}

impl PageWindow {
    /// Opens `view` in a new window at the screen point `at`, or centered. `on_dock` runs when
    /// the window is docked or closed.
    pub fn open(
        view: AnyView,
        title: SharedString,
        which: Icon,
        at: Option<Point<Pixels>>,
        on_dock: impl Fn(&mut App) + 'static,
        cx: &mut App,
    ) -> Option<AnyWindowHandle> {
        let (w, h) = (1000.0, 680.0);
        let bounds = match at {
            Some(p) => Bounds { origin: p - point(px(w / 2.), px(14.)), size: size(px(w), px(h)) },
            None => Bounds::centered(None, size(px(w), px(h)), cx),
        };
        let own_bar = title_bar::own_bar(cx);
        let options = WindowOptions {
            titlebar: Some(title_bar::options(format!("{title} - Athanor"), own_bar)),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(360.), px(240.))),
            app_id: Some("athanor".into()),
            focus: true,
            show: true,
            ..Default::default()
        };
        let on_dock: Dock = Rc::new(on_dock);
        cx.open_window(options, move |window, cx| {
            let closing = on_dock.clone();
            window.on_window_should_close(cx, move |_, cx| {
                closing(cx);
                true
            });
            cx.new(|_| PageWindow { view, title, which, on_dock, own_bar })
        })
        .ok()
        .map(Into::into)
    }
}

impl Render for PageWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.global::<Theme>().clone();
        let dock = self.on_dock.clone();
        let dock_button = button("dock", "Dock", ButtonStyle::Ghost, &t)
            .h(t.s(22.))
            .px(px(8.))
            .tooltip(|_, cx| Tooltip::view("Put back in the main window", cx))
            .on_click(move |_, window, cx| {
                dock(cx);
                window.remove_window();
            })
            .into_any_element();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.base)
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .text_size(t.ui_size)
            .child(title_bar::secondary_bar(
                self.own_bar,
                self.which,
                self.title.clone(),
                dock_button,
                window,
                &t,
            ))
            .child(div().flex_1().min_h_0().child(self.view.clone()))
    }
}
