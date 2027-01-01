//! CodeWalker's tools, as tabs of one page: the hash generator, the hash lookup and the search
//! through the contents of every archive.
//!
//! The lookup and the search share one index of the game, built off the main thread the first
//! time either tab is shown: the explorer's index of every archive, and from its names a table
//! of known strings by hash.

mod binsearch;
mod jenkgen;
mod jenkind;
mod logic;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use athanor_cli::game::{KeyOptions, load_keys, resolve_game_dir};
use athanor_theme::{Theme, theme};
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, FocusHandle, Focusable, IntoElement, Render,
    SharedString, Subscription, Task, WeakEntity, Window, div, prelude::*, px,
};

use crate::explorer::index::{Index, Progress};
use crate::state::{AppState, StateEvent};
use crate::ui::form::tabs;
use crate::ui::icons::Icon;
use crate::ui::widgets::{Tooltip, icon_button, thousands};

use logic::NameTable;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    JenkGen,
    JenkInd,
    BinarySearch,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::JenkGen, Tab::JenkInd, Tab::BinarySearch];

    const fn label(self) -> &'static str {
        match self {
            Self::JenkGen => "JenkGen",
            Self::JenkInd => "JenkInd",
            Self::BinarySearch => "Binary Search",
        }
    }

    /// Whether the tab works over the game's index.
    const fn needs_index(self) -> bool {
        !matches!(self, Self::JenkGen)
    }
}

/// The game, read for the tools.
pub(crate) struct GameIndex {
    pub index: Arc<Index>,
    pub names: NameTable,
    pub ms: u64,
}

enum IndexState {
    Idle,
    Building { progress: Arc<Progress>, started: Instant },
    Ready(Arc<GameIndex>),
    Failed(String),
}

pub struct ToolsView {
    state: Entity<AppState>,
    tab: Tab,
    index: IndexState,
    index_task: Option<Task<()>>,
    tick_task: Option<Task<()>>,
    hashgen: jenkgen::JenkGen,
    ind: jenkind::JenkInd,
    search: binsearch::BinarySearch,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl ToolsView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let hashgen = jenkgen::JenkGen::new(cx);
        let ind = jenkind::JenkInd::new(cx);
        let search = binsearch::BinarySearch::new(cx);
        let mut subs = vec![cx.subscribe(&state, |this, _, e: &StateEvent, cx| {
            if *e == StateEvent::Reload && !matches!(this.index, IndexState::Idle) {
                this.build_index(cx);
            }
        })];
        subs.extend(hashgen.subscriptions(cx));
        subs.extend(ind.subscriptions(cx));
        subs.extend(search.subscriptions(cx));
        Self {
            state,
            tab: Tab::JenkGen,
            index: IndexState::Idle,
            index_task: None,
            tick_task: None,
            hashgen,
            ind,
            search,
            focus: cx.focus_handle(),
            _subs: subs,
        }
    }

    /// The shared index, once built.
    fn game(&self) -> Option<Arc<GameIndex>> {
        match &self.index {
            IndexState::Ready(g) => Some(g.clone()),
            _ => None,
        }
    }

    /// Reads the game again, off the main thread. A build already running is cancelled.
    fn build_index(&mut self, cx: &mut Context<Self>) {
        if let IndexState::Building { progress, .. } = &self.index {
            progress.cancel.store(true, Ordering::Relaxed);
        }
        self.search.cancel();
        let settings = self.state.read(cx).settings.clone();
        let progress = Arc::new(Progress::default());
        self.index = IndexState::Building { progress: progress.clone(), started: Instant::now() };
        let job = cx.background_executor().spawn(async move {
            let started = Instant::now();
            let game = resolve_game_dir(settings.game.folder.as_deref())
                .map_err(|e| format!("{e:#}. Set the game folder in Settings, Game."))?;
            let opts = KeyOptions {
                exe: settings.game.exe.clone(),
                magic: settings.game.magic.clone(),
                no_cache: settings.game.no_key_cache,
                rescan: false,
            };
            let keys = load_keys(Some(&game), &opts).ok().map(|(k, _)| Arc::new(k));
            let ix = Index::build(&game, keys, settings.game.mods, &progress);
            if progress.cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            let names = NameTable::build((1..ix.len() as u32).map(|i| ix.name_bytes(i)));
            Ok(GameIndex { index: Arc::new(ix), names, ms: started.elapsed().as_millis() as u64 })
        });
        self.index_task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                // A newer build replaced this one; its own result will land.
                if r.as_ref().err().is_some_and(|e| e == "Cancelled") {
                    return;
                }
                this.index = match r {
                    Ok(g) => IndexState::Ready(Arc::new(g)),
                    Err(e) => IndexState::Failed(e),
                };
                cx.notify();
            });
        }));
        self.ensure_ticking(cx);
        cx.notify();
    }

    /// Starts the index the first time a tab that needs it is shown.
    fn ensure_index(&mut self, cx: &mut Context<Self>) {
        if matches!(self.index, IndexState::Idle) {
            self.build_index(cx);
        }
    }

    fn busy(&self) -> bool {
        matches!(self.index, IndexState::Building { .. }) || self.search.running()
    }

    /// Redraws a few times a second while something runs in the background.
    fn ensure_ticking(&mut self, cx: &mut Context<Self>) {
        if self.tick_task.is_some() {
            return;
        }
        self.tick_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                let go = this
                    .update(cx, |this, cx| {
                        this.search.collect();
                        cx.notify();
                        let go = this.busy();
                        if !go {
                            this.tick_task = None;
                        }
                        go
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        }));
    }

    fn pick_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab.needs_index() {
            self.ensure_index(cx);
        }
        cx.notify();
    }

    /// What the index is doing, in one line.
    fn index_line(&self) -> String {
        match &self.index {
            IndexState::Idle => "The game is not indexed yet".into(),
            IndexState::Building { progress, started } => format!(
                "Indexing: {} of {} archives, {} entries, {:.1} s",
                thousands(progress.archives_done.load(Ordering::Relaxed) as u64),
                thousands(progress.archives_total.load(Ordering::Relaxed) as u64),
                thousands(progress.entries.load(Ordering::Relaxed) as u64),
                started.elapsed().as_secs_f32()
            ),
            IndexState::Ready(g) => format!(
                "Index built: {} strings from {} entries in {} archives, {} ms",
                thousands(g.names.len() as u64),
                thousands(g.index.len() as u64),
                thousands(g.index.archive_count() as u64),
                g.ms
            ),
            IndexState::Failed(e) => e.clone(),
        }
    }

    /// One line for the status bar.
    pub fn status_line(&self) -> String {
        match self.tab {
            Tab::JenkGen => "Jenkins one-at-a-time hashes, as the game names things".into(),
            Tab::JenkInd => self.index_line(),
            Tab::BinarySearch => self.search.status().unwrap_or_else(|| self.index_line()),
        }
    }
}

