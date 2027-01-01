//! The 3D view the ped and vehicle viewers share: the model viewport on its own thread, drawn
//! into the window through a shared surface, turned with the mouse as the model viewer is.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use athanor_actors::Scene;
use athanor_render::{Animator, ModelOptions, ModelScene, ModelViewport, SceneMesh};
use athanor_theme::{Theme, to_rgba_f32};
use gpui::{
    AnyElement, App, Context, DirectXRenderer, DirectXSource, FocusHandle, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollWheelEvent,
    SharedDirectXFence, SharedDirectXSurface, SurfaceSource, Window, div, gpu_canvas, prelude::*,
    px,
};
use windows::Win32::Foundation::HANDLE;

use crate::ui::widgets::empty_state;

/// A scene for the model view, moved out of `s` (its notes stay).
pub fn model_scene(s: &mut Scene) -> Arc<ModelScene> {
    Arc::new(ModelScene {
        meshes: std::mem::take(&mut s.pieces)
            .into_iter()
            .map(|p| SceneMesh {
                group: p.group,
                lod: p.lod,
                mesh: p.mesh,
                skin: Some(p.skin),
                paint: p.paint,
            })
            .collect(),
        textures: std::mem::take(&mut s.textures),
        centre: s.centre,
        radius: s.radius,
    })
}

pub struct Stage {
    viewport: Rc<RefCell<Option<ModelViewport>>>,
    error: Rc<RefCell<Option<String>>>,
    bounds: Rc<Cell<[f32; 4]>>,
    drag: Option<(MouseButton, Point<Pixels>)>,
    pub focus: FocusHandle,
    pub options: ModelOptions,
    /// A scene waiting for the viewport: the scene and whether to keep the camera.
    pending: Option<(Arc<ModelScene>, bool)>,
    /// An animator waiting: the animator and whether to keep the time.
    pending_anim: Option<(Option<Animator>, bool)>,
}

/// A view with a stage.
pub trait HasStage: 'static + Sized {
    fn stage(&mut self) -> &mut Stage;
}

impl Stage {
    pub fn new(cx: &mut App) -> Self {
        let t = cx.global::<Theme>();
        let options = ModelOptions {
            clear: to_rgba_f32(t.viewport),
            grid_colour: {
                let mut c = to_rgba_f32(t.text_faint);
                c[3] = 0.6;
                c
            },
            grid: true,
            ..Default::default()
        };
        Self {
            viewport: Rc::default(),
            error: Rc::default(),
            bounds: Rc::new(Cell::new([0., 0., 1., 1.])),
            drag: None,
            focus: cx.focus_handle(),
            options,
            pending: None,
            pending_anim: None,
        }
    }

    pub fn with(&self, f: impl FnOnce(&ModelViewport)) {
        if let Some(vp) = self.viewport.borrow().as_ref() {
            f(vp);
        }
    }

    pub fn push_options(&self) {
        let o = self.options.clone();
        self.with(|vp| vp.set_options(o));
    }

    /// Shows `scene`; `keep_camera` for a change of parts rather than of model.
    pub fn set_scene(&mut self, scene: Arc<ModelScene>, keep_camera: bool) {
        self.pending = Some((scene, keep_camera));
        self.flush();
    }

    /// Poses by `a`; `keep_time` for a change of what is hidden rather than of the clip.
    pub fn set_animator(&mut self, a: Option<Animator>, keep_time: bool) {
        self.pending_anim = Some((a, keep_time));
        self.flush();
    }

    pub fn seek(&self, t: f64) {
        self.with(|vp| vp.seek(t));
    }

    pub fn anim_time(&self) -> f64 {
        self.viewport.borrow().as_ref().map_or(0., |v| v.stats().anim_time)
    }

    pub fn stats(&self) -> Option<athanor_render::ModelStats> {
        self.viewport.borrow().as_ref().map(ModelViewport::stats)
    }

    /// Hands what waits to the viewport, once it runs.
    fn flush(&mut self) {
        let vp = self.viewport.borrow();
        let Some(vp) = vp.as_ref() else { return };
        vp.set_options(self.options.clone());
        if let Some((s, keep)) = self.pending.take() {
            if keep { vp.replace_scene(s) } else { vp.set_scene(s) }
        }
        if let Some((a, keep)) = self.pending_anim.take() {
            if keep { vp.swap_animator(a) } else { vp.set_animator(a) }
        }
    }

    fn norm_delta(&self, d: Point<Pixels>) -> (f32, f32) {
        let [_, _, w, h] = self.bounds.get();
        (f32::from(d.x) / w.max(1.), f32::from(d.y) / h.max(1.))
    }

