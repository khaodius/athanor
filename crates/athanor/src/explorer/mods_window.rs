//! The Mods window: OpenIV's Package Installer and ASI Manager in one place.
//!
//! The top says plainly whether the game will load mods at all (the ASI loader, OpenIV.asi,
//! Script Hook V and what is in the `mods` folder). Packages: open an `.oiv`, see who made it
//! and every step it will take, pick the mods folder or the game folder, install; every
//! install is listed and can be undone. ASI plugins: switch them on and off, add and remove.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use athanor_crypto::Keys;
use athanor_mods::zip::Zip;
use athanor_mods::{Destination, Installer, Package, Step, asi, journal};
use athanor_theme::{Theme, theme};
use gpui::{
    AnyElement, App, AppContext, Context, Hsla, IntoElement, PathPromptOptions, PromptLevel,
    Render, SharedString, Task, WeakEntity, Window, div, prelude::*, px, rgba,
};

use crate::explorer::view::ExplorerView;
use crate::explorer::viewers::window;
use crate::ui::form::{caption, hint, tabs};
use crate::ui::icons::{Icon, icon};
use crate::ui::widgets::{
    ButtonStyle, Tooltip, button, empty_state, human_size, segmented, switch,
};

/// A package opened for a look before it is installed.
struct Opened {
    path: PathBuf,
    bytes: Arc<Vec<u8>>,
    pkg: Package,
    steps: Vec<Step>,
}

pub struct ModsWindow {
    game: PathBuf,
    keys: Option<Arc<Keys>>,
    explorer: Option<WeakEntity<ExplorerView>>,
    tab: usize,
    status: asi::Status,
    installs: Vec<journal::Installed>,
    opened: Option<Result<Opened, String>>,
    dest: Destination,
    /// The step running now, while an install or undo runs.
    busy: Option<Arc<std::sync::Mutex<String>>>,
    note: Option<(bool, String)>,
    task: Option<Task<()>>,
}

fn ago(secs: u64) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let d = now.saturating_sub(secs);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86_399 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86_400),
    }
}

fn argb(c: u32) -> Hsla {
    let rgba_v = ((c & 0x00FF_FFFF) << 8) | (c >> 24);
    rgba(rgba_v).into()
}

