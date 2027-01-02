//! A camera drag in a 3D view. While the button is held the pointer is clipped to the view and,
//! once it moves, hidden; it is put back to the middle before it reaches an edge, so the camera
//! turns however far the drag goes. Letting go shows the pointer where the drag began.

use gpui::{
    Context, DispatchPhase, IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Styled, Subscription, Window, canvas, point, px,
};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, GetCursorPos, GetForegroundWindow, GetSystemMetrics, SM_REMOTESESSION,
    SetCursorPos, ShowCursor,
};

/// How far the pointer goes, in logical pixels, before a press is a drag rather than a click.
const CLICK_SLOP: f32 = 4.;

/// A view whose camera is turned by dragging.
pub trait DragCamera: 'static + Sized {
    fn camera_drag(&mut self) -> &mut Option<CameraDrag>;

    /// The pointer went `d` further with `button` held.
    fn dragged(
        &mut self,
        button: MouseButton,
        d: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
}

/// A drag under way. Dropping it frees the pointer.
pub struct CameraDrag {
    button: MouseButton,
    hwnd: HWND,
    /// The view, in screen pixels.
    view: RECT,
    scale: f32,
    start: POINT,
    last: POINT,
    /// The pointer went further than a click does.
    moved: bool,
    /// The pointer may be moved: a remote session's reports where the far one is, and putting it
    /// elsewhere would read as a jump.
    warp: bool,
    hidden: bool,
    _deactivated: Subscription,
}

impl CameraDrag {
    /// Starts a drag from a mouse press in the view at `bounds` (window pixels: x, y, width,
    /// height). It ends with [`listener`]'s release or when the window is no longer in front.
    pub fn begin<V: DragCamera>(
        v: &mut V,
        button: MouseButton,
        bounds: [f32; 4],
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        // A drag with another button gives the pointer back first.
        *v.camera_drag() = None;
        let scale = window.scale_factor();
        let mut origin = POINT::default();
        let mut at = POINT::default();
        // SAFETY: plain queries; the out-pointers are locals. The window captures the mouse on
        // every press, so the capture is the window pressed in.
        let (hwnd, warp) = unsafe {
            let hwnd = GetCapture();
            if hwnd.is_invalid()
                || !ClientToScreen(hwnd, &mut origin).as_bool()
                || GetCursorPos(&mut at).is_err()
            {
                return;
            }
            (hwnd, GetSystemMetrics(SM_REMOTESESSION) == 0)
        };
        let [x, y, w, h] = bounds;
        let view = RECT {
            left: origin.x + (x * scale).ceil() as i32,
            top: origin.y + (y * scale).ceil() as i32,
            right: origin.x + ((x + w) * scale) as i32,
            bottom: origin.y + ((y + h) * scale) as i32,
        };
        let deactivated = cx.observe_window_activation(window, |v, window, _| {
            if !window.is_window_active() {
                *v.camera_drag() = None;
            }
        });
        // SAFETY: the rectangle is a local, read during the call.
        let _ = unsafe { ClipCursor(Some(&view)) };
        *v.camera_drag() = Some(Self {
            button,
            hwnd,
            view,
            scale,
            start: at,
            last: at,
            moved: false,
            warp,
            hidden: false,
            _deactivated: deactivated,
        });
    }

    /// Whether the press has become a drag.
    pub fn moved(&self) -> bool {
        self.moved
    }

    fn in_front(&self) -> bool {
        // SAFETY: a plain query.
        unsafe { GetForegroundWindow() == self.hwnd }
    }

    /// How far the pointer went since the last call, in logical pixels.
    fn step(&mut self) -> Point<Pixels> {
        let mut at = POINT::default();
        // The pointer itself is read, not the event: events from before it was put back to the
        // middle may still be queued.
        // SAFETY: the out-pointer is a local.
        if unsafe { GetCursorPos(&mut at) }.is_err() {
            return Point::default();
        }
        let d = point(
            px((at.x - self.last.x) as f32 / self.scale),
            px((at.y - self.last.y) as f32 / self.scale),
        );
        self.last = at;
        if !self.moved {
            let far = (at.x - self.start.x).abs() + (at.y - self.start.y).abs();
            self.moved = far as f32 >= CLICK_SLOP * self.scale;
        }
        if self.moved && self.warp {
            if !self.hidden {
                self.hidden = true;
                // SAFETY: changes this thread's display count; undone once, in `drop`.
                unsafe { ShowCursor(false) };
            }
            if near_edge(&self.view, at) {
                let mid = middle(&self.view);
                // SAFETY: no pointers.
                if unsafe { SetCursorPos(mid.x, mid.y) }.is_ok() {
                    self.last = mid;
                }
            }
        }
        d
    }
}

impl Drop for CameraDrag {
    fn drop(&mut self) {
        // SAFETY: no pointers; the display count is raised only if `step` lowered it.
        unsafe {
            let _ = ClipCursor(None);
            if self.hidden {
                // Another program's pointer is left where it is.
                if self.in_front() {
                    let _ = SetCursorPos(self.start.x, self.start.y);
                }
                ShowCursor(true);
            }
        }
    }
}

fn middle(r: &RECT) -> POINT {
    POINT { x: r.left + (r.right - r.left) / 2, y: r.top + (r.bottom - r.top) / 2 }
}

/// Whether `p` is in the outer quarter of `r` on any side, or outside it.
fn near_edge(r: &RECT, p: POINT) -> bool {
    let (mx, my) = ((r.right - r.left) / 4, (r.bottom - r.top) / 4);
    p.x < r.left + mx || p.x > r.right - mx || p.y < r.top + my || p.y > r.bottom - my
}

/// Follows the drag, for a child of the view: it hears the mouse ahead of whatever lies over the
/// view, as the hidden pointer passes under panels.
pub fn listener<V: DragCamera>(cx: &mut Context<V>) -> impl IntoElement + use<V> {
    let view = cx.weak_entity();
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let moving = view.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let _ = moving.update(cx, |v, cx| {
                    let Some(drag) = v.camera_drag().as_mut() else { return };
                    // The release went to another window, or that window is in front now.
                    if e.pressed_button.is_none() || !drag.in_front() {
                        *v.camera_drag() = None;
                        return;
                    }
                    let (button, d) = (drag.button, drag.step());
                    cx.stop_propagation();
                    if d != Point::default() {
                        v.dragged(button, d, window, cx);
                    }
                });
            });
            window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let _ = view.update(cx, |v, _| {
                    if v.camera_drag().as_ref().is_some_and(|d| d.button == e.button) {
                        *v.camera_drag() = None;
                    }
                });
            });
        },
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_goes_back_before_an_edge() {
        let r = RECT { left: -800, top: 100, right: 0, bottom: 500 };
        let mid = middle(&r);
        assert_eq!((mid.x, mid.y), (-400, 300));
        assert!(!near_edge(&r, mid));
        for (x, y) in [(-799, 300), (-1, 300), (-400, 101), (-400, 499), (50, 300)] {
            assert!(near_edge(&r, POINT { x, y }), "{x} {y}");
        }
    }
}
