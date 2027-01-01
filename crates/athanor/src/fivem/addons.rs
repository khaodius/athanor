//! The Vehicles & weapons tab: what each resource's vehicle and weapon packs add, and the links
//! between their data files and streamed models that would fail in game (mod kit and siren id
//! clashes, missing models, handling, variations, weapon archetypes and components). Each
//! vehicle opens in the vehicle viewer, each weapon model in the model viewer, and each finding
//! names the file and line to fix.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use athanor_fivem::addon::{self, Defs, Finding, Kind};
use athanor_fivem::{Severity, workspace::Workspace};
use athanor_theme::Theme;
use gpui::{AnyElement, App, ClipboardItem, Context, div, prelude::*, px};

use super::{FivemView, MAX_ROWS, Tab, file_name, on_view, plural, severity_color};
use crate::ui::form::{checkbox, hint};
use crate::ui::icons::Icon;
use crate::ui::widgets::{ButtonStyle, Tooltip, button, icon_button, segmented, thousands};

/// What the last check read and found.
pub(crate) struct AddonReport {
    pub defs: Defs,
    pub found: Vec<Finding>,
    /// The game was open, so its own models were not reported missing.
    pub with_game: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AddonFilter {
    All,
    Vehicles,
    Weapons,
}

impl AddonFilter {
    fn keeps(self, k: Kind) -> bool {
        match self {
            Self::All => true,
            Self::Vehicles => !k.is_weapon(),
            Self::Weapons => !k.is_vehicle(),
        }
    }
}

/// Reads every enabled resource's vehicle and weapon data and checks it, the game's files
/// ruling out stock names when `fs` is given. Runs off the UI thread.
pub(crate) fn check(ws: &Workspace, fs: Option<&athanor_game::GameFs>) -> AddonReport {
    let defs = Defs::read(ws);
    let lookup = |stem: &str, ext: &str| {
        fs.is_some_and(|fs| {
            fs.find(
                athanor_crypto::hash::joaat_lower(stem.as_bytes()),
                athanor_game::FileKind::from_ext(ext.as_bytes()),
            )
            .is_some()
        })
    };
    let game: Option<addon::GameLookup<'_>> = fs.map(|_| &lookup as addon::GameLookup<'_>);
    let found = addon::check(ws, &defs, game);
    AddonReport { defs, found, with_game: fs.is_some() }
}

/// Selects a file in Windows Explorer.
fn show_in_folder(path: &Path) {
    let mut arg = std::ffi::OsString::from("/select,");
    arg.push(path.as_os_str());
    let _ = std::process::Command::new("explorer.exe").arg(arg).spawn();
}

/// Reads a model off the UI thread and opens it in the model viewer.
pub(crate) fn open_model(path: PathBuf, cx: &mut App) {
    cx.spawn(async move |cx| {
        let at = path.clone();
        let Ok(bytes) = cx.background_executor().spawn(async move { std::fs::read(&at) }).await
        else {
            return;
        };
        if athanor_game::is_escrowed(&bytes) {
            return;
        }
        cx.update(|cx| {
            let s = Arc::new(crate::explorer::viewers::Source::from_path(&path, bytes));
            crate::explorer::viewers::window::open_source(s, None, cx);
        });
    })
    .detach();
}

