//! The Textures tab, after CodeWalker's YtdForm: the textures of a `.ytd`, or those embedded in
//! a `.ydr`, `.ydd` or `.yft`, with the selected one drawn. Pixels are decoded off the UI thread,
//! one mip at a time; the texture can be saved as a DDS file.
//!
//! Textures can be edited as YtdForm edits them: replaced from a DDS or image file, added and
//! removed in a `.ytd`, halved or doubled in size, re-encoded in another format and given a new
//! mip chain. Each edit rebuilds the file off the UI thread and shows the result; "Save as…"
//! writes it out.

use std::path::PathBuf;
use std::sync::Arc;

use athanor_formats::drawable::{Drawable, DrawableDictionary};
use athanor_formats::fragment::Fragment;
use athanor_formats::texture::{Format, Texture, TextureDictionary};
use athanor_formats::{Resource, dds};
use athanor_theme::{Theme, theme};
use gpui::{
    Context, Image, ImageExt, ImageFormat, ImageSource, IntoElement, ObjectFit, Render,
    RenderImage, SharedString, StyledImage, Task, UniformListScrollHandle, Window, div, img,
    prelude::*, px, uniform_list,
};

use super::{Source, pixels, same, toolbar};
use crate::state::state;
use crate::ui::widgets::{ButtonStyle, button, empty_state, human_size, segmented};

/// What the list shows of a texture.
#[derive(Clone)]
struct Info {
    name: SharedString,
    width: u32,
    height: u32,
    levels: u32,
    format: Format,
    has_data: bool,
    data_len: usize,
    /// The drawable it belongs to, in a `.ydd`.
    owner: Option<SharedString>,
}

