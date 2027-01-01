//! Colors and metrics, derived from the appearance settings. Rebuilt only when a setting or the
//! system appearance changes, then read by every view as a global.
//!
//! The palettes, the accent, the tint, the border contrast and the rest of the appearance model
//! follow deltos's exactly, so the two apps look like one family and theme files carry over.

use athanor_settings::COLOR_KEYS;
pub use athanor_settings::{
    Appearance, Density, HeaderStyle, Palette, TabStyle, ThemeBase, ThemeFile, ThemeMode,
    TitleBarStyle,
};
use gpui::{App, FontWeight, Global, Hsla, Pixels, Rgba, SharedString, px, rgb, rgba};

/// The interface font when the setting is empty. Ships with the app.
pub const UI_FONT: &str = "Adwaita Sans";
/// The code and hex font when the setting is empty. Ships with the app.
pub const MONO_FONT: &str = "Go Mono";
/// Every font that ships with the app, offered first in the font pickers.
pub const BUNDLED_UI_FONTS: [&str; 2] = ["Adwaita Sans", "Inter"];
pub const BUNDLED_MONO_FONTS: [&str; 2] = ["Go Mono", "JetBrains Mono"];

#[derive(Debug, Clone)]
pub struct Theme {
    /// Behind everything; the tab strip.
    pub base: Hsla,
    pub title_bar: Hsla,
    /// Sidebars and tool panels.
    pub sidebar: Hsla,
    /// Lists, viewers and the hex view.
    pub surface: Hsla,
    /// Every other list row when stripes are on.
    pub surface_alt: Hsla,
    pub grid_header: Hsla,
    pub floating: Hsla,
    pub input: Hsla,
    pub hover: Hsla,
    pub selected: Hsla,
    /// Selected text and hex bytes.
    pub selection: Hsla,
    /// The row that holds the cursor.
    pub selected_row: Hsla,
    pub border: Hsla,
    /// A stronger line, for field outlines.
    pub border_strong: Hsla,
    pub grid_line: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_faint: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_text: Hsla,
    /// The accent at low strength: drop zones, focus rings.
    pub accent_soft: Hsla,
    pub danger: Hsla,
    pub warning: Hsla,
    pub success: Hsla,
    pub syntax_keyword: Hsla,
    pub syntax_string: Hsla,
    pub syntax_number: Hsla,
    pub syntax_comment: Hsla,
    /// The 3D viewport's clear color.
    pub viewport: Hsla,
    pub radius: Pixels,
    pub radius_small: Pixels,
    pub ui_font: SharedString,
    pub mono_font: SharedString,
    pub list_font: SharedString,
    /// Interface text size.
    pub ui_size: Pixels,
    /// Small labels: headers, the status bar.
    pub small_size: Pixels,
    pub mono_size: Pixels,
    /// List row height.
    pub row_height: Pixels,
    /// Sidebar and menu row height.
    pub list_row: Pixels,
    pub tab_height: Pixels,
    pub bar_height: Pixels,
    pub zebra: bool,
    pub grid_lines: bool,
    pub tree_counts: bool,
    pub reduced_motion: bool,
    pub scale: f32,
    /// A line in this color along the title bar's bottom edge, for the accent line style.
    pub title_bar_line: Option<Hsla>,
    pub tab_style: TabStyle,
    pub header_style: HeaderStyle,
    /// Whether the theme is a dark one.
    pub dark: bool,
}

impl Global for Theme {}

pub struct Colors {
    pub base: u32,
    pub title_bar: u32,
    pub sidebar: u32,
    pub surface: u32,
    pub surface_alt: u32,
    pub grid_header: u32,
    pub floating: u32,
    pub input: u32,
    pub border: u32,
    pub grid_line: u32,
    pub text: u32,
    pub text_muted: u32,
    pub text_faint: u32,
    pub keyword: u32,
    pub string: u32,
    pub number: u32,
    pub comment: u32,
}

const CLASSIC: Colors = Colors {
    base: 0xefeff1,
    title_bar: 0xe8e8ea,
    sidebar: 0xf6f6f7,
    surface: 0xffffff,
    surface_alt: 0xf6f7f9,
    grid_header: 0xf3f3f5,
    floating: 0xffffff,
    input: 0xffffff,
    border: 0xd9d9dc,
    grid_line: 0xe9e9ec,
    text: 0x1d1d20,
    text_muted: 0x66666d,
    text_faint: 0xa1a1a8,
    keyword: 0x0b57d0,
    string: 0xb3261e,
    number: 0x1e7f45,
    comment: 0x8a8a90,
};

