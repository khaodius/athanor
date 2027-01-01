//! The screen pixel under the pointer and the state of the left button, read from Win32 for the
//! eyedropper.

/// The color under the pointer as 0xRRGGBB, or `None` when it cannot be read.
pub fn under_pointer() -> Option<u32> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{CLR_INVALID, GetDC, GetPixel, ReleaseDC};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    // SAFETY: the screen's device context is taken and given back here, and the out-pointer is
    // a local.
    unsafe {
        let mut p = POINT::default();
        GetCursorPos(&mut p).ok()?;
        let dc = GetDC(None);
        if dc.is_invalid() {
            return None;
        }
        let c = GetPixel(dc, p.x, p.y);
        ReleaseDC(None, dc);
        if c.0 == CLR_INVALID {
            return None;
        }
        // COLORREF is 0x00BBGGRR.
        let (r, g, b) = (c.0 & 0xFF, (c.0 >> 8) & 0xFF, (c.0 >> 16) & 0xFF);
        Some((r << 16) | (g << 8) | b)
    }
}

/// Whether the left mouse button is down anywhere on the system.
pub fn left_button_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    // SAFETY: reads the global key state; no pointers are involved.
    unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0 }
}
