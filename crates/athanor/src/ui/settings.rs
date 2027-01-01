//! Settings, grouped into sections down the left, laid out and behaving as deltos's settings
//! screen does. Every change applies at once and is written to `settings.toml` a moment later.

use std::path::PathBuf;

use athanor_settings::{
    Appearance, Density, ExplorerView, ExtractForm, HeaderStyle, KEYBIND_ACTIONS, Palette,
    Settings, SizeUnits, SortColumn, TabStyle, ThemeMode, TitleBarStyle, parse_color,
};
use athanor_theme::{BUNDLED_MONO_FONTS, BUNDLED_UI_FONTS, Theme, color, colors, theme, to_rgb};
use gpui::{
    AnyElement, App, AppContext, ClickEvent, Context, Div, ElementId, Entity, FontWeight,
    IntoElement, PathPromptOptions, Render, SharedString, Subscription, Window, div, prelude::*,
    px,
};

use crate::state::{AppState, StateEvent};
use crate::ui::color_picker::{ColorEvent, ColorPicker};
use crate::ui::icons::{Icon, icon};
use crate::ui::slider::slider;
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::widgets::{ButtonStyle, MenuItem, button, field, menu, segmented, switch};
use crate::update::Status;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Appearance,
    Game,
    Explorer,
    Viewer,
    Keybindings,
    Updates,
    Logs,
    About,
}

impl Section {
    pub const ALL: [Self; 8] = [
        Self::Appearance,
        Self::Game,
        Self::Explorer,
        Self::Viewer,
        Self::Keybindings,
        Self::Updates,
        Self::Logs,
        Self::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Game => "Game",
            Self::Explorer => "Explorer",
            Self::Viewer => "3D views",
            Self::Keybindings => "Keyboard",
            Self::Updates => "Updates",
            Self::Logs => "Logs",
            Self::About => "About",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Appearance => Icon::Settings,
            Self::Game => Icon::Key,
            Self::Explorer => Icon::Folder,
            Self::Viewer => Icon::Cube,
            Self::Keybindings => Icon::Terminal,
            Self::Updates => Icon::Refresh,
            Self::Logs => Icon::FileText,
            Self::About => Icon::Logo,
        }
    }
}

/// Accent presets, as 0xRRGGBB.
const ACCENTS: [u32; 12] = [
    0x2F7CF6, 0x4F5BD5, 0x7C5CF6, 0xB45AF2, 0xD9467A, 0xE5484D, 0xEE7D2B, 0xD4A20F, 0x2E9F5E,
    0x12A0A0, 0x0EA5E9, 0x6E6E73,
];

/// Text colors offered as swatches: dark ones for light mode, light ones for dark mode.
const LIGHT_TEXTS: [u32; 6] = [0x000000, 0x1D1D20, 0x2B2B30, 0x1B2430, 0x2A251F, 0x1F2A22];
const DARK_TEXTS: [u32; 8] =
    [0xFFFFFF, 0xE6E6E6, 0xDDE3EE, 0xEEE2D8, 0xDCE8E0, 0xE9E1F0, 0xF2D99A, 0xA8E6B8];

/// Viewport backgrounds offered as swatches beside "follow the theme".
const VIEWPORT_BACKGROUNDS: [u32; 6] = [0x000000, 0x1B1B1D, 0x2A2D34, 0x3A4A5C, 0x7F8C99, 0xBFC8D0];

/// Accent tint steps: off, subtle, medium, strong.
const TINTS: [(&str, u32); 4] = [("Off", 0), ("Subtle", 5), ("Medium", 10), ("Strong", 18)];

/// Which font a font menu sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FontTarget {
    Ui,
    Mono,
    List,
}

/// Which path a path field sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathTarget {
    GameFolder,
    Exe,
    Magic,
    ExtractFolder,
}

impl PathTarget {
    const ALL: [Self; 4] = [Self::GameFolder, Self::Exe, Self::Magic, Self::ExtractFolder];

    fn get(self, s: &Settings) -> Option<&PathBuf> {
        match self {
            Self::GameFolder => s.game.folder.as_ref(),
            Self::Exe => s.game.exe.as_ref(),
            Self::Magic => s.game.magic.as_ref(),
            Self::ExtractFolder => s.explorer.extract_folder.as_ref(),
        }
    }

    fn set(self, s: &mut Settings, v: Option<PathBuf>) {
        match self {
            Self::GameFolder => s.game.folder = v,
            Self::Exe => s.game.exe = v,
            Self::Magic => s.game.magic = v,
            Self::ExtractFolder => s.explorer.extract_folder = v,
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Self::GameFolder => "Found automatically",
            Self::Exe => "GTA5.exe in the game folder",
            Self::Magic => "Beside the app, or in the game folder",
            Self::ExtractFolder => "Ask every time",
        }
    }

    fn picks_folder(self) -> bool {
        matches!(self, Self::GameFolder | Self::ExtractFolder)
    }
}

pub struct SettingsPanel {
    state: Entity<AppState>,
    section: Section,
    accent_hex: Entity<TextInput>,
    accent_picker: Entity<ColorPicker>,
    /// The text color of the mode on screen: its hex field and picker.
    text_hex: Entity<TextInput>,
    text_picker: Entity<ColorPicker>,
    viewport_hex: Entity<TextInput>,
    theme_name: Entity<TextInput>,
    paths: Vec<(PathTarget, Entity<TextInput>)>,
    font_menu: Option<FontTarget>,
    /// The system's font families, read when a font menu first opens.
    system_fonts: Option<Vec<String>>,
    keys: Vec<(&'static str, Entity<TextInput>)>,
    theme_menu: bool,
    /// A line under the theme file controls after saving or opening one.
    theme_note: Option<String>,
    /// The log file shown in Logs, and its last lines as read.
    log: Option<(std::path::PathBuf, Vec<String>)>,
    _subs: Vec<Subscription>,
}

fn hex(c: u32) -> String {
    format!("#{c:06X}")
}

impl SettingsPanel {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let s = state.read(cx).settings.clone();
        let text_input =
            |placeholder: &'static str, text: Option<String>, cx: &mut Context<Self>| {
                cx.new(|cx| {
                    let mut i = TextInput::new(placeholder, cx);
                    if let Some(t) = text {
                        i.set_text(t, cx);
                    }
                    i
                })
            };
        let accent_hex = text_input("#2F7CF6", Some(hex(s.appearance.accent)), cx);
        let keys: Vec<_> = KEYBIND_ACTIONS
            .iter()
            .map(|(action, default, _)| {
                (*action, text_input(default, s.keybinds.get(action).map(str::to_owned), cx))
            })
            .collect();
        let paths: Vec<_> = PathTarget::ALL
            .iter()
            .map(|&p| {
                (p, text_input(p.placeholder(), p.get(&s).map(|v| v.display().to_string()), cx))
            })
            .collect();
        let accent_picker = cx.new(|cx| ColorPicker::new(s.appearance.accent, cx));
        let text_now = to_rgb(theme(cx).text);
        let text_hex = text_input("#E6E6E6", Some(hex(text_now)), cx);
        let text_picker = cx.new(|cx| ColorPicker::new(text_now, cx));
        let viewport_hex = text_input("Theme", s.appearance.viewport_background.map(hex), cx);
        let theme_name = text_input("My theme", None, cx);