/// Every texture the file holds, with the drawable each belongs to in a dictionary.
fn textures_of<'r>(res: &'r Resource<'r>, ext: &str) -> Vec<(Option<String>, Texture<'r>)> {
    fn embedded(d: Drawable<'_>) -> Option<TextureDictionary<'_>> {
        d.shader_group().and_then(|s| s.texture_dictionary())
    }
    let mut v = Vec::new();
    match ext {
        "ytd" => v.extend(TextureDictionary::from_ytd(res).textures().map(|t| (None, t))),
        "ydr" => v.extend(
            embedded(Drawable::from_ydr(res))
                .into_iter()
                .flat_map(|t| t.textures())
                .map(|t| (None, t)),
        ),
        "ydd" => {
            for (h, d) in DrawableDictionary::from_ydd(res).entries() {
                let owner =
                    if d.name().is_empty() { format!("{h:08X}") } else { d.name().to_string() };
                for t in embedded(d).into_iter().flat_map(|t| t.textures()) {
                    v.push((Some(owner.clone()), t));
                }
            }
        }
        "yft" => {
            if let Some(d) = Fragment::from_yft(res).drawable() {
                v.extend(
                    embedded(d.drawable())
                        .into_iter()
                        .flat_map(|t| t.textures())
                        .map(|t| (None, t)),
                );
            }
        }
        _ => {}
    }
    v
}

/// A texture's top mip as a PNG file.
fn png_of(t: &Texture<'_>) -> Result<Vec<u8>, String> {
    if !t.has_data() || !pixels::can_decode(t.format()) {
        return Err(format!("{} pixels are not decoded here; save it as DDS", t.format().name()));
    }
    let m = t.mips().next().ok_or("no mips")?;
    let bytes = t.data().get(m.offset..m.offset + m.len).ok_or("the pixel data is cut short")?;
    let px = pixels::decode(t.format(), m.width, m.height, bytes).ok_or("could not decode")?;
    Ok(super::png::encode(m.width.max(1), m.height.max(1), &px))
}

/// One mip of texture `i` as an image for the UI, or why not.
fn decode(
    s: &Source,
    i: usize,
    mip: u32,
    svg: gpui::SvgRenderer,
) -> Result<Arc<RenderImage>, String> {
    let rgba = s.with_resource(|res| {
        let list = textures_of(res, &s.ext);
        let (_, t) = list.get(i).ok_or("the texture is gone")?;
        if !t.has_data() {
            return Err("This texture refers to one in a .ytd and has no pixels here.".to_string());
        }
        if !pixels::can_decode(t.format()) {
            return Err(format!(
                "{} pixels are not decoded here. Save it as DDS to view it elsewhere.",
                t.format().name()
            ));
        }
        let m = t.mips().nth(mip as usize).ok_or("no such mip")?;
        let data = t.data();
        let bytes = data.get(m.offset..m.offset + m.len).ok_or("the pixel data is cut short")?;
        let px = pixels::decode(t.format(), m.width, m.height, bytes).ok_or("could not decode")?;
        Ok((m.width, m.height, px))
    })??;
    let (w, h, px) = rgba;
    let bmp = pixels::bmp(w, h, &px);
    drop(px);
    Image::from_bytes(ImageFormat::Bmp, bmp).to_image_data(svg).map_err(|e| e.to_string())
}

const MIPS: [&str; 16] =
    ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Zoom {
    Fit,
    Actual,
}

pub struct TexturesView {
    source: Option<Arc<Source>>,
    list: Option<Result<Arc<Vec<Info>>, String>>,
    list_task: Option<Task<()>>,
    selected: Option<usize>,
    mip: u32,
    zoom: Zoom,
    image: Option<(usize, u32, Arc<RenderImage>)>,
    image_error: Option<String>,
    decode_task: Option<Task<()>>,
    notice: Option<String>,
    scroll: UniformListScrollHandle,
    /// Shown in a window of its own, not as a preview tab.
    windowed: bool,
    /// The file on show has edits that are not saved.
    edited: bool,
    /// The edit being made, and its job.
    busy: Option<&'static str>,
    edit_task: Option<Task<()>>,
    /// The texture to select once the edited file's list is read.
    reselect: Option<usize>,
}

/// An edit to the selected texture, or to the dictionary.
enum Edit {
    /// Pixels from a DDS or image file, kept in the texture's format.
    Replace(Vec<u8>),
    /// New textures from files, named after them (`.ytd` only).
    Add(Vec<(String, Vec<u8>)>),
    Remove,
    Scale(bool),
    Convert(Format),
    Mips,
}

const FORMATS: [(&str, Format); 5] = [
    ("BC1", Format::Dxt1),
    ("BC3", Format::Dxt5),
    ("BC5", Format::Ati2),
    ("BC7", Format::Bc7),
    ("RGBA", Format::A8R8G8B8),
];

/// The file with `edit` made to texture `i`, which in a model is the first texture named `name`
/// in drawable `owner`.
fn apply_edit(
    s: &Source,
    i: usize,
    target: (Option<String>, String),
    edit: Edit,
) -> Result<Vec<u8>, String> {
    use athanor_texture::{Tex, codec::Quality, image, ytd};
    let file: Vec<u8> = if s.data.starts_with(b"RSC7") {
        s.data.to_vec()
    } else {
        s.with_resource(|r| r.to_file(6))?
    };
    let one = |t: &mut Tex, edit: &Edit| -> Result<(), String> {
        let r = match edit {
            Edit::Replace(bytes) => image::import(&t.name, bytes, Some(t.format), Quality::Normal)
                .map(|img| t.replace_with(img)),
            Edit::Scale(up) => {
                let (w, h) = if *up {
                    ((t.width * 2).min(16384), (t.height * 2).min(16384))
                } else {
                    ((t.width / 2).max(1), (t.height / 2).max(1))
                };
                t.resize(w, h)
            }
            Edit::Convert(f) => t.convert(*f),
            Edit::Mips => t.generate_mips(),
            Edit::Add(_) | Edit::Remove => Ok(()),
        };
        r.map_err(|e| e.to_string())
    };
    if s.ext == "ytd" {
        let res = Resource::from_file(&file).map_err(|e| e.to_string())?;
        let head = ytd::DictHeader::of(&res);
        let mut list: Vec<Tex> =
            TextureDictionary::from_ytd(&res).textures().map(|t| Tex::from_view(&t)).collect();
        match edit {
            Edit::Add(files) => {
                for (name, bytes) in files {
                    let t = image::import(&name, &bytes, None, Quality::Normal)
                        .map_err(|e| format!("{name}: {e}"))?;
                    match list.iter().position(|x| x.name.eq_ignore_ascii_case(&name)) {
                        Some(k) => list[k] = t,
                        None => list.push(t),
                    }
                }
            }
            Edit::Remove => {
                if i < list.len() {
                    list.remove(i);
                }
            }
            e => {
                let t = list.get_mut(i).ok_or("the texture is gone")?;
                one(t, &e)?;
            }
        }
        return ytd::write_with(&list, head).map_err(|e| e.to_string());
    }
    if matches!(edit, Edit::Add(_) | Edit::Remove) {
        return Err("Textures embedded in a model can only be changed, not added or removed, \
                    since its materials name them. Edit the .ytd instead."
            .into());
    }
    let mut done = false;
    let mut err = None;
    let out = athanor_texture::rewrite_textures(&file, &s.ext, |owner, t| {
        if !done && owner == target.0.as_deref() && t.name == target.1 {
            done = true;
            if let Err(e) = one(t, &edit) {
                err = Some(e);
            }
        }
    })
    .map_err(|e| e.to_string())?;
    match err {
        Some(e) => Err(e),
        None if !done => Err(format!("{} is not in the file", target.1)),
        None => Ok(out),
    }
}

impl TexturesView {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            source: None,
            list: None,
            list_task: None,
            selected: None,
            mip: 0,
            zoom: Zoom::Fit,
            image: None,
            image_error: None,
            decode_task: None,
            notice: None,
            scroll: UniformListScrollHandle::new(),
            windowed: false,
            edited: false,
            busy: None,
            edit_task: None,
            reselect: None,
        }
    }

    pub fn set_windowed(&mut self) {
        self.windowed = true;
    }

    fn drop_image(&mut self, cx: &mut Context<Self>) {
        if let Some((_, _, im)) = self.image.take() {
            // After this update, so the window being drawn frees its copy too.
            cx.defer(move |cx| cx.drop_image(im, None));
        }
    }

    pub fn release(&mut self, cx: &mut Context<Self>) {
        self.source = None;
        self.list = None;
        self.list_task = None;
        self.selected = None;
        self.decode_task = None;
        self.image_error = None;
        self.notice = None;
        self.drop_image(cx);
        cx.notify();
    }

    pub fn load(&mut self, s: Arc<Source>, cx: &mut Context<Self>) {
        if same(&self.source, &s) {
            return;
        }
        self.release(cx);
        self.edited = false;
        self.busy = None;
        self.edit_task = None;
        self.source = Some(s.clone());
        let job = cx.background_executor().spawn(async move {
            s.with_resource(|res| {
                textures_of(res, &s.ext)
                    .into_iter()
                    .map(|(owner, t)| Info {
                        name: t.name().to_string().into(),
                        width: t.width(),
                        height: t.height(),
                        levels: t.levels(),
                        format: t.format(),
                        has_data: t.has_data(),
                        data_len: t.data_len(),
                        owner: owner.map(Into::into),
                    })
                    .collect::<Vec<_>>()
            })
        });
        self.list_task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                this.list_task = None;
                let first = match this.reselect.take() {
                    Some(k) => r.as_ref().ok().map(|l| k.min(l.len().saturating_sub(1))),
                    None => r.as_ref().ok().and_then(|l| l.iter().position(|t| t.has_data)),
                };
                this.list = Some(r.map(Arc::new));
                if let Some(i) = first {
                    this.select(i, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn info(&self, i: usize) -> Option<&Info> {
        self.list.as_ref()?.as_ref().ok()?.get(i)
    }

    fn select(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.selected != Some(i) {
            self.selected = Some(i);
            self.mip = 0;
            self.notice = None;
        }
        self.decode(cx);
    }

    fn set_mip(&mut self, mip: u32, cx: &mut Context<Self>) {
        self.mip = mip;
        self.decode(cx);
    }

    fn decode(&mut self, cx: &mut Context<Self>) {
        let (Some(s), Some(i)) = (self.source.clone(), self.selected) else { return };
        if self.image.as_ref().is_some_and(|im| im.0 == i && im.1 == self.mip) {
            return;
        }
        let mip = self.mip;
        self.image_error = None;
        let svg = cx.svg_renderer();
        let job = cx.background_executor().spawn(async move { decode(&s, i, mip, svg) });
        self.decode_task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.selected != Some(i) || this.mip != mip {
                    return;
                }
                this.decode_task = None;
                this.drop_image(cx);
                match r {
                    Ok(im) => this.image = Some((i, mip, im)),
                    Err(e) => this.image_error = Some(e),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn default_dir(cx: &Context<Self>) -> PathBuf {
        state(cx).read(cx).settings.explorer.extract_folder.clone().unwrap_or_else(|| {
            std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from("."), PathBuf::from)
        })
    }

    fn set_notice(&mut self, r: Result<String, String>, cx: &mut Context<Self>) {
        self.notice = Some(match r {
            Ok(m) => m,
            Err(e) => format!("Save failed: {e}"),
        });
        cx.notify();
    }

    /// Saves the selected texture as DDS, or as PNG (its top mip, decoded).
    fn save_one(&mut self, png: bool, cx: &mut Context<Self>) {
        let (Some(s), Some(i)) = (self.source.clone(), self.selected) else { return };
        let Some(info) = self.info(i) else { return };
        let base = if info.name.is_empty() { "texture" } else { &info.name };
        let name = format!("{base}.{}", if png { "png" } else { "dds" });
        let rx = cx.prompt_for_new_path(&Self::default_dir(cx), Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let target = path.clone();
            let job = cx.background_executor().spawn(async move {
                let bytes = s.with_resource(|res| {
                    let list = textures_of(res, &s.ext);
                    let (_, t) = list.get(i).ok_or("the texture is gone")?;
                    if png { png_of(t) } else { Ok(dds::write(t)) }
                })??;
                std::fs::write(&target, bytes).map_err(|e| e.to_string())?;
                Ok(format!("Saved {}", path.display()))
            });
            let r = job.await;
            let _ = this.update(cx, |this, cx| this.set_notice(r, cx));
        })
        .detach();
    }

    /// YtdForm's Save All: every texture with pixels into a folder, as DDS or PNG.
    fn save_all(&mut self, png: bool, cx: &mut Context<Self>) {
        let Some(s) = self.source.clone() else { return };
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Save textures here".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut dirs))) = rx.await else { return };
            let Some(dir) = dirs.pop() else { return };
            let job = cx.background_executor().spawn(async move {
                let (n, err) = s.with_resource(|res| {
                    let (mut n, mut err) = (0usize, None::<String>);
                    for (_, t) in textures_of(res, &s.ext).iter().filter(|(_, t)| t.has_data()) {
                        let name = if t.name().is_empty() { "texture" } else { t.name() };
                        let name: String = name
                            .chars()
                            .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
                            .collect();
                        let (ext, bytes) = match png.then(|| png_of(t)) {
                            Some(Ok(b)) => ("png", b),
                            // Formats that do not decode are saved as DDS.
                            _ => ("dds", dds::write(t)),
                        };
                        match std::fs::write(dir.join(format!("{name}.{ext}")), bytes) {
                            Ok(()) => n += 1,
                            Err(e) => {
                                err.get_or_insert(e.to_string());
                            }
                        }
                    }
                    (n, err)
                })?;
                match err {
                    Some(e) if n == 0 => Err(e),
                    _ => Ok(format!("Saved {n} textures to {}", dir.display())),
                }
            });
            let r = job.await;
            let _ = this.update(cx, |this, cx| this.set_notice(r, cx));
        })
        .detach();
    }

    /// Makes an edit off the UI thread and shows the edited file.
    fn edit(&mut self, what: &'static str, edit: Edit, cx: &mut Context<Self>) {
        let Some(s) = self.source.clone() else { return };
        if self.busy.is_some() {
            return;
        }
        let i = self.selected.unwrap_or(0);
        let target = self
            .info(i)
            .map(|it| (it.owner.as_ref().map(|o| o.to_string()), it.name.to_string()))
            .unwrap_or_default();
        let count = self.list.as_ref().and_then(|l| l.as_ref().ok()).map_or(0, |l| l.len());
        let after = match &edit {
            Edit::Add(f) => count + f.len().saturating_sub(1),
            _ => i,
        };
        self.busy = Some(what);
        self.notice = None;
        let job = cx.background_executor().spawn(async move {
            let name = format!("{}.{}", s.stem, s.ext);
            apply_edit(&s, i, target, edit)
                .map(|bytes| Source::from_path(std::path::Path::new(&name), bytes))
        });
        self.edit_task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.edit_task = None;
                match r {
                    Ok(src) => {
                        this.reselect = Some(after);
                        this.load(Arc::new(src), cx);
                        this.edited = true;
                        this.notice = Some(format!("{what}. Not saved yet: use Save as…"));
                    }
                    Err(e) => this.notice = Some(format!("{what} failed: {e}")),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Asks for image files and makes `edit` from them.
    fn edit_from_files(&mut self, add: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: add,
            prompt: Some(if add { "Add textures" } else { "Replace with" }.into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let mut files = Vec::new();
            for p in paths {
                let name =
                    p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                match std::fs::read(&p) {
                    Ok(b) => files.push((name, b)),
                    Err(e) => {
                        let msg = format!("Could not read {}: {e}", p.display());
                        let _ = this.update(cx, |this, cx| {
                            this.notice = Some(msg);
                            cx.notify();
                        });
                        return;
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                if add {
                    this.edit("Added", Edit::Add(files), cx);
                } else if let Some((_, b)) = files.pop() {
                    this.edit("Replaced", Edit::Replace(b), cx);
                }
            });
        })
        .detach();
    }

    /// Writes the edited file where the person picks.
    fn save_as(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.source.clone() else { return };
        let name = format!("{}.{}", s.stem, s.ext);
        let rx = cx.prompt_for_new_path(&Self::default_dir(cx), Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let target = path.clone();
            let job = cx.background_executor().spawn(async move {
                let bytes: Vec<u8> = if s.data.starts_with(b"RSC7") {
                    s.data.to_vec()
                } else {
                    s.with_resource(|r| r.to_file(6))?
                };
                std::fs::write(&target, bytes).map_err(|e| e.to_string())?;
                Ok(format!("Saved {}", path.display()))
            });
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                if r.is_ok() {
                    this.edited = false;
                }
                this.set_notice(r, cx);
            });
        })
        .detach();
    }

    fn edit_bar(&self, it: &Info, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let ytd = self.source.as_ref().is_some_and(|s| s.ext == "ytd");
        let mut bar = toolbar(t);
        if let Some(b) = self.busy {
            return bar.child(div().text_color(t.text_muted).child(format!("{b}…")));
        }
        bar = bar
            .child(
                button("tex-replace", "Replace…", ButtonStyle::Ghost, t)
                    .on_click(cx.listener(|this, _, _, cx| this.edit_from_files(false, cx))),
            )
            .child(button("tex-half", "Half size", ButtonStyle::Ghost, t).on_click(
                cx.listener(|this, _, _, cx| this.edit("Halved", Edit::Scale(false), cx)),
            ))
            .child(button("tex-double", "Double size", ButtonStyle::Ghost, t).on_click(
                cx.listener(|this, _, _, cx| this.edit("Doubled", Edit::Scale(true), cx)),
            ))
            .child(
                button("tex-mips", "Make mips", ButtonStyle::Ghost, t)
                    .on_click(cx.listener(|this, _, _, cx| this.edit("Made mips", Edit::Mips, cx))),
            )
            .child(segmented(
                "tex-format",
                &FORMATS,
                it.format,
                {
                    let this = cx.entity().downgrade();
                    move |f, _, cx| {
                        let _ = this.update(cx, |v, cx| v.edit("Converted", Edit::Convert(f), cx));
                    }
                },
                t,
            ));
        if ytd {
            bar = bar
                .child(
                    button("tex-add", "Add…", ButtonStyle::Ghost, t)
                        .on_click(cx.listener(|this, _, _, cx| this.edit_from_files(true, cx))),
                )
                .child(button("tex-remove", "Remove", ButtonStyle::Ghost, t).on_click(
                    cx.listener(|this, _, _, cx| this.edit("Removed", Edit::Remove, cx)),
                ));
        }
        bar.child(div().flex_1()).when(self.edited, |el| {
            el.child(
                button("tex-save-as", "Save as…", ButtonStyle::Primary, t)
                    .on_click(cx.listener(|this, _, _, cx| this.save_as(cx))),
            )
        })
    }

    fn rows(
        &self,
        range: std::ops::Range<usize>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let Some(Ok(list)) = &self.list else { return Vec::new() };
        range
            .filter_map(|i| {
                let it = list.get(i)?;
                let on = self.selected == Some(i);
                let mut sub = format!(
                    "{} x {}  {}  {} mips",
                    it.width,
                    it.height,
                    it.format.name(),
                    it.levels
                );
                if !it.has_data {
                    sub.push_str("  reference");
                }
                if let Some(o) = &it.owner {
                    sub = format!("{o}  {sub}");
                }
                Some(
                    div()
                        .id(("tex", i))
                        .h(t.s(38.))
                        .px(px(10.))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .cursor_pointer()
                        .when(on, |el| el.bg(t.selected))
                        .when(!on, |el| el.hover(|s| s.bg(t.hover)))
                        .child(
                            div()
                                .text_ellipsis()
                                .overflow_hidden()
                                .text_color(if it.has_data { t.text } else { t.text_muted })
                                .child(it.name.clone()),
                        )
                        .child(
                            div()
                                .text_ellipsis()
                                .overflow_hidden()
                                .text_size(t.small_size)
                                .text_color(t.text_faint)
                                .child(SharedString::from(sub)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.select(i, cx)))
                        .into_any_element(),
                )
            })
            .collect()
    }
}

