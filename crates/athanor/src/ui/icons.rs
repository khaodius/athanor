//! Interface icons: 16px stroked outlines compiled into the binary and drawn by GPUI's SVG
//! renderer in the current text color.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString, Styled, Svg, svg};

macro_rules! icons {
    ($($v:ident => $file:literal),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Icon {
            Logo,
            $($v),+
        }

        impl Icon {
            const ALL: &'static [Icon] = &[Icon::Logo, $(Icon::$v),+];

            const fn name(self) -> &'static str {
                match self {
                    Self::Logo => "logo",
                    $(Self::$v => $file),+
                }
            }

            const fn document(self) -> &'static [u8] {
                match self {
                    Self::Logo => include_bytes!("../../../../assets/icons/athanor-glyph.svg"),
                    $(Self::$v => include_bytes!(concat!("../../../../assets/ui-icons/", $file, ".svg"))),+
                }
            }
        }
    };
}

icons! {
    Archive => "archive",
    ArrowDown => "arrow-down",
    ArrowLeft => "arrow-left",
    ArrowRight => "arrow-right",
    ArrowUp => "arrow-up",
    Box => "box",
    Check => "check",
    ChevronDown => "chevron-down",
    ChevronLeft => "chevron-left",
    ChevronRight => "chevron-right",
    Clipboard => "clipboard",
    Close => "close",
    Code => "code",
    Collection => "collection",
    Columns => "columns",
    Copy => "copy",
    Cube => "cube",
    Database => "database",
    Dock => "dock",
    Download => "download",
    Export => "export",
    Eyedropper => "eyedropper",
    File => "file",
    FilePlus => "file-plus",
    FileText => "file-text",
    Filter => "filter",
    Folder => "folder",
    Globe => "globe",
    Grid => "grid",
    Hex => "hex",
    History => "history",
    Info => "info",
    Key => "key",
    Magnet => "magnet",
    Map => "map",
    Maximize => "maximize",
    Minimize => "minimize",
    More => "more",
    Move => "move",
    Package => "package",
    Pin => "pin",
    Plug => "plug",
    Pencil => "pencil",
    Play => "play",
    Plus => "plus",
    Pointer => "pointer",
    PopOut => "pop-out",
    Redo => "redo",
    Refresh => "refresh",
    Restore => "restore",
    Rotate => "rotate",
    Save => "save",
    SaveAll => "save-all",
    Scale => "scale",
    Search => "search",
    Settings => "settings",
    SidebarLeft => "sidebar-left",
    SidebarRight => "sidebar-right",
    Star => "star",
    Stop => "stop",
    Table => "table",
    Terminal => "terminal",
    Trash => "trash",
    Undo => "undo",
    View => "view",
    Volume => "volume",
    Warning => "warning",
}

impl Icon {
    fn path(self) -> SharedString {
        format!("ui-icons/{}.svg", self.name()).into()
    }
}

/// GPUI paints an svg only in a text color set on the svg itself; it does not inherit one from
/// its parent. Every caller sets `text_color` on the returned element.
pub fn icon(i: Icon) -> Svg {
    svg().path(i.path()).flex_none()
}

/// Serves the compiled-in icons to GPUI.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let Some(name) = path.strip_prefix("ui-icons/").and_then(|p| p.strip_suffix(".svg")) else {
            return Ok(None);
        };
        Ok(Icon::ALL.iter().find(|i| i.name() == name).map(|i| Cow::Borrowed(i.document())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(if path.is_empty() || path.starts_with("ui-icons") {
            Icon::ALL.iter().map(|i| i.path()).collect()
        } else {
            Vec::new()
        })
    }
}