    /// The stage element. `overlay` covers it (loading, errors).
    pub fn element<V: HasStage>(
        &mut self,
        overlay: Option<(String, Option<String>)>,
        window: &mut Window,
        t: &Theme,
        cx: &mut Context<V>,
    ) -> AnyElement {
        self.flush();
        let busy = self.viewport.borrow().as_ref().is_none_or(ModelViewport::busy);
        if busy && self.error.borrow().is_none() {
            window.request_animation_frame();
        }
        let viewport = self.viewport.clone();
        let error = self.error.clone();
        let bounds = self.bounds.clone();
        let options = self.options.clone();
        let canvas = gpu_canvas(move |gpu| {
            let mut vp = viewport.borrow_mut();
            if vp.is_none() && error.borrow().is_none() {
                let started = gpu
                    .try_device::<DirectXRenderer>()
                    .ok_or_else(|| anyhow::anyhow!("the window is not drawn with Direct3D 11"))
                    .and_then(|device| ModelViewport::start(&device, options.clone()));
                match started {
                    Ok(v) => *vp = Some(v),
                    Err(e) => {
                        *error.borrow_mut() = Some(format!("{e:#}"));
                        return;
                    }
                }
            }
            let Some(vp) = vp.as_ref() else { return };
            let b = gpu.bounds();
            bounds.set([
                f32::from(b.origin.x),
                f32::from(b.origin.y),
                f32::from(b.size.width).max(1.),
                f32::from(b.size.height).max(1.),
            ]);
            let s = gpu.scale_factor();
            vp.resize((f32::from(b.size.width) * s) as u32, (f32::from(b.size.height) * s) as u32);
            if let Some(f) = vp.frame() {
                gpu.paint_surface(SurfaceSource::DirectX(DirectXSource::Shared(
                    SharedDirectXSurface {
                        texture: HANDLE(f.texture as *mut _),
                        fence: Some(SharedDirectXFence {
                            handle: HANDLE(f.fence as *mut _),
                            value: f.fence_value,
                        }),
                        width: f.width,
                        height: f.height,
                    },
                )));
            }
        })
        .size_full();

        let press = |button: MouseButton| {
            cx.listener(move |this: &mut V, e: &MouseDownEvent, window: &mut Window, cx| {
                let s = this.stage();
                window.focus(&s.focus, cx);
                s.drag = Some((button, e.position));
            })
        };
        let release =
            || cx.listener(|this: &mut V, _: &MouseUpEvent, _, _| this.stage().drag = None);
        let stage_error = self
            .error
            .borrow()
            .clone()
            .or_else(|| self.viewport.borrow().as_ref().and_then(|v| v.stats().error));
        let overlay = match stage_error {
            Some(e) => Some(empty_state("The 3D view is unavailable", Some(e.into()), t)),
            None => overlay.map(|(a, b)| empty_state(a, b.map(Into::into), t)),
        };
        div()
            .id("actor-stage")
            .key_context("ModelViewer")
            .track_focus(&self.focus)
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(t.viewport)
            .on_mouse_down(MouseButton::Left, press(MouseButton::Left))
            .on_mouse_down(MouseButton::Right, press(MouseButton::Right))
            .on_mouse_down(MouseButton::Middle, press(MouseButton::Middle))
            .on_mouse_up(MouseButton::Left, release())
            .on_mouse_up(MouseButton::Right, release())
            .on_mouse_up(MouseButton::Middle, release())
            .on_mouse_up_out(MouseButton::Left, release())
            .on_mouse_up_out(MouseButton::Right, release())
            .on_mouse_move(cx.listener(|this: &mut V, e: &MouseMoveEvent, window, _| {
                let s = this.stage();
                let Some((button, from)) = s.drag else { return };
                s.drag = Some((button, e.position));
                let (dx, dy) = s.norm_delta(e.position - from);
                match button {
                    MouseButton::Left => s.with(|vp| vp.orbit(-dx * 6.0, dy * 4.0)),
                    _ => s.with(|vp| vp.pan(dx, dy)),
                }
                window.refresh();
            }))
            .on_scroll_wheel(cx.listener(|this: &mut V, e: &ScrollWheelEvent, window, _| {
                let dy = f32::from(e.delta.pixel_delta(px(20.)).y);
                this.stage().with(|vp| vp.zoom((-dy * 0.002).exp()));
                window.refresh();
            }))
            .on_key_down(cx.listener(|this: &mut V, e: &KeyDownEvent, window, _| {
                if matches!(e.keystroke.key.as_str(), "f" | "home") {
                    this.stage().with(ModelViewport::reset_camera);
                    window.refresh();
                }
            }))
            .child(canvas)
            .children(overlay.map(|o| div().absolute().inset_0().bg(t.viewport).child(o)))
            .into_any_element()
    }
}