impl Render for TexturesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let list = match &self.list {
            None => return empty_state("Reading textures…", None, &t).into_any_element(),
            Some(Err(e)) => {
                return empty_state("No textures", Some(SharedString::from(e.clone())), &t)
                    .into_any_element();
            }
            Some(Ok(l)) if l.is_empty() => {
                return empty_state(
                    "No textures",
                    Some("This file embeds no texture dictionary.".into()),
                    &t,
                )
                .into_any_element();
            }
            Some(Ok(l)) => l.clone(),
        };
        let tt = t.clone();
        let rows = uniform_list(
            "tex-list",
            list.len(),
            cx.processor(move |this, range, _, cx| this.rows(range, &tt, cx)),
        )
        .track_scroll(&self.scroll)
        .size_full()
        .text_size(t.ui_size);

        let sel = self.selected.and_then(|i| list.get(i).cloned());
        let mut bar = toolbar(&t);
        if let Some(it) = &sel {
            let m = (it.width >> self.mip).max(1);
            let n = (it.height >> self.mip).max(1);
            bar = bar
                .child(div().text_color(t.text).child(it.name.clone()))
                .child(div().text_color(t.text_faint).child(format!(
                    "{} x {}  {}  {}",
                    m,
                    n,
                    it.format.name(),
                    human_size(it.data_len as u64)
                )))
                .child(div().flex_1())
                .child(segmented(
                    "tex-zoom",
                    &[("Fit", Zoom::Fit), ("1:1", Zoom::Actual)],
                    self.zoom,
                    {
                        let this = cx.entity().downgrade();
                        move |z, _, cx| {
                            let _ = this.update(cx, |v, cx| {
                                v.zoom = z;
                                cx.notify();
                            });
                        }
                    },
                    &t,
                ));
            if it.levels > 1 {
                let opts: Vec<(&'static str, u32)> = MIPS
                    .iter()
                    .copied()
                    .zip(0u32..)
                    .take(it.levels.min(MIPS.len() as u32) as usize)
                    .collect();
                bar = bar.child(div().child("Mip")).child(segmented(
                    "tex-mip",
                    &opts,
                    self.mip,
                    {
                        let this = cx.entity().downgrade();
                        move |m, _, cx| {
                            let _ = this.update(cx, |v, cx| v.set_mip(m, cx));
                        }
                    },
                    &t,
                ));
            }
            if it.has_data {
                bar = bar
                    .child(
                        button("tex-save", "Save DDS", ButtonStyle::Secondary, &t)
                            .on_click(cx.listener(|this, _, _, cx| this.save_one(false, cx))),
                    )
                    .when(pixels::can_decode(it.format), |el| {
                        el.child(
                            button("tex-save-png", "Save PNG", ButtonStyle::Secondary, &t)
                                .on_click(cx.listener(|this, _, _, cx| this.save_one(true, cx))),
                        )
                    });
            }
        } else {
            bar = bar.child(div().child("Pick a texture"));
        }
        let edit_bar = sel.as_ref().filter(|it| it.has_data).map(|it| self.edit_bar(it, &t, cx));

        let shown =
            self.image.as_ref().filter(|im| Some(im.0) == self.selected && im.1 == self.mip);
        let picture = if let Some(e) = &self.image_error {
            empty_state("Can't show this texture", Some(SharedString::from(e.clone())), &t)
                .into_any_element()
        } else if let Some((_, _, im)) = shown {
            let source = ImageSource::Render(im.clone());
            match self.zoom {
                Zoom::Fit => div()
                    .size_full()
                    .p(px(8.))
                    .child(img(source).size_full().object_fit(ObjectFit::Contain))
                    .into_any_element(),
                Zoom::Actual => {
                    let s = window.scale_factor();
                    let sz = im.size(0);
                    div()
                        .id("tex-actual")
                        .size_full()
                        .overflow_scroll()
                        .child(
                            img(source)
                                .flex_none()
                                .w(px(sz.width.0 as f32 / s))
                                .h(px(sz.height.0 as f32 / s)),
                        )
                        .into_any_element()
                }
            }
        } else if sel.is_some() {
            empty_state("Decoding…", None, &t).into_any_element()
        } else {
            empty_state("Pick a texture", None, &t).into_any_element()
        };

        div()
            .size_full()
            .flex()
            .child(
                div()
                    .w(px(260.))
                    .flex_none()
                    .h_full()
                    .flex()
                    .flex_col()
                    .border_r_1()
                    .border_color(t.border)
                    .child(div().flex_1().min_h_0().child(rows))
                    .child(
                        div()
                            .flex_none()
                            .p(px(6.))
                            .flex()
                            .flex_wrap()
                            .gap(px(4.))
                            .border_t_1()
                            .border_color(t.border)
                            .child(
                                button("tex-all-dds", "Save all DDS…", ButtonStyle::Ghost, &t)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.save_all(false, cx)),
                                    ),
                            )
                            .child(
                                button("tex-all-png", "Save all PNG…", ButtonStyle::Ghost, &t)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.save_all(true, cx)),
                                    ),
                            )
                            .when(!self.windowed, |el| {
                                let src = self.source.clone();
                                el.child(
                                    button("tex-window", "Open in window", ButtonStyle::Ghost, &t)
                                        .on_click(move |_, _, cx| {
                                            if let Some(s) = src.clone() {
                                                super::window::open_textures(s, cx);
                                            }
                                        }),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(bar)
                    .children(edit_bar)
                    .child(div().flex_1().min_h_0().bg(t.viewport).child(picture))
                    .children(self.notice.clone().map(|n| {
                        div()
                            .flex_none()
                            .px(px(10.))
                            .py(px(4.))
                            .border_t_1()
                            .border_color(t.border)
                            .text_size(t.small_size)
                            .text_color(t.text_muted)
                            .child(n)
                    })),
            )
            .into_any_element()
    }
}
