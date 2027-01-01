//! Every Athanor setting, with defaults, range checks and an atomic TOML file.
//!
//! Every struct is `#[serde(default)]`, so a file written by an older or newer version still
//! opens: missing keys take their defaults and unknown keys are ignored. Numbers are clamped into
//! their ranges after a load by [`Settings::sanitize`], so a hand-edited file cannot put the app
//! into a state the settings screen could not.
//!
//! The appearance model is deltos's, key for key where the two apps share a meaning, so a theme
//! file or an `[appearance]` table carries over between them.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

mod theme_file;

pub use theme_file::{COLOR_KEYS, ColorKey, ThemeBase, ThemeError, ThemeFile, parse_color};

/// The settings file, section by section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Which one-time upgrades in [`Settings::from_toml`] this file has had.
    pub revision: u32,
    pub appearance: Appearance,
    pub game: Game,
    pub explorer: Explorer,
    pub viewer: Viewer,
    pub world: World,
    pub updates: Updates,
    pub keybinds: Keybinds,
    pub window: WindowPlacement,
}

const REVISION: u32 = 1;

impl Default for Settings {
    fn default() -> Self {
        Self {
            revision: REVISION,
            appearance: Appearance::default(),
            game: Game::default(),
            explorer: Explorer::default(),
            viewer: Viewer::default(),
            world: World::default(),
            updates: Updates::default(),
            keybinds: Keybinds::default(),
            window: WindowPlacement::default(),
        }
    }
}

