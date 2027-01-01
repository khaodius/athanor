//! The world view and map editor: CodeWalker's toolbar along the top, the 3D view, and the
//! side panel with its View, Markers, Selection and Options tabs.

pub mod bridge;
mod cargen;
mod dock;
mod flags;
pub(crate) mod grass;
mod interior;
mod lodgen;
mod lodlight;
mod panel;
mod props;
mod timecycle;
mod toolbar;

use std::time::Duration;

use athanor_settings::{Marker, Settings};
use athanor_theme::Theme;
use athanor_world::EntityFields;
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, IntoElement, Render, Task, Window, div,
    prelude::*,
};

use crate::project::ProjectState;
use crate::state::AppState;
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::viewport::{ViewportEvent, ViewportView, euler_deg, from_euler_deg};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub enum WorldEvent {
    ShowProject,
    /// Open the settings screen at the 3D views or the key bindings.
    ShowSettings,
    ShowLogs,
}

impl EventEmitter<WorldEvent> for WorldView {}

/// The selection's fields as the panel edits them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    X,
    Y,
    Z,
    Yaw,
    Pitch,
    Roll,
    ScaleXy,
    ScaleZ,
    Lod,
    ChildLod,
    Flags,
}

impl Field {
    const ALL: [Self; 11] = [
        Self::X,
        Self::Y,
        Self::Z,
        Self::Yaw,
        Self::Pitch,
        Self::Roll,
        Self::ScaleXy,
        Self::ScaleZ,
        Self::Lod,
        Self::ChildLod,
        Self::Flags,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::X => "Position X",
            Self::Y => "Position Y",
            Self::Z => "Position Z",
            Self::Yaw => "Yaw",
            Self::Pitch => "Pitch",
            Self::Roll => "Roll",
            Self::ScaleXy => "Scale XY",
            Self::ScaleZ => "Scale Z",
            Self::Lod => "LOD distance",
            Self::ChildLod => "Child LOD dist",
            Self::Flags => "Flags",
        }
    }

    fn show(self, f: &EntityFields, euler: [f32; 3]) -> String {
        match self {
            Self::X => format!("{:.4}", f.position[0]),
            Self::Y => format!("{:.4}", f.position[1]),
            Self::Z => format!("{:.4}", f.position[2]),
            Self::Yaw => format!("{:.3}", euler[0]),
            Self::Pitch => format!("{:.3}", euler[1]),
            Self::Roll => format!("{:.3}", euler[2]),
            Self::ScaleXy => format!("{:.4}", f.scale_xy),
            Self::ScaleZ => format!("{:.4}", f.scale_z),
            Self::Lod => format!("{:.2}", f.lod_dist),
            Self::ChildLod => format!("{:.2}", f.child_lod_dist),
            Self::Flags => f.flags.to_string(),
        }
    }
}

pub struct WorldView {
    state: Entity<AppState>,
    project: Entity<ProjectState>,
    viewport: Entity<ViewportView>,
    props: Entity<props::PropBrowser>,
    /// The drop-down open, by id.
    open: Option<&'static str>,
    view_tab: usize,
    selection_tab: usize,
    /// The entity flag groups unfolded, one bit each.
    flag_groups: u8,
    /// The selected path node link, and its three flag fields.
    link_sel: usize,
    link_fields: Vec<Entity<TextInput>>,
    /// A node waiting to be linked to the next path node picked.
    link_from: Option<athanor_world::items::ItemRef>,
    options_tab: usize,
    locate: Entity<TextInput>,
    multi_find: Entity<TextInput>,
    ymaps: Entity<TextInput>,
    model: Entity<TextInput>,
    grid: Entity<TextInput>,
    fields: Vec<(Field, Entity<TextInput>)>,
    /// The car generator editor's fields.
    cg_fields: Vec<(cargen::CgField, Entity<TextInput>)>,
    ll_fields: Vec<(lodlight::LlField, Entity<TextInput>)>,
    gb_fields: Vec<(grass::GbField, Entity<TextInput>)>,
    brush_fields: Vec<(grass::BrushField, Entity<TextInput>)>,
    /// Entity fields copied with Copy, for Paste.
    clipboard: Option<EntityFields>,
    /// The camera last written to the settings, so standing still writes nothing.
    saved_camera: Option<[f32; 5]>,
    dock: dock::DockState,
    /// The Selection panel's Interior page.
    mlo: interior::MloUi,
    /// The timecycle editor's state.
    tc: timecycle::TcEditor,
    _tick: Task<()>,
    _subs: Vec<gpui::Subscription>,
}