const PAPER: Colors = Colors {
    base: 0xf1ede6,
    title_bar: 0xebe6dd,
    sidebar: 0xf7f4ee,
    surface: 0xfffdf9,
    surface_alt: 0xf8f4ec,
    grid_header: 0xf4f0e8,
    floating: 0xfffdf9,
    input: 0xfffdf9,
    border: 0xddd5c8,
    grid_line: 0xece6dc,
    text: 0x2a251f,
    text_muted: 0x6f675c,
    text_faint: 0xa79e91,
    keyword: 0x8250df,
    string: 0xa3402a,
    number: 0x2f7a3e,
    comment: 0x988f82,
};

const FROST: Colors = Colors {
    base: 0xe9eef4,
    title_bar: 0xe2e8f0,
    sidebar: 0xf2f5f9,
    surface: 0xffffff,
    surface_alt: 0xf4f7fb,
    grid_header: 0xeef2f7,
    floating: 0xffffff,
    input: 0xffffff,
    border: 0xd2dae5,
    grid_line: 0xe5ebf2,
    text: 0x1b2430,
    text_muted: 0x5c6b7e,
    text_faint: 0x9aa7b8,
    keyword: 0x0b57d0,
    string: 0xc2410c,
    number: 0x0f766e,
    comment: 0x8794a6,
};

const SAGE: Colors = Colors {
    base: 0xe9eee9,
    title_bar: 0xe2e8e2,
    sidebar: 0xf2f5f1,
    surface: 0xfcfdfb,
    surface_alt: 0xf3f6f2,
    grid_header: 0xedf1ec,
    floating: 0xfcfdfb,
    input: 0xfcfdfb,
    border: 0xd3dcd2,
    grid_line: 0xe4eae3,
    text: 0x1f2a22,
    text_muted: 0x5f6e62,
    text_faint: 0x9caa9f,
    keyword: 0x1d6fb8,
    string: 0xa13d2d,
    number: 0x2e7d32,
    comment: 0x8a988c,
};

const GRAPHITE: Colors = Colors {
    base: 0x252527,
    title_bar: 0x2a2a2c,
    sidebar: 0x222224,
    surface: 0x1b1b1d,
    surface_alt: 0x202022,
    grid_header: 0x252527,
    floating: 0x2c2c2f,
    input: 0x1b1b1d,
    border: 0x38383b,
    grid_line: 0x2b2b2e,
    text: 0xe2e2e5,
    text_muted: 0x9b9ba2,
    text_faint: 0x66666c,
    keyword: 0x7aa7ff,
    string: 0xf0907c,
    number: 0x8fd19e,
    comment: 0x77777e,
};

const MIDNIGHT: Colors = Colors {
    base: 0x161b26,
    title_bar: 0x1a2030,
    sidebar: 0x141924,
    surface: 0x0f131c,
    surface_alt: 0x131824,
    grid_header: 0x171d2a,
    floating: 0x1d2433,
    input: 0x0f131c,
    border: 0x283041,
    grid_line: 0x1c2331,
    text: 0xdde3ee,
    text_muted: 0x8f9bb0,
    text_faint: 0x5b6679,
    keyword: 0x82aaff,
    string: 0xf78c6c,
    number: 0xc3e88d,
    comment: 0x6b7894,
};

const EMBER: Colors = Colors {
    base: 0x231d1a,
    title_bar: 0x29221e,
    sidebar: 0x201a17,
    surface: 0x1a1512,
    surface_alt: 0x1f1916,
    grid_header: 0x251e1b,
    floating: 0x2c2420,
    input: 0x1a1512,
    border: 0x3a302a,
    grid_line: 0x2a221e,
    text: 0xeee2d8,
    text_muted: 0xab9a8c,
    text_faint: 0x6f625a,
    keyword: 0xff9e64,
    string: 0xe0b16f,
    number: 0xa9d18e,
    comment: 0x857467,
};

