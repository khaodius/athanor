//! The timecycle editor: the game's timecycle modifiers (those interiors' rooms and the map
//! files' modifier boxes name, and any new one), the weather types' keyframes and
//! `weather.xml` values, previewed live in the world view, and saved as files a FiveM resource
//! or a game install loads.
//!
//! Edits go straight into the timecycle the renderer reads each frame, so the view shows them
//! on its next frame. What was edited is remembered, so saving writes only that: one
//! `timecycle_mods` file with the edited and new modifiers, and `weather.xml` with the edited
//! weathers' keyframe files.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use athanor_fivem::existing_or_new;
use athanor_formats::timecycle::{Modifier, fmt_f32, write_modifiers};
use athanor_settings::World;
use athanor_theme::Theme;
use athanor_world::SharedTimecycle;
use gpui::{AppContext, Context, Div, Entity, Window, div, prelude::*, px};

use super::WorldView;
use crate::ui::form::{caption, checkbox, hint, info_line};
use crate::ui::slider::slider;
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::widgets::{ButtonStyle, button, field, segmented};

/// The file the editor saves edited modifiers to; the name FiveM's `TIMECYCLEMOD_FILE`
/// manifests and the game's own loader both take.
pub const MODS_FILE: &str = "timecycle_mods_athanor.xml";
/// Its name before the app was Athanor. A folder that has one keeps it: two files holding the same
/// modifiers would fight over them.
const OLD_MODS_FILE: &str = "timecycle_mods_rcw.xml";
/// The FiveM resource the editor exports to, under the project folder.
pub const RESOURCE: &str = "athanor_timecycle";
const OLD_RESOURCE: &str = "rcw_timecycle";
/// Rows of a list drawn at once; typing in the filter finds the rest.
const LIST_MAX: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Modifiers,
    Weather,
    Active,
}

/// The editor's state between frames.
pub(super) struct TcEditor {
    mode: Mode,
    filter: Entity<TextInput>,
    /// The selected variable's value(s): two for a modifier, one per time sample for a weather.
    value: Entity<TextInput>,
    /// A name for a new modifier or weather, or a modifier's new name.
    name: Entity<TextInput>,
    /// `variable [value1 [value2]]` to add to the selected modifier.
    add_var: Entity<TextInput>,
    selected: Option<u32>,
    var: Option<String>,
    /// The weather being edited; empty for the one the view shows.
    weather: String,
    urban: bool,
    preview: bool,
    strength: f32,
    /// Modifiers edited or added, by name hash, and weathers edited, by name.
    dirty_mods: BTreeSet<u32>,
    dirty_weathers: BTreeSet<String>,
    /// The value input shows the selection as of this edit count.
    shown: Option<(u64, Option<u32>, Option<String>, String, bool)>,
}

impl TcEditor {
    pub(super) fn new(cx: &mut Context<WorldView>) -> (Self, Vec<gpui::Subscription>) {
        let input =
            |p: &'static str, cx: &mut Context<WorldView>| cx.new(|cx| TextInput::new(p, cx));
        let ed = Self {
            mode: Mode::Modifiers,
            filter: input("Filter by name", cx),
            value: input("Values, then Enter", cx),
            name: input("Name", cx),
            add_var: input("variable [value1 [value2]], then Enter", cx),
            selected: None,
            var: None,
            weather: String::new(),
            urban: false,
            preview: true,
            strength: 1.0,
            dirty_mods: BTreeSet::new(),
            dirty_weathers: BTreeSet::new(),
            shown: None,
        };
        let subs = vec![
            cx.subscribe(&ed.filter, |_, _, e: &InputEvent, cx| {
                if *e == InputEvent::Changed {
                    cx.notify();
                }
            }),
            cx.subscribe(&ed.value, |this, input, e: &InputEvent, cx| match e {
                InputEvent::Submit => {
                    let text = input.read(cx).text().to_string();
                    this.tc_apply_value(&text, cx);
                }
                InputEvent::Cancel => this.tc.shown = None,
                InputEvent::Changed => {}
            }),
            cx.subscribe(&ed.add_var, |this, input, e: &InputEvent, cx| {
                if *e == InputEvent::Submit {
                    let text = input.read(cx).text().to_string();
                    if this.tc_add_var(&text, cx) {
                        input.update(cx, |i, cx| i.clear(cx));
                    }
                }
            }),
        ];
        (ed, subs)
    }

    /// Unsaved edits, for the save button's label.
    fn unsaved(&self) -> usize {
        self.dirty_mods.len() + self.dirty_weathers.len()
    }
}

fn read(tc: &SharedTimecycle) -> std::sync::RwLockReadGuard<'_, athanor_world::Timecycle> {
    tc.read().unwrap_or_else(|e| e.into_inner())
}