        let mut subs = vec![cx.subscribe(&state, |this, state, e, cx| {
            if *e == StateEvent::Settings {
                // A swatch, the hex field or a reset moved the accent: the picker follows.
                let accent = state.read(cx).settings.appearance.accent;
                this.accent_picker.update(cx, |p, cx| p.set_rgb(accent, cx));
                // The text color too, and a change of mode shows the other mode's color.
                let text = to_rgb(theme(cx).text);
                this.text_picker.update(cx, |p, cx| p.set_rgb(text, cx));
                this.text_hex.update(cx, |i, cx| i.set_text(hex(text), cx));
                cx.notify();
            }
        })];
        subs.push(cx.observe(&crate::update::model(cx), |_, _, cx| cx.notify()));
        subs.push(cx.subscribe(&text_picker, |this, _, e, cx| {
            let ColorEvent::Changed(c) = *e;
            this.set_text_color(Some(c), cx);
        }));
        subs.push(cx.subscribe(&text_hex, |this, input, e, cx| {
            if matches!(e, InputEvent::Submit | InputEvent::Cancel) {
                let parsed = parse_color(input.read(cx).text());
                if let (InputEvent::Submit, Some(rgba)) = (e, parsed) {
                    this.set_text_color(Some(rgba >> 8), cx);
                }
                let current = to_rgb(theme(cx).text);
                input.update(cx, |i, cx| i.set_text(hex(current), cx));
            }
        }));
        subs.push(cx.subscribe(&accent_picker, |this, _, e, cx| {
            let ColorEvent::Changed(c) = *e;
            this.accent_hex.update(cx, |i, cx| i.set_text(hex(c), cx));
            this.set(cx, move |s| s.appearance.accent = c);
        }));
        // A typed accent applies on Enter; anything that is not a color puts the current one
        // back.
        subs.push(cx.subscribe(&accent_hex, |this, input, e, cx| {
            if matches!(e, InputEvent::Submit | InputEvent::Cancel) {
                let parsed = parse_color(input.read(cx).text());
                if let (InputEvent::Submit, Some(rgba)) = (e, parsed) {
                    this.set(cx, move |s| s.appearance.accent = rgba >> 8);
                }
                let current = this.state.read(cx).settings.appearance.accent;
                input.update(cx, |i, cx| i.set_text(hex(current), cx));
            }
        }));
        subs.push(cx.subscribe(&viewport_hex, |this, input, e, cx| {
            if matches!(e, InputEvent::Submit | InputEvent::Cancel) {
                let text = input.read(cx).text().trim().to_owned();
                if *e == InputEvent::Submit {
                    if text.is_empty() {
                        this.set(cx, |s| s.appearance.viewport_background = None);
                    } else if let Some(rgba) = parse_color(&text) {
                        this.set(cx, move |s| s.appearance.viewport_background = Some(rgba >> 8));
                    }
                }
                let current = this.state.read(cx).settings.appearance.viewport_background;
                input.update(cx, |i, cx| i.set_text(current.map(hex).unwrap_or_default(), cx));
            }
        }));
        subs.push(cx.subscribe(&theme_name, |this, _, e, cx| {
            if *e == InputEvent::Submit {
                this.save_theme_file(cx);
            }
        }));
        for (target, input) in &paths {
            let target = *target;
            subs.push(cx.subscribe(input, move |this, input, e, cx| match e {
                InputEvent::Submit => {
                    let text = input.read(cx).text().trim().trim_matches('"').to_owned();
                    let v = (!text.is_empty()).then(|| PathBuf::from(text));
                    this.set(cx, move |s| target.set(s, v));
                }
                InputEvent::Cancel => this.show_path(target, cx),
                InputEvent::Changed => {}
            }));
        }
        for (action, input) in &keys {
            let action = *action;
            subs.push(cx.subscribe(input, move |this, input, e, cx| match e {
                InputEvent::Submit => {
                    let keys = input.read(cx).text().trim().to_lowercase();
                    this.set(cx, |s| {
                        s.keybinds.0.insert(action.to_owned(), keys);
                    });
                }
                InputEvent::Cancel => {
                    let current =
                        this.state.read(cx).settings.keybinds.get(action).unwrap_or("").to_owned();
                    input.update(cx, |i, cx| i.set_text(current, cx));
                }
                InputEvent::Changed => {}
            }));
        }
        Self {
            state,
            section: Section::Appearance,
            accent_hex,
            accent_picker,
            text_hex,
            text_picker,
            viewport_hex,
            theme_name,
            paths,
            font_menu: None,
            system_fonts: None,
            keys,
            theme_menu: false,
            theme_note: None,
            log: None,
            _subs: subs,
        }
    }

    fn set(&self, cx: &mut App, f: impl FnOnce(&mut Settings)) {
        self.state.update(cx, |s, cx| s.update_settings(cx, f));
    }

    fn show_path(&self, target: PathTarget, cx: &mut App) {
        let current = target.get(&self.state.read(cx).settings).map(|p| p.display().to_string());
        if let Some((_, input)) = self.paths.iter().find(|(t, _)| *t == target) {
            input.update(cx, |i, cx| i.set_text(current.unwrap_or_default(), cx));
        }
    }

    /// Asks the system for a file or folder and sets the path to it.
    fn browse(&self, target: PathTarget, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !target.picks_folder(),
            directories: target.picks_folder(),
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut picked))) = rx.await else { return };
            let Some(p) = picked.pop() else { return };
            let _ = this.update(cx, |this, cx| {
                this.set(cx, move |s| target.set(s, Some(p)));
                this.show_path(target, cx);
            });
        })
        .detach();
    }

    /// Sets the text color of the mode on screen; `None` goes back to the palette's.
    fn set_text_color(&self, c: Option<u32>, cx: &mut App) {
        let dark = theme(cx).dark;
        self.set(cx, move |s| {
            if dark {
                s.appearance.dark_text = c;
            } else {
                s.appearance.light_text = c;
            }
        });
    }

    /// Writes the colors on screen to a theme file named by the field, and picks it.
    fn save_theme_file(&mut self, cx: &mut Context<Self>) {
        let name = self.theme_name.read(cx).text().trim().to_owned();
        let name = if name.is_empty() { "My theme".to_owned() } else { name };
        let stem: String = name
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
            .collect();
        let file = theme(cx).to_file(&name);
        let paths = self.state.read(cx).paths.clone();
        self.theme_note = Some(match paths.map(|p| p.write_theme(&stem, &file)) {
            Some(Ok(path)) => {
                self.state.update(cx, |s, cx| {
                    s.rescan_themes(cx);
                    s.update_settings(cx, |st| st.appearance.custom_theme = Some(stem.clone()));
                });
                format!("Saved {}", path.display())
            }
            Some(Err(e)) => format!("Could not save the theme: {e}"),
            None => "There is no settings folder to save themes in.".into(),
        });
        cx.notify();
    }

    /// The text color control: swatches for the mode on screen, the hex field, Default and the
    /// picker.
    fn text_color_control(
        &self,
        a: &Appearance,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = if t.dark { a.dark_text } else { a.light_text };
        let presets: &[u32] = if t.dark { &DARK_TEXTS } else { &LIGHT_TEXTS };
        let mut swatches = div().flex().flex_wrap().gap(px(6.)).max_w(px(240.));
        for (i, c) in presets.iter().copied().enumerate() {
            let w = cx.entity().downgrade();
            swatches = swatches.child(
                div()
                    .id(("text-color", i))
                    .size(px(18.))
                    .rounded_full()
                    .bg(color(c))
                    .cursor_pointer()
                    .border_2()
                    .border_color(if current == Some(c) { t.accent } else { t.border_strong })
                    .on_click(move |_, _, cx| {
                        w.update(cx, |this, cx| this.set_text_color(Some(c), cx)).ok();
                    }),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(swatches)
                    .child(div().w(px(84.)).child(field(&self.text_hex, t, window, cx)))
                    .child(
                        button("text-color-default", "Default", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.set_text_color(None, cx))),
                    ),
            )
            .child(self.text_picker.clone())
            .into_any_element()
    }

    /// The viewport background: follow the theme, a swatch or a typed color.
    fn viewport_control(
        &self,
        a: &Appearance,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div().flex().items_center().gap(px(6.));
        let follow = a.viewport_background.is_none();
        row = row.child(
            button(
                "viewport-follow",
                "Theme",
                if follow { ButtonStyle::Primary } else { ButtonStyle::Secondary },
                t,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.set(cx, |s| s.appearance.viewport_background = None);
                this.viewport_hex.update(cx, |i, cx| i.set_text("", cx));
            })),
        );
        for (i, c) in VIEWPORT_BACKGROUNDS.iter().copied().enumerate() {
            let w = cx.entity().downgrade();
            row = row.child(
                div()
                    .id(("viewport-bg", i))
                    .size(px(18.))
                    .rounded_full()
                    .bg(color(c))
                    .cursor_pointer()
                    .border_2()
                    .border_color(if a.viewport_background == Some(c) {
                        t.accent
                    } else {
                        t.border_strong
                    })
                    .on_click(move |_, _, cx| {
                        w.update(cx, |this, cx| {
                            this.set(cx, |s| s.appearance.viewport_background = Some(c));
                            this.viewport_hex.update(cx, |i, cx| i.set_text(hex(c), cx));
                        })
                        .ok();
                    }),
            );
        }
        row.child(div().w(px(84.)).child(field(&self.viewport_hex, t, window, cx)))
            .into_any_element()
    }

    /// The font picker for one setting: the fonts the app ships first, then the system's.
    fn font_picker(
        &mut self,
        target: FontTarget,
        current: Option<String>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (bundled, default): (&[&str], &str) = match target {
            FontTarget::Ui => (&BUNDLED_UI_FONTS, BUNDLED_UI_FONTS[0]),
            FontTarget::Mono => (&BUNDLED_MONO_FONTS, BUNDLED_MONO_FONTS[0]),
            FontTarget::List => (&BUNDLED_UI_FONTS, "Same as the interface"),
        };
        let shown: SharedString = current.clone().unwrap_or_else(|| default.into()).into();
        let id: &'static str = match target {
            FontTarget::Ui => "font-ui",
            FontTarget::Mono => "font-mono",
            FontTarget::List => "font-list",
        };
        let family = match target {
            FontTarget::Ui => t.ui_font.clone(),
            FontTarget::Mono => t.mono_font.clone(),
            FontTarget::List => t.list_font.clone(),
        };
        let mut picker = div()
            .id(id)
            .relative()
            .w(px(200.))
            .h(t.s(26.))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .rounded(t.radius_small)
            .bg(t.input)
            .border_1()
            .border_color(t.border_strong)
            .cursor_pointer()
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(family)
                    .child(shown),
            )
            .child(icon(Icon::ChevronDown).size(px(12.)).text_color(t.text_faint))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.system_fonts.is_none() {
                    let mut names = cx.text_system().all_font_names();
                    names.sort_by_key(|n| n.to_lowercase());
                    names.dedup();
                    this.system_fonts = Some(names);
                }
                this.font_menu = Some(target);
                cx.notify();
            }));
        if self.font_menu == Some(target) {
            let weak = cx.entity().downgrade();
            let choose = |value: Option<String>| {
                let w = weak.clone();
                move |_: &mut Window, cx: &mut App| {
                    let value = value.clone();
                    w.update(cx, |this, cx| {
                        this.set(cx, move |s| match target {
                            FontTarget::Ui => s.appearance.ui_font = value,
                            FontTarget::Mono => s.appearance.mono_font = value,
                            FontTarget::List => s.appearance.list_font = value,
                        })
                    })
                    .ok();
                }
            };
            let mut items = Vec::new();
            if target == FontTarget::List {
                items.push(
                    MenuItem::new("Same as the interface", choose(None)).checked(current.is_none()),
                );
            }
            for (i, name) in bundled.iter().enumerate() {
                // The first bundled font is the default, kept as no setting at all.
                let value = (target == FontTarget::List || i > 0).then(|| (*name).to_owned());
                let checked = match (&current, &value) {
                    (None, None) => true,
                    (Some(c), _) => c == name,
                    _ => false,
                };
                items.push(
                    MenuItem::new(*name, choose(value))
                        .checked(checked)
                        .detail("built in")
                        .font(*name),
                );
            }
            for name in self.system_fonts.iter().flatten() {
                if bundled.contains(&name.as_str()) || name.starts_with('.') {
                    continue;
                }
                items.push(
                    MenuItem::new(name.clone(), choose(Some(name.clone())))
                        .checked(current.as_deref() == Some(name.as_str()))
                        .font(name.clone()),
                );
            }
            let close = weak.clone();
            picker = picker.child(menu(
                ("font-menu", target as usize),
                items,
                220.,
                move |_, cx| {
                    close
                        .update(cx, |this, cx| {
                            this.font_menu = None;
                            cx.notify();
                        })
                        .ok();
                },
                t,
            ));
        }
        picker.into_any_element()
    }

    /// One tile per palette on one side, each a small picture of the window in it.
    fn palette_tiles(
        &self,
        dark: bool,
        current: Palette,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let accent = t.accent;
        let list: &[Palette] = if dark { &Palette::DARK } else { &Palette::LIGHT };
        let mut row = div().flex().flex_wrap().gap(px(8.));
        for (i, palette) in list.iter().copied().enumerate() {
            let c = colors(palette);
            let on = palette == current;
            let w = cx.entity().downgrade();
            let bar = |w: f32, c: gpui::Hsla| div().w(px(w)).h(px(3.)).rounded(px(1.)).bg(c);
            row = row.child(
                div()
                    .id((if dark { "pal-dark" } else { "pal-light" }, i))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        w.update(cx, |this, cx| {
                            this.set(cx, move |s| {
                                if dark {
                                    s.appearance.dark_palette = palette;
                                } else {
                                    s.appearance.light_palette = palette;
                                }
                            })
                        })
                        .ok();
                    })
                    .child(
                        div()
                            .w(px(66.))
                            .h(px(44.))
                            .rounded(px(6.))
                            .overflow_hidden()
                            .border_2()
                            .border_color(if on { accent } else { color(c.border) })
                            .bg(color(c.base))
                            .flex()
                            .flex_col()
                            .child(div().h(px(7.)).bg(color(c.title_bar)))
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .child(div().w(px(16.)).h_full().bg(color(c.sidebar)))
                                    .child(
                                        div()
                                            .flex_1()
                                            .h_full()
                                            .bg(color(c.surface))
                                            .p(px(4.))
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.))
                                            .child(bar(26., color(c.text)))
                                            .child(bar(18., color(c.text_muted)))
                                            .child(bar(12., accent)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_size(t.small_size)
                            .text_color(if on { t.text } else { t.text_muted })
                            .child(palette.label()),
                    ),
            );
        }
        row.into_any_element()
    }

    /// A small picture of the window in the current settings, so each change shows at once
    /// without leaving the page.
    fn preview(&self, a: &Appearance, t: &Theme) -> AnyElement {
        let bar = div()
            .h(t.s(22.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(6.))
            .bg(t.title_bar)
            .border_b_1()
            .border_color(t.border)
            .when_some(t.title_bar_line, |el, line| el.border_b_2().border_color(line))
            .child(icon(Icon::Logo).size(px(11.)).text_color(t.accent))
            .child(div().text_size(t.small_size).text_color(t.text_muted).child("Athanor"))
            .child(div().flex_1())
            .child(div().size(px(7.)).rounded_full().bg(t.text_faint))
            .child(div().size(px(7.)).rounded_full().bg(t.text_faint))
            .child(div().size(px(7.)).rounded_full().bg(t.danger));
        let tab = |label: &'static str, active: bool| {
            let el = div()
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(5.))
                .text_size(t.small_size)
                .text_color(if active { t.text } else { t.text_muted })
                .child(icon(Icon::Hex).size(px(11.)).text_color(if active {
                    t.accent
                } else {
                    t.text_faint
                }))
                .child(label);
            match (t.tab_style, active) {
                (TabStyle::Card, true) => {
                    el.h_full().bg(t.surface).border_r_1().border_color(t.border)
                }
                (TabStyle::Card, false) => el.h_full().border_r_1().border_color(t.border),
                (TabStyle::Underline, true) => el.h_full().border_b_2().border_color(t.accent),
                (TabStyle::Underline, false) => el.h_full(),
                (TabStyle::Pill, true) => {
                    el.h(t.s(18.)).mx(px(2.)).rounded(t.radius).bg(t.selected)
                }
                (TabStyle::Pill, false) => el.h(t.s(18.)).mx(px(2.)),
            }
        };
        let tabs = div()
            .h(t.s(24.))
            .flex()
            .items_center()
            .bg(t.base)
            .border_b_1()
            .border_color(t.border)
            .child(tab("Hex", true))
            .child(tab("Text", false));
        let rows: [[&str; 3]; 4] = [
            ["prop_bench_01.ydr", "Drawable", "48.2 KiB"],
            ["prop_bench_01.ytd", "Texture dictionary", "1.3 MiB"],
            ["hei_bh1_05.ymap", "Map data", "12.0 KiB"],
            ["vehicles.meta", "XML", "96.4 KiB"],
        ];
        let cell = |text: SharedString, w: f32, right: bool, c: gpui::Hsla| {
            div()
                .w(px(w))
                .h_full()
                .px(px(6.))
                .flex()
                .items_center()
                .when(right, |el| el.justify_end())
                .when(t.grid_lines, |el| el.border_r_1().border_color(t.grid_line))
                .text_color(c)
                .overflow_hidden()
                .whitespace_nowrap()
                .child(text)
        };
        let widths = [128., 110., 64.];
        let mut header = div()
            .h(t.row_height)
            .flex()
            .bg(t.grid_header)
            .border_b_1()
            .border_color(t.border)
            .text_size(t.small_size)
            .font_weight(t.header_weight());
        for ((name, w), right) in
            ["Name", "Type", "Size"].iter().zip(widths).zip([false, false, true])
        {
            header = header.child(cell(t.header_text(name), w, right, t.text_muted));
        }
        let mut grid = div()
            .flex()
            .flex_col()
            .font_family(t.list_font.clone())
            .text_size(t.mono_size)
            .child(header);
        for (i, r) in rows.iter().enumerate() {
            let selected = i == 2;
            let mut line = div()
                .h(t.row_height)
                .flex()
                .when(t.zebra && i % 2 == 1, |el| el.bg(t.surface_alt))
                .when(selected, |el| el.bg(t.selected))
                .when(t.grid_lines, |el| el.border_b_1().border_color(t.grid_line));
            for (j, (v, w)) in r.iter().zip(widths).enumerate() {
                line = line.child(cell(
                    (*v).into(),
                    w,
                    j == 2,
                    if j == 0 { t.text } else { t.text_muted },
                ));
            }
            grid = grid.child(line);
        }
        let item = |name: &'static str, on: bool, which: Icon| {
            div()
                .h(t.list_row)
                .px(px(6.))
                .flex()
                .items_center()
                .gap(px(5.))
                .rounded(t.radius_small)
                .when(on, |el| el.bg(t.selected))
                .text_color(if on { t.text } else { t.text_muted })
                .child(icon(which).size(px(11.)).text_color(if on {
                    t.accent
                } else {
                    t.text_faint
                }))
                .child(name)
        };
        let sidebar = div()
            .w(px(104.))
            .h_full()
            .flex_none()
            .bg(t.sidebar)
            .border_r_1()
            .border_color(t.border)
            .p(px(4.))
            .flex()
            .flex_col()
            .gap(px(1.))
            .text_size(t.small_size)
            .child(item("x64a.rpf", false, Icon::Archive))
            .child(item("levels", true, Icon::Folder))
            .child(item("update.rpf", false, Icon::Archive));
        let footer = div()
            .px(px(8.))
            .py(px(6.))
            .flex()
            .items_center()
            .gap(px(6.))
            .border_t_1()
            .border_color(t.border)
            .child(
                div()
                    .h(t.s(20.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(t.radius_small)
                    .bg(t.accent)
                    .text_color(t.accent_text)
                    .text_size(t.small_size)
                    .child("Extract"),
            )
            .child(
                div()
                    .font_family(t.mono_font.clone())
                    .text_size(t.small_size)
                    .flex()
                    .gap(px(4.))
                    .child(div().text_color(t.syntax_number).child("00000000"))
                    .child(div().text_color(t.text).child("52 53 43 37"))
                    .child(div().text_color(t.syntax_string).child("RSC7")),
            );
        div()
            .mb(px(18.))
            .rounded(t.radius)
            .overflow_hidden()
            .border_1()
            .border_color(t.border_strong)
            .bg(t.base)
            .when(a.window_opacity < 0.999, |el| el.opacity(a.window_opacity.max(0.5)))
            .font_family(t.ui_font.clone())
            .child(bar)
            .child(div().h(t.row_height * 5. + t.s(24.)).flex().child(sidebar).child(
                div().flex_1().min_w_0().flex().flex_col().bg(t.surface).child(tabs).child(grid),
            ))
            .child(div().bg(t.surface).child(footer))
            .into_any_element()
    }

    fn theme_file_control(
        &mut self,
        a: &Appearance,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = self.state.read(cx);
        let themes: Vec<String> = st.themes.iter().map(|(n, _)| n.clone()).collect();
        let errors = st.theme_errors.clone();
        let themes_dir = st.paths.as_ref().map(|p| p.themes());
        let current: SharedString =
            a.custom_theme.clone().unwrap_or_else(|| "Built-in".into()).into();
        let mut picker = div()
            .id("theme-file")
            .relative()
            .min_w(px(160.))
            .h(t.s(26.))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .rounded(t.radius_small)
            .bg(t.input)
            .border_1()
            .border_color(t.border_strong)
            .cursor_pointer()
            .child(current)
            .child(icon(Icon::ChevronDown).size(px(12.)).text_color(t.text_faint))
            .on_click(cx.listener(|this, _, _, cx| {
                this.theme_menu = true;
                cx.notify();
            }));
        if self.theme_menu {
            let weak = cx.entity().downgrade();
            let mut items = vec![{
                let w = weak.clone();
                MenuItem::new("Built-in", move |_, cx| {
                    w.update(cx, |this, cx| this.set(cx, |s| s.appearance.custom_theme = None))
                        .ok();
                })
                .checked(a.custom_theme.is_none())
            }];
            for name in &themes {
                let (w, n) = (weak.clone(), name.clone());
                items.push(
                    MenuItem::new(name.clone(), move |_, cx| {
                        let n = n.clone();
                        w.update(cx, |this, cx| {
                            this.set(cx, move |s| s.appearance.custom_theme = Some(n))
                        })
                        .ok();
                    })
                    .checked(a.custom_theme.as_deref() == Some(name.as_str())),
                );
            }
            items.push(MenuItem::separator());
            let w = weak.clone();
            items.push(MenuItem::new("Rescan the themes folder", move |_, cx| {
                w.update(cx, |this, cx| this.state.update(cx, |s, cx| s.rescan_themes(cx))).ok();
            }));
            if let Some(dir) = themes_dir.clone() {
                items.push(MenuItem::new("Open the themes folder", move |_, cx| {
                    let _ = std::fs::create_dir_all(&dir);
                    cx.open_with_system(&dir);
                }));
            }
            let close = weak.clone();
            picker = picker.child(menu(
                "theme-menu",
                items,
                200.,
                move |_, cx| {
                    close
                        .update(cx, |this, cx| {
                            this.theme_menu = false;
                            cx.notify();
                        })
                        .ok();
                },
                t,
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(picker)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(160.)).child(field(&self.theme_name, t, window, cx)))
                    .child(
                        button("theme-save", "Save as theme file", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.save_theme_file(cx))),
                    ),
            )
            .children(self.theme_note.clone().map(|n| note(n, t.text_muted, t)))
            .children(errors.into_iter().map(|e| note(e, t.danger, t)))
            .into_any_element()
    }

    fn appearance(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let a = self.state.read(cx).settings.appearance.clone();
        let st = self.state.clone();
        let w = cx.entity().downgrade();
        let pick = move |f: fn(&mut Settings)| {
            let w = w.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                w.update(cx, |this, cx| this.set(cx, f)).ok();
            }
        };
        let seg = |f: fn(&mut Settings, u8)| {
            let st = st.clone();
            move |v: u8, _: &mut Window, cx: &mut App| {
                st.update(cx, |s, cx| s.update_settings(cx, |x| f(x, v)));
            }
        };
        let modes = labels(ThemeMode::ALL, ThemeMode::label);
        let densities = labels(Density::ALL, Density::label);
        let bars = labels(TitleBarStyle::ALL, TitleBarStyle::label);
        let tabs = labels(TabStyle::ALL, TabStyle::label);
        let headers = labels(HeaderStyle::ALL, HeaderStyle::label);

        let mut swatches = div().flex().flex_wrap().gap(px(6.)).max_w(px(240.));
        for (i, c) in ACCENTS.iter().copied().enumerate() {
            let selected = a.accent == c;
            let w = cx.entity().downgrade();
            let hexf = self.accent_hex.clone();
            swatches = swatches.child(
                div()
                    .id(("accent", i))
                    .size(px(18.))
                    .rounded_full()
                    .bg(color(c))
                    .cursor_pointer()
                    .border_2()
                    .border_color(if selected { t.text } else { gpui::transparent_black() })
                    .on_click(move |_, _, cx| {
                        hexf.update(cx, |i, cx| i.set_text(hex(c), cx));
                        w.update(cx, |this, cx| this.set(cx, |s| s.appearance.accent = c)).ok();
                    }),
            );
        }
        let accent_control = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(swatches)
                    .child(div().w(px(84.)).child(field(&self.accent_hex, t, window, cx))),
            )
            .child(self.accent_picker.clone());
        let tint_now = (a.accent_tint * 100.0).round() as u32;
        let tint_current =
            TINTS.iter().map(|(_, v)| *v).min_by_key(|v| v.abs_diff(tint_now)).unwrap_or(0);
        let ui_picker = self.font_picker(FontTarget::Ui, a.ui_font.clone(), t, cx);
        let mono_picker = self.font_picker(FontTarget::Mono, a.mono_font.clone(), t, cx);
        let list_picker = self.font_picker(FontTarget::List, a.list_font.clone(), t, cx);
        let light_tiles = self.palette_tiles(false, a.light_palette, t, cx);
        let dark_tiles = self.palette_tiles(true, a.dark_palette, t, cx);
        let preview = self.preview(&a, t);
        let theme_control = self.theme_file_control(&a, t, window, cx);
        let text_control = self.text_color_control(&a, t, window, cx);
        let viewport_control = self.viewport_control(&a, t, window, cx);
        let hex_reset = self.accent_hex.clone();
        let tint_state = st.clone();
        let text_color_label =
            if t.dark { "Text color in dark mode" } else { "Text color in light mode" };
        group("Theme", t)
            .child(preview)
            .child(row(
                "Appearance",
                Some("Follow the system, or always light or dark."),
                segmented("theme-mode", &modes, a.theme as u8, seg(|s, v| s.appearance.theme = ThemeMode::ALL[v as usize]), t).into_any_element(),
                t,
            ))
            .child(stacked_row("Light palette", Some("Used in light mode."), light_tiles, t))
            .child(stacked_row("Dark palette", Some("Used in dark mode."), dark_tiles, t))
            .child(stacked_row(
                "Accent",
                Some("Pick one, drag in the square and the hue bar, take one from the screen with the eyedropper, or type a hex color and press Enter."),
                accent_control.into_any_element(),
                t,
            ))
            .child(row(
                "Accent tint",
                Some("Washes the accent into the window's surfaces."),
                segmented(
                    "tint",
                    &TINTS,
                    tint_current,
                    move |v, _, cx| {
                        tint_state.update(cx, |s, cx| {
                            s.update_settings(cx, |st| st.appearance.accent_tint = v as f32 / 100.0)
                        })
                    },
                    t,
                )
                .into_any_element(),
                t,
            ))
            .child(row(
                "Title bar",
                None,
                segmented("bar-style", &bars, a.title_bar_style as u8, seg(|s, v| s.appearance.title_bar_style = TitleBarStyle::ALL[v as usize]), t).into_any_element(),
                t,
            ))
            .child(row(
                "Tabs",
                None,
                segmented("tab-style", &tabs, a.tab_style as u8, seg(|s, v| s.appearance.tab_style = TabStyle::ALL[v as usize]), t).into_any_element(),
                t,
            ))
            .child(stacked_row(
                "Theme file",
                Some("Colors from a .toml file in the themes folder, over the palette. Save the colors on screen as one to start from."),
                theme_control,
                t,
            ))
            .child(toggle_row(
                "Window title bar",
                Some("Draw Athanor's own title bar instead of the system's. Applies to new windows."),
                ("title-bar", a.custom_title_bar),
                pick(|s| s.appearance.custom_title_bar = !s.appearance.custom_title_bar),
                t,
            ))
            .child(row(
                "Window opacity",
                None,
                stepper(
                    "opacity",
                    format!("{:.0}%", a.window_opacity * 100.0),
                    pick(|s| s.appearance.window_opacity -= 0.05),
                    pick(|s| s.appearance.window_opacity += 0.05),
                    t,
                ),
                t,
            ))
            .child(stacked_row(
                "Viewport background",
                Some("Behind the 3D views. Theme follows the surface color; type a hex color and press Enter for another."),
                viewport_control,
                t,
            ))
            .child(gap())
            .child(heading("Text", t))
            .child(stacked_row(
                text_color_label,
                Some("The color of text in this mode. Secondary and faint text follow it. Switch the mode above to set the other one."),
                text_control,
                t,
            ))
            .child(row(
                "Interface zoom",
                None,
                stepper(
                    "scale",
                    format!("{:.0}%", a.ui_scale * 100.0),
                    pick(|s| s.appearance.ui_scale -= 0.05),
                    pick(|s| s.appearance.ui_scale += 0.05),
                    t,
                ),
                t,
            ))
            .child(row("Interface font", None, ui_picker, t))
            .child(row(
                "Interface size",
                None,
                stepper(
                    "ui-size",
                    format!("{:.0} px", a.ui_font_size),
                    pick(|s| s.appearance.ui_font_size -= 1.0),
                    pick(|s| s.appearance.ui_font_size += 1.0),
                    t,
                ),
                t,
            ))
            .child(row("List font", Some("The explorer's file list."), list_picker, t))
            .child(row("Code font", Some("The hex, text and details views."), mono_picker, t))
            .child(row(
                "List and code size",
                None,
                stepper(
                    "mono-size",
                    format!("{:.0} px", a.mono_font_size),
                    pick(|s| s.appearance.mono_font_size -= 1.0),
                    pick(|s| s.appearance.mono_font_size += 1.0),
                    t,
                ),
                t,
            ))
            .child(toggle_row(
                "High contrast text",
                Some("Brighter secondary text and labels."),
                ("contrast-text", a.high_contrast),
                pick(|s| s.appearance.high_contrast = !s.appearance.high_contrast),
                t,
            ))
            .child(gap())
            .child(heading("Lists", t))
            .child(row(
                "Density",
                Some("Row height in lists and the sidebar."),
                segmented("density", &densities, a.density as u8, seg(|s, v| s.appearance.density = Density::ALL[v as usize]), t).into_any_element(),
                t,
            ))
            .child(row(
                "Column headers",
                None,
                segmented("header-style", &headers, a.header_style as u8, seg(|s, v| s.appearance.header_style = HeaderStyle::ALL[v as usize]), t).into_any_element(),
                t,
            ))
            .child(toggle_row(
                "Striped rows",
                None,
                ("zebra", a.zebra_stripes),
                pick(|s| s.appearance.zebra_stripes = !s.appearance.zebra_stripes),
                t,
            ))
            .child(toggle_row(
                "Cell lines",
                None,
                ("grid-lines", a.grid_lines),
                pick(|s| s.appearance.grid_lines = !s.appearance.grid_lines),
                t,
            ))
            .child(toggle_row(
                "Entry counts in the tree",
                None,
                ("tree-counts", a.tree_counts),
                pick(|s| s.appearance.tree_counts = !s.appearance.tree_counts),
                t,
            ))
            .child(row(
                "Corner radius",
                None,
                stepper(
                    "radius",
                    format!("{:.0} px", a.corner_radius),
                    pick(|s| s.appearance.corner_radius -= 1.0),
                    pick(|s| s.appearance.corner_radius += 1.0),
                    t,
                ),
                t,
            ))
            .child(row(
                "Separators",
                Some("How strong lines between areas are."),
                stepper(
                    "contrast",
                    format!("{:.0}%", a.border_contrast * 100.0),
                    pick(|s| s.appearance.border_contrast -= 0.25),
                    pick(|s| s.appearance.border_contrast += 0.25),
                    t,
                ),
                t,
            ))
            .child(toggle_row(
                "Reduce motion",
                Some("No hover fades or animated transitions."),
                ("reduced-motion", a.reduced_motion),
                pick(|s| s.appearance.reduced_motion = !s.appearance.reduced_motion),
                t,
            ))
            .child(
                div().pt(px(14.)).child(
                    button("appearance-reset", "Restore default appearance", ButtonStyle::Danger, t)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set(cx, |s| {
                                // The title bar setting is about the window, not the look, so it
                                // stays as the person set it.
                                let own_bar = s.appearance.custom_title_bar;
                                s.appearance = Appearance { custom_title_bar: own_bar, ..Appearance::default() };
                            });
                            let accent = Appearance::default().accent;
                            hex_reset.update(cx, |i, cx| i.set_text(hex(accent), cx));
                            this.viewport_hex.update(cx, |i, cx| i.set_text("", cx));
                        })),
                ),
            )
    }

    fn path_row(
        &self,
        target: PathTarget,
        label: &'static str,
        detail: Option<&'static str>,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let input = self.paths.iter().find(|(p, _)| *p == target).map(|(_, i)| i.clone());
        let id = target as usize;
        stacked_row(
            label,
            detail,
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .children(input.map(|i| div().flex_1().min_w_0().child(field(&i, t, window, cx))))
                .child(
                    button(("browse", id), "Browse…", ButtonStyle::Secondary, t)
                        .on_click(cx.listener(move |this, _, _, cx| this.browse(target, cx))),
                )
                .child(button(("clear-path", id), "Clear", ButtonStyle::Ghost, t).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.set(cx, move |s| target.set(s, None));
                        this.show_path(target, cx);
                    }),
                ))
                .into_any_element(),
            t,
        )
    }

    fn game(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let st = self.state.read(cx);
        let g = st.settings.game.clone();
        let keys = st.keys_status.clone();
        let index = st.index_status.clone();
        let w = cx.entity().downgrade();
        let pick = move |f: fn(&mut Settings)| {
            let w = w.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                w.update(cx, |this, cx| this.set(cx, f)).ok();
            }
        };
        let detected = athanor_cli::game::find_game_dir(None).ok();
        // A chosen folder below the game's (x64, update) roots the explorer at the game itself.
        let chosen =
            g.folder.as_deref().and_then(|f| match athanor_cli::game::resolve_game_dir(Some(f)) {
                Ok(d) if d == f => None,
                r => Some(r),
            });
        group("Game", t)
            .child(self.path_row(
                PathTarget::GameFolder,
                "GTA V folder",
                Some("The folder with GTA5.exe. Empty finds it from ATHANOR_GAME_DIR, the registry and the usual install folders."),
                t,
                window,
                cx,
            ))
            .children(detected.filter(|_| g.folder.is_none()).map(|d| note(format!("Found {}", d.display()), t.text_muted, t)))
            .children(chosen.map(|r| match r {
                Ok(d) => note(format!("Using {}, the folder with GTA5.exe above it", d.display()), t.text_muted, t),
                Err(e) => note(format!("{e:#}"), t.danger, t),
            }))
            .child(self.path_row(PathTarget::Exe, "Executable", Some("Keys are read from it. Only needed when it is not in the game folder."), t, window, cx))
            .child(self.path_row(PathTarget::Magic, "magic.dat", Some("For an executable that holds only the AES key."), t, window, cx))
            .child(toggle_row(
                "Load mods",
                Some("Index archives under the mods folder too."),
                ("mods", g.mods),
                pick(|s| s.game.mods = !s.game.mods),
                t,
            ))
            .child(toggle_row(
                "Cache keys",
                Some("Keep the keys found in the executable in %LOCALAPPDATA%\\athanor, so later starts skip the scan."),
                ("key-cache", !g.no_key_cache),
                pick(|s| s.game.no_key_cache = !s.game.no_key_cache),
                t,
            ))
            .child(gap())
            .child(heading("Status", t))
            .child(row("Keys", None, mono(keys.unwrap_or_else(|| "Not loaded yet".into()), t), t))
            .child(row("Index", None, mono(index.unwrap_or_else(|| "Not built yet".into()), t), t))
            .child(
                div().pt(px(12.)).child(
                    button("reload-game", "Reload keys and archives", ButtonStyle::Primary, t)
                        .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.request_reload(cx)))),
                ),
            )
    }

    fn explorer(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let e = self.state.read(cx).settings.explorer.clone();
        let st = self.state.clone();
        let w = cx.entity().downgrade();
        let pick = move |f: fn(&mut Settings)| {
            let w = w.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                w.update(cx, |this, cx| this.set(cx, f)).ok();
            }
        };
        let seg = |f: fn(&mut Settings, u8)| {
            let st = st.clone();
            move |v: u8, _: &mut Window, cx: &mut App| {
                st.update(cx, |s, cx| s.update_settings(cx, |x| f(x, v)));
            }
        };
        let views = labels(ExplorerView::ALL, ExplorerView::label);
        let sorts = labels(SortColumn::ALL, SortColumn::label);
        let units = labels(SizeUnits::ALL, SizeUnits::label);
        let forms = labels(ExtractForm::ALL, ExtractForm::label);
        let columns = [("8", 8u8), ("16", 16), ("32", 32)];
        let col_state = st.clone();
        group("Browsing", t)
            .child(row("View", None, segmented("ex-view", &views, e.view as u8, seg(|s, v| s.explorer.view = ExplorerView::ALL[v as usize]), t).into_any_element(), t))
            .child(row("Sort by", None, segmented("ex-sort", &sorts, e.sort as u8, seg(|s, v| s.explorer.sort = SortColumn::ALL[v as usize]), t).into_any_element(), t))
            .child(toggle_row("Descending", None, ("ex-desc", e.sort_descending), pick(|s| s.explorer.sort_descending = !s.explorer.sort_descending), t))
            .child(toggle_row("Folders first", Some("Folders and archives before files."), ("ex-folders", e.folders_first), pick(|s| s.explorer.folders_first = !s.explorer.folders_first), t))
            .child(toggle_row("Archives open as folders", Some("Show archives inside archives as folders in the tree."), ("ex-nested", e.nested_as_folders), pick(|s| s.explorer.nested_as_folders = !s.explorer.nested_as_folders), t))
            .child(row("Sizes", None, segmented("ex-units", &units, e.size_units as u8, seg(|s, v| s.explorer.size_units = SizeUnits::ALL[v as usize]), t).into_any_element(), t))
            .child(toggle_row("Index at start", Some("Read every archive's table when the app opens, so the first search is instant."), ("ex-index", e.index_at_start), pick(|s| s.explorer.index_at_start = !s.explorer.index_at_start), t))
            .child(toggle_row("Places in the sidebar", Some("Game, mods, update and DLC folders, your favorites and recent folders above the tree."), ("ex-places", e.show_places), pick(|s| s.explorer.show_places = !s.explorer.show_places), t))
            .child(toggle_row("Location line", Some("Say under the toolbar what the folder on screen is: game files or a mods copy, the archive's encryption, and whether edits are on."), ("ex-location", e.show_location), pick(|s| s.explorer.show_location = !s.explorer.show_location), t))
            .child(toggle_row("Mark modded files", Some("Tag game files the mods folder replaces, and files in mods that replace or add one."), ("ex-markers", e.mod_markers), pick(|s| s.explorer.mod_markers = !s.explorer.mod_markers), t))
            .child(toggle_row("Start in edit mode", Some("Open the explorer ready to import, rename and delete inside archives, as CodeWalker's option."), ("ex-edit", e.edit_mode_at_start), pick(|s| s.explorer.edit_mode_at_start = !s.explorer.edit_mode_at_start), t))
            .child(gap())
            .child(heading("Search", t))
            .child(toggle_row("Match case", None, ("ex-case", e.search_case_sensitive), pick(|s| s.explorer.search_case_sensitive = !s.explorer.search_case_sensitive), t))
            .child(toggle_row("Match folders in the path", Some("Words before a \\ must match folders above the file, as in levels\\gta5 ymap."), ("ex-path", e.search_full_path), pick(|s| s.explorer.search_full_path = !s.explorer.search_full_path), t))
            .child(gap())
            .child(heading("Extracting", t))
            .child(row(
                "Files hold",
                Some("Standalone files keep resources as RSC7 files other tools open; decoded ones are inflated and decrypted."),
                segmented("ex-form", &forms, e.extract_form as u8, seg(|s, v| s.explorer.extract_form = ExtractForm::ALL[v as usize]), t).into_any_element(),
                t,
            ))
            .child(self.path_row(PathTarget::ExtractFolder, "Extract to", Some("Empty asks for a folder every time."), t, window, cx))
            .child(toggle_row("Keep archive paths", Some("Recreate the folders inside the archive under the extract folder."), ("ex-keep", e.extract_keep_paths), pick(|s| s.explorer.extract_keep_paths = !s.explorer.extract_keep_paths), t))
            .child(gap())
            .child(heading("Preview", t))
            .child(row(
                "Hex bytes per row",
                None,
                segmented(
                    "ex-hex",
                    &columns,
                    e.hex_columns as u8,
                    move |v, _, cx| col_state.update(cx, |s, cx| s.update_settings(cx, |x| x.explorer.hex_columns = v as u32)),
                    t,
                )
                .into_any_element(),
                t,
            ))
            .child(row(
                "Largest text preview",
                Some("Bigger files open as hex."),
                stepper(
                    "ex-text-max",
                    format!("{} MiB", e.text_preview_mib),
                    pick(|s| s.explorer.text_preview_mib = step_down(s.explorer.text_preview_mib, &[1, 4, 16, 64, 256, 512])),
                    pick(|s| s.explorer.text_preview_mib = step_up(s.explorer.text_preview_mib, &[1, 4, 16, 64, 256, 512])),
                    t,
                ),
                t,
            ))
    }

    fn viewer(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let v = self.state.read(cx).settings.viewer.clone();
        let w = cx.entity().downgrade();
        let pick = move |f: fn(&mut Settings)| {
            let w = w.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                w.update(cx, |this, cx| this.set(cx, f)).ok();
            }
        };
        let setter = |f: fn(&mut Settings, f32)| {
            let state = self.state.clone();
            move |x: f32, cx: &mut App| {
                state.update(cx, |s, cx| s.update_settings(cx, |st| f(st, x)))
            }
        };
        let msaa_state = self.state.clone();
        let fov = slider(
            "fov",
            v.fov,
            (30.0, 120.0, 1.0),
            format!("{:.0}°", v.fov),
            setter(|s, x| s.viewer.fov = x),
            t,
            window,
            cx,
        );
        let speed = slider(
            "cam-speed",
            v.camera_speed,
            (1.0, 500.0, 1.0),
            format!("{:.0} m/s", v.camera_speed),
            setter(|s, x| s.viewer.camera_speed = x),
            t,
            window,
            cx,
        );
        let sens = slider(
            "mouse-sens",
            v.mouse_sensitivity,
            (0.02, 1.0, 0.01),
            format!("{:.2}", v.mouse_sensitivity),
            setter(|s, x| s.viewer.mouse_sensitivity = x),
            t,
            window,
            cx,
        );
        let lod = slider(
            "lod",
            v.lod_scale,
            (0.25, 4.0, 0.05),
            format!("{:.2}x", v.lod_scale),
            setter(|s, x| s.viewer.lod_scale = x),
            t,
            window,
            cx,
        );
        let msaa = [("Off", 1u8), ("2x", 2), ("4x", 4), ("8x", 8)];
        group("Camera", t)
            .child(row("Field of view", None, fov, t))
            .child(row("Speed", Some("Hold Shift to go faster."), speed, t))
            .child(row("Mouse look", Some("Degrees turned per pixel moved."), sens, t))
            .child(toggle_row(
                "Invert vertical look",
                None,
                ("invert-y", v.invert_y),
                pick(|s| s.viewer.invert_y = !s.viewer.invert_y),
                t,
            ))
            .child(gap())
            .child(heading("Rendering", t))
            .child(toggle_row(
                "Vertical sync",
                Some("Wait for the display between frames."),
                ("vsync", v.vsync),
                pick(|s| s.viewer.vsync = !s.viewer.vsync),
                t,
            ))
            .child(row(
                "Frame limit",
                None,
                stepper(
                    "frame-limit",
                    if v.frame_limit == 0 {
                        "None".into()
                    } else {
                        format!("{} fps", v.frame_limit)
                    },
                    pick(|s| {
                        s.viewer.frame_limit = step_down(
                            s.viewer.frame_limit,
                            &[30, 60, 90, 120, 144, 165, 240, 360, 0],
                        )
                    }),
                    pick(|s| {
                        s.viewer.frame_limit =
                            step_up(s.viewer.frame_limit, &[30, 60, 90, 120, 144, 165, 240, 360, 0])
                    }),
                    t,
                ),
                t,
            ))
            .child(row(
                "Antialiasing",
                None,
                segmented(
                    "msaa",
                    &msaa,
                    v.msaa as u8,
                    move |x, _, cx| {
                        msaa_state.update(cx, |s, cx| {
                            s.update_settings(cx, |st| st.viewer.msaa = x as u32)
                        })
                    },
                    t,
                )
                .into_any_element(),
                t,
            ))
            .child(row("Detail distance", Some("Times the game's own distances."), lod, t))
            .child(toggle_row(
                "Frame statistics",
                Some("The adapter, frame count and frame time in the corner."),
                ("show-stats", v.show_stats),
                pick(|s| s.viewer.show_stats = !s.viewer.show_stats),
                t,
            ))
    }

    fn keybindings(&mut self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut g = group("Keyboard", t).child(
            div()
                .pb(px(6.))
                .text_size(t.small_size)
                .text_color(t.text_faint)
                .child("Type keys like ctrl-shift-k and press Enter. Several bindings are separated by spaces."),
        );
        for (action, input) in &self.keys {
            let label = KEYBIND_ACTIONS
                .iter()
                .find(|(a, _, _)| a == action)
                .map_or(*action, |(_, _, l)| *l);
            g = g.child(row(
                label,
                None,
                div().w(px(200.)).child(field(input, t, window, cx)).into_any_element(),
                t,
            ));
        }
        let state = self.state.clone();
        let keys: Vec<_> = self.keys.clone();
        g.child(div().pt(px(10.)).child(
            button("keys-reset", "Restore defaults", ButtonStyle::Danger, t).on_click(
                move |_, _, cx| {
                    state.update(cx, |s, cx| {
                        s.update_settings(cx, |st| st.keybinds = Default::default())
                    });
                    let settings = state.read(cx).settings.clone();
                    for (action, input) in &keys {
                        let k = settings.keybinds.get(action).unwrap_or("").to_owned();
                        input.update(cx, |i, cx| i.set_text(k, cx));
                    }
                },
            ),
        ))
    }

    /// Opens the settings at `section`.
    pub fn show_section(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        if section == Section::Logs {
            self.log = None;
        }
        cx.notify();
    }

    /// Reads the last lines of `path` for the Logs section.
    fn read_log(path: &std::path::Path) -> Vec<String> {
        const TAIL: u64 = 256 * 1024;
        const LINES: usize = 600;
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dmp")) {
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            return vec![format!(
                "A crash dump, {} KB. Send it along with the log of the same time.",
                size.div_ceil(1024)
            )];
        }
        use std::io::{Read, Seek, SeekFrom};
        let read = || -> std::io::Result<Vec<u8>> {
            let mut f = std::fs::File::open(path)?;
            let len = f.metadata()?.len();
            f.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        match read() {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let lines: Vec<&str> = text.lines().collect();
                let skip = lines.len().saturating_sub(LINES);
                lines[skip..].iter().map(|l| l.to_string()).collect()
            }
            Err(e) => vec![format!("The log did not open: {e}")],
        }
    }

    fn logs(&mut self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(paths) = self.state.read(cx).paths.clone() else {
            return group("Logs", t).child(note(
                "There is no settings folder.".into(),
                t.danger,
                t,
            ));
        };
        let dir = paths.logs();
        let files = paths.log_files();
        if self.log.as_ref().is_none_or(|(p, _)| !files.contains(p))
            && let Some(newest) = files.first()
        {
            self.log = Some((newest.clone(), Self::read_log(newest)));
        }
        let shown = self.log.as_ref().map(|(p, _)| p.clone());
        let open_dir = dir.clone();
        let copy = self.log.as_ref().map(|(_, l)| l.join("\n")).unwrap_or_default();
        let mut g = group("Logs", t)
            .child(row("Folder", None, mono(dir.display().to_string(), t), t))
            .child(
                div()
                    .pt(px(6.))
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        button("open-logs", "Open the logs folder", ButtonStyle::Secondary, t)
                            .on_click(move |_, _, cx| {
                                let _ = std::fs::create_dir_all(&open_dir);
                                cx.open_with_system(&open_dir);
                            }),
                    )
                    .child(button("refresh-logs", "Refresh", ButtonStyle::Ghost, t).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.log = None;
                            cx.notify();
                        }),
                    ))
                    .child(button("copy-log", "Copy", ButtonStyle::Ghost, t).on_click(
                        move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                        },
                    )),
            );
        if files.is_empty() {
            return g.child(note(
                "No logs yet. Each start writes one here, and a crash leaves a dump beside it."
                    .into(),
                t.text_muted,
                t,
            ));
        }
        let mut list = div().pt(px(10.)).flex().flex_col().gap(px(1.));
        for (i, f) in files.iter().take(20).enumerate() {
            let selected = shown.as_ref() == Some(f);
            let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let path = f.clone();
            list = list.child(
                div()
                    .id(("log-file", i))
                    .h(t.list_row)
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(t.radius_small)
                    .cursor_pointer()
                    .font_family(t.mono_font.clone())
                    .text_size(t.small_size)
                    .when(selected, |el| el.bg(t.selected).text_color(t.text))
                    .when(!selected, |el| el.text_color(t.text_muted).hover(|s| s.bg(t.hover)))
                    .child(name)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.log = Some((path.clone(), Self::read_log(&path)));
                        cx.notify();
                    })),
            );
        }
        g = g.child(list);
        let lines = self.log.as_ref().map(|(_, l)| l.clone()).unwrap_or_default();
        g.child(
            div()
                .id("log-text")
                .mt(px(10.))
                .max_h(px(480.))
                .overflow_y_scroll()
                .p(px(8.))
                .rounded(t.radius_small)
                .bg(t.input)
                .border_1()
                .border_color(t.border)
                .font_family(t.mono_font.clone())
                .text_size(t.small_size)
                .text_color(t.text)
                .children(lines.into_iter().map(|l| {
                    let bad = l.contains(" ERROR ")
                        || l.contains("PANIC")
                        || l.contains("CRASH")
                        || l.contains("panicked");
                    let warn = l.contains(" WARN ");
                    div()
                        .whitespace_normal()
                        .when(warn, |el| el.text_color(t.warning))
                        .when(bad, |el| el.text_color(t.danger))
                        .child(if l.is_empty() { " ".to_string() } else { l })
                })),
        )
    }

    fn updates(&mut self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let u = self.state.read(cx).settings.updates.clone();
        let pick = |f: fn(&mut Settings)| {
            let w = cx.entity().downgrade();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                w.update(cx, |this, cx| this.set(cx, f)).ok();
            }
        };
        let model = crate::update::model(cx);
        let (status, last) = {
            let m = model.read(cx);
            (m.status.clone(), m.last_check)
        };
        let tone = match &status {
            Status::UpToDate | Status::Ready(_) => t.success,
            Status::Available(_) => t.accent,
            Status::Failed(_) => t.danger,
            _ => t.text_muted,
        };
        let last = last.map(|at| match at.elapsed().as_secs() {
            0..=59 => "Checked just now".to_owned(),
            s @ 60..3600 => format!("Checked {} min ago", s / 60),
            s => format!("Checked {} h ago", s / 3600),
        });
        let action = match &status {
            Status::Disabled(_)
            | Status::Checking
            | Status::Downloading { .. }
            | Status::Installing(_) => None,
            Status::Available(_) => Some(
                button("update-download", "Download", ButtonStyle::Primary, t)
                    .on_click(move |_, _, cx| model.update(cx, |m, cx| m.download(cx))),
            ),
            Status::Ready(_) => Some(
                button("update-restart", "Restart to update", ButtonStyle::Primary, t)
                    .on_click(|_, window, cx| crate::update::ask_restart(window, cx)),
            ),
            _ => Some(
                button("update-check", "Check now", ButtonStyle::Secondary, t)
                    .on_click(move |_, _, cx| model.update(cx, |m, cx| m.check(cx))),
            ),
        };
        group("Updates", t)
            .child(
                div()
                    .py(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(t.ui_size)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(format!("Athanor {}", crate::update::CURRENT)),
                            )
                            .child(
                                div()
                                    .text_size(t.small_size)
                                    .text_color(tone)
                                    .child(status.to_string()),
                            )
                            .children(last.map(|l| {
                                div().text_size(t.small_size).text_color(t.text_faint).child(l)
                            })),
                    )
                    .children(action),
            )
            .child(toggle_row(
                "Check automatically",
                Some("At start and every six hours."),
                ("auto-check", u.auto_check),
                pick(|s| s.updates.auto_check ^= true),
                t,
            ))
            .child(toggle_row(
                "Download automatically",
                Some("Fetch new versions in the background."),
                ("auto-download", u.auto_download),
                pick(|s| s.updates.auto_download ^= true),
                t,
            ))
            .child(toggle_row(
                "Install when quitting",
                Some("Apply a downloaded version as Athanor closes."),
                ("install-quit", u.install_on_quit),
                pick(|s| s.updates.install_on_quit ^= true),
                t,
            ))
            .child(toggle_row(
                "Use the GitHub CLI sign-in",
                Some("Needed while the repository is private. The sign-in goes to GitHub only."),
                ("github-cli", u.github_cli),
                pick(|s| s.updates.github_cli ^= true),
                t,
            ))
    }

    fn about(&mut self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let st = self.state.read(cx);
        let paths = st.paths.clone();
        let load_error = st.load_error.clone();
        let save_error = st.save_error.clone();
        let mut g = group("Athanor", t).child(
            div()
                .py(px(10.))
                .flex()
                .items_center()
                .gap(px(12.))
                .child(icon(Icon::Logo).size(px(36.)).text_color(t.accent))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(t.s(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child("Athanor"),
                        )
                        .child(div().text_size(t.small_size).text_color(t.text_muted).child(
                            format!(
                                "Version {} · Windows x64 · GTA V legacy",
                                env!("CARGO_PKG_VERSION")
                            ),
                        )),
                ),
        );
        if let Some(p) = paths {
            let (settings_file, themes) = (p.settings_file(), p.themes());
            g = g
                .child(row("Settings", None, mono(settings_file.display().to_string(), t), t))
                .child(row("Themes", None, mono(themes.display().to_string(), t), t))
                .child(
                    div().pt(px(10.)).flex().gap(px(8.)).child(
                        button(
                            "open-config",
                            "Open the settings folder",
                            ButtonStyle::Secondary,
                            t,
                        )
                        .on_click(move |_, _, cx| {
                            if let Some(dir) = settings_file.parent() {
                                let _ = std::fs::create_dir_all(dir);
                                cx.open_with_system(dir);
                            }
                        }),
                    ),
                );
        }
        if let Some(d) = athanor_cli::game::data_dir() {
            g = g.child(row("Caches", None, mono(d.display().to_string(), t), t));
        }
        g.children(
            load_error.map(|e| note(format!("The settings file did not load: {e}"), t.danger, t)),
        )
        .children(
            save_error.map(|e| note(format!("The settings were not saved: {e}"), t.danger, t)),
        )
    }
}