const FOREST: Colors = Colors {
    base: 0x1a221e,
    title_bar: 0x1e2722,
    sidebar: 0x18201c,
    surface: 0x131a16,
    surface_alt: 0x17201b,
    grid_header: 0x1c2520,
    floating: 0x222c26,
    input: 0x131a16,
    border: 0x2c3831,
    grid_line: 0x1f2924,
    text: 0xdce8e0,
    text_muted: 0x8fa598,
    text_faint: 0x5c6e63,
    keyword: 0x7fd1a7,
    string: 0xe6b673,
    number: 0x9ccfd8,
    comment: 0x6b8074,
};

const PLUM: Colors = Colors {
    base: 0x221c28,
    title_bar: 0x28212f,
    sidebar: 0x1f1925,
    surface: 0x18131d,
    surface_alt: 0x1d1722,
    grid_header: 0x241d2a,
    floating: 0x2b2332,
    input: 0x18131d,
    border: 0x3a3044,
    grid_line: 0x281f2e,
    text: 0xe9e1f0,
    text_muted: 0xa596b3,
    text_faint: 0x6c5f78,
    keyword: 0xc99bff,
    string: 0xff9ac1,
    number: 0x9fe0c8,
    comment: 0x7e6f8c,
};

const OBSIDIAN: Colors = Colors {
    base: 0x0a0a0a,
    title_bar: 0x0d0d0d,
    sidebar: 0x080808,
    surface: 0x000000,
    surface_alt: 0x0b0b0b,
    grid_header: 0x101010,
    floating: 0x161616,
    input: 0x050505,
    border: 0x262626,
    grid_line: 0x161616,
    text: 0xe6e6e6,
    text_muted: 0x9a9a9a,
    text_faint: 0x5e5e5e,
    keyword: 0x7aa7ff,
    string: 0xf0907c,
    number: 0x8fd19e,
    comment: 0x6e6e6e,
};

/// The colors of a palette.
pub const fn colors(palette: Palette) -> &'static Colors {
    match palette {
        Palette::Classic => &CLASSIC,
        Palette::Paper => &PAPER,
        Palette::Frost => &FROST,
        Palette::Sage => &SAGE,
        Palette::Graphite => &GRAPHITE,
        Palette::Midnight => &MIDNIGHT,
        Palette::Ember => &EMBER,
        Palette::Forest => &FOREST,
        Palette::Plum => &PLUM,
        Palette::Obsidian => &OBSIDIAN,
    }
}

fn hsla(color: u32) -> Hsla {
    rgb(color).into()
}

fn with_alpha(color: Hsla, a: f32) -> Hsla {
    Hsla { a, ..color }
}

/// `a` moved toward `b` by `t` (0 is `a`, 1 is `b`, above 1 goes past `b`), in RGB.
pub fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b) = (Rgba::from(a), Rgba::from(b));
    let lerp = |x: f32, y: f32| (x + (y - x) * t).clamp(0.0, 1.0);
    Hsla::from(Rgba { r: lerp(a.r, b.r), g: lerp(a.g, b.g), b: lerp(a.b, b.b), a: lerp(a.a, b.a) })
}

/// A color as RGBA floats, for a GPU clear or shader constant.
pub fn to_rgba_f32(c: Hsla) -> [f32; 4] {
    let r = Rgba::from(c);
    [r.r, r.g, r.b, r.a]
}

/// A color as 0xRRGGBB, dropping its alpha.
pub fn to_rgb(c: Hsla) -> u32 {
    let c = Rgba::from(c);
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    (b(c.r) << 16) | (b(c.g) << 8) | b(c.b)
}

/// 0xRRGGBB as a color.
pub fn color(rgb_value: u32) -> Hsla {
    hsla(rgb_value)
}

fn pick_font(setting: &Option<String>, default: &str) -> SharedString {
    setting
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map_or_else(|| SharedString::from(default.to_owned()), |f| f.to_owned().into())
}

