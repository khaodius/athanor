//! The app's shared state: the settings, where they live, the theme files found beside them and
//! the system's appearance. Every change goes through [`AppState::update_settings`], which
//! rebuilds the theme, redraws every window and writes the file a moment later.

use std::time::Duration;

use athanor_settings::{Paths, Settings, ThemeFile};
use athanor_theme::{Theme, is_dark};
use gpui::{App, AppContext, Context, Entity, EventEmitter, Global, KeyBinding, Keystroke, Task};

use crate::actions::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateEvent {
    Settings,
    /// Reload the game: keys and the explorer's index.
    Reload,
    /// Show the model view with `world.model`.
    ShowModel,
}

pub struct AppState {
    pub settings: Settings,
    pub paths: Option<Paths>,
    pub themes: Vec<(String, ThemeFile)>,
    /// Theme files that would not load, with why.
    pub theme_errors: Vec<String>,
    /// Why the settings file would not load, when it would not. The defaults are used and the
    /// file is left as it is until something changes.
    pub load_error: Option<String>,
    /// The last save's failure, shown in the settings screen.
    pub save_error: Option<String>,
    pub system_dark: bool,
    /// Where the keys came from, or why they did not load, for the settings screen.
    pub keys_status: Option<String>,
    /// What the explorer indexed, for the settings screen.
    pub index_status: Option<String>,
    /// The open project's folder, where edited files are written.
    pub project_dir: Option<std::path::PathBuf>,
    save_task: Option<Task<()>>,
}

impl EventEmitter<StateEvent> for AppState {}

/// The state, for any view to read.
pub struct GlobalState(pub Entity<AppState>);

impl Global for GlobalState {}

pub fn state(cx: &App) -> Entity<AppState> {
    cx.global::<GlobalState>().0.clone()
}

impl AppState {
    /// Loads the settings and themes, sets the theme and the key bindings, and makes the state
    /// global.
    pub fn init(cx: &mut App) -> Entity<Self> {
        let paths = Paths::detect();
        let (settings, load_error) =
            match paths.as_ref().map(|p| Settings::load(&p.settings_file())) {
                Some(Ok(s)) => (s, None),
                Some(Err(e)) => (Settings::default(), Some(e.to_string())),
                None => (
                    Settings::default(),
                    Some("%APPDATA% is not set; settings are not saved".into()),
                ),
            };
        let (themes, theme_errors) = paths.as_ref().map(Paths::scan_themes).unwrap_or_default();
        let system_dark = is_dark(cx.window_appearance());
        let state = cx.new(|_| Self {
            settings,
            paths,
            themes,
            theme_errors,
            load_error,
            save_error: None,
            system_dark,
            keys_status: None,
            index_status: None,
            project_dir: None,
            save_task: None,
        });
        state.update(cx, |s, cx| {
            s.rebuild_theme(cx);
            rebind_keys(&s.settings, cx);
        });
        cx.set_global(GlobalState(state.clone()));
        state
    }

    pub fn custom_theme(&self) -> Option<&ThemeFile> {
        let name = self.settings.appearance.custom_theme.as_ref()?;
        self.themes.iter().find(|(n, _)| n == name).map(|(_, t)| t)
    }

    pub fn rebuild_theme(&mut self, cx: &mut App) {
        let theme = Theme::new(&self.settings.appearance, self.system_dark, self.custom_theme());
        cx.set_global(theme);
    }

