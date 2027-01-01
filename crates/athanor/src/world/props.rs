//! The prop browser: every archetype as a scrolling grid of pictures with a fuzzy search over
//! it. A click places one where the view looks. It opens as a window of its own and docks like
//! any other panel.
//!
//! Pictures are drawn by a few low priority threads, the rows on screen first, so the frame of
//! the 3D view never waits for one. The list, the search and the pictures all come from
//! [`athanor_catalog`].

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use athanor_catalog::{Catalog, Hit, Scope, thumb::Thumbnailer};
use athanor_theme::Theme;
use athanor_world::Assets;
use gpui::{
    AnyElement, Context, Entity, EventEmitter, HighlightStyle, IntoElement, MouseButton, ObjectFit,
    Pixels, Point, Render, RenderImage, ScrollStrategy, StyledImage, StyledText, Subscription,
    Task, UniformListScrollHandle, Window, canvas, div, img, prelude::*, px, uniform_list,
};

use crate::state::AppState;
use crate::ui::icons::{Icon, icon};
use crate::ui::text_input::{InputEvent, TextInput};
use crate::ui::widgets::{
    MenuItem, Tooltip, context_menu, empty_state, field, icon_button, segmented, thousands,
};

/// The side of a picture in pixels, whatever size it is shown at.
const PICTURE: u32 = 192;
/// Pictures kept, in window pictures' worth and at least.
const KEEP_SCREENS: usize = 4;
const KEEP_MIN: usize = 400;
/// The tile widths of the size switch.
const TILES: [f32; 3] = [88., 124., 180.];

pub enum PropEvent {
    /// Place this archetype.
    Place { hash: u32, name: Arc<str> },
}

/// What the drawing threads share with the view.
#[derive(Default)]
struct Queue {
    source: Option<Arc<Thumbnailer>>,
    /// Counts changes of the source: a picture from an older one is dropped.
    round: u64,
    /// Asked for, the most wanted last.
    wanted: Vec<u32>,
    drawing: Vec<u32>,
    done: Vec<(u32, Option<Arc<RenderImage>>)>,
    stop: bool,
}

#[derive(Default)]
struct Painters {
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Painters {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn start(self: &Arc<Self>) {
        let cores = std::thread::available_parallelism().map_or(4, usize::from);
        for _ in 0..(cores / 4).clamp(1, 4) {
            let me = self.clone();
            let r = std::thread::Builder::new().name("prop-pictures".into()).spawn(move || {
                athanor_render::background_thread();
                me.work();
            });
            if let Err(e) = r {
                log::warn!("prop browser: {e}");
            }
        }
    }

    fn work(&self) {
        let mut q = self.lock();
        loop {
            if q.stop {
                return;
            }
            let Some((source, hash)) = q.source.clone().and_then(|s| Some((s, q.wanted.pop()?)))
            else {
                q = self.wake.wait(q).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            let round = q.round;
            q.drawing.push(hash);
            drop(q);
            // A damaged model is left without a picture. Only where panics unwind: a release
            // build ends on one, with the model's error in the session log.
            let image = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                source.draw(hash, PICTURE).and_then(|t| to_image(t.size, t.rgba))
            }))
            .unwrap_or(None);
            q = self.lock();
            q.drawing.retain(|&h| h != hash);
            if q.round == round {
                q.done.push((hash, image));
            }
        }
    }
}

