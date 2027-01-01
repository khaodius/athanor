//! Updates as the app shows them. With the default settings Athanor looks for a new version at
//! start and every six hours, downloads it in the background, offers "Restart to update" in the
//! title bar, and otherwise installs it as the app quits. Finding, verifying and installing is
//! `athanor-updater`'s work.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use athanor_theme::Theme;
use athanor_updater::{Applied, Downloaded, Error, Update, Updater};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, Global, PromptLevel, Task, Window,
    div, prelude::*, px,
};

use crate::state::AppState;
use crate::ui::icons::{Icon, icon};
use crate::ui::widgets::Tooltip;

const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Idle,
    /// This build cannot update itself, and why.
    Disabled(&'static str),
    Checking,
    UpToDate,
    Available(String),
    Downloading {
        version: String,
        percent: u64,
    },
    /// Downloaded and verified, waiting for a restart or for the app to quit.
    Ready(String),
    Installing(String),
    /// Nothing went wrong, but there is nothing to install either.
    Note(String),
    Failed(String),
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Idle => f.write_str("Not checked yet."),
            Self::Disabled(why) => f.write_str(why),
            Self::Checking => f.write_str("Checking…"),
            Self::UpToDate => f.write_str("Athanor is up to date."),
            Self::Available(v) => write!(f, "Version {v} is available."),
            Self::Downloading { version, percent } => {
                write!(f, "Downloading {version}… {percent}%")
            }
            Self::Ready(v) => write!(f, "Version {v} is ready. It installs when you restart."),
            Self::Installing(v) => write!(f, "Installing {v}…"),
            Self::Note(s) | Self::Failed(s) => f.write_str(s),
        }
    }
}

pub struct UpdateModel {
    state: Entity<AppState>,
    updater: Arc<Updater>,
    pub status: Status,
    pub last_check: Option<Instant>,
    pending: Option<Update>,
    downloaded: Option<Downloaded>,
    _schedule: Option<Task<()>>,
    job: Option<Task<()>>,
}

struct Updates(Entity<UpdateModel>);

impl Global for Updates {}

/// The model, for the title bar and Settings. [`init`] made it before any window opened.
pub fn model(cx: &App) -> Entity<UpdateModel> {
    cx.global::<Updates>().0.clone()
}

pub fn init(state: Entity<AppState>, cx: &mut App) {
    let model = cx.new(|cx| {
        let updater = Arc::new(Updater::new(CURRENT));
        let cleaner = updater.clone();
        cx.background_executor().spawn(async move { cleaner.clean_up() }).detach();
        let disabled = updater.disabled_reason();
        let schedule = disabled.is_none().then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    let alive = this.update(cx, |this: &mut UpdateModel, cx| {
                        if this.state.read(cx).settings.updates.auto_check {
                            this.check(cx);
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                    cx.background_executor().timer(CHECK_EVERY).await;
                }
            })
        });
        UpdateModel {
            state,
            updater,
            status: disabled.map_or(Status::Idle, Status::Disabled),
            last_check: None,
            pending: None,
            downloaded: None,
            _schedule: schedule,
            job: None,
        }
    });
    cx.set_global(Updates(model));
}

impl UpdateModel {
    fn set(&mut self, status: Status, cx: &mut Context<Self>) {
        if self.status != status {
            self.status = status;
            cx.notify();
        }
    }

    fn fail(&mut self, e: Error, cx: &mut Context<Self>) {
        log::info!("updates: {e}");
        let status = match e {
            Error::Source(_) | Error::NoRelease => Status::Note(e.to_string()),
            _ => Status::Failed(e.to_string()),
        };
        self.set(status, cx);
    }

