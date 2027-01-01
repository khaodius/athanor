//! The main window: title bar, the tool sidebar, the page the sidebar picked and the status bar,
//! laid out and colored as deltos lays out its own.

use athanor_cli::Mode;
use athanor_theme::Theme;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, IntoElement, Render,
    SharedString, Window, div, prelude::*, px,
};

use crate::actions::*;
use crate::explorer::view::ExplorerView;
use crate::fivem::FivemView;
use crate::project::ProjectEvent;
use crate::project::view::ProjectView;
use crate::state::{AppState, StateEvent};
use crate::tools::ToolsView;
use crate::ui::icons::{Icon, icon};
use crate::ui::palette::{Item, Palette, PaletteEvent};
use crate::ui::settings::{Section, SettingsPanel};
use crate::ui::title_bar::title_bar;
use crate::world::{WorldEvent, WorldView};

/// What a palette item does.
type Run = std::rc::Rc<dyn Fn(&mut Shell, &mut Window, &mut Context<Shell>)>;

/// What fills the window beside the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Page {
    World,
    Ymap,
    Model,
    Explorer,
    Project,
    Tools,
    FiveM,
    Settings,
}

impl Page {
    const fn label(self) -> &'static str {
        match self {
            Self::World => "World",
            Self::Ymap => "Ymap",
            Self::Model => "Model",
            Self::Explorer => "Explorer",
            Self::Project => "Project",
            Self::Tools => "Tools",
            Self::FiveM => "FiveM",
            Self::Settings => "Settings",
        }
    }

    const fn icon(self) -> Icon {
        match self {
            Self::World => Icon::View,
            Self::Ymap => Icon::Map,
            Self::Model => Icon::Cube,
            Self::Explorer => Icon::Archive,
            Self::Project => Icon::Collection,
            Self::Tools => Icon::Terminal,
            Self::FiveM => Icon::Globe,
            Self::Settings => Icon::Settings,
        }
    }

    /// Whether the page can open in a window of its own. The 3D pages stay: the viewport
    /// draws into the main window, and their side panels tear off on their own.
    const fn detachable(self) -> bool {
        !matches!(self, Self::World | Self::Ymap | Self::Model)
    }

    const fn from_mode(mode: Mode) -> Self {
        match mode {
            Mode::Explorer => Self::Explorer,
            Mode::Project => Self::Project,
            Mode::Vehicles | Mode::Peds => Self::Model,
            Mode::World | Mode::Menu => Self::World,
        }
    }
}

/// A sidebar row: a page, or the reload command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    Page(Page),
    Reload,
}

pub struct Shell {
    state: Entity<AppState>,
    mode: Mode,
    page: Page,
    /// The page to go back to when settings close.
    before_settings: Page,
    /// Whether the window was opened with the app's own title bar. Windows keeps the frame a
    /// window was created with, so a change takes effect on the next start.
    own_bar: bool,
    sidebar: bool,
    /// While the sidebar's edge is dragged: the pointer's x and the width when the drag
    /// began, and the width now.
    sidebar_drag: Option<(f32, f32, f32)>,
    /// Pages open in windows of their own.
    popped: std::collections::HashMap<Page, gpui::AnyWindowHandle>,
    /// A sidebar row pressed, and where: dragged out of the window, its page tears off.
    row_drag: Option<(Page, gpui::Point<gpui::Pixels>)>,
    /// The open command palette, and what each of its items does.
    palette: Option<(Entity<Palette>, Vec<Run>, gpui::Subscription)>,
    world: Entity<WorldView>,
    project: Entity<ProjectView>,
    explorer: Entity<ExplorerView>,
    tools: Entity<ToolsView>,
    fivem: Entity<FivemView>,
    settings: Option<Entity<SettingsPanel>>,
    focus: FocusHandle,
    _subs: Vec<gpui::Subscription>,
}

