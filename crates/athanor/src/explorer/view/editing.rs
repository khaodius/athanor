//! Edit mode in the explorer view: the commands, their confirmations, the work off the main
//! thread, and the index built again after each change.

use std::sync::Arc;
use std::time::Instant;

use athanor_rpf::Encryption;
use athanor_theme::Theme;
use gpui::{
    AnyElement, App, AppContext, Context, ExternalPaths, Focusable, PathPromptOptions, PromptLevel,
    Window, div, prelude::*, px,
};

use super::{ExplorerView, Status, bit, set_bit};
use crate::explorer::edit::{self, Commit, Op, Prepared, Target};
use crate::explorer::index::{Index, Kind, Progress};
use crate::ui::icons::{Icon, icon};
use crate::ui::text_input::InputEvent;
use crate::ui::widgets::{ButtonStyle, MenuItem, button, field, icon_button};

/// A change being made.
pub(super) struct Editing {
    pub what: String,
    pub started: Instant,
}

/// What the name field is asking for.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum NameAsk {
    Rename(String),
    NewFolder,
    NewArchive,
}

/// An edit, before its confirmations.
struct Plan {
    /// The container the edit happens in, or the archive it packs.
    id: u32,
    target: Target,
    op: Op,
    delete: Option<(String, String)>,
    /// Names to select after.
    select: Vec<String>,
}

/// The confirmations an edit needs before it runs.
struct Asks {
    delete: Option<(String, String)>,
    /// Archives on the way that are NG encrypted and become OPEN.
    ng: Vec<String>,
    /// The edit is in the game folder and has not been confirmed this session.
    game: bool,
    /// The disk archive and where its copy goes, when it can be copied to `mods` instead.
    copy: Option<(Target, std::path::PathBuf, String)>,
}

