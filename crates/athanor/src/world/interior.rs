//! The Selection panel's Interior page: the rooms, portals and entity sets of the interior the
//! selection is in or is, edited as CodeWalker's MLO room, portal and entity set panels edit
//! them, with where the selected entity sits and buttons to move it.

use std::sync::Arc;

use athanor_formats::mlo::{MloContents, Place, PortalFields, RoomFields};
use athanor_theme::Theme;
use athanor_world::EntityRef;
use athanor_world::edit::{InteriorView, MloOp};
use gpui::{Context, Div, Entity, SharedString, Window, div, prelude::*, px};

use super::WorldView;
use crate::project::ytyp::{float_text, hash_text, parse_float, parse_hash, parse_vec3, vec3_text};
use crate::ui::form::{caption, hint, info_line, labelled, tabs};
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::widgets::{ButtonStyle, button, field};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RoomField {
    Name,
    BbMin,
    BbMax,
    Blend,
    Timecycle,
    Timecycle2,
    Flags,
    Floor,
    ExteriorDepth,
}

impl RoomField {
    const ALL: [Self; 9] = [
        Self::Name,
        Self::BbMin,
        Self::BbMax,
        Self::Blend,
        Self::Timecycle,
        Self::Timecycle2,
        Self::Flags,
        Self::Floor,
        Self::ExteriorDepth,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::BbMin => "BB min",
            Self::BbMax => "BB max",
            Self::Blend => "Blend",
            Self::Timecycle => "Timecycle",
            Self::Timecycle2 => "Timecycle 2",
            Self::Flags => "Flags",
            Self::Floor => "Floor ID",
            Self::ExteriorDepth => "Exterior vis depth",
        }
    }

    fn show(self, r: &RoomFields, name_of: &dyn Fn(u32) -> Option<String>) -> String {
        match self {
            Self::Name => r.name.clone(),
            Self::BbMin => vec3_text(r.bb_min),
            Self::BbMax => vec3_text(r.bb_max),
            Self::Blend => float_text(r.blend),
            Self::Timecycle => hash_text(r.timecycle, name_of(r.timecycle).as_deref()),
            Self::Timecycle2 => {
                hash_text(r.secondary_timecycle, name_of(r.secondary_timecycle).as_deref())
            }
            Self::Flags => r.flags.to_string(),
            Self::Floor => r.floor_id.to_string(),
            Self::ExteriorDepth => r.exterior_visibility_depth.to_string(),
        }
    }

    /// Sets the field from text; returns a name the text hashed.
    fn apply(self, r: &mut RoomFields, text: &str) -> Result<Option<(u32, String)>, String> {
        match self {
            Self::Name => r.name = text.trim().to_string(),
            Self::BbMin => r.bb_min = parse_vec3(text)?,
            Self::BbMax => r.bb_max = parse_vec3(text)?,
            Self::Blend => r.blend = parse_float(text)?,
            Self::Timecycle | Self::Timecycle2 => {
                let (h, n) = parse_hash(text);
                if self == Self::Timecycle {
                    r.timecycle = h;
                } else {
                    r.secondary_timecycle = h;
                }
                return Ok(n.map(|n| (h, n)));
            }
            Self::Flags => r.flags = parse_uint(text)?,
            Self::Floor => r.floor_id = parse_int(text)?,
            Self::ExteriorDepth => r.exterior_visibility_depth = parse_int(text)?,
        }
        Ok(None)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PortalField {
    From,
    To,
    Flags,
    Mirror,
    Opacity,
    Audio,
    Corners,
}

impl PortalField {
    const ALL: [Self; 7] = [
        Self::From,
        Self::To,
        Self::Flags,
        Self::Mirror,
        Self::Opacity,
        Self::Audio,
        Self::Corners,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::From => "Room from",
            Self::To => "Room to",
            Self::Flags => "Flags",
            Self::Mirror => "Mirror priority",
            Self::Opacity => "Opacity",
            Self::Audio => "Audio occlusion",
            Self::Corners => "Corners",
        }
    }

    fn show(self, p: &PortalFields) -> String {
        match self {
            Self::From => p.room_from.to_string(),
            Self::To => p.room_to.to_string(),
            Self::Flags => p.flags.to_string(),
            Self::Mirror => p.mirror_priority.to_string(),
            Self::Opacity => p.opacity.to_string(),
            Self::Audio => p.audio_occlusion.to_string(),
            Self::Corners => p.corners.iter().map(|c| vec3_text(*c)).collect::<Vec<_>>().join("; "),
        }
    }

    fn apply(self, p: &mut PortalFields, text: &str) -> Result<(), String> {
        match self {
            Self::From => p.room_from = parse_uint(text)?,
            Self::To => p.room_to = parse_uint(text)?,
            Self::Flags => p.flags = parse_uint(text)?,
            Self::Mirror => p.mirror_priority = parse_uint(text)?,
            Self::Opacity => p.opacity = parse_uint(text)?,
            Self::Audio => p.audio_occlusion = parse_uint(text)?,
            Self::Corners => {
                let c: Vec<[f32; 3]> = text
                    .split([';', '\n'])
                    .filter(|s| !s.trim().is_empty())
                    .map(parse_vec3)
                    .collect::<Result<_, _>>()?;
                if c.len() < 3 {
                    return Err("a portal needs at least 3 corners, split by ;".into());
                }
                p.corners = c;
            }
        }
        Ok(())
    }
}