macro_rules! choice {
    (
        $(#[$m:meta])* $name:ident, $case:literal,
        { $($(#[$vm:meta])* $v:ident => $label:literal),+ $(,)? }
    ) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
        #[serde(rename_all = $case)]
        pub enum $name {
            $($(#[$vm])* $v),+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$v),+];

            pub const fn label(self) -> &'static str {
                match self {
                    $(Self::$v => $label),+
                }
            }
        }
    };
}

mod tracing;
mod world;

pub use tracing::*;
pub use world::*;

choice!(
    /// Light, dark, or whichever the system is using.
    ThemeMode, "lowercase", {
        System => "System",
        Light => "Light",
        #[default]
        Dark => "Dark",
    }
);

choice!(
    /// How tall list rows are.
    Density, "lowercase", {
        Compact => "Compact",
        #[default]
        Regular => "Regular",
        Comfortable => "Comfortable",
    }
);

impl Density {
    /// List row height in pixels at a 12px list font, before the font size adds to it.
    pub const fn row_height(self) -> f32 {
        match self {
            Self::Compact => 20.0,
            Self::Regular => 24.0,
            Self::Comfortable => 30.0,
        }
    }

    /// Sidebar item height in pixels at a 13px interface font.
    pub const fn item_height(self) -> f32 {
        match self {
            Self::Compact => 22.0,
            Self::Regular => 24.0,
            Self::Comfortable => 28.0,
        }
    }
}

choice!(
    /// How the title bar stands apart from the window below it.
    TitleBarStyle, "lowercase", {
        #[default]
        Plain => "Plain",
        Tinted => "Tinted",
        Line => "Accent line",
    }
);

choice!(
    /// How the open tab is marked in a tab strip.
    TabStyle, "lowercase", {
        #[default]
        Card => "Card",
        Underline => "Underline",
        Pill => "Pill",
    }
);

choice!(
    /// How list column headers are written.
    HeaderStyle, "lowercase", {
        #[default]
        Bold => "Bold",
        Regular => "Regular",
        Caps => "Caps",
    }
);

/// A color scheme. Light ones are offered for light mode and dark ones for dark mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Palette {
    #[default]
    Classic,
    Paper,
    Frost,
    Sage,
    Graphite,
    Midnight,
    Ember,
    Forest,
    Plum,
    /// Pure black, for OLED screens.
    Obsidian,
}

impl Palette {
    pub const LIGHT: [Self; 4] = [Self::Classic, Self::Paper, Self::Frost, Self::Sage];
    pub const DARK: [Self; 6] =
        [Self::Graphite, Self::Midnight, Self::Ember, Self::Forest, Self::Plum, Self::Obsidian];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::Paper => "Paper",
            Self::Frost => "Frost",
            Self::Sage => "Sage",
            Self::Graphite => "Graphite",
            Self::Midnight => "Midnight",
            Self::Ember => "Ember",
            Self::Forest => "Forest",
            Self::Plum => "Plum",
            Self::Obsidian => "Obsidian",
        }
    }

    pub const fn is_dark(self) -> bool {
        !matches!(self, Self::Classic | Self::Paper | Self::Frost | Self::Sage)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub theme: ThemeMode,
    /// The file stem of a theme in the themes folder to draw over the light or dark base.
    /// `None` uses the built-in colors.
    pub custom_theme: Option<String>,
    /// Accent color as 0xRRGGBB: selection, focus rings, the primary button.
    pub accent: u32,
    /// The scheme used in light mode. Must be a light palette.
    pub light_palette: Palette,
    /// The scheme used in dark mode. Must be a dark palette.
    pub dark_palette: Palette,
    /// How much of the accent washes into the window's surfaces, 0 to 0.3.
    pub accent_tint: f32,
    /// Text color as 0xRRGGBB in light mode, over the palette's. Secondary and faint text
    /// follow it. `None` is the palette's own.
    pub light_text: Option<u32>,
    /// Text color as 0xRRGGBB in dark mode, as `light_text` is for light mode.
    pub dark_text: Option<u32>,
    pub title_bar_style: TitleBarStyle,
    pub tab_style: TabStyle,
    pub header_style: HeaderStyle,
    /// Brighter secondary text, for low-contrast screens and tired eyes.
    pub high_contrast: bool,
    /// Interface font family. `None` is Adwaita Sans, which ships with the app.
    pub ui_font: Option<String>,
    /// Interface font size in pixels, 11 to 16.
    pub ui_font_size: f32,
    /// Code font family, for the hex and text views and values that line up. `None` is
    /// Go Mono, which ships with the app.
    pub mono_font: Option<String>,
    /// List font family, for the explorer's file list. `None` is the interface font.
    pub list_font: Option<String>,
    /// Code and list font size in pixels, 10 to 18.
    pub mono_font_size: f32,
    pub density: Density,
    /// Corner radius of buttons, fields and popovers, 0 to 10.
    pub corner_radius: f32,
    /// How strong separators are, 0.5 (faint) to 2 (strong).
    pub border_contrast: f32,
    /// Shades every other list row.
    pub zebra_stripes: bool,
    /// The shade for striped rows as 0xRRGGBB, over the theme's own.
    pub zebra_color: Option<u32>,
    /// Draws lines between list cells.
    pub grid_lines: bool,
    /// Interface zoom, 0.75 to 1.5.
    pub ui_scale: f32,
    /// Turns off hover fades and other transitions.
    pub reduced_motion: bool,
    /// Draws Athanor's own title bar instead of the system's. Applies to new windows.
    pub custom_title_bar: bool,
    /// Window opacity, 0.5 to 1.
    pub window_opacity: f32,
    /// Shows entry counts beside folders and archives in the explorer tree.
    pub tree_counts: bool,
    /// The viewport's clear color as 0xRRGGBB. `None` follows the theme's surface.
    pub viewport_background: Option<u32>,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            custom_theme: None,
            accent: 0x2F7CF6,
            light_palette: Palette::Classic,
            dark_palette: Palette::Obsidian,
            accent_tint: 0.0,
            light_text: None,
            dark_text: None,
            title_bar_style: TitleBarStyle::Plain,
            tab_style: TabStyle::Card,
            header_style: HeaderStyle::Bold,
            high_contrast: false,
            ui_font: None,
            ui_font_size: 13.0,
            mono_font: None,
            list_font: None,
            mono_font_size: 12.0,
            density: Density::Regular,
            corner_radius: 5.0,
            border_contrast: 1.0,
            zebra_stripes: true,
            zebra_color: None,
            grid_lines: false,
            ui_scale: 1.0,
            reduced_motion: false,
            custom_title_bar: true,
            window_opacity: 1.0,
            tree_counts: true,
            viewport_background: None,
        }
    }
}

/// Where the game is and how its keys are found.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Game {
    /// The GTA V folder. `None` finds it from `ATHANOR_GAME_DIR`, the registry and the usual
    /// install folders.
    pub folder: Option<PathBuf>,
    /// `GTA5.exe` to take keys from, when it is not in the game folder.
    pub exe: Option<PathBuf>,
    /// `magic.dat`, for executables that hold only the AES key.
    pub magic: Option<PathBuf>,
    /// Loads archives under `mods` over the originals, as the game does with a mod loader.
    pub mods: bool,
    /// Skips the key cache and scans the executable every start.
    pub no_key_cache: bool,
}