    pub fn check(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.status,
            Status::Disabled(_)
                | Status::Checking
                | Status::Downloading { .. }
                | Status::Ready(_)
                | Status::Installing(_)
        ) {
            return;
        }
        self.set(Status::Checking, cx);
        let updater = self.updater.clone();
        let cli = self.state.read(cx).settings.updates.github_cli;
        let job = cx.background_executor().spawn(async move { updater.check(cli) });
        self.job = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.last_check = Some(Instant::now());
                match result {
                    Ok(Some(update)) => {
                        this.set(Status::Available(update.version.clone()), cx);
                        this.pending = Some(update);
                        if this.state.read(cx).settings.updates.auto_download {
                            this.download(cx);
                        }
                    }
                    Ok(None) => this.set(Status::UpToDate, cx),
                    Err(e) => this.fail(e, cx),
                }
            });
        }));
    }

    pub fn download(&mut self, cx: &mut Context<Self>) {
        let Some(update) = self.pending.take() else { return };
        let (version, size) = (update.version.clone(), update.asset.size.max(1));
        self.set(Status::Downloading { version: version.clone(), percent: 0 }, cx);
        let done = Arc::new(AtomicU64::new(0));
        let updater = self.updater.clone();
        let cli = self.state.read(cx).settings.updates.github_cli;
        let count = done.clone();
        let job =
            cx.background_executor().spawn(async move { updater.download(&update, cli, &count) });
        // The count is read a few times a second instead of redrawing for every chunk.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                let going = this.update(cx, |this, cx| {
                    let Status::Downloading { percent, .. } = &mut this.status else {
                        return false;
                    };
                    let now = done.load(Ordering::Relaxed) * 100 / size;
                    if *percent != now {
                        *percent = now;
                        cx.notify();
                    }
                    true
                });
                if !going.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
        self.job = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(d) => {
                    this.downloaded = Some(d);
                    this.set(Status::Ready(version), cx);
                }
                Err(e) => this.fail(e, cx),
            });
        }));
    }

    /// Installs the downloaded version and restarts into it.
    fn restart(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.downloaded.take() else { return };
        self.set(Status::Installing(d.version.clone()), cx);
        let updater = self.updater.clone();
        let job = cx.background_executor().spawn(async move { updater.install(&d, true) });
        self.job = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Applied::Quit) => cx.quit(),
                Ok(Applied::Restart(exe)) => {
                    // The new copy reads the settings as it starts, before this one has quit.
                    this.state.update(cx, |s, _| s.save_now());
                    match std::process::Command::new(exe).spawn() {
                        Ok(_) => cx.quit(),
                        Err(e) => this.set(
                            Status::Failed(format!(
                                "Updated, but Athanor did not start again ({e}). Start it yourself."
                            )),
                            cx,
                        ),
                    }
                }
                Err(e) => this.fail(e, cx),
            });
        }));
    }
}

/// Asks before restarting: an edited map is not saved on the way out.
pub fn ask_restart(window: &mut Window, cx: &mut App) {
    let Status::Ready(version) = model(cx).read(cx).status.clone() else { return };
    let answer = window.prompt(
        PromptLevel::Info,
        &format!("Restart to update to Athanor {version}?"),
        Some("Edits that are not saved are lost."),
        &["Restart", "Cancel"],
        cx,
    );
    cx.spawn(async move |cx| {
        if answer.await == Ok(0) {
            cx.update(|cx| model(cx).update(cx, |m, cx| m.restart(cx)));
        }
    })
    .detach();
}

/// Starts a downloaded update's installation as the app quits, when the setting allows it.
pub fn install_on_quit(cx: &mut App) {
    model(cx).update(cx, |m, cx| {
        if m.state.read(cx).settings.updates.install_on_quit
            && let Some(d) = m.downloaded.take()
            && let Err(e) = m.updater.install(&d, false)
        {
            log::warn!("updates: {e}");
        }
    });
}

/// "Restart to update" in the title bar, once a version is ready.
pub fn pill(t: &Theme, cx: &App) -> Option<AnyElement> {
    match &model(cx).read(cx).status {
        Status::Ready(v) => {
            let tip = format!("Athanor {v} is ready");
            Some(
                div()
                    .id("update-pill")
                    .occlude()
                    .h(t.s(20.))
                    .px(px(9.))
                    .mr(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .rounded_full()
                    .bg(t.accent)
                    .text_color(t.accent_text)
                    .text_size(t.small_size)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .hover(|s| s.bg(t.accent_hover))
                    .tooltip(move |_, cx| Tooltip::view(tip.clone(), cx))
                    .child(icon(Icon::Refresh).size(px(11.)).text_color(t.accent_text))
                    .child("Restart to update")
                    .on_click(|_, window, cx| ask_restart(window, cx))
                    .into_any_element(),
            )
        }
        Status::Installing(_) => Some(
            div()
                .mr(px(6.))
                .text_size(t.small_size)
                .text_color(t.text_muted)
                .child("Updating…")
                .into_any_element(),
        ),
        _ => None,
    }
}