impl FivemView {
    pub(super) fn run_addons(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.clone() else { return };
        let fs = self.viewport.read(cx).assets().map(|a| a.fs.clone());
        self.busy = Some("Reading every vehicle and weapon data file".into());
        cx.notify();
        let job = cx.background_executor().spawn(async move { check(&ws, fs.as_deref()) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let report = job.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                let errors = report.found.iter().filter(|f| f.severity == Severity::Error).count();
                this.note = Some(format!(
                    "{}, {}: {}, {} errors",
                    plural(report.defs.vehicles.len(), "vehicle", "vehicles"),
                    plural(report.defs.weapons.len(), "weapon", "weapons"),
                    plural(report.found.len(), "finding", "findings"),
                    thousands(errors as u64)
                ));
                this.addons = Some(Arc::new(report));
                cx.notify();
            });
        }));
    }

    /// The streamed file of a name and extension, the one that wins the load order.
    fn streamed(&self, stem: &str, ext: &str) -> Option<PathBuf> {
        let name = format!("{}.{ext}", stem.to_ascii_lowercase());
        self.ws
            .as_ref()?
            .resources
            .iter()
            .rev()
            .filter(|r| r.enabled)
            .find_map(|r| r.assets.iter().find(|a| a.name == name).map(|a| a.path.clone()))
    }

    fn pack_list(&self, r: &AddonReport, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(ws) = &self.ws else { return div().into_any_element() };
        let mut list = div().flex().flex_col();
        let vehicles = self.addon_filter != AddonFilter::Weapons;
        let weapons = self.addon_filter != AddonFilter::Vehicles;
        let mut rows = 0usize;
        for (ri, res) in ws.resources.iter().enumerate().filter(|(_, r)| r.enabled) {
            let (nv, nw) = r.defs.counts(ri);
            let (nv, nw) = (if vehicles { nv } else { 0 }, if weapons { nw } else { 0 });
            if nv + nw == 0 {
                continue;
            }
            let open = self.addon_open.contains(&ri);
            let what = match (nv, nw) {
                (v, 0) => plural(v, "vehicle", "vehicles"),
                (0, w) => plural(w, "weapon", "weapons"),
                (v, w) => format!(
                    "{}, {}",
                    plural(v, "vehicle", "vehicles"),
                    plural(w, "weapon", "weapons")
                ),
            };
            let problems = r
                .found
                .iter()
                .filter(|f| f.severity != Severity::Info && f.at.iter().any(|a| a.resource == ri))
                .count();
            list = list.child(
                div()
                    .id(("fm-ad-res", ri))
                    .h(t.s(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(t.radius_small)
                    .cursor_pointer()
                    .hover(|s| s.bg(t.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.addon_open.remove(&ri) {
                            this.addon_open.insert(ri);
                        }
                        cx.notify();
                    }))
                    .child(
                        crate::ui::icons::icon(if open {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        })
                        .size(px(12.))
                        .text_color(t.text_muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(t.ui_size)
                            .text_color(t.text)
                            .child(res.label()),
                    )
                    .child(div().text_size(t.small_size).text_color(t.text_muted).child(what))
                    .when(problems > 0, |el| {
                        el.child(
                            div()
                                .text_size(t.small_size)
                                .text_color(t.warning)
                                .child(plural(problems, "problem", "problems")),
                        )
                    }),
            );
            if !open {
                continue;
            }
            for (k, v) in
                r.defs.vehicles.iter().enumerate().filter(|(_, v)| v.at.resource == ri && vehicles)
            {
                rows += 1;
                if rows > MAX_ROWS {
                    break;
                }
                let model = v.model.clone();
                let detail = [
                    (!v.handling.is_empty()).then(|| format!("handling {}", v.handling)),
                    (!v.class.is_empty()).then(|| v.class.trim_start_matches("VC_").to_lowercase()),
                    (!v.game_name.is_empty()).then(|| v.game_name.clone()),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
                let path = v.at.path.clone();
                list = list.child(
                    div()
                        .id(("fm-ad-v", k))
                        .pl(px(30.))
                        .pr(px(8.))
                        .h(t.s(24.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(t.s(160.))
                                .truncate()
                                .text_size(t.ui_size)
                                .text_color(t.text)
                                .child(v.model.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(t.small_size)
                                .text_color(t.text_muted)
                                .child(detail),
                        )
                        .child(
                            icon_button(("fm-ad-vv", k), Icon::View, t)
                                .tooltip(|_, cx| Tooltip::view("Open in the vehicle viewer", cx))
                                .on_click(move |_, _, cx| {
                                    crate::actors::open_vehicle(model.clone(), cx)
                                }),
                        )
                        .child(
                            icon_button(("fm-ad-vf", k), Icon::Folder, t)
                                .tooltip(|_, cx| Tooltip::view("Show its vehicles.meta", cx))
                                .on_click(move |_, _, _| show_in_folder(&path)),
                        ),
                );
            }
            for (k, w) in
                r.defs.weapons.iter().enumerate().filter(|(_, w)| w.at.resource == ri && weapons)
            {
                rows += 1;
                if rows > MAX_ROWS {
                    break;
                }
                let model = self.streamed(&w.model, "ydr");
                let path = w.at.path.clone();
                let detail = format!(
                    "{} · {}",
                    if w.model.is_empty() { "no model" } else { w.model.as_str() },
                    plural(w.components.len(), "component", "components")
                );
                list = list.child(
                    div()
                        .id(("fm-ad-w", k))
                        .pl(px(30.))
                        .pr(px(8.))
                        .h(t.s(24.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(t.s(200.))
                                .truncate()
                                .text_size(t.ui_size)
                                .text_color(t.text)
                                .child(w.name.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(t.small_size)
                                .text_color(t.text_muted)
                                .child(detail),
                        )
                        .when_some(model, |el, m| {
                            el.child(
                                icon_button(("fm-ad-wv", k), Icon::View, t)
                                    .tooltip(|_, cx| Tooltip::view("Open its model", cx))
                                    .on_click(move |_, _, cx| open_model(m.clone(), cx)),
                            )
                        })
                        .child(
                            icon_button(("fm-ad-wf", k), Icon::Folder, t)
                                .tooltip(|_, cx| Tooltip::view("Show its weapons.meta", cx))
                                .on_click(move |_, _, _| show_in_folder(&path)),
                        ),
                );
            }
        }
        if rows > MAX_ROWS {
            list = list.child(hint(
                format!(
                    "Showing the first {}; filter to see the rest.",
                    thousands(MAX_ROWS as u64)
                ),
                t,
            ));
        }
        list.into_any_element()
    }

    pub(super) fn addons_tab(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.ws.is_none() {
            return self.needs_workspace(t);
        }
        let view = cx.entity().downgrade();
        let filter = segmented(
            "fm-ad-filter",
            &[
                ("All", AddonFilter::All),
                ("Vehicles", AddonFilter::Vehicles),
                ("Weapons", AddonFilter::Weapons),
            ],
            self.addon_filter,
            on_view(view, |this, v, _| this.addon_filter = v),
            t,
        );
        let mut body = div()
            .id("fm-addons")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(16.))
            .flex()
            .flex_col();
        body = body
            .child(hint(
                "Reads every vehicles.meta, handling.meta, carcols.meta, carvariations.meta, weapons.meta, weaponcomponents.meta and weaponarchetypes.meta of the enabled resources and checks them against each other and the streamed models: mod kit and siren id clashes between packs, vehicles and weapons without models, handling, colours or archetypes, and entries defined twice. With the game open, its own models count as present.",
                t,
            ))
            .child(
                div()
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(filter)
                    .child(checkbox(
                        "fm-ad-notes",
                        "Show notes",
                        self.addon_notes,
                        cx.listener(|this, _, _, cx| {
                            this.addon_notes = !this.addon_notes;
                            cx.notify();
                        }),
                        t,
                    ))
                    .child(div().flex_1())
                    .child(
                        button("fm-ad-run", "Check packs", ButtonStyle::Primary, t)
                            .on_click(cx.listener(|this, _, _, cx| this.run_addons(cx))),
                    ),
            );
        let Some(r) = self.addons.clone() else { return body.into_any_element() };
        if r.defs.files.is_empty() {
            return body
                .child(hint(
                    "No vehicle or weapon data files in the enabled resources (a pack keeps them outside stream/, usually in data/).",
                    t,
                ))
                .into_any_element();
        }
        let d = &r.defs;
        body = body.child(div().py(px(4.)).text_size(t.ui_size).text_color(t.text).child(format!(
            "{} data files: {}, {}, {}, {}, {}, {}{}",
            thousands(d.files.len() as u64),
            plural(d.vehicles.len(), "vehicle", "vehicles"),
            plural(d.handling.len(), "handling", "handlings"),
            plural(d.kits.len(), "mod kit", "mod kits"),
            plural(d.weapons.len(), "weapon", "weapons"),
            plural(d.components.len(), "component", "components"),
            plural(d.weapon_models.len(), "weapon model", "weapon models"),
            if r.with_game { "" } else { " (game not open: stock models may show as missing)" }
        )));
        body = body.child(crate::ui::form::caption("Packs", t)).child(self.pack_list(&r, t, cx));

        let shown: Vec<&Finding> = r
            .found
            .iter()
            .filter(|f| self.addon_filter.keeps(f.kind))
            .filter(|f| self.addon_notes || f.severity != Severity::Info)
            .collect();
        body = body.child(crate::ui::form::caption("Findings", t));
        if shown.is_empty() {
            let notes = r.found.iter().filter(|f| f.severity == Severity::Info).count();
            return body
                .child(hint(
                    if notes > 0 && !self.addon_notes {
                        format!("No problems ({} hidden).", plural(notes, "note", "notes"))
                    } else {
                        "No problems: every vehicle and weapon links up.".into()
                    },
                    t,
                ))
                .into_any_element();
        }
        let mut last = None;
        let mut count = 0usize;
        for (k, f) in shown.iter().enumerate() {
            if last != Some(f.kind) {
                last = Some(f.kind);
                let n = shown.iter().filter(|x| x.kind == f.kind).count();
                body = body.child(Self::kind_header(
                    ("fm-adh", k),
                    f.kind.label(),
                    n,
                    severity_color(f.severity, t),
                    f.kind.detail(),
                    t,
                ));
                count = 0;
            }
            count += 1;
            if count > 500 {
                continue;
            }
            let first = f.at.first().cloned();
            let place = first.as_ref().map(|a| {
                if a.line > 0 {
                    format!("{}:{}", file_name(&a.path), a.line)
                } else {
                    file_name(&a.path)
                }
            });
            let copy = first.as_ref().map(|a| {
                if a.line > 0 {
                    format!("{}:{}", a.path.display(), a.line)
                } else {
                    a.path.display().to_string()
                }
            });
            body = body.child(
                div()
                    .id(("fm-ad", k))
                    .py(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .w(t.s(60.))
                            .text_size(t.small_size)
                            .text_color(severity_color(f.severity, t))
                            .child(f.severity.label()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(t.ui_size)
                            .text_color(t.text)
                            .child(f.message.clone())
                            .when_some(place, |el, p| {
                                el.child(
                                    div()
                                        .text_size(t.small_size)
                                        .text_color(t.text_muted)
                                        .font_family(t.mono_font.clone())
                                        .child(p),
                                )
                            }),
                    )
                    .when_some(copy, |el, c| {
                        el.child(
                            icon_button(("fm-ad-cp", k), Icon::Copy, t)
                                .tooltip(|_, cx| Tooltip::view("Copy file and line", cx))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(c.clone()))
                                }),
                        )
                    })
                    .when_some(first.map(|a| a.path), |el, p| {
                        el.child(
                            icon_button(("fm-ad-sf", k), Icon::Folder, t)
                                .tooltip(|_, cx| Tooltip::view("Show in folder", cx))
                                .on_click(move |_, _, _| show_in_folder(&p)),
                        )
                    }),
            );
        }
        body.into_any_element()
    }

    /// Opens the tab and checks the packs when nothing was checked yet.
    pub(super) fn show_addons(&mut self, cx: &mut Context<Self>) {
        self.tab = Tab::Addons;
        if self.addons.is_none() && self.busy.is_none() {
            self.run_addons(cx);
        }
        cx.notify();
    }
}