fn parse_uint(text: &str) -> Result<u32, String> {
    let s = text.trim();
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
    .ok_or_else(|| format!("\"{s}\" is not a whole number"))
}

fn parse_int(text: &str) -> Result<i32, String> {
    let s = text.trim();
    s.parse().map_err(|_| format!("\"{s}\" is not a whole number"))
}

/// The Interior page's state.
pub(super) struct MloUi {
    page: usize,
    room: usize,
    portal: usize,
    set: usize,
    room_fields: Vec<(RoomField, Entity<TextInput>)>,
    portal_fields: Vec<(PortalField, Entity<TextInput>)>,
    set_name: Entity<TextInput>,
    /// What the fields were last filled from.
    shown: Option<(EntityRef, usize, usize, usize, usize)>,
}

impl MloUi {
    pub(super) fn new(cx: &mut Context<WorldView>, subs: &mut Vec<gpui::Subscription>) -> Self {
        let input = |cx: &mut Context<WorldView>| cx.new(|cx| TextInput::new("", cx));
        let room_fields: Vec<_> = RoomField::ALL.iter().map(|&f| (f, input(cx))).collect();
        let portal_fields: Vec<_> = PortalField::ALL.iter().map(|&f| (f, input(cx))).collect();
        let set_name = cx.new(|cx| TextInput::new("entity set name", cx));
        for (f, i) in &room_fields {
            let f = *f;
            subs.push(cx.subscribe(i, move |this, input, e: &InputEvent, cx| match e {
                InputEvent::Submit => {
                    let text = input.read(cx).text().to_string();
                    this.apply_room_field(f, &text, cx);
                }
                InputEvent::Cancel => this.mlo.shown = None,
                InputEvent::Changed => {}
            }));
        }
        for (f, i) in &portal_fields {
            let f = *f;
            subs.push(cx.subscribe(i, move |this, input, e: &InputEvent, cx| match e {
                InputEvent::Submit => {
                    let text = input.read(cx).text().to_string();
                    this.apply_portal_field(f, &text, cx);
                }
                InputEvent::Cancel => this.mlo.shown = None,
                InputEvent::Changed => {}
            }));
        }
        subs.push(cx.subscribe(&set_name, |this, input, e: &InputEvent, cx| match e {
            InputEvent::Submit => {
                let text = input.read(cx).text().to_string();
                this.apply_set_name(&text, cx);
            }
            InputEvent::Cancel => this.mlo.shown = None,
            InputEvent::Changed => {}
        }));
        Self {
            page: 0,
            room: 0,
            portal: 0,
            set: 0,
            room_fields,
            portal_fields,
            set_name,
            shown: None,
        }
    }
}

impl WorldView {
    fn interior_view(&self, cx: &gpui::App) -> Option<Arc<InteriorView>> {
        self.viewport.read(cx).selection()?.interior
    }

    fn mlo_op(&mut self, op: MloOp, cx: &mut Context<Self>) {
        let Some(v) = self.interior_view(cx) else {
            self.notice("Select an interior or one of its entities first", cx);
            return;
        };
        let r = v.child.and_then(|k| EntityRef::interior(v.instance.ymap, v.instance.index, k));
        let r = r.unwrap_or(v.instance);
        self.mlo.shown = None;
        self.viewport.update(cx, |vp, cx| vp.mlo_edit(r, op, cx));
    }

    fn apply_room_field(&mut self, f: RoomField, text: &str, cx: &mut Context<Self>) {
        let Some(v) = self.interior_view(cx) else { return };
        let i = self.mlo.room;
        let Some(mut r) = v.contents.rooms.get(i).cloned() else { return };
        match f.apply(&mut r, text) {
            Ok(learned) => {
                if let Some((h, n)) = learned {
                    self.project.update(cx, |p, _| p.learn_name(h, n));
                }
                self.mlo_op(MloOp::SetRoom(i, r), cx);
            }
            Err(e) => {
                self.notice(format!("{}: {e}", f.label()), cx);
                self.mlo.shown = None;
            }
        }
    }

