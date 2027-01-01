//! The vehicle viewer, after CodeWalker's VehicleForm: pick a vehicle, show it in high detail
//! or not, and play its convertible roof. Beyond CodeWalker: mod kit parts, extras, liveries
//! and paint colours by layer.

use std::sync::Arc;

use athanor_actors::vehicle::describe_kit;
use athanor_actors::{Note, Poser, VehSel, Vehicle};
use athanor_render::Animator;
use athanor_theme::{Theme, theme};
use gpui::{
    App, ClickEvent, Context, Entity, IntoElement, Render, SharedString, Subscription, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use super::env::{self, Env};
use super::stage::{HasStage, Stage, model_scene};
use super::{log_lines, matches, render_options, stepper};
use crate::explorer::viewers::toolbar;
use crate::ui::form::{caption, checkbox, hint, tabs};
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::widgets::{ButtonStyle, button, field, thousands};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Vehicles,
    Parts,
    Paint,
    Options,
    Log,
}

const TABS: [(&str, Tab); 5] = [
    ("Vehicles", Tab::Vehicles),
    ("Parts", Tab::Parts),
    ("Paint", Tab::Paint),
    ("Options", Tab::Options),
    ("Log", Tab::Log),
];

/// The paint layers, as the shaders' `matDiffuseColor` numbers them.
const LAYERS: [(usize, &str); 6] = [
    (1, "Primary"),
    (2, "Secondary"),
    (3, "Pearlescent"),
    (4, "Wheels"),
    (6, "Interior trim"),
    (7, "Dashboard"),
];

pub struct VehicleWindow {
    stage: Stage,
    env: Option<Arc<Env>>,
    _env_task: Option<Task<()>>,
    filter: Entity<TextInput>,
    shown: Vec<usize>,
    scroll: UniformListScrollHandle,
    current: Option<usize>,
    vehicle: Option<Arc<Vehicle>>,
    status: Option<(String, Option<String>)>,
    sel: VehSel,
    /// The colour combination shown, and each layer's colour table index.
    combo: Option<usize>,
    paint: [Option<usize>; 8],
    roof: bool,
    scene_notes: Vec<Note>,
    triangles: u64,
    generation: u64,
    _build: Option<Task<()>>,
    tab: Tab,
    /// The model to show first, when opened for one (the last defined of that name).
    start: Option<String>,
    _subs: Vec<Subscription>,
}

impl HasStage for VehicleWindow {
    fn stage(&mut self) -> &mut Stage {
        &mut self.stage
    }
}

impl VehicleWindow {
    /// The viewer, showing `model` first.
    pub fn with_model(model: String, cx: &mut Context<Self>) -> Self {
        let mut w = Self::new_inner(Some(model), cx);
        w.load_env(false, cx);
        w
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut w = Self::new_inner(None, cx);
        w.load_env(false, cx);
        w
    }

