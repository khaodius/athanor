//! Read-only file mappings through Win32.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_RANDOM_ACCESS, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileSizeEx, OPEN_EXISTING,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY,
    PrefetchVirtualMemory, UnmapViewOfFile, WIN32_MEMORY_RANGE_ENTRY,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// A whole file mapped read-only. The game, a mod manager or another tool may hold the same
/// archive open, so every share mode is granted.
pub struct Mapping {
    ptr: *const u8,
    len: usize,
    file: HANDLE,
    map: HANDLE,
}

// SAFETY: the view is read-only and lives until drop; the handles are process-wide.
unsafe impl Send for Mapping {}
// SAFETY: as above; shared access never mutates the view.
unsafe impl Sync for Mapping {}

impl Mapping {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` is NUL-terminated and outlives the call; every handle is checked and
        // owned by the returned value.
        unsafe {
            let file = CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_RANDOM_ACCESS,
                std::ptr::null_mut(),
            );
            if file == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let mut size = 0i64;
            if GetFileSizeEx(file, &mut size) == 0 {
                let e = std::io::Error::last_os_error();
                CloseHandle(file);
                return Err(e);
            }
            let len = size as usize;
            if len == 0 {
                return Ok(Self {
                    ptr: std::ptr::NonNull::dangling().as_ptr(),
                    len,
                    file,
                    map: std::ptr::null_mut(),
                });
            }
            let map =
                CreateFileMappingW(file, std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null());
            if map.is_null() {
                let e = std::io::Error::last_os_error();
                CloseHandle(file);
                return Err(e);
            }
            let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0);
            if view.Value.is_null() {
                let e = std::io::Error::last_os_error();
                CloseHandle(map);
                CloseHandle(file);
                return Err(e);
            }
            Ok(Self { ptr: view.Value as *const u8, len, file, map })
        }
    }

    #[inline]
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the view covers `len` readable bytes until `self` drops.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// Asks the kernel to page in a range ahead of use, in one batched I/O instead of one fault
    /// per 4 KiB page.
    pub fn prefetch(&self, start: usize, len: usize) {
        if start >= self.len || len == 0 {
            return;
        }
        let len = len.min(self.len - start);
        let range = WIN32_MEMORY_RANGE_ENTRY {
            VirtualAddress: self.ptr.wrapping_add(start) as *mut c_void,
            NumberOfBytes: len,
        };
        // SAFETY: the range lies inside the live view; the call is advisory.
        unsafe {
            PrefetchVirtualMemory(GetCurrentProcess(), 1, &range, 0);
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: each handle and the view were created in `open` and are released once.
        unsafe {
            if !self.map.is_null() {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr as *mut c_void });
                CloseHandle(self.map);
            }
            CloseHandle(self.file);
        }
    }
}