choice!(
    /// What the explorer shows on the right: a details table or a dense list of names.
    ExplorerView, "lowercase", {
        #[default]
        Details => "Details",
        List => "List",
    }
);

choice!(
    /// The column the explorer sorts its file list by.
    SortColumn, "lowercase", {
        #[default]
        Name => "Name",
        Kind => "Type",
        Size => "Size",
        Stored => "Stored",
    }
);

choice!(
    /// How the explorer writes sizes.
    SizeUnits, "lowercase", {
        #[default]
        Auto => "Auto",
        Bytes => "Bytes",
        Kib => "KiB",
    }
);

choice!(
    /// What an extracted file holds: the bytes as stored in the archive, wrapped as a
    /// standalone resource, or decrypted and inflated.
    ExtractForm, "lowercase", {
        /// As a standalone file the game and other tools read: resources keep their RSC7
        /// header, binaries are decrypted and inflated.
        #[default]
        Standalone => "Standalone",
        /// Decrypted and inflated, resources without their header.
        Decoded => "Decoded",
    }
);

/// The archive explorer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Explorer {
    pub view: ExplorerView,
    pub sort: SortColumn,
    pub sort_descending: bool,
    /// Folders and archives before files.
    pub folders_first: bool,
    /// Opens archives inside archives as folders.
    pub nested_as_folders: bool,
    pub size_units: SizeUnits,
    pub extract_form: ExtractForm,
    /// The folder extracted files go to. `None` asks every time.
    pub extract_folder: Option<PathBuf>,
    /// Keeps the archive path of extracted files under the extract folder.
    pub extract_keep_paths: bool,
    /// Bytes per row in the hex view: 8, 16 or 32.
    pub hex_columns: u32,
    /// Files larger than this many MiB open in the hex view only.
    pub text_preview_mib: u32,
    /// Searches match case.
    pub search_case_sensitive: bool,
    /// Searches match the whole path, not just the name.
    pub search_full_path: bool,
    /// The last folder shown, as an explorer path, to open again at start.
    pub last_path: Option<String>,
    /// Indexes the whole game at start, so the first search is instant.
    pub index_at_start: bool,
    /// Turns on edit mode when the explorer opens, as CodeWalker's "Start in Edit mode" does.
    pub edit_mode_at_start: bool,
    /// Pixel width of the folder tree.
    pub tree_width: f32,
    /// Pixel height of the preview pane under the file list. 0 hides it.
    pub preview_height: f32,
    /// Places, favorites and recent folders above the folder tree.
    pub show_places: bool,
    /// The line under the toolbar that says what the folder on screen is: game files, an
    /// archive and its encryption, a mods copy, and whether edits are on.
    pub show_location: bool,
    /// Marks game files the mods folder replaces, and mods files that replace or add one.
    pub mod_markers: bool,
    /// Folders pinned in the sidebar, as explorer paths.
    pub favorites: Vec<String>,
    /// Folders shown lately, newest first.
    pub recent: Vec<String>,
}

impl Default for Explorer {
    fn default() -> Self {
        Self {
            view: ExplorerView::Details,
            sort: SortColumn::Name,
            sort_descending: false,
            folders_first: true,
            nested_as_folders: true,
            size_units: SizeUnits::Auto,
            extract_form: ExtractForm::Standalone,
            extract_folder: None,
            extract_keep_paths: true,
            hex_columns: 16,
            text_preview_mib: 16,
            search_case_sensitive: false,
            search_full_path: false,
            last_path: None,
            index_at_start: true,
            edit_mode_at_start: false,
            tree_width: 280.0,
            preview_height: 300.0,
            show_places: true,
            show_location: true,
            mod_markers: true,
            favorites: Vec::new(),
            recent: Vec::new(),
        }
    }
}

/// The 3D views. The renderer reads these when it builds a view and when they change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Viewer {
    /// Vertical field of view in degrees, 30 to 120.
    pub fov: f32,
    /// Camera speed in meters per second, 1 to 500.
    pub camera_speed: f32,
    /// Mouse look degrees per pixel moved, 0.02 to 1.
    pub mouse_sensitivity: f32,
    pub invert_y: bool,
    pub vsync: bool,
    /// Frames per second the view is held to, 0 for no limit.
    pub frame_limit: u32,
    /// Multisampling: 1, 2, 4 or 8 samples.
    pub msaa: u32,
    /// How far detail is drawn, 0.25 to 4 times the game's distances.
    pub lod_scale: f32,
    /// Shows the frame time and counts in the corner.
    pub show_stats: bool,
}

