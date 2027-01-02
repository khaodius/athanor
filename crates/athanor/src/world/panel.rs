//! The world view's side panel: View, Markers, Selection and Options, as CodeWalker lays them
//! out, drawn as deltos draws a tool panel.

use athanor_settings::{
    BoundsStyle, CameraMode, CollisionView, Denoiser, DlssMode, DlssModel, FrameGen, MaxLod,
    Region, RenderMode, Renderer, SelectionMode, Settings, TexCoords, Tracing, TracingPreset,
    ViewMode, WEATHERS, World, default_markers,
};
use athanor_theme::Theme;
use gpui::{AnyElement, App, ClickEvent, Context, Div, SharedString, Window, div, prelude::*, px};

use super::lodgen::LodJob;
use super::{WorldEvent, WorldView};
use crate::ui::form::{caption, checkbox, hint, info_line, labelled, select, tabs, tool};
use crate::ui::icons::{Icon, icon};
use crate::ui::slider::slider;
use crate::ui::widgets::{ButtonStyle, MenuItem, Tooltip, button, field, menu};

type Toggle = fn(&mut World);
type SetF = fn(&mut Settings, f32);

impl WorldView {
    pub(super) fn check(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        f: Toggle,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        checkbox(
            id,
            label,
            on,
            cx.listener(move |this, _: &ClickEvent, _, cx| this.set(cx, |s| f(&mut s.world))),
            t,
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn slide(
        &self,
        id: &'static str,
        value: f32,
        range: (f32, f32, f32),
        label: String,
        f: SetF,
        quiet: bool,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.state.clone();
        slider(
            id,
            value,
            range,
            label,
            move |x, cx| {
                state.update(cx, |s, cx| {
                    if quiet {
                        s.update_quietly(cx, |st| f(st, x));
                        cx.notify();
                    } else {
                        s.update_settings(cx, |st| f(st, x));
                    }
                })
            },
            t,
            window,
            cx,
        )
    }

    /// A drop-down over `options`; picking one runs `pick` with its index.
    fn picker(
        &self,
        id: &'static str,
        shown: impl Into<SharedString>,
        options: Vec<(SharedString, bool)>,
        pick: impl Fn(usize, &mut Settings) + 'static,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.open == Some(id);
        let mut el = select(id, shown, t)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_menu(id, cx)));
        if open {
            let pick = std::rc::Rc::new(pick);
            let items = options
                .into_iter()
                .enumerate()
                .map(|(i, (label, checked))| {
                    let (pick, state) = (pick.clone(), self.state.clone());
                    MenuItem::new(label, move |_, cx: &mut App| {
                        let pick = pick.clone();
                        state.update(cx, |s, cx| s.update_settings(cx, |st| pick(i, st)));
                    })
                    .checked(checked)
                })
                .collect();
            let w = cx.entity().downgrade();
            el = el.child(menu(
                gpui::ElementId::Name(format!("pick-{id}").into()),
                items,
                180.,
                move |_, cx| {
                    w.update(cx, |this, cx| this.close_menu(cx)).ok();
                },
                t,
            ));
        }
        el.into_any_element()
    }

