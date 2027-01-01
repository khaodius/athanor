//! The world view's toolbar, CodeWalker's in order: new, open, save; the selection mode;
//! move, rotate and scale with their space and snapping; undo and redo; the selection and
//! project windows; add, delete, copy and paste; the camera mode.

use athanor_settings::{CameraMode, Gizmo, SelectionMode, SnapMode, TransformSpace};
use athanor_theme::Theme;
use gpui::{AnyElement, App, Context, Window, div, prelude::*, px};

use super::{WorldEvent, WorldView};
use crate::project::file::FileKind;
use crate::ui::form::{tool, tool_separator};
use crate::ui::icons::Icon;
use crate::ui::widgets::{MenuItem, Tooltip, menu};

type Act = fn(&mut WorldView, &mut Context<WorldView>);

impl WorldView {
    /// A menu item that runs `f` on this view.
    fn item(
        &self,
        label: impl Into<gpui::SharedString>,
        f: impl Fn(&mut WorldView, &mut Context<WorldView>) + 'static,
        cx: &Context<Self>,
    ) -> MenuItem {
        let w = cx.entity().downgrade();
        MenuItem::new(label, move |_: &mut Window, cx: &mut App| {
            w.update(cx, |this, cx| f(this, cx)).ok();
        })
    }

    /// A toolbar button with a tooltip that runs `f`.
    fn button(
        &self,
        id: &'static str,
        which: Icon,
        tip: &'static str,
        pressed: bool,
        enabled: bool,
        f: Act,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        tool(id, which, pressed, false, enabled, t)
            .tooltip(move |_, cx| Tooltip::view(tip, cx))
            .when(enabled, |el| el.on_click(cx.listener(move |this, _, _, cx| f(this, cx))))
            .into_any_element()
    }