impl Shell {
    pub fn new(
        state: Entity<AppState>,
        mode: Mode,
        arg: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let page = Page::from_mode(mode);
        let explorer_arg = (mode == Mode::Explorer).then_some(arg.clone()).flatten();
        let explorer = cx.new(|cx| ExplorerView::new(state.clone(), explorer_arg, cx));
        let tools = cx.new(|cx| ToolsView::new(state.clone(), cx));
        let (own_bar, index_at_start) = {
            let s = &state.read(cx).settings;
            (s.appearance.custom_title_bar, s.explorer.index_at_start)
        };
        if index_at_start || page == Page::Explorer {
            explorer.update(cx, |e, cx| e.ensure_started(cx));
        }
        let project_state = crate::project::create(state.clone(), cx);
        let world = cx.new(|cx| WorldView::new(state.clone(), project_state.clone(), window, cx));
        let viewport = world.read(cx).viewport().clone();
        let project = cx.new(|cx| ProjectView::new(project_state.clone(), viewport.clone(), cx));
        let fivem = cx.new(|cx| {
            FivemView::new(state.clone(), project_state.clone(), project.clone(), viewport, cx)
        });
        if mode == Mode::Project
            && let Some(path) =
                arg.as_deref().filter(|a| a.to_ascii_lowercase().ends_with(".cwproj"))
        {
            let path = std::path::PathBuf::from(path);
            project_state.update(cx, |p, cx| p.open_project_at(&path, cx));
        }
        let subs = vec![
            cx.observe(&explorer, |_, _, cx| cx.notify()),
            cx.observe(&tools, |this, _, cx| {
                if this.page == Page::Tools {
                    cx.notify();
                }
            }),
            cx.observe(&fivem, |this, _, cx| {
                if this.page == Page::FiveM {
                    cx.notify();
                }
            }),
            cx.observe(&world, |this, _, cx| {
                if matches!(this.page, Page::World | Page::Ymap | Page::Model) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&world, window, |this, _, e: &WorldEvent, window, cx| match e {
                WorldEvent::ShowProject => this.show(Page::Project, window, cx),
                WorldEvent::ShowSettings => this.show(Page::Settings, window, cx),
                WorldEvent::ShowLogs => {
                    this.show(Page::Settings, window, cx);
                    if let Some(s) = &this.settings {
                        s.update(cx, |s, cx| s.show_section(Section::Logs, cx));
                    }
                }
            }),
            cx.subscribe_in(&project_state, window, |this, _, e: &ProjectEvent, window, cx| {
                if *e == ProjectEvent::Show {
                    this.show(Page::Project, window, cx);
                }
            }),
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.observe(&crate::update::model(cx), |_, _, cx| cx.notify()),
            cx.subscribe_in(&state, window, |this, _, e: &StateEvent, window, cx| match e {
                StateEvent::Reload => this.explorer.update(cx, |x, cx| x.reload(cx)),
                StateEvent::ShowModel => this.show(Page::Model, window, cx),
                StateEvent::Settings => {}
            }),
        ];
        Self {
            state,
            mode,
            page,
            before_settings: page,
            own_bar,
            sidebar: true,
            sidebar_drag: None,
            popped: std::collections::HashMap::new(),
            row_drag: None,
            palette: None,
            world,
            project,
            explorer,
            tools,
            fivem,
            settings: None,
            focus: cx.focus_handle(),
            _subs: subs,
        }
    }

    fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if page == Page::Settings {
            if self.page != Page::Settings {
                self.before_settings = self.page;
            }
            if self.settings.is_none() {
                let state = self.state.clone();
                self.settings = Some(cx.new(|cx| SettingsPanel::new(state, cx)));
            }
        }
        let view_mode = match page {
            Page::World => Some(athanor_settings::ViewMode::World),
            Page::Ymap => Some(athanor_settings::ViewMode::Ymap),
            Page::Model => Some(athanor_settings::ViewMode::Model),
            _ => None,
        };
        if let Some(m) = view_mode {
            self.state.update(cx, |s, cx| s.update_settings(cx, |st| st.world.view_mode = m));
        }
        if page == Page::Explorer {
            self.explorer.update(cx, |e, cx| e.ensure_started(cx));
            let h = self.explorer.read(cx).focus_handle(cx);
            window.focus(&h, cx);
        } else if view_mode.is_some() {
            let h = self.world.read(cx).viewport().read(cx).focus_handle(cx);
            window.focus(&h, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        if let Some(h) = self.popped.get(&page) {
            h.update(cx, |_, window, _| window.activate_window()).ok();
        }
        self.page = page;
        cx.notify();
    }

    fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let to = if self.page == Page::Settings { self.before_settings } else { Page::Settings };
        self.show(to, window, cx);
    }

    fn pick(&mut self, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        match entry {
            Entry::Page(p) => self.show(p, window, cx),
            Entry::Reload => self.state.update(cx, |s, cx| s.request_reload(cx)),
        }
    }

    fn zoom(&mut self, by: Option<f32>, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.update_settings(cx, |st| {
                let a = &mut st.appearance;
                a.ui_scale = match by {
                    Some(d) => ((a.ui_scale + d) * 20.0).round() / 20.0,
                    None => 1.0,
                };
            })
        });
    }

    fn section(
        &self,
        t: &Theme,
        title: &'static str,
        entries: &[Entry],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut el = div().flex().flex_col().pb(px(10.)).child(
            div()
                .px(px(12.))
                .pt(px(10.))
                .pb(px(4.))
                .text_size(t.small_size)
                .text_color(t.text_faint)
                .child(t.header_text(title)),
        );
        for &entry in entries {
            let (label, which, active) = match entry {
                Entry::Page(p) => (p.label(), p.icon(), p == self.page),
                Entry::Reload => ("Reload", Icon::Refresh, false),
            };
            el = el.child(
                div()
                    .id(label)
                    .group(label)
                    .h(t.list_row)
                    .mx(px(6.))
                    .px(px(8.))
                    .rounded(t.radius_small)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(t.ui_size)
                    .text_color(if active { t.text } else { t.text_muted })
                    .when(active, |el| el.bg(t.selected))
                    .when(!active, |el| el.hover(|s| s.bg(t.hover).text_color(t.text)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.pick(entry, window, cx)
                    }))
                    .child(
                        icon(which)
                            .size(px(14.))
                            .text_color(if active { t.accent } else { t.text_muted })
                            .group_hover(label, |s| s.text_color(t.text)),
                    )
                    .child(div().flex_1().min_w_0().child(label))
                    .when_some(
                        match entry {
                            Entry::Page(p) if p.detachable() => Some(p),
                            _ => None,
                        },
                        |el, page| {
                            let popped = self.popped.contains_key(&page);
                            el.on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, e: &gpui::MouseDownEvent, _, _| {
                                    this.row_drag = Some((page, e.position));
                                }),
                            )
                            .child(
                                div()
                                    .id(("pop", page as usize))
                                    .flex_none()
                                    .size(px(18.))
                                    .rounded(t.radius_small)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(!popped, |el| {
                                        el.opacity(0.).group_hover(label, |s| s.opacity(1.))
                                    })
                                    .hover(|s| s.bg(t.hover))
                                    .tooltip(move |_, cx| {
                                        crate::ui::widgets::Tooltip::view(
                                            if popped {
                                                "Bring back into this window"
                                            } else {
                                                "Open in a new window (or drag out)"
                                            },
                                            cx,
                                        )
                                    })
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            cx.stop_propagation();
                                            if this.popped.contains_key(&page) {
                                                this.bring_back(page, window, cx);
                                            } else {
                                                this.pop_out(page, None, cx);
                                            }
                                        },
                                    ))
                                    .child(
                                        icon(if popped { Icon::Dock } else { Icon::PopOut })
                                            .size(px(12.))
                                            .text_color(if popped {
                                                t.accent
                                            } else {
                                                t.text_faint
                                            }),
                                    ),
                            )
                        },
                    ),
            );
        }
        el.into_any_element()
    }

    fn settings_button(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let active = self.page == Page::Settings;
        div()
            .id("settings")
            .group("settings")
            .occlude()
            .w(px(28.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.radius_small)
            .when(active, |el| el.bg(t.selected))
            .hover(|s| s.bg(t.hover))
            .cursor_pointer()
            .on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_settings(window, cx)),
            )
            .child(
                icon(Icon::Settings)
                    .size(px(15.))
                    .text_color(if active { t.accent } else { t.text_muted })
                    .group_hover("settings", |s| s.text_color(t.text)),
            )
            .into_any_element()
    }

    fn status_text(&self, cx: &App) -> SharedString {
        match self.page {
            Page::Explorer => self.explorer.read(cx).status_line().into(),
            Page::World | Page::Ymap | Page::Model => self.world.read(cx).status(cx).0.into(),
            Page::Project => "Projects are CodeWalker .cwproj files".into(),
            Page::Tools => self.tools.read(cx).status_line().into(),
            Page::FiveM => self.fivem.read(cx).status_line().into(),
            Page::Settings => {
                let s = self.state.read(cx);
                match (&s.save_error, &s.load_error) {
                    (Some(e), _) => format!("Settings not saved: {e}").into(),
                    (None, Some(e)) => format!("Settings file not loaded: {e}").into(),
                    _ => match &s.paths {
                        Some(p) => format!("Saved to {}", p.settings_file().display()).into(),
                        None => "Settings are not saved".into(),
                    },
                }
            }
        }
    }
}

