//! A viewer in a window of its own, as CodeWalker opens its model and texture forms from the
//! explorer: the explorer stays usable beside it, and any number can be open at once.

use std::sync::Arc;

use athanor_theme::Theme;
use gpui::{
    AnyView, AnyWindowHandle, App, AppContext, Bounds, Context, IntoElement, Render, SharedString,
    Window, WindowBounds, WindowOptions, div, prelude::*, px, size,
};

use super::Source;
use super::model_window::{ModelWindow, Origin};
use super::textures::TexturesView;
use crate::explorer::index::Index;
use crate::ui::icons::Icon;
use crate::ui::title_bar;

struct ViewerWindow {
    view: AnyView,
    title: SharedString,
    which: Icon,
    own_bar: bool,
}

/// Opens `view` in a new window of `w` x `h`, centred.
pub fn open(
    view: AnyView,
    title: SharedString,
    which: Icon,
    (w, h): (f32, f32),
    cx: &mut App,
) -> Option<AnyWindowHandle> {
    let own_bar = title_bar::own_bar(cx);
    let options = WindowOptions {
        titlebar: Some(title_bar::options(format!("{title} - Athanor"), own_bar)),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(w), px(h)), cx))),
        window_min_size: Some(size(px(480.), px(320.))),
        app_id: Some("athanor".into()),
        focus: true,
        show: true,
        ..Default::default()
    };
    cx.open_window(options, move |_, cx| cx.new(|_| ViewerWindow { view, title, which, own_bar }))
        .ok()
        .map(Into::into)
}

impl Render for ViewerWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.global::<Theme>().clone();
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
                div().into_any_element(),
                window,
                &t,
            ))
            .child(div().flex_1().min_h_0().child(self.view.clone()))
    }
}

/// Whether the explorer opens this extension in a viewer window.
pub fn opens(ext: &[u8]) -> bool {
    matches!(ext, b"ytd" | b"ydr" | b"ydd" | b"yft")
}

/// Opens a file already read: textures for a `.ytd`, the model viewer for a drawable.
pub fn open_source(s: Arc<Source>, origin: Option<Origin>, cx: &mut App) {
    let title: SharedString = format!("{}.{}", s.stem, s.ext).into();
    match s.ext.as_str() {
        "ytd" => open_textures(s, cx),
        "ydr" | "ydd" | "yft" => {
            let v = cx.new(|cx| ModelWindow::new(s, origin, cx));
            open(v.into(), title, Icon::Cube, (1280., 800.), cx);
        }
        _ => {}
    }
}

/// Opens the textures of a file in a window.
pub fn open_textures(s: Arc<Source>, cx: &mut App) {
    let title: SharedString = format!("{}.{} textures", s.stem, s.ext).into();
    let v = cx.new(|cx| {
        let mut v = TexturesView::new(cx);
        v.set_windowed();
        v.load(s, cx);
        v
    });
    open(v.into(), title, Icon::Grid, (1100., 720.), cx);
}

/// Reads explorer entry `node` off the main thread and opens it in its viewer.
pub fn open_node(ix: Arc<Index>, node: u32, cx: &mut App) {
    let reader = ix.clone();
    cx.spawn(async move |cx| {
        let data = cx.background_executor().spawn(async move { reader.read(node, false) }).await;
        let Ok(data) = data else { return };
        cx.update(|cx| {
            let s = Arc::new(Source::new(&ix, node, Arc::new(data)));
            open_source(s, Some(Origin { index: ix, node }), cx);
        });
    })
    .detach();
}