/// `ALL` and labels as segmented options keyed by position.
fn labels<T: Copy>(all: &'static [T], label: fn(T) -> &'static str) -> Vec<(&'static str, u8)> {
    all.iter().enumerate().map(|(i, v)| (label(*v), i as u8)).collect()
}

/// The next value of `steps` above or below `v`; `0` in a list means "none" and sorts last.
fn step_up(v: u32, steps: &[u32]) -> u32 {
    match steps.iter().position(|s| *s == v) {
        Some(i) => steps.get(i + 1).copied().unwrap_or(v),
        None => steps.iter().copied().find(|s| *s > v || *s == 0).unwrap_or(v),
    }
}

fn step_down(v: u32, steps: &[u32]) -> u32 {
    match steps.iter().position(|s| *s == v) {
        Some(0) => v,
        Some(i) => steps[i - 1],
        None => steps.iter().copied().rev().find(|s| *s < v && *s != 0).unwrap_or(steps[0]),
    }
}

pub(crate) fn group(title: &'static str, t: &Theme) -> Div {
    div().flex().flex_col().child(heading(title, t))
}

fn heading(title: &'static str, t: &Theme) -> Div {
    div()
        .pb(px(6.))
        .text_size(t.s(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text)
        .child(title)
}

pub(crate) fn gap() -> Div {
    div().h(px(22.))
}

fn note(text: String, c: gpui::Hsla, t: &Theme) -> Div {
    div().py(px(4.)).text_size(t.small_size).text_color(c).child(text)
}

fn mono(text: String, t: &Theme) -> AnyElement {
    div()
        .font_family(t.mono_font.clone())
        .text_size(t.small_size)
        .text_color(t.text_muted)
        .whitespace_normal()
        .max_w(px(380.))
        .child(text)
        .into_any_element()
}

/// A labelled setting: the name and an optional explanation on the left, the control on the
/// right, a hairline below.
fn row(label: &'static str, detail: Option<&'static str>, control: AnyElement, t: &Theme) -> Div {
    div()
        .min_h(t.s(40.))
        .py(px(7.))
        .flex()
        .items_center()
        .gap(px(16.))
        .border_b_1()
        .border_color(t.grid_line)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(div().text_size(t.ui_size).text_color(t.text).child(label))
                .children(
                    detail.map(|d| div().text_size(t.small_size).text_color(t.text_faint).child(d)),
                ),
        )
        .child(div().flex_none().child(control))
}