impl ModsWindow {
    pub fn new(
        game: PathBuf,
        keys: Option<Arc<Keys>>,
        explorer: Option<WeakEntity<ExplorerView>>,
        _cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            status: asi::scan(&game),
            installs: journal::list(&game),
            game,
            keys,
            explorer,
            tab: 0,
            opened: None,
            dest: Destination::Mods,
            busy: None,
            note: None,
            task: None,
        };
        this.refresh();
        this
    }

    fn refresh(&mut self) {
        self.status = asi::scan(&self.game);
        self.installs = journal::list(&self.game);
    }

    fn note(&mut self, ok: bool, s: impl Into<String>, cx: &mut Context<Self>) {
        self.note = Some((ok, s.into()));
        cx.notify();
    }

    fn open_package(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open package".into()),
        });
        let game = self.game.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = rx.await else { return };
            let Some(path) = paths.pop() else { return };
            let job = cx.background_executor().spawn(async move {
                let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                let zip = Zip::parse(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
                let pkg = Package::from_zip(&zip)?;
                let plan = Installer::new(&game, None, Destination::Mods, &pkg, &zip).plan()?;
                drop(zip);
                Ok(Opened { path, bytes: Arc::new(bytes), pkg, steps: plan.steps })
            });
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                this.opened = Some(r);
                this.note = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// Lets the explorer let go of its archives, runs `work` off the main thread, then has the
    /// explorer index the game again.
    fn run(
        &mut self,
        label: String,
        work: impl FnOnce(&std::sync::Mutex<String>) -> Result<String, String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        if let Some(e) = self.explorer.as_ref().and_then(|w| w.upgrade()) {
            e.update(cx, |e, cx| e.release_index(cx));
        }
        let line = Arc::new(std::sync::Mutex::new(label));
        self.busy = Some(line.clone());
        self.note = None;
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = done.clone();
        let job = cx.background_executor().spawn(async move {
            let r = work(&line);
            flag.store(true, std::sync::atomic::Ordering::Release);
            r
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            // Repaint the step line until the work is done.
            while !done.load(std::sync::atomic::Ordering::Acquire) {
                cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.refresh();
                match r {
                    Ok(s) => this.note(true, s, cx),
                    Err(e) => this.note(false, e, cx),
                }
                if let Some(e) = this.explorer.as_ref().and_then(|w| w.upgrade()) {
                    e.update(cx, |e, cx| e.reload(cx));
                }
            });
        }));
        cx.notify();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(o)) = &self.opened else { return };
        let (bytes, source, game, keys, dest) = (
            o.bytes.clone(),
            o.path.display().to_string(),
            self.game.clone(),
            self.keys.clone(),
            self.dest,
        );
        let title = o.pkg.title();
        self.run(
            format!("Installing {title}…"),
            move |line| {
                let zip = Zip::parse(&bytes).map_err(|e| e.to_string())?;
                let pkg = Package::from_zip(&zip)?;
                let say = |s: &str| {
                    if let Ok(mut l) = line.lock() {
                        *l = s.to_owned();
                    }
                };
                let r = Installer::new(&game, keys.as_deref(), dest, &pkg, &zip)
                    .on_progress(&say)
                    .install(&source)?;
                let mut msg = format!(
                    "Installed {} into the {} folder ({} steps).",
                    pkg.title(),
                    dest.label(),
                    r.steps.len()
                );
                if !r.notes.is_empty() {
                    msg.push_str(&format!(" {} notes: {}", r.notes.len(), r.notes.join("; ")));
                }
                Ok(msg)
            },
            cx,
        );
    }

    fn undo(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inst) = self.installs.get(i).cloned() else { return };
        let later: Vec<String> = self.installs[..i]
            .iter()
            .filter(|l| {
                l.record
                    .files
                    .iter()
                    .any(|f| inst.record.files.iter().any(|g| g.path.eq_ignore_ascii_case(&f.path)))
            })
            .map(|l| l.record.name.clone())
            .collect();
        let detail = if later.is_empty() {
            format!(
                "Every file it wrote goes back to what it was ({} files).",
                inst.record.files.len()
            )
        } else {
            format!(
                "Installed after it over the same files, these are undone first: {}.",
                later.join(", ")
            )
        };
        let rx = window.prompt(
            PromptLevel::Warning,
            &format!("Undo {}?", inst.record.name),
            Some(&detail),
            &["Undo", "Cancel"],
            cx,
        );
        let game = self.game.clone();
        cx.spawn(async move |this, cx| {
            if rx.await.ok() != Some(0) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.run(
                    format!("Undoing {}…", inst.record.name),
                    move |_| {
                        let done = journal::undo(&game, &inst.dir)?;
                        Ok(format!("Undid {}.", done.join(", ")))
                    },
                    cx,
                )
            });
        })
        .detach();
    }

    fn forget(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inst) = self.installs.get(i).cloned() else { return };
        let rx = window.prompt(
            PromptLevel::Info,
            &format!("Keep {} for good?", inst.record.name),
            Some("Its changes stay, and the copies kept to undo it are deleted to free the space."),
            &["Keep for good", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if rx.await.ok() != Some(0) {
                return;
            }
            let r = journal::forget(&inst.dir);
            let _ = this.update(cx, |this, cx| {
                this.refresh();
                match r {
                    Ok(()) => this.note(
                        true,
                        format!("{} can no longer be undone.", inst.record.name),
                        cx,
                    ),
                    Err(e) => this.note(false, e.to_string(), cx),
                }
            });
        })
        .detach();
    }

    fn toggle_plugin(&mut self, name: String, on: bool, cx: &mut Context<Self>) {
        match asi::set_enabled(&self.game, &name, on) {
            Ok(()) => {
                self.refresh();
                self.note(true, format!("{name} {}", if on { "enabled" } else { "disabled" }), cx);
            }
            Err(e) => self.note(false, e, cx),
        }
    }

    fn add_plugin(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add to the game folder".into()),
        });
        let game = self.game.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let mut added = Vec::new();
            let mut errors = Vec::new();
            for p in paths {
                match asi::add(&game, &p) {
                    Ok(n) => added.push(n),
                    Err(e) => errors.push(e),
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.refresh();
                if errors.is_empty() {
                    this.note(true, format!("Added {}", added.join(", ")), cx);
                } else {
                    this.note(false, errors.join("; "), cx);
                }
            });
        })
        .detach();
    }

    fn remove_plugin(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let rx = window.prompt(
            PromptLevel::Warning,
            &format!("Delete {name}?"),
            Some("The file is deleted from the game folder. Disable it instead to keep it."),
            &["Delete", "Cancel"],
            cx,
        );
        let game = self.game.clone();
        cx.spawn(async move |this, cx| {
            if rx.await.ok() != Some(0) {
                return;
            }
            let r = asi::remove(&game, &name);
            let _ = this.update(cx, |this, cx| {
                this.refresh();
                match r {
                    Ok(()) => this.note(true, format!("Deleted {name}"), cx),
                    Err(e) => this.note(false, e, cx),
                }
            });
        })
        .detach();
    }

    /// One line of the health strip: a mark, what it is, and what was found.
    fn health(&self, ok: bool, what: &'static str, found: String, t: &Theme) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .py(px(3.))
            .child(
                icon(if ok { Icon::Check } else { Icon::Warning })
                    .size(px(13.))
                    .text_color(if ok { t.success } else { t.warning }),
            )
            .child(div().w(px(110.)).flex_none().text_color(t.text_muted).child(what))
            .child(div().min_w_0().truncate().text_color(t.text).child(found))
            .into_any_element()
    }

    fn health_strip(&self, t: &Theme) -> AnyElement {
        let s = &self.status;
        let problems = s.problems();
        div()
            .flex_none()
            .p(px(12.))
            .flex()
            .gap(px(24.))
            .bg(t.sidebar)
            .border_b_1()
            .border_color(t.border)
            .text_size(t.ui_size)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(self.health(
                        s.loader.is_some(),
                        "ASI loader",
                        s.loader.as_ref().map_or("none: no .asi will load".into(), |(f, d)| {
                            format!("{f} · {d}")
                        }),
                        t,
                    ))
                    .child(self.health(
                        s.mod_loader,
                        "Mods folder",
                        format!(
                            "{} files · {}",
                            s.mods_files,
                            if s.mod_loader {
                                "loaded by OpenIV.asi"
                            } else {
                                "not loaded: OpenIV.asi is off or missing"
                            }
                        ),
                        t,
                    ))
                    .child(self.health(
                        s.script_hook.is_some(),
                        "Script Hook V",
                        if s.script_hook.is_some() {
                            "ScriptHookV.dll".into()
                        } else {
                            "missing".into()
                        },
                        t,
                    )),
            )
            .child(div().w(px(380.)).flex_none().flex().flex_col().gap(px(4.)).children(
                if problems.is_empty() {
                    vec![
                        div()
                            .text_size(t.small_size)
                            .text_color(t.success)
                            .child("Mods will load as installed.")
                            .into_any_element(),
                    ]
                } else {
                    problems
                        .into_iter()
                        .map(|p| {
                            div()
                                .text_size(t.small_size)
                                .text_color(t.warning)
                                .whitespace_normal()
                                .child(p)
                                .into_any_element()
                        })
                        .collect()
                },
            ))
            .into_any_element()
    }

    fn packages(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div()
            .id("mods-packages")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(10.));
        let busy = self.busy.is_some();
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    button("mods-open", "Open package…", ButtonStyle::Primary, t)
                        .child(icon(Icon::Package).size(px(13.)).text_color(t.accent_text))
                        .when(busy, |el| el.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.busy.is_none() {
                                this.open_package(cx)
                            }
                        })),
                )
                .child(hint("Installs .oiv packages made for OpenIV. Nothing is written until you press Install.", t)),
        );
        match &self.opened {
            None => {}
            Some(Err(e)) => {
                col = col.child(div().text_color(t.danger).whitespace_normal().child(e.clone()));
            }
            Some(Ok(o)) => {
                let m = &o.pkg.metadata;
                let (bg, black) =
                    o.pkg.header_color.map_or((t.accent, false), |(c, b)| (argb(c), b));
                let fg: Hsla = if black { gpui::black() } else { gpui::white() };
                let mut card = div()
                    .flex()
                    .flex_col()
                    .rounded(t.radius)
                    .border_1()
                    .border_color(t.border)
                    .overflow_hidden()
                    .child(
                        div()
                            .p(px(12.))
                            .bg(bg)
                            .text_color(fg)
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(t.s(16.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(o.pkg.title()),
                            )
                            .child(div().text_size(t.small_size).child(format!(
                                "{}{}",
                                if m.author.is_empty() {
                                    "Unknown author".to_owned()
                                } else {
                                    format!("by {}", m.author)
                                },
                                if m.web.is_empty() {
                                    String::new()
                                } else {
                                    format!(" · {}", m.web)
                                }
                            ))),
                    );
                if !m.description.is_empty() {
                    card = card.child(
                        div()
                            .p(px(12.))
                            .text_size(t.ui_size)
                            .text_color(t.text)
                            .whitespace_normal()
                            .child(m.description.clone()),
                    );
                }
                col = col.child(card);
                let w = cx.entity().downgrade();
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(div().text_color(t.text_muted).child("Install into"))
                        .child(segmented(
                            "mods-dest",
                            &[
                                ("The mods folder", Destination::Mods),
                                ("The game folder", Destination::Game),
                            ],
                            self.dest,
                            move |d, _, cx| {
                                w.update(cx, |this, cx| {
                                    this.dest = d;
                                    cx.notify();
                                })
                                .ok();
                            },
                            t,
                        ))
                        .child(hint(
                            if self.dest == Destination::Mods {
                                "Game files stay untouched; needs OpenIV.asi."
                            } else {
                                "Writes over the game's own files. Undo puts them back."
                            },
                            t,
                        ))
                        .child(div().flex_1())
                        .child(
                            button("mods-install", "Install", ButtonStyle::Primary, t)
                                .when(busy, |el| el.opacity(0.5))
                                .on_click(cx.listener(|this, _, _, cx| this.install(cx))),
                        ),
                );
                col = col.child(caption("WHAT IT WILL DO", t));
                let mut steps = div()
                    .flex()
                    .flex_col()
                    .rounded(t.radius_small)
                    .border_1()
                    .border_color(t.border);
                for (i, s) in o.steps.iter().enumerate() {
                    let path = if self.dest == Destination::Game {
                        s.path.strip_prefix("mods\\").unwrap_or(&s.path).to_owned()
                    } else {
                        s.path.clone()
                    };
                    let color = match s.what {
                        "Delete" => t.danger,
                        "Skip" => t.text_faint,
                        "Copy archive" | "Create archive" => t.warning,
                        _ => t.accent,
                    };
                    steps = steps.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .px(px(8.))
                            .h(t.row_height)
                            .when(i > 0, |el| el.border_t_1().border_color(t.grid_line))
                            .child(
                                div()
                                    .w(px(110.))
                                    .flex_none()
                                    .text_size(t.small_size)
                                    .text_color(color)
                                    .child(s.what),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(t.mono_font.clone())
                                    .text_size(t.mono_size)
                                    .text_color(t.text)
                                    .child(path),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(px(260.))
                                    .truncate()
                                    .text_size(t.small_size)
                                    .text_color(t.text_faint)
                                    .child(s.detail.clone()),
                            ),
                    );
                }
                col = col.child(steps);
            }
        }
        col = col.child(caption("INSTALLED", t));
        if self.installs.is_empty() {
            col =
                col.child(hint("Packages you install here are listed with a way to undo them.", t));
        }
        for (i, inst) in self.installs.iter().enumerate() {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(t.radius_small)
                    .border_1()
                    .border_color(t.border)
                    .child(icon(Icon::Package).size(px(14.)).text_color(t.text_faint))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div().truncate().text_color(t.text).child(inst.record.name.clone()),
                            )
                            .child(div().text_size(t.small_size).text_color(t.text_faint).child(
                                format!(
                                    "{} · into the {} folder · {} files",
                                    ago(inst.record.installed_at),
                                    inst.record.destination,
                                    inst.record.files.len()
                                ),
                            )),
                    )
                    .child(
                        button(("mods-undo", i), "Undo", ButtonStyle::Secondary, t)
                            .child(icon(Icon::Undo).size(px(12.)).text_color(t.text_muted))
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.undo(i, window, cx)),
                            ),
                    )
                    .child(
                        button(("mods-forget", i), "Keep", ButtonStyle::Ghost, t)
                            .tooltip(|_, cx| {
                                Tooltip::view(
                                    "Keep the changes and free the space the undo copies take",
                                    cx,
                                )
                            })
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.forget(i, window, cx)),
                            ),
                    ),
            );
        }
        col.into_any_element()
    }

    fn plugins(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div()
            .id("mods-asi")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(6.));
        let game = self.game.clone();
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    button("asi-add", "Add plugin…", ButtonStyle::Primary, t)
                        .child(icon(Icon::Plus).size(px(13.)).text_color(t.accent_text))
                        .on_click(cx.listener(|this, _, _, cx| this.add_plugin(cx))),
                )
                .child(
                    button("asi-folder", "Open game folder", ButtonStyle::Secondary, t)
                        .on_click(move |_, _, cx| cx.open_with_system(&game)),
                )
                .child(hint("Disabled plugins wait in disabled-asi in the game folder.", t)),
        );
        if self.status.plugins.is_empty() {
            col = col.child(empty_state(
                "No ASI plugins",
                Some("Add .asi files to load them with the game.".into()),
                t,
            ));
        }
        for (i, p) in self.status.plugins.iter().enumerate() {
            let (name, on) = (p.name.clone(), p.enabled);
            let name2 = name.clone();
            col =
                col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .px(px(10.))
                        .h(t.s(34.))
                        .rounded(t.radius_small)
                        .border_1()
                        .border_color(t.border)
                        .child(switch(("asi-on", i), on, t).on_click(cx.listener(
                            move |this, _, _, cx| this.toggle_plugin(name.clone(), !on, cx),
                        )))
                        .child(icon(Icon::Plug).size(px(13.)).text_color(if on {
                            t.accent
                        } else {
                            t.text_faint
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(if on { t.text } else { t.text_muted })
                                .child(p.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(t.small_size)
                                .text_color(t.text_faint)
                                .child(human_size(p.size)),
                        )
                        .child(
                            div()
                                .w(px(90.))
                                .text_size(t.small_size)
                                .text_color(t.text_faint)
                                .child(ago(p.modified)),
                        )
                        .child(button(("asi-rm", i), "Delete", ButtonStyle::Ghost, t).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.remove_plugin(name2.clone(), window, cx)
                            }),
                        )),
                );
        }
        col.into_any_element()
    }
}