impl Theme {
    /// Builds the theme. `system_dark` is the system's appearance, used when the theme mode is
    /// System; `custom` is the theme file named in the settings, if it loaded.
    pub fn new(a: &Appearance, system_dark: bool, custom: Option<&ThemeFile>) -> Self {
        let dark = match custom.map(|c| c.base) {
            Some(ThemeBase::Dark) => true,
            Some(ThemeBase::Light) => false,
            None => match a.theme {
                ThemeMode::System => system_dark,
                ThemeMode::Light => false,
                ThemeMode::Dark => true,
            },
        };
        let p = colors(if dark { a.dark_palette } else { a.light_palette });
        let scale = a.ui_scale.clamp(0.75, 1.5);
        let s = |v: f32| px((v * scale).round());
        let accent = custom
            .and_then(|c| c.color("accent"))
            .map_or_else(|| hsla(a.accent), |c| rgba(c).into());
        let accent_rgb = Rgba::from(accent);
        let luminance = 0.2126 * accent_rgb.r + 0.7152 * accent_rgb.g + 0.0722 * accent_rgb.b;
        // The accent washes into the surfaces by the tint setting; the content surface takes
        // less so text keeps its contrast.
        let tint = a.accent_tint.clamp(0.0, 0.3);
        let tinted = |c: u32| mix(hsla(c), accent, tint);
        let surface = mix(hsla(p.surface), accent, tint * 0.4);
        // Border contrast scales how far separators sit from the surface they divide.
        let line = |c: u32| mix(surface, hsla(c), a.border_contrast);
        let overlay = |alpha: f32| -> Hsla {
            if dark {
                rgba(0xffffff00 | (alpha * 255.0) as u32).into()
            } else {
                Hsla::from(Rgba { r: 0.0, g: 0.0, b: 0.0, a: alpha })
            }
        };
        let font_extra = (a.mono_font_size - 12.0).max(0.0) * 1.4;
        let ui_font = pick_font(&a.ui_font, UI_FONT);
        let title_bar = match a.title_bar_style {
            TitleBarStyle::Tinted => {
                mix(tinted(p.title_bar), accent, if dark { 0.2 } else { 0.14 })
            }
            _ => tinted(p.title_bar),
        };
        // A text color from the settings replaces the palette's; secondary and faint text sit
        // between it and the surface as the palette's own do.
        let custom_text = if dark { a.dark_text } else { a.light_text };
        let (text, mut text_muted, mut text_faint) = match custom_text {
            Some(c) => {
                let text = hsla(c);
                (text, mix(text, surface, 0.42), mix(text, surface, 0.68))
            }
            None => (hsla(p.text), hsla(p.text_muted), hsla(p.text_faint)),
        };
        if a.high_contrast {
            text_faint = mix(text_faint, text_muted, 0.6);
            text_muted = mix(text_muted, text, 0.45);
        }
        let radius = a.corner_radius.clamp(0.0, 10.0);
        let mut theme = Self {
            base: tinted(p.base),
            title_bar,
            sidebar: tinted(p.sidebar),
            surface,
            surface_alt: a
                .zebra_color
                .map_or_else(|| mix(hsla(p.surface_alt), accent, tint * 0.6), hsla),
            grid_header: tinted(p.grid_header),
            floating: mix(hsla(p.floating), accent, tint * 0.5),
            input: mix(hsla(p.input), accent, tint * 0.3),
            hover: overlay(if dark { 0.05 } else { 0.045 }),
            selected: with_alpha(accent, if dark { 0.30 } else { 0.16 }),
            selection: with_alpha(accent, if dark { 0.38 } else { 0.22 }),
            selected_row: with_alpha(accent, if dark { 0.13 } else { 0.07 }),
            border: line(p.border),
            border_strong: mix(surface, hsla(p.border), (a.border_contrast * 1.5).min(2.5)),
            grid_line: line(p.grid_line),
            text,
            text_muted,
            text_faint,
            accent,
            accent_hover: Hsla { l: (accent.l - 0.06).max(0.0), ..accent },
            accent_text: if luminance > 0.6 { hsla(0x000000) } else { hsla(0xffffff) },
            accent_soft: with_alpha(accent, 0.16),
            danger: hsla(if dark { 0xff6961 } else { 0xd93025 }),
            warning: hsla(if dark { 0xffb340 } else { 0xb86e00 }),
            success: hsla(if dark { 0x5fd38a } else { 0x1e8e3e }),
            syntax_keyword: hsla(p.keyword),
            syntax_string: hsla(p.string),
            syntax_number: hsla(p.number),
            syntax_comment: hsla(p.comment),
            viewport: surface,
            radius: s(radius),
            radius_small: s((radius * 0.7).max(2.0).min(radius.max(2.0))),
            list_font: pick_font(&a.list_font, &ui_font),
            ui_font,
            mono_font: pick_font(&a.mono_font, MONO_FONT),
            ui_size: s(a.ui_font_size.clamp(11.0, 16.0)),
            small_size: s((a.ui_font_size - 1.5).clamp(10.0, 15.0)),
            mono_size: s(a.mono_font_size.clamp(10.0, 18.0)),
            row_height: s(a.density.row_height() + font_extra),
            list_row: s(a.density.item_height() + (a.ui_font_size - 13.0).max(0.0) * 1.4),
            tab_height: s(30.0),
            bar_height: s(30.0),
            zebra: a.zebra_stripes,
            grid_lines: a.grid_lines,
            tree_counts: a.tree_counts,
            reduced_motion: a.reduced_motion,
            scale,
            title_bar_line: (a.title_bar_style == TitleBarStyle::Line).then_some(accent),
            tab_style: a.tab_style,
            header_style: a.header_style,
            dark,
        };
        if let Some(custom) = custom {
            theme.apply(custom);
        }
        theme.viewport = a.viewport_background.map_or(theme.surface, hsla);
        theme
    }