/// A setting whose control is too wide for the right side: the name above, the control below.
fn stacked_row(
    label: &'static str,
    detail: Option<&'static str>,
    control: AnyElement,
    t: &Theme,
) -> Div {
    div()
        .py(px(10.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .border_b_1()
        .border_color(t.grid_line)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(div().text_size(t.ui_size).text_color(t.text).child(label))
                .children(
                    detail.map(|d| div().text_size(t.small_size).text_color(t.text_faint).child(d)),
                ),
        )
        .child(control)
}

pub(crate) fn toggle_row(
    label: &'static str,
    detail: Option<&'static str>,
    (id, on): (&'static str, bool),
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    t: &Theme,
) -> Div {
    row(label, detail, switch(id, on, t).on_click(on_click).into_any_element(), t)
}

/// `−  value  +`.
fn stepper(
    id: &'static str,
    value: String,
    dec: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    inc: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    t: &Theme,
) -> AnyElement {
    let side = |suffix: &'static str, label: &'static str| {
        div()
            .id(ElementId::Name(format!("{id}-{suffix}").into()))
            .w(t.s(24.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_color(t.text_muted)
            .hover(|s| s.bg(t.hover).text_color(t.text))
            .child(label)
    };
    div()
        .h(t.s(26.))
        .flex()
        .items_center()
        .rounded(t.radius_small)
        .bg(t.input)
        .border_1()
        .border_color(t.border_strong)
        .overflow_hidden()
        .text_size(t.ui_size)
        .child(side("dec", "−").on_click(dec))
        .child(
            div()
                .min_w(px(72.))
                .px(px(6.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .border_l_1()
                .border_r_1()
                .border_color(t.border)
                .text_color(t.text)
                .child(value),
        )
        .child(side("inc", "+").on_click(inc))
        .into_any_element()
}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let mut nav = div()
            .w(px(190.))
            .flex_none()
            .h_full()
            .pt(px(12.))
            .px(px(8.))
            .flex()
            .flex_col()
            .gap(px(1.))
            .bg(t.sidebar)
            .border_r_1()
            .border_color(t.border);
        for (i, section) in Section::ALL.iter().copied().enumerate() {
            let selected = section == self.section;
            nav = nav.child(
                div()
                    .id(("section", i))
                    .h(t.list_row)
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(t.radius_small)
                    .cursor_pointer()
                    .text_size(t.ui_size)
                    .when(selected, |el| el.bg(t.selected).text_color(t.text))
                    .when(!selected, |el| el.text_color(t.text_muted).hover(|s| s.bg(t.hover)))
                    .child(icon(section.icon()).size(px(13.)).text_color(if selected {
                        t.accent
                    } else {
                        t.text_faint
                    }))
                    .child(section.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = section;
                        cx.notify();
                    })),
            );
        }
        let body = match self.section {
            Section::Appearance => self.appearance(&t, window, cx),
            Section::Game => self.game(&t, window, cx),
            Section::Explorer => self.explorer(&t, window, cx),
            Section::Viewer => self.viewer(&t, window, cx),
            Section::Keybindings => self.keybindings(&t, window, cx),
            Section::Updates => self.updates(&t, cx),
            Section::Logs => self.logs(&t, cx),
            Section::About => self.about(&t, cx),
        };
        div().size_full().flex().bg(t.surface).child(nav).child(
            div()
                .id("settings-body")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scroll()
                .child(div().max_w(px(640.)).px(px(28.)).py(px(20.)).child(body)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_walk_the_list() {
        let steps = [50, 100, 250, 500];
        assert_eq!(step_up(100, &steps), 250);
        assert_eq!(step_up(500, &steps), 500);
        assert_eq!(step_down(50, &steps), 50);
        assert_eq!(step_down(300, &steps), 250);
        assert_eq!(step_up(300, &steps), 500);
        let with_none = [1024, 8192, 0];
        assert_eq!(step_up(8192, &with_none), 0);
        assert_eq!(step_down(0, &with_none), 8192);
    }
}
