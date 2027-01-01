//! The ped and vehicle viewers, after CodeWalker's PedsForm and VehicleForm: every ped and
//! vehicle of the game, its DLC packs and the active FiveM resources, shown in a window of
//! their own with their variations, and posed by animation clips.

pub mod env;
pub mod ped;
pub mod stage;
pub mod vehicle;

use athanor_actors::Note;
use athanor_theme::Theme;
use gpui::{AnyElement, App, ClickEvent, ElementId, SharedString, Window, div, prelude::*, px};

use crate::ui::form::{caption, checkbox, hint};
use crate::ui::icons::Icon;
use crate::ui::widgets::{icon_button, segmented};

/// Opens the ped viewer.
pub fn open_peds(cx: &mut App) {
    let view = cx.new(ped::PedWindow::new);
    crate::explorer::viewers::window::open(
        view.into(),
        "Ped viewer".into(),
        Icon::Cube,
        (1280., 820.),
        cx,
    );
}

/// Opens the vehicle viewer.
pub fn open_vehicles(cx: &mut App) {
    let view = cx.new(vehicle::VehicleWindow::new);
    crate::explorer::viewers::window::open(
        view.into(),
        "Vehicle viewer".into(),
        Icon::Cube,
        (1280., 820.),
        cx,
    );
}

/// Opens the vehicle viewer on one model: an addon's, picked from the FiveM page.
pub fn open_vehicle(model: String, cx: &mut App) {
    let title = format!("Vehicle viewer: {model}");
    let view = cx.new(|cx| vehicle::VehicleWindow::with_model(model, cx));
    crate::explorer::viewers::window::open(
        view.into(),
        title.into(),
        Icon::Cube,
        (1280., 820.),
        cx,
    );
}

type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// A label, a value and buttons to step it back and forth.
pub(crate) fn stepper(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    prev: Option<Click>,
    next: Option<Click>,
    t: &Theme,
) -> AnyElement {
    let id: SharedString = id.into();
    let arrow = |k: &'static str, which: Icon, f: Option<Click>| {
        let b = icon_button(ElementId::Name(format!("{id}-{k}").into()), which, t);
        match f {
            Some(f) => b.on_click(f).into_any_element(),
            None => b.opacity(0.35).into_any_element(),
        }
    };
    div()
        .min_h(t.s(28.))
        .flex()
        .items_center()
        .gap(px(4.))
        .child(
            div().flex_none().w(t.s(92.)).text_color(t.text_muted).truncate().child(label.into()),
        )
        .child(arrow("prev", Icon::ChevronLeft, prev))
        .child(div().flex_1().min_w_0().truncate().text_color(t.text).child(value.into()))
        .child(arrow("next", Icon::ChevronRight, next))
        .into_any_element()
}

/// The notes as log lines, warnings first marked.
pub(crate) fn log_lines(notes: &[Note], t: &Theme) -> AnyElement {
    let mut col = div().flex().flex_col().gap(px(4.));
    if notes.is_empty() {
        return hint("Nothing to report.", t).into_any_element();
    }
    for n in notes {
        col = col.child(
            div()
                .flex()
                .gap(px(6.))
                .text_size(t.small_size)
                .child(
                    div()
                        .flex_none()
                        .w(px(52.))
                        .text_color(if n.warning { t.warning } else { t.text_faint })
                        .child(if n.warning { "Warning" } else { "Info" }),
                )
                .child(div().flex_1().min_w_0().text_color(t.text).child(n.text.clone())),
        );
    }
    col.into_any_element()
}

/// The render options both viewers share: detail level, textures, wireframe, grid, turntable.
pub(crate) fn render_options<V: stage::HasStage>(
    v: &mut V,
    t: &Theme,
    cx: &mut gpui::Context<V>,
) -> AnyElement {
    let o = v.stage().options.clone();
    let set = |f: fn(&mut athanor_render::ModelOptions)| {
        let this = cx.entity().downgrade();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |v, cx| {
                let s = v.stage();
                f(&mut s.options);
                s.push_options();
                cx.notify();
            });
        }
    };
    let this = cx.entity().downgrade();
    div()
        .flex()
        .flex_col()
        .child(caption("Level of detail", t))
        .child(segmented(
            "actor-lod",
            &[("High", 0u8), ("Medium", 1), ("Low", 2), ("Very low", 3)],
            o.lod,
            move |l, _, cx| {
                let _ = this.update(cx, |v, cx| {
                    let s = v.stage();
                    s.options.lod = l;
                    s.push_options();
                    cx.notify();
                });
            },
            t,
        ))
        .child(caption("Render", t))
        .child(checkbox("actor-tex", "Textures", o.textures, set(|o| o.textures = !o.textures), t))
        .child(checkbox(
            "actor-wire",
            "Wireframe",
            o.wireframe,
            set(|o| o.wireframe = !o.wireframe),
            t,
        ))
        .child(checkbox("actor-grid", "Grid", o.grid, set(|o| o.grid = !o.grid), t))
        .child(checkbox("actor-spin", "Turntable", o.spin, set(|o| o.spin = !o.spin), t))
        .child(caption("Controls", t))
        .child(hint(
            "Left drag turns, right or middle drag pans, the wheel zooms, F frames the model.",
            t,
        ))
        .into_any_element()
}

/// Whether `name` matches every word of `filter`.
pub(crate) fn matches(name: &str, filter: &str) -> bool {
    filter.split_whitespace().all(|w| name.to_ascii_lowercase().contains(&w.to_ascii_lowercase()))
}