    /// A toolbar button that opens a menu.
    fn dropdown(
        &self,
        id: &'static str,
        which: Icon,
        tip: &'static str,
        pressed: bool,
        items: impl FnOnce(&Self, &Context<Self>) -> Vec<MenuItem>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.open == Some(id);
        let mut el = tool(id, which, pressed || open, true, true, t)
            .when(!open, |el| el.tooltip(move |_, cx| Tooltip::view(tip, cx)))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_menu(id, cx)));
        if open {
            let w = cx.entity().downgrade();
            el = el.child(menu(
                gpui::ElementId::Name(format!("menu-{id}").into()),
                items(self, cx),
                200.,
                move |_, cx| {
                    w.update(cx, |this, cx| this.close_menu(cx)).ok();
                },
                t,
            ));
        }
        el.into_any_element()
    }

    pub(super) fn toolbar(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let w = self.settings(cx).world.clone();
        let vp = self.viewport.read(cx);
        let (can_undo, can_redo) = (vp.can_undo(), vp.can_redo());
        let (undo_n, redo_n) = vp.step_counts();
        let has_sel = vp.selection().is_some();
        let can_delete = has_sel || vp.extra_count() > 0;
        let has_item = vp
            .item_selection()
            .is_some_and(|i| i.editable.is_some() || i.lod_light.is_some() || i.grass.is_some());
        let project = self.project.clone();

        let new_menu = |this: &Self, cx: &Context<Self>| {
            let p = project.clone();
            let mut items = vec![this.item(
                "New Project",
                move |_, cx| {
                    p.update(cx, |p, cx| {
                        p.new_project(cx);
                        p.show(cx);
                    })
                },
                cx,
            )];
            for (label, kind) in [
                ("New Ymap File", FileKind::Ymap),
                ("New Ytyp File", FileKind::Ytyp),
                ("New Ybn File", FileKind::Ybn),
                ("New Ynd File", FileKind::Ynd),
                ("New Trains File", FileKind::Trains),
                ("New Scenario File", FileKind::Scenario),
            ] {
                let p = project.clone();
                items.push(this.item(
                    label,
                    move |_, cx| p.update(cx, |p, cx| p.new_file(kind, cx)),
                    cx,
                ));
            }
            items
        };
        let open_menu = |this: &Self, cx: &Context<Self>| {
            let (a, b, c) = (project.clone(), project.clone(), project.clone());
            vec![
                this.item(
                    "Open Project…",
                    move |_, cx| a.update(cx, |p, cx| p.open_project(cx)),
                    cx,
                ),
                this.item("Open Files…", move |_, cx| b.update(cx, |p, cx| p.open_files(cx)), cx),
                this.item("Open Folder…", move |_, cx| c.update(cx, |p, cx| p.open_folder(cx)), cx),
            ]
        };
        let mode = w.selection_mode;
        let select_menu = move |this: &Self, cx: &Context<Self>| {
            SelectionMode::ALL
                .iter()
                .map(|&m| {
                    this.item(
                        m.label(),
                        move |this, cx| this.set(cx, move |s| s.world.selection_mode = m),
                        cx,
                    )
                    .checked(m == mode)
                })
                .collect()
        };
        let space = w.transform_space;
        let space_menu = move |this: &Self, cx: &Context<Self>| {
            TransformSpace::ALL
                .iter()
                .map(|&s| {
                    this.item(
                        s.label(),
                        move |this, cx| this.set(cx, move |st| st.world.transform_space = s),
                        cx,
                    )
                    .checked(s == space)
                })
                .collect()
        };
        let (snap, angle) = (w.snap, w.snap_angle);
        let snap_menu = move |this: &Self, cx: &Context<Self>| {
            let mut items: Vec<MenuItem> = SnapMode::ALL
                .iter()
                .map(|&m| {
                    this.item(
                        m.label(),
                        move |this, cx| this.set(cx, move |s| s.world.snap = m),
                        cx,
                    )
                    .checked(m == snap)
                })
                .collect();
            items.push(MenuItem::separator());
            for (label, deg) in [
                ("Rotation snapping off", 0.0),
                ("1 Degree", 1.0),
                ("2 Degrees", 2.0),
                ("5 Degrees", 5.0),
                ("10 Degrees", 10.0),
                ("45 Degrees", 45.0),
                ("90 Degrees", 90.0),
            ] {
                items.push(
                    this.item(
                        label,
                        move |this, cx| this.set(cx, move |s| s.world.snap_angle = deg),
                        cx,
                    )
                    .checked((angle - deg).abs() < 1e-3),
                );
            }
            items
        };
        let undo_menu = move |this: &Self, cx: &Context<Self>| {
            (1..=undo_n.min(20))
                .map(|n| {
                    this.item(
                        format!("Undo {n} step{}", if n == 1 { "" } else { "s" }),
                        move |this, cx| this.viewport.update(cx, |v, cx| v.undo(n, cx)),
                        cx,
                    )
                })
                .collect()
        };
        let redo_menu = move |this: &Self, cx: &Context<Self>| {
            (1..=redo_n.min(20))
                .map(|n| {
                    this.item(
                        format!("Redo {n} step{}", if n == 1 { "" } else { "s" }),
                        move |this, cx| this.viewport.update(cx, |v, cx| v.redo(n, cx)),
                        cx,
                    )
                })
                .collect()
        };
        let cam = w.camera_mode;
        let camera_menu = move |this: &Self, cx: &Context<Self>| {
            CameraMode::ALL
                .iter()
                .map(|&m| {
                    this.item(
                        m.label(),
                        move |this, cx| this.set(cx, move |s| s.world.camera_mode = m),
                        cx,
                    )
                    .checked(m == cam)
                })
                .collect()
        };
        let gizmo = |g: Gizmo| -> Act {
            match g {
                Gizmo::Move => {
                    |this, cx| this.set(cx, |s| s.world.gizmo = toggle(s.world.gizmo, Gizmo::Move))
                }
                Gizmo::Rotate => |this, cx| {
                    this.set(cx, |s| s.world.gizmo = toggle(s.world.gizmo, Gizmo::Rotate))
                },
                Gizmo::Scale => {
                    |this, cx| this.set(cx, |s| s.world.gizmo = toggle(s.world.gizmo, Gizmo::Scale))
                }
                Gizmo::Select => |this, cx| this.set(cx, |s| s.world.gizmo = Gizmo::Select),
            }
        };
        let camera_icon = match w.camera_mode {
            CameraMode::Perspective => Icon::Cube,
            CameraMode::Orthographic => Icon::Box,
            CameraMode::Map => Icon::Map,
        };
        let space_icon = match w.transform_space {
            TransformSpace::Object => Icon::Box,
            TransformSpace::World => Icon::Globe,
        };

        let title = self.project.read(cx).title();
        div()
            .flex_none()
            .h(t.s(34.))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(1.))
            .bg(t.base)
            .border_b_1()
            .border_color(t.border)
            .child(self.dropdown("tb-new", Icon::FilePlus, "New…", false, new_menu, t, cx))
            .child(self.dropdown("tb-open", Icon::Folder, "Open…", false, open_menu, t, cx))
            .child(self.button(
                "tb-save",
                Icon::Save,
                "Save (Ctrl+S)",
                false,
                true,
                |this, cx| this.save(cx),
                t,
                cx,
            ))
            .child(self.button(
                "tb-save-all",
                Icon::SaveAll,
                "Save All",
                false,
                true,
                |this, cx| this.save(cx),
                t,
                cx,
            ))
            .child(tool_separator(t))
            .child(self.dropdown(
                "tb-select",
                Icon::Pointer,
                "Select objects / Exit edit mode",
                w.gizmo == Gizmo::Select,
                select_menu,
                t,
                cx,
            ))
            .child(self.button(
                "tb-move",
                Icon::Move,
                "Move",
                w.gizmo == Gizmo::Move,
                true,
                gizmo(Gizmo::Move),
                t,
                cx,
            ))
            .child(self.button(
                "tb-rotate",
                Icon::Rotate,
                "Rotate",
                w.gizmo == Gizmo::Rotate,
                true,
                gizmo(Gizmo::Rotate),
                t,
                cx,
            ))
            .child(self.button(
                "tb-scale",
                Icon::Scale,
                "Scale",
                w.gizmo == Gizmo::Scale,
                true,
                gizmo(Gizmo::Scale),
                t,
                cx,
            ))
            .child(self.dropdown(
                "tb-space",
                space_icon,
                "Toggle transform space",
                false,
                space_menu,
                t,
                cx,
            ))
            .child(self.dropdown(
                "tb-snap",
                Icon::Magnet,
                "Snapping",
                w.snap != SnapMode::Off || w.snap_angle > 0.,
                snap_menu,
                t,
                cx,
            ))
            .child(tool_separator(t))
            .child(self.button(
                "tb-undo",
                Icon::Undo,
                "Undo (Ctrl+Z)",
                false,
                can_undo,
                |this, cx| this.viewport.update(cx, |v, cx| v.undo(1, cx)),
                t,
                cx,
            ))
            .when(can_undo, |el| {
                el.child(self.dropdown(
                    "tb-undo-list",
                    Icon::History,
                    "Undo list",
                    false,
                    undo_menu,
                    t,
                    cx,
                ))
            })
            .child(self.button(
                "tb-redo",
                Icon::Redo,
                "Redo (Ctrl+Y)",
                false,
                can_redo,
                |this, cx| this.viewport.update(cx, |v, cx| v.redo(1, cx)),
                t,
                cx,
            ))
            .when(can_redo, |el| {
                el.child(self.dropdown(
                    "tb-redo-list",
                    Icon::History,
                    "Redo list",
                    false,
                    redo_menu,
                    t,
                    cx,
                ))
            })
            .child(tool_separator(t))
            .child(self.button(
                "tb-info",
                Icon::Info,
                "Selection info",
                false,
                true,
                |this, cx| this.show_panel(athanor_settings::dock::SELECTION, cx),
                t,
                cx,
            ))
            .child(self.button(
                "tb-project",
                Icon::Collection,
                "Project window",
                false,
                true,
                |_, cx| cx.emit(WorldEvent::ShowProject),
                t,
                cx,
            ))
            .child(tool_separator(t))
            .child(self.button(
                "tb-props",
                Icon::Grid,
                "Prop browser",
                false,
                true,
                |this, cx| this.show_props(cx),
                t,
                cx,
            ))
            .child(self.dropdown(
                "tb-add",
                Icon::Plus,
                "Add to the map",
                false,
                |this, cx| {
                    use athanor_world::items::ItemKind;
                    let item = |label: &'static str, kind: ItemKind| {
                        this.item(
                            label,
                            move |w, cx| w.viewport.update(cx, |v, cx| v.add_item(kind, cx)),
                            cx,
                        )
                    };
                    vec![
                        this.item("Entity from the prop browser…", |w, cx| w.show_props(cx), cx),
                        this.item("Entity like the selected one", |w, cx| w.add_entity(cx), cx),
                        item("Car generator", ItemKind::CarGenerator),
                        item("Time cycle modifier", ItemKind::TimeCycleModifier),
                        item("Box occluder", ItemKind::Occlusion),
                        item("LOD light", ItemKind::LodLight),
                        item("Train track node", ItemKind::TrainTrack),
                        item("Path node (linked to the selected node)", ItemKind::Path),
                        item("Nav mesh polygon (grown from the selected one)", ItemKind::NavMesh),
                        item("Nav mesh point", ItemKind::NavPoint),
                        item("Nav mesh portal", ItemKind::NavPortal),
                        item("Scenario point (in the selected cluster)", ItemKind::Scenario),
                        item("Scenario chain (from the selected node)", ItemKind::ScenarioNode),
                        this.item(
                            "Scenario cluster",
                            |w, cx| w.viewport.update(cx, |v, cx| v.add_scenario_cluster(cx)),
                            cx,
                        ),
                        this.item(
                            "Occlusion triangle",
                            |w, cx| w.viewport.update(cx, |v, cx| v.add_occluder(false, cx)),
                            cx,
                        ),
                        this.item(
                            "Occlusion mesh (new)",
                            |w, cx| w.viewport.update(cx, |v, cx| v.add_occluder(true, cx)),
                            cx,
                        ),
                        this.item(
                            "Grass batch (proc_grasses01)",
                            |w, cx| {
                                w.viewport
                                    .update(cx, |v, cx| v.add_grass_batch("proc_grasses01", cx))
                            },
                            cx,
                        ),
                    ]
                },
                t,
                cx,
            ))
            .child(self.button(
                "tb-delete",
                Icon::Trash,
                "Delete the selection",
                false,
                can_delete || has_item,
                |this, cx| {
                    let item = this.viewport.read(cx).item_selection().filter(|i| {
                        i.editable.is_some() || i.lod_light.is_some() || i.grass.is_some()
                    });
                    match item {
                        Some(i) => this.viewport.update(cx, |v, cx| v.delete_item(i.item, cx)),
                        None => this.viewport.update(cx, |v, cx| v.delete_selected(false, cx)),
                    }
                },
                t,
                cx,
            ))
            .child(self.button(
                "tb-copy",
                Icon::Copy,
                "Copy",
                false,
                has_sel,
                |this, cx| this.copy(cx),
                t,
                cx,
            ))
            .child(self.button(
                "tb-paste",
                Icon::Clipboard,
                "Paste placement onto the selection",
                false,
                has_sel && self.clipboard.is_some(),
                |this, cx| this.paste(cx),
                t,
                cx,
            ))
            .child(tool_separator(t))
            .child(self.dropdown(
                "tb-camera",
                camera_icon,
                "Camera Mode",
                false,
                camera_menu,
                t,
                cx,
            ))
            .child(self.dropdown(
                "tb-viewers",
                Icon::Cube,
                "Ped and vehicle viewers",
                false,
                |this, cx| {
                    vec![
                        this.item("Ped viewer", |_, cx| crate::actors::open_peds(cx), cx),
                        this.item("Vehicle viewer", |_, cx| crate::actors::open_vehicles(cx), cx),
                    ]
                },
                t,
                cx,
            ))
            .child(div().flex_1())
            .child(
                div().px(px(8.)).text_size(t.small_size).text_color(t.text_faint).child(format!(
                    "{} · {} · {}",
                    title,
                    w.selection_mode.label(),
                    w.clock()
                )),
            )
            .child(self.button(
                "tb-panel",
                Icon::SidebarRight,
                "Side panel",
                w.panel_open,
                true,
                |this, cx| this.set(cx, |s| s.world.panel_open = !s.world.panel_open),
                t,
                cx,
            ))
            .into_any_element()
    }
}

fn toggle(current: Gizmo, to: Gizmo) -> Gizmo {
    if current == to { Gizmo::Select } else { to }
}