    /// Replaces the colors a theme file sets.
    fn apply(&mut self, custom: &ThemeFile) {
        for key in COLOR_KEYS {
            let Some(value) = custom.color(key.key) else {
                continue;
            };
            let color: Hsla = rgba(value).into();
            let slot = match key.key {
                "base" => &mut self.base,
                "title_bar" => &mut self.title_bar,
                "sidebar" => &mut self.sidebar,
                "surface" => &mut self.surface,
                "surface_alt" => &mut self.surface_alt,
                "grid_header" => &mut self.grid_header,
                "floating" => &mut self.floating,
                "input" => &mut self.input,
                "hover" => &mut self.hover,
                "selected" => &mut self.selected,
                "selection" => &mut self.selection,
                "border" => &mut self.border,
                "grid_line" => &mut self.grid_line,
                "text" => &mut self.text,
                "text_muted" => &mut self.text_muted,
                "text_faint" => &mut self.text_faint,
                "accent" => {
                    self.accent_hover = Hsla { l: (color.l - 0.06).max(0.0), ..color };
                    self.accent_soft = with_alpha(color, 0.16);
                    &mut self.accent
                }
                "accent_text" => &mut self.accent_text,
                "danger" => &mut self.danger,
                "warning" => &mut self.warning,
                "success" => &mut self.success,
                "syntax_keyword" => &mut self.syntax_keyword,
                "syntax_string" => &mut self.syntax_string,
                "syntax_number" => &mut self.syntax_number,
                "syntax_comment" => &mut self.syntax_comment,
                _ => continue,
            };
            *slot = color;
        }
        if let Some(r) = custom.radius {
            let r = r * self.scale;
            self.radius = px(r.round());
            self.radius_small = px((r * 0.7).max(2.0).min(r.max(2.0)).round());
        }
    }

    /// The current colors as a theme file, for a starting point to edit.
    pub fn to_file(&self, name: &str) -> ThemeFile {
        let hex = |c: Hsla| {
            let r = Rgba::from(c);
            let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
            if r.a >= 0.999 {
                format!("#{:06x}", to_rgb(c))
            } else {
                format!("#{:06x}{:02x}", to_rgb(c), b(r.a))
            }
        };
        let mut f = ThemeFile {
            name: name.to_owned(),
            base: if self.dark { ThemeBase::Dark } else { ThemeBase::Light },
            ..ThemeFile::default()
        };
        for (k, c) in [
            ("base", self.base),
            ("title_bar", self.title_bar),
            ("sidebar", self.sidebar),
            ("surface", self.surface),
            ("surface_alt", self.surface_alt),
            ("grid_header", self.grid_header),
            ("floating", self.floating),
            ("input", self.input),
            ("hover", self.hover),
            ("selected", self.selected),
            ("selection", self.selection),
            ("border", self.border),
            ("grid_line", self.grid_line),
            ("text", self.text),
            ("text_muted", self.text_muted),
            ("text_faint", self.text_faint),
            ("accent", self.accent),
            ("accent_text", self.accent_text),
            ("danger", self.danger),
            ("warning", self.warning),
            ("success", self.success),
            ("syntax_keyword", self.syntax_keyword),
            ("syntax_string", self.syntax_string),
            ("syntax_number", self.syntax_number),
            ("syntax_comment", self.syntax_comment),
        ] {
            f.colors.insert(k.to_owned(), hex(c));
        }
        f
    }

