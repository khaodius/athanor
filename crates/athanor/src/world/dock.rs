//! The world view's dock, as deltos draws its own: the viewport and the tool panels in
//! splits and tabbed stacks. A tab is dragged to another stack, to the edge of one to split
//! it, or out of the window to give it a window of its own; a divider is dragged to resize.
//! The layout is kept in the settings, so it comes back on the next start.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use athanor_dock::{
    Axis, DropTarget, Edge, Layout, Node, PanelId, Rect, Stack, TreeId, WindowId, Zone,
};
use athanor_settings::World;
use athanor_settings::dock::{
    MARKERS, OPTIONS, PROPS, SELECTION, TIMECYCLE, TOOLS, VIEW, VIEWPORT,
};
use athanor_theme::{TabStyle, Theme};
use gpui::{
    AnyElement, AnyWindowHandle, App, Bounds, Context, FontWeight, IntoElement, MouseButton,
    Pixels, Point, Render, Subscription, Window, WindowBounds, WindowOptions, canvas, div, point,
    prelude::*, px, relative, size,
};

use super::WorldView;
use crate::ui::icons::{Icon, icon};
use crate::ui::title_bar;
use crate::ui::widgets::{ButtonStyle, MenuItem, Tooltip, button, icon_button, menu};

/// How far the pointer moves before a press on a tab becomes a drag.
const DRAG_SLOP: f32 = 5.0;
/// How far past the window's edge a dragged tab goes before it tears off.
const TEAR_MARGIN: f32 = 24.0;

/// A tab being dragged.
#[derive(Debug, Clone)]
pub(super) struct Drag {
    panel: PanelId,
    /// The window the press happened in; it receives the moves.
    source: TreeId,
    origin: Point<Pixels>,
    cursor: Point<Pixels>,
    active: bool,
    hover: Option<Hover>,
}

/// Where a drop would land, and the area to light up.
#[derive(Debug, Clone)]
struct Hover {
    tree: TreeId,
    target: DropTarget,
    highlight: Bounds<Pixels>,
    /// A tab insertion shows as a caret rather than an area.
    caret: bool,
}

/// A divider being dragged.
#[derive(Debug, Clone)]
struct SplitResize {
    tree: TreeId,
    path: Vec<usize>,
    handle: usize,
    row: bool,
    start: Point<Pixels>,
    length: f32,
    start_sizes: Vec<f32>,
}

/// One window's dock geometry, recorded as it paints, for hit tests.
#[derive(Debug, Default)]
struct TreeZones {
    root: Option<Bounds<Pixels>>,
    stacks: Vec<StackZone>,
    tabs: HashMap<PanelId, Bounds<Pixels>>,
    splits: HashMap<Vec<usize>, Bounds<Pixels>>,
}

#[derive(Debug)]
struct StackZone {
    anchor: PanelId,
    panels: Vec<PanelId>,
    strip: Option<Bounds<Pixels>>,
    content: Bounds<Pixels>,
}

type Zones = Rc<RefCell<HashMap<TreeId, TreeZones>>>;

/// The dock's state between frames.
#[derive(Default)]
pub(super) struct DockState {
    /// The layout while a divider is dragged; written to the settings when it is let go.
    live: Option<Layout>,
    drag: Option<Drag>,
    resize: Option<SplitResize>,
    zones: Zones,
    windows: HashMap<WindowId, AnyWindowHandle>,
    /// Panel windows asked to open that have not opened yet.
    opening: std::collections::HashSet<WindowId>,
    /// Where each torn-off panel came from, so docking puts it back there.
    homes: HashMap<PanelId, DropTarget>,
    /// Where the prop browser's window was when it was closed.
    props_rect: Option<Rect>,
    /// The main window's place on screen, to drop into it from a panel window.
    main_origin: Option<Point<Pixels>>,
    /// The stack, by its first panel, whose panel picker menu is open.
    menu: Option<PanelId>,
}

pub fn title(panel: PanelId) -> &'static str {
    match panel {
        VIEWPORT => "Viewport",
        VIEW => "View",
        MARKERS => "Markers",
        SELECTION => "Selection",
        OPTIONS => "Options",
        TIMECYCLE => "Timecycle",
        PROPS => "Prop browser",
        _ => "Panel",
    }
}

fn panel_icon(panel: PanelId) -> Icon {
    match panel {
        VIEW => Icon::View,
        MARKERS => Icon::Pin,
        SELECTION => Icon::Pointer,
        OPTIONS => Icon::Settings,
        TIMECYCLE => Icon::Globe,
        PROPS => Icon::Grid,
        _ => Icon::Cube,
    }
}

impl WorldView {
    /// The layout as it is drawn now.
    pub(super) fn layout(&self, cx: &App) -> Layout {
        self.dock.live.clone().unwrap_or_else(|| self.settings(cx).world.dock.clone())
    }

    /// Writes `layout` to the settings and redraws every window of the dock.
    fn commit(&mut self, layout: Layout, cx: &mut Context<Self>) {
        self.dock.live = None;
        self.state.update(cx, |s, cx| s.update_quietly(cx, |st| st.world.dock = layout));
        self.sync_windows(cx);
        cx.notify();
    }

