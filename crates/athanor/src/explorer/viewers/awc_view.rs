//! The Sound tab for audio banks (`.awc`), after CodeWalker's AwcForm: every stream with its
//! codec, rate and length, played straight from the bank, and exported as WAV (MIDI streams as
//! `.mid`). Streamed music plays its channels together.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use athanor_formats::awc::{Awc, Stream, chunk};
use athanor_theme::theme;
use gpui::{
    Context, IntoElement, PathPromptOptions, Render, SharedString, Task, Window, div, prelude::*,
    px, relative,
};

use super::{Source, same, toolbar};
use crate::explorer::audio_out::Player;
use crate::ui::icons::{Icon, icon};
use crate::ui::widgets::{ButtonStyle, Tooltip, button, empty_state, icon_button};

struct Parsed {
    streams: Vec<Stream>,
    multichannel: bool,
    encrypted: bool,
}

pub struct AwcView {
    source: Option<Arc<Source>>,
    parsed: Option<Result<Parsed, String>>,
    selected: Option<usize>,
    /// What plays: a stream, or every channel (`None`).
    playing: Option<(Option<usize>, Player)>,
    note: Option<(bool, String)>,
    task: Option<Task<()>>,
    tick: Option<Task<()>>,
}

fn clock(secs: f32) -> String {
    let s = secs.max(0.0);
    let m = (s / 60.0) as u32;
    format!("{m}:{:05.2}", s - m as f32 * 60.0)
}

/// Decodes the streams that play together: one, or every channel of streamed music, mixed to
/// stereo (even channels left, odd right). Returns interleaved samples, channels and rate.
fn decode(src: &Source, which: Option<usize>) -> Result<(Vec<i16>, u16, u32), String> {
    let a = Awc::parse(&src.data, src.awc_key.as_ref()).map_err(|e| e.to_string())?;
    if let Some(i) = which {
        let rate = a.streams[i].sample_rate;
        return Ok((a.pcm(i).map_err(|e| e.to_string())?, 1, rate));
    }
    let chans: Vec<usize> = (0..a.streams.len()).filter(|&i| a.streams[i].has_audio()).collect();
    let decoded: Vec<Vec<i16>> =
        chans.iter().map(|&i| a.pcm(i).map_err(|e| e.to_string())).collect::<Result<_, _>>()?;
    let rate = chans.first().map_or(0, |&i| a.streams[i].sample_rate);
    let frames = decoded.iter().map(Vec::len).max().unwrap_or(0);
    if decoded.len() == 1 {
        return Ok((decoded.into_iter().next().unwrap(), 1, rate));
    }
    let mut out = vec![0i16; frames * 2];
    let (mut nl, mut nr) = (0i32, 0i32);
    for k in 0..decoded.len() {
        if k % 2 == 0 { nl += 1 } else { nr += 1 }
    }
    let (nl, nr) = (nl.max(1), nr.max(1));
    for f in 0..frames {
        let (mut l, mut r) = (0i32, 0i32);
        for (k, d) in decoded.iter().enumerate() {
            let v = d.get(f).copied().unwrap_or(0) as i32;
            if k % 2 == 0 { l += v } else { r += v }
        }
        out[f * 2] = (l / nl) as i16;
        out[f * 2 + 1] = (if decoded.len() > 1 { r / nr } else { l / nl }) as i16;
    }
    Ok((out, 2, rate))
}

