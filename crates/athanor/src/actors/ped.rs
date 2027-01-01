//! The ped viewer, after CodeWalker's PedsForm: pick a ped, then each component's drawable,
//! alternate and texture, its props, and an animation clip from any clip dictionary, played on
//! the ped's skeleton with or without root motion.

use std::sync::Arc;

use athanor_actors::ped::{PROP_GROUP, anchor_label, clip_list, load_clip};
use athanor_actors::{Note, Ped, PedSel, Poser};
use athanor_formats::anim::{BoneClip, ClipInfo};
use athanor_formats::pedvar::{ANCHORS, COMPONENT_LABELS};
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
use crate::ui::widgets::{ButtonStyle, button, field, segmented, thousands};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Peds,
    Components,
    Props,
    Animation,
    Options,
    Log,
}

const TABS: [(&str, Tab); 6] = [
    ("Peds", Tab::Peds),
    ("Components", Tab::Components),
    ("Props", Tab::Props),
    ("Animation", Tab::Animation),
    ("Options", Tab::Options),
    ("Log", Tab::Log),
];

pub struct PedWindow {
    stage: Stage,
    env: Option<Arc<Env>>,
    _env_task: Option<Task<()>>,
    filter: Entity<TextInput>,
    shown: Vec<usize>,
    scroll: UniformListScrollHandle,
    current: Option<usize>,
    ped: Option<Arc<Ped>>,
    /// Loading or failure text over the stage.
    status: Option<(String, Option<String>)>,
    sel: PedSel,
    scene_notes: Vec<Note>,
    triangles: u64,
    generation: u64,
    _build: Option<Task<()>>,
    tab: Tab,
    dict_input: Entity<TextInput>,
    dict_matches: Vec<usize>,
    dict_scroll: UniformListScrollHandle,
    dict: Option<String>,
    clips: Result<Vec<ClipInfo>, String>,
    clip_scroll: UniformListScrollHandle,
    clip: Option<u32>,
    clip_obj: Option<Arc<BoneClip>>,
    clip_error: Option<String>,
    root_motion: bool,
    _clip_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl HasStage for PedWindow {
    fn stage(&mut self) -> &mut Stage {
        &mut self.stage
    }
}

impl PedWindow {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| TextInput::new("Filter peds", cx));
        let dict_input = cx.new(|cx| TextInput::new("Clip dictionary", cx));
        let subs = vec![
            cx.subscribe(&filter, |this, _, e: &InputEvent, cx| {
                if *e == InputEvent::Changed {
                    this.refilter(cx);
                }
            }),
            cx.subscribe(&dict_input, |this, _, e: &InputEvent, cx| match e {
                InputEvent::Changed => this.refilter_dicts(cx),
                InputEvent::Submit => {
                    let d = this.dict_input.read(cx).text().trim().to_string();
                    if !d.is_empty() {
                        this.pick_dict(d, None, cx);
                    }
                }
                InputEvent::Cancel => {}
            }),
        ];
        let mut w = Self {
            stage: Stage::new(cx),
            env: None,
            _env_task: None,
            filter,
            shown: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            current: None,
            ped: None,
            status: Some(("Reading peds…".into(), None)),
            sel: PedSel::default(),
            scene_notes: Vec::new(),
            triangles: 0,
            generation: 0,
            _build: None,
            tab: Tab::Peds,
            dict_input,
            dict_matches: Vec::new(),
            dict_scroll: UniformListScrollHandle::new(),
            dict: None,
            clips: Ok(Vec::new()),
            clip_scroll: UniformListScrollHandle::new(),
            clip: None,
            clip_obj: None,
            clip_error: None,
            root_motion: false,
            _clip_task: None,
            _subs: subs,
        };
        w.load_env(false, cx);
        w
    }

    fn load_env(&mut self, force: bool, cx: &mut Context<Self>) {
        if !force && let Some(e) = env::current(cx) {
            self.set_env(e, cx);
            return;
        }
        self.status = Some((
            "Reading peds…".into(),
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
        self.env = Some(e);
        self.status = Some(("Pick a ped".into(), None));
        self.refilter(cx);
        self.refilter_dicts(cx);
        // CodeWalker opens on its first ped; a player model is a better start.
        if let Some(env) = &self.env {
            let start = env
                .cat
                .tables
                .peds
                .iter()
                .position(|(p, _)| p.name.eq_ignore_ascii_case("mp_m_freemode_01"))
                .or((!env.cat.tables.peds.is_empty()).then_some(0));
            if let Some(i) = start {
                self.select(i, cx);
            }
        }
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let f = self.filter.read(cx).text().to_string();
        self.shown = match &self.env {
            Some(e) => e
                .cat
                .tables
                .peds
                .iter()
                .enumerate()
                .filter(|(_, (p, src))| matches(&p.name, &f) || matches(src, &f))
                .map(|(i, _)| i)
                .collect(),
            None => Vec::new(),
        };
        cx.notify();
    }

    fn refilter_dicts(&mut self, cx: &mut Context<Self>) {
        let f = self.dict_input.read(cx).text().to_string();
        self.dict_matches = match &self.env {
            Some(e) => e
                .cat
                .clip_dicts
                .iter()
                .enumerate()
                .filter(|(_, d)| matches(d, &f))
                .map(|(i, _)| i)
                .collect(),
            None => Vec::new(),
        };
        cx.notify();
    }

    /// Loads ped `i` with its default components and clip.
    fn select(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(env) = self.env.clone() else { return };
        self.current = Some(i);
        let name = env.cat.tables.peds.get(i).map(|(p, _)| p.name.clone()).unwrap_or_default();
        self.status = Some((format!("Loading {name}…"), None));
        self.generation += 1;
        let generation = self.generation;
        let job = cx.background_executor().spawn(async move {
            let ped = Ped::load(&env.cat, env.fs(), i)?;
            let sel = ped.default_selection();
            let scene = ped.build(&env.cat, env.fs(), &sel);
            Ok::<_, String>((Arc::new(ped), sel, scene))
        });
        self._build = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match r {
                    Ok((ped, sel, mut scene)) => {
                        this.status = None;
                        this.sel = sel;
                        this.triangles = scene.triangles(0);
                        let s = model_scene(&mut scene);
                        this.scene_notes = scene.notes;
                        this.stage.options.hidden =
                            vec![false; PROP_GROUP as usize + ANCHORS.len()];
                        this.stage.set_scene(s, false);
                        let dict = ped.clip_dictionary().to_string();
                        this.ped = Some(ped);
                        this.clip_obj = None;
                        this.set_animator(false);
                        if !dict.is_empty() && !dict.eq_ignore_ascii_case("null") {
                            this.dict_input.update(cx, |i, cx| i.set_text(dict.clone(), cx));
                            this.pick_dict(
                                dict,
                                Some(athanor_crypto::hash::joaat_lower(b"idle")),
                                cx,
                            );
                        }
                    }
                    Err(e) => {
                        this.ped = None;
                        this.status = Some(("This ped could not be loaded".into(), Some(e)));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Builds the scene again for the current selection, keeping the camera.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let (Some(env), Some(ped)) = (self.env.clone(), self.ped.clone()) else { return };
        self.generation += 1;
        let generation = self.generation;
        let sel = self.sel.clone();
        let job =
            cx.background_executor().spawn(async move { ped.build(&env.cat, env.fs(), &sel) });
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
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_animator(&mut self, keep_time: bool) {
        let Some(ped) = &self.ped else { return };
        let poser = Poser {
            skel: ped.skel.clone(),
            clip: self.clip_obj.clone(),
            root_motion: self.root_motion,
            hidden: Vec::new(),
            doubled: false,
        };
        let a: Animator = Arc::new(move |t| poser.pose(t));
        self.stage.set_animator(Some(a), keep_time);
    }

    /// Lists dictionary `dict`'s clips and plays `clip` (by hash) when given.
    fn pick_dict(&mut self, dict: String, clip: Option<u32>, cx: &mut Context<Self>) {
        let Some(env) = self.env.clone() else { return };
        self.dict = Some(dict.clone());
        self.clips = Ok(Vec::new());
        let d = dict.clone();
        let job = cx.background_executor().spawn(async move {
            let list = clip_list(&env.cat, env.fs(), &d)?;
            let first = clip.filter(|h| list.iter().any(|c| c.hash == *h));
            let decoded = first.map(|h| load_clip(&env.cat, env.fs(), &d, h));
            Ok::<_, String>((list, first, decoded))
        });
        self._clip_task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.dict.as_deref() != Some(dict.as_str()) {
                    return;
                }
                match r {
                    Ok((list, first, decoded)) => {
                        this.clips = Ok(list);
                        if let (Some(h), Some(d)) = (first, decoded) {
                            this.apply_clip(h, d);
                        }
                    }
                    Err(e) => this.clips = Err(e),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_clip(&mut self, hash: u32, r: Result<BoneClip, String>) {
        self.clip = Some(hash);
        match r {
            Ok(c) => {
                self.clip_obj = Some(Arc::new(c));
                self.clip_error = None;
            }
            Err(e) => {
                self.clip_obj = None;
                self.clip_error = Some(e);
            }
        }
        self.set_animator(false);
    }

    fn pick_clip(&mut self, hash: u32, cx: &mut Context<Self>) {
        let (Some(env), Some(dict)) = (self.env.clone(), self.dict.clone()) else { return };
        self.clip = Some(hash);
        let job = cx
            .background_executor()
            .spawn(async move { load_clip(&env.cat, env.fs(), &dict, hash) });
        self._clip_task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.clip == Some(hash) {
                    this.apply_clip(hash, r);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn update_sel(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut PedSel)) {
        let before = self.sel.clone();
        f(&mut self.sel);
        if self.sel != before {
            self.rebuild(cx);
        }
    }

    fn click(
        &self,
        cx: &mut Context<Self>,
        f: impl Fn(&mut PedSel) + 'static,
    ) -> Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> {
        let this = cx.entity().downgrade();
        let f = Arc::new(f);
        Box::new(move |_, _, cx| {
            let f = f.clone();
            let _ = this.update(cx, |v, cx| v.update_sel(cx, |s| f(s)));
        })
    }

    fn peds_tab(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(env) = self.env.clone() else {
            return hint("Reading the game and FiveM resources…", t).into_any_element();
        };
        let tt = t.clone();
        let current = self.current;
        let shown = self.shown.clone();
        let list = uniform_list(
            "ped-list",
            shown.len(),
            cx.processor(move |_this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|k| {
                        let i = *shown.get(k)?;
                        let (p, src) = env.cat.tables.peds.get(i)?;
                        let on = current == Some(i);
                        Some(
                            div()
                                .id(("ped-row", i))
                                .h(tt.s(36.))
                                .px(px(6.))
                                .flex()
                                .flex_col()
                                .justify_center()
                                .rounded(tt.radius_small)
                                .cursor_pointer()
                                .when(on, |el| el.bg(tt.selected))
                                .when(!on, |el| el.hover(|s| s.bg(tt.hover)))
                                .child(div().truncate().text_color(tt.text).child(p.name.clone()))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(tt.small_size)
                                        .text_color(tt.text_faint)
                                        .child(src.clone()),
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
            .child(hint(
                format!(
                    "{} of {} peds",
                    self.shown.len(),
                    self.env.as_ref().map_or(0, |e| e.cat.tables.peds.len())
                ),
                t,
            ))
            .child(list)
            .into_any_element()
    }

    fn components_tab(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(ped) = self.ped.clone() else {
            return hint("Pick a ped.", t).into_any_element();
        };
        let Some(info) = &ped.info else {
            return hint(
                "This ped has no variation file, so every drawable of its dictionary is shown. See the log.",
                t,
            )
            .into_any_element();
        };
        let mut col = div().flex().flex_col();
        for (c, comp) in info.components.iter().enumerate() {
            let n = comp.drawables.len();
            if n == 0 {
                continue;
            }
            let cur = self.sel.comps[c];
            col = col.child(caption(COMPONENT_LABELS[c], t));
            // Drawable: off, then each.
            let pos = cur.map_or(0, |s| s.drawable + 1);
            let set_d = move |p: usize| {
                move |s: &mut PedSel| {
                    s.comps[c] = (p > 0).then(|| athanor_actors::CompSel {
                        drawable: p - 1,
                        alt: 0,
                        texture: 0,
                    });
                }
            };
            let value = match cur {
                Some(s) => {
                    let d = &comp.drawables[s.drawable];
                    format!("{} of {n}  {}", s.drawable + 1, d.name(c, s.alt))
                }
                None => format!("Off  ({n} drawables)"),
            };
            col = col.child(stepper(
                format!("ped-c{c}-d"),
                "Drawable",
                value,
                (pos > 0).then(|| self.click(cx, set_d(pos - 1))),
                (pos < n).then(|| self.click(cx, set_d(pos + 1))),
                t,
            ));
            let Some(s) = cur else { continue };
            let d = &comp.drawables[s.drawable];
            if d.alternatives > 0 {
                let alts = d.alternatives;
                let set_a = move |a: u8| {
                    move |x: &mut PedSel| {
                        if let Some(cs) = &mut x.comps[c] {
                            cs.alt = a;
                        }
                    }
                };
                col = col.child(stepper(
                    format!("ped-c{c}-a"),
                    "Alternate",
                    if s.alt == 0 { "Base".to_string() } else { format!("{} of {alts}", s.alt) },
                    (s.alt > 0).then(|| self.click(cx, set_a(s.alt - 1))),
                    (s.alt < alts).then(|| self.click(cx, set_a(s.alt + 1))),
                    t,
                ));
            }
            let nt = d.textures.len().max(1);
            let set_t = move |k: usize| {
                move |x: &mut PedSel| {
                    if let Some(cs) = &mut x.comps[c] {
                        cs.texture = k;
                    }
                }
            };
            col = col.child(stepper(
                format!("ped-c{c}-t"),
                "Texture",
                format!("{} of {nt}  {}", s.texture + 1, d.texture_name(c, s.texture)),
                (s.texture > 0).then(|| self.click(cx, set_t(s.texture - 1))),
                (s.texture + 1 < nt).then(|| self.click(cx, set_t(s.texture + 1))),
                t,
            ));
            if d.cloth {
                col = col.child(hint("Has cloth, shown in its rest shape.", t));
            }
        }
        let def = ped.default_selection();
        let this = cx.entity().downgrade();
        col = col.child(div().pt(px(10.)).flex().gap(px(6.)).child(
            button("ped-defaults", "Default components", ButtonStyle::Secondary, t).on_click(
                move |_, _, cx| {
                    let def = def.clone();
                    let _ = this.update(cx, |v, cx| v.update_sel(cx, |s| *s = def));
                },
            ),
        ));
        col.into_any_element()
    }

    fn props_tab(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(ped) = self.ped.clone() else {
            return hint("Pick a ped.", t).into_any_element();
        };
        let Some(info) = &ped.info else {
            return hint("This ped has no variation file.", t).into_any_element();
        };
        if info.props.is_empty() {
            return hint("This ped has no props.", t).into_any_element();
        }
        let mut col = div().flex().flex_col();
        for a in 0..ANCHORS.len() {
            let list: Vec<usize> =
                (0..info.props.len()).filter(|&i| info.props[i].anchor as usize == a).collect();
            if list.is_empty() {
                continue;
            }
            col = col.child(caption(anchor_label(a), t));
            let cur = self.sel.props[a];
            let pos = cur.and_then(|(p, _)| list.iter().position(|&x| x == p)).map_or(0, |k| k + 1);
            let n = list.len();
            let l2 = list.clone();
            let set_p = move |k: usize| {
                let l = l2.clone();
                move |s: &mut PedSel| s.props[a] = (k > 0).then(|| (l[k - 1], 0))
            };
            let value = match cur {
                Some((p, _)) => format!("{pos} of {n}  {}", info.props[p].name()),
                None => format!("None  ({n} props)"),
            };
            col = col.child(stepper(
                format!("ped-p{a}"),
                "Prop",
                value,
                (pos > 0).then(|| self.click(cx, set_p(pos - 1))),
                (pos < n).then(|| self.click(cx, set_p(pos + 1))),
                t,
            ));
            if let Some((p, ti)) = cur {
                let nt = info.props[p].textures.len().max(1);
                let set_t = move |k: usize| {
                    move |s: &mut PedSel| {
                        if let Some(x) = &mut s.props[a] {
                            x.1 = k;
                        }
                    }
                };
                col = col.child(stepper(
                    format!("ped-p{a}-t"),
                    "Texture",
                    format!("{} of {nt}  {}", ti + 1, info.props[p].texture_name(ti)),
                    (ti > 0).then(|| self.click(cx, set_t(ti - 1))),
                    (ti + 1 < nt).then(|| self.click(cx, set_t(ti + 1))),
                    t,
                ));
            }
        }
        col.into_any_element()
    }

    fn animation_tab(
        &self,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(env) = self.env.clone() else {
            return hint("Reading…", t).into_any_element();
        };
        let o = self.stage.options.clone();
        let time = self.stage.anim_time();
        let dur = self.clip_obj.as_ref().map_or(0., |c| c.duration() as f64);
        let shown_t = if dur > 0. { time % dur } else { time };
        let this = cx.entity().downgrade();
        let (a, b, c) = (this.clone(), this.clone(), this.clone());
        let controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                button(
                    "ped-play",
                    if o.playing { "Pause" } else { "Play" },
                    ButtonStyle::Secondary,
                    t,
                )
                .on_click(move |_, _, cx| {
                    let _ = a.update(cx, |v, cx| {
                        v.stage.options.playing = !v.stage.options.playing;
                        v.stage.push_options();
                        cx.notify();
                    });
                }),
            )
            .child(button("ped-restart", "Restart", ButtonStyle::Ghost, t).on_click(
                move |_, _, cx| {
                    let _ = b.update(cx, |v, cx| {
                        v.stage.seek(0.);
                        cx.notify();
                    });
                },
            ))
            .child(segmented(
                "ped-speed",
                &[("¼", 0u8), ("½", 1), ("1×", 2), ("2×", 3)],
                match o.speed {
                    s if s < 0.3 => 0,
                    s if s < 0.75 => 1,
                    s if s < 1.5 => 2,
                    _ => 3,
                },
                move |k, _, cx| {
                    let _ = c.update(cx, |v, cx| {
                        v.stage.options.speed = [0.25, 0.5, 1., 2.][k as usize];
                        v.stage.push_options();
                        cx.notify();
                    });
                },
                t,
            ));
        let rm = this.clone();
        let mut col = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(controls)
            .child(hint(format!("{shown_t:.2} s of {dur:.2} s"), t))
            .child(checkbox(
                "ped-root-motion",
                "Enable root motion",
                self.root_motion,
                move |_, _, cx| {
                    let _ = rm.update(cx, |v, cx| {
                        v.root_motion = !v.root_motion;
                        v.set_animator(true);
                        cx.notify();
                    });
                },
                t,
            ))
            .children(self.clip_error.clone().map(|e| hint(e, t)))
            .child(caption("Clip dictionary", t))
            .child(field(&self.dict_input, t, window, cx));
        // Dictionaries matching the field.
        let tt = t.clone();
        let dm = self.dict_matches.clone();
        let cur_dict = self.dict.clone();
        let env2 = env.clone();
        col = col.child(
            div().h(px(150.)).flex_none().child(
                uniform_list(
                    "ped-dicts",
                    dm.len(),
                    cx.processor(move |_this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|k| {
                                let name = env2.cat.clip_dicts.get(*dm.get(k)?)?.clone();
                                let on = cur_dict.as_deref() == Some(name.as_str());
                                let n2 = name.clone();
                                Some(
                                    div()
                                        .id(("ped-dict", k))
                                        .h(tt.s(22.))
                                        .px(px(6.))
                                        .flex()
                                        .items_center()
                                        .rounded(tt.radius_small)
                                        .cursor_pointer()
                                        .truncate()
                                        .when(on, |el| el.bg(tt.selected))
                                        .when(!on, |el| el.hover(|s| s.bg(tt.hover)))
                                        .child(name)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let d = n2.clone();
                                            this.dict_input
                                                .update(cx, |i, cx| i.set_text(d.clone(), cx));
                                            this.pick_dict(d, None, cx);
                                        }))
                                        .into_any_element(),
                                )
                            })
                            .collect()
                    }),
                )
                .track_scroll(&self.dict_scroll)
                .size_full(),
            ),
        );
        col = col.child(caption("Clips", t));
        match &self.clips {
            Err(e) => col = col.child(hint(e.clone(), t)),
            Ok(list) if list.is_empty() => {
                col = col.child(hint(
                    if self.dict.is_some() { "Reading clips…" } else { "Pick a dictionary." },
                    t,
                ))
            }
            Ok(list) => {
                let list = list.clone();
                let tt = t.clone();
                let cur = self.clip;
                col = col.child(
                    uniform_list(
                        "ped-clips",
                        list.len(),
                        cx.processor(move |_this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .filter_map(|k| {
                                    let c = list.get(k)?;
                                    let h = c.hash;
                                    let on = cur == Some(h);
                                    Some(
                                        div()
                                            .id(("ped-clip", k))
                                            .h(tt.s(22.))
                                            .px(px(6.))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .rounded(tt.radius_small)
                                            .cursor_pointer()
                                            .when(on, |el| el.bg(tt.selected))
                                            .when(!on, |el| el.hover(|s| s.bg(tt.hover)))
                                            .child(div().truncate().child(c.short_name()))
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_size(tt.small_size)
                                                    .text_color(tt.text_faint)
                                                    .child(format!("{:.2} s", c.duration)),
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.pick_clip(h, cx)
                                            }))
                                            .into_any_element(),
                                    )
                                })
                                .collect()
                        }),
                    )
                    .track_scroll(&self.clip_scroll)
                    .flex_1()
                    .min_h(px(120.)),
                );
                let this = cx.entity().downgrade();
                col =
                    col.child(button("ped-no-clip", "Rest pose", ButtonStyle::Ghost, t).on_click(
                        move |_, _, cx| {
                            let _ = this.update(cx, |v, cx| {
                                v.clip = None;
                                v.clip_obj = None;
                                v.set_animator(false);
                                cx.notify();
                            });
                        },
                    ));
            }
        }
        col.into_any_element()
    }

    fn notes(&self) -> Vec<Note> {
        let mut v = Vec::new();
        if let Some(p) = &self.ped {
            v.push(Note {
                warning: false,
                text: format!(
                    "{}: defined in {}; skeleton of {} bones; {} drawable files, {} texture files, {} cloth files",
                    p.name(),
                    p.source,
                    p.skel.len(),
                    p.files.ydd.len(),
                    p.files.ytd.len(),
                    p.files.yld.len()
                ),
            });
            v.extend(p.notes.iter().cloned());
        }
        v.extend(self.scene_notes.iter().cloned());
        if let Some(e) = &self.env {
            v.extend(e.notes());
        }
        v
    }
}

impl Render for PedWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let overlay = self.status.clone();
        let stage = self.stage.element(overlay, window, &t, cx);
        let body = match self.tab {
            Tab::Peds => self.peds_tab(&t, window, cx),
            Tab::Components => self.components_tab(&t, cx),
            Tab::Props => self.props_tab(&t, cx),
            Tab::Animation => self.animation_tab(&t, window, cx),
            Tab::Options => render_options(self, &t, cx),
            Tab::Log => log_lines(&self.notes(), &t),
        };
        let this = cx.entity().downgrade();
        let current = TABS.iter().position(|(_, x)| *x == self.tab).unwrap_or(0);
        let fills = matches!(self.tab, Tab::Peds | Tab::Animation);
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
                "ped-tabs",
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
            .child(if fills {
                div().flex_1().min_h_0().p(px(10.)).flex().flex_col().child(body).into_any_element()
            } else {
                div()
                    .id("ped-side")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(10.))
                    .child(body)
                    .into_any_element()
            });
        let name: SharedString =
            self.ped.as_ref().map_or_else(|| "No ped".into(), |p| p.name().to_string().into());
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
                    button("ped-warn", format!("{warnings} warnings"), ButtonStyle::Ghost, &t)
                        .text_color(t.warning)
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |v, cx| {
                                v.tab = Tab::Log;
                                cx.notify();
                            });
                        }),
                )
            })
            .child(button("ped-frame", "Frame", ButtonStyle::Ghost, &t).on_click(cx.listener(
                |this, _, _, _| this.stage.with(athanor_render::ModelViewport::reset_camera),
            )))
            .child(
                button("ped-reload", "Reload", ButtonStyle::Ghost, &t)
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