impl Shell {
    /// The right side of the status bar: the renderer's counts on the 3D pages.
    fn status_right(&self, cx: &App) -> Option<String> {
        match self.page {
            Page::World | Page::Ymap | Page::Model => Some(self.world.read(cx).status(cx).1),
            Page::Explorer => self.state.read(cx).keys_status.clone(),
            Page::Tools => None,
            _ => None,
        }
    }
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Shell {
    /// Every command the palette offers now, and what each does.
    fn palette_items(&self, cx: &App) -> (Vec<Item>, Vec<Run>) {
        use athanor_settings::dock::{MARKERS, OPTIONS, SELECTION, VIEW};
        use athanor_settings::{Gizmo, Settings};
        let mut items = Vec::new();
        let mut runs: Vec<Run> = Vec::new();
        let mut add = |title: String, group: &'static str, which: Icon, run: Run| {
            items.push(Item { title: title.into(), group, icon: which });
            runs.push(run);
        };
        for page in [
            Page::World,
            Page::Ymap,
            Page::Model,
            Page::Explorer,
            Page::Project,
            Page::Tools,
            Page::FiveM,
            Page::Settings,
        ] {
            add(
                format!("Go to {}", page.label()),
                "Page",
                page.icon(),
                std::rc::Rc::new(move |this, window, cx| this.show(page, window, cx)),
            );
            if page.detachable() {
                add(
                    format!("Open {} in a new window", page.label()),
                    "Window",
                    Icon::PopOut,
                    std::rc::Rc::new(move |this, _, cx| this.pop_out(page, None, cx)),
                );
            }
        }
        add(
            "Open the prop browser (add entities)".into(),
            "Panel",
            Icon::Grid,
            std::rc::Rc::new(|this, window, cx| {
                this.show(Page::World, window, cx);
                this.world.update(cx, |w, cx| w.show_props(cx));
            }),
        );
        for (panel, name) in
            [(VIEW, "View"), (MARKERS, "Markers"), (SELECTION, "Selection"), (OPTIONS, "Options")]
        {
            add(
                format!("Show the {name} panel"),
                "Panel",
                Icon::SidebarRight,
                std::rc::Rc::new(move |this, window, cx| {
                    this.show(Page::World, window, cx);
                    this.world.update(cx, |w, cx| w.show_panel(panel, cx));
                }),
            );
            add(
                format!("Open the {name} panel in a new window"),
                "Panel",
                Icon::PopOut,
                std::rc::Rc::new(move |this, _, cx| {
                    this.world.update(cx, |w, cx| w.pop_out(panel, None, cx));
                }),
            );
        }
        add(
            "Reset the panel layout".into(),
            "Panel",
            Icon::Restore,
            std::rc::Rc::new(|this, _, cx| this.world.update(cx, |w, cx| w.reset_layout(cx))),
        );
        let set = |f: fn(&mut Settings)| -> Run {
            std::rc::Rc::new(move |this, _, cx| {
                this.state.update(cx, |s, cx| s.update_settings(cx, f));
            })
        };
        add("Select tool".into(), "Tool", Icon::Pointer, set(|s| s.world.gizmo = Gizmo::Select));
        add("Move tool".into(), "Tool", Icon::Move, set(|s| s.world.gizmo = Gizmo::Move));
        add("Rotate tool".into(), "Tool", Icon::Rotate, set(|s| s.world.gizmo = Gizmo::Rotate));
        add("Scale tool".into(), "Tool", Icon::Scale, set(|s| s.world.gizmo = Gizmo::Scale));
        add(
            "Start or stop the clock".into(),
            "Time",
            Icon::Play,
            set(|s| s.world.time_running ^= true),
        );
        add(
            "Show or hide the side panels".into(),
            "Panel",
            Icon::SidebarRight,
            set(|s| s.world.panel_open ^= true),
        );
        add(
            "Show or hide the toolbar".into(),
            "View",
            Icon::Columns,
            set(|s| s.world.toolbar ^= true),
        );
        add(
            "Show or hide the sidebar".into(),
            "View",
            Icon::SidebarLeft,
            std::rc::Rc::new(|this, _, cx| {
                this.sidebar = !this.sidebar;
                cx.notify();
            }),
        );
        add(
            "Zoom in".into(),
            "View",
            Icon::Plus,
            std::rc::Rc::new(|this, _, cx| this.zoom(Some(0.05), cx)),
        );
        add(
            "Zoom out".into(),
            "View",
            Icon::Minimize,
            std::rc::Rc::new(|this, _, cx| this.zoom(Some(-0.05), cx)),
        );
        add(
            "Actual size".into(),
            "View",
            Icon::Restore,
            std::rc::Rc::new(|this, _, cx| this.zoom(None, cx)),
        );
        add(
            "Ped viewer".into(),
            "Tools",
            Icon::Cube,
            std::rc::Rc::new(|_, _, cx| crate::actors::open_peds(cx)),
        );
        add(
            "Vehicle viewer".into(),
            "Tools",
            Icon::Cube,
            std::rc::Rc::new(|_, _, cx| crate::actors::open_vehicles(cx)),
        );
        add(
            "Reload the game files".into(),
            "Game",
            Icon::Refresh,
            std::rc::Rc::new(|this, _, cx| this.state.update(cx, |s, cx| s.request_reload(cx))),
        );
        for section in Section::ALL {
            add(
                format!("Settings: {}", section.label()),
                "Settings",
                section.icon(),
                std::rc::Rc::new(move |this, window, cx| {
                    this.show(Page::Settings, window, cx);
                    if let Some(s) = &this.settings {
                        s.update(cx, |s, cx| s.show_section(section, cx));
                    }
                }),
            );
        }
        let world = &self.state.read(cx).settings.world;
        for m in &world.markers {
            let p = m.position;
            add(
                format!("Go to {}", m.name),
                "Marker",
                Icon::Pin,
                std::rc::Rc::new(move |this, window, cx| {
                    this.show(Page::World, window, cx);
                    this.world.read(cx).viewport().read(cx).go_to(p);
                }),
            );
        }
        let mut weathers = self.world.read(cx).viewport().read(cx).weathers();
        if weathers.is_empty() {
            weathers = athanor_settings::WEATHERS.iter().map(|w| w.to_string()).collect();
        }
        for w in weathers {
            let name = w.clone();
            add(
                format!("Weather: {w}"),
                "Weather",
                Icon::Globe,
                std::rc::Rc::new(move |this, _, cx| {
                    let name = name.clone();
                    this.state
                        .update(cx, |s, cx| s.update_settings(cx, |st| st.world.weather = name));
                }),
            );
        }
        (items, runs)
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        let (items, runs) = self.palette_items(cx);
        let palette = cx.new(|cx| Palette::new(items, window, cx));
        let sub = cx.subscribe_in(&palette, window, |this, _, e: &PaletteEvent, window, cx| {
            let run = match e {
                PaletteEvent::Run(i) => {
                    this.palette.as_ref().and_then(|(_, r, _)| r.get(*i).cloned())
                }
                PaletteEvent::Dismissed => None,
            };
            this.close_palette(window, cx);
            if let Some(run) = run {
                run(this, window, cx);
            }
        });
        self.palette = Some((palette, runs, sub));
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// The view of a page that can open in its own window, made if it is not yet.
    fn page_view(&mut self, page: Page, cx: &mut Context<Self>) -> Option<gpui::AnyView> {
        match page {
            Page::Explorer => {
                self.explorer.update(cx, |e, cx| e.ensure_started(cx));
                Some(self.explorer.clone().into())
            }
            Page::Project => Some(self.project.clone().into()),
            Page::Tools => Some(self.tools.clone().into()),
            Page::FiveM => Some(self.fivem.clone().into()),
            Page::Settings => {
                let state = self.state.clone();
                let s =
                    self.settings.get_or_insert_with(|| cx.new(|cx| SettingsPanel::new(state, cx)));
                Some(s.clone().into())
            }
            _ => None,
        }
    }

    /// Opens `page` in a window of its own at the screen point `at`.
    fn pop_out(
        &mut self,
        page: Page,
        at: Option<gpui::Point<gpui::Pixels>>,
        cx: &mut Context<Self>,
    ) {
        if !page.detachable() {
            return;
        }
        if let Some(h) = self.popped.get(&page) {
            h.update(cx, |_, window, _| window.activate_window()).ok();
            return;
        }
        let Some(view) = self.page_view(page, cx) else { return };
        let shell = cx.entity().downgrade();
        let handle = crate::ui::popout::PageWindow::open(
            view,
            page.label().into(),
            page.icon(),
            at,
            move |cx| {
                shell.update(cx, |this, cx| this.page_docked(page, cx)).ok();
            },
            cx,
        );
        if let Some(h) = handle {
            self.popped.insert(page, h);
        }
        cx.notify();
    }

    /// The window of `page` docked or closed: the page is back in the main window.
    fn page_docked(&mut self, page: Page, cx: &mut Context<Self>) {
        self.popped.remove(&page);
        cx.notify();
    }

    /// Closes the window of `page` and shows the page here.
    fn bring_back(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(h) = self.popped.remove(&page) {
            h.update(cx, |_, window, _| window.remove_window()).ok();
        }
        self.show(page, window, cx);
    }

    /// What the main window shows for a page that is in a window of its own.
    fn popped_placeholder(&self, page: Page, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .bg(t.surface)
            .child(icon(Icon::PopOut).size(px(28.)).text_color(t.text_faint))
            .child(
                div()
                    .text_color(t.text_muted)
                    .child(format!("{} is open in its own window.", page.label())),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        crate::ui::widgets::button(
                            "popped-show",
                            "Show it",
                            crate::ui::widgets::ButtonStyle::Secondary,
                            t,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.pop_out(page, None, cx))),
                    )
                    .child(
                        crate::ui::widgets::button(
                            "popped-back",
                            "Bring it back",
                            crate::ui::widgets::ButtonStyle::Primary,
                            t,
                        )
                        .on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.bring_back(page, window, cx)
                            }),
                        ),
                    ),
            )
            .into_any_element()
    }

    /// While a sidebar row is held, follows the pointer over the whole window; past the
    /// window's edge the row's page tears off into its own window.
    fn row_drag_watch(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.row_drag?;
        let view = cx.entity().downgrade();
        Some(
            gpui::canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let moving = view.clone();
                    window.on_mouse_event(move |e: &gpui::MouseMoveEvent, _, window, cx| {
                        moving
                            .update(cx, |this, cx| {
                                let Some((page, _)) = this.row_drag else { return };
                                if e.pressed_button != Some(gpui::MouseButton::Left) {
                                    this.row_drag = None;
                                    cx.notify();
                                    return;
                                }
                                let size = window.viewport_size();
                                let (p, m) = (e.position, px(16.));
                                if p.x < -m
                                    || p.y < -m
                                    || p.x > size.width + m
                                    || p.y > size.height + m
                                {
                                    this.row_drag = None;
                                    let screen = window.bounds().origin + p;
                                    this.pop_out(page, Some(screen), cx);
                                }
                            })
                            .ok();
                    });
                    let releasing = view.clone();
                    window.on_mouse_event(move |e: &gpui::MouseUpEvent, _, _, cx| {
                        if e.button == gpui::MouseButton::Left {
                            releasing
                                .update(cx, |this, cx| {
                                    if this.row_drag.take().is_some() {
                                        cx.notify();
                                    }
                                })
                                .ok();
                        }
                    });
                },
            )
            .absolute()
            .size_0(),
        )
    }

    /// The sidebar's right edge, dragged to resize it.
    fn sidebar_grip(&self, width: f32, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.sidebar_drag.is_some();
        let view = cx.entity().downgrade();
        let scale = t.scale.max(0.1);
        div()
            .id("sidebar-grip")
            .relative()
            .flex_none()
            .w(px(0.))
            .h_full()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-4.))
                    .w(px(7.))
                    .cursor_col_resize()
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(2.))
                            .w(px(3.))
                            .when(active, |el| el.bg(t.accent))
                            .when(!active, |el| el.hover(|s| s.bg(t.accent_soft))),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.sidebar_drag = Some((f32::from(e.position.x), width, width));
                            cx.notify();
                        }),
                    ),
            )
            .when(active, |el| {
                // Follow the pointer over the whole window, not just over the grip.
                el.child(
                    gpui::canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let moving = view.clone();
                            window.on_mouse_event(move |e: &gpui::MouseMoveEvent, _, _, cx| {
                                moving
                                    .update(cx, |this, cx| {
                                        let Some((x0, w0, _)) = this.sidebar_drag else { return };
                                        if e.pressed_button != Some(gpui::MouseButton::Left) {
                                            this.end_sidebar_drag(cx);
                                            return;
                                        }
                                        let w = (w0 + (f32::from(e.position.x) - x0) / scale)
                                            .clamp(140.0, 480.0);
                                        this.sidebar_drag = Some((x0, w0, w));
                                        cx.notify();
                                    })
                                    .ok();
                            });
                            let releasing = view.clone();
                            window.on_mouse_event(move |e: &gpui::MouseUpEvent, phase, _, cx| {
                                if phase == gpui::DispatchPhase::Capture
                                    && e.button == gpui::MouseButton::Left
                                {
                                    releasing.update(cx, |this, cx| this.end_sidebar_drag(cx)).ok();
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
    }

    fn end_sidebar_drag(&mut self, cx: &mut Context<Self>) {
        if let Some((_, _, w)) = self.sidebar_drag.take() {
            self.state.update(cx, |s, cx| s.update_quietly(cx, |st| st.window.sidebar_width = w));
            cx.notify();
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.global::<Theme>().clone();
        let opacity = self.state.read(cx).settings.appearance.window_opacity;
        let title = format!("{} · GTA V legacy", self.page.label());
        let _ = self.mode;

        let sidebar_width = self
            .sidebar_drag
            .map_or(self.state.read(cx).settings.window.sidebar_width, |(_, _, w)| w);
        let sidebar = self.sidebar.then(|| {
            div()
                .relative()
                .flex_none()
                .w(px((sidebar_width * t.scale).round()))
                .h_full()
                .flex()
                .flex_col()
                .bg(t.sidebar)
                .border_r_1()
                .border_color(t.border)
                .child(self.section(
                    &t,
                    "View",
                    &[Entry::Page(Page::World), Entry::Page(Page::Ymap), Entry::Page(Page::Model)],
                    cx,
                ))
                .child(self.section(
                    &t,
                    "Tools",
                    &[
                        Entry::Page(Page::Explorer),
                        Entry::Page(Page::Project),
                        Entry::Page(Page::Tools),
                        Entry::Page(Page::FiveM),
                        Entry::Reload,
                    ],
                    cx,
                ))
                .child(div().flex_1())
                .when(!self.own_bar, |el| {
                    el.child(self.section(&t, "App", &[Entry::Page(Page::Settings)], cx))
                })
        });

        let page: AnyElement = if self.popped.contains_key(&self.page) {
            self.popped_placeholder(self.page, &t, cx)
        } else {
            match self.page {
                Page::World | Page::Ymap | Page::Model => self.world.clone().into_any_element(),
                Page::Project => self.project.clone().into_any_element(),
                Page::Explorer => self.explorer.clone().into_any_element(),
                Page::Tools => self.tools.clone().into_any_element(),
                Page::FiveM => self.fivem.clone().into_any_element(),
                Page::Settings => match &self.settings {
                    Some(s) => s.clone().into_any_element(),
                    None => div().into_any_element(),
                },
            }
        };

        let status = div()
            .flex_none()
            .h(px((24. * t.scale).round()))
            .w_full()
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(16.))
            .bg(t.base)
            .border_t_1()
            .border_color(t.border)
            .text_size(t.small_size)
            .text_color(t.text_faint)
            .overflow_hidden()
            .child(div().flex_1().min_w_0().truncate().child(self.status_text(cx)))
            .when_some(self.status_right(cx), |el, k| {
                // Fixed-width digits, so the counts changing never shifts the line.
                el.child(
                    div()
                        .flex_none()
                        .max_w(px(1100.))
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .child(k),
                )
            });
        let show_status = !matches!(self.page, Page::World | Page::Ymap | Page::Model)
            || self.world.read(cx).shows_status_bar(cx);

        let bar = self.own_bar.then(|| {
            let right = div()
                .flex()
                .items_center()
                .children(crate::update::pill(&t, cx))
                .child(self.settings_button(&t, cx))
                .into_any_element();
            title_bar(&title, right, window, &t)
        });

        div()
            .id("shell")
            .key_context("Shell")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(t.base)
            .when(opacity < 0.999, |el| el.opacity(opacity))
            .font_family(t.ui_font.clone())
            .text_size(t.ui_size)
            .text_color(t.text)
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.toggle_settings(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ShowWorld, window, cx| this.show(Page::World, window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowExplorer, window, cx| {
                this.show(Page::Explorer, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowProject, window, cx| {
                    this.show(Page::Project, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(Some(0.05), cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(Some(-0.05), cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom(None, cx)))
            .on_action(
                cx.listener(|this, _: &CommandPalette, window, cx| this.open_palette(window, cx)),
            )
            // Wherever the focus is on a world page (a field of the panel as much as the view).
            .on_action(cx.listener(|this, _: &SaveWorld, _, cx| {
                if matches!(this.page, Page::World | Page::Ymap | Page::Model) {
                    this.world.update(cx, |w, cx| w.save(cx));
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.sidebar = !this.sidebar;
                cx.notify();
            }))
            .children(bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .children(sidebar)
                    .children(self.sidebar.then(|| self.sidebar_grip(sidebar_width, &t, cx)))
                    .child(div().flex_1().min_w_0().h_full().child(page)),
            )
            .when(show_status, |el| el.child(status))
            .children(self.row_drag_watch(cx))
            .when_some(self.palette.as_ref().map(|(p, _, _)| p.clone()), |el, palette| {
                el.child(
                    div()
                        .id("palette-backdrop")
                        .absolute()
                        .inset_0()
                        .flex()
                        .justify_center()
                        .pt(px(72.))
                        .px(px(16.))
                        .bg(gpui::black().opacity(0.25))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
                        )
                        .child(div().child(palette)),
                )
            })
    }
}
