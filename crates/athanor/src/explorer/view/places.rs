//! What makes the explorer easy to read: places, favorites and recent folders above the tree,
//! a line under the toolbar that says what the folder on screen is, and marks on files the
//! `mods` folder replaces.

use athanor_rpf::Encryption;
use athanor_theme::Theme;
use gpui::{
    AnyElement, App, ClickEvent, Context, MouseButton, MouseDownEvent, SharedString, div,
    prelude::*, px,
};

use super::{ExplorerView, bit, set_bit};
use crate::explorer::index::{DISK, Index, Kind};
use crate::ui::icons::{Icon, icon};
use crate::ui::widgets::{ButtonStyle, Tooltip, button, thousands};

/// How the mods folder relates to the game, per node.
#[derive(Default)]
pub(super) struct ModMarks {
    pub mods_root: Option<u32>,
    /// Game files (and the folders above them) a file in `mods` replaces.
    pub replaced: Vec<u64>,
    /// Files in `mods` that replace a game file.
    pub replaces: Vec<u64>,
    /// Files in `mods` the game does not have.
    pub added: Vec<u64>,
    pub replaced_count: u32,
    pub added_count: u32,
}

impl ModMarks {
    /// Walks `mods` down to whole files (archives are replaced whole, as the mod loader does)
    /// and looks each up in the game folder.
    pub fn build(ix: &Index) -> Self {
        let n = ix.len();
        let mut m = ModMarks {
            replaced: vec![0; n.div_ceil(64)],
            replaces: vec![0; n.div_ceil(64)],
            added: vec![0; n.div_ceil(64)],
            ..Default::default()
        };
        let Some(root) = ix
            .children(0)
            .iter()
            .copied()
            .find(|&c| ix.node(c).kind == Kind::DiskFolder && ix.lower_name(c) == b"mods")
        else {
            return m;
        };
        m.mods_root = Some(root);
        let mut stack = vec![(root, String::new())];
        while let Some((id, rel)) = stack.pop() {
            for &c in ix.children(id) {
                let node = ix.node(c);
                if node.archive != DISK {
                    continue;
                }
                let name = ix.name(c);
                let path =
                    if rel.is_empty() { name.into_owned() } else { format!("{rel}\\{name}") };
                if node.kind == Kind::DiskFolder {
                    stack.push((c, path));
                    continue;
                }
                match ix.lookup(&path) {
                    Some(g) if !Self::under(ix, g, root) => {
                        set_bit(&mut m.replaces, c as usize, true);
                        m.replaced_count += 1;
                        for a in ix.ancestry(g) {
                            if a != 0 {
                                set_bit(&mut m.replaced, a as usize, true);
                            }
                        }
                    }
                    _ => {
                        set_bit(&mut m.added, c as usize, true);
                        m.added_count += 1;
                    }
                }
            }
        }
        m
    }

    fn under(ix: &Index, id: u32, root: u32) -> bool {
        ix.ancestry(id).contains(&root)
    }
}

/// Places worth a click: (label, path, icon).
const PLACES: &[(&str, &str, Icon)] = &[
    ("Update", "update\\update.rpf", Icon::Archive),
    ("DLC packs", "update\\x64\\dlcpacks", Icon::Collection),
    ("Base DLC", "x64\\dlcpacks", Icon::Collection),
    ("Common", "common.rpf", Icon::Archive),
    ("Levels", "x64\\levels\\gta5", Icon::Map),
];

impl ExplorerView {
    /// The mods counterpart of a game node, or the game node a mods file replaces.
    pub(super) fn counterpart(&self, id: u32) -> Option<u32> {
        let ix = self.index.as_ref()?;
        let root = self.marks.mods_root?;
        let path = ix.path(id);
        if ix.ancestry(id).contains(&root) {
            let rest = path.split_once('\\')?.1;
            ix.lookup(rest)
        } else {
            ix.lookup(&format!("mods\\{path}"))
        }
    }

