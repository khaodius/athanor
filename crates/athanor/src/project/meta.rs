//! A data file's page in the project: what table it is, the `data_file` type it loads as and
//! what its manifest declares, what it defines (vehicles, handlings, mod kits, weapons,
//! components, weapon models) with their lines, and the findings of the vehicle and weapon
//! check and the manifest check that point at it. Vehicles open in the vehicle viewer and
//! weapon models in the model viewer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use athanor_fivem::addon::{Defs, Finding, Table};
use athanor_fivem::glob::{matches, norm};
use athanor_fivem::workspace::Workspace;
use athanor_fivem::{Issue, Severity, manifest};
use athanor_theme::Theme;
use gpui::{AnyElement, App, ClipboardItem, div, prelude::*, px};

use crate::ui::form::{caption, hint, info_line};
use crate::ui::icons::Icon;
use crate::ui::widgets::{Tooltip, icon_button};

/// What a data file holds and how it links up, read off the UI thread.
pub struct MetaInfo {
    pub table: Option<Table>,
    /// The `data_file` types the resource's manifest loads it as.
    pub declared: Vec<String>,
    /// What this file defines (resource index 0).
    pub defs: Defs,
    /// Vehicle and weapon findings that point at the file.
    pub found: Vec<Finding>,
    /// Manifest findings about the file.
    pub issues: Vec<Issue>,
    /// Weapon model names to their streamed `.ydr`.
    pub models: HashMap<String, PathBuf>,
    /// What the findings were checked against.
    pub scope: String,
}

pub enum MetaState {
    Loading,
    Ready(Arc<MetaInfo>),
}

fn key(p: &Path) -> String {
    norm(&p.to_string_lossy())
}

/// Reads `path` and checks it with the workspace it belongs to: the open FiveM workspace when
/// it holds the file, else its own resource. `fs` rules out the game's own models.
pub fn load(path: &Path, resource: Option<&Path>, fs: Option<&athanor_game::GameFs>) -> MetaInfo {
    let bytes = std::fs::read(path).unwrap_or_default();
    let rel = resource
        .and_then(|r| path.strip_prefix(r).ok())
        .map(|r| norm(&r.to_string_lossy()))
        .unwrap_or_else(|| norm(&path.file_name().unwrap_or_default().to_string_lossy()));
    let mut defs = Defs::default();
    let table = defs.add(0, path, &rel, &bytes);
    let mut info = MetaInfo {
        table,
        declared: Vec::new(),
        defs,
        found: Vec::new(),
        issues: Vec::new(),
        models: HashMap::new(),
        scope: String::new(),
    };
    let Some(root) = resource else {
        info.scope = "the file alone (it is in no FiveM resource)".into();
        return info;
    };
    if let Some(m) = manifest::Manifest::read(root) {
        for d in m.data_files() {
            let p = norm(&d.path);
            if p == rel || matches(&p, &rel) {
                info.declared.push(d.kind);
            }
        }
    }
    info.issues = manifest::validate(root)
        .into_iter()
        .filter(|i| i.path.as_deref() == Some(rel.as_str()))
        .collect();
    let active = athanor_fivem::workspace::active_root().filter(|a| path.starts_with(a));
    let ws = Workspace::open(active.as_deref().unwrap_or(root));
    info.scope = match &active {
        Some(a) => format!("the open FiveM workspace ({})", a.display()),
        None => "its own resource (open the server's resources folder on the FiveM page to check across packs)".into(),
    };
    let report = crate::fivem::check_packs(&ws, fs);
    let me = key(path);
    info.found =
        report.found.into_iter().filter(|f| f.at.iter().any(|a| key(&a.path) == me)).collect();
    for r in ws.resources.iter().filter(|r| r.enabled) {
        for a in r.assets.iter().filter(|a| a.kind == "ydr") {
            let stem = a.name.trim_end_matches(".ydr").to_string();
            info.models.insert(stem, a.path.clone());
        }
    }
    info
}