impl Default for Viewer {
    fn default() -> Self {
        Self {
            fov: 60.0,
            camera_speed: 30.0,
            mouse_sensitivity: 0.15,
            invert_y: false,
            vsync: true,
            frame_limit: 0,
            msaa: 4,
            lod_scale: 1.0,
            show_stats: true,
        }
    }
}

/// New versions: looked for, fetched and installed without asking by default. Nothing is installed
/// while the app runs, only as it quits or when "Restart to update" is clicked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Updates {
    /// Looks for a new version at start and every six hours.
    pub auto_check: bool,
    /// Downloads a new version as soon as it is found.
    pub auto_download: bool,
    /// Installs a downloaded version when Athanor quits.
    pub install_on_quit: bool,
    /// Reads releases with the GitHub CLI's sign-in, for a private repository.
    pub github_cli: bool,
}

impl Default for Updates {
    fn default() -> Self {
        Self { auto_check: true, auto_download: true, install_on_quit: true, github_cli: false }
    }
}

/// The main window's size and place, kept across starts.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowPlacement {
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
    /// The sidebar's width at 100% zoom.
    pub sidebar_width: f32,
    /// The Project window's explorer width at 100% zoom.
    pub project_tree_width: f32,
}

impl Default for WindowPlacement {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 800.0,
            maximized: false,
            sidebar_width: 232.0,
            project_tree_width: 260.0,
        }
    }
}

/// Key bindings by action name. Actions missing from the file keep their defaults; unknown
/// names are ignored by the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Keybinds(pub BTreeMap<String, String>);

/// Every bindable action, its default keys and what the settings screen calls it.
pub const KEYBIND_ACTIONS: &[(&str, &str, &str)] = &[
    ("settings", "ctrl-,", "Settings"),
    ("show-world", "ctrl-1", "World view"),
    ("show-explorer", "ctrl-2", "Explorer"),
    ("show-project", "ctrl-3", "Project"),
    ("zoom-in", "ctrl-=", "Zoom in"),
    ("zoom-out", "ctrl--", "Zoom out"),
    ("zoom-reset", "ctrl-0", "Actual size"),
    ("toggle-sidebar", "ctrl-b", "Show or hide the sidebar"),
    ("command-palette", "ctrl-p ctrl-shift-p", "Command palette"),
    ("save", "ctrl-s", "Save the world's edits"),
    ("explorer-search", "ctrl-f", "Search the archives"),
    ("explorer-up", "alt-up backspace", "Up one folder"),
    ("explorer-back", "alt-left", "Back"),
    ("explorer-forward", "alt-right", "Forward"),
    ("explorer-refresh", "f5", "Reload the archives"),
    ("explorer-extract", "ctrl-e", "Extract the selection"),
    ("explorer-copy-path", "ctrl-shift-c", "Copy the path"),
    ("explorer-select-all", "ctrl-a", "Select every file"),
    ("explorer-hex", "ctrl-h", "Show as hex"),
    ("explorer-text", "ctrl-t", "Show as text"),
    ("explorer-info", "ctrl-i", "Show entry details"),
    ("explorer-preview", "ctrl-p", "Show or hide the preview"),
    ("explorer-delete", "delete", "Delete the selection (edit mode)"),
    ("explorer-rename", "f2", "Rename the selected item (edit mode)"),
];

impl Default for Keybinds {
    fn default() -> Self {
        Self(KEYBIND_ACTIONS.iter().map(|(a, k, _)| ((*a).to_owned(), (*k).to_owned())).collect())
    }
}

impl Keybinds {
    /// The keys bound to `action`, with the default for actions the file leaves out.
    pub fn get(&self, action: &str) -> Option<&str> {
        self.0
            .get(action)
            .map(String::as_str)
            .or_else(|| KEYBIND_ACTIONS.iter().find(|(a, _, _)| *a == action).map(|(_, k, _)| *k))
    }