    fn apply_portal_field(&mut self, f: PortalField, text: &str, cx: &mut Context<Self>) {
        let Some(v) = self.interior_view(cx) else { return };
        let i = self.mlo.portal;
        let Some(mut p) = v.contents.portals.get(i).cloned() else { return };
        match f.apply(&mut p, text) {
            Ok(()) => self.mlo_op(MloOp::SetPortal(i, p), cx),
            Err(e) => {
                self.notice(format!("{}: {e}", f.label()), cx);
                self.mlo.shown = None;
            }
        }
    }

    fn apply_set_name(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(v) = self.interior_view(cx) else { return };
        if self.mlo.set >= v.contents.sets.len() {
            return;
        }
        let (h, n) = parse_hash(text);
        if let Some(n) = n {
            self.project.update(cx, |p, _| p.learn_name(h, n));
        }
        self.mlo_op(MloOp::SetSetName(self.mlo.set, h), cx);
    }

    /// Fills the fields from the interior when it or the picked room, portal or set changed.
    fn refresh_mlo_fields(&mut self, v: &InteriorView, cx: &mut Context<Self>) {
        let c = &v.contents;
        self.mlo.room = self.mlo.room.min(c.rooms.len().saturating_sub(1));
        self.mlo.portal = self.mlo.portal.min(c.portals.len().saturating_sub(1));
        self.mlo.set = self.mlo.set.min(c.sets.len().saturating_sub(1));
        let key = (
            v.instance,
            Arc::as_ptr(&v.contents) as usize,
            self.mlo.room,
            self.mlo.portal,
            self.mlo.set,
        );
        if self.mlo.shown == Some(key) {
            return;
        }
        self.mlo.shown = Some(key);
        let ps = self.project.read(cx);
        let names = |h: u32| ps.name_of(h);
        let room: Vec<String> = self
            .mlo
            .room_fields
            .iter()
            .map(|(f, _)| c.rooms.get(self.mlo.room).map(|r| f.show(r, &names)).unwrap_or_default())
            .collect();
        let set = c
            .sets
            .get(self.mlo.set)
            .map(|s| hash_text(s.name, ps.name_of(s.name).as_deref()))
            .unwrap_or_default();
        let set_text = set;
        let portal: Vec<String> = self
            .mlo
            .portal_fields
            .iter()
            .map(|(f, _)| c.portals.get(self.mlo.portal).map(|p| f.show(p)).unwrap_or_default())
            .collect();
        let put = |input: &Entity<TextInput>, text: String, cx: &mut Context<Self>| {
            input.update(cx, |i, cx| {
                if i.text() != text {
                    i.set_text(text, cx);
                }
            });
        };
        let inputs: Vec<Entity<TextInput>> =
            self.mlo.room_fields.iter().map(|(_, i)| i.clone()).collect();
        for (i, t) in inputs.iter().zip(room) {
            put(i, t, cx);
        }
        let inputs: Vec<Entity<TextInput>> =
            self.mlo.portal_fields.iter().map(|(_, i)| i.clone()).collect();
        for (i, t) in inputs.iter().zip(portal) {
            put(i, t, cx);
        }
        let s = self.mlo.set_name.clone();
        put(&s, set_text, cx);
    }