fn row(
    id: (&'static str, usize),
    name: String,
    detail: String,
    t: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(t.s(24.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(div().w(t.s(180.)).truncate().text_size(t.ui_size).text_color(t.text).child(name))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(t.small_size)
                .text_color(t.text_muted)
                .child(detail),
        )
}

fn severity_color(s: Severity, t: &Theme) -> gpui::Hsla {
    match s {
        Severity::Error => t.danger,
        Severity::Warning => t.warning,
        Severity::Info => t.text_faint,
    }
}

/// The file's section of its item page.
pub fn section(info: &MetaInfo, path: &Path, t: &Theme) -> AnyElement {
    let mut el = div().pt(px(6.)).flex().flex_col();
    let Some(table) = info.table else {
        return el
            .child(hint(
                "Not a vehicle, weapon or ped data table this page reads (or not XML text): it loads as its name says, if its manifest declares it.",
                t,
            ))
            .into_any_element();
    };
    let wants = table.data_kind();
    el = el.child(info_line("Holds", table.label(), t)).child(info_line("Loads as", wants, t));
    let declared = if info.declared.is_empty() {
        "Not declared: the game never reads it".to_string()
    } else {
        info.declared.join(", ")
    };
    el = el.child(info_line("Manifest", declared, t));
    let d = &info.defs;
    let max = 400;
    if !d.vehicles.is_empty() {
        el = el.child(caption("Vehicles", t));
        for (k, v) in d.vehicles.iter().enumerate().take(max) {
            let model = v.model.clone();
            el = el.child(
                row(
                    ("pm-v", k),
                    v.model.clone(),
                    format!("line {} · handling {} · txd {}", v.at.line, v.handling, v.txd),
                    t,
                )
                .child(
                    icon_button(("pm-vv", k), Icon::View, t)
                        .tooltip(|_, cx| Tooltip::view("Open in the vehicle viewer", cx))
                        .on_click(move |_, _, cx: &mut App| {
                            crate::actors::open_vehicle(model.clone(), cx)
                        }),
                ),
            );
        }
    }
    if !d.handling.is_empty() {
        el = el.child(caption("Handling", t));
        for (k, h) in d.handling.iter().enumerate().take(max) {
            el = el.child(row(("pm-h", k), h.name.clone(), format!("line {}", h.at.line), t));
        }
    }
    if !d.kits.is_empty() {
        el = el.child(caption("Mod kits", t));
        for (k, m) in d.kits.iter().enumerate().take(max) {
            let id = m.id.map_or_else(|| "no id".to_string(), |i| format!("id {i}"));
            el = el.child(row(
                ("pm-k", k),
                m.name.clone(),
                format!("line {} · {id} · {} visible mods", m.at.line, m.mods.len()),
                t,
            ));
        }
    }
    if !d.sirens.is_empty() {
        el = el.child(caption("Siren settings", t));
        for (k, s) in d.sirens.iter().enumerate().take(max) {
            el = el.child(row(
                ("pm-s", k),
                format!("id {}", s.id),
                format!("line {} · {}", s.at.line, s.name),
                t,
            ));
        }
    }
    if !d.variations.is_empty() {
        el = el.child(caption("Variations", t));
        for (k, v) in d.variations.iter().enumerate().take(max) {
            el = el.child(row(
                ("pm-va", k),
                v.model.clone(),
                format!(
                    "line {} · {} colour combinations · kits {}",
                    v.at.line,
                    v.colours,
                    if v.kits.is_empty() { "none".into() } else { v.kits.join(", ") }
                ),
                t,
            ));
        }
    }
    if !d.weapons.is_empty() {
        el = el.child(caption("Weapons", t));
        for (k, w) in d.weapons.iter().enumerate().take(max) {
            let model = info.models.get(&w.model.to_ascii_lowercase()).cloned();
            el = el.child(
                row(
                    ("pm-w", k),
                    w.name.clone(),
                    format!(
                        "line {} · model {} · {} components",
                        w.at.line,
                        w.model,
                        w.components.len()
                    ),
                    t,
                )
                .when_some(model, |el, m| {
                    el.child(
                        icon_button(("pm-wv", k), Icon::View, t)
                            .tooltip(|_, cx| Tooltip::view("Open its model", cx))
                            .on_click(move |_, _, cx: &mut App| {
                                crate::fivem::open_model(m.clone(), cx)
                            }),
                    )
                }),
            );
        }
    }
    if !d.components.is_empty() {
        el = el.child(caption("Components", t));
        for (k, c) in d.components.iter().enumerate().take(max) {
            el = el.child(row(
                ("pm-c", k),
                c.name.clone(),
                format!("line {} · model {}", c.at.line, c.model),
                t,
            ));
        }
    }
    if !d.weapon_models.is_empty() {
        el = el.child(caption("Weapon models", t));
        for (k, w) in d.weapon_models.iter().enumerate().take(max) {
            let model = info.models.get(&w.model.to_ascii_lowercase()).cloned();
            el = el.child(
                row(
                    ("pm-wm", k),
                    w.model.clone(),
                    format!("line {} · txd {}", w.at.line, w.txd),
                    t,
                )
                .when_some(model, |el, m| {
                    el.child(
                        icon_button(("pm-wmv", k), Icon::View, t)
                            .tooltip(|_, cx| Tooltip::view("Open the model", cx))
                            .on_click(move |_, _, cx: &mut App| {
                                crate::fivem::open_model(m.clone(), cx)
                            }),
                    )
                }),
            );
        }
    }

    el = el.child(caption("Checks", t)).child(hint(format!("Checked against {}.", info.scope), t));
    if info.found.is_empty() && info.issues.is_empty() {
        el = el.child(hint("No problems found in this file.", t));
    }
    let file = path.display().to_string();
    for (k, f) in info.found.iter().enumerate() {
        let line = f.at.iter().find(|a| key(&a.path) == key(path)).map_or(0, |a| a.line);
        let copy = if line > 0 { format!("{file}:{line}") } else { file.clone() };
        el = el.child(finding_row(
            ("pm-f", k),
            f.severity,
            if line > 0 { format!("line {line}: {}", f.message) } else { f.message.clone() },
            f.kind.detail().to_string(),
            copy,
            t,
        ));
    }
    for (k, i) in info.issues.iter().enumerate() {
        el = el.child(finding_row(
            ("pm-i", k),
            i.severity,
            i.message.clone(),
            i.detail.clone(),
            file.clone(),
            t,
        ));
    }
    el.into_any_element()
}

fn finding_row(
    id: (&'static str, usize),
    s: Severity,
    message: String,
    detail: String,
    copy: String,
    t: &Theme,
) -> AnyElement {
    div()
        .id(id)
        .py(px(2.))
        .flex()
        .gap(px(8.))
        .child(
            div()
                .flex_none()
                .w(t.s(60.))
                .text_size(t.small_size)
                .text_color(severity_color(s, t))
                .child(s.label()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(t.ui_size)
                .text_color(t.text)
                .child(message)
                .child(div().text_size(t.small_size).text_color(t.text_muted).child(detail)),
        )
        .child(
            icon_button((id.0, id.1 + 100_000), Icon::Copy, t)
                .tooltip(|_, cx| Tooltip::view("Copy file and line", cx))
                .on_click(move |_, _, cx: &mut App| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                }),
        )
        .into_any_element()
}