impl AwcView {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            source: None,
            parsed: None,
            selected: None,
            playing: None,
            note: None,
            task: None,
            tick: None,
        }
    }

    pub fn release(&mut self, cx: &mut Context<Self>) {
        self.source = None;
        self.parsed = None;
        self.selected = None;
        self.playing = None;
        self.note = None;
        self.task = None;
        self.tick = None;
        cx.notify();
    }

    pub fn load(&mut self, s: Arc<Source>, cx: &mut Context<Self>) {
        if same(&self.source, &s) {
            return;
        }
        self.release(cx);
        self.source = Some(s.clone());
        let job = cx.background_executor().spawn(async move {
            Awc::parse(&s.data, s.awc_key.as_ref())
                .map(|a| Parsed {
                    multichannel: a.is_multichannel(),
                    encrypted: a.whole_file_encrypted,
                    streams: a.streams,
                })
                .map_err(|e| e.to_string())
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(p) = &r {
                    this.selected = p.streams.iter().position(|s| s.has_audio());
                }
                this.parsed = Some(r);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.playing = None;
        self.tick = None;
        cx.notify();
    }

    fn play(&mut self, which: Option<usize>, cx: &mut Context<Self>) {
        let Some(src) = self.source.clone() else { return };
        self.playing = None;
        self.note = None;
        let job = cx.background_executor().spawn(async move { decode(&src, which) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                match r.and_then(|(pcm, ch, rate)| Player::play(pcm, ch, rate)) {
                    Ok(p) => {
                        this.playing = Some((which, p));
                        this.start_tick(cx);
                    }
                    Err(e) => this.note = Some((false, e)),
                }
                cx.notify();
            });
        }));
    }

    fn start_tick(&mut self, cx: &mut Context<Self>) {
        self.tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let go = this
                    .update(cx, |this, cx| {
                        if this.playing.as_ref().is_some_and(|(_, p)| p.finished()) {
                            this.playing = None;
                        }
                        cx.notify();
                        this.playing.is_some()
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        }));
    }

    /// Writes streams (`None`: every one) into a folder the person picks.
    fn export(&mut self, which: Option<usize>, cx: &mut Context<Self>) {
        let Some(src) = self.source.clone() else { return };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Export here".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut dirs))) = rx.await else { return };
            let Some(dir) = dirs.pop() else { return };
            let job =
                cx.background_executor().spawn(async move { write_streams(&src, which, &dir) });
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                this.note = Some(match r {
                    Ok((n, dir)) => (true, format!("Exported {n} files to {}", dir.display())),
                    Err(e) => (false, e),
                });
                cx.notify();
            });
        })
        .detach();
    }
}

fn write_streams(
    src: &Source,
    which: Option<usize>,
    dir: &std::path::Path,
) -> Result<(usize, PathBuf), String> {
    let a = Awc::parse(&src.data, src.awc_key.as_ref()).map_err(|e| e.to_string())?;
    let mut n = 0;
    for (i, s) in a.streams.iter().enumerate() {
        if which.is_some_and(|w| w != i) {
            continue;
        }
        let (bytes, ext) = if let Some(m) = a.midi(i) {
            (m.to_vec(), "mid")
        } else if s.has_audio() {
            (a.wav(i).map_err(|e| e.to_string())?, "wav")
        } else {
            continue;
        };
        let f = dir.join(format!("{}_{:08x}.{ext}", src.stem, s.id));
        std::fs::write(&f, bytes).map_err(|e| format!("{}: {e}", f.display()))?;
        n += 1;
    }
    Ok((n, dir.to_path_buf()))
}