    /// Whether a node lives under the mods folder.
    pub(super) fn in_mods(&self, id: u32) -> bool {
        let (Some(ix), Some(root)) = (&self.index, self.marks.mods_root) else { return false };
        id == root || ix.ancestry(id).contains(&root)
    }

    /// Remembers the folder on screen among the recent ones.
    pub(super) fn remember(&mut self, path: String, cx: &mut Context<Self>) {
        if path.is_empty() {
            return;
        }
        self.state.update(cx, |s, cx| {
            s.update_quietly(cx, |st| {
                let r = &mut st.explorer.recent;
                r.retain(|p| !p.eq_ignore_ascii_case(&path));
                r.insert(0, path);
                r.truncate(8);
            })
        });
    }

    pub(super) fn is_favorite(&self, path: &str, cx: &App) -> bool {
        self.settings(cx).explorer.favorites.iter().any(|f| f.eq_ignore_ascii_case(path))
    }

    pub(super) fn toggle_favorite(&mut self, id: u32, cx: &mut Context<Self>) {
        let Some(ix) = &self.index else { return };
        let path = ix.path(id);
        let on = !self.is_favorite(&path, cx);
        self.state.update(cx, |s, cx| {
            s.update_settings(cx, |st| {
                let f = &mut st.explorer.favorites;
                f.retain(|p| !p.eq_ignore_ascii_case(&path));
                if on {
                    f.push(path);
                }
            })
        });
        cx.notify();
    }

    fn go_path(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(ix) = &self.index else { return };
        match ix.lookup(path) {
            Some(id) => self.navigate(id, true, cx),
            None => {
                self.edit_note = Some((false, format!("{path} is not in the game folder.")));
                cx.notify();
            }
        }
    }