fn write(tc: &SharedTimecycle) -> std::sync::RwLockWriteGuard<'_, athanor_world::Timecycle> {
    tc.write().unwrap_or_else(|e| e.into_inner())
}

fn floats(text: &str) -> Option<Vec<f32>> {
    text.split([' ', ',', '\t'])
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<f32>().ok().filter(|v| v.is_finite()))
        .collect()
}

/// A slider's range around a value: 0 to 1 for small values, else out to twice it.
fn range_for(v: f32) -> (f32, f32, f32) {
    let lo = if v < 0. { v * 2. } else { 0. };
    let hi = if v.abs() <= 1. { 1. } else { v.abs() * 2. };
    (lo, hi, (hi - lo) / 500.)
}

impl WorldView {
    fn timecycle(&self, cx: &gpui::App) -> Option<SharedTimecycle> {
        self.viewport.read(cx).with(|v| v.timecycle()).flatten()
    }

    fn tc_weather(&self, w: &World) -> String {
        if self.tc.weather.is_empty() { w.weather.clone() } else { self.tc.weather.clone() }
    }

    fn tc_region(&self) -> &'static str {
        if self.tc.urban { "URBAN" } else { "GLOBAL" }
    }

    /// Sends the preview to the view: the selected modifier at its strength, while previewing.
    fn tc_sync_preview(&self, cx: &mut Context<Self>) {
        let p = (self.tc.preview && self.tc.mode == Mode::Modifiers)
            .then_some(self.tc.selected)
            .flatten()
            .map(|h| (h, self.tc.strength));
        self.viewport.read(cx).with(|v| v.set_timecycle_preview(p));
    }

    fn tc_select(&mut self, hash: Option<u32>, cx: &mut Context<Self>) {
        self.tc.selected = hash;
        self.tc.var = None;
        self.tc.shown = None;
        self.tc_sync_preview(cx);
        cx.notify();
    }

    fn tc_mark_weather(&mut self, name: &str) {
        self.tc.dirty_weathers.insert(name.to_ascii_uppercase());
    }

    /// Applies the value input to the selected variable.
    fn tc_apply_value(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(tc) = self.timecycle(cx) else { return };
        let Some(var) = self.tc.var.clone() else { return };
        let Some(vals) = floats(text).filter(|v| !v.is_empty()) else {
            self.notice(format!("{var}: type numbers separated by spaces"), cx);
            return;
        };
        match self.tc.mode {
            Mode::Modifiers => {
                let Some(h) = self.tc.selected else { return };
                if let Some(m) = write(&tc).modifier_mut(h) {
                    m.set(&var, vals[0], vals.get(1).copied().unwrap_or(vals[0]));
                }
                self.tc.dirty_mods.insert(h);
            }
            Mode::Weather => {
                let weather = self.tc_weather(&self.settings(cx).world);
                let region = self.tc_region();
                let mut g = write(&tc);
                let samples = g.samples.len().max(1);
                let hour = self.settings(cx).world.time_of_day;
                let (si, _) = g.sample_at(hour);
                let Some(wt) = g.weather_mut(&weather) else { return };
                if let Some(param) = var.strip_prefix("weather.xml: ") {
                    wt.params.set_value(param, vals[0]);
                } else if let Some(r) = wt.keyframes.region_mut(region) {
                    let new = if vals.len() == 1 {
                        // One number sets the sample the view's hour falls in.
                        let mut cur = r.get(&var).map(<[f32]>::to_vec).unwrap_or_default();
                        cur.resize(samples, vals[0]);
                        cur[si.min(samples - 1)] = vals[0];
                        cur
                    } else if vals.len() == samples {
                        vals
                    } else {
                        drop(g);
                        self.notice(
                            format!(
                                "{var}: give one value (for the current hour) or {samples}, \
                                 one per time sample"
                            ),
                            cx,
                        );
                        return;
                    };
                    r.set(&var, new);
                }
                drop(g);
                self.tc_mark_weather(&weather);
            }
            Mode::Active => return,
        }
        self.tc.shown = None;
        cx.notify();
    }

    /// Adds `name [v1 [v2]]` to the selected modifier. False when it does not apply.
    fn tc_add_var(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(tc) = self.timecycle(cx) else { return false };
        let Some(h) = self.tc.selected else {
            self.notice("Select a modifier first", cx);
            return false;
        };
        let mut parts = text.split_whitespace();
        let Some(name) = parts.next() else { return false };
        let rest: Vec<f32> = parts.filter_map(|p| p.parse().ok()).collect();
        let known = read(&tc).variable_names();
        let Some(name) = known.iter().find(|k| k.eq_ignore_ascii_case(name)).cloned() else {
            self.notice(
                format!(
                    "{name} is not a timecycle variable: the game would ignore it. Names come \
                     from the weathers' keyframes, such as postfx_desaturation"
                ),
                cx,
            );
            return false;
        };
        let (v1, v2) = match rest[..] {
            [] => {
                let w = self.settings(cx).world.clone();
                let v =
                    read(&tc).keyframe_value(w.time_of_day, &w.weather, self.tc_region(), &name);
                (v, v)
            }
            [a] => (a, a),
            [a, b, ..] => (a, b),
        };
        if let Some(m) = write(&tc).modifier_mut(h) {
            m.set(&name, v1, v2);
        }
        self.tc.dirty_mods.insert(h);
        self.tc.var = Some(name);
        self.tc.shown = None;
        cx.notify();
        true
    }

    fn tc_new_modifier(&mut self, copy: bool, cx: &mut Context<Self>) {
        let Some(tc) = self.timecycle(cx) else { return };
        let name = self.tc.name.read(cx).text().trim().to_string();
        if name.is_empty() || name.contains(char::is_whitespace) {
            self.notice("Type a name without spaces in the Name box first", cx);
            return;
        }
        let hash = athanor_crypto::hash::joaat_lower(name.as_bytes());
        let mut g = write(&tc);
        if g.modifier(hash).is_some() {
            drop(g);
            self.notice(format!("A modifier named {name} already exists"), cx);
            return;
        }
        let mut m = match self.tc.selected.and_then(|h| g.modifier(h)).filter(|_| copy) {
            Some(src) => src.clone(),
            None => Modifier::new(&name),
        };
        m.name = name.clone();
        g.put_modifier(m, MODS_FILE);
        drop(g);
        self.tc.dirty_mods.insert(hash);
        self.tc.name.update(cx, |i, cx| i.clear(cx));
        self.tc_select(Some(hash), cx);
    }

    fn tc_rename(&mut self, cx: &mut Context<Self>) {
        let (Some(tc), Some(h)) = (self.timecycle(cx), self.tc.selected) else { return };
        let name = self.tc.name.read(cx).text().trim().to_string();
        if name.is_empty() || name.contains(char::is_whitespace) {
            self.notice("Type the new name without spaces in the Name box first", cx);
            return;
        }
        if !write(&tc).rename_modifier(h, &name) {
            self.notice(format!("A modifier named {name} already exists"), cx);
            return;
        }
        let new = athanor_crypto::hash::joaat_lower(name.as_bytes());
        self.tc.dirty_mods.remove(&h);
        self.tc.dirty_mods.insert(new);
        self.notice(
            "Renamed. Rooms and modifier boxes name modifiers by hash: point them at the new \
             name, or they keep the old modifier from the game",
            cx,
        );
        self.tc.name.update(cx, |i, cx| i.clear(cx));
        self.tc_select(Some(new), cx);
    }

    fn tc_delete(&mut self, cx: &mut Context<Self>) {
        let (Some(tc), Some(h)) = (self.timecycle(cx), self.tc.selected) else { return };
        let ours = self.tc.dirty_mods.remove(&h);
        write(&tc).remove_modifier(h);
        if !ours {
            self.notice(
                "Removed from the view only: a game modifier cannot be deleted by a resource, \
                 only replaced",
                cx,
            );
        }
        self.tc_select(None, cx);
    }

    fn tc_remove_var(&mut self, cx: &mut Context<Self>) {
        let (Some(tc), Some(h), Some(var)) =
            (self.timecycle(cx), self.tc.selected, self.tc.var.clone())
        else {
            return;
        };
        if let Some(m) = write(&tc).modifier_mut(h) {
            m.remove(&var);
        }
        self.tc.dirty_mods.insert(h);
        self.tc.var = None;
        self.tc.shown = None;
        cx.notify();
    }

    fn tc_new_weather(&mut self, cx: &mut Context<Self>) {
        let Some(tc) = self.timecycle(cx) else { return };
        let name = self.tc.name.read(cx).text().trim().to_ascii_uppercase();
        let from = self.tc_weather(&self.settings(cx).world);
        if name.is_empty() || name.contains(char::is_whitespace) {
            self.notice("Type a name without spaces in the Name box first", cx);
            return;
        }
        if !write(&tc).add_weather(&name, &from) {
            self.notice(format!("A weather named {name} already exists"), cx);
            return;
        }
        self.viewport.read(cx).with(|v| v.refresh_weathers());
        self.tc_mark_weather(&name);
        self.tc.weather = name.clone();
        self.tc.name.update(cx, |i, cx| i.clear(cx));
        self.set(cx, move |s| s.world.weather = name);
    }

    /// Where saved files go: `timecycle` in the project folder.
    fn tc_dir(&self, cx: &gpui::App) -> PathBuf {
        crate::ui::viewport::project_dir(&self.state, cx).join("timecycle")
    }

    /// Writes the edited modifiers and weathers into the project's `timecycle` folder.
    fn tc_save(&mut self, cx: &mut Context<Self>) {
        let Some(tc) = self.timecycle(cx) else { return };
        let dir = self.tc_dir(cx);
        match save_files(&read(&tc), &self.tc.dirty_mods, &self.tc.dirty_weathers, &dir) {
            Ok(files) if files.is_empty() => self.notice("Nothing edited to save", cx),
            Ok(files) => {
                for f in &files {
                    log::info!("timecycle: saved {}", f.display());
                }
                self.notice(
                    format!("Saved {} timecycle files to {}", files.len(), dir.display()),
                    cx,
                )
            }
            Err(e) => self.notice(format!("Saving the timecycle failed: {e}"), cx),
        }
    }

    /// Writes the edited modifiers as a FiveM resource in the project folder, with its
    /// manifest.
    fn tc_export_fivem(&mut self, cx: &mut Context<Self>) {
        let Some(tc) = self.timecycle(cx) else { return };
        let dir = crate::ui::viewport::project_dir(&self.state, cx);
        let root = existing_or_new(&dir, RESOURCE, OLD_RESOURCE);
        let name = root.file_name().unwrap_or_default().to_string_lossy();
        let r = export_resource(&read(&tc), &self.tc.dirty_mods, &root);
        match r {
            Ok(0) => self.notice(
                "No edited or new modifiers to export. Weather keyframes are saved with Save, \
                 not as a resource",
                cx,
            ),
            Ok(n) => {
                let mut text = format!(
                    "Exported {n} modifiers to the resource {}. Add `ensure {name}` to \
                     server.cfg",
                    root.display()
                );
                if !self.tc.dirty_weathers.is_empty() {
                    text.push_str(
                        ". Weather keyframe edits are not in it: FiveM has no data file type \
                         known to replace them, so they are saved with Save for single player",
                    );
                }
                self.notice(text, cx)
            }
            Err(e) => self.notice(format!("Exporting the resource failed: {e}"), cx),
        }
    }

    /// The timecycle panel.
    pub(super) fn timecycle_tab(
        &mut self,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(tc) = self.timecycle(cx) else {
            return div().pt(px(8.)).child(hint(
                "The timecycle loads with the game's files; open the world first.",
                t,
            ));
        };
        let mode = self.tc.mode;
        let w2 = cx.entity().downgrade();
        let modes = segmented(
            "tc-mode",
            &[
                ("Modifiers", Mode::Modifiers),
                ("Weather", Mode::Weather),
                ("In view", Mode::Active),
            ],
            mode,
            move |m, _, cx| {
                w2.update(cx, |this, cx| {
                    this.tc.mode = m;
                    this.tc.var = None;
                    this.tc.shown = None;
                    this.tc_sync_preview(cx);
                    cx.notify();
                })
                .ok();
            },
            t,
        );
        let unsaved = self.tc.unsaved();
        let save_row = div()
            .flex()
            .gap(px(6.))
            .pt(px(6.))
            .child(
                button(
                    "tc-save",
                    if unsaved > 0 { format!("Save ({unsaved})") } else { "Save".into() },
                    if unsaved > 0 { ButtonStyle::Primary } else { ButtonStyle::Secondary },
                    t,
                )
                .on_click(cx.listener(|this, _, _, cx| this.tc_save(cx))),
            )
            .child(
                button("tc-fivem", "Export FiveM resource", ButtonStyle::Secondary, t)
                    .on_click(cx.listener(|this, _, _, cx| this.tc_export_fivem(cx))),
            );
        let body = match mode {
            Mode::Modifiers => self.tc_modifiers(&tc, w, t, window, cx),
            Mode::Weather => self.tc_weathers(&tc, w, t, window, cx),
            Mode::Active => self.tc_active(&tc, w, t, cx),
        };
        div().flex().flex_col().pt(px(8.)).child(modes).child(body).child(save_row).child(hint(
            format!(
                "Save writes {MODS_FILE} and edited weathers to the project's timecycle folder. \
                 Export makes the {RESOURCE} resource."
            ),
            t,
        ))
    }

    /// Fills the value input from the selection when it changed.
    fn tc_refresh_value(&mut self, text: String, gen_: u64, w: &World, cx: &mut Context<Self>) {
        let key = (gen_, self.tc.selected, self.tc.var.clone(), self.tc_weather(w), self.tc.urban);
        if self.tc.shown.as_ref() == Some(&key) {
            return;
        }
        self.tc.shown = Some(key);
        self.tc.value.update(cx, |i, cx| {
            if i.text() != text {
                i.set_text(text, cx);
            }
        });
    }

    fn tc_row(
        &self,
        id: (&'static str, usize),
        label: String,
        detail: String,
        selected: bool,
        accent: bool,
        t: &Theme,
    ) -> gpui::Stateful<Div> {
        div()
            .id(id)
            .h(t.s(22.))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(t.radius_small)
            .cursor_pointer()
            .text_size(t.small_size)
            .when(selected, |el| el.bg(t.selection))
            .when(!selected, |el| el.hover(|s| s.bg(t.hover)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if accent { t.accent } else { t.text })
                    .child(label),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_color(t.text_faint)
                    .child(detail),
            )
    }

    fn tc_modifiers(
        &mut self,
        tc: &SharedTimecycle,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let filter = self.tc.filter.read(cx).text().trim().to_ascii_lowercase();
        let active: HashMap<u32, f32> = self
            .viewport
            .read(cx)
            .with(|v| v.active_modifiers())
            .unwrap_or_default()
            .into_iter()
            .collect();
        let g = read(tc);
        let gen_ = g.generation;
        let mut list =
            div().id("tc-mod-list").flex().flex_col().max_h(px(240.)).overflow_y_scroll();
        let mut shown = 0;
        let mut hidden = 0;
        for (i, m) in g.modifiers.iter().enumerate() {
            let name = &m.modifier.name;
            if !filter.is_empty() && !name.to_ascii_lowercase().contains(&filter) {
                continue;
            }
            if shown >= LIST_MAX {
                hidden += 1;
                continue;
            }
            shown += 1;
            let h = m.modifier.hash();
            let edited = self.tc.dirty_mods.contains(&h);
            let detail = match active.get(&h) {
                Some(s) => format!("in view {:.0}%", s * 100.),
                None => format!("{}", m.modifier.vars.len()),
            };
            let label = if edited { format!("{name} *") } else { name.clone() };
            list = list.child(
                self.tc_row(
                    ("tc-mod", i),
                    label,
                    detail,
                    self.tc.selected == Some(h),
                    active.contains_key(&h),
                    t,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.tc_select(Some(h), cx))),
            );
        }
        let count = g.modifiers.len();
        let sel = self.tc.selected.and_then(|h| g.modifier(h)).cloned();
        let source = self
            .tc
            .selected
            .and_then(|h| g.modifiers.iter().find(|m| m.modifier.hash() == h))
            .map(|m| m.source.clone());
        drop(g);

        let mut col = div()
            .flex()
            .flex_col()
            .child(caption("Modifiers", t))
            .child(field(&self.tc.filter, t, window, cx))
            .child(div().pt(px(4.)).child(list));
        if hidden > 0 {
            col = col.child(hint(format!("{hidden} more of {count}; type to filter"), t));
        }
        col =
            col.child(caption("New, copy or rename", t))
                .child(field(&self.tc.name, t, window, cx))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .pt(px(4.))
                        .child(button("tc-new", "New", ButtonStyle::Secondary, t).on_click(
                            cx.listener(|this, _, _, cx| this.tc_new_modifier(false, cx)),
                        ))
                        .child(
                            button("tc-copy", "Copy selected", ButtonStyle::Secondary, t).on_click(
                                cx.listener(|this, _, _, cx| this.tc_new_modifier(true, cx)),
                            ),
                        )
                        .child(
                            button("tc-rename", "Rename", ButtonStyle::Ghost, t)
                                .on_click(cx.listener(|this, _, _, cx| this.tc_rename(cx))),
                        ),
                );
        let Some(m) = sel else {
            return col.child(hint(
                "Select a modifier to edit it. Highlighted ones light the view now: the room \
                 the camera is in, or a map's modifier box around it.",
                t,
            ));
        };
        let h = m.hash();
        col = col
            .child(caption("Selected", t))
            .child(info_line("Name", m.name.clone(), t))
            .child(info_line("Hash", format!("0x{h:08X} ({h})"), t))
            .child(info_line("From", source.unwrap_or_default(), t))
            .child(info_line("User flags", m.user_flags.to_string(), t))
            .child(checkbox(
                "tc-preview",
                "Preview over the whole view",
                self.tc.preview,
                cx.listener(|this, _, _, cx| {
                    this.tc.preview ^= true;
                    this.tc_sync_preview(cx);
                    cx.notify();
                }),
                t,
            ));
        if self.tc.preview {
            let me = cx.entity().downgrade();
            col = col.child(slider(
                "tc-strength",
                self.tc.strength,
                (0., 1., 0.01),
                format!("{:.0}%", self.tc.strength * 100.),
                move |x, cx| {
                    me.update(cx, |this, cx| {
                        this.tc.strength = x;
                        this.tc_sync_preview(cx);
                        cx.notify();
                    })
                    .ok();
                },
                t,
                window,
                cx,
            ));
        }
        let mut vars =
            div().id("tc-var-list").flex().flex_col().max_h(px(220.)).overflow_y_scroll();
        for (i, v) in m.vars.iter().enumerate() {
            let name = v.name.clone();
            let selected = self.tc.var.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&name));
            vars = vars.child(
                self.tc_row(
                    ("tc-var", i),
                    v.name.clone(),
                    format!("{} {}", fmt_f32(v.value1), fmt_f32(v.value2)),
                    selected,
                    false,
                    t,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tc.var = Some(name.clone());
                    this.tc.shown = None;
                    cx.notify();
                })),
            );
        }
        col = col
            .child(caption("Variables", t))
            .child(if m.vars.is_empty() {
                div().child(hint("No variables yet.", t))
            } else {
                div().child(vars)
            })
            .child(hint("Add a variable", t))
            .child(field(&self.tc.add_var, t, window, cx));
        if let Some(var) = self.tc.var.clone()
            && let Some(v) = m.get(&var).cloned()
        {
            self.tc_refresh_value(
                format!("{} {}", fmt_f32(v.value1), fmt_f32(v.value2)),
                gen_,
                w,
                cx,
            );
            let tc2 = tc.clone();
            let me = cx.entity().downgrade();
            let var2 = var.clone();
            col = col
                .child(caption("Value", t))
                .child(hint(format!("{var}: value1 value2 (one number sets both)"), t))
                .child(field(&self.tc.value, t, window, cx))
                .child(slider(
                    "tc-var-slider",
                    v.value1,
                    range_for(v.value1),
                    fmt_f32(v.value1),
                    move |x, cx| {
                        if let Some(m) = write(&tc2).modifier_mut(h) {
                            let d = m.get(&var2).map_or(0., |v| v.value2 - v.value1);
                            m.set(&var2, x, x + d);
                        }
                        me.update(cx, |this, cx| {
                            this.tc.dirty_mods.insert(h);
                            this.tc.shown = None;
                            cx.notify();
                        })
                        .ok();
                    },
                    t,
                    window,
                    cx,
                ))
                .child(
                    div().flex().gap(px(6.)).pt(px(4.)).child(
                        button("tc-rm-var", "Remove variable", ButtonStyle::Danger, t)
                            .on_click(cx.listener(|this, _, _, cx| this.tc_remove_var(cx))),
                    ),
                );
        }
        col.child(
            div().pt(px(6.)).child(
                button("tc-del", "Delete modifier", ButtonStyle::Danger, t)
                    .on_click(cx.listener(|this, _, _, cx| this.tc_delete(cx))),
            ),
        )
    }

    fn tc_weathers(
        &mut self,
        tc: &SharedTimecycle,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let weather = self.tc_weather(w);
        let region = self.tc_region();
        let filter = self.tc.filter.read(cx).text().trim().to_ascii_lowercase();
        let g = read(tc);
        let gen_ = g.generation;
        let (si, _) = g.sample_at(w.time_of_day);
        let samples = g.samples.len();
        let names = g.weather_names();
        let mut chips = div().flex().flex_wrap().gap(px(4.)).pt(px(4.));
        for (i, n) in names.iter().enumerate() {
            let on = n.eq_ignore_ascii_case(&weather);
            let edited = self.tc.dirty_weathers.contains(&n.to_ascii_uppercase());
            let name = n.clone();
            chips = chips.child(
                div()
                    .id(("tc-weather", i))
                    .px(px(6.))
                    .h(t.s(20.))
                    .flex()
                    .items_center()
                    .rounded(t.radius_small)
                    .text_size(t.small_size)
                    .cursor_pointer()
                    .border_1()
                    .border_color(if on { t.accent } else { t.border })
                    .text_color(if on { t.text } else { t.text_muted })
                    .child(if edited { format!("{n} *") } else { n.clone() })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tc.weather = name.clone();
                        this.tc.var = None;
                        this.tc.shown = None;
                        let n = name.clone();
                        // The view shows the weather being edited.
                        this.set(cx, move |s| s.world.weather = n);
                    })),
            );
        }
        let wt = g.weathers.iter().find(|x| x.name.eq_ignore_ascii_case(&weather)).cloned();
        drop(g);
        let me = cx.entity().downgrade();
        let mut col = div()
            .flex()
            .flex_col()
            .child(caption("Weather", t))
            .child(chips)
            .child(div().pt(px(6.)).child(segmented(
                "tc-region",
                &[("Global", false), ("Urban", true)],
                self.tc.urban,
                move |u, _, cx| {
                    me.update(cx, |this, cx| {
                        this.tc.urban = u;
                        this.tc.shown = None;
                        cx.notify();
                    })
                    .ok();
                },
                t,
            )))
            .child(hint(
                format!(
                    "Values at {} (time sample {} of {samples}). The view's region setting picks \
                     which region it shows.",
                    w.clock(),
                    si + 1
                ),
                t,
            ))
            .child(caption("New weather from this one", t))
            .child(field(&self.tc.name, t, window, cx))
            .child(
                div().pt(px(4.)).child(
                    button("tc-new-weather", "Add weather type", ButtonStyle::Secondary, t)
                        .on_click(cx.listener(|this, _, _, cx| this.tc_new_weather(cx))),
                ),
            );
        let Some(wt) = wt else { return col.child(hint("That weather has no keyframes.", t)) };
        col = col
            .child(caption("weather.xml", t))
            .child(info_line("Keyframes", wt.file.clone(), t))
            .child(info_line("Clouds", wt.clouds.clone(), t));
        let mut params = div().flex().flex_col();
        for (i, (k, v)) in wt.params.values.iter().enumerate() {
            let key = format!("weather.xml: {k}");
            if !filter.is_empty() && !k.to_ascii_lowercase().contains(&filter) {
                continue;
            }
            let selected = self.tc.var.as_deref() == Some(key.as_str());
            params = params.child(
                self.tc_row(("tc-param", i), k.clone(), fmt_f32(*v), selected, false, t).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.tc.var = Some(key.clone());
                        this.tc.shown = None;
                        cx.notify();
                    }),
                ),
            );
        }
        col = col.child(div().id("tc-params").max_h(px(160.)).overflow_y_scroll().child(params));
        let mut vars =
            div().id("tc-key-list").flex().flex_col().max_h(px(260.)).overflow_y_scroll();
        let mut shown = 0;
        if let Some(r) = wt.keyframes.region(region) {
            for (i, v) in r.vars().iter().enumerate() {
                if !filter.is_empty() && !v.name.to_ascii_lowercase().contains(&filter) {
                    continue;
                }
                if shown >= LIST_MAX {
                    break;
                }
                shown += 1;
                let name = v.name.clone();
                let selected = self.tc.var.as_deref() == Some(name.as_str());
                let now = v.values.get(si).copied().unwrap_or(0.);
                vars = vars.child(
                    self.tc_row(("tc-key", i), v.name.clone(), fmt_f32(now), selected, false, t)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.tc.var = Some(name.clone());
                            this.tc.shown = None;
                            cx.notify();
                        })),
                );
            }
        }
        col = col
            .child(caption("Keyframes", t))
            .child(field(&self.tc.filter, t, window, cx))
            .child(div().pt(px(4.)).child(vars));
        let Some(var) = self.tc.var.clone() else { return col };
        if let Some(param) = var.strip_prefix("weather.xml: ") {
            let v = wt.params.value(param).unwrap_or(0.);
            self.tc_refresh_value(fmt_f32(v), gen_, w, cx);
            return col
                .child(caption("Value", t))
                .child(hint(format!("{param} in weather.xml"), t))
                .child(field(&self.tc.value, t, window, cx));
        }
        let vals = wt
            .keyframes
            .region(region)
            .and_then(|r| r.get(&var))
            .map(<[f32]>::to_vec)
            .unwrap_or_default();
        let text = vals.iter().map(|x| fmt_f32(*x)).collect::<Vec<_>>().join(" ");
        self.tc_refresh_value(text, gen_, w, cx);
        let now = vals.get(si).copied().unwrap_or(0.);
        let tc2 = tc.clone();
        let me = cx.entity().downgrade();
        let (wname, var2) = (weather.clone(), var.clone());
        col.child(caption("Value", t))
            .child(hint(
                format!(
                    "{var}: one value per time sample ({samples}), or one number for the current \
                     sample"
                ),
                t,
            ))
            .child(field(&self.tc.value, t, window, cx))
            .child(slider(
                "tc-key-slider",
                now,
                range_for(now),
                format!("{} at sample {}", fmt_f32(now), si + 1),
                move |x, cx| {
                    {
                        let mut g = write(&tc2);
                        if let Some(r) =
                            g.weather_mut(&wname).and_then(|w| w.keyframes.region_mut(region))
                            && let Some(v) = r.get_mut(&var2)
                            && let Some(slot) = v.get_mut(si)
                        {
                            *slot = x;
                        }
                    }
                    let wname = wname.clone();
                    me.update(cx, |this, cx| {
                        this.tc_mark_weather(&wname);
                        this.tc.shown = None;
                        cx.notify();
                    })
                    .ok();
                },
                t,
                window,
                cx,
            ))
    }

    /// What lights the view now: the room's modifier and the modifier boxes around the camera.
    fn tc_active(
        &mut self,
        tc: &SharedTimecycle,
        w: &World,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = self.viewport.read(cx).with(|v| v.active_modifiers()).unwrap_or_default();
        let g = read(tc);
        let mut col = div().flex().flex_col().child(self.check(
            "tc-zones",
            "Apply modifier boxes (as the game does)",
            w.timecycle_zones,
            |w| w.timecycle_zones ^= true,
            t,
            cx,
        ));
        col = col.child(caption("Lighting the view now", t));
        if active.is_empty() {
            col = col.child(hint(
                "No modifier: the camera is outside every interior room and modifier box.",
                t,
            ));
        }
        for (i, (h, s)) in active.iter().enumerate() {
            let h = *h;
            let (name, known) = match g.modifier(h) {
                Some(m) => (m.name.clone(), true),
                None => (format!("0x{h:08X}"), false),
            };
            let label = if known { name } else { format!("{name} (not found)") };
            col = col.child(
                self.tc_row(("tc-active", i), label, format!("{:.0}%", s * 100.), false, known, t)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tc.mode = Mode::Modifiers;
                        this.tc_select(Some(h), cx);
                    })),
            );
        }
        if active.iter().any(|(h, _)| g.modifier(*h).is_none()) {
            col = col.child(hint(
                "A modifier that is not found lights nothing, in game too: its timecycle_mods \
                 file is missing from the resource or not declared as TIMECYCLEMOD_FILE.",
                t,
            ));
        }
        col.child(hint(
            "Modifier boxes are map items: pick them with the Time cycle modifier selection \
             mode to move or resize them, or set their modifier, strength, range and hours.",
            t,
        ))
    }
}

