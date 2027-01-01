use std::alloc::{Layout, alloc_zeroed, handle_alloc_error};

/// A zeroed `Box<T>` built on the heap directly, for tables too large for the stack.
///
/// # Safety
/// `T` must be valid when every byte is zero (plain integer arrays).
pub(crate) unsafe fn zeroed_box<T>() -> Box<T> {
    let layout = Layout::new::<T>();
    // SAFETY: the layout is non-zero for every table this is used with, and the caller
    // guarantees all-zero is a valid `T`.
    unsafe {
        let ptr = alloc_zeroed(layout) as *mut T;
        if ptr.is_null() {
            handle_alloc_error(layout);
        }
        Box::from_raw(ptr)
    }
}

#[inline(always)]
pub(crate) fn le_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