    fn place_row(
        &self,
        key: (&'static str, usize),
        label: SharedString,
        path: String,
        which: Icon,
        detail: Option<String>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self
            .index
            .as_ref()
            .is_some_and(|ix| !self.searching && ix.path(self.current).eq_ignore_ascii_case(&path));
        let p2 = path.clone();
        div()
            .id(key)
            .h(t.list_row)
            .mx(px(4.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(t.radius_small)
            .text_size(t.ui_size)
            .cursor_pointer()
            .text_color(if on { t.text } else { t.text_muted })
            .when(on, |el| el.bg(t.selected))
            .when(!on, |el| el.hover(|s| s.bg(t.hover).text_color(t.text)))
            .tooltip(move |_, cx| {
                Tooltip::view(if p2.is_empty() { "The game folder".into() } else { p2.clone() }, cx)
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.go_path(&path, cx)))
            .child(icon(which).size(px(13.)).text_color(if on { t.accent } else { t.text_faint }))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .children(detail.map(|d| {
                div().flex_none().text_size(t.small_size).text_color(t.text_faint).child(d)
            }))
            .into_any_element()
    }

    fn section(title: &'static str, t: &Theme) -> gpui::Div {
        div()
            .px(px(12.))
            .pt(px(8.))
            .pb(px(3.))
            .text_size(t.small_size)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(t.text_faint)
            .child(t.header_text(title))
    }

    /// Places, favorites and recent folders.
    pub(super) fn places(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ix = self.index.clone()?;
        let e = self.settings(cx).explorer.clone();
        if !e.show_places {
            return None;
        }
        let mut col =
            div().flex_none().flex().flex_col().pb(px(6.)).border_b_1().border_color(t.border);
        col = col.child(Self::section("PLACES", t));
        col = col.child(self.place_row(
            ("place", 0),
            "Game folder".into(),
            String::new(),
            Icon::Folder,
            None,
            t,
            cx,
        ));
        if let Some(root) = self.marks.mods_root {
            let n = self.marks.replaced_count + self.marks.added_count;
            col = col.child(self.place_row(
                ("place", 1),
                "Mods folder".into(),
                ix.path(root),
                Icon::Package,
                (n > 0).then(|| thousands(n as u64)),
                t,
                cx,
            ));
        }
        for (i, (label, path, which)) in PLACES.iter().enumerate() {
            if ix.lookup(path).is_some() {
                col = col.child(self.place_row(
                    ("place", i + 2),
                    (*label).into(),
                    (*path).into(),
                    *which,
                    None,
                    t,
                    cx,
                ));
            }
        }
        col = col.child(Self::section("FAVORITES", t));
        if e.favorites.is_empty() {
            col = col.child(
                div()
                    .px(px(12.))
                    .py(px(2.))
                    .text_size(t.small_size)
                    .text_color(t.text_faint)
                    .child("Right-click a folder, Add to favorites."),
            );
        }
        for (i, f) in e.favorites.iter().enumerate() {
            let name = f.rsplit('\\').next().unwrap_or(f).to_owned();
            let path = f.clone();
            col = col.child(
                div()
                    .id(("fav-wrap", i))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.update_settings(cx, |st| {
                                    st.explorer.favorites.retain(|p| !p.eq_ignore_ascii_case(&path))
                                })
                            });
                            cx.notify();
                        }),
                    )
                    .child(self.place_row(
                        ("fav", i),
                        name.into(),
                        f.clone(),
                        Icon::Star,
                        None,
                        t,
                        cx,
                    )),
            );
        }
        let recent: Vec<&String> = e
            .recent
            .iter()
            .filter(|r| !e.favorites.iter().any(|f| f.eq_ignore_ascii_case(r)))
            .take(5)
            .collect();
        if !recent.is_empty() {
            col = col.child(Self::section("RECENT", t));
            for (i, r) in recent.into_iter().enumerate() {
                let name = r.rsplit('\\').next().unwrap_or(r).to_owned();
                col = col.child(self.place_row(
                    ("recent", i),
                    name.into(),
                    r.clone(),
                    Icon::History,
                    None,
                    t,
                    cx,
                ));
            }
        }
        col = col.child(Self::section("FOLDERS", t));
        Some(col.into_any_element())
    }

    /// A tag after a name in the list: how the mods folder touches the file.
    pub(super) fn mod_tag(&self, id: u32, t: &Theme, cx: &App) -> Option<AnyElement> {
        if !self.settings(cx).explorer.mod_markers || self.marks.mods_root.is_none() {
            return None;
        }
        let i = id as usize;
        let (label, color, tip) = if bit(&self.marks.replaces, i) {
            ("REPLACES", t.accent, "The game loads this instead of its own file")
        } else if bit(&self.marks.added, i) {
            ("NEW", t.success, "A file the game does not have")
        } else if bit(&self.marks.replaced, i) {
            let file = self.index.as_ref().is_some_and(|ix| {
                !ix.node(id).kind.is_container() || ix.node(id).kind == Kind::Archive
            });
            if file {
                ("MODDED", t.warning, "The mods folder holds a copy that the game loads instead")
            } else {
                ("HAS MODS", t.warning, "Something inside is replaced by the mods folder")
            }
        } else {
            return None;
        };
        Some(
            div()
                .id(("modtag", id as usize))
                .flex_none()
                .px(px(5.))
                .rounded(px(3.))
                .border_1()
                .border_color(color.alpha(0.5))
                .bg(color.alpha(0.12))
                .text_size(t.small_size)
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(color)
                .child(label)
                .tooltip(move |_, cx| Tooltip::view(tip, cx))
                .into_any_element(),
        )
    }

    /// The line under the toolbar: what the folder on screen is and what can be done in it.
    pub(super) fn location_line(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ix = self.index.clone()?;
        if !self.settings(cx).explorer.show_location || self.searching {
            return None;
        }
        let id = self.current;
        let chain = ix.ancestry(id);
        let in_mods = self.marks.mods_root.is_some_and(|r| chain.contains(&r));
        let archive = chain.iter().rev().copied().find(|&a| ix.node(a).kind == Kind::Archive);
        let mut facts: Vec<String> = Vec::new();
        let (what, which, tint) = match (id, archive, in_mods) {
            (0, _, _) => ("Game folder", Icon::Folder, t.text_muted),
            (_, _, true) if Some(id) == self.marks.mods_root => {
                ("Mods folder", Icon::Package, t.accent)
            }
            (_, Some(_), true) => ("Mods copy of an archive", Icon::Package, t.accent),
            (_, None, true) => ("Mods folder", Icon::Package, t.accent),
            (_, Some(_), false) => ("Game archive", Icon::Archive, t.text_muted),
            (_, None, false) => ("Game folder", Icon::Folder, t.text_muted),
        };
        if let Some(a) = archive {
            if let Some(x) = ix.opened_archive(a) {
                facts.push(
                    match x.encryption() {
                        Encryption::Ng => "NG encrypted",
                        Encryption::Aes => "AES encrypted",
                        Encryption::Open => "OPEN (editable by mod loaders)",
                        Encryption::None => "not encrypted",
                    }
                    .into(),
                );
            }
            facts.push(format!("{} entries inside", thousands(ix.descendants(a))));
        } else {
            facts.push(format!("{} items", thousands(ix.node(id).count as u64)));
        }
        if self.edit_mode {
            facts.push(if in_mods {
                "edits go to this copy".into()
            } else {
                "edit mode on".into()
            });
        } else {
            facts.push("read-only".into());
        }
        let twin = self.counterpart(archive.unwrap_or(id)).filter(|_| id != 0);
        let mut line = div()
            .flex_none()
            .h(t.s(28.))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(8.))
            .bg(t.sidebar)
            .border_b_1()
            .border_color(t.border)
            .text_size(t.small_size)
            .child(icon(which).size(px(13.)).text_color(tint))
            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text).child(what))
            .child(div().min_w_0().truncate().text_color(t.text_faint).child(facts.join(" · ")));
        line = line.child(div().flex_1());
        if let Some(other) = twin {
            let (label, tip) = if in_mods {
                ("Open the game's original", "The game file this copy replaces")
            } else {
                ("Open the mods copy", "The game loads the copy in the mods folder instead of this")
            };
            if !in_mods {
                line = line.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_color(t.warning)
                        .child(icon(Icon::Warning).size(px(12.)).text_color(t.warning))
                        .child("Replaced by the mods folder"),
                );
            }
            line = line.child(
                button("ex-twin", label, ButtonStyle::Ghost, t)
                    .tooltip(move |_, cx| Tooltip::view(tip, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // Keep the same folder inside the archive when it is there too.
                        let target = this.index.as_ref().and_then(|ix| {
                            let here = ix.path(this.current);
                            let there = if in_mods {
                                here.split_once('\\').map(|(_, r)| r.to_owned())
                            } else {
                                Some(format!("mods\\{here}"))
                            };
                            there.and_then(|p| ix.lookup(&p))
                        });
                        this.navigate(target.unwrap_or(other), true, cx);
                    })),
            );
        }
        let fav = self.is_favorite(&ix.path(id), cx);
        if id != 0 {
            line = line.child(
                div()
                    .id("ex-fav")
                    .flex_none()
                    .p(px(3.))
                    .rounded(t.radius_small)
                    .cursor_pointer()
                    .hover(|s| s.bg(t.hover))
                    .child(icon(Icon::Star).size(px(13.)).text_color(if fav {
                        t.warning
                    } else {
                        t.text_faint
                    }))
                    .tooltip(move |_, cx| {
                        Tooltip::view(
                            if fav { "Remove from favorites" } else { "Add to favorites" },
                            cx,
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_favorite(id, cx))),
            );
        }
        Some(line.into_any_element())
    }
}