    fn sanitize(&mut self) {
        for (action, keys, _) in KEYBIND_ACTIONS {
            self.0.entry((*action).to_owned()).or_insert_with(|| (*keys).to_owned());
        }
        for keys in self.0.values_mut() {
            *keys = keys.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("the settings file is not valid TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("could not write the settings: {0}")]
    Write(#[from] toml::ser::Error),
}

fn finite_or(v: f32, d: f32) -> f32 {
    if v.is_finite() { v } else { d }
}

fn clean_path(p: &mut Option<PathBuf>) {
    if p.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
        *p = None;
    }
}

impl Settings {
    /// Clamps every number into its range and drops empty names and paths.
    pub fn sanitize(&mut self) {
        let a = &mut self.appearance;
        let d = Appearance::default();
        a.accent &= 0xFF_FFFF;
        a.accent_tint = finite_or(a.accent_tint, d.accent_tint).clamp(0.0, 0.3);
        if a.light_palette.is_dark() {
            a.light_palette = d.light_palette;
        }
        if !a.dark_palette.is_dark() {
            a.dark_palette = d.dark_palette;
        }
        for c in
            [&mut a.zebra_color, &mut a.light_text, &mut a.dark_text, &mut a.viewport_background]
        {
            *c = c.map(|c| c & 0xFF_FFFF);
        }
        a.ui_font_size = finite_or(a.ui_font_size, d.ui_font_size).clamp(11.0, 16.0);
        a.mono_font_size = finite_or(a.mono_font_size, d.mono_font_size).clamp(10.0, 18.0);
        a.corner_radius = finite_or(a.corner_radius, d.corner_radius).clamp(0.0, 10.0);
        a.border_contrast = finite_or(a.border_contrast, 1.0).clamp(0.5, 2.0);
        a.ui_scale = finite_or(a.ui_scale, 1.0).clamp(0.75, 1.5);
        a.window_opacity = finite_or(a.window_opacity, 1.0).clamp(0.5, 1.0);
        for font in [&mut a.ui_font, &mut a.mono_font, &mut a.list_font, &mut a.custom_theme] {
            if font.as_ref().is_some_and(|f| f.trim().is_empty()) {
                *font = None;
            }
        }

        let g = &mut self.game;
        for p in [&mut g.folder, &mut g.exe, &mut g.magic] {
            clean_path(p);
        }

        let e = &mut self.explorer;
        let de = Explorer::default();
        clean_path(&mut e.extract_folder);
        e.hex_columns = match e.hex_columns {
            8 | 16 | 32 => e.hex_columns,
            _ => 16,
        };
        e.text_preview_mib = e.text_preview_mib.clamp(1, 512);
        e.tree_width = finite_or(e.tree_width, de.tree_width).clamp(160.0, 900.0);
        e.preview_height = finite_or(e.preview_height, de.preview_height).clamp(0.0, 2000.0);
        if e.last_path.as_ref().is_some_and(|p| p.trim().is_empty()) {
            e.last_path = None;
        }

        let v = &mut self.viewer;
        let dv = Viewer::default();
        v.fov = finite_or(v.fov, dv.fov).clamp(30.0, 120.0);
        v.camera_speed = finite_or(v.camera_speed, dv.camera_speed).clamp(1.0, 500.0);
        v.mouse_sensitivity = finite_or(v.mouse_sensitivity, dv.mouse_sensitivity).clamp(0.02, 1.0);
        v.frame_limit = v.frame_limit.min(1000);
        v.msaa = match v.msaa {
            1 | 2 | 4 | 8 => v.msaa,
            _ => dv.msaa,
        };
        v.lod_scale = finite_or(v.lod_scale, dv.lod_scale).clamp(0.25, 4.0);

        let w = &mut self.window;
        let dw = WindowPlacement::default();
        w.width = finite_or(w.width, dw.width).clamp(720.0, 16384.0);
        w.height = finite_or(w.height, dw.height).clamp(440.0, 16384.0);
        w.sidebar_width = finite_or(w.sidebar_width, dw.sidebar_width).clamp(140.0, 480.0);
        w.project_tree_width =
            finite_or(w.project_tree_width, dw.project_tree_width).clamp(160.0, 900.0);

        self.world.sanitize();
        self.keybinds.sanitize();
    }

    pub fn from_toml(text: &str) -> Result<Self, Error> {
        let mut s: Self = toml::from_str(text)?;
        s.revision = s.revision.max(REVISION);
        s.sanitize();
        Ok(s)
    }

    pub fn to_toml(&self) -> Result<String, Error> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Loads `path`, or the defaults when it does not exist yet.
    pub fn load(path: &Path) -> Result<Self, Error> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(Error::Io { path: path.to_owned(), source }),
        }
    }

    /// Writes to a temporary file beside `path`, then renames it into place, so a crash
    /// mid-write never leaves a truncated settings file.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        write_atomic(path, self.to_toml()?.as_bytes())
    }
}