/// RGBA pixels as the window's image, which is BGRA.
fn to_image(size: u32, mut px: Vec<u8>) -> Option<Arc<RenderImage>> {
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(size, size, px)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

struct Picture {
    /// `None` when the archetype has nothing to show.
    image: Option<Arc<RenderImage>>,
    used: u64,
}

pub struct PropBrowser {
    state: Entity<AppState>,
    input: Entity<TextInput>,
    scope: Scope,
    /// The archetypes' version the list was made from.
    version: u64,
    catalog: Arc<Catalog>,
    hits: Rc<Vec<Hit>>,
    query: String,
    listing: bool,
    painters: Arc<Painters>,
    painting: bool,
    pictures: HashMap<u32, Picture>,
    /// Counts draws of the grid, to tell which pictures were seen last.
    clock: u64,
    on_screen: Vec<u32>,
    last: Option<u32>,
    /// The search field takes the keyboard at the next draw.
    focus: bool,
    status: String,
    menu: Option<(u32, Arc<str>, Point<Pixels>)>,
    width: Rc<Cell<f32>>,
    scroll: UniformListScrollHandle,
    build: Option<Task<()>>,
    search: Option<Task<()>>,
    collect: Option<Task<()>>,
    /// Stops reading names when the view goes.
    closed: Arc<AtomicBool>,
    _sub: Subscription,
}

impl EventEmitter<PropEvent> for PropBrowser {}

impl Drop for PropBrowser {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        self.painters.lock().stop = true;
        self.painters.wake.notify_all();
    }
}