    /// The weight of list column headers.
    pub fn header_weight(&self) -> FontWeight {
        match self.header_style {
            HeaderStyle::Regular => FontWeight::NORMAL,
            HeaderStyle::Bold | HeaderStyle::Caps => FontWeight::SEMIBOLD,
        }
    }

    /// A column header's text in the header style.
    pub fn header_text(&self, name: &'static str) -> SharedString {
        match self.header_style {
            HeaderStyle::Caps => name.to_uppercase().into(),
            _ => SharedString::from(name),
        }
    }

    /// A length in interface pixels, scaled by the zoom setting.
    pub fn s(&self, v: f32) -> Pixels {
        px((v * self.scale).round())
    }
}

pub fn theme(cx: &App) -> &Theme {
    cx.global::<Theme>()
}

pub fn is_dark(appearance: gpui::WindowAppearance) -> bool {
    matches!(appearance, gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_dark_theme(t: &Theme) -> bool {
        Rgba::from(t.base).r < 0.5
    }

    #[test]
    fn default_is_obsidian_dark() {
        let t = Theme::new(&Appearance::default(), false, None);
        assert!(t.dark);
        assert_eq!(to_rgba_f32(t.surface), [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn system_mode_follows_the_system() {
        let a = Appearance { theme: ThemeMode::System, ..Appearance::default() };
        assert!(is_dark_theme(&Theme::new(&a, true, None)));
        assert!(!is_dark_theme(&Theme::new(&a, false, None)));
    }

    #[test]
    fn text_color_follows_the_mode() {
        let a = Appearance {
            light_text: Some(0x203040),
            dark_text: Some(0xF0D8A0),
            ..Appearance::default()
        };
        let dark = Theme::new(&a, false, None);
        assert_eq!(to_rgb(dark.text), 0xF0D8A0);
        let lum = |c: Hsla| Rgba::from(c).r + Rgba::from(c).g + Rgba::from(c).b;
        assert!(lum(dark.text) > lum(dark.text_muted));
        assert!(lum(dark.text_muted) > lum(dark.text_faint));
        let light = Theme::new(&Appearance { theme: ThemeMode::Light, ..a }, false, None);
        assert_eq!(to_rgb(light.text), 0x203040);
    }

    #[test]
    fn custom_theme_overrides_and_round_trips() {
        let custom = ThemeFile::from_toml(
            "base = \"dark\"\nradius = 2\n[colors]\nsurface = \"#102030\"\naccent = \"#ffffff\"\n",
        )
        .unwrap();
        let t = Theme::new(&Appearance::default(), false, Some(&custom));
        assert!(is_dark_theme(&t));
        assert_eq!(to_rgb(t.surface), 0x102030);
        assert_eq!(to_rgb(t.accent_text), 0x000000);
        assert_eq!(t.radius, px(2.0));
        let file = t.to_file("Mine");
        let again = Theme::new(&Appearance::default(), false, Some(&file));
        assert_eq!(to_rgb(again.surface), 0x102030);
        assert_eq!(to_rgb(again.sidebar), to_rgb(t.sidebar));
    }

    #[test]
    fn every_palette_is_on_its_side() {
        let lum = |c: u32| {
            let c = Rgba::from(hsla(c));
            0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
        };
        for p in Palette::LIGHT.into_iter().chain(Palette::DARK) {
            let c = colors(p);
            assert_eq!(lum(c.surface) < 0.5, p.is_dark(), "{p:?}");
            assert!((lum(c.text) - lum(c.surface)).abs() > 0.6, "{p:?}");
        }
    }

    #[test]
    fn tint_and_density() {
        let plain = Theme::new(&Appearance::default(), true, None);
        let a = Appearance { accent_tint: 0.2, ..Appearance::default() };
        let tinted = Theme::new(&a, true, None);
        assert!(Rgba::from(tinted.sidebar).b > Rgba::from(plain.sidebar).b);
        let big = Theme::new(
            &Appearance { density: Density::Comfortable, ui_scale: 1.25, ..Appearance::default() },
            false,
            None,
        );
        assert!(big.row_height > plain.row_height);
    }

    #[test]
    fn viewport_background_overrides() {
        let a = Appearance { viewport_background: Some(0x336699), ..Appearance::default() };
        assert_eq!(to_rgb(Theme::new(&a, true, None).viewport), 0x336699);
    }
}