    fn new_inner(start: Option<String>, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| TextInput::new("Filter vehicles", cx));
        let subs = vec![cx.subscribe(&filter, |this, _, e: &InputEvent, cx| {
            if *e == InputEvent::Changed {
                this.refilter(cx);
            }
        })];
        Self {
            stage: Stage::new(cx),
            env: None,
            _env_task: None,
            filter,
            shown: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            current: None,
            vehicle: None,
            status: Some(("Reading vehicles…".into(), None)),
            sel: VehSel::default(),
            combo: None,
            paint: [None; 8],
            roof: false,
            scene_notes: Vec::new(),
            triangles: 0,
            generation: 0,
            _build: None,
            tab: Tab::Vehicles,
            start,
            _subs: subs,
        }
    }

    fn load_env(&mut self, force: bool, cx: &mut Context<Self>) {
        if !force && let Some(e) = env::current(cx) {
            self.set_env(e, cx);
            return;
        }
        self.status = Some((
            "Reading vehicles…".into(),
            Some("Opening the game and the active FiveM resources".into()),
        ));
        let task = env::build(cx);
        self._env_task = Some(cx.spawn(async move |this, cx| {
            let e = task.await;
            let _ = this.update(cx, |this, cx| {
                env::store(e.clone(), cx);
                this.set_env(e, cx);
            });
        }));
        cx.notify();
    }

    fn set_env(&mut self, e: Arc<Env>, cx: &mut Context<Self>) {
        let wanted = self.start.take();
        let list = &e.cat.tables.vehicles;
        let start = wanted
            .as_deref()
            .and_then(|m| list.iter().rposition(|(v, _)| v.model.eq_ignore_ascii_case(m)))
            .or_else(|| list.iter().position(|(v, _)| v.model.eq_ignore_ascii_case("adder")))
            .or((!list.is_empty()).then_some(0));
        if let Some(m) = wanted.filter(|_| start.is_some()) {
            self.filter.update(cx, |f, cx| f.set_text(m, cx));
        }
        self.env = Some(e);
        self.status = Some(("Pick a vehicle".into(), None));
        self.refilter(cx);
        if let Some(i) = start {
            self.select(i, cx);
        }
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let f = self.filter.read(cx).text().to_string();
        self.shown = match &self.env {
            Some(e) => e
                .cat
                .tables
                .vehicles
                .iter()
                .enumerate()
                .filter(|(_, (v, src))| {
                    matches(&v.model, &f)
                        || matches(&v.make_name, &f)
                        || matches(&v.game_name, &f)
                        || matches(src, &f)
                })
                .map(|(i, _)| i)
                .collect(),
            None => Vec::new(),
        };
        cx.notify();
    }

    fn select(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(env) = self.env.clone() else { return };
        self.current = Some(i);
        let name = env.cat.tables.vehicles.get(i).map(|(v, _)| v.model.clone()).unwrap_or_default();
        self.status = Some((format!("Loading {name}…"), None));
        self.generation += 1;
        let generation = self.generation;
        let job = cx.background_executor().spawn(async move {
            let v = Vehicle::load(&env.cat, env.fs(), i)?;
            let sel = v.default_selection();
            let scene = v.build(&env.cat, env.fs(), &sel);
            Ok::<_, String>((Arc::new(v), sel, scene))
        });
        self._build = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match r {
                    Ok((v, sel, mut scene)) => {
                        this.status = None;
                        this.sel = sel;
                        this.triangles = scene.triangles(0);
                        let s = model_scene(&mut scene);
                        this.scene_notes = scene.notes;
                        this.stage.set_scene(s, false);
                        this.roof = false;
                        this.vehicle = Some(v);
                        this.set_combo((!this.vehicle_colours().is_empty()).then_some(0));
                        this.set_animator(false);
                    }
                    Err(e) => {
                        this.vehicle = None;
                        this.status = Some(("This vehicle could not be loaded".into(), Some(e)));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn vehicle_colours(&self) -> Vec<[u8; 6]> {
        self.vehicle.as_ref().map(|v| v.colours.clone()).unwrap_or_default()
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let (Some(env), Some(v)) = (self.env.clone(), self.vehicle.clone()) else { return };
        self.generation += 1;
        let generation = self.generation;
        let sel = self.sel.clone();
        let job = cx.background_executor().spawn(async move { v.build(&env.cat, env.fs(), &sel) });
        self._build = Some(cx.spawn(async move |this, cx| {
            let mut scene = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.triangles = scene.triangles(0);
                let s = model_scene(&mut scene);
                this.scene_notes = scene.notes;
                this.stage.set_scene(s, true);
                this.set_animator(true);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_animator(&mut self, keep_time: bool) {
        let Some(v) = &self.vehicle else { return };
        let poser = Poser {
            skel: v.skel.clone(),
            clip: if self.roof { v.conv_roof.clone() } else { None },
            root_motion: false,
            hidden: v.hidden(&self.sel),
            doubled: true,
        };
        let a: Animator = Arc::new(move |t| poser.pose(t));
        self.stage.set_animator(Some(a), keep_time);
    }

    fn set_combo(&mut self, combo: Option<usize>) {
        self.combo = combo;
        let c = combo.and_then(|i| self.vehicle_colours().get(i).copied());
        self.paint = [None; 8];
        if let Some(c) = c {
            for (k, &(l, _)) in LAYERS.iter().enumerate() {
                self.paint[l] = Some(c[k] as usize);
            }
        }
        self.push_paint();
    }

    fn push_paint(&mut self) {
        let colours = self.env.as_ref().map(|e| e.cat.tables.colours.clone()).unwrap_or_default();
        let mut p = [[1.; 4]; 8];
        for (l, c) in self.paint.iter().enumerate() {
            if let Some(col) = c.and_then(|i| colours.get(i)) {
                p[l] = col.rgba();
            }
        }
        self.stage.options.paint = p;
        self.stage.push_options();
    }

    /// Changes the selection: a rebuild when parts change, else a new pose.
    fn update_sel(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut VehSel)) {
        let before = self.sel.clone();
        f(&mut self.sel);
        if self.sel == before {
            return;
        }
        let only_extras =
            VehSel { extras_off: before.extras_off.clone(), ..self.sel.clone() } == before;
        if only_extras {
            self.set_animator(true);
            cx.notify();
        } else {
            self.rebuild(cx);
        }
    }

    fn click(
        &self,
        cx: &mut Context<Self>,
        f: impl Fn(&mut VehSel) + 'static,
    ) -> Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> {
        let this = cx.entity().downgrade();
        let f = Arc::new(f);
        Box::new(move |_, _, cx| {
            let f = f.clone();
            let _ = this.update(cx, |v, cx| v.update_sel(cx, |s| f(s)));
        })
    }

    fn vehicles_tab(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(env) = self.env.clone() else {
            return hint("Reading the game and FiveM resources…", t).into_any_element();
        };
        let tt = t.clone();
        let current = self.current;
        let shown = self.shown.clone();
        let total = env.cat.tables.vehicles.len();
        let list = uniform_list(
            "veh-list",
            shown.len(),
            cx.processor(move |_this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|k| {
                        let i = *shown.get(k)?;
                        let (v, src) = env.cat.tables.vehicles.get(i)?;
                        let on = current == Some(i);
                        let sub =
                            if v.make_name.is_empty() || v.make_name.eq_ignore_ascii_case("null") {
                                format!("{}  {}", v.game_name, src)
                            } else {
                                format!("{} {}  {}", v.make_name, v.game_name, src)
                            };
                        Some(
                            div()
                                .id(("veh-row", i))
                                .h(tt.s(36.))
                                .px(px(6.))
                                .flex()
                                .flex_col()
                                .justify_center()
                                .rounded(tt.radius_small)
                                .cursor_pointer()
                                .when(on, |el| el.bg(tt.selected))
                                .when(!on, |el| el.hover(|s| s.bg(tt.hover)))
                                .child(div().truncate().text_color(tt.text).child(v.model.clone()))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(tt.small_size)
                                        .text_color(tt.text_faint)
                                        .child(sub),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| this.select(i, cx)))
                                .into_any_element(),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(field(&self.filter, t, window, cx))
            .child(hint(format!("{} of {total} vehicles", self.shown.len()), t))
            .child(list)
            .into_any_element()
    }

    fn parts_tab(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(v) = self.vehicle.clone() else {
            return hint("Pick a vehicle.", t).into_any_element();
        };
        let mut col = div().flex().flex_col().child(caption("Model", t));
        let hi = self.sel.hi;
        col = col.child(if v.has_hi {
            checkbox("veh-hi", "High detail model", hi, self.click(cx, |s| s.hi = !s.hi), t)
                .into_any_element()
        } else {
            hint(format!("{} has no high detail model ({}_hi.yft).", v.name(), v.name()), t)
                .into_any_element()
        });
        if v.conv_roof.is_some() {
            let this = cx.entity().downgrade();
            col = col.child(checkbox(
                "veh-roof",
                "Play the convertible roof",
                self.roof,
                move |_, _, cx| {
                    let _ = this.update(cx, |w, cx| {
                        w.roof = !w.roof;
                        w.set_animator(false);
                        cx.notify();
                    });
                },
                t,
            ));
        }
        if !v.extras.is_empty() {
            col = col.child(caption("Extras", t));
            for e in &v.extras {
                let n = e.number;
                let on = !self.sel.extras_off.contains(&n);
                col = col.child(checkbox(
                    ("veh-extra", n as usize),
                    format!("Extra {n}"),
                    on,
                    self.click(cx, move |s| {
                        if let Some(k) = s.extras_off.iter().position(|&x| x == n) {
                            s.extras_off.remove(k);
                        } else {
                            s.extras_off.push(n);
                        }
                    }),
                    t,
                ));
            }
        }
        col = col.child(caption("Mod kit", t));
        if v.kits.is_empty() {
            return col
                .child(hint("No mod kit: carvariations names none for this vehicle.", t))
                .into_any_element();
        }
        let nk = v.kits.len();
        let kp = self.sel.kit.map_or(0, |k| k + 1);
        let set_k = move |k: usize| {
            move |s: &mut VehSel| {
                s.kit = (k > 0).then(|| k - 1);
                s.mods.clear();
            }
        };
        let kit_text = match self.sel.kit.and_then(|k| v.kits.get(k)) {
            Some(k) => {
                if k.label.is_empty() {
                    format!("0x{:08X}", k.name)
                } else {
                    k.label.clone()
                }
            }
            None => "None".into(),
        };
        col = col.child(stepper(
            "veh-kit",
            "Kit",
            kit_text,
            (kp > 0).then(|| self.click(cx, set_k(kp - 1))),
            (kp < nk).then(|| self.click(cx, set_k(kp + 1))),
            t,
        ));
        let Some(ki) = self.sel.kit else { return col.into_any_element() };
        if let Some(k) = v.kits.get(ki) {
            col = col.child(hint(describe_kit(k), t));
        }
        for slot in v.slots(ki) {
            let kind = slot.kind;
            let mods = slot.mods.clone();
            let n = mods.len();
            let cur = self.sel.mods.iter().find(|(k, _)| *k == kind).map(|&(_, i)| i);
            let pos = cur.and_then(|i| mods.iter().position(|&m| m == i)).map_or(0, |p| p + 1);
            let m2 = mods.clone();
            let set_m = move |p: usize| {
                let m = m2.clone();
                move |s: &mut VehSel| {
                    s.mods.retain(|(k, _)| *k != kind);
                    if p > 0 {
                        s.mods.push((kind, m[p - 1]));
                    }
                }
            };
            let text = match cur.and_then(|i| v.kits[ki].mods.get(i)) {
                Some(m) => {
                    let label = if m.label.is_empty() {
                        format!("0x{:08X}", m.model)
                    } else {
                        m.label.clone()
                    };
                    format!("{pos} of {n}  {label}")
                }
                None => format!("Stock  ({n})"),
            };
            col = col.child(stepper(
                format!("veh-mod-{kind}"),
                slot.label,
                text,
                (pos > 0).then(|| self.click(cx, set_m(pos - 1))),
                (pos < n).then(|| self.click(cx, set_m(pos + 1))),
                t,
            ));
        }
        col.into_any_element()
    }

    fn paint_tab(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(v) = self.vehicle.clone() else {
            return hint("Pick a vehicle.", t).into_any_element();
        };
        let colours = self.env.as_ref().map(|e| e.cat.tables.colours.clone()).unwrap_or_default();
        let mut col = div().flex().flex_col().child(caption("Colour combination", t));
        let nc = v.colours.len();
        if nc == 0 {
            col = col.child(hint("No colour combinations in carvariations.", t));
        } else {
            let cp = self.combo.map_or(0, |c| c + 1);
            let combo = |p: usize,
                         cx: &mut Context<Self>|
             -> Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> {
                let this = cx.entity().downgrade();
                Box::new(move |_, _, cx| {
                    let _ = this.update(cx, |w, cx| {
                        w.set_combo((p > 0).then(|| p - 1));
                        cx.notify();
                    });
                })
            };
            col = col.child(stepper(
                "veh-combo",
                "Combination",
                if cp == 0 { "White".to_string() } else { format!("{cp} of {nc}") },
                (cp > 0).then(|| combo(cp - 1, cx)),
                (cp < nc).then(|| combo(cp + 1, cx)),
                t,
            ));
        }
        col = col.child(caption("Layers", t));
        let n = colours.len();
        if n == 0 {
            col = col.child(hint("No colour table (carcols) was read.", t));
        }
        for &(l, label) in &LAYERS {
            if n == 0 {
                break;
            }
            let cur = self.paint[l];
            let pos = cur.map_or(0, |c| c + 1);
            let set = |p: usize,
                       cx: &mut Context<Self>|
             -> Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> {
                let this = cx.entity().downgrade();
                Box::new(move |_, _, cx| {
                    let _ = this.update(cx, |w, cx| {
                        w.paint[l] = (p > 0).then(|| p - 1);
                        w.push_paint();
                        cx.notify();
                    });
                })
            };
            let text = match cur.and_then(|i| colours.get(i)) {
                Some(c) => format!("{}  {}", cur.unwrap_or(0), c.name),
                None => "White".into(),
            };
            let swatch = cur.and_then(|i| colours.get(i)).map(|c| {
                let [r, g, b, _] = c.rgba();
                gpui::Rgba { r, g, b, a: 1. }
            });
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_none()
                            .size(px(12.))
                            .rounded(px(2.))
                            .border_1()
                            .border_color(t.border_strong)
                            .bg(swatch.unwrap_or(gpui::Rgba { r: 1., g: 1., b: 1., a: 1. })),
                    )
                    .child(div().flex_1().min_w_0().child(stepper(
                        format!("veh-paint-{l}"),
                        label,
                        text,
                        (pos > 0).then(|| set(pos - 1, cx)),
                        (pos < n).then(|| set(pos + 1, cx)),
                        t,
                    ))),
            );
        }
        col = col.child(caption("Livery", t));
        let nl = v.liveries.len();
        if nl == 0 {
            col = col.child(hint(
                "No sign textures (name_sign_N) in the vehicle's texture dictionaries.",
                t,
            ));
        } else {
            let lp = self.sel.livery.map_or(0, |l| l + 1);
            let set_l = move |p: usize| move |s: &mut VehSel| s.livery = (p > 0).then(|| p - 1);
            let text = match self.sel.livery.and_then(|l| v.liveries.get(l)) {
                Some((name, _)) => format!("{lp} of {nl}  {name}"),
                None => "As modelled".into(),
            };
            col = col.child(stepper(
                "veh-livery",
                "Livery",
                text,
                (lp > 0).then(|| self.click(cx, set_l(lp - 1))),
                (lp < nl).then(|| self.click(cx, set_l(lp + 1))),
                t,
            ));
        }
        col.into_any_element()
    }

    fn notes(&self) -> Vec<Note> {
        let mut v = Vec::new();
        if let Some(x) = &self.vehicle {
            v.push(Note {
                warning: false,
                text: format!(
                    "{}: defined in {}; {} bones, {} extras, {} kits, {} colour combinations, {} liveries{}",
                    x.name(),
                    x.source,
                    x.skel.len(),
                    x.extras.len(),
                    x.kits.len(),
                    x.colours.len(),
                    x.liveries.len(),
                    if x.skel.len() * 2 > athanor_render::MAX_BONES {
                        "; too many bones to show mods on all of them"
                    } else {
                        ""
                    }
                ),
            });
            v.push(Note {
                warning: false,
                text: "Wheel rims (carcols wheel lists) are not shown; the model's own wheels are"
                    .into(),
            });
            v.extend(x.notes.iter().cloned());
        }
        v.extend(self.scene_notes.iter().cloned());
        if let Some(e) = &self.env {
            v.extend(e.notes());
        }
        v
    }
}

impl Render for VehicleWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let overlay = self.status.clone();
        let stage = self.stage.element(overlay, window, &t, cx);
        let body = match self.tab {
            Tab::Vehicles => self.vehicles_tab(&t, window, cx),
            Tab::Parts => self.parts_tab(&t, cx),
            Tab::Paint => self.paint_tab(&t, cx),
            Tab::Options => render_options(self, &t, cx),
            Tab::Log => log_lines(&self.notes(), &t),
        };
        let this = cx.entity().downgrade();
        let current = TABS.iter().position(|(_, x)| *x == self.tab).unwrap_or(0);
        let side = div()
            .w(t.s(360.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(t.border)
            .bg(t.surface)
            .child(tabs(
                "veh-tabs",
                &TABS.map(|(l, _)| l),
                current,
                move |i, _, cx| {
                    let _ = this.update(cx, |v, cx| {
                        v.tab = TABS[i].1;
                        cx.notify();
                    });
                },
                &t,
            ))
            .child(if self.tab == Tab::Vehicles {
                div().flex_1().min_h_0().p(px(10.)).flex().flex_col().child(body).into_any_element()
            } else {
                div()
                    .id("veh-side")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(10.))
                    .child(body)
                    .into_any_element()
            });
        let name: SharedString = self.vehicle.as_ref().map_or_else(
            || "No vehicle".into(),
            |v| {
                let i = &v.init;
                if i.game_name.is_empty() {
                    v.name().to_string().into()
                } else {
                    format!("{}  ({} {})", v.name(), i.make_name, i.game_name).into()
                }
            },
        );
        let stats = self.stage.stats();
        let warnings = self.notes().iter().filter(|n| n.warning).count();
        let bar = toolbar(&t)
            .child(div().text_color(t.text).child(name))
            .child(div().text_color(t.text_faint).child(format!(
                "{} triangles{}",
                thousands(self.triangles),
                stats.map(|s| format!(" · {}", s.adapter)).unwrap_or_default()
            )))
            .child(div().flex_1())
            .when(warnings > 0, |el| {
                let this = cx.entity().downgrade();
                el.child(
                    button("veh-warn", format!("{warnings} warnings"), ButtonStyle::Ghost, &t)
                        .text_color(t.warning)
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |v, cx| {
                                v.tab = Tab::Log;
                                cx.notify();
                            });
                        }),
                )
            })
            .child(button("veh-frame", "Frame", ButtonStyle::Ghost, &t).on_click(cx.listener(
                |this, _, _, _| this.stage.with(athanor_render::ModelViewport::reset_camera),
            )))
            .child(
                button("veh-reload", "Reload", ButtonStyle::Ghost, &t)
                    .on_click(cx.listener(|this, _, _, cx| this.load_env(true, cx))),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(div().flex_1().min_h_0().flex().child(side).child(stage))
    }
}