/// Writes `bytes` to `path` through a temporary file and a rename, creating the folder.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let io = |source| Error::Io { path: path.to_owned(), source };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let mut file = std::fs::File::create(&tmp).map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.sync_all().map_err(io)?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(io)
}

/// The name this app had before it was Athanor: its folders and variables are still read.
const OLD_NAME: &str = "rcodewalker";

/// Gives every `RCW_*` environment variable its `ATHANOR_*` name, where that one is not set.
///
/// # Safety
///
/// Changes the environment: call it first in `main`, before any thread starts.
pub unsafe fn adopt_old_env() {
    for (k, v) in std::env::vars_os() {
        let Some(rest) = k.to_str().and_then(|k| k.strip_prefix("RCW_")) else { continue };
        let new = format!("ATHANOR_{rest}");
        if std::env::var_os(&new).is_none() {
            // SAFETY: the caller's promise that no other thread runs.
            unsafe { std::env::set_var(new, v) };
        }
    }
}

/// `athanor` in `base`. A folder under the old name is renamed to it the first time; while that
/// cannot be done (the old program is running and holds a file in it), the old one is used.
fn adopt_folder(base: &Path) -> PathBuf {
    let (new, old) = (base.join("athanor"), base.join(OLD_NAME));
    if !new.exists() && old.is_dir() && std::fs::rename(&old, &new).is_err() && !new.exists() {
        return old;
    }
    new
}

fn app_folder(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|p| !p.is_empty()).map(|p| adopt_folder(Path::new(&p)))
}

/// `%LOCALAPPDATA%\athanor`, where caches and logs live.
pub fn data_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| app_folder("LOCALAPPDATA")).clone()
}

/// `Documents\athanor`, where exports and edited maps go when no project is open. Work saved
/// there under the old name is never moved: that folder stays in use while it is the only one.
pub fn documents_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").map_or_else(|| ".".into(), PathBuf::from);
    documents_in(&home.join("Documents"))
}

fn documents_in(docs: &Path) -> PathBuf {
    let (new, old) = (docs.join("athanor"), docs.join(OLD_NAME));
    if !new.exists() && old.is_dir() { old } else { new }
}

/// Where Athanor keeps its files: settings and themes under `%APPDATA%\athanor`.
/// Caches stay under `%LOCALAPPDATA%\athanor`, where the command line keeps its key cache.
#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
}