    /// A row of a list that picks an item when clicked.
    fn mlo_row(
        &self,
        id: String,
        text: String,
        on: bool,
        pick: impl Fn(&mut WorldView) + 'static,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        div()
            .id(SharedString::from(id))
            .px(px(6.))
            .py(px(2.))
            .rounded(t.radius_small)
            .text_size(t.small_size)
            .cursor_pointer()
            .truncate()
            .when(on, |d| d.bg(t.selected).text_color(t.text))
            .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.hover)))
            .child(text)
            .on_click(cx.listener(move |this, _, _, cx| {
                pick(this);
                this.mlo.shown = None;
                cx.notify();
            }))
            .into_any_element()
    }

    /// Buttons that move the selected entity into each room (or set).
    fn mlo_move_buttons(&self, v: &InteriorView, t: &Theme, cx: &mut Context<Self>) -> Div {
        let c = &v.contents;
        let Some(k) = v.child else { return div() };
        let mut rooms = div().flex().flex_wrap().gap(px(4.));
        for (i, r) in c.rooms.iter().enumerate() {
            let here = v.place == Some(Place::Room(i));
            let style = if here { ButtonStyle::Secondary } else { ButtonStyle::Ghost };
            rooms = rooms.child(
                button(
                    SharedString::from(format!("mlo-mv-room-{i}")),
                    format!("{i}: {}", r.name),
                    style,
                    t,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mlo_op(MloOp::MoveEntity(k, Place::Room(i)), cx)
                })),
            );
        }
        let mut sets = div().flex().flex_wrap().gap(px(4.));
        let ps = self.project.read(cx);
        let room_now = match v.place {
            Some(Place::Room(r)) => r as u32,
            Some(Place::Set(_, r)) => r,
            _ => 0,
        };
        for (i, s) in c.sets.iter().enumerate() {
            let here = matches!(v.place, Some(Place::Set(x, _)) if x == i);
            let style = if here { ButtonStyle::Secondary } else { ButtonStyle::Ghost };
            let label = hash_text(s.name, ps.name_of(s.name).as_deref());
            sets = sets.child(
                button(SharedString::from(format!("mlo-mv-set-{i}")), label, style, t).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.mlo_op(MloOp::MoveEntity(k, Place::Set(i, room_now)), cx)
                    }),
                ),
            );
        }
        div()
            .flex()
            .flex_col()
            .child(caption("Move selected entity to room", t))
            .child(rooms)
            .when(!c.sets.is_empty(), |d| d.child(caption("Or to entity set", t)).child(sets))
    }

    pub(super) fn interior_tab(
        &mut self,
        v: &Arc<InteriorView>,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        self.refresh_mlo_fields(v, cx);
        let c: &MloContents = &v.contents;
        let where_text = match (v.child, v.place) {
            (None, _) => "the interior instance itself".to_string(),
            (Some(k), Some(Place::Room(r))) => {
                format!("entity {k}, room {r} ({})", c.rooms.get(r).map_or("", |r| r.name.as_str()))
            }
            (Some(k), Some(Place::Portal(p))) => format!("entity {k}, portal {p}"),
            (Some(k), Some(Place::Set(s, r))) => format!("entity {k}, entity set {s}, room {r}"),
            (Some(k), None) => format!("entity {k}, in no room (the game does not draw it)"),
        };
        let mut col = div()
            .flex()
            .flex_col()
            .pt(px(8.))
            .child(info_line("Interior", v.name.clone(), t))
            .child(info_line(
                "Contents",
                format!(
                    "{} entities, {} rooms, {} portals, {} entity sets",
                    c.child_count(),
                    c.rooms.len(),
                    c.portals.len(),
                    c.sets.len()
                ),
                t,
            ))
            .child(info_line("Selected", where_text, t))
            .when(v.unsaved, |d| d.child(hint("Interior changed: Save writes its .ytyp.", t)));
        col = col.child(self.mlo_move_buttons(v, t, cx));

        let w = cx.entity().downgrade();
        col = col.child(div().pt(px(8.)).child(tabs(
            "mlo-page",
            &["Rooms", "Portals", "Entity sets"],
            self.mlo.page,
            move |i, _, cx| {
                w.update(cx, |this, cx| {
                    this.mlo.page = i;
                    cx.notify();
                })
                .ok();
            },
            t,
        )));

        let mut list = div().flex().flex_col().pt(px(4.));
        let mut body = div().flex().flex_col().pt(px(6.));
        let actions = div().pt(px(6.)).flex().flex_wrap().gap(px(6.));
        let actions = match self.mlo.page {
            0 => {
                for (i, r) in c.rooms.iter().enumerate() {
                    let text = format!(
                        "{i}: {}  ({} entities, {} portals)",
                        if r.name.is_empty() { "(no name)" } else { &r.name },
                        r.attached.len(),
                        r.portal_count
                    );
                    list = list.child(self.mlo_row(
                        format!("mlo-room-{i}"),
                        text,
                        i == self.mlo.room,
                        move |this| this.mlo.room = i,
                        t,
                        cx,
                    ));
                }
                if !c.rooms.is_empty() {
                    for (f, input) in &self.mlo.room_fields {
                        body = body.child(labelled(f.label(), field(input, t, window, cx), t));
                    }
                }
                let room = self.mlo.room;
                let has = !c.rooms.is_empty();
                actions
                    .child(button("mlo-room-add", "New room", ButtonStyle::Secondary, t).on_click(
                        cx.listener(|this, _, _, cx| this.mlo_op(MloOp::AddRoom(None), cx)),
                    ))
                    .when(has, |d| {
                        d.child(
                            button("mlo-room-copy", "Copy room", ButtonStyle::Secondary, t)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.mlo_op(MloOp::AddRoom(Some(room)), cx)
                                })),
                        )
                        .child(
                            button("mlo-room-del", "Delete room", ButtonStyle::Danger, t).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.mlo_op(MloOp::RemoveRoom(room), cx)
                                }),
                            ),
                        )
                    })
            }
            1 => {
                for (i, p) in c.portals.iter().enumerate() {
                    let text = format!(
                        "{i}: room {} to {}  ({} corners, {} entities)",
                        p.room_from,
                        p.room_to,
                        p.corners.len(),
                        p.attached.len()
                    );
                    list = list.child(self.mlo_row(
                        format!("mlo-portal-{i}"),
                        text,
                        i == self.mlo.portal,
                        move |this| this.mlo.portal = i,
                        t,
                        cx,
                    ));
                }
                if !c.portals.is_empty() {
                    for (f, input) in &self.mlo.portal_fields {
                        body = body.child(labelled(f.label(), field(input, t, window, cx), t));
                    }
                    body = body.child(hint(
                        "Corners are x, y, z in the interior's own space, split by ; (usually four, going round).",
                        t,
                    ));
                }
                let portal = self.mlo.portal;
                let has = !c.portals.is_empty();
                actions
                    .child(
                        button("mlo-portal-add", "New portal", ButtonStyle::Secondary, t).on_click(
                            cx.listener(|this, _, _, cx| this.mlo_op(MloOp::AddPortal(None), cx)),
                        ),
                    )
                    .when(has, |d| {
                        d.child(
                            button("mlo-portal-copy", "Copy portal", ButtonStyle::Secondary, t)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.mlo_op(MloOp::AddPortal(Some(portal)), cx)
                                })),
                        )
                        .child(
                            button("mlo-portal-del", "Delete portal", ButtonStyle::Danger, t)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.mlo_op(MloOp::RemovePortal(portal), cx)
                                })),
                        )
                    })
            }
            _ => {
                let ps = self.project.read(cx);
                let names: Vec<String> = c
                    .sets
                    .iter()
                    .map(|s| hash_text(s.name, ps.name_of(s.name).as_deref()))
                    .collect();
                for (i, s) in c.sets.iter().enumerate() {
                    let text = format!("{i}: {}  ({} entities)", names[i], s.entities.len());
                    list = list.child(self.mlo_row(
                        format!("mlo-set-{i}"),
                        text,
                        i == self.mlo.set,
                        move |this| this.mlo.set = i,
                        t,
                        cx,
                    ));
                }
                if !c.sets.is_empty() {
                    body =
                        body.child(labelled("Name", field(&self.mlo.set_name, t, window, cx), t));
                }
                let set = self.mlo.set;
                let has = !c.sets.is_empty();
                actions
                    .child(
                        button("mlo-set-add", "New entity set", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let h = athanor_crypto::hash::joaat(b"newentityset");
                                this.project
                                    .update(cx, |p, _| p.learn_name(h, "newentityset".into()));
                                this.mlo_op(MloOp::AddSet(h), cx)
                            })),
                    )
                    .when(has, |d| {
                        d.child(
                            button("mlo-set-del", "Delete entity set", ButtonStyle::Danger, t)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.mlo_op(MloOp::RemoveSet(set), cx)
                                })),
                        )
                    })
            }
        };
        col = col
            .child(div().id("mlo-list").max_h(px(220.)).overflow_y_scroll().child(list))
            .child(body)
            .child(actions);
        col = col.child(caption("Interior", t)).child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .child(button("mlo-bounds", "Fit room bounds", ButtonStyle::Secondary, t).on_click(
                    cx.listener(|this, _, _, cx| this.mlo_op(MloOp::RecomputeBounds, cx)),
                ))
                .child(
                    button("mlo-save", "Save", ButtonStyle::Primary, t)
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                ),
        );
        if !v.problems.is_empty() {
            col = col.child(caption("Problems", t));
            for p in &v.problems {
                col =
                    col.child(div().text_size(t.small_size).text_color(t.danger).child(p.clone()));
            }
        }
        col.child(hint(
            "Edits change the interior's definition, so every placement shows them. Add (Insert) with the interior or one of its entities selected, or with the camera inside one of its rooms, puts the new entity in the room it lands in. Delete removes an interior entity from the interior. Room bounds and portal corners are in the interior's own space; Fit room bounds sizes each room to the entities in it and the interior to its rooms.",
            t,
        ))
    }
}