/// Writes the edited modifiers to `MODS_FILE` and each edited weather's keyframes, with
/// `weather.xml` when any weather was edited, into `dir`. Returns the files written.
pub fn save_files(
    tc: &athanor_world::Timecycle,
    mods: &BTreeSet<u32>,
    weathers: &BTreeSet<String>,
    dir: &Path,
) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let picked: Vec<&Modifier> = mods.iter().filter_map(|h| tc.modifier(*h)).collect();
    if !picked.is_empty() || !weathers.is_empty() {
        std::fs::create_dir_all(dir)?;
    }
    if !picked.is_empty() {
        let p = existing_or_new(dir, MODS_FILE, OLD_MODS_FILE);
        std::fs::write(&p, write_modifiers(picked))?;
        out.push(p);
    }
    if !weathers.is_empty() {
        let mut wf = tc.weather_file.clone();
        for wt in tc.weathers.iter().filter(|w| weathers.contains(&w.name.to_ascii_uppercase())) {
            let p = dir.join(&wt.file);
            std::fs::write(&p, wt.keyframes.write())?;
            out.push(p);
            if let Some(wf) = wf.as_mut() {
                wf.set_type(&wt.params);
            }
        }
        if let Some(wf) = wf {
            let p = dir.join("weather.xml");
            std::fs::write(&p, wf.write())?;
            out.push(p);
        }
    }
    Ok(out)
}