impl PropBrowser {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new("Search props, e.g. bench wood", cx));
        let sub = cx.subscribe(&input, |this, input, e: &InputEvent, cx| match e {
            InputEvent::Changed => this.refilter(true, cx),
            InputEvent::Submit => {
                if let Some(h) = this.hits.first() {
                    let e = &this.catalog.entries[h.index as usize];
                    this.place(e.hash, e.name.clone(), cx);
                }
            }
            InputEvent::Cancel => {
                input.update(cx, |i, cx| i.clear(cx));
                this.refilter(true, cx);
            }
        });
        Self {
            state,
            input,
            scope: Scope::All,
            version: 0,
            catalog: Arc::default(),
            hits: Rc::default(),
            query: String::new(),
            listing: false,
            painters: Arc::default(),
            painting: false,
            pictures: HashMap::new(),
            clock: 0,
            on_screen: Vec::new(),
            last: None,
            focus: false,
            status: String::new(),
            menu: None,
            width: Rc::new(Cell::new(0.)),
            scroll: UniformListScrollHandle::new(),
            build: None,
            search: None,
            collect: None,
            closed: Arc::default(),
            _sub: sub,
        }
    }

    pub fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        let f = gpui::Focusable::focus_handle(self.input.read(cx), cx);
        window.focus(&f, cx);
    }

    /// Puts the keyboard in the search field once the panel is drawn.
    pub fn focus_when_drawn(&mut self, cx: &mut Context<Self>) {
        self.focus = true;
        cx.notify();
    }

    /// What the last placement came to, from the world view's status line.
    pub fn set_status(&mut self, s: &str, cx: &mut Context<Self>) {
        if self.last.is_some() && self.status != s {
            self.status = s.to_string();
            cx.notify();
        }
    }

    /// Whether the list is from another version of the archetypes than this.
    pub fn is_stale(&self, version: u64) -> bool {
        self.version != version
    }

    /// Lists the archetypes of `assets`, as of `version`.
    pub fn set_assets(&mut self, assets: Assets, version: u64, cx: &mut Context<Self>) {
        self.version = version;
        self.listing = true;
        {
            let mut q = self.painters.lock();
            q.round += 1;
            q.source = Some(Arc::new(Thumbnailer::new(&assets)));
            q.wanted.clear();
            q.done.clear();
        }
        if !self.painting {
            self.painting = true;
            self.painters.start();
        }
        let closed = self.closed.clone();
        self.build = Some(cx.spawn(async move |this, cx| {
            let a = assets.clone();
            let (names, catalog) = cx
                .background_spawn(async move {
                    let names = NameFile::load();
                    let c = Catalog::build(&a, &names.names);
                    (names, c)
                })
                .await;
            let files: Vec<_> = catalog
                .unnamed_dictionaries()
                .into_iter()
                .filter(|&f| !names.read.contains(&path_hash(&assets, f)))
                .collect();
            if this.update(cx, |b, cx| b.show(catalog, true, cx)).is_err() || files.is_empty() {
                return;
            }
            // The names inside model dictionaries take seconds to read: after the list shows,
            // on two threads of low priority, and kept for the next time.
            log::info!("prop browser: reading names from {} model dictionaries", files.len());
            let catalog = cx
                .background_spawn(async move {
                    let names = names.extend(&assets, &files, &closed);
                    Catalog::build(&assets, &names.names)
                })
                .await;
            this.update(cx, |b, cx| b.show(catalog, false, cx)).ok();
        }));
        cx.notify();
    }

    /// Takes a new list. `changed` when files may have, not only names.
    fn show(&mut self, catalog: Catalog, changed: bool, cx: &mut Context<Self>) {
        log::info!("prop browser: {} archetypes", catalog.entries.len());
        self.listing = false;
        self.catalog = Arc::new(catalog);
        if changed {
            // The project's own may look different now, and what had no picture may have one.
            let custom: std::collections::HashSet<u32> =
                self.catalog.entries.iter().filter(|e| e.custom).map(|e| e.hash).collect();
            let gone: Vec<u32> = self
                .pictures
                .iter()
                .filter(|(h, p)| p.image.is_none() || custom.contains(h))
                .map(|(h, _)| *h)
                .collect();
            self.forget(gone, cx);
        }
        self.hits = Rc::default();
        self.refilter(false, cx);
    }

    fn forget(&mut self, hashes: Vec<u32>, cx: &mut Context<Self>) {
        for h in hashes {
            if let Some(im) = self.pictures.remove(&h).and_then(|p| p.image) {
                // After this update, so the window being drawn frees its copy too.
                cx.defer(move |cx| cx.drop_image(im, None));
            }
        }
    }

    fn refilter(&mut self, to_top: bool, cx: &mut Context<Self>) {
        let query = self.input.read(cx).text().trim().to_string();
        let (catalog, scope) = (self.catalog.clone(), self.scope);
        // Replacing the task drops a search still waiting for its turn.
        self.search = Some(cx.spawn(async move |this, cx| {
            let q = query.clone();
            let hits = cx.background_spawn(async move { catalog.search(&q, scope) }).await;
            this.update(cx, |b, cx| {
                b.hits = Rc::new(hits);
                b.query = query;
                if to_top {
                    b.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn place(&mut self, hash: u32, name: Arc<str>, cx: &mut Context<Self>) {
        self.last = Some(hash);
        self.status = format!("Adding {name}…");
        cx.emit(PropEvent::Place { hash, name });
        cx.notify();
    }

    /// Asks for the pictures of the rows on screen that are not drawn yet, and lets go of the
    /// ones seen longest ago.
    fn want(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        for &h in &self.on_screen {
            if let Some(p) = self.pictures.get_mut(&h) {
                p.used = self.clock;
            }
        }
        let missing = |h: &u32| !self.pictures.contains_key(h);
        // A screen further on is drawn too, after what is on screen.
        let ahead = range.end..(range.end + range.len()).min(self.hits.len());
        let mut wanted: Vec<u32> = ahead
            .rev()
            .map(|i| self.catalog.entries[self.hits[i].index as usize].hash)
            .chain(self.on_screen.iter().rev().copied())
            .filter(missing)
            .collect();
        {
            let mut q = self.painters.lock();
            wanted.retain(|h| !q.drawing.contains(h) && !q.done.iter().any(|(d, _)| d == h));
            q.wanted = wanted;
            if !q.wanted.is_empty() {
                self.painters.wake.notify_all();
            }
        }
        if self.collect.is_none() {
            // Pictures are taken in batches thirty times a second while any are on their way.
            self.collect = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(33)).await;
                    if !this.update(cx, |b, cx| b.take_pictures(cx)).unwrap_or(false) {
                        break;
                    }
                }
            }));
        }
        let keep = (self.on_screen.len() * KEEP_SCREENS).max(KEEP_MIN);
        if self.pictures.len() > keep + keep / 4 {
            let mut by_age: Vec<(u64, u32)> =
                self.pictures.iter().map(|(h, p)| (p.used, *h)).collect();
            let over = by_age.len() - keep;
            by_age.select_nth_unstable(over);
            let old = by_age[..over].iter().filter(|p| p.0 < self.clock).map(|p| p.1).collect();
            self.forget(old, cx);
        }
    }

    /// Takes the finished pictures. False once none are on their way.
    fn take_pictures(&mut self, cx: &mut Context<Self>) -> bool {
        let (done, more) = {
            let mut q = self.painters.lock();
            (std::mem::take(&mut q.done), !q.wanted.is_empty() || !q.drawing.is_empty())
        };
        if !done.is_empty() {
            let clock = self.clock;
            for (h, image) in done {
                if let Some(old) = self.pictures.insert(h, Picture { image, used: clock })
                    && let Some(im) = old.image
                {
                    cx.defer(move |cx| cx.drop_image(im, None));
                }
            }
            cx.notify();
        }
        if !more {
            self.collect = None;
        }
        more
    }

    fn rows(
        &mut self,
        range: Range<usize>,
        columns: usize,
        tile: f32,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let hits = self.hits.clone();
        let items = (range.start * columns).min(hits.len())..(range.end * columns).min(hits.len());
        // The list asks for one row alone first, to measure it.
        if range.len() > 1 || hits.len() <= columns {
            self.clock += 1;
            self.on_screen.clear();
            self.on_screen.extend(
                hits[items.clone()].iter().map(|h| self.catalog.entries[h.index as usize].hash),
            );
            self.want(items, cx);
        }
        range
            .map(|r| {
                let row = r * columns..((r + 1) * columns).min(hits.len());
                div()
                    .flex()
                    .px(px(8.))
                    .children(row.map(|i| self.tile(i, hits[i].index as usize, tile, t, cx)))
                    .into_any_element()
            })
            .collect()
    }

    fn tile(
        &self,
        i: usize,
        index: usize,
        side: f32,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let e = &self.catalog.entries[index];
        let (hash, name) = (e.hash, e.name.clone());
        let picture = match self.pictures.get(&hash) {
            Some(Picture { image: Some(im), .. }) => {
                img(im.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element()
            }
            // Nothing to show, or not drawn yet, which is fainter.
            p => icon(Icon::Cube)
                .size(px(side * 0.22))
                .text_color(t.text_faint)
                .opacity(if p.is_some() { 0.8 } else { 0.3 })
                .into_any_element(),
        };
        let mark = HighlightStyle { color: Some(t.accent), ..Default::default() };
        let label = StyledText::new(name.to_string()).with_highlights(
            athanor_catalog::matched(&self.query, &name)
                .into_iter()
                .map(|r| (r, mark))
                .collect::<Vec<_>>(),
        );
        let last = self.last == Some(hash);
        let tip = {
            let s = e.size;
            format!("{name}\n{:.1} x {:.1} x {:.1} m", s[0], s[1], s[2])
        };
        let (click, right) = (name.clone(), name);
        div()
            .id(("prop", i))
            .flex_none()
            .w(px(side))
            .h(px(tile_height(side, t)))
            .p(px(3.))
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .rounded(t.radius_small)
                    .border_1()
                    .border_color(if last { t.accent } else { t.border })
                    .bg(t.surface)
                    .overflow_hidden()
                    .hover(|s| s.bg(t.hover).border_color(t.border_strong))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .p(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(picture),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(5.))
                            .pb(px(3.))
                            .text_size(t.small_size)
                            .text_color(t.text_muted)
                            .truncate()
                            .child(label),
                    ),
            )
            .cursor_pointer()
            .tooltip(move |_, cx| Tooltip::view(tip.clone(), cx))
            .on_click(cx.listener(move |this, _, _, cx| this.place(hash, click.clone(), cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                    this.menu = Some((hash, right.clone(), e.position));
                    cx.notify();
                }),
            )
    }

    fn tile_menu(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (hash, name, at) = self.menu.clone()?;
        let (add, model, view) = (name.clone(), name.clone(), cx.entity().downgrade());
        let (dismiss, state) = (view.clone(), self.state.clone());
        let items = vec![
            MenuItem::new("Add to the map", move |_, cx| {
                view.update(cx, |b, cx| b.place(hash, add.clone(), cx)).ok();
            }),
            MenuItem::new("Show in the model view", move |_, cx| {
                state.update(cx, |s, cx| s.show_model(model.to_string(), cx));
            }),
            MenuItem::separator(),
            MenuItem::new("Copy name", move |_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(name.to_string()));
            }),
            MenuItem::new("Copy hash", move |_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(format!("{hash:#010x}")));
            }),
        ];
        Some(context_menu(
            "prop-menu",
            items,
            at,
            move |_, cx| {
                dismiss
                    .update(cx, |b, cx| {
                        b.menu = None;
                        cx.notify();
                    })
                    .ok();
            },
            t,
        ))
    }
}