/// A listener for a widget callback that has no `Context`: runs `f` on the view.
fn on_view<T: 'static>(
    view: WeakEntity<ToolsView>,
    f: impl Fn(&mut ToolsView, T, &mut Context<ToolsView>) + 'static,
) -> impl Fn(T, &mut Window, &mut App) + 'static {
    move |v, _, cx| {
        let _ = view.update(cx, |this, cx| {
            f(this, v, cx);
            cx.notify();
        });
    }
}

/// A copy button that puts `text` on the clipboard.
fn copy_button(id: impl Into<gpui::ElementId>, text: String, t: &Theme) -> AnyElement {
    icon_button(id, Icon::Copy, t)
        .tooltip(|_, cx| Tooltip::view("Copy", cx))
        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))
        .into_any_element()
}

/// A label, a value in the mono font and a button to copy it.
fn value_row(id: &'static str, label: &'static str, value: String, t: &Theme) -> AnyElement {
    let shown: SharedString = value.clone().into();
    div()
        .min_h(t.s(30.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .flex_none()
                .w(t.s(96.))
                .text_size(t.ui_size)
                .text_color(t.text_muted)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h(t.s(26.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(t.radius_small)
                .bg(t.base)
                .border_1()
                .border_color(t.border)
                .font_family(t.mono_font.clone())
                .text_size(t.mono_size)
                .text_color(t.text)
                .truncate()
                .child(shown),
        )
        .child(copy_button(id, value, t))
        .into_any_element()
}

impl Focusable for ToolsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ToolsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let labels: Vec<&'static str> = Tab::ALL.iter().map(|t| t.label()).collect();
        let current = Tab::ALL.iter().position(|&x| x == self.tab).unwrap_or(0);
        let view = cx.entity().downgrade();
        let strip = tabs(
            "tools-tab",
            &labels,
            current,
            on_view(view, |this, ix: usize, cx| this.pick_tab(Tab::ALL[ix], cx)),
            &t,
        );
        let body = match self.tab {
            Tab::JenkGen => self.render_jenkgen(&t, window, cx),
            Tab::JenkInd => self.render_jenkind(&t, window, cx),
            Tab::BinarySearch => self.render_binsearch(&t, window, cx),
        };
        div()
            .id("tools")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(t.surface)
            .child(div().flex_none().px(px(16.)).pt(px(8.)).child(strip))
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
    }
}