    /// A drop-down over a choice enum's values.
    fn choice<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        current: T,
        all: &'static [T],
        label: fn(T) -> &'static str,
        set: fn(&mut Settings, T),
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options = all.iter().map(|&v| (SharedString::from(label(v)), v == current)).collect();
        self.picker(id, label(current), options, move |i, s| set(s, all[i]), t, cx)
    }

    /// The body of tool panel `panel`.
    pub(super) fn tool_body(
        &mut self,
        panel: athanor_dock::PanelId,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use athanor_settings::dock::{MARKERS, OPTIONS, SELECTION, TIMECYCLE};
        match panel {
            MARKERS => self.markers_tab(w, t, window, cx),
            TIMECYCLE => self.timecycle_tab(w, t, window, cx),
            SELECTION => self.selection_tab(w, t, window, cx),
            OPTIONS => self.options_tab(w, t, window, cx),
            _ => self.view_tab(w, t, window, cx),
        }
    }

    fn sub_tabs(
        &self,
        id: &'static str,
        labels: &[&'static str],
        current: usize,
        set: fn(&mut WorldView, usize),
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let w = cx.entity().downgrade();
        div().pt(px(6.)).child(tabs(
            id,
            labels,
            current,
            move |i, _, cx| {
                w.update(cx, |this, cx| {
                    set(this, i);
                    this.open = None;
                    cx.notify();
                })
                .ok();
            },
            t,
        ))
    }

    fn view_tab(
        &mut self,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mode = labelled(
            "Mode",
            self.choice(
                "view-mode",
                w.view_mode,
                ViewMode::ALL,
                ViewMode::label,
                |s, v| s.world.view_mode = v,
                t,
                cx,
            ),
            t,
        );
        let sub = self.sub_tabs(
            "view-sub",
            &["World", "Ymaps", "Model"],
            self.view_tab,
            |v, i| v.view_tab = i,
            t,
            cx,
        );
        let body = match self.view_tab {
            0 => {
                let dlc = self.viewport.read(cx).dlc_levels();
                let shown = w.dlc_level.clone().unwrap_or_else(|| "All".into());
                let mut options: Vec<(SharedString, bool)> =
                    vec![("All".into(), w.dlc_level.is_none())];
                options.extend(dlc.iter().rev().map(|d| {
                    (SharedString::from(d.clone()), w.dlc_level.as_deref() == Some(d.as_str()))
                }));
                let dlc_rev: Vec<String> = dlc.iter().rev().cloned().collect();
                let dlc_pick = self.picker(
                    "dlc-level",
                    shown,
                    options,
                    move |i, s| {
                        s.world.dlc_level = if i == 0 { None } else { dlc_rev.get(i - 1).cloned() }
                    },
                    t,
                    cx,
                );
                div()
                    .flex()
                    .flex_col()
                    .pt(px(8.))
                    .child(labelled(
                        "Max LOD",
                        self.choice(
                            "max-lod",
                            w.max_lod,
                            MaxLod::ALL,
                            MaxLod::label,
                            |s, v| s.world.max_lod = v,
                            t,
                            cx,
                        ),
                        t,
                    ))
                    .child(caption("LOD distance", t))
                    .child(self.slide(
                        "lod-dist",
                        w.lod_distance,
                        (0.1, 10.0, 0.1),
                        format!("{:.1}", w.lod_distance),
                        |s, x| s.world.lod_distance = x,
                        false,
                        t,
                        window,
                        cx,
                    ))
                    .child(caption("Detail distance", t))
                    .child(self.slide(
                        "detail-dist",
                        w.detail_distance,
                        (0.1, 10.0, 0.1),
                        format!("{:.1}", w.detail_distance),
                        |s, x| s.world.detail_distance = x,
                        false,
                        t,
                        window,
                        cx,
                    ))
                    .child(caption("Map files", t))
                    .child(self.check(
                        "north-yankton",
                        "North Yankton",
                        w.north_yankton,
                        |w| w.north_yankton ^= true,
                        t,
                        cx,
                    ))
                    .child(self.check(
                        "cayo-perico",
                        "Cayo Perico",
                        w.cayo_perico,
                        |w| w.cayo_perico ^= true,
                        t,
                        cx,
                    ))
                    .child(self.check(
                        "scripted",
                        "Show scripted ymaps",
                        w.scripted_ymaps,
                        |w| w.scripted_ymaps ^= true,
                        t,
                        cx,
                    ))
                    .when(w.scripted_ymaps, |el| {
                        el.child(self.check(
                            "scripted-as-server",
                            "With a resource open, only those its scripts request",
                            w.scripted_as_server,
                            |w| w.scripted_as_server ^= true,
                            t,
                            cx,
                        ))
                    })
                    .child(self.check(
                        "time-filter",
                        "Filter ymaps by time of day",
                        w.ymap_time_filter,
                        |w| w.ymap_time_filter ^= true,
                        t,
                        cx,
                    ))
                    .child(self.check(
                        "weather-filter",
                        "Filter ymaps by weather",
                        w.ymap_weather_filter,
                        |w| w.ymap_weather_filter ^= true,
                        t,
                        cx,
                    ))
                    .child(caption("Content", t))
                    .child(self.check("mods", "Enable mods", w.mods, |w| w.mods ^= true, t, cx))
                    .child(self.check("dlc", "Enable DLC", w.dlc, |w| w.dlc ^= true, t, cx))
                    .child(labelled("DLC level", dlc_pick, t))
                    .when(dlc.is_empty(), |el| {
                        el.child(hint("The DLC list fills in once the game has loaded.", t))
                    })
            }
            1 => div()
                .flex()
                .flex_col()
                .pt(px(8.))
                .child(self.check(
                    "dynamic-lod",
                    "Dynamic LOD",
                    w.dynamic_lod,
                    |w| w.dynamic_lod ^= true,
                    t,
                    cx,
                ))
                .child(caption("Ymaps to load", t))
                .child(field(&self.ymaps, t, window, cx))
                .child(self.check(
                    "ymap-children",
                    "Show children",
                    w.ymap_children,
                    |w| w.ymap_children ^= true,
                    t,
                    cx,
                ))
                .child(hint("Shown in Ymap view mode.", t)),
            _ => div()
                .flex()
                .flex_col()
                .pt(px(8.))
                .child(caption("Model", t))
                .child(field(&self.model, t, window, cx))
                .child(hint(
                    "An archetype name, shown alone in Model view mode. Press Enter to load it.",
                    t,
                )),
        };
        div()
            .flex()
            .flex_col()
            .pt(px(8.))
            .child(mode)
            .child(sub)
            .child(body)
            .child(caption("Window", t))
            .child(self.check(
                "status-bar",
                "Status bar",
                w.status_bar,
                |w| w.status_bar ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "error-console",
                "Error console",
                w.error_console,
                |w| w.error_console ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "show-toolbar",
                "Show toolbar",
                w.toolbar,
                |w| w.toolbar ^= true,
                t,
                cx,
            ))
    }

    fn markers_tab(
        &mut self,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let cam = self.viewport.read(cx).camera();
        let pos = cam.map_or_else(
            || "-".to_string(),
            |c| format!("{:.2}, {:.2}, {:.2}", c.position.x, c.position.y, c.position.z),
        );
        let copy_pos = pos.clone();
        let mut list = div().flex().flex_col().gap(px(1.));
        for (i, m) in w.markers.iter().enumerate() {
            let p = m.position;
            list = list.child(
                div()
                    .id(("marker", i))
                    .group("marker-row")
                    .h(t.s(26.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(t.radius_small)
                    .cursor_pointer()
                    .hover(|s| s.bg(t.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.viewport.read(cx).go_to(p);
                        cx.notify();
                    }))
                    .child(icon(Icon::Pin).size(px(12.)).text_color(t.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(t.text)
                            .child(m.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .font_family(t.mono_font.clone())
                            .child(format!("{:.0}, {:.0}, {:.0}", p[0], p[1], p[2])),
                    )
                    .child(
                        div()
                            .id(("marker-del", i))
                            .invisible()
                            .group_hover("marker-row", |s| s.visible())
                            .child(icon(Icon::Close).size(px(11.)).text_color(t.text_faint))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.set(cx, move |s| {
                                    if i < s.world.markers.len() {
                                        s.world.markers.remove(i);
                                    }
                                });
                            })),
                    ),
            );
        }
        div()
            .flex()
            .flex_col()
            .pt(px(8.))
            .child(caption("Current camera position", t))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .font_family(t.mono_font.clone())
                            .text_size(t.small_size)
                            .child(pos),
                    )
                    .child(
                        tool("copy-pos", Icon::Copy, false, false, true, t)
                            .tooltip(|_, cx| Tooltip::view("Copy", cx))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    copy_pos.clone(),
                                ))
                            }),
                    ),
            )
            .child(caption("Locate", t))
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(field(&self.locate, t, window, cx)))
                    .child(button("go-to", "Go to", ButtonStyle::Secondary, t).on_click(
                        cx.listener(|this, _, _, cx| {
                            let text = this.locate.read(cx).text().to_string();
                            this.locate(text, cx);
                        }),
                    )),
            )
            .child(self.check(
                "show-marker",
                "Show marker",
                w.show_marker,
                |w| w.show_marker ^= true,
                t,
                cx,
            ))
            .child(
                div()
                    .pt(px(8.))
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        button("add-pos", "Add current pos", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.add_marker_here(cx))),
                    )
                    .child(
                        button("add-sel", "Add selection", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.add_marker_selection(cx))),
                    )
                    .child(
                        button("def-markers", "Default markers", ButtonStyle::Ghost, t).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.set(cx, |s| s.world.markers = default_markers())
                            }),
                        ),
                    )
                    .child(
                        button("clear-markers", "Clear markers", ButtonStyle::Danger, t).on_click(
                            cx.listener(|this, _, _, cx| this.set(cx, |s| s.world.markers.clear())),
                        ),
                    ),
            )
            .child(caption("Markers", t))
            .child(list)
            .when(w.markers.is_empty(), |el| el.child(hint("No markers.", t)))
            .child(caption("Multi-find", t))
            .child(field(&self.multi_find, t, window, cx))
            .child(hint(
                "X, Y, Z, name per entry, separated by semicolons. Press Enter to add them.",
                t,
            ))
    }

    /// A path node's links: pick one to edit its flags or delete it, or link to another node.
    /// The collision editor's tools: the level above the selection, and new polygons and
    /// bounds, as CodeWalker's project window adds them.
    fn collision_tools(
        &self,
        mut col: gpui::Div,
        it: &athanor_render::ItemSelection,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        use athanor_formats::ybn::poly;
        use athanor_world::items::ItemKind as K;
        let kind = it.item.kind;
        let up = match kind {
            K::CollisionPoly | K::CollisionVertex => Some("Select bound (Backspace)"),
            K::CollisionBound => Some("Select file (Backspace)"),
            _ => None,
        };
        let view = self.settings(cx).world.collision_view;
        col = col.child(labelled(
            "View",
            self.choice(
                "col-view-sel",
                view,
                CollisionView::ALL,
                CollisionView::label,
                |s, v| s.world.collision_view = v,
                t,
                cx,
            ),
            t,
        ));
        let detach = self.settings(cx).world.collision_detach;
        col = col.child(self.check(
            "col-detach",
            "Move polygons on their own",
            detach,
            |w| w.collision_detach ^= true,
            t,
            cx,
        ));
        col = col.child(hint(
            "On: a moved polygon takes its own copies of the corners it shares, so the polygons around it stay put. Off: shared corners move with it and its neighbours stretch, as in CodeWalker.",
            t,
        ));
        let mut levels = div().pt(px(6.)).flex().flex_wrap().gap(px(6.));
        if let Some(label) = up {
            levels = levels.child(button("col-up", label, ButtonStyle::Secondary, t).on_click(
                cx.listener(|this, _, _, cx| this.viewport.update(cx, |v, cx| v.collision_up(cx))),
            ));
        }
        col = col.child(levels);
        let polys: [(&str, &str, u8); 5] = [
            ("col-add-tri", "Triangle (Insert)", poly::TRIANGLE),
            ("col-add-box", "Box", poly::BOX),
            ("col-add-sphere", "Sphere", poly::SPHERE),
            ("col-add-capsule", "Capsule", poly::CAPSULE),
            ("col-add-cyl", "Cylinder", poly::CYLINDER),
        ];
        let mut row = div().pt(px(4.)).flex().flex_wrap().gap(px(6.));
        for (id, label, ty) in polys {
            row = row.child(button(id, label, ButtonStyle::Ghost, t).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.viewport.update(cx, |v, cx| v.add_collision_part(true, ty, cx))
                },
            )));
        }
        col = col.child(caption("Add polygon", t)).child(row);
        let bounds: [(&str, &str, u8); 7] = [
            ("col-b-box", "Box", 3),
            ("col-b-sphere", "Sphere", 0),
            ("col-b-capsule", "Capsule", 1),
            ("col-b-cyl", "Cylinder", 13),
            ("col-b-disc", "Disc", 12),
            ("col-b-geom", "Mesh", 4),
            ("col-b-bvh", "Mesh with tree", 8),
        ];
        let mut row = div().pt(px(4.)).flex().flex_wrap().gap(px(6.));
        for (id, label, ty) in bounds {
            row = row.child(button(id, label, ButtonStyle::Ghost, t).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.viewport.update(cx, |v, cx| v.add_collision_part(false, ty, cx))
                },
            )));
        }
        col.child(caption("Add bound", t)).child(row).child(hint(
            "Click a surface to select its polygon, near a corner for its vertex. Move, Rotate and Scale mode put the widget on it; bounds and polygons also scale. New parts go on the ground under the mouse, into the selected bound's mesh or beside it. Delete removes the part (a polygon takes its unused vertices, a vertex its polygons), Ctrl+D copies it. Ctrl+Z undoes. Material takes a name from materials.dat, or part of one, or its number. V cycles the view: see-through shows what the map covers faintly, collision only hides the map. Saving writes the whole .ybn, its tree, shrunk vertices and materials rebuilt as CodeWalker does.",
            t,
        ))
    }

    fn path_links(
        &self,
        mut col: Div,
        it: &athanor_render::ItemSelection,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        col = col.child(caption("Links", t));
        let item = it.item;
        for (i, l) in it.path_links.iter().enumerate() {
            let active = i == self.link_sel;
            col = col.child(
                div()
                    .id(("path-link", i))
                    .h(t.list_row)
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(t.radius_small)
                    .cursor_pointer()
                    .text_color(if active { t.text } else { t.text_muted })
                    .when(active, |el| el.bg(t.selected))
                    .when(!active, |el| el.hover(|s| s.bg(t.hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.link_sel = i;
                        this.refresh_fields(cx);
                        cx.notify();
                    }))
                    .child(div().flex_1().child(format!("Area {} node {}", l.area, l.node)))
                    .child(
                        div()
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .child(format!("length {}", l.length)),
                    ),
            );
        }
        if it.path_links.is_empty() {
            col = col.child(hint("No links.", t));
        } else {
            for (i, input) in self.link_fields.iter().enumerate() {
                col = col.child(labelled(
                    ["Link flags 0", "Link flags 1", "Link flags 2"][i],
                    field(input, t, window, cx),
                    t,
                ));
            }
        }
        let waiting = self.link_from == Some(item);
        let link_sel = self.link_sel;
        col.child(
            div()
                .pt(px(6.))
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .child(
                    button(
                        "path-link-add",
                        if waiting { "Pick a node… (cancel)" } else { "Link to node…" },
                        ButtonStyle::Secondary,
                        t,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.link_from =
                            if this.link_from == Some(item) { None } else { Some(item) };
                        cx.notify();
                    })),
                )
                .when(!it.path_links.is_empty(), |el| {
                    el.child(
                        button("path-link-del", "Delete link", ButtonStyle::Danger, t).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.viewport
                                    .update(cx, |v, cx| v.delete_path_link(item, link_sel, cx))
                            }),
                        ),
                    )
                }),
        )
        .when(waiting, |el| {
            el.child(hint("Click another path node in the view to link it to this one.", t))
        })
    }

    /// CodeWalker's grass panel: the batch's fields, then the brush.
    fn grass_editor(
        &self,
        mut col: Div,
        it: &athanor_render::ItemSelection,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use super::grass::{BrushField, GrassMode};
        for (k, v) in &it.properties {
            col = col.child(info_line(k.clone(), v.clone(), t));
        }
        for (f, input) in &self.gb_fields {
            col = col.child(labelled(f.label(), field(input, t, window, cx), t));
        }
        let tool = self.viewport.read(cx).grass_tool();
        let vp = self.viewport.clone();
        col = col.child(caption("Brush", t)).child(labelled(
            "Left mouse",
            crate::ui::widgets::segmented(
                "grass-mode",
                &[
                    ("Select", GrassMode::Off),
                    ("Paint", GrassMode::Paint),
                    ("Erase", GrassMode::Erase),
                ],
                tool.mode,
                move |mode, _, cx| {
                    vp.update(cx, |v, cx| {
                        let tool = super::grass::GrassTool { mode, ..v.grass_tool() };
                        v.set_grass_tool(tool, cx);
                    })
                },
                t,
            ),
            t,
        ));
        for (f, input) in self.brush_fields.iter().filter(|(f, _)| *f != BrushField::Split) {
            col = col.child(labelled(f.label(), field(input, t, window, cx), t));
        }
        let vp = self.viewport.clone();
        col = col.child(crate::ui::form::checkbox(
            "grass-random-scale",
            "Random scale",
            tool.brush.random_scale,
            move |_, _, cx| {
                vp.update(cx, |v, cx| {
                    let mut tool = v.grass_tool();
                    tool.brush.random_scale ^= true;
                    v.set_grass_tool(tool, cx);
                })
            },
            t,
        ));
        let vp = self.viewport.clone();
        col = col.child(crate::ui::form::checkbox(
            "grass-erase-selected",
            "Erase from the selected batch only",
            tool.selected_only,
            move |_, _, cx| {
                vp.update(cx, |v, cx| {
                    let mut tool = v.grass_tool();
                    tool.selected_only ^= true;
                    v.set_grass_tool(tool, cx);
                })
            },
            t,
        ));
        let split = self.brush_fields.iter().find(|(f, _)| *f == BrushField::Split);
        if let Some((f, input)) = split {
            col = col.child(labelled(f.label(), field(input, t, window, cx), t));
        }
        let item = it.item;
        col.child(
            div().pt(px(6.)).child(
                button("grass-split", "Optimize (split batch)", ButtonStyle::Secondary, t)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let r = this.viewport.read(cx).grass_tool().split_radius;
                        this.viewport.update(cx, |v, cx| v.split_grass_batch(item, r, cx));
                    })),
            ),
        )
        .child(hint(
            "Press Enter in a field to apply it. With Paint or Erase on, the left mouse paints on the ground; pick Select to fly and select again.",
            t,
        ))
    }

    /// Where the selection comes from: its FiveM resource and the file inside it, or the
    /// game's map file, with a link to the file in the project. Edits are saved back to that
    /// file.
    fn source_lines(
        &self,
        file: &str,
        path: Option<&std::path::Path>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut col = div().flex().flex_col();
        let Some(path) = path else {
            if !file.is_empty() {
                col = col.child(info_line("Map file", file.to_string(), t));
                col = col.child(info_line("Saved to", "The project folder", t));
            }
            return col;
        };
        match crate::project::resource::of(path) {
            Some(r) => {
                col = col.child(info_line("Resource", r.label(), t)).child(info_line(
                    "File",
                    r.inner(path),
                    t,
                ));
            }
            None => col = col.child(info_line("File", path.display().to_string(), t)),
        }
        let in_project = self.project.read(cx).item_at(path).is_some();
        let path = path.to_path_buf();
        col.when(in_project, |el| {
            el.child(div().pt(px(4.)).child(
                button("sel-reveal", "Show in project", ButtonStyle::Ghost, t).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.project.update(cx, |p, cx| p.reveal(&path, cx));
                    }),
                ),
            ))
        })
    }

    fn selection_tab(
        &mut self,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let sel = self.viewport.read(cx).selection();
        let item = if sel.is_none() { self.viewport.read(cx).item_selection() } else { None };
        let more = self.viewport.read(cx).extra_count();
        let mode = labelled(
            "Mode",
            self.choice(
                "sel-mode",
                w.selection_mode,
                SelectionMode::ALL,
                SelectionMode::label,
                |s, v| s.world.selection_mode = v,
                t,
                cx,
            ),
            t,
        );
        let name = div()
            .pt(px(6.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(if sel.is_some() { t.text } else { t.text_faint })
            .child(
                sel.as_ref()
                    .map_or_else(|| "Nothing selected".to_string(), |s| s.archetype_name.clone()),
            );
        let interior = sel.as_ref().and_then(|s| s.interior.clone());
        let labels: &[&'static str] = if interior.is_some() {
            &["Entity", "Archetype", "Drawable", "Ext", "Interior"]
        } else {
            &["Entity", "Archetype", "Drawable", "Ext"]
        };
        if interior.is_none() && self.selection_tab > 3 {
            self.selection_tab = 0;
        }
        let sub =
            self.sub_tabs("sel-sub", labels, self.selection_tab, |v, i| v.selection_tab = i, t, cx);
        if let Some(it) = item {
            let mut col = div()
                .flex()
                .flex_col()
                .pt(px(8.))
                .child(info_line("Kind", it.kind, t))
                .child(self.source_lines(&it.ymap_name, it.ymap_path.as_deref(), t, cx));
            let shown = it.editable.as_ref().map(super::cargen::CgField::for_item).unwrap_or(&[]);
            let editing = !shown.is_empty() || it.lod_light.is_some() || it.grass.is_some();
            if it.grass.is_some() {
                col = self.grass_editor(col, &it, t, window, cx);
            } else if it.lod_light.is_some() {
                for (f, input) in &self.ll_fields {
                    col = col.child(labelled(f.label(), field(input, t, window, cx), t));
                }
                col = col.child(hint(
                    "Press Enter in a field to apply it. Colour is hex, hours are ranges such as 0-5, 20-23 or all; type is point, spot or capsule.",
                    t,
                ));
            } else if editing {
                // A collision part shows what it is above its fields.
                if it.item.kind.is_collision_part() {
                    for (k, v) in it.properties.iter().filter(|(k, _)| {
                        matches!(
                            k.as_str(),
                            "Bound"
                                | "Type"
                                | "Polygon"
                                | "Vertex"
                                | "Polygons"
                                | "Vertices"
                                | "Material"
                        )
                    }) {
                        col = col.child(info_line(k.clone(), v.clone(), t));
                    }
                }
                for (f, input) in self.cg_fields.iter().filter(|(f, _)| shown.contains(f)) {
                    col = col.child(labelled(f.label(), field(input, t, window, cx), t));
                }
                col = col.child(hint(
                    "Press Enter in a field to apply it. Angles are in degrees; names take a name or a hash.",
                    t,
                ));
            } else {
                for (k, v) in &it.properties {
                    col = col.child(info_line(k.clone(), v.clone(), t));
                }
            }
            if it.item.kind == athanor_world::items::ItemKind::Path {
                col = self.path_links(col, &it, t, window, cx);
            }
            let item_ref = it.item;
            // Collision files are moved whole here, not removed.
            let deletable =
                !matches!(it.editable, Some(athanor_world::items::ItemData::Collision(_)));
            let nav_area = match it.editable {
                Some(
                    athanor_world::items::ItemData::NavPoly { area, .. }
                    | athanor_world::items::ItemData::NavPoint { area, .. }
                    | athanor_world::items::ItemData::NavPortal { area, .. },
                ) => Some(area),
                _ => None,
            };
            let scenario = matches!(
                it.editable,
                Some(
                    athanor_world::items::ItemData::Scenario { .. }
                        | athanor_world::items::ItemData::ScenarioNode { .. }
                )
            );
            let copyable = matches!(
                it.editable,
                Some(
                    athanor_world::items::ItemData::CarGenerator(_)
                        | athanor_world::items::ItemData::TimeCycleModifier(_)
                        | athanor_world::items::ItemData::Occlusion(_)
                        | athanor_world::items::ItemData::LodLight { .. }
                        | athanor_world::items::ItemData::Water(..)
                        | athanor_world::items::ItemData::CollisionBound { .. }
                        | athanor_world::items::ItemData::CollisionPoly { .. }
                        | athanor_world::items::ItemData::NavPoly { .. }
                        | athanor_world::items::ItemData::NavPoint { .. }
                        | athanor_world::items::ItemData::NavPortal { .. }
                        | athanor_world::items::ItemData::Scenario { .. }
                        | athanor_world::items::ItemData::ScenarioNode { .. }
                )
            );
            let collision = it.item.kind.is_collision_part()
                || it.item.kind == athanor_world::items::ItemKind::Collision;
            if collision {
                col = self.collision_tools(col, &it, t, cx);
            }
            let droppable =
                !matches!(
                    it.editable,
                    Some(
                        athanor_world::items::ItemData::Water(..)
                            | athanor_world::items::ItemData::NavPoly { .. }
                    )
                ) && (it.editable.is_some() || it.grass.is_some() || it.lod_light.is_some());
            if matches!(it.editable, Some(athanor_world::items::ItemData::Collision(_))) {
                col = col.child(hint(
                    "The whole collision file moves: drag the widget in Move mode or set its low corner here. Click a surface to select its polygon instead. Saving writes the .ybn, over the project's own file or into the project folder.",
                    t,
                ));
            }
            let triangle =
                matches!(it.editable, Some(athanor_world::items::ItemData::OccludeTriangle { .. }));
            let actions = div()
                .pt(px(6.))
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .child(button("sel-clear", "Deselect", ButtonStyle::Ghost, t).on_click(
                    cx.listener(|this, _, _, cx| this.viewport.update(cx, |v, cx| v.deselect(cx))),
                ))
                .child(button("item-focus", "Focus (F)", ButtonStyle::Secondary, t).on_click(
                    cx.listener(|this, _, _, cx| this.viewport.read(cx).focus_selection()),
                ))
                .when(copyable, |el| {
                    el.child(
                        button("item-copy", "Duplicate (Ctrl+D)", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.viewport.update(cx, |v, cx| v.duplicate_item(cx))
                            })),
                    )
                })
                .when(droppable, |el| {
                    el.child(
                        button("item-ground", "Drop to ground (End)", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.viewport.update(cx, |v, cx| v.snap_item_to_ground(cx))
                            })),
                    )
                })
                .when(editing, |el| {
                    el.when(deletable, |el| {
                        el.child(button("cg-delete", "Delete", ButtonStyle::Danger, t).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.viewport.update(cx, |v, cx| v.delete_item(item_ref, cx))
                            }),
                        ))
                    })
                    .when_some(nav_area, |el, area| {
                        el.child(
                            button("nav-add-poly", "Grow polygon", ButtonStyle::Secondary, t)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.viewport.update(cx, |v, cx| {
                                        v.add_item(athanor_world::items::ItemKind::NavMesh, cx)
                                    })
                                })),
                        )
                        .child(
                            button("nav-import", "Import XML", ButtonStyle::Secondary, t).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.viewport.update(cx, |v, cx| v.import_nav_xml(cx))
                                }),
                            ),
                        )
                        .child(
                            button("nav-export", "Export XML", ButtonStyle::Secondary, t).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.viewport.update(cx, |v, cx| v.export_nav_xml(area, cx))
                                }),
                            ),
                        )
                    })
                    .when(scenario, |el| {
                        el.child(
                            button("sc-add-node", "Add chain node", ButtonStyle::Secondary, t)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.viewport.update(cx, |v, cx| {
                                        v.add_item(athanor_world::items::ItemKind::ScenarioNode, cx)
                                    })
                                })),
                        )
                        .child(
                            button("sc-add-cluster", "Add cluster", ButtonStyle::Secondary, t)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.viewport.update(cx, |v, cx| v.add_scenario_cluster(cx))
                                })),
                        )
                    })
                    .when(triangle, |el| {
                        el.child(
                            button("tri-delete-mesh", "Delete mesh", ButtonStyle::Danger, t)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.viewport
                                        .update(cx, |v, cx| v.delete_occlude_model(item_ref, cx))
                                })),
                        )
                    })
                    .child(
                        button("cg-save", "Save", ButtonStyle::Primary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    )
                });
            let title = div()
                .pt(px(6.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child(it.kind);
            return div()
                .flex()
                .flex_col()
                .pt(px(8.))
                .child(mode)
                .child(title)
                .child(col)
                .child(actions)
                .child(hint(
                    "Move or Rotate mode puts the widget on the item. Arrows and Page Up/Down nudge it (Shift for 1 m), comma and full stop turn it, Delete removes it, Insert adds another under the mouse.",
                    t,
                ))
                .child(caption("Mouse", t))
                .child(self.check(
                    "mouse-select",
                    "Mouse select (left click)",
                    w.mouse_select,
                    |w| w.mouse_select ^= true,
                    t,
                    cx,
                ))
                .child(self.check(
                    "hover-highlight",
                    "Highlight under the mouse",
                    w.hover_highlight,
                    |w| w.hover_highlight ^= true,
                    t,
                    cx,
                ));
        }
        let body = match (&sel, self.selection_tab) {
            (None, _) => div().child(hint("Click an item in the view to select it. Mouse select must be on. The mode sets what a click picks; in a mode other than Entity, Insert adds one of that kind under the mouse.", t)),
            (Some(s), 0) => {
                let mut col = div().flex().flex_col().pt(px(8.)).gap(px(2.));
                for (f, input) in &self.fields {
                    col = col.child(labelled(f.label(), field(input, t, window, cx), t));
                }
                let status = if s.unsaved {
                    format!("{} edits, unsaved", s.project_edits)
                } else if s.project_edits > 0 {
                    format!("{} edits, saved", s.project_edits)
                } else {
                    "No edits".into()
                };
                col.child(hint("Press Enter in a field to apply it. Rotation is in degrees.", t))
                    .child(self.entity_flags(s.fields.flags, &s.collision, t, cx))
                    .child(
                        div()
                            .pt(px(6.))
                            .flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(button("sel-focus", "Focus (F)", ButtonStyle::Secondary, t).on_click(cx.listener(|this, _, _, cx| this.viewport.read(cx).focus_selection())))
                            .child(button("sel-clear", "Deselect", ButtonStyle::Ghost, t).on_click(cx.listener(|this, _, _, cx| this.viewport.update(cx, |v, cx| v.deselect(cx)))))
                            .child(button("sel-save", "Save", ButtonStyle::Primary, t).on_click(cx.listener(|this, _, _, cx| this.save(cx)))),
                    )
                    .child(hint(status, t))
                    .children(self.lod_links(s, t, cx))
                    .child(caption("LOD and occlusion", t))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(button("lod-map", "LODs for map file", ButtonStyle::Secondary, t).on_click(cx.listener(|this, _, _, cx| this.generate_lods(LodJob::Lods, None, cx))))
                            .child(button("lod-near", "LODs within 250 m", ButtonStyle::Secondary, t).on_click(cx.listener(|this, _, _, cx| this.generate_lods(LodJob::Lods, Some(250.), cx))))
                            .child(button("occl-map", "Occluders for map file", ButtonStyle::Secondary, t).on_click(cx.listener(|this, _, _, cx| this.generate_lods(LodJob::Occluders, None, cx)))),
                    )
                    .child(hint("Builds LOD and SLOD map files over the selected entity's map file (entities with a NAME_lod model use it, the rest get proxy .ydr meshes made from their geometry), adds box occluders inside large solid entities, and writes everything to the project's generated folder. The files in use are not changed.", t))
            }
            (Some(s), 1) => {
                let mut col = div()
                    .flex()
                    .flex_col()
                    .pt(px(8.))
                    .child(info_line("Hash", format!("{:#010x}", s.fields.archetype), t))
                    .child(info_line(
                        "Entity",
                        match s.entity.interior_parts() {
                            Some((inst, child)) => {
                                format!("{child} inside the interior at entity {inst}")
                            }
                            None => s.entity.index.to_string(),
                        },
                        t,
                    ))
                    .child(info_line("LOD level", s.lod_level, t))
                    .child(info_line("Interior", if s.is_mlo { "yes" } else { "no" }, t))
                    .when(s.entity.interior_parts().is_some(), |el| {
                        el.child(hint(
                            "This entity belongs to the interior's definition: moving it moves it in every placement of that interior, as in CodeWalker.",
                            t,
                        ))
                    });
                for (k, v) in &s.details.archetype {
                    col = col.child(info_line(k.clone(), v.clone(), t));
                }
                col
            }
            (Some(_), 4) if interior.is_some() => {
                self.interior_tab(interior.as_ref().unwrap(), t, window, cx)
            }
            (Some(s), 2) => detail_rows(&s.details.drawable, "The drawable is not loaded yet.", t),
            (Some(s), _) => detail_rows(
                &s.details.extensions,
                "No extensions. Set the mode to Entity Extension or Archetype Extension to pick them in the view.",
                t,
            ),
        };
        // In Collision mode a click lands on one of two things that look alike in the view:
        // the map's own collision, or the collision inside a prop's model, which is the prop.
        let owner = (w.selection_mode == SelectionMode::Collision)
            .then(|| {
                if let Some(s) = &sel {
                    Some((
                        t.warning,
                        "Prop collision",
                        format!(
                            "This collision is built into the model of {}. It has no shape of its own to edit: moving it moves the whole prop. Click the same spot again for the map collision behind it. To take only its collision away, switch Embedded collision off below.",
                            s.archetype_name
                        ),
                    ))
                } else {
                    item.as_ref().filter(|it| it.item.kind.is_collision_part()
                        || it.item.kind == athanor_world::items::ItemKind::Collision).map(|it| (
                        t.success,
                        "Map collision",
                        format!(
                            "Part of {}, a collision file of the map. No prop is tied to it: moving it moves only the collision.",
                            it.ymap_name
                        ),
                    ))
                }
            })
            .flatten()
            .map(|(colour, title, text)| {
                div()
                    .mt(px(6.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(t.radius_small)
                    .border_1()
                    .border_color(colour)
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colour)
                            .child(title),
                    )
                    .child(div().text_size(t.small_size).text_color(t.text_muted).child(text))
            });
        let source =
            sel.as_ref().map(|s| self.source_lines(&s.ymap_name, s.ymap_path.as_deref(), t, cx));
        div()
            .flex()
            .flex_col()
            .pt(px(8.))
            .child(mode)
            .children(owner)
            .child(name)
            .children((more > 0).then(|| {
                hint(
                    format!(
                        "and {more} more selected: the widget moves and turns them together. Ctrl+Shift+click adds or takes out; a plain click selects one again."
                    ),
                    t,
                )
            }))
            .children(source)
            .child(sub)
            .child(body)
            .child(caption("Mouse", t))
            .child(self.check(
                "mouse-select",
                "Mouse select (left click)",
                w.mouse_select,
                |w| w.mouse_select ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "hover-highlight",
                "Highlight under the mouse",
                w.hover_highlight,
                |w| w.hover_highlight ^= true,
                t,
                cx,
            ))
    }

    /// The selected entity's other levels of detail: the way to its LOD, removing the object
    /// at every level, and why a LOD is still drawn up close.
    fn lod_links(
        &self,
        s: &athanor_render::Selection,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let l = &s.lod;
        let why = l.children.and_then(|(counted, left)| {
            if left == 0 {
                Some("No detail model is left to take this LOD's place, so it is drawn at any distance, without collision. Delete removes it.".to_string())
            } else if left < counted as usize {
                Some(format!("This LOD counts {counted} detail models and the loaded map files have {left}, so it is drawn at any distance. Delete removes it."))
            } else {
                None
            }
        });
        if s.entity.interior_parts().is_some()
            || (l.parent.is_none() && l.levels < 2 && why.is_none())
        {
            return None;
        }
        let mut row = div().flex().flex_wrap().gap(px(6.));
        if let Some((p, _)) = l.parent {
            row = row.child(
                button("lod-parent", "Select its LOD", ButtonStyle::Secondary, t).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.viewport.update(cx, |v, cx| v.select_entity(p, cx))
                    }),
                ),
            );
        }
        if l.levels > 1 {
            row = row.child(
                button("lod-delete", "Delete with its LODs", ButtonStyle::Secondary, t).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.viewport.update(cx, |v, cx| v.delete_selected(true, cx))
                    }),
                ),
            );
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(caption("Levels of detail", t))
                .children(l.parent.as_ref().map(|(_, n)| info_line("LOD model", n.clone(), t)))
                .children(why.map(|w| hint(w, t)))
                .child(row)
                .children((l.levels > 1).then(|| {
                    hint("Shift+Delete removes the object at every level, so no low detail shell is left behind.", t)
                })),
        )
    }

    fn options_tab(
        &mut self,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let sub = self.sub_tabs(
            "opt-sub",
            &["General", "Render", "Helpers", "Lighting"],
            self.options_tab,
            |v, i| v.options_tab = i,
            t,
            cx,
        );
        let body = match self.options_tab {
            0 => self.general(w, t, window, cx),
            1 => self.render_options(w, t, window, cx),
            2 => self.helpers(w, t, window, cx),
            _ => self.lighting(w, t, window, cx),
        };
        div().flex().flex_col().pt(px(2.)).child(sub).child(body)
    }

    fn general(
        &mut self,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let fov = self.settings(cx).viewer.fov;
        let full = window.is_fullscreen();
        let layer = |i: usize, label: &'static str, cx: &mut Context<Self>| {
            let id: &'static str = ["layer-0", "layer-1", "layer-2", "layer-d"][i];
            checkbox(
                id,
                label,
                w.collision_layers[i],
                cx.listener(move |this, _, _, cx| {
                    this.set(cx, move |s| s.world.collision_layers[i] ^= true)
                }),
                t,
            )
        };
        let layers = div()
            .flex()
            .gap(px(12.))
            .child(layer(0, "0", cx))
            .child(layer(1, "1", cx))
            .child(layer(2, "2", cx))
            .child(layer(3, "Drawable", cx));
        div()
            .flex()
            .flex_col()
            .pt(px(8.))
            .child(checkbox(
                "full-screen",
                "Full screen (borderless window)",
                full,
                |_, window, _| window.toggle_fullscreen(),
                t,
            ))
            .child(caption("Show", t))
            .child(self.check(
                "entities",
                "Show entities",
                w.entities,
                |w| w.entities ^= true,
                t,
                cx,
            ))
            .child(self.check("grass", "Show grass", w.grass, |w| w.grass ^= true, t, cx))
            .child(self.check(
                "car-gens",
                "Show car generators",
                w.car_generators,
                |w| w.car_generators ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "traffic",
                "Show traffic",
                w.traffic,
                |w| w.traffic ^= true,
                t,
                cx,
            ))
            .children(w.traffic.then(|| {
                self.slide(
                    "traffic-density",
                    w.traffic_density,
                    (0.1, 4.0, 0.1),
                    format!("Traffic {:.1}", w.traffic_density),
                    |s, x| s.world.traffic_density = x,
                    false,
                    t,
                    window,
                    cx,
                )
            }))
            .child(
                div()
                    .flex()
                    .gap(px(16.))
                    .child(self.check(
                        "timed",
                        "Show timed entities",
                        w.timed_entities,
                        |w| w.timed_entities ^= true,
                        t,
                        cx,
                    ))
                    .child(self.check(
                        "timed-always",
                        "always",
                        w.timed_entities_always,
                        |w| w.timed_entities_always ^= true,
                        t,
                        cx,
                    )),
            )
            .child(self.check(
                "interiors",
                "Show interiors",
                w.interiors,
                |w| w.interiors ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "water",
                "Show water quads",
                w.water_quads,
                |w| w.water_quads ^= true,
                t,
                cx,
            ))
            .child(caption("Collision", t))
            .child(self.check(
                "collision",
                "Show collision meshes",
                w.collision_meshes,
                |w| w.collision_meshes ^= true,
                t,
                cx,
            ))
            .child(hint("Collision/nav mesh range", t))
            .child(self.slide(
                "col-range",
                w.collision_range as f32,
                (1.0, 15.0, 1.0),
                format!("{}", w.collision_range),
                |s, x| s.world.collision_range = x as u32,
                false,
                t,
                window,
                cx,
            ))
            .child(hint("Collision mesh layers", t))
            .child(layers)
            .child(labelled(
                "Collision view",
                self.choice(
                    "col-view",
                    w.collision_view,
                    CollisionView::ALL,
                    CollisionView::label,
                    |s, v| s.world.collision_view = v,
                    t,
                    cx,
                ),
                t,
            ))
            .child(caption("Camera", t))
            .child(labelled(
                "Camera mode",
                self.choice(
                    "cam-mode",
                    w.camera_mode,
                    CameraMode::ALL,
                    CameraMode::label,
                    |s, v| s.world.camera_mode = v,
                    t,
                    cx,
                ),
                t,
            ))
            .child(hint("Field of view", t))
            .child(self.slide(
                "world-fov",
                fov,
                (30.0, 120.0, 1.0),
                format!("{fov:.0}°"),
                |s, x| s.viewer.fov = x,
                false,
                t,
                window,
                cx,
            ))
            .child(hint("Camera smoothing", t))
            .child(self.slide(
                "cam-smooth",
                w.camera_smoothing,
                (0.0, 30.0, 0.5),
                if w.camera_smoothing <= 0.0 {
                    "Off".to_string()
                } else {
                    format!("{:.1}", w.camera_smoothing)
                },
                |s, x| s.world.camera_smoothing = x,
                false,
                t,
                window,
                cx,
            ))
            .child(hint("Map view detail", t))
            .child(self.slide(
                "map-detail",
                w.map_detail,
                (0.1, 10.0, 0.1),
                format!("{:.1}", w.map_detail),
                |s, x| s.world.map_detail = x,
                false,
                t,
                window,
                cx,
            ))
            .child(caption("On exit", t))
            .child(self.check(
                "save-pos",
                "Save position on exit",
                w.save_position,
                |w| w.save_position ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "save-time",
                "Save time of day on exit",
                w.save_time,
                |w| w.save_time ^= true,
                t,
                cx,
            ))
            .child(
                div()
                    .pt(px(10.))
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        button("controls", "Controls…", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(WorldEvent::ShowSettings))),
                    )
                    .child(
                        button("advanced", "Advanced…", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(WorldEvent::ShowSettings))),
                    )
                    .child(
                        button("logs", "Logs…", ButtonStyle::Secondary, t)
                            .tooltip(|_, cx| {
                                Tooltip::view("Session logs and crash dumps, to send along", cx)
                            })
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(WorldEvent::ShowLogs))),
                    )
                    .child(
                        button("reset-world", "Reset settings", ButtonStyle::Danger, t).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.set(cx, |s| {
                                    let markers = std::mem::take(&mut s.world.markers);
                                    s.world = World { markers, ..World::default() };
                                });
                                this.reset_layout(cx);
                            }),
                        ),
                    )
                    .child(
                        button("reset-layout", "Reset panels", ButtonStyle::Secondary, t)
                            .tooltip(|_, cx| {
                                Tooltip::view("Put every panel back where it starts", cx)
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.reset_layout(cx))),
                    ),
            )
            .child(hint("Settings save as they change. Drag a panel's tab to move it, out of the window to give it its own, or a divider to resize.", t))
    }

    /// The renderer, what the path tracer traces, DLSS and frame generation.
    fn render_tracing(
        &mut self,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let stats = self.viewport.read(cx).stats();
        let stopped = stats.as_ref().and_then(|s| s.error.clone());
        let status = stats.map(|s| s.tracing).unwrap_or_default();
        let (r, d) = (&w.tracing, &w.dlss);
        let traced = w.renderer == Renderer::PathTraced;
        let mut el = div().flex().flex_col().child(caption("Ray tracing", t)).child(labelled(
            "Renderer",
            self.choice(
                "renderer",
                w.renderer,
                Renderer::ALL,
                Renderer::label,
                |s, v| s.world.renderer = v,
                t,
                cx,
            ),
            t,
        ));
        if traced {
            el = el.child(hint(
                match &status.tracing {
                    _ if stopped.is_some() => "The view stopped; the log has the reason.".into(),
                    Some(why) => format!("Not path traced: {why}."),
                    None if status.compiling.is_some() => format!(
                        "The graphics driver is compiling the ray tracing shaders: {} s. It \
                         keeps them, so the next start is quick.",
                        status.compiling.unwrap_or(0)
                    ),
                    None if !status.traced => {
                        format!("Building the map for rays: {:.0}%.", status.ready * 100.)
                    }
                    None => format!(
                        "{} instances, {} MB of structures. Denoiser: {}.",
                        status.instances,
                        status.structures >> 20,
                        if status.denoiser.is_empty() { "none" } else { status.denoiser },
                    ),
                },
                t,
            ));
            let preset = r.matches();
            el = el.child(labelled(
                "Preset",
                self.picker(
                    "tracing-preset",
                    preset.map_or("Custom", TracingPreset::label),
                    TracingPreset::ALL
                        .iter()
                        .map(|&p| (p.label().into(), preset == Some(p)))
                        .collect(),
                    |i, s| s.world.tracing = Tracing::preset(TracingPreset::ALL[i]),
                    t,
                    cx,
                ),
                t,
            ));
            el = el.child(labelled(
                "Denoiser",
                self.choice(
                    "denoiser",
                    r.denoiser,
                    Denoiser::ALL,
                    Denoiser::label,
                    |s, v| s.world.tracing.denoiser = v,
                    t,
                    cx,
                ),
                t,
            ));
            let whole = |x: u32| format!("{x}");
            let times = |x: f32| format!("{x:.2}x");
            let metres = |x: f32| format!("{x:.0} m");
            type Slide = (&'static str, &'static str, f32, (f32, f32, f32), String, SetF);
            #[rustfmt::skip]
            let slides: [Slide; 20] = [
                ("rt-samples", "Paths a pixel", r.samples as f32, (1., 16., 1.), whole(r.samples), |s, x| s.world.tracing.samples = x as u32),
                ("rt-bounces", "Bounces", r.bounces as f32, (0., 8., 1.), whole(r.bounces), |s, x| s.world.tracing.bounces = x as u32),
                ("rt-lights", "Lamps tried at each hit", r.lights as f32, (1., 32., 1.), whole(r.lights), |s, x| s.world.tracing.lights = x as u32),
                ("rt-sun", "Sun size (shadow softness)", r.sun_size, (0., 10., 0.01), format!("{:.2}°", r.sun_size), |s, x| s.world.tracing.sun_size = x),
                ("rt-lamp", "Lamp size (shadow softness)", r.lamp_size, (0., 1., 0.01), format!("{:.2} m", r.lamp_size), |s, x| s.world.tracing.lamp_size = x),
                ("rt-lamp-range", "Lamp range", r.lamp_range, (10., 20_000., 10.), metres(r.lamp_range), |s, x| s.world.tracing.lamp_range = x),
                ("rt-lamp-count", "Most lamps lit", r.lamp_count as f32, (128., 65_536., 128.), whole(r.lamp_count), |s, x| s.world.tracing.lamp_count = x as u32),
                ("rt-sky", "Sky light", r.sky, (0., 4., 0.05), times(r.sky), |s, x| s.world.tracing.sky = x),
                ("rt-bounced", "Bounced light", r.bounced, (0., 4., 0.05), times(r.bounced), |s, x| s.world.tracing.bounced = x),
                ("rt-lamps", "Lamp light", r.lamps, (0., 4., 0.05), times(r.lamps), |s, x| s.world.tracing.lamps = x),
                ("rt-emissive", "Light from signs and windows", r.emissive, (0., 20., 0.1), times(r.emissive), |s, x| s.world.tracing.emissive = x),
                ("rt-ambient", "Ambient after the last bounce", r.ambient, (0., 2., 0.05), times(r.ambient), |s, x| s.world.tracing.ambient = x),
                ("rt-reflect", "Reflection strength", r.reflection_strength, (0., 4., 0.05), times(r.reflection_strength), |s, x| s.world.tracing.reflection_strength = x),
                ("rt-rough", "Roughest surface that reflects", r.roughness_cutoff, (0., 1., 0.01), format!("{:.2}", r.roughness_cutoff), |s, x| s.world.tracing.roughness_cutoff = x),
                ("rt-range", "Kept behind the camera", r.range, (0., 2000., 10.), metres(r.range), |s, x| s.world.tracing.range = x),
                ("rt-ray", "Longest bounced ray", r.ray_length, (10., 10_000., 10.), metres(r.ray_length), |s, x| s.world.tracing.ray_length = x),
                ("rt-shadow", "Farthest shadow", r.shadow_length, (50., 20_000., 50.), metres(r.shadow_length), |s, x| s.world.tracing.shadow_length = x),
                ("rt-clamp", "Brightest path (fewer specks when low)", r.clamp, (1., 1000., 1.), format!("{:.0}", r.clamp), |s, x| s.world.tracing.clamp = x),
                ("rt-history", "Frames the built-in denoiser remembers", r.history as f32, (1., 128., 1.), whole(r.history), |s, x| s.world.tracing.history = x as u32),
                ("rt-blur", "Its blur passes", r.blur_passes as f32, (0., 5., 1.), whole(r.blur_passes), |s, x| s.world.tracing.blur_passes = x as u32),
            ];
            for (id, name, value, range, shown, set) in slides {
                el = el
                    .child(caption(name, t))
                    .child(self.slide(id, value, range, shown, set, false, t, window, cx));
            }
            el = el
                .child(self.check(
                    "rt-reflections",
                    "Reflections",
                    r.reflections,
                    |w| w.tracing.reflections ^= true,
                    t,
                    cx,
                ))
                .child(self.check(
                    "rt-glass",
                    "Glass and water reflections",
                    r.glass_reflections,
                    |w| w.tracing.glass_reflections ^= true,
                    t,
                    cx,
                ))
                .child(self.check("rt-grass", "Grass", r.grass, |w| w.tracing.grass ^= true, t, cx))
                .child(self.check(
                    "rt-grass-shadows",
                    "Grass shadows",
                    r.grass_shadows,
                    |w| w.tracing.grass_shadows ^= true,
                    t,
                    cx,
                ));
        }
        el = el
            .child(caption("DLSS", t))
            .child(labelled(
                "Upscaling",
                self.choice(
                    "dlss-mode",
                    d.mode,
                    DlssMode::ALL,
                    DlssMode::label,
                    |s, v| s.world.dlss.mode = v,
                    t,
                    cx,
                ),
                t,
            ))
            .child(labelled(
                "Model",
                self.choice(
                    "dlss-model",
                    d.model,
                    DlssModel::ALL,
                    DlssModel::label,
                    |s, v| s.world.dlss.model = v,
                    t,
                    cx,
                ),
                t,
            ))
            .child(labelled(
                "Frame generation",
                self.choice(
                    "frame-gen",
                    d.frame_gen,
                    FrameGen::ALL,
                    FrameGen::label,
                    |s, v| s.world.dlss.frame_gen = v,
                    t,
                    cx,
                ),
                t,
            ));
        if let Some(why) = &status.dlss {
            el = el.child(hint(format!("DLSS is off: {why}."), t));
        } else if d.mode != DlssMode::Off && status.render.0 > 0 {
            let ((w, h), (ow, oh)) = (status.render, status.out);
            el = el.child(hint(format!("Drawn at {w}x{h}, shown at {ow}x{oh}."), t));
        }
        if d.frame_gen != FrameGen::Off {
            if let Some(why) = &status.frame_gen {
                el = el.child(hint(format!("Frame generation is off: {why}."), t));
            } else if status.most_frames > 0 && d.frame_gen.factor() > status.most_frames {
                el = el.child(hint(format!("This card shows {}x at most.", status.most_frames), t));
            }
        }
        el
    }

    fn render_options(
        &mut self,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .pt(px(8.))
            .child(labelled(
                "Render mode",
                self.choice(
                    "render-mode",
                    w.render_mode,
                    RenderMode::ALL,
                    RenderMode::label,
                    |s, v| s.world.render_mode = v,
                    t,
                    cx,
                ),
                t,
            ))
            .child(labelled(
                "Tex coords",
                self.choice(
                    "tex-coords",
                    w.tex_coords,
                    TexCoords::ALL,
                    TexCoords::label,
                    |s, v| s.world.tex_coords = v,
                    t,
                    cx,
                ),
                t,
            ))
            .child(self.render_tracing(w, t, window, cx))
            .child(caption("Resolution scale", t))
            .child(self.slide(
                "render-scale",
                w.render_scale,
                (0.25, 2.0, 0.05),
                format!("{:.0}%", w.render_scale * 100.),
                |s, x| s.world.render_scale = x,
                false,
                t,
                window,
                cx,
            ))
            .child(caption("Textures", t))
            .child(self.check(
                "aniso",
                "Anisotropic filtering",
                w.anisotropic,
                |w| w.anisotropic ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "hd-tex",
                "HD textures",
                w.hd_textures,
                |w| w.hd_textures ^= true,
                t,
                cx,
            ))
            .child(caption("Geometry", t))
            .child(self.check(
                "wireframe",
                "Wireframe",
                w.wireframe,
                |w| w.wireframe ^= true,
                t,
                cx,
            ))
            .child(self.check("proxies", "Show proxies", w.proxies, |w| w.proxies ^= true, t, cx))
            .child(self.check(
                "wait-children",
                "Wait for children to load",
                w.wait_for_children,
                |w| w.wait_for_children ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "occlusion",
                "Hide what occluders cover",
                w.occlusion,
                |w| w.occlusion ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "texture-animation",
                "Animate textures (signs, screens, billboards)",
                w.texture_animation,
                |w| w.texture_animation ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "game-light-hue",
                "Soften daylight tints (game-like; off matches CodeWalker)",
                w.game_light_hue,
                |w| w.game_light_hue ^= true,
                t,
                cx,
            ))
            .child({
                let on = w.drawable_lods;
                checkbox(
                    "drawable-lods",
                    "Drawable LODs by distance",
                    on,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.set(cx, |s| s.world.drawable_lods ^= true)
                    }),
                    t,
                )
                .tooltip(|_, cx| {
                    Tooltip::view(
                        "Draw models with their lower detail versions further away, for speed. \
                         CodeWalker always draws full detail. Changing it reloads loaded models.",
                        cx,
                    )
                })
            })
            .child(caption("Clipping", t))
            .child(hint("Near clip", t))
            .child(self.slide(
                "near-clip",
                w.near_clip,
                (0.05, 10.0, 0.05),
                format!("{:.2} m", w.near_clip),
                |s, x| s.world.near_clip = x,
                false,
                t,
                window,
                cx,
            ))
            .child(hint("Far clip", t))
            .child(self.slide(
                "far-clip",
                w.far_clip,
                (1000.0, 100_000.0, 500.0),
                format!("{:.0} m", w.far_clip),
                |s, x| s.world.far_clip = x,
                false,
                t,
                window,
                cx,
            ))
    }

    fn helpers(
        &mut self,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .pt(px(8.))
            .child(caption("Selection", t))
            .child(self.check(
                "sel-bounds",
                "Show selection bounds",
                w.selection_bounds,
                |w| w.selection_bounds ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "sel-widget",
                "Show widget",
                w.selection_widget,
                |w| w.selection_widget ^= true,
                t,
                cx,
            ))
            .child(hint("Widget size", t))
            .child(self.slide(
                "widget-size",
                w.widget_size,
                (0.5, 3.0, 0.1),
                format!("{:.1}", w.widget_size),
                |s, x| s.world.widget_size = x,
                false,
                t,
                window,
                cx,
            ))
            .child(caption("Bounds", t))
            .child(labelled(
                "Bounds style",
                self.choice(
                    "bounds-style",
                    w.bounds_style,
                    BoundsStyle::ALL,
                    BoundsStyle::label,
                    |s, v| s.world.bounds_style = v,
                    t,
                    cx,
                ),
                t,
            ))
            .child(self.check(
                "bounds-clip",
                "Bounds depth clip",
                w.bounds_depth_clip,
                |w| w.bounds_depth_clip ^= true,
                t,
                cx,
            ))
            .child(hint("Bounds range", t))
            .child(self.slide(
                "bounds-range",
                w.bounds_range,
                (1.0, 1000.0, 1.0),
                format!("{:.0} m", w.bounds_range),
                |s, x| s.world.bounds_range = x,
                false,
                t,
                window,
                cx,
            ))
            .child(caption("Snapping", t))
            .child(labelled("Snap grid size", field(&self.grid, t, window, cx), t))
            .child(hint("Snap angle", t))
            .child(self.slide(
                "snap-angle",
                w.snap_angle,
                (0.0, 90.0, 1.0),
                if w.snap_angle == 0.0 { "Off".into() } else { format!("{:.0}°", w.snap_angle) },
                |s, x| s.world.snap_angle = x,
                false,
                t,
                window,
                cx,
            ))
            .child(caption("Paths", t))
            .child(self.check("paths", "Show paths", w.paths, |w| w.paths ^= true, t, cx))
            .child(self.check(
                "path-bounds",
                "Path bounds",
                w.path_bounds,
                |w| w.path_bounds ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "paths-clip",
                "Paths depth clip",
                w.paths_depth_clip,
                |w| w.paths_depth_clip ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "train-paths",
                "Show train paths",
                w.train_paths,
                |w| w.train_paths ^= true,
                t,
                cx,
            ))
            .child(caption("Other", t))
            .child(self.check(
                "nav-meshes",
                "Show nav meshes",
                w.nav_meshes,
                |w| w.nav_meshes ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "pop-zones",
                "Show population zones",
                w.pop_zones,
                |w| w.pop_zones ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "heightmaps",
                "Show heightmaps",
                w.heightmaps,
                |w| w.heightmaps ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "watermaps",
                "Show watermaps",
                w.watermaps,
                |w| w.watermaps ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "audio-bounds",
                "Show audio outer bounds",
                w.audio_outer_bounds,
                |w| w.audio_outer_bounds ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "skeletons",
                "Show skeletons",
                w.skeletons,
                |w| w.skeletons ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "marker-clip",
                "Marker depth clip",
                w.marker_depth_clip,
                |w| w.marker_depth_clip ^= true,
                t,
                cx,
            ))
    }

    fn lighting(
        &mut self,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let running = w.time_running;
        let mut weathers = self.viewport.read(cx).weathers();
        if weathers.is_empty() {
            weathers = WEATHERS.iter().map(|s| (*s).to_string()).collect();
        }
        let weather_opts =
            weathers.iter().map(|n| (SharedString::from(n.clone()), *n == w.weather)).collect();
        let mut clouds = self.viewport.read(cx).clouds();
        clouds.insert(0, String::new());
        let cloud_opts = clouds
            .iter()
            .map(|n| {
                let label =
                    if n.is_empty() { "None".into() } else { SharedString::from(n.clone()) };
                (label, n.eq_ignore_ascii_case(&w.clouds))
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .pt(px(8.))
            .child(self.check("hdr", "HDR rendering", w.hdr, |w| w.hdr ^= true, t, cx))
            .child(self.check("shadows", "Shadows", w.shadows, |w| w.shadows ^= true, t, cx))
            .child(self.check("skydome", "Skydome", w.skydome, |w| w.skydome ^= true, t, cx))
            .child(self.check("fog", "Fog", w.fog, |w| w.fog ^= true, t, cx))
            .child(
                div()
                    .flex()
                    .gap(px(16.))
                    .child(self.check(
                        "hd-lights",
                        "HD lights",
                        w.hd_lights,
                        |w| w.hd_lights ^= true,
                        t,
                        cx,
                    ))
                    .child(self.check(
                        "lod-lights",
                        "LOD lights",
                        w.lod_lights,
                        |w| w.lod_lights ^= true,
                        t,
                        cx,
                    )),
            )
            .child(self.check(
                "natural-amb",
                "Natural ambient light",
                w.natural_ambient,
                |w| w.natural_ambient ^= true,
                t,
                cx,
            ))
            .child(self.check(
                "artificial-amb",
                "Artificial ambient light",
                w.artificial_ambient,
                |w| w.artificial_ambient ^= true,
                t,
                cx,
            ))
            .child(caption("Right-drag", t))
            .child(self.check(
                "drag-light",
                "Control light direction (right-drag)",
                w.drag_light_direction,
                |w| {
                    w.drag_light_direction ^= true;
                    if w.drag_light_direction {
                        w.drag_time_of_day = false;
                    }
                },
                t,
                cx,
            ))
            .child(self.check(
                "drag-time",
                "Control time of day (right-drag)",
                w.drag_time_of_day,
                |w| {
                    w.drag_time_of_day ^= true;
                    if w.drag_time_of_day {
                        w.drag_light_direction = false;
                    }
                },
                t,
                cx,
            ))
            .child(caption("Time of day", t))
            .child(self.slide(
                "time-of-day",
                w.time_of_day,
                (0.0, 24.0, 1.0 / 60.0),
                w.clock(),
                |s, x| s.world.time_of_day = x.rem_euclid(24.0),
                true,
                t,
                window,
                cx,
            ))
            .child(hint("Time speed", t))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        button(
                            "time-start",
                            if running { "Stop" } else { "Start" },
                            if running { ButtonStyle::Primary } else { ButtonStyle::Secondary },
                            t,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set(cx, |s| s.world.time_running ^= true)
                        })),
                    )
                    .child(self.slide(
                        "time-speed",
                        w.time_speed,
                        (0.0, 10.0, 0.1),
                        format!("{:.1} min/sec", w.time_speed),
                        |s, x| s.world.time_speed = x,
                        false,
                        t,
                        window,
                        cx,
                    )),
            )
            .child(caption("Weather", t))
            .child(labelled(
                "Weather",
                self.picker(
                    "weather",
                    w.weather.clone(),
                    weather_opts,
                    move |i, s| {
                        if let Some(n) = weathers.get(i) {
                            s.world.weather = n.clone();
                        }
                    },
                    t,
                    cx,
                ),
                t,
            ))
            .child(self.check(
                "weather-effects",
                "Rain, snow and lightning",
                w.weather_effects.on,
                |w| w.weather_effects.on ^= true,
                t,
                cx,
            ))
            .children(w.weather_effects.on.then(|| {
                let fx = w.weather_effects;
                div()
                    .flex()
                    .flex_col()
                    .pl(px(16.))
                    .child(self.slide(
                        "weather-amount",
                        fx.amount,
                        (0.0, 2.0, 0.05),
                        format!("Rain and snow {:.2}", fx.amount),
                        |s, x| s.world.weather_effects.amount = x,
                        false,
                        t,
                        window,
                        cx,
                    ))
                    .child(self.check(
                        "wet-ground",
                        "Wet ground and puddles",
                        fx.wet_ground,
                        |w| w.weather_effects.wet_ground ^= true,
                        t,
                        cx,
                    ))
                    .child(self.check(
                        "snow-cover",
                        "Snow on the ground",
                        fx.snow_cover,
                        |w| w.weather_effects.snow_cover ^= true,
                        t,
                        cx,
                    ))
                    .child(self.check(
                        "lightning",
                        "Lightning",
                        fx.lightning,
                        |w| w.weather_effects.lightning ^= true,
                        t,
                        cx,
                    ))
            }))
            .child(labelled(
                "Region",
                self.choice(
                    "region",
                    w.region,
                    Region::ALL,
                    Region::label,
                    |s, v| s.world.region = v,
                    t,
                    cx,
                ),
                t,
            ))
            .child(labelled(
                "Clouds",
                self.picker(
                    "clouds",
                    if w.clouds.is_empty() { "None".into() } else { w.clouds.clone() },
                    cloud_opts,
                    move |i, s| {
                        if let Some(n) = clouds.get(i) {
                            s.world.clouds = n.clone();
                        }
                    },
                    t,
                    cx,
                ),
                t,
            ))
            .child(hint("Clouds draw with the sky dome on, outside the map view.", t))
    }
}

/// Name and value rows from the selection's details; a name that starts with spaces is a
/// sub-row, drawn indented and quieter.
fn detail_rows(rows: &[(String, String)], empty: &'static str, t: &Theme) -> Div {
    if rows.is_empty() {
        return div().pt(px(8.)).child(hint(empty, t));
    }
    let mut col = div().flex().flex_col().pt(px(8.));
    for (k, v) in rows {
        let depth = k.len() - k.trim_start().len();
        let line = info_line(k.trim_start().to_string(), v.clone(), t);
        col = col.child(if depth > 0 {
            div().pl(px(4. * depth as f32)).opacity(0.85).child(line)
        } else {
            div().child(line)
        });
    }
    col
}