fn tile_height(side: f32, t: &Theme) -> f32 {
    side + f32::from(t.small_size) * 1.5
}

impl Render for PropBrowser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.global::<Theme>().clone();
        if std::mem::take(&mut self.focus) {
            self.focus_search(window, cx);
        }
        let size = usize::from(self.state.read(cx).settings.world.prop_tile).min(TILES.len() - 1);
        let width = self.width.get();
        let columns = (((width - 16.) / TILES[size]).floor() as usize).max(1);
        // The columns fill the width between them.
        let tile = ((width - 16.) / columns as f32).clamp(48., TILES[size] * 2.);
        let n = self.hits.len();
        let view = cx.entity().downgrade();
        let scope = {
            let view = view.clone();
            segmented(
                "prop-scope",
                &[("All", Scope::All), ("Props", Scope::Props), ("Project", Scope::Custom)],
                self.scope,
                move |s, _, cx| {
                    view.update(cx, |b, cx| {
                        b.scope = s;
                        b.refilter(true, cx);
                    })
                    .ok();
                },
                &t,
            )
        };
        let sizes = {
            let state = self.state.clone();
            segmented(
                "prop-size",
                &[("S", 0u8), ("M", 1), ("L", 2)],
                size as u8,
                move |v, _, cx| {
                    state.update(cx, |s, cx| s.update_settings(cx, |s| s.world.prop_tile = v));
                    view.update(cx, |_, cx| cx.notify()).ok();
                },
                &t,
            )
        };
        let has_text = !self.input.read(cx).text().is_empty();
        let body = if n == 0 {
            let (title, detail) = if self.version == 0 {
                ("The world has not loaded yet", None)
            } else if self.listing || self.search.is_none() {
                ("Listing archetypes…", None)
            } else if self.scope == Scope::Custom && self.query.is_empty() {
                (
                    "No archetypes of the project's own",
                    Some("Open a project or FiveM resource with a .ytyp to see them here.".into()),
                )
            } else {
                ("Nothing matches", None)
            };
            empty_state(title, detail, &t).into_any_element()
        } else {
            let theme = t.clone();
            uniform_list(
                "prop-grid",
                n.div_ceil(columns),
                cx.processor(move |this, range, _, cx| this.rows(range, columns, tile, &theme, cx)),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        };
        let measure = {
            let (width, view) = (self.width.clone(), cx.entity().downgrade());
            canvas(
                move |b, _, cx| {
                    let w = f32::from(b.size.width);
                    if (width.replace(w) - w).abs() > 0.5 {
                        let view = view.clone();
                        cx.defer(move |cx| {
                            view.update(cx, |_, cx| cx.notify()).ok();
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        let status = if self.status.is_empty() {
            "Click one to add it where the view looks".to_string()
        } else {
            self.status.clone()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_size(t.ui_size)
            .child(
                div()
                    .flex_none()
                    .p(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .relative()
                            .child(field(&self.input, &t, window, cx).pr(t.s(28.)))
                            .when(has_text, |el| {
                                el.child(div().absolute().right(px(3.)).top(px(2.)).child(
                                    icon_button("prop-clear", Icon::Close, &t).on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.input.update(cx, |i, cx| i.clear(cx));
                                            this.refilter(true, cx);
                                            this.focus_search(window, cx);
                                        }),
                                    ),
                                ))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(scope)
                            .child(sizes)
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(t.small_size)
                                    .text_color(t.text_faint)
                                    .child(thousands(n as u64)),
                            ),
                    ),
            )
            .child(div().relative().flex_1().min_h_0().child(measure).child(body))
            .child(
                div()
                    .flex_none()
                    .px(px(10.))
                    .py(px(4.))
                    .border_t_1()
                    .border_color(t.border)
                    .text_size(t.small_size)
                    .text_color(t.text_muted)
                    .truncate()
                    .child(status),
            )
            .children(self.tile_menu(&t, cx))
    }
}

/// Names read from inside model dictionaries, kept in the cache folder: a line each, and `#`
/// with the hash of the path of every dictionary read, so none is read twice.
#[derive(Default)]
struct NameFile {
    names: HashMap<u32, Arc<str>>,
    read: std::collections::HashSet<u32>,
}

fn path_hash(assets: &Assets, f: athanor_game::FileRef) -> u32 {
    athanor_crypto::hash::joaat_lower(assets.fs.path(f).as_bytes())
}

impl NameFile {
    fn path() -> Option<std::path::PathBuf> {
        athanor_cli::game::data_dir().map(|d| d.join("archetype-names.txt"))
    }

    fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| Self::parse(&s))
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        let mut out = Self::default();
        for l in text.lines().filter(|l| !l.is_empty()) {
            if let Some(h) = l.strip_prefix('#') {
                out.read.extend(u32::from_str_radix(h, 16));
            } else {
                out.names.insert(athanor_crypto::hash::joaat_lower(l.as_bytes()), l.into());
            }
        }
        out
    }

    fn text(&self) -> String {
        use std::fmt::Write as _;
        let mut s = String::with_capacity(self.names.len() * 28 + self.read.len() * 10);
        let mut names: Vec<&str> = self.names.values().map(|n| &**n).collect();
        names.sort_unstable();
        for n in names {
            s.push_str(n);
            s.push('\n');
        }
        let mut read: Vec<u32> = self.read.iter().copied().collect();
        read.sort_unstable();
        for h in read {
            let _ = writeln!(s, "#{h:08x}");
        }
        s
    }

    /// Reads the names in `files` too, and writes the file.
    fn extend(
        mut self,
        assets: &Assets,
        files: &[athanor_game::FileRef],
        closed: &AtomicBool,
    ) -> Self {
        let next = AtomicUsize::new(0);
        let stop = || closed.load(Ordering::Relaxed);
        let found: Vec<_> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..2)
                .map(|_| {
                    s.spawn(|| {
                        athanor_render::background_thread();
                        let mut v = Vec::new();
                        athanor_catalog::read_names(assets, files, &next, stop, &mut v);
                        v
                    })
                })
                .collect();
            threads.into_iter().flat_map(|t| t.join().unwrap_or_default()).collect()
        });
        self.names.extend(found);
        if stop() {
            return self;
        }
        self.read.extend(files.iter().map(|&f| path_hash(assets, f)));
        if let Some(p) = Self::path() {
            let r = p.parent().map_or(Ok(()), std::fs::create_dir_all);
            if let Err(e) = r.and_then(|()| std::fs::write(&p, self.text())) {
                log::warn!("prop browser: {} was not written: {e}", p.display());
            }
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_file_reads_back() {
        let mut f = NameFile::parse("prop_a\n#0000beef\n\nprop_b\n");
        assert_eq!((f.names.len(), f.read.len()), (2, 1));
        f.read.insert(1);
        let again = NameFile::parse(&f.text());
        assert_eq!(again.names, f.names);
        assert_eq!(again.read, f.read);
    }
}