    pub fn update_settings(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Settings)) {
        let before = self.settings.clone();
        f(&mut self.settings);
        self.settings.sanitize();
        if self.settings == before {
            return;
        }
        if self.settings.appearance != before.appearance {
            self.rebuild_theme(cx);
            cx.refresh_windows();
        }
        if self.settings.keybinds != before.keybinds {
            rebind_keys(&self.settings, cx);
        }
        cx.emit(StateEvent::Settings);
        cx.notify();
        self.save_settings(cx);
    }

    /// Changes settings that nothing draws from, such as the window size, without a redraw.
    /// Opens the model view on `name`.
    pub fn show_model(&mut self, name: String, cx: &mut Context<Self>) {
        self.update_settings(cx, |s| s.world.model = name);
        cx.emit(StateEvent::ShowModel);
    }

    pub fn update_quietly(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Settings)) {
        let before = self.settings.clone();
        f(&mut self.settings);
        self.settings.sanitize();
        if self.settings != before {
            self.save_settings(cx);
        }
    }

    /// Takes a new system appearance and rebuilds the theme if it changed.
    pub fn set_system_appearance(&mut self, appearance: gpui::WindowAppearance, cx: &mut App) {
        let dark = is_dark(appearance);
        if dark != self.system_dark {
            self.system_dark = dark;
            self.rebuild_theme(cx);
            cx.refresh_windows();
        }
    }

    /// Asks the explorer to load keys and index the game again.
    pub fn request_reload(&mut self, cx: &mut Context<Self>) {
        cx.emit(StateEvent::Reload);
    }

    pub fn rescan_themes(&mut self, cx: &mut Context<Self>) {
        let (themes, errors) = self.paths.as_ref().map(Paths::scan_themes).unwrap_or_default();
        self.themes = themes;
        self.theme_errors = errors;
        if self
            .settings
            .appearance
            .custom_theme
            .as_ref()
            .is_some_and(|n| !self.themes.iter().any(|(t, _)| t == n))
        {
            self.settings.appearance.custom_theme = None;
        }
        self.rebuild_theme(cx);
        cx.refresh_windows();
        cx.emit(StateEvent::Settings);
        cx.notify();
    }

    /// Writes the settings 400 ms after the last change, off the main thread.
    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.paths.as_ref().map(Paths::settings_file) else {
            return;
        };
        let settings = self.settings.clone();
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let result = cx.background_executor().spawn(async move { settings.save(&path) }).await;
            let error = result.err().map(|e| e.to_string());
            let _ = this.update(cx, |s, cx| {
                if s.save_error != error {
                    s.save_error = error;
                    cx.notify();
                }
            });
        }));
    }

    /// Writes the settings now, for quitting.
    pub fn save_now(&mut self) {
        self.save_task = None;
        if let Some(path) = self.paths.as_ref().map(Paths::settings_file) {
            let _ = self.settings.save(&path);
        }
    }
}

/// Binds every action to the keys the settings give it. Each space-separated entry is its own
/// binding; an entry that does not parse is skipped.
pub fn rebind_keys(settings: &Settings, cx: &mut App) {
    cx.clear_key_bindings();
    crate::ui::text_input::bind_keys(cx);
    crate::ui::palette::bind_keys(cx);
    let mut bindings = Vec::new();
    for (action, keys) in &settings.keybinds.0 {
        for k in keys.split_whitespace() {
            if Keystroke::parse(k).is_err() {
                continue;
            }
            let shell = Some("Shell");
            let explorer = Some("Explorer");
            let list = Some("ExplorerList");
            let b = match action.as_str() {
                "settings" => KeyBinding::new(k, OpenSettings, shell),
                "show-world" => KeyBinding::new(k, ShowWorld, shell),
                "show-explorer" => KeyBinding::new(k, ShowExplorer, shell),
                "show-project" => KeyBinding::new(k, ShowProject, shell),
                "zoom-in" => KeyBinding::new(k, ZoomIn, shell),
                "zoom-out" => KeyBinding::new(k, ZoomOut, shell),
                "zoom-reset" => KeyBinding::new(k, ZoomReset, shell),
                "toggle-sidebar" => KeyBinding::new(k, ToggleSidebar, shell),
                "command-palette" => KeyBinding::new(k, CommandPalette, shell),
                "save" => KeyBinding::new(k, SaveWorld, shell),
                "explorer-search" => KeyBinding::new(k, ExplorerSearch, explorer),
                "explorer-up" => KeyBinding::new(k, ExplorerUp, explorer),
                "explorer-back" => KeyBinding::new(k, ExplorerBack, explorer),
                "explorer-forward" => KeyBinding::new(k, ExplorerForward, explorer),
                "explorer-refresh" => KeyBinding::new(k, ExplorerRefresh, explorer),
                "explorer-extract" => KeyBinding::new(k, ExplorerExtract, explorer),
                "explorer-copy-path" => KeyBinding::new(k, ExplorerCopyPath, explorer),
                "explorer-select-all" => KeyBinding::new(k, ExplorerSelectAll, explorer),
                "explorer-hex" => KeyBinding::new(k, ExplorerHex, explorer),
                "explorer-text" => KeyBinding::new(k, ExplorerText, explorer),
                "explorer-info" => KeyBinding::new(k, ExplorerInfo, explorer),
                "explorer-preview" => KeyBinding::new(k, ExplorerPreview, explorer),
                "explorer-delete" => KeyBinding::new(k, ExplorerDelete, list),
                "explorer-rename" => KeyBinding::new(k, ExplorerRename, list),
                _ => continue,
            };
            bindings.push(b);
        }
    }
    // Keys inside the file list that are not settings.
    let list = Some("ExplorerList");
    bindings.extend([
        KeyBinding::new("up", ListUp, list),
        KeyBinding::new("down", ListDown, list),
        KeyBinding::new("shift-up", ListSelectUp, list),
        KeyBinding::new("shift-down", ListSelectDown, list),
        KeyBinding::new("pageup", ListPageUp, list),
        KeyBinding::new("pagedown", ListPageDown, list),
        KeyBinding::new("home", ListHome, list),
        KeyBinding::new("end", ListEnd, list),
        KeyBinding::new("enter", ListOpen, list),
    ]);
    cx.bind_keys(bindings);
}