/// Writes the edited modifiers into a FiveM resource at `root`, with a manifest that declares
/// them (completing an existing one). Returns how many modifiers it holds.
pub fn export_resource(
    tc: &athanor_world::Timecycle,
    mods: &BTreeSet<u32>,
    root: &Path,
) -> std::io::Result<usize> {
    let picked: Vec<&Modifier> = mods.iter().filter_map(|h| tc.modifier(*h)).collect();
    if picked.is_empty() {
        return Ok(0);
    }
    std::fs::create_dir_all(root)?;
    std::fs::write(
        existing_or_new(root, MODS_FILE, OLD_MODS_FILE),
        write_modifiers(picked.iter().copied()),
    )?;
    let items = athanor_fivem::manifest::list(root);
    let text = match athanor_fivem::manifest::Manifest::read(root) {
        Some(m) => athanor_fivem::manifest::complete(&m, &items),
        None => Some(athanor_fivem::manifest::generate(&items)),
    };
    if let Some(text) = text {
        std::fs::write(root.join("fxmanifest.lua"), text)?;
    }
    Ok(picked.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_and_ranges() {
        assert_eq!(floats("1 2,3"), Some(vec![1., 2., 3.]));
        assert_eq!(floats("1 x"), None);
        assert_eq!(range_for(0.5).1, 1.);
        assert_eq!(range_for(4.).1, 8.);
        assert!(range_for(-1.).0 < 0.);
    }
}