impl Render for AwcView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let parsed = match &self.parsed {
            None => return empty_state("Reading the bank…", None, &t).into_any_element(),
            Some(Err(e)) => {
                return empty_state(
                    "This sound bank would not open",
                    Some(SharedString::from(e.clone())),
                    &t,
                )
                .into_any_element();
            }
            Some(Ok(p)) => p,
        };
        let playing_which = self.playing.as_ref().map(|(w, _)| *w);
        let audio = parsed.streams.iter().filter(|s| s.has_audio()).count();
        let mut bar = toolbar(&t)
            .child(icon(Icon::Volume).size(px(13.)).text_color(t.text_faint))
            .child(div().text_color(t.text).child(format!(
                "{} stream{}{}{}",
                parsed.streams.len(),
                if parsed.streams.len() == 1 { "" } else { "s" },
                if parsed.multichannel { ", streamed music" } else { "" },
                if parsed.encrypted { ", encrypted" } else { "" }
            )));
        if parsed.multichannel && audio > 1 {
            let on = playing_which == Some(None);
            bar = bar.child(
                button(
                    "awc-all",
                    if on { "Stop" } else { "Play all channels" },
                    ButtonStyle::Secondary,
                    &t,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if on { this.stop(cx) } else { this.play(None, cx) }
                })),
            );
        }
        bar = bar
            .child(div().flex_1())
            .children(self.note.as_ref().map(|(ok, n)| {
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(if *ok { t.success } else { t.danger })
                    .child(n.clone())
            }))
            .child(
                button("awc-export", "Export WAV…", ButtonStyle::Ghost, &t)
                    .tooltip(|_, cx| Tooltip::view("Export the selected stream", cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(i) = this.selected {
                            this.export(Some(i), cx)
                        }
                    })),
            )
            .child(
                button("awc-export-all", "Export all…", ButtonStyle::Ghost, &t)
                    .on_click(cx.listener(|this, _, _, cx| this.export(None, cx))),
            );

        let mut list =
            div().id("awc-streams").flex_1().min_h_0().overflow_y_scroll().flex().flex_col();
        for (i, s) in parsed.streams.iter().enumerate() {
            let sel = self.selected == Some(i);
            let is_playing = playing_which == Some(Some(i));
            let what: String = if s.midi.is_some() {
                "MIDI".into()
            } else if s.is_source {
                "Channel blocks (plays through its channels)".into()
            } else {
                format!("{} · {} Hz", s.codec.label(), s.sample_rate)
            };
            let kinds: Vec<&str> = s.chunks.iter().map(|c| chunk::name(c.kind)).collect();
            let progress = self
                .playing
                .as_ref()
                .filter(|(w, _)| *w == Some(i))
                .map(|(_, p)| (p.progress(), p.elapsed().as_secs_f32()));
            list = list.child(
                div()
                    .id(("awc-row", i))
                    .flex_none()
                    .h(t.s(34.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .border_b_1()
                    .border_color(t.grid_line)
                    .text_size(t.ui_size)
                    .when(sel, |el| el.bg(t.selected))
                    .when(!sel, |el| el.hover(|s| s.bg(t.hover)))
                    .on_click(cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
                        this.selected = Some(i);
                        if matches!(e, gpui::ClickEvent::Mouse(m) if m.up.click_count >= 2) {
                            this.play(Some(i), cx);
                        }
                        cx.notify();
                    }))
                    .child(
                        icon_button(
                            ("awc-play", i),
                            if is_playing { Icon::Stop } else { Icon::Play },
                            &t,
                        )
                        .when(!s.has_audio(), |el| el.opacity(0.3))
                        .tooltip(move |_, cx| {
                            Tooltip::view(if is_playing { "Stop" } else { "Play" }, cx)
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.selected = Some(i);
                            if is_playing {
                                this.stop(cx);
                            } else {
                                this.play(Some(i), cx);
                            }
                        })),
                    )
                    .child(
                        div()
                            .w(px(96.))
                            .flex_none()
                            .font_family(t.mono_font.clone())
                            .text_size(t.mono_size)
                            .text_color(t.text)
                            .child(format!("0x{:08X}", s.id)),
                    )
                    .child(
                        div()
                            .w(px(220.))
                            .flex_none()
                            .truncate()
                            .text_color(t.text_muted)
                            .child(what),
                    )
                    .child(
                        div()
                            .w(px(80.))
                            .flex_none()
                            .text_color(t.text_muted)
                            .child(if s.has_audio() { clock(s.seconds()) } else { String::new() }),
                    )
                    .child(match progress {
                        Some((f, el)) => div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div().flex_1().h(px(4.)).rounded_full().bg(t.border_strong).child(
                                    div().h_full().rounded_full().bg(t.accent).w(relative(f)),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(t.small_size)
                                    .text_color(t.text_faint)
                                    .child(clock(el)),
                            ),
                        None => div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(t.small_size)
                            .text_color(t.text_faint)
                            .child(format!(
                                "{}{}",
                                if s.markers > 0 {
                                    format!("{} markers · ", s.markers)
                                } else {
                                    String::new()
                                },
                                kinds.join(", ")
                            )),
                    }),
            );
        }
        if let Some((None, p)) = &self.playing {
            let f = p.progress();
            list = list.child(
                div()
                    .flex_none()
                    .p(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(t.small_size)
                    .text_color(t.text_muted)
                    .child("All channels")
                    .child(
                        div()
                            .flex_1()
                            .h(px(4.))
                            .rounded_full()
                            .bg(t.border_strong)
                            .child(div().h_full().rounded_full().bg(t.accent).w(relative(f))),
                    )
                    .child(clock(p.elapsed().as_secs_f32())),
            );
        }
        div().size_full().flex().flex_col().child(bar).child(list).into_any_element()
    }
}