    fn edit_layout(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Layout) -> bool) {
        let mut layout = self.layout(cx);
        if f(&mut layout) {
            self.commit(layout, cx);
        }
    }

    /// Shows `panel`: opens the side panels, and brings it to the front of its stack.
    pub(crate) fn show_panel(&mut self, panel: PanelId, cx: &mut Context<Self>) {
        if !self.settings(cx).world.panel_open {
            self.set(cx, |s| s.world.panel_open = true);
        }
        self.edit_layout(cx, |l| l.activate(panel));
        if let Some(TreeId::Floating(w)) = self.layout(cx).find(panel).map(|l| l.tree)
            && let Some(h) = self.dock.windows.get(&w)
        {
            h.update(cx, |_, window, _| window.activate_window()).ok();
        }
    }

    /// Opens the prop browser: in a window of its own, or where it was docked.
    pub(crate) fn show_props(&mut self, cx: &mut Context<Self>) {
        self.props.update(cx, |p, cx| p.focus_when_drawn(cx));
        let mut layout = self.layout(cx);
        if layout.contains(PROPS) {
            self.show_panel(PROPS, cx);
            return;
        }
        // Through the tool stack into its window, with the stack left as it was.
        let target = tool_target(&layout);
        let front = match target {
            DropTarget::Stack { anchor, .. } => {
                layout.stack_of(anchor).and_then(Stack::active_panel)
            }
            DropTarget::Root { .. } => None,
        };
        let main = self.dock.main_origin.unwrap_or(point(px(60.), px(60.)));
        let rect = self.dock.props_rect.unwrap_or(Rect {
            x: f32::from(main.x) + 120.,
            y: f32::from(main.y) + 120.,
            w: 760.,
            h: 640.,
        });
        if layout.insert(PROPS, target).is_err() || layout.detach(PROPS, Some(rect)).is_err() {
            return;
        }
        if let Some(p) = front {
            layout.activate(p);
        }
        self.commit(layout, cx);
    }

    /// Whether the prop browser is in front somewhere, so its list is worth keeping current.
    pub(super) fn props_shown(&self, cx: &App) -> bool {
        let layout = self.layout(cx);
        layout.stack_of(PROPS).and_then(Stack::active_panel) == Some(PROPS)
            && (self.settings(cx).world.panel_open
                || layout.find(PROPS).is_some_and(|l| l.tree != TreeId::Main))
    }

    /// The window `id` was closed: the prop browser goes with a window it had to itself; any
    /// other panels go back into the main window.
    fn close_window(&mut self, id: WindowId, cx: &mut Context<Self>) {
        let mut layout = self.layout(cx);
        let alone = layout.window(id).filter(|w| w.tree.panels() == [PROPS]);
        let Some(bounds) = alone.map(|w| w.bounds) else {
            self.dock_window(id, cx);
            return;
        };
        self.dock.props_rect = bounds;
        self.dock.windows.remove(&id);
        layout.remove(PROPS);
        self.commit(layout, cx);
    }

    /// Puts every panel back where it starts.
    pub(crate) fn reset_layout(&mut self, cx: &mut Context<Self>) {
        for (_, h) in self.dock.windows.drain() {
            h.update(cx, |_, window, _| window.remove_window()).ok();
        }
        self.dock.homes.clear();
        self.commit(athanor_settings::dock::default_layout(), cx);
    }

    /// Draws the dock of `tree`: the main window's, or a panel window's.
    pub(super) fn dock_view(
        &mut self,
        tree: TreeId,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if tree == TreeId::Main {
            self.dock.main_origin = Some(window.bounds().origin);
        }
        let mut layout = self.layout(cx);
        if tree == TreeId::Main && !w.panel_open {
            layout.retain(|p| p == VIEWPORT);
        }
        self.dock.zones.borrow_mut().insert(tree, TreeZones::default());
        let root = layout.tree(tree).and_then(|t| t.root.clone());
        let body = match &root {
            Some(node) => self.node(tree, node, Vec::new(), w, t, window, cx),
            None => div().size_full().bg(t.surface).into_any_element(),
        };
        let drag = self.dock.drag.clone().filter(|d| d.active);
        let hover = drag.as_ref().and_then(|d| d.hover.clone()).filter(|h| h.tree == tree);
        let ghost = drag.as_ref().filter(|d| d.source == tree).map(|d| (d.cursor, d.panel));
        let resizing = self.dock.resize.as_ref().filter(|r| r.tree == tree).map(|r| r.row);
        let zones = self.dock.zones.clone();
        div()
            .id(("dock", tree_key(tree)))
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(t.base)
            .child(body)
            .child(
                canvas(
                    move |b, _, _| {
                        zones.borrow_mut().entry(tree).or_default().root = Some(b);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(self.pointer_watch(tree, cx))
            .when_some(
                resizing,
                |el, row| {
                    if row { el.cursor_col_resize() } else { el.cursor_row_resize() }
                },
            )
            .when(drag.is_some(), |el| el.cursor_grabbing())
            .children(hover.map(|h| {
                let b = h.highlight;
                div()
                    .absolute()
                    .left(b.left())
                    .top(b.top())
                    .w(b.size.width)
                    .h(b.size.height)
                    .rounded(t.radius_small)
                    .when(h.caret, |el| el.bg(t.accent))
                    .when(!h.caret, |el| el.bg(t.accent_soft).border_2().border_color(t.accent))
            }))
            .children(ghost.map(|(at, panel)| {
                div()
                    .absolute()
                    .left(at.x + px(10.))
                    .top(at.y + px(6.))
                    .h(t.s(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(t.radius_small)
                    .bg(t.floating)
                    .border_1()
                    .border_color(t.accent)
                    .shadow_lg()
                    .text_size(t.small_size)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(icon(panel_icon(panel)).size(px(11.)).text_color(t.accent))
                    .child(title(panel))
            }))
            .into_any_element()
    }

    /// Follows the pointer over the whole window while a drag or resize is on, even past the
    /// window's edge: an element's own move handler fires only while it is hovered.
    fn pointer_watch(&self, tree: TreeId, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let moving = view.clone();
                window.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Bubble {
                        moving
                            .update(cx, |w, cx| {
                                if w.dock.drag.is_some() || w.dock.resize.is_some() {
                                    w.pointer_moved(tree, e, window, cx);
                                }
                            })
                            .ok();
                    }
                });
                let releasing = view.clone();
                window.on_mouse_event(move |e: &gpui::MouseUpEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Capture || e.button != MouseButton::Left {
                        return;
                    }
                    let consumed =
                        releasing.update(cx, |w, cx| w.pointer_released(tree, cx)).unwrap_or(false);
                    if consumed {
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    #[allow(clippy::too_many_arguments)]
    fn node(
        &mut self,
        tree: TreeId,
        node: &Node,
        path: Vec<usize>,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (axis, children) = match node {
            Node::Stack(s) => return self.stack(tree, s, w, t, window, cx),
            Node::Split { axis, children } => (*axis, children),
        };
        let row = axis == Axis::Row;
        let zones = self.dock.zones.clone();
        let record_path = path.clone();
        let mut el = div()
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .when(!row, |el| el.flex_col())
            .child(
                canvas(
                    move |b, _, _| {
                        zones.borrow_mut().entry(tree).or_default().splits.insert(record_path, b);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        let sizes: Vec<f32> = children.iter().map(|c| c.size).collect();
        for (i, child) in children.iter().enumerate() {
            if i > 0 {
                el = el.child(
                    div()
                        .flex_none()
                        .bg(t.border)
                        .when(row, |el| el.w(px(1.)).h_full())
                        .when(!row, |el| el.h(px(1.)).w_full()),
                );
            }
            let mut p = path.clone();
            p.push(i);
            let mut cell = div()
                .relative()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .flex_basis(relative(0.))
                .when(row, |el| el.h_full())
                .when(!row, |el| el.w_full())
                .child(self.node(tree, &child.node, p, w, t, window, cx));
            cell.style().flex_grow = Some(child.size.max(0.0001) * 1000.0);
            cell.style().flex_shrink = Some(1.0);
            el = el.child(cell);
        }
        // The dividers' grab areas sit over the panels, so a panel's own handlers never take
        // the press.
        let mut cumulative = 0.0;
        for i in 0..children.len().saturating_sub(1) {
            cumulative += sizes[i];
            let handle_path = path.clone();
            let start_sizes = sizes.clone();
            let active = self
                .dock
                .resize
                .as_ref()
                .is_some_and(|r| r.tree == tree && r.path == path && r.handle == i);
            let zones = self.dock.zones.clone();
            el = el.child(
                div()
                    .id(("divider", i))
                    .absolute()
                    .when(row, |el| {
                        el.top_0()
                            .bottom_0()
                            .left(relative(cumulative))
                            .ml(px(-3.))
                            .w(px(7.))
                            .cursor_col_resize()
                    })
                    .when(!row, |el| {
                        el.left_0()
                            .right_0()
                            .top(relative(cumulative))
                            .mt(px(-3.))
                            .h(px(7.))
                            .cursor_row_resize()
                    })
                    .child(
                        div()
                            .absolute()
                            .when(row, |el| el.top_0().bottom_0().left(px(2.)).w(px(3.)))
                            .when(!row, |el| el.left_0().right_0().top(px(2.)).h(px(3.)))
                            .when(active, |el| el.bg(t.accent))
                            .when(!active, |el| el.hover(|s| s.bg(t.accent_soft))),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let length = zones
                                .borrow()
                                .get(&tree)
                                .and_then(|z| z.splits.get(&handle_path).copied())
                                .map_or(800.0, |b| {
                                    f32::from(if row { b.size.width } else { b.size.height })
                                });
                            this.dock.resize = Some(SplitResize {
                                tree,
                                path: handle_path.clone(),
                                handle: i,
                                row,
                                start: e.position,
                                length,
                                start_sizes: start_sizes.clone(),
                            });
                            cx.notify();
                        }),
                    ),
            );
        }
        el.into_any_element()
    }

    fn stack(
        &mut self,
        tree: TreeId,
        s: &Stack,
        w: &World,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(active) = s.active_panel() else {
            return div().into_any_element();
        };
        let anchor = s.panels[0];
        let panels = s.panels.clone();
        let zones = self.dock.zones.clone();
        let strip_bounds = Rc::new(std::cell::Cell::new(None::<Bounds<Pixels>>));
        let viewport_only = s.panels == [VIEWPORT];
        let header = (!viewport_only).then(|| self.tab_strip(tree, s, w, t, cx));
        let record_strip = strip_bounds.clone();
        let content = if active == VIEWPORT {
            div()
                .absolute()
                .inset_0()
                .child(self.viewport.clone())
                .children(self.show_panels_button(w, t, cx))
                .into_any_element()
        } else if active == PROPS {
            // It scrolls its own grid. Not a cached view: GPUI replays a cached view's text by
            // index into the last frame's, which panics when that frame had fewer lines.
            div().absolute().inset_0().child(self.props.clone()).into_any_element()
        } else {
            div()
                .id(("dock-body", active.0))
                .absolute()
                .inset_0()
                .overflow_y_scroll()
                .px(px(10.))
                .pb(px(12.))
                .text_size(t.ui_size)
                .child(self.tool_body(active, w, t, window, cx))
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(if viewport_only { t.viewport } else { t.sidebar })
            .children(header.map(|h| {
                div().relative().flex_none().child(h).child(
                    canvas(move |b, _, _| record_strip.set(Some(b)), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                )
            }))
            .child(
                div().relative().flex_1().min_h_0().overflow_hidden().child(content).child(
                    canvas(
                        move |b, _, _| {
                            zones.borrow_mut().entry(tree).or_default().stacks.push(StackZone {
                                anchor,
                                panels: panels.clone(),
                                strip: strip_bounds.get(),
                                content: b,
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
            )
            .into_any_element()
    }

    /// The button over the viewport that brings the side panels back.
    fn show_panels_button(&self, w: &World, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        (!w.panel_open).then(|| {
            div().absolute().top(px(8.)).right(px(8.)).child(
                crate::ui::form::tool("panel-show", Icon::SidebarRight, false, false, true, t)
                    .bg(t.floating)
                    .border_1()
                    .border_color(t.border)
                    .tooltip(|_, cx| Tooltip::view("Show the side panels", cx))
                    .on_click(
                        cx.listener(|this, _, _, cx| this.set(cx, |s| s.world.panel_open = true)),
                    ),
            )
        })
    }

    fn tab_strip(
        &self,
        tree: TreeId,
        s: &Stack,
        w: &World,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = s.active_panel();
        let style = t.tab_style;
        let dragging = self.dock.drag.as_ref().filter(|d| d.active).map(|d| d.panel);
        let mut strip = div()
            .id(("strip", s.panels[0].0))
            .h(t.tab_height)
            .w_full()
            .flex()
            .when(style == TabStyle::Pill, |el| el.items_center().px(px(3.)).gap(px(2.)))
            .bg(t.base)
            .border_b_1()
            .border_color(t.border)
            .overflow_x_scroll();
        // More than one panel in a stack: one picker, to keep the strip short.
        let picker = s.panels.len() > 1 && active.is_some();
        if let Some(cur) = active.filter(|_| picker) {
            strip = strip.child(self.panel_picker(tree, s, cur, t, cx));
        }
        let tabs: &[PanelId] = if picker { &[] } else { &s.panels };
        for &panel in tabs {
            let is_active = active == Some(panel);
            let zones = self.dock.zones.clone();
            strip = strip.child(
                div()
                    .id(("tab", panel.0))
                    .relative()
                    .flex_none()
                    .pl(px(10.))
                    .pr(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(t.ui_size)
                    .cursor_pointer()
                    .map(|el| match style {
                        TabStyle::Card => el.h_full().border_r_1().border_color(t.border),
                        TabStyle::Pill => el.h(t.tab_height - t.s(8.)).rounded(t.radius),
                        _ => el.h_full(),
                    })
                    .when(is_active, |el| {
                        let el = el.text_color(t.text);
                        match style {
                            TabStyle::Card => el.bg(t.sidebar).child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .bottom(px(-1.))
                                    .h(px(1.))
                                    .bg(t.sidebar),
                            ),
                            TabStyle::Pill => el.bg(t.selected),
                            _ => el.child(
                                div()
                                    .absolute()
                                    .left(px(6.))
                                    .right(px(6.))
                                    .bottom(px(-1.))
                                    .h(px(2.))
                                    .rounded_t(px(2.))
                                    .bg(t.accent),
                            ),
                        }
                    })
                    .when(!is_active, |el| {
                        el.text_color(t.text_muted).hover(|s| s.bg(t.hover).text_color(t.text))
                    })
                    .when(dragging == Some(panel), |el| el.opacity(0.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                            this.press(panel, tree, e.position, cx)
                        }),
                    )
                    .child(icon(panel_icon(panel)).size(t.s(13.)).text_color(if is_active {
                        t.accent
                    } else {
                        t.text_faint
                    }))
                    .child(div().whitespace_nowrap().child(title(panel)))
                    .child(
                        canvas(
                            move |b, _, _| {
                                zones.borrow_mut().entry(tree).or_default().tabs.insert(panel, b);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    ),
            );
        }
        let floating = matches!(tree, TreeId::Floating(_));
        let mut tools = div().flex_none().h_full().px(px(4.)).flex().items_center().gap(px(2.));
        if let Some(panel) = active.filter(|_| !floating) {
            tools = tools
                .child(
                    icon_button(("pop", panel.0), Icon::PopOut, t)
                        .tooltip(|_, cx| Tooltip::view("Open in a new window", cx))
                        .on_click(cx.listener(move |this, _, _, cx| this.pop_out(panel, None, cx))),
                )
                .child(
                    icon_button(("hide", panel.0), Icon::SidebarRight, t)
                        .tooltip(|_, cx| Tooltip::view("Hide the side panels", cx))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set(cx, |s| s.world.panel_open = false)
                        })),
                );
        }
        let _ = w;
        strip.child(div().flex_1().h_full()).child(tools).into_any_element()
    }

    /// The active panel's name with a menu of the stack's other panels. It drags like a tab.
    fn panel_picker(
        &self,
        tree: TreeId,
        s: &Stack,
        cur: PanelId,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let anchor = s.panels[0];
        let open = self.dock.menu == Some(anchor);
        let zones = self.dock.zones.clone();
        let mut el = div()
            .id(("picker", anchor.0))
            .relative()
            .flex_none()
            .h_full()
            .pl(px(10.))
            .pr(px(8.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(t.ui_size)
            .text_color(t.text)
            .cursor_pointer()
            .when(open, |el| el.bg(t.selected))
            .when(!open, |el| el.hover(|s| s.bg(t.hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                    this.press(cur, tree, e.position, cx)
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.dock.menu = if this.dock.menu == Some(anchor) { None } else { Some(anchor) };
                cx.notify();
            }))
            .child(icon(panel_icon(cur)).size(t.s(13.)).text_color(t.accent))
            .child(div().whitespace_nowrap().font_weight(FontWeight::SEMIBOLD).child(title(cur)))
            .child(icon(Icon::ChevronDown).size(t.s(12.)).text_color(t.text_faint))
            .child(
                canvas(
                    move |b, _, _| {
                        zones.borrow_mut().entry(tree).or_default().tabs.insert(cur, b);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        if open {
            let items = s
                .panels
                .iter()
                .map(|&p| {
                    let w = cx.entity().downgrade();
                    MenuItem::new(title(p), move |_, cx| {
                        w.update(cx, |this, cx| {
                            this.dock.menu = None;
                            this.edit_layout(cx, |l| l.activate(p));
                            cx.notify();
                        })
                        .ok();
                    })
                    .checked(p == cur)
                })
                .collect();
            let w = cx.entity().downgrade();
            el = el.child(menu(
                ("picker-menu", anchor.0),
                items,
                170.,
                move |_, cx| {
                    w.update(cx, |this, cx| {
                        this.dock.menu = None;
                        cx.notify();
                    })
                    .ok();
                },
                t,
            ));
        }
        el.into_any_element()
    }

    // ---- dragging --------------------------------------------------------------------

    /// A press on a tab: shows the panel, and may become a drag.
    fn press(&mut self, panel: PanelId, source: TreeId, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.dock.drag =
            Some(Drag { panel, source, origin: at, cursor: at, active: false, hover: None });
        let layout = self.layout(cx);
        if layout.stack_of(panel).and_then(Stack::active_panel) != Some(panel) {
            self.edit_layout(cx, |l| l.activate(panel));
        }
    }

    fn pointer_moved(
        &mut self,
        tree: TreeId,
        e: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(r) = self.dock.resize.clone() {
            if r.tree != tree {
                return;
            }
            if e.pressed_button != Some(MouseButton::Left) {
                self.end_resize(cx);
                return;
            }
            let d = if r.row { e.position.x - r.start.x } else { e.position.y - r.start.y };
            let delta = f32::from(d) / r.length.max(1.0);
            let mut sizes = r.start_sizes.clone();
            let pair = sizes[r.handle] + sizes[r.handle + 1];
            let min = athanor_dock::MIN_FRACTION.min(pair / 2.0);
            let a = (sizes[r.handle] + delta).clamp(min, pair - min);
            sizes[r.handle] = a;
            sizes[r.handle + 1] = pair - a;
            let mut layout = self.layout(cx);
            layout.set_sizes(r.tree, &r.path, &sizes);
            self.dock.live = Some(layout);
            self.notify_windows(cx);
            return;
        }
        let Some(drag) = self.dock.drag.as_mut() else { return };
        if drag.source != tree {
            return;
        }
        if e.pressed_button != Some(MouseButton::Left) {
            self.dock.drag = None;
            self.notify_windows(cx);
            return;
        }
        drag.cursor = e.position;
        if !drag.active {
            let d = e.position - drag.origin;
            if f32::from(d.x).hypot(f32::from(d.y)) < DRAG_SLOP {
                return;
            }
            drag.active = true;
        }
        let drag = drag.clone();
        let size = window.viewport_size();
        let p = e.position;
        let m = px(TEAR_MARGIN);
        let outside = p.x < -m || p.y < -m || p.x > size.width + m || p.y > size.height + m;
        let screen = window.bounds().origin + p;
        let hover = if outside {
            // Over the main window from a panel window, the drop goes there.
            match (tree, self.dock.main_origin) {
                (TreeId::Floating(_), Some(origin)) => {
                    self.hover_at(TreeId::Main, screen - origin, drag.panel)
                }
                _ => None,
            }
        } else {
            self.hover_at(tree, p, drag.panel)
        };
        if outside && hover.is_none() {
            self.dock.drag = None;
            let alone = matches!(tree, TreeId::Floating(_))
                && self.layout(cx).tree(tree).is_some_and(|t| t.panels().len() == 1);
            if alone {
                // Pulling the only panel out of its window just moves the window.
                window.start_window_move();
            } else {
                self.pop_out(drag.panel, Some(screen), cx);
            }
            self.notify_windows(cx);
            return;
        }
        if let Some(d) = self.dock.drag.as_mut() {
            d.hover = hover;
        }
        self.notify_windows(cx);
    }

    /// The button came up in the window of `tree`. Returns whether a drag or resize ended,
    /// so the release does nothing else.
    fn pointer_released(&mut self, tree: TreeId, cx: &mut Context<Self>) -> bool {
        if self.dock.resize.as_ref().is_some_and(|r| r.tree == tree) {
            self.end_resize(cx);
            return true;
        }
        let Some(drag) = self.dock.drag.take() else { return false };
        if drag.source != tree {
            self.dock.drag = Some(drag);
            return false;
        }
        self.notify_windows(cx);
        if !drag.active {
            return false;
        }
        if let Some(h) = drag.hover {
            self.dock.homes.remove(&drag.panel);
            self.edit_layout(cx, |l| {
                l.move_panel(drag.panel, h.target).is_ok() && {
                    l.activate(drag.panel);
                    true
                }
            });
        }
        true
    }

    fn end_resize(&mut self, cx: &mut Context<Self>) {
        if self.dock.resize.take().is_some()
            && let Some(layout) = self.dock.live.take()
        {
            self.commit(layout, cx);
        }
        self.notify_windows(cx);
    }

    /// The drop target at `p` in the window of `tree`.
    fn hover_at(&self, tree: TreeId, p: Point<Pixels>, panel: PanelId) -> Option<Hover> {
        let zones = self.dock.zones.borrow();
        let z = zones.get(&tree)?;
        let root = z.root?;
        if !root.contains(&p) {
            return None;
        }
        if z.stacks.is_empty() {
            return Some(Hover {
                tree,
                target: DropTarget::Root { tree, zone: Zone::Center },
                highlight: root,
                caret: false,
            });
        }
        // A thin band along the outside docks beside everything.
        let band = px(12.);
        let edge = if p.x < root.left() + band {
            Some(Edge::Left)
        } else if p.x > root.right() - band {
            Some(Edge::Right)
        } else if p.y > root.bottom() - band {
            Some(Edge::Bottom)
        } else if p.y < root.top() + band {
            Some(Edge::Top)
        } else {
            None
        };
        if let Some(edge) = edge {
            return Some(Hover {
                tree,
                target: DropTarget::Root { tree, zone: Zone::Edge(edge) },
                highlight: edge_part(root, edge, 0.25),
                caret: false,
            });
        }
        for s in &z.stacks {
            let viewport = s.panels.contains(&VIEWPORT);
            if let Some(strip) = s.strip
                && strip.contains(&p)
            {
                // Between the tabs: the slot after every tab whose middle is left of p.
                let mut index = 0;
                let mut caret_x = strip.left();
                for (i, tab) in s.panels.iter().enumerate() {
                    if let Some(b) = z.tabs.get(tab) {
                        if p.x > b.center().x {
                            index = i + 1;
                            caret_x = b.right();
                        } else {
                            if i == index {
                                caret_x = b.left();
                            }
                            break;
                        }
                    }
                }
                if s.panels == [panel] {
                    return None;
                }
                return Some(Hover {
                    tree,
                    target: DropTarget::Stack { anchor: s.anchor, zone: Zone::Tab(index) },
                    highlight: Bounds {
                        origin: point(caret_x - px(1.), strip.top() + px(4.)),
                        size: size(px(2.), strip.size.height - px(8.)),
                    },
                    caret: true,
                });
            }
            if s.content.contains(&p) {
                let c = s.content;
                let fx = f32::from(p.x - c.left()) / f32::from(c.size.width).max(1.0);
                let fy = f32::from(p.y - c.top()) / f32::from(c.size.height).max(1.0);
                let (d, edge) = [
                    (fx, Edge::Left),
                    (1.0 - fx, Edge::Right),
                    (fy, Edge::Top),
                    (1.0 - fy, Edge::Bottom),
                ]
                .into_iter()
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .unwrap_or((1.0, Edge::Left));
                let alone = s.panels == [panel];
                // The viewport takes panels only beside it, never as tabs over it.
                if (d < 0.25 || viewport) && !alone {
                    return Some(Hover {
                        tree,
                        target: DropTarget::Stack { anchor: s.anchor, zone: Zone::Edge(edge) },
                        highlight: edge_part(c, edge, if viewport { 0.3 } else { 0.5 }),
                        caret: false,
                    });
                }
                if s.panels.contains(&panel) {
                    return None;
                }
                return Some(Hover {
                    tree,
                    target: DropTarget::Stack { anchor: s.anchor, zone: Zone::Center },
                    highlight: c,
                    caret: false,
                });
            }
        }
        None
    }

    // ---- panel windows ---------------------------------------------------------------

    /// Moves `panel` into a window of its own at the screen point `at`, or beside the main
    /// window's corner.
    pub(crate) fn pop_out(
        &mut self,
        panel: PanelId,
        at: Option<Point<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        if panel == VIEWPORT {
            return;
        }
        let mut layout = self.layout(cx);
        let home = home_of(&layout, panel);
        let (w, h) = if panel == PROPS { (760.0, 640.0) } else { (340.0, 600.0) };
        let origin = match (at, self.dock.main_origin) {
            (Some(p), _) => p - point(px(w / 2.), px(14.)),
            (None, Some(main)) => main + point(px(120.), px(120.)),
            (None, None) => point(px(160.), px(160.)),
        };
        let rect = Rect { x: f32::from(origin.x), y: f32::from(origin.y), w, h };
        if layout.detach(panel, Some(rect)).is_err() {
            return;
        }
        if let Some(home) = home {
            self.dock.homes.insert(panel, home);
        }
        self.commit(layout, cx);
    }

    /// Puts the panels of window `id` back into the main window.
    pub(super) fn dock_window(&mut self, id: WindowId, cx: &mut Context<Self>) {
        self.dock.windows.remove(&id);
        let mut layout = self.layout(cx);
        let Some(panels) = layout.window(id).map(|w| w.tree.panels()) else { return };
        let target = panels
            .first()
            .and_then(|p| self.dock.homes.remove(p))
            .filter(|t| match t {
                DropTarget::Stack { anchor, .. } => {
                    layout.find(*anchor).is_some_and(|l| l.tree == TreeId::Main)
                }
                DropTarget::Root { .. } => true,
            })
            .unwrap_or_else(|| tool_target(&layout));
        if layout.merge_window(id, target).is_err() {
            for p in panels {
                layout.remove(p);
            }
            athanor_settings::dock::sanitize(&mut layout);
        }
        self.commit(layout, cx);
    }

    /// Opens a window for every panel window in the layout that has none, and closes the
    /// windows the layout no longer has.
    pub(super) fn sync_windows(&mut self, cx: &mut Context<Self>) {
        let layout = self.layout(cx);
        let wanted: Vec<WindowId> = layout.floating.iter().map(|f| f.id).collect();
        let stale: Vec<WindowId> =
            self.dock.windows.keys().copied().filter(|id| !wanted.contains(id)).collect();
        for id in stale {
            if let Some(h) = self.dock.windows.remove(&id) {
                h.update(cx, |_, window, _| window.remove_window()).ok();
            }
        }
        for f in &layout.floating {
            if !self.dock.windows.contains_key(&f.id) && !self.dock.opening.contains(&f.id) {
                self.open_window(f.id, f.bounds, cx);
            }
        }
    }

    fn open_window(&mut self, id: WindowId, saved: Option<Rect>, cx: &mut Context<Self>) {
        let bounds = saved.map_or_else(
            || Bounds::centered(None, size(px(340.), px(600.)), cx),
            |r| Bounds {
                origin: point(px(r.x), px(r.y)),
                size: size(px(r.w.max(240.)), px(r.h.max(200.))),
            },
        );
        let own_bar = title_bar::own_bar(cx);
        let options = WindowOptions {
            titlebar: Some(title_bar::options("Athanor", own_bar)),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(220.), px(160.))),
            app_id: Some("athanor".into()),
            focus: true,
            show: true,
            ..Default::default()
        };
        let world = cx.entity();
        // GPUI draws a new window as it opens, and that reads this view, so it opens after
        // this update.
        cx.spawn(async move |this, cx| {
            let opened = cx.update(|cx| {
                cx.open_window(options, |window, cx| {
                    cx.new(|cx| PanelWindow::new(world.clone(), id, own_bar, window, cx))
                })
            });
            this.update(cx, |w, cx| {
                w.dock.opening.remove(&id);
                match opened {
                    Ok(handle) => {
                        w.dock.windows.insert(id, handle.into());
                    }
                    _ => w.dock_window(id, cx),
                }
            })
            .ok();
        })
        .detach();
        self.dock.opening.insert(id);
    }

    /// Redraws the main window and every panel window.
    fn notify_windows(&self, cx: &mut Context<Self>) {
        cx.notify();
    }
}

/// The drop target that puts a panel back among the tool panels of the main window.
fn tool_target(layout: &Layout) -> DropTarget {
    match TOOLS.iter().copied().find(|&p| layout.find(p).is_some_and(|l| l.tree == TreeId::Main)) {
        Some(anchor) => DropTarget::Stack { anchor, zone: Zone::Center },
        None => DropTarget::Root { tree: TreeId::Main, zone: Zone::Edge(Edge::Right) },
    }
}

/// Where `panel` sits now, as a drop target that would put it back.
fn home_of(layout: &Layout, panel: PanelId) -> Option<DropTarget> {
    let loc = layout.find(panel)?;
    if loc.tree != TreeId::Main {
        return None;
    }
    let stack = layout.stack_of(panel)?;
    if let Some(&other) = stack.panels.iter().find(|p| **p != panel) {
        return Some(DropTarget::Stack { anchor: other, zone: Zone::Center });
    }
    // Alone in its stack: beside its neighbor in the split.
    let (index, parent) = loc.path.split_last()?;
    let Some(Node::Split { axis, children }) = layout.main.node(parent) else {
        return None;
    };
    let row = *axis == Axis::Row;
    let (neighbor, edge) = if *index > 0 {
        (index - 1, if row { Edge::Right } else { Edge::Bottom })
    } else {
        (index + 1, if row { Edge::Left } else { Edge::Top })
    };
    let mut panels = Vec::new();
    children.get(neighbor)?.node.panels(&mut panels);
    let anchor = if matches!(edge, Edge::Right | Edge::Bottom) {
        *panels.last()?
    } else {
        *panels.first()?
    };
    Some(DropTarget::Stack { anchor, zone: Zone::Edge(edge) })
}

/// The part of `b` toward `edge`, `share` of its size.
fn edge_part(b: Bounds<Pixels>, edge: Edge, share: f32) -> Bounds<Pixels> {
    let (w, h) = (b.size.width, b.size.height);
    match edge {
        Edge::Left => Bounds { origin: b.origin, size: size(w * share, h) },
        Edge::Right => {
            Bounds { origin: point(b.right() - w * share, b.top()), size: size(w * share, h) }
        }
        Edge::Top => Bounds { origin: b.origin, size: size(w, h * share) },
        Edge::Bottom => {
            Bounds { origin: point(b.left(), b.bottom() - h * share), size: size(w, h * share) }
        }
    }
}

fn tree_key(tree: TreeId) -> u64 {
    match tree {
        TreeId::Main => 0,
        TreeId::Floating(w) => w.0 + 1,
    }
}

/// A window of panels torn off the main one. It has its own dock, so panels can be split and
/// tabbed in it too. Its Dock button, or closing it, puts its panels back.
pub struct PanelWindow {
    world: gpui::Entity<WorldView>,
    id: WindowId,
    /// Draws the app's own title bar, as the main window does.
    own_bar: bool,
    /// The layout last drawn, while this holds the prop browser alone and nothing is dragged.
    shown: Option<Layout>,
    _subs: Vec<Subscription>,
}

impl PanelWindow {
    fn new(
        world: gpui::Entity<WorldView>,
        id: WindowId,
        own_bar: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let closing = world.clone();
        window.on_window_should_close(cx, move |_, cx| {
            closing.update(cx, |w, cx| w.close_window(id, cx));
            true
        });
        let subs = vec![
            cx.observe(&world, |this, world, cx| {
                let w = world.read(cx);
                let layout = w.layout(cx);
                // The prop browser asks for its own redraws. A window with nothing else in it
                // follows the layout and drags, not every tick of the world view.
                let still = w.dock.drag.is_none()
                    && w.dock.resize.is_none()
                    && layout.window(this.id).is_some_and(|f| f.tree.panels() == [PROPS]);
                let shown = still.then_some(layout);
                if shown.is_none() || shown != this.shown {
                    this.shown = shown;
                    cx.notify();
                }
            }),
            cx.observe_window_bounds(window, move |this: &mut Self, window, cx| {
                let b = window.bounds();
                let rect = Rect {
                    x: f32::from(b.origin.x),
                    y: f32::from(b.origin.y),
                    w: f32::from(b.size.width),
                    h: f32::from(b.size.height),
                };
                let id = this.id;
                this.world.update(cx, |w, cx| {
                    w.state.update(cx, |s, cx| {
                        s.update_quietly(cx, |st| st.world.dock.set_window_bounds(id, rect))
                    })
                });
            }),
        ];
        Self { world, id, own_bar, shown: None, _subs: subs }
    }
}

impl Render for PanelWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.global::<Theme>().clone();
        let id = self.id;
        let tree = TreeId::Floating(id);
        let names: Vec<&str> = self
            .world
            .read(cx)
            .layout(cx)
            .window(id)
            .map(|w| w.tree.panels().into_iter().map(title).collect())
            .unwrap_or_default();
        let names = names.join(", ");
        window.set_window_title(&format!("{names} - Athanor"));
        let dock_world = self.world.clone();
        let body = self.world.update(cx, |w, cx| {
            let world = w.settings(cx).world.clone();
            w.dock_view(tree, &world, &t, window, cx)
        });
        let dock_button = button("dock", "Dock", ButtonStyle::Ghost, &t)
            .h(t.s(22.))
            .px(px(8.))
            .tooltip(|_, cx| Tooltip::view("Put back in the main window", cx))
            .on_click(move |_, window, cx| {
                dock_world.update(cx, |w, cx| w.dock_window(id, cx));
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
                Icon::Logo,
                names.into(),
                dock_button,
                window,
                &t,
            ))
            .child(div().relative().flex_1().min_h_0().child(body))
    }
}

use gpui::Div;