/// Three comma or space separated numbers.
fn parse_xyz(s: &str) -> Option<[f32; 3]> {
    let v: Vec<f32> = s
        .split([',', ' ', '\t'])
        .filter(|p| !p.is_empty())
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    match v[..] {
        [x, y, z] => Some([x, y, z]),
        [x, y] => Some([x, y, 0.0]),
        _ => None,
    }
}

impl WorldView {
    pub fn new(
        state: Entity<AppState>,
        project: Entity<ProjectState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let viewport = cx.new(|cx| ViewportView::new(state.clone(), cx));
        let input = |placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| TextInput::new(placeholder, cx))
        };
        let locate = input("X, Y, Z", cx);
        let multi_find = input("X, Y, Z, name; …", cx);
        let ymaps = input("ymap names, space separated", cx);
        let model = input("archetype name", cx);
        let grid = input("1.0", cx);
        let fields: Vec<_> = Field::ALL.iter().map(|&f| (f, input("", cx))).collect();
        let cg_fields: Vec<_> = cargen::CgField::ALL.iter().map(|&f| (f, input("", cx))).collect();
        let ll_fields: Vec<_> =
            lodlight::LlField::ALL.iter().map(|&f| (f, input("", cx))).collect();
        let link_fields: Vec<_> = (0..3).map(|_| input("", cx)).collect();
        let gb_fields: Vec<_> = grass::GbField::ALL.iter().map(|&f| (f, input("", cx))).collect();
        let brush_fields: Vec<_> =
            grass::BrushField::ALL.iter().map(|&f| (f, input("", cx))).collect();
        let w = state.read(cx).settings.world.clone();
        ymaps.update(cx, |i, cx| i.set_text(w.ymaps_to_load.clone(), cx));
        model.update(cx, |i, cx| i.set_text(w.model.clone(), cx));
        grid.update(cx, |i, cx| i.set_text(format!("{}", w.snap_grid), cx));

        let props = cx.new(|cx| props::PropBrowser::new(state.clone(), cx));

        let mut subs = vec![
            cx.subscribe(&props, |this, _, e: &props::PropEvent, cx| {
                let props::PropEvent::Place { hash, name } = e;
                log::info!("prop browser: adding {name}");
                this.viewport.update(cx, |v, cx| v.add_entity(*hash, cx));
            }),
            cx.subscribe_in(&viewport, window, |this, _, e: &ViewportEvent, _, cx| match e {
                ViewportEvent::Selection => {
                    this.link_pending(cx);
                    this.refresh_fields(cx);
                }
                ViewportEvent::Saved(files) => {
                    let files = files.clone();
                    this.project.update(cx, |p, cx| p.add_saved(&files, cx));
                }
            }),
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.observe(&project, |_, _, cx| cx.notify()),
        ];
        subs.push(cx.subscribe(&locate, |this, input, e: &InputEvent, cx| {
            if *e == InputEvent::Submit {
                this.locate(input.read(cx).text().to_string(), cx);
            }
        }));
        subs.push(cx.subscribe(&multi_find, |this, input, e: &InputEvent, cx| {
            if *e == InputEvent::Submit {
                this.add_markers(input.read(cx).text().to_string(), cx);
                input.update(cx, |i, cx| i.clear(cx));
            }
        }));
        subs.push(cx.subscribe(&ymaps, |this, input, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Submit | InputEvent::Changed) {
                let text = input.read(cx).text().to_string();
                this.set(cx, move |s| s.world.ymaps_to_load = text);
            }
        }));
        subs.push(cx.subscribe(&model, |this, input, e: &InputEvent, cx| {
            if *e == InputEvent::Submit {
                let text = input.read(cx).text().trim().to_string();
                this.set(cx, move |s| s.world.model = text);
            }
        }));
        subs.push(cx.subscribe(&grid, |this, input, e: &InputEvent, cx| {
            // As it is typed; a number under way ("0.") is not a size yet.
            if matches!(e, InputEvent::Submit | InputEvent::Changed)
                && let Ok(v) = input.read(cx).text().trim().parse::<f32>()
                && v > 0.
            {
                this.set(cx, move |s| s.world.snap_grid = v);
            }
        }));
        for input in &link_fields {
            subs.push(cx.subscribe(input, |this, _, e: &InputEvent, cx| match e {
                InputEvent::Submit => this.apply_link_flags(cx),
                InputEvent::Cancel => this.refresh_fields(cx),
                InputEvent::Changed => {}
            }));
        }
        for (field, input) in &gb_fields {
            let field = *field;
            subs.push(cx.subscribe(input, move |this, input, e: &InputEvent, cx| match e {
                InputEvent::Submit => {
                    let text = input.read(cx).text().to_string();
                    this.apply_gb_field(field, &text, cx);
                }
                InputEvent::Cancel => this.refresh_fields(cx),
                InputEvent::Changed => {}
            }));
        }
        for (field, input) in &brush_fields {
            let field = *field;
            subs.push(cx.subscribe(input, move |this, input, e: &InputEvent, cx| match e {
                InputEvent::Submit => {
                    let text = input.read(cx).text().to_string();
                    this.apply_brush_field(field, &text, cx);
                }
                InputEvent::Cancel => this.refresh_fields(cx),
                InputEvent::Changed => {}
            }));
        }
        for (field, input) in &ll_fields {
            let field = *field;
            subs.push(cx.subscribe(input, move |this, input, e: &InputEvent, cx| match e {
                InputEvent::Submit => {
                    let text = input.read(cx).text().to_string();
                    this.apply_ll_field(field, &text, cx);
                }
                InputEvent::Cancel => this.refresh_fields(cx),
                InputEvent::Changed => {}
            }));
        }
        for (field, input) in &cg_fields {
            let field = *field;
            subs.push(cx.subscribe(input, move |this, input, e: &InputEvent, cx| match e {
                InputEvent::Submit => {
                    let text = input.read(cx).text().to_string();
                    this.apply_cg_field(field, &text, cx);
                }
                InputEvent::Cancel => this.refresh_fields(cx),
                InputEvent::Changed => {}
            }));
        }
        for (field, input) in &fields {
            let field = *field;
            subs.push(cx.subscribe(input, move |this, input, e: &InputEvent, cx| match e {
                InputEvent::Submit => {
                    let text = input.read(cx).text().trim().to_string();
                    this.apply_field(field, &text, cx);
                }
                InputEvent::Cancel => this.refresh_fields(cx),
                InputEvent::Changed => {}
            }));
        }

        let mlo = interior::MloUi::new(cx, &mut subs);

        let tick = cx.spawn(async move |this, cx| {
            let mut n = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                n = n.wrapping_add(1);
                if this.update(cx, |this, cx| this.tick(n, cx)).is_err() {
                    break;
                }
            }
        });
        let (tc, tc_subs) = timecycle::TcEditor::new(cx);
        subs.extend(tc_subs);
        // Panel windows left open last time open again once this view exists.
        cx.spawn(async move |this, cx| {
            this.update(cx, |w, cx| w.sync_windows(cx)).ok();
        })
        .detach();

        Self {
            state,
            project,
            viewport,
            props,
            open: None,
            view_tab: 0,
            selection_tab: 0,
            flag_groups: 1,
            link_sel: 0,
            link_fields,
            link_from: None,
            options_tab: 0,
            locate,
            multi_find,
            ymaps,
            model,
            grid,
            fields,
            cg_fields,
            ll_fields,
            gb_fields,
            brush_fields,
            clipboard: None,
            saved_camera: None,
            dock: dock::DockState::default(),
            mlo,
            tc,
            _tick: tick,
            _subs: subs,
        }
    }

    pub fn viewport(&self) -> &Entity<ViewportView> {
        &self.viewport
    }

    fn settings<'a>(&self, cx: &'a App) -> &'a Settings {
        &self.state.read(cx).settings
    }

    fn set(&self, cx: &mut App, f: impl FnOnce(&mut Settings)) {
        self.state.update(cx, |s, cx| s.update_settings(cx, f));
    }

    /// Runs ten times a second: the clock, the saved camera and the status bar.
    fn tick(&mut self, n: u32, cx: &mut Context<Self>) {
        let w = &self.state.read(cx).settings.world;
        if w.time_running && w.time_speed > 0.0 {
            // Game minutes per real second, a tenth of a second at a time.
            let hours = w.time_speed / 60.0 * 0.1;
            self.state.update(cx, |s, cx| s.update_quietly(cx, |st| st.world.advance_time(hours)));
            let h = self.state.read(cx).settings.world.time_of_day;
            self.viewport.read(cx).with(|vp| bridge::set_time_of_day(vp, h));
        }
        if n.is_multiple_of(10) && self.state.read(cx).settings.world.save_position {
            let vp = self.viewport.read(cx);
            if vp.is_world_ready()
                && let Some(c) = vp.camera()
            {
                let now = [c.position.x, c.position.y, c.position.z, c.yaw, c.pitch];
                let moved = self
                    .saved_camera
                    .is_none_or(|s| s.iter().zip(now).any(|(a, b)| (a - b).abs() > 0.5));
                if moved {
                    self.saved_camera = Some(now);
                    self.state.update(cx, |s, cx| {
                        s.update_quietly(cx, |st| {
                            st.world.last_position = Some([now[0], now[1], now[2]]);
                            st.world.last_yaw_pitch = Some([now[3], now[4]]);
                        })
                    });
                }
            }
        }
        if n.is_multiple_of(3) && self.props_shown(cx) {
            let vp = self.viewport.read(cx);
            let notice = vp.notice().unwrap_or_default().to_string();
            // The archetypes the world has now, a project's among them.
            let fresh = vp
                .with(athanor_render::Viewport::archetypes)
                .flatten()
                .filter(|(v, _)| self.props.read(cx).is_stale(*v))
                .and_then(|(v, world)| Some((v, athanor_world::Assets { world, ..vp.assets()? })));
            self.props.update(cx, |p, cx| {
                p.set_status(&notice, cx);
                if let Some((v, assets)) = fresh {
                    p.set_assets(assets, v, cx);
                }
            });
        }
        if n.is_multiple_of(2) {
            cx.notify();
        }
    }

    fn apply_cg_field(&mut self, field: cargen::CgField, text: &str, cx: &mut Context<Self>) {
        let Some(it) = self.viewport.read(cx).item_selection() else { return };
        let Some(before) = it.editable else { return };
        let mut after = before;
        let mut text = std::borrow::Cow::Borrowed(text);
        if field == cargen::CgField::MatType
            && text.trim().parse::<u32>().is_err()
            && let Some(names) = &it.materials
        {
            match material_index(names, &text) {
                Ok(i) => text = i.to_string().into(),
                Err(e) => {
                    self.notice(e, cx);
                    self.refresh_fields(cx);
                    return;
                }
            }
        }
        if !field.apply(&mut after, &text) {
            self.notice(format!("{} did not parse", field.label()), cx);
            self.refresh_fields(cx);
            return;
        }
        self.viewport.update(cx, |v, cx| v.edit_item(it.item, before, after, cx));
    }

    fn apply_ll_field(&mut self, field: lodlight::LlField, text: &str, cx: &mut Context<Self>) {
        let Some(it) = self.viewport.read(cx).item_selection() else { return };
        let Some(before) = it.lod_light else { return };
        let mut after = before;
        if !field.apply(&mut after, text) {
            self.notice(format!("{} did not parse", field.label()), cx);
            self.refresh_fields(cx);
            return;
        }
        self.viewport.update(cx, |v, cx| v.set_lod_light(it.item, before, after, cx));
    }

    /// Links the waiting node to the path node just picked.
    fn link_pending(&mut self, cx: &mut Context<Self>) {
        let Some(from) = self.link_from else { return };
        let Some(it) = self.viewport.read(cx).item_selection() else { return };
        if it.item.kind != athanor_world::items::ItemKind::Path || it.item == from {
            return;
        }
        self.link_from = None;
        self.viewport.update(cx, |v, cx| v.add_path_link(from, it.item, cx));
    }

    fn apply_link_flags(&mut self, cx: &mut Context<Self>) {
        let Some(it) = self.viewport.read(cx).item_selection() else { return };
        let Some(link) = it.path_links.get(self.link_sel) else { return };
        let mut flags = link.flags;
        for (i, input) in self.link_fields.iter().enumerate() {
            match input.read(cx).text().trim().parse::<u8>() {
                Ok(v) => flags[i] = v,
                Err(_) => {
                    self.notice(format!("Link flags {i} did not parse"), cx);
                    self.refresh_fields(cx);
                    return;
                }
            }
        }
        let (item, ix) = (it.item, self.link_sel);
        self.viewport.update(cx, |v, cx| v.set_path_link(item, ix, flags, cx));
    }

    fn apply_gb_field(&mut self, field: grass::GbField, text: &str, cx: &mut Context<Self>) {
        let Some(it) = self.viewport.read(cx).item_selection() else { return };
        let Some(mut g) = it.grass else { return };
        if !field.apply(&mut g, text) {
            self.notice(format!("{} did not parse", field.label()), cx);
            self.refresh_fields(cx);
            return;
        }
        self.viewport.update(cx, |v, cx| v.set_grass_batch(it.item, g, cx));
    }

    fn apply_brush_field(&mut self, field: grass::BrushField, text: &str, cx: &mut Context<Self>) {
        let mut tool = self.viewport.read(cx).grass_tool();
        if !field.apply(&mut tool, text) {
            self.notice(format!("{} did not parse", field.label()), cx);
        }
        self.viewport.update(cx, |v, cx| v.set_grass_tool(tool, cx));
        self.refresh_fields(cx);
    }

    fn refresh_fields(&mut self, cx: &mut Context<Self>) {
        let links = self.viewport.read(cx).item_selection().map(|i| i.path_links);
        let links = links.unwrap_or_default();
        self.link_sel = self.link_sel.min(links.len().saturating_sub(1));
        let flags = links.get(self.link_sel).map(|l| l.flags);
        for (i, input) in self.link_fields.iter().enumerate() {
            let text = flags.map(|f| f[i].to_string()).unwrap_or_default();
            input.update(cx, |inp, cx| {
                if inp.text() != text {
                    inp.set_text(text, cx);
                }
            });
        }
        let batch = self.viewport.read(cx).item_selection().and_then(|i| i.grass);
        for (field, input) in &self.gb_fields {
            let text = batch.as_ref().map(|g| field.show(g)).unwrap_or_default();
            input.update(cx, |i, cx| {
                if i.text() != text {
                    i.set_text(text, cx);
                }
            });
        }
        let tool = self.viewport.read(cx).grass_tool();
        for (field, input) in &self.brush_fields {
            let text = field.show(&tool);
            input.update(cx, |i, cx| {
                if i.text() != text {
                    i.set_text(text, cx);
                }
            });
        }
        let light = self.viewport.read(cx).item_selection().and_then(|i| i.lod_light);
        for (field, input) in &self.ll_fields {
            let text = light.as_ref().map(|l| field.show(l)).unwrap_or_default();
            input.update(cx, |i, cx| {
                if i.text() != text {
                    i.set_text(text, cx);
                }
            });
        }
        let sel_item = self.viewport.read(cx).item_selection();
        let materials = sel_item.as_ref().and_then(|i| i.materials.clone());
        let item = sel_item.and_then(|i| i.editable);
        for (field, input) in &self.cg_fields {
            let mut text = item.as_ref().map(|d| field.show(d)).unwrap_or_default();
            // A collision material shows by its name; a name or a number applies.
            if field == &cargen::CgField::MatType
                && let Some(n) =
                    text.parse::<usize>().ok().and_then(|i| materials.as_ref()?.get(i).cloned())
            {
                text = n;
            }
            input.update(cx, |i, cx| {
                if i.text() != text {
                    i.set_text(text, cx);
                }
            });
        }
        let sel = self.viewport.read(cx).selection();
        for (field, input) in &self.fields {
            let text = match &sel {
                Some(s) => field.show(&s.fields, euler_deg(s.fields.rotation, s.is_mlo)),
                None => String::new(),
            };
            input.update(cx, |i, cx| {
                if i.text() != text {
                    i.set_text(text, cx);
                }
            });
        }
        cx.notify();
    }

    fn apply_field(&mut self, field: Field, text: &str, cx: &mut Context<Self>) {
        let Some(sel) = self.viewport.read(cx).selection() else { return };
        let mut f = sel.fields;
        let mut euler = euler_deg(f.rotation, sel.is_mlo);
        let ok = if field == Field::Flags {
            let parsed = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => text.parse().ok(),
            };
            parsed.map(|v| f.flags = v).is_some()
        } else if let Ok(v) = text.parse::<f32>()
            && v.is_finite()
        {
            match field {
                Field::X => f.position[0] = v,
                Field::Y => f.position[1] = v,
                Field::Z => f.position[2] = v,
                Field::Yaw => euler[0] = v,
                Field::Pitch => euler[1] = v,
                Field::Roll => euler[2] = v,
                Field::ScaleXy => f.scale_xy = v,
                Field::ScaleZ => f.scale_z = v,
                Field::Lod => f.lod_dist = v.max(0.0),
                Field::ChildLod => f.child_lod_dist = v.max(0.0),
                Field::Flags => {}
            }
            if matches!(field, Field::Yaw | Field::Pitch | Field::Roll) {
                f.rotation = from_euler_deg(euler, sel.is_mlo);
            }
            true
        } else {
            false
        };
        if ok {
            self.viewport.update(cx, |v, cx| v.edit_selected(f, cx));
        }
        self.refresh_fields(cx);
    }

    fn locate(&mut self, text: String, cx: &mut Context<Self>) {
        match parse_xyz(&text) {
            Some(p) => {
                self.viewport.read(cx).go_to(p);
                self.notice(format!("Moved to {:.1}, {:.1}, {:.1}", p[0], p[1], p[2]), cx);
            }
            None => self.notice("Type a position as X, Y, Z", cx),
        }
    }

    /// Adds markers from lines of `x, y, z, name`, separated by semicolons or new lines.
    fn add_markers(&mut self, text: String, cx: &mut Context<Self>) {
        let mut added = Vec::new();
        for line in text.split([';', '\n']) {
            let parts: Vec<&str> = line.splitn(4, ',').map(str::trim).collect();
            if parts.len() < 3 {
                continue;
            }
            let nums: Option<Vec<f32>> = parts[..3].iter().map(|p| p.parse().ok()).collect();
            let Some(n) = nums else { continue };
            let name = parts.get(3).map_or_else(
                || format!("{:.0}, {:.0}, {:.0}", n[0], n[1], n[2]),
                |s| (*s).to_string(),
            );
            added.push(Marker { name, position: [n[0], n[1], n[2]] });
        }
        let n = added.len();
        self.set(cx, move |s| s.world.markers.extend(added));
        self.notice(format!("Added {n} marker{}", if n == 1 { "" } else { "s" }), cx);
    }

    fn add_marker_here(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.viewport.read(cx).camera() else { return };
        let p = [c.position.x, c.position.y, c.position.z];
        let name = format!("{:.0}, {:.0}, {:.0}", p[0], p[1], p[2]);
        self.set(cx, move |s| s.world.markers.push(Marker { name, position: p }));
    }

    fn add_marker_selection(&mut self, cx: &mut Context<Self>) {
        let Some(sel) = self.viewport.read(cx).selection() else {
            self.notice("Nothing is selected", cx);
            return;
        };
        let m = Marker { name: sel.archetype_name.clone(), position: sel.fields.position };
        self.set(cx, move |s| s.world.markers.push(m));
    }

    fn notice(&self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        self.viewport.update(cx, |v, cx| v.set_notice(text, cx));
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        match self.viewport.read(cx).selection() {
            Some(s) => {
                self.clipboard = Some(s.fields);
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(format!(
                    "{}, {:.4}, {:.4}, {:.4}",
                    s.archetype_name,
                    s.fields.position[0],
                    s.fields.position[1],
                    s.fields.position[2]
                )));
                self.notice(format!("Copied {}", s.archetype_name), cx);
            }
            None => self.notice("Nothing is selected", cx),
        }
    }

    /// Pastes the copied entity's placement onto the selection. Adding a new entity waits on
    /// the engine.
    fn paste(&mut self, cx: &mut Context<Self>) {
        let (Some(from), Some(sel)) = (self.clipboard, self.viewport.read(cx).selection()) else {
            self.notice("Copy an entity, then select the one to paste onto", cx);
            return;
        };
        let mut f = sel.fields;
        f.position = from.position;
        f.rotation = from.rotation;
        f.scale_xy = from.scale_xy;
        f.scale_z = from.scale_z;
        self.viewport.update(cx, |v, cx| v.edit_selected(f, cx));
    }

    /// Places another of the selected entity's archetype; with nothing selected, opens the prop
    /// browser to pick one.
    fn add_entity(&mut self, cx: &mut Context<Self>) {
        match self.viewport.read(cx).selection() {
            Some(s) => {
                self.viewport.update(cx, |v, cx| v.add_entity(s.fields.archetype, cx));
            }
            None => self.show_props(cx),
        }
    }

    pub fn save(&mut self, cx: &mut Context<Self>) {
        let dir = crate::ui::viewport::project_dir(&self.state, cx);
        self.viewport.update(cx, |v, cx| v.save(dir, cx));
        if self.project.read(cx).project.as_ref().is_some_and(|p| p.path.is_some()) {
            self.project.update(cx, |p, cx| p.save_project(cx));
        }
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.open = None;
        cx.notify();
    }

    fn toggle_menu(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.open = if self.open == Some(id) { None } else { Some(id) };
        cx.notify();
    }

    /// The left and right halves of the status bar.
    pub fn status(&self, cx: &App) -> (String, String) {
        let vp = self.viewport.read(cx);
        let left = vp
            .notice()
            .map(str::to_string)
            .or_else(|| vp.load_line())
            .or_else(|| vp.load_summary().map(str::to_string))
            .unwrap_or_else(|| "Ready".into());
        (left, vp.stats_line())
    }

    pub fn shows_status_bar(&self, cx: &App) -> bool {
        self.settings(cx).world.status_bar
    }
}