impl Render for ModsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let w = cx.entity().downgrade();
        let body = if self.tab == 0 { self.packages(&t, cx) } else { self.plugins(&t, cx) };
        let busy_line = self.busy.as_ref().and_then(|b| b.lock().ok().map(|l| l.clone()));
        let footer = busy_line.map(|l| (t.accent, l)).or_else(|| {
            self.note.as_ref().map(|(ok, n)| (if *ok { t.success } else { t.danger }, n.clone()))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.surface)
            .text_size(t.ui_size)
            .child(self.health_strip(&t))
            .child(div().px(px(10.)).pt(px(6.)).child(tabs(
                "mods-tabs",
                &["Packages", "ASI plugins"],
                self.tab,
                move |i, _, cx| {
                    w.update(cx, |this, cx| {
                        this.tab = i;
                        this.refresh();
                        cx.notify();
                    })
                    .ok();
                },
                &t,
            )))
            .child(body)
            .children(footer.map(|(c, l)| {
                div()
                    .flex_none()
                    .h(t.s(30.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .bg(t.sidebar)
                    .border_t_1()
                    .border_color(t.border)
                    .text_size(t.small_size)
                    .child(div().size(px(7.)).rounded_full().bg(c))
                    .child(
                        div().min_w_0().truncate().text_color(t.text).child(SharedString::from(l)),
                    )
            }))
    }
}

/// Opens the Mods window for the game folder.
pub fn open(
    game: PathBuf,
    keys: Option<Arc<Keys>>,
    explorer: Option<WeakEntity<ExplorerView>>,
    cx: &mut App,
) {
    let v = cx.new(|cx| ModsWindow::new(game, keys, explorer, cx));
    window::open(v.into(), "Mods".into(), Icon::Package, (1040., 760.), cx);
}