impl Paths {
    /// `ATHANOR_CONFIG_DIR`, else `%APPDATA%\athanor`.
    pub fn detect() -> Option<Self> {
        let dir = std::env::var_os("ATHANOR_CONFIG_DIR").map(PathBuf::from).or_else(|| {
            static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
            DIR.get_or_init(|| app_folder("APPDATA")).clone()
        })?;
        Some(Self { config_dir: dir })
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    pub fn themes(&self) -> PathBuf {
        self.config_dir.join("themes")
    }

    /// The session logs and crash dumps: `%LOCALAPPDATA%\athanor\logs`, or `logs` in the
    /// config folder when `ATHANOR_CONFIG_DIR` moves it or there is no local app data folder.
    pub fn logs(&self) -> PathBuf {
        let local = std::env::var_os("ATHANOR_CONFIG_DIR").is_none().then(data_dir).flatten();
        match local {
            Some(p) => p.join("logs"),
            None => self.config_dir.join("logs"),
        }
    }

    /// The log and dump files in [`Paths::logs`], newest first.
    pub fn log_files(&self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(self.logs()) else {
            return Vec::new();
        };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let ext = p.extension()?.to_str()?.to_ascii_lowercase();
                if ext != "log" && ext != "dmp" {
                    return None;
                }
                let modified = e.metadata().ok()?.modified().ok()?;
                Some((modified, p))
            })
            .collect();
        files.sort_by_key(|f| std::cmp::Reverse(f.0));
        files.into_iter().map(|(_, p)| p).collect()
    }

    /// Every theme file in the themes folder, by file stem, sorted. Unreadable files are
    /// returned as errors so the settings screen can say which.
    pub fn scan_themes(&self) -> (Vec<(String, ThemeFile)>, Vec<String>) {
        let Ok(entries) = std::fs::read_dir(self.themes()) else {
            return (Vec::new(), Vec::new());
        };
        let mut good = Vec::new();
        let mut bad = Vec::new();
        for p in entries.flatten().map(|e| e.path()) {
            if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml")) {
                continue;
            }
            let Some(stem) = p.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            match ThemeFile::load(&p) {
                Ok(t) => good.push((stem, t)),
                Err(e) => bad.push(format!("{}: {e}", p.display())),
            }
        }
        good.sort_by_cached_key(|a| a.0.to_lowercase());
        (good, bad)
    }

    /// Writes a theme file with the colors of the current built-in look, for editing.
    pub fn write_theme(&self, stem: &str, theme: &ThemeFile) -> Result<PathBuf, ThemeError> {
        let path = self.themes().join(format!("{stem}.toml"));
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&path, theme.to_toml()?)?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_from_before_the_rename_are_kept() {
        let base = std::env::temp_dir().join(format!("athanor-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("rcodewalker/themes")).unwrap();
        std::fs::write(base.join("rcodewalker/settings.toml"), "x").unwrap();
        // Documents stay where they are.
        assert_eq!(documents_in(&base), base.join("rcodewalker"));
        // Settings and caches move, once.
        assert_eq!(adopt_folder(&base), base.join("athanor"));
        assert_eq!(std::fs::read(base.join("athanor/settings.toml")).unwrap(), b"x");
        assert!(base.join("athanor/themes").is_dir() && !base.join("rcodewalker").exists());
        // An old program started again does not take over.
        std::fs::create_dir_all(base.join("rcodewalker")).unwrap();
        assert_eq!(adopt_folder(&base), base.join("athanor"));
        assert!(base.join("athanor/settings.toml").is_file());
        assert_eq!(documents_in(&base), base.join("athanor"));
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(adopt_folder(&base), base.join("athanor"));
    }

    #[test]
    fn defaults_round_trip() {
        let s = Settings::default();
        let again = Settings::from_toml(&s.to_toml().unwrap()).unwrap();
        assert_eq!(again, s);
    }

    #[test]
    fn old_and_partial_files_load() {
        let s = Settings::from_toml("[appearance]\naccent = 0x112233\nunknown = 3\n").unwrap();
        assert_eq!(s.appearance.accent, 0x112233);
        assert_eq!(s.explorer, Explorer::default());
        assert_eq!(s.keybinds.get("settings"), Some("ctrl-,"));
    }

    #[test]
    fn sanitize_clamps_and_repairs() {
        let mut s = Settings::default();
        s.appearance.ui_scale = 9.0;
        s.appearance.ui_font_size = f32::NAN;
        s.appearance.light_palette = Palette::Obsidian;
        s.appearance.accent = 0xFF12_3456;
        s.appearance.ui_font = Some("  ".into());
        s.explorer.hex_columns = 13;
        s.viewer.msaa = 3;
        s.game.folder = Some(PathBuf::new());
        s.keybinds.0.insert("settings".into(), "  Ctrl-,   Ctrl-K ".into());
        s.sanitize();
        assert_eq!(s.appearance.ui_scale, 1.5);
        assert_eq!(s.appearance.ui_font_size, 13.0);
        assert_eq!(s.appearance.light_palette, Palette::Classic);
        assert_eq!(s.appearance.accent, 0x123456);
        assert_eq!(s.appearance.ui_font, None);
        assert_eq!(s.explorer.hex_columns, 16);
        assert_eq!(s.viewer.msaa, 4);
        assert_eq!(s.game.folder, None);
        assert_eq!(s.keybinds.get("settings"), Some("ctrl-, ctrl-k"));
    }

    #[test]
    fn choices_list_every_value() {
        assert_eq!(ThemeMode::ALL.len(), 3);
        assert_eq!(ThemeMode::default(), ThemeMode::Dark);
        assert_eq!(TitleBarStyle::Line.label(), "Accent line");
        assert_eq!(SortColumn::ALL.len(), 4);
    }

    #[test]
    fn atomic_write_replaces() {
        let dir = std::env::temp_dir().join(format!("athanor-settings-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let mut s = Settings::default();
        s.save(&path).unwrap();
        s.appearance.accent = 0xABCDEF;
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap().appearance.accent, 0xABCDEF);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