impl Render for WorldView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.global::<Theme>().clone();
        let w = self.settings(cx).world.clone();
        let toolbar = w.toolbar.then(|| self.toolbar(&t, cx));
        let dock = self.dock_view(athanor_dock::TreeId::Main, &w, &t, window, cx);
        div()
            .id("world")
            .key_context("World")
            .size_full()
            .flex()
            .flex_col()
            .children(toolbar)
            .child(div().flex_1().min_h_0().child(dock))
    }
}

/// The materials.dat index of a material typed by name: the exact name (case ignored), else the
/// one name that contains it. Otherwise a message naming a few of the names it could be.
fn material_index(names: &[String], text: &str) -> Result<usize, String> {
    let want = text.trim().to_ascii_uppercase();
    if want.is_empty() {
        return Err("Type a material name or number".into());
    }
    if let Some(i) = names.iter().position(|n| n.eq_ignore_ascii_case(&want)) {
        return Ok(i);
    }
    let hits: Vec<usize> =
        (0..names.len()).filter(|&i| names[i].to_ascii_uppercase().contains(&want)).collect();
    match hits.as_slice() {
        [i] => Ok(*i),
        [] => Err(format!("No material is named like {}", text.trim())),
        _ => {
            let some: Vec<&str> = hits.iter().take(6).map(|&i| names[i].as_str()).collect();
            let more = if hits.len() > 6 {
                format!(" and {} more", hits.len() - 6)
            } else {
                String::new()
            };
            Err(format!("{} materials match: {}{more}", hits.len(), some.join(", ")))
        }
    }
}

#[cfg(test)]
mod material_tests {
    #[test]
    fn material_by_name() {
        let names: Vec<String> = ["DEFAULT", "CONCRETE", "CONCRETE_POTHOLE", "GRASS"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(super::material_index(&names, "concrete"), Ok(1));
        assert_eq!(super::material_index(&names, "pothole"), Ok(2));
        assert_eq!(super::material_index(&names, "gra"), Ok(3));
        assert!(super::material_index(&names, "conc").is_err());
        assert!(super::material_index(&names, "lava").is_err());
    }
}