impl ExplorerView {
    /// Why an edit cannot run now, if it cannot.
    fn edit_blocker(&self) -> Option<&'static str> {
        if !self.edit_mode {
            Some("Turn on edit mode first.")
        } else if self.editing.is_some() {
            Some("Wait for the change being made to finish.")
        } else if self.extracting.is_some() {
            Some("Wait for the extract to finish.")
        } else if !matches!(self.status, Status::Ready) || self.index.is_none() {
            Some("The game is not indexed yet.")
        } else if self.searching {
            Some("Edits work on a folder, not on search results. Clear the search first.")
        } else {
            None
        }
    }

    pub(super) fn can_edit(&self) -> bool {
        self.edit_blocker().is_none()
    }

    fn note(&mut self, ok: bool, text: impl Into<String>, cx: &mut Context<Self>) {
        self.edit_note = Some((ok, text.into()));
        cx.notify();
    }

    /// Checks that an edit can run, saying why not when it cannot.
    pub(super) fn check_edit(&mut self, cx: &mut Context<Self>) -> bool {
        match self.edit_blocker() {
            Some(why) => {
                self.note(false, why, cx);
                false
            }
            None => true,
        }
    }

    /// The node's ancestors below the game folder as names and kinds, the node last.
    fn chain_of(ix: &Index, id: u32) -> Vec<(String, Kind)> {
        ix.ancestry(id)
            .into_iter()
            .skip(1)
            .map(|a| (ix.name(a).into_owned(), ix.node(a).kind))
            .collect()
    }

    /// NG encrypted archives among the node's ancestors, the node included.
    fn ng_archives(ix: &Index, id: u32) -> Vec<String> {
        ix.ancestry(id)
            .into_iter()
            .filter(|&a| ix.opened_archive(a).is_some_and(|x| x.encryption() == Encryption::Ng))
            .map(|a| ix.name(a).into_owned())
            .collect()
    }

    /// The outermost archive on disk holding `id` (or being it), for a copy to `mods`.
    fn disk_archive_of(ix: &Index, id: u32) -> Option<u32> {
        ix.ancestry(id).into_iter().find(|&a| {
            let n = ix.node(a);
            n.kind == Kind::Archive && n.archive == crate::explorer::index::DISK
        })
    }

    pub(super) fn toggle_edit_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_mode {
            self.edit_mode = false;
            self.name_ask = None;
            cx.notify();
            return;
        }
        let rx = window.prompt(
            PromptLevel::Warning,
            "Turn on edit mode?",
            Some(
                "In edit mode every change is written to the archive straight away, and cannot \
                 be undone. Keep a copy of anything you edit.",
            ),
            &["Turn on edit mode", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if rx.await.ok() == Some(0) {
                let _ = this.update(cx, |this, cx| {
                    this.edit_mode = true;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn set_edit_mode_at_start(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.update_settings(cx, |st| {
                st.explorer.edit_mode_at_start = !st.explorer.edit_mode_at_start
            })
        });
    }

    /// Runs `op` in the folder on screen.
    pub(super) fn run_op(&mut self, op: Op, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_edit(cx) {
            return;
        }
        let Some(ix) = self.index.clone() else { return };
        let id = self.current;
        let Some(target) = edit::locate(&ix.root_path, &Self::chain_of(&ix, id)) else {
            self.note(false, "Nothing can be changed in an archive that did not open.", cx);
            return;
        };
        let delete = match &op {
            Op::Delete(names) => Some(delete_question(&ix, &self.selected_nodes(), names)),
            _ => None,
        };
        let select = edit::names_after(&op);
        self.confirm_and_run(&ix, Plan { id, target, op, delete, select }, window, cx);
    }

    fn confirm_and_run(
        &mut self,
        ix: &Arc<Index>,
        plan: Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Plan { id, target, op, delete, select } = plan;
        let ng = if target.archive_file().is_some() { Self::ng_archives(ix, id) } else { vec![] };
        let game = !edit::in_mods(&ix.path(id)) && !self.game_edits_ok;
        let copy = self.copy_to_mods_plan(ix, id, cx);
        let asks = Asks { delete, ng, game, copy };
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Some((msg, detail)) = &asks.delete {
                let rx = cx.prompt(PromptLevel::Warning, msg, Some(detail), &["Delete", "Cancel"]);
                if rx.await.ok() != Some(0) {
                    return;
                }
            }
            if !asks.ng.is_empty() {
                let detail = format!(
                    "{} {} NG encrypted. Editing writes {} with OPEN encryption, which the game \
                     reads only with a mod loader such as OpenRPF.asi or OpenIV.asi.",
                    asks.ng.join(", "),
                    if asks.ng.len() == 1 { "is" } else { "are" },
                    if asks.ng.len() == 1 { "it" } else { "them" }
                );
                let rx = cx.prompt(
                    PromptLevel::Warning,
                    "Change the encryption to OPEN?",
                    Some(&detail),
                    &["Change to OPEN", "Cancel"],
                );
                if rx.await.ok() != Some(0) {
                    return;
                }
            }
            if asks.game {
                let mut answers = vec!["Edit the game files"];
                if asks.copy.is_some() {
                    answers.push("Copy to the mods folder");
                }
                answers.push("Cancel");
                let rx = cx.prompt(
                    PromptLevel::Warning,
                    "This is in the game folder",
                    Some(
                        "Changing the game's own files can stop it from starting, and only a \
                         repair of the install puts them back. Copy the archive to the mods \
                         folder and edit the copy instead.",
                    ),
                    &answers,
                );
                match rx.await.ok() {
                    Some(0) => {
                        let _ = this.update(cx, |this, _| this.game_edits_ok = true);
                    }
                    Some(1) if asks.copy.is_some() => {
                        if let Some((target, to, nav)) = asks.copy {
                            let _ = this.update(cx, |this, cx| {
                                this.start_edit(
                                    target,
                                    Op::CopyToMods { to },
                                    Vec::new(),
                                    Some(nav),
                                    cx,
                                )
                            });
                        }
                        return;
                    }
                    _ => return,
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.can_edit() {
                    this.start_edit(target, op, select, None, cx);
                }
            });
        });
        task.detach();
    }

    /// The copy of the archive on screen to `mods`: where it is, where it goes and the folder
    /// to show after. `None` when the folder is not in an archive in the game folder, or the
    /// explorer does not show `mods`.
    fn copy_to_mods_plan(
        &self,
        ix: &Index,
        id: u32,
        cx: &App,
    ) -> Option<(Target, std::path::PathBuf, String)> {
        if !self.settings(cx).game.mods {
            return None;
        }
        let a = Self::disk_archive_of(ix, id)?;
        let rel = ix.path(a);
        if edit::in_mods(&rel) {
            return None;
        }
        let target = edit::locate(&ix.root_path, &Self::chain_of(ix, a))?;
        let to = ix.root_path.join(edit::mods_path(&rel));
        Some((target, to, edit::mods_path(&ix.path(id))))
    }

    pub(super) fn copy_to_mods(&mut self, cx: &mut Context<Self>) {
        if !self.check_edit(cx) {
            return;
        }
        let Some(ix) = self.index.clone() else { return };
        match self.copy_to_mods_plan(&ix, self.current, cx) {
            Some((target, to, nav)) => {
                self.start_edit(target, Op::CopyToMods { to }, Vec::new(), Some(nav), cx)
            }
            None if !self.settings(cx).game.mods => self.note(
                false,
                "Turn on mods in Settings, Game, so the explorer shows the mods folder.",
                cx,
            ),
            None => self.note(false, "Open a folder inside an archive in the game folder.", cx),
        }
    }

    pub(super) fn import(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_edit(cx) {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !folders,
            directories: folders,
            multiple: true,
            prompt: Some("Import".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            if paths.is_empty() {
                return;
            }
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| this.run_op(Op::Import(paths), window, cx))
            });
        })
        .detach();
    }

    /// Imports files dropped on the list.
    pub(super) fn drop_paths(
        &mut self,
        p: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if p.paths().is_empty() {
            return;
        }
        self.run_op(Op::Import(p.paths().to_vec()), window, cx);
    }

    pub(super) fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_edit(cx) {
            return;
        }
        let Some(ix) = self.index.clone() else { return };
        let names: Vec<String> =
            self.selected_nodes().iter().map(|&id| ix.name(id).into_owned()).collect();
        if names.is_empty() {
            self.note(false, "Select what to delete.", cx);
            return;
        }
        self.delete_cursor = self.cursor;
        self.run_op(Op::Delete(names), window, cx);
    }

    /// The one item selected, or the item under the cursor.
    fn single(&self) -> Option<u32> {
        let picked = self.selected_nodes();
        match picked.len() {
            1 => Some(picked[0]),
            0 => self.cursor.and_then(|c| self.rows.get(c).copied()),
            _ => None,
        }
    }

    pub(super) fn ask_name(&mut self, ask: NameAsk, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_edit(cx) {
            return;
        }
        let text = match &ask {
            NameAsk::Rename(n) => n.clone(),
            NameAsk::NewFolder => "folder".into(),
            NameAsk::NewArchive => "new.rpf".into(),
        };
        if self.name_sub.is_none() {
            self.name_sub = Some(cx.subscribe_in(
                &self.name_input,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::Submit => this.submit_name(window, cx),
                    InputEvent::Cancel => this.cancel_name(window, cx),
                    InputEvent::Changed => {
                        if this.name_error.take().is_some() {
                            cx.notify();
                        }
                    }
                },
            ));
        }
        self.name_input.update(cx, |i, cx| {
            i.set_text(text.clone(), cx);
            i.select_everything(cx);
        });
        self.name_error = None;
        self.name_ask = Some(ask);
        let h = self.name_input.read(cx).focus_handle(cx);
        window.focus(&h, cx);
        cx.notify();
    }

    pub(super) fn rename_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_edit(cx) {
            return;
        }
        let Some(ix) = self.index.clone() else { return };
        match self.single() {
            Some(id) => self.ask_name(NameAsk::Rename(ix.name(id).into_owned()), window, cx),
            None => self.note(false, "Select one item to rename.", cx),
        }
    }

    fn cancel_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.name_ask = None;
        self.name_error = None;
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    pub(super) fn submit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ask) = self.name_ask.clone() else { return };
        let text = self.name_input.read(cx).text().to_owned();
        let checked = match &ask {
            NameAsk::NewFolder => edit::check_folder_path(&text).map(|p| p.join("\\")),
            NameAsk::NewArchive => edit::archive_name(&text),
            NameAsk::Rename(_) => edit::check_name(&text).map(str::to_owned),
        };
        let name = match checked {
            Ok(n) => n,
            Err(e) => {
                self.name_error = Some(e);
                cx.notify();
                return;
            }
        };
        let op = match ask {
            NameAsk::Rename(from) if from == name => {
                self.cancel_name(window, cx);
                return;
            }
            NameAsk::Rename(from) => Op::Rename { from, to: name },
            NameAsk::NewFolder => Op::NewFolder(name),
            NameAsk::NewArchive => Op::NewArchive(name),
        };
        self.cancel_name(window, cx);
        self.run_op(op, window, cx);
    }

    /// Defragments the archive selected, or the one the folder on screen is in.
    pub(super) fn defragment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_edit(cx) {
            return;
        }
        let Some(ix) = self.index.clone() else { return };
        let picked = self.single().filter(|&id| ix.node(id).kind == Kind::Archive);
        let id = picked.or_else(|| {
            ix.ancestry(self.current).into_iter().rev().find(|&a| ix.node(a).kind == Kind::Archive)
        });
        let Some(id) = id else {
            self.note(false, "Select an archive to defragment.", cx);
            return;
        };
        let Some(target) = edit::locate(&ix.root_path, &Self::chain_of(&ix, id)) else {
            self.note(false, "That archive did not open.", cx);
            return;
        };
        let select = vec![ix.name(id).into_owned()];
        let plan = Plan { id, target, op: Op::Defragment, delete: None, select };
        self.confirm_and_run(&ix, plan, window, cx);
    }

    /// Reads and writes the change off the main thread, then swaps it in.
    fn start_edit(
        &mut self,
        target: Target,
        op: Op,
        select: Vec<String>,
        navigate: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.index.clone() else { return };
        let keys = ix.keys.clone();
        drop(ix);
        let what = match &op {
            Op::Import(p) => {
                format!("Importing {} item{}", p.len(), if p.len() == 1 { "" } else { "s" })
            }
            Op::NewFolder(_) => "Making the folder".into(),
            Op::NewArchive(_) => "Making the archive".into(),
            Op::Delete(_) => "Deleting".into(),
            Op::Rename { .. } => "Renaming".into(),
            Op::Defragment => "Defragmenting".into(),
            Op::CopyToMods { .. } => "Copying to the mods folder".into(),
        };
        self.editing = Some(Editing { what, started: Instant::now() });
        self.edit_note = None;
        self.start_ticking(cx);
        let job = cx.background_spawn(async move { edit::prepare(&target, &op, keys.as_deref()) });
        self.edit_task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| match r {
                Ok(p) => this.commit(p, select, navigate, cx),
                Err(e) => {
                    this.editing = None;
                    this.note(false, e, cx);
                }
            });
        }));
        cx.notify();
    }

    /// Lets go of the index, makes the change on disk and indexes the game again.
    fn commit(
        &mut self,
        p: Prepared,
        select: Vec<String>,
        navigate: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.index.take() else {
            p.commit.discard();
            self.editing = None;
            return;
        };
        let expanded: Vec<String> = self
            .tree_rows
            .iter()
            .filter(|r| r.0 != 0 && bit(&self.expanded, r.0 as usize))
            .map(|r| ix.path(r.0))
            .collect();
        self.pending_path = Some(navigate.clone().unwrap_or_else(|| ix.path(self.current)));
        let keys = ix.keys.clone();
        let root = ix.root_path.clone();
        drop(ix);
        // Everything else that holds the index lets go of it, so the files are unmapped.
        self.search_task = None;
        self.preview.update(cx, |p, cx| p.clear(cx));
        self.rows.clear();
        self.tree_rows.clear();
        self.selected.clear();
        self.selected_count = 0;
        let mods = self.settings(cx).game.mods;
        let keys_line = self.state.read(cx).keys_status.clone().unwrap_or_default();
        let progress = Arc::new(Progress::default());
        self.status = Status::Building { progress: progress.clone(), started: Instant::now() };
        let Prepared { commit, summary } = p;
        let job = cx.background_spawn(async move {
            let r = Commit::apply(commit);
            let ix = Index::build(&root, keys, mods, &progress);
            (r, ix)
        });
        let deleted_at = self.delete_cursor.take();
        self.edit_task = Some(cx.spawn(async move |this, cx| {
            let (r, ix) = job.await;
            let _ = this.update(cx, |this, cx| {
                this.editing = None;
                this.finish_build(Ok((ix, keys_line)), cx);
                if let Some(ix) = this.index.clone() {
                    for p in &expanded {
                        if let Some(id) = ix.lookup(p) {
                            set_bit(&mut this.expanded, id as usize, true);
                        }
                    }
                    this.rebuild_tree(cx);
                }
                match r {
                    Ok(()) => {
                        if !select.is_empty() {
                            this.select_names(&select, cx);
                        } else if let Some(c) = deleted_at
                            && !this.rows.is_empty()
                        {
                            this.select_only(c.min(this.rows.len() - 1), cx);
                        }
                        this.note(true, summary, cx);
                    }
                    Err(e) => this.note(false, e, cx),
                }
            });
        }));
        cx.notify();
    }

    /// Selects the rows with these names, ignoring case.
    fn select_names(&mut self, names: &[String], cx: &mut Context<Self>) {
        let Some(ix) = self.index.clone() else { return };
        let hits: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|&(_, &r)| {
                names.iter().any(|n| n.as_bytes().eq_ignore_ascii_case(ix.lower_name(r)))
            })
            .map(|(i, _)| i)
            .collect();
        let Some(&first) = hits.first() else { return };
        self.select_only(first, cx);
        for &i in &hits[1..] {
            set_bit(&mut self.selected, i, true);
            self.selected_count += 1;
        }
        cx.notify();
    }

    /// The edit commands, for the Edit menu and the list's context menu.
    pub(super) fn edit_items(&self, context: bool, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let w = cx.entity().downgrade();
        let win = |f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let w = w.clone();
            move |window: &mut Window, cx: &mut App| {
                w.update(cx, |this, cx| f(this, window, cx)).ok();
            }
        };
        let plain = |f: fn(&mut Self, &mut Context<Self>)| {
            let w = w.clone();
            move |_: &mut Window, cx: &mut App| {
                w.update(cx, f).ok();
            }
        };
        let on = self.can_edit();
        let enabled = |m: MenuItem| MenuItem { enabled: on, ..m };
        let any = self.selected_count > 0;
        let one = self.single().is_some();
        let keys = &self.settings(cx).keybinds;
        let key = |a: &str| keys.get(a).and_then(|k| k.split_whitespace().next()).map(key_label);
        let mut items = Vec::new();
        if !context {
            items.push(
                MenuItem::new(
                    "Edit mode",
                    win(|this, window, cx| this.toggle_edit_mode(window, cx)),
                )
                .checked(self.edit_mode),
            );
            items.push(MenuItem::separator());
        }
        items.push(enabled(MenuItem::new(
            "Import files…",
            win(|this, window, cx| this.import(false, window, cx)),
        )));
        items.push(enabled(MenuItem::new(
            "Import a folder…",
            win(|this, window, cx| this.import(true, window, cx)),
        )));
        items.push(enabled(MenuItem::new(
            "Import XML…",
            win(|this, window, cx| this.import_xml(window, cx)),
        )));
        items.push(MenuItem::separator());
        items.push(enabled(MenuItem::new(
            "New folder…",
            win(|this, window, cx| this.ask_name(NameAsk::NewFolder, window, cx)),
        )));
        items.push(enabled(MenuItem::new(
            "New RPF archive…",
            win(|this, window, cx| this.ask_name(NameAsk::NewArchive, window, cx)),
        )));
        items.push(MenuItem::separator());
        let mut rename = enabled(MenuItem::new(
            "Rename…",
            win(|this, window, cx| this.rename_selected(window, cx)),
        ));
        rename.enabled &= one;
        if let Some(k) = key("explorer-rename") {
            rename = rename.detail(k);
        }
        items.push(rename);
        let mut delete = enabled(MenuItem::new(
            "Delete",
            win(|this, window, cx| this.delete_selected(window, cx)),
        ));
        delete.enabled &= any;
        delete.danger = true;
        if let Some(k) = key("explorer-delete") {
            delete = delete.detail(k);
        }
        items.push(delete);
        items.push(MenuItem::separator());
        items.push(enabled(MenuItem::new(
            "Defragment archive",
            win(|this, window, cx| this.defragment(window, cx)),
        )));
        if !context {
            items.push(enabled(MenuItem::new(
                "Copy archive to the mods folder",
                plain(|this, cx| this.copy_to_mods(cx)),
            )));
            items.push(MenuItem::separator());
            items.push(
                MenuItem::new(
                    "Start in edit mode",
                    plain(|this, cx| this.set_edit_mode_at_start(cx)),
                )
                .checked(self.settings(cx).explorer.edit_mode_at_start),
            );
        }
        items
    }

    /// The strip under the toolbar while in edit mode: a warning in the game folder, and the
    /// name field when one is asked for.
    pub(super) fn edit_strips(
        &self,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if !self.edit_mode {
            return out;
        }
        let in_mods = self.index.as_ref().is_some_and(|ix| edit::in_mods(&ix.path(self.current)));
        let can_copy = !in_mods
            && self
                .index
                .as_ref()
                .is_some_and(|ix| Self::disk_archive_of(ix, self.current).is_some());
        let tint = t.warning.alpha(if in_mods { 0.08 } else { 0.16 });
        out.push(
            div()
                .flex_none()
                .min_h(t.s(30.))
                .px(px(12.))
                .py(px(4.))
                .flex()
                .items_center()
                .gap(px(10.))
                .bg(tint)
                .border_b_1()
                .border_color(t.warning.alpha(0.5))
                .text_size(t.small_size)
                .child(icon(Icon::Pencil).size(px(13.)).text_color(t.warning))
                .child(div().flex_1().min_w_0().text_color(t.text).child(if in_mods {
                    "Edit mode: changes are written to the archives as you make them."
                } else if self.searching {
                    "Edit mode: clear the search to edit a folder."
                } else {
                    "Edit mode, in the game folder: changes go straight into the game's files. \
                     Edit copies in the mods folder instead."
                }))
                .when(can_copy, |el| {
                    el.child(
                        button("ex-copy-mods", "Copy to mods folder", ButtonStyle::Secondary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.copy_to_mods(cx))),
                    )
                })
                .child(
                    button("ex-edit-off", "Leave edit mode", ButtonStyle::Ghost, t).on_click(
                        cx.listener(|this, _, window, cx| this.toggle_edit_mode(window, cx)),
                    ),
                )
                .into_any_element(),
        );
        if let Some(ask) = &self.name_ask {
            let label = match ask {
                NameAsk::Rename(n) => format!("Rename {n} to"),
                NameAsk::NewFolder => "New folder".into(),
                NameAsk::NewArchive => "New RPF archive".into(),
            };
            out.push(
                div()
                    .flex_none()
                    .h(t.s(40.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .bg(t.sidebar)
                    .border_b_1()
                    .border_color(t.border)
                    .text_size(t.ui_size)
                    .child(div().flex_none().text_color(t.text_muted).child(label))
                    .child(div().w(px(320.)).flex_none().child(field(
                        &self.name_input,
                        t,
                        window,
                        cx,
                    )))
                    .children(self.name_error.clone().map(|e| {
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(t.small_size)
                            .text_color(t.danger)
                            .child(e)
                    }))
                    .child(div().flex_1())
                    .child(
                        button("ex-name-ok", "OK", ButtonStyle::Primary, t).on_click(
                            cx.listener(|this, _, window, cx| this.submit_name(window, cx)),
                        ),
                    )
                    .child(
                        button("ex-name-cancel", "Cancel", ButtonStyle::Ghost, t).on_click(
                            cx.listener(|this, _, window, cx| this.cancel_name(window, cx)),
                        ),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    /// The strip at the bottom with the change being made, or the last one's result.
    pub(super) fn edit_status(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (glyph, color, text) = if let Some(e) = &self.editing {
            (
                Icon::Refresh,
                t.text_faint,
                format!("{}… {:.1} s", e.what, e.started.elapsed().as_secs_f32()),
            )
        } else {
            let (ok, text) = self.edit_note.as_ref()?;
            if *ok {
                (Icon::Check, t.success, text.clone())
            } else {
                (Icon::Info, t.danger, text.clone())
            }
        };
        Some(
            div()
                .flex_none()
                .h(t.s(32.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(10.))
                .bg(t.sidebar)
                .border_t_1()
                .border_color(t.border)
                .text_size(t.small_size)
                .child(icon(glyph).size(px(13.)).text_color(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(if self.editing.is_none() && color == t.danger {
                            t.danger
                        } else {
                            t.text_muted
                        })
                        .child(text),
                )
                .when(self.editing.is_none(), |el| {
                    el.child(icon_button("ex-edit-dismiss", Icon::Close, t).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.edit_note = None;
                            cx.notify();
                        },
                    )))
                })
                .into_any_element(),
        )
    }
}

/// The question before a delete, and its detail.
fn delete_question(ix: &Index, picked: &[u32], names: &[String]) -> (String, String) {
    let archives = picked.iter().filter(|&&id| ix.node(id).kind == Kind::Archive).count();
    let folders = picked.iter().filter(|&&id| ix.node(id).count > 0).count();
    let msg = if names.len() == 1 {
        format!("Delete {}?", names[0])
    } else {
        format!("Delete {} items?", names.len())
    };
    let mut detail = String::new();
    if names.len() > 1 {
        let shown: Vec<&str> = names.iter().take(8).map(String::as_str).collect();
        detail.push_str(&shown.join(", "));
        if names.len() > 8 {
            detail.push_str(&format!(" and {} more", names.len() - 8));
        }
        detail.push_str(".\n");
    }
    if archives > 0 || folders > 0 {
        detail.push_str("Folders and archives go with everything in them. ");
    }
    detail.push_str("This cannot be undone.");
    (msg, detail)
}

/// A key as the settings write it, as menus show it: `ctrl-shift-c` as `Ctrl+Shift+C`.
fn key_label(k: &str) -> String {
    k.split('-')
        .map(|p| {
            let mut c = p.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

#[cfg(test)]
mod tests {
    use super::key_label;

    #[test]
    fn key_labels() {
        assert_eq!(key_label("delete"), "Delete");
        assert_eq!(key_label("f2"), "F2");
        assert_eq!(key_label("ctrl-shift-c"), "Ctrl+Shift+C");
    }
}
