//! The session log: one file per run under the logs folder, written by the `log` macros from
//! every crate, with panics and native crashes recorded so a run can be inspected afterwards.
//!
//! A panic writes its message, thread and backtrace. A native crash (an access violation in a
//! driver or in unsafe code) writes the exception code and address, then a minidump beside the
//! log. So does a corrupted heap, and a thread that hangs. An allocation that fails writes its
//! size, since the process ends right after. A run the log of which ends without "closing" and
//! without any of these was ended from outside.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

struct FileLog {
    file: Mutex<File>,
    started: std::time::Instant,
}

static LOG: OnceLock<FileLog> = OnceLock::new();
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// How many session logs and dumps to keep.
const KEEP: usize = 20;

/// UTC date and time from a Unix time: (year, month, day, hour, minute, second).
fn civil(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + (m <= 2) as i64;
    (y, m, d, (rem / 3600) as u32, (rem / 60 % 60) as u32, (rem % 60) as u32)
}

fn stamp() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let (y, mo, d, h, mi, s) = civil(now.as_secs());
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

impl log::Log for FileLog {
    fn enabled(&self, m: &log::Metadata<'_>) -> bool {
        m.level() <= log::Level::Info || m.target().starts_with("athanor")
    }

    fn log(&self, r: &log::Record<'_>) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let t = self.started.elapsed().as_secs_f64();
        let thread = std::thread::current();
        let line = format!(
            "{t:10.3} {:5} [{}] {}: {}\n",
            r.level(),
            thread.name().unwrap_or("?"),
            r.target(),
            r.args()
        );
        if let Ok(mut f) = self.file.lock() {
            let _ = f.write_all(line.as_bytes());
            if r.level() <= log::Level::Warn {
                let _ = f.flush();
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut f) = self.file.lock() {
            let _ = f.flush();
        }
    }
}

/// Writes a line straight to the file, flushed: for crash paths, where the logger may not run.
fn raw(line: &str) {
    if let Some(l) = LOG.get() {
        // A crash may happen while the lock is held; never wait for it.
        if let Ok(mut f) = l.file.try_lock() {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
    }
}

/// Deletes all but the newest `KEEP` files that start with `prefix`.
fn prune(dir: &Path, prefix: &str) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(prefix)))
        .collect();
    files.sort();
    let n = files.len().saturating_sub(KEEP);
    for p in &files[..n] {
        let _ = std::fs::remove_file(p);
    }
}

/// Starts the session log in `dir`, installs the panic hook and the crash handler. Returns the
/// log file's path. Safe to call more than once; later calls do nothing.
pub fn init(dir: &Path) -> Option<PathBuf> {
    if LOG.get().is_some() {
        return None;
    }
    std::fs::create_dir_all(dir).ok()?;
    prune(dir, "athanor-");
    // Logs from before the rename.
    prune(dir, "rcodewalker-");
    prune(dir, "crash-");
    prune(dir, "hang-");
    let path = dir.join(format!("athanor-{}.log", stamp()));
    let file = File::create(&path).ok()?;
    let _ = DIR.set(dir.to_path_buf());
    let _ = LOG.set(FileLog { file: Mutex::new(file), started: std::time::Instant::now() });
    let _ = log::set_logger(LOG.get()?);
    log::set_max_level(log::LevelFilter::Debug);
    log::info!(
        "Athanor {} on {} {}, {} threads",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get())
    );

    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let bt = std::backtrace::Backtrace::force_capture();
        raw(&format!("PANIC on thread {}: {info}\n{bt}\n", thread.name().unwrap_or("?")));
        prev(info);
    }));
    #[cfg(windows)]
    crash::install();
    Some(path)
}

/// The folder the logs go to, once [`init`] has run.
pub fn dir() -> Option<&'static Path> {
    DIR.get().map(PathBuf::as_path)
}

/// What a thread is at, for the watchdog: a thread that stays at one step for seconds hangs.
#[derive(Debug)]
pub struct Beat {
    name: &'static str,
    step: Mutex<Option<(&'static str, std::time::Instant)>>,
}

impl Beat {
    pub const fn new(name: &'static str) -> Self {
        Self { name, step: Mutex::new(None) }
    }
}

/// Notes that `b`'s thread starts on `step`.
#[inline]
pub fn beat(b: &'static Beat, step: &'static str) {
    *b.step.lock().unwrap_or_else(|e| e.into_inner()) = Some((step, std::time::Instant::now()));
    static KNOWN: Mutex<Vec<&'static Beat>> = Mutex::new(Vec::new());
    static WATCH: std::sync::Once = std::sync::Once::new();
    thread_local!(static SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if SEEN.replace(true) {
        return;
    }
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).push(b);
    #[cfg(windows)]
    WATCH.call_once(|| {
        let _ = std::thread::Builder::new().name("watchdog".into()).spawn(|| crash::watch(&KNOWN));
    });
}

/// Notes that `b`'s thread waits for something that may rightly never come.
#[inline]
pub fn rest(b: &'static Beat) {
    *b.step.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The system allocator, but an allocation that fails is written to the log: the process ends
/// at once after it, past every handler.
#[derive(Debug)]
pub struct Allocator;

#[cold]
fn failed(size: usize) {
    // No allocation here: the line is built on the stack.
    let mut buf = [0u8; 96];
    let mut at = &mut buf[..];
    let _ = writeln!(at, "OUT OF MEMORY: an allocation of {size} bytes failed");
    let left = at.len();
    let n = buf.len() - left;
    if let Some(l) = LOG.get()
        && let Ok(mut f) = l.file.try_lock()
    {
        let _ = f.write_all(&buf[..n]);
    }
}

// SAFETY: every call goes to the system allocator unchanged.
unsafe impl std::alloc::GlobalAlloc for Allocator {
    #[inline]
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        let p = unsafe { std::alloc::System.alloc(l) };
        if p.is_null() {
            failed(l.size());
        }
        p
    }
    #[inline]
    unsafe fn alloc_zeroed(&self, l: std::alloc::Layout) -> *mut u8 {
        let p = unsafe { std::alloc::System.alloc_zeroed(l) };
        if p.is_null() {
            failed(l.size());
        }
        p
    }
    #[inline]
    unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, n: usize) -> *mut u8 {
        let p = unsafe { std::alloc::System.realloc(p, l, n) };
        if p.is_null() {
            failed(n);
        }
        p
    }
    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(p, l) }
    }
}

#[cfg(windows)]
mod crash {
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering};

    use windows::Win32::Foundation::{
        CloseHandle, EXCEPTION_ACCESS_VIOLATION, EXCEPTION_STACK_OVERFLOW, GENERIC_WRITE, HANDLE,
        HWND, LPARAM, STATUS_HEAP_CORRUPTION,
    };
    use windows::Win32::Storage::FileSystem::{
        CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE,
    };
    use windows::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION,
        MiniDumpWithThreadInfo, MiniDumpWriteDump, SetUnhandledExceptionFilter,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
        GetThreadDescription, INFINITE, OpenThread, SetEvent, THREAD_QUERY_LIMITED_INFORMATION,
        WaitForSingleObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, IsHungAppWindow, IsWindowVisible,
    };
    use windows::core::{BOOL, HSTRING};

    /// The crash being written: its record and thread, handed to the crash thread, which has a
    /// whole stack to write with where the crashed one may have none left.
    static RECORD: AtomicUsize = AtomicUsize::new(0);
    static THREAD: AtomicU32 = AtomicU32::new(0);
    static WANTED: AtomicIsize = AtomicIsize::new(0);
    static WRITTEN: AtomicIsize = AtomicIsize::new(0);
    static BUSY: AtomicBool = AtomicBool::new(false);
    /// The thread that installed the handlers: the window's.
    static MAIN: AtomicU32 = AtomicU32::new(0);

    pub fn install() {
        // SAFETY: plain event creation; process-wide handlers that only hand the record on.
        unsafe {
            MAIN.store(GetCurrentThreadId(), Ordering::Relaxed);
            if let (Ok(a), Ok(b)) =
                (CreateEventW(None, false, false, None), CreateEventW(None, false, false, None))
            {
                WANTED.store(a.0 as isize, Ordering::Release);
                WRITTEN.store(b.0 as isize, Ordering::Release);
                let _ = std::thread::Builder::new().name("crash".into()).spawn(write_crashes);
            }
            SetUnhandledExceptionFilter(Some(filter));
            AddVectoredExceptionHandler(0, Some(vectored));
        }
    }

    /// Waits for a crash, and writes it.
    fn write_crashes() {
        loop {
            // SAFETY: the event lives as long as the process; the record is valid while the
            // crashed thread waits in `hand_over`.
            unsafe {
                WaitForSingleObject(HANDLE(WANTED.load(Ordering::Acquire) as *mut _), INFINITE);
                let info = RECORD.load(Ordering::Acquire) as *const EXCEPTION_POINTERS;
                let r = &*(*info).ExceptionRecord;
                let code = r.ExceptionCode;
                let what = match code {
                    EXCEPTION_ACCESS_VIOLATION => " (access violation)",
                    EXCEPTION_STACK_OVERFLOW => " (stack overflow)",
                    STATUS_HEAP_CORRUPTION => " (heap corruption)",
                    _ => "",
                };
                let tid = THREAD.load(Ordering::Acquire);
                super::raw(&format!(
                    "CRASH: exception {:#010x}{what} at {:#x} on thread {}\n",
                    code.0 as u32,
                    r.ExceptionAddress as usize,
                    thread_name(tid)
                ));
                dump("crash", Some((tid, info)));
                let _ = SetEvent(HANDLE(WRITTEN.load(Ordering::Acquire) as *mut _));
            }
        }
    }

    fn thread_name(tid: u32) -> String {
        // SAFETY: a handle opened and closed here, and a name the system allocated.
        unsafe {
            let Ok(h) = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, tid) else {
                return tid.to_string();
            };
            let name = GetThreadDescription(h).ok().and_then(|p| p.to_string().ok());
            let _ = CloseHandle(h);
            name.filter(|n| !n.is_empty()).unwrap_or_else(|| tid.to_string())
        }
    }

    /// Has the crash thread write this thread's exception, and waits for it.
    fn hand_over(info: *const EXCEPTION_POINTERS) {
        let (wanted, written) = (WANTED.load(Ordering::Acquire), WRITTEN.load(Ordering::Acquire));
        // One is enough: a second thread crashing meanwhile is a consequence of the first.
        if wanted == 0 || BUSY.swap(true, Ordering::AcqRel) {
            return;
        }
        // SAFETY: events that live as long as the process.
        unsafe {
            RECORD.store(info as usize, Ordering::Release);
            THREAD.store(GetCurrentThreadId(), Ordering::Release);
            let _ = SetEvent(HANDLE(wanted as *mut _));
            WaitForSingleObject(HANDLE(written as *mut _), 20_000);
        }
    }

    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        hand_over(info);
        // EXCEPTION_CONTINUE_SEARCH: let the system end the process as it would have.
        0
    }

    /// A corrupted heap ends the process without asking the filter; only a vectored handler
    /// sees it. A stack that has run out is taken here too, while some of it is left. Everything else is left to its own handlers.
    unsafe extern "system" fn vectored(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes a valid record.
        let code = unsafe { (*(*info).ExceptionRecord).ExceptionCode };
        if code == STATUS_HEAP_CORRUPTION || code == EXCEPTION_STACK_OVERFLOW {
            hand_over(info);
        }
        0
    }

    /// Writes a minidump beside the log, with every thread's stack.
    fn dump(kind: &str, crash: Option<(u32, *const EXCEPTION_POINTERS)>) {
        let Some(dir) = super::dir() else { return };
        let path = dir.join(format!("{kind}-{}.dmp", super::stamp()));
        // SAFETY: plain file creation and a dump of this process, with the crashed thread's
        // exception when there is one.
        unsafe {
            let Ok(h) = CreateFileW(
                &HSTRING::from(path.as_os_str()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                None,
            ) else {
                return;
            };
            let ex = crash.map(|(tid, info)| MINIDUMP_EXCEPTION_INFORMATION {
                ThreadId: tid,
                ExceptionPointers: info as *mut _,
                ClientPointers: false.into(),
            });
            let ok = MiniDumpWriteDump(
                GetCurrentProcess(),
                GetCurrentProcessId(),
                h,
                MiniDumpWithThreadInfo,
                ex.as_ref().map(|e| e as *const _),
                None,
                None,
            );
            let _ = CloseHandle(h);
            super::raw(&format!(
                "{kind} dump {}: {}\n",
                if ok.is_ok() { "written to" } else { "failed at" },
                path.display()
            ));
        }
    }

    /// Looks every second for a thread that has been at one step for ten, and for a window that
    /// has stopped answering; writes the first of each to the log, with a dump of the threads.
    pub fn watch(known: &std::sync::Mutex<Vec<&'static super::Beat>>) {
        let mut dumped = false;
        let mut hung = Vec::new();
        let mut window_hung = false;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let mut now = Vec::new();
            for b in known.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                let step = *b.step.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((step, since)) = step
                    && since.elapsed().as_secs() >= 10
                {
                    now.push(b.name);
                    if !hung.contains(&b.name) {
                        log::error!(
                            "HANG: the {} thread has been {step} for {:.0} s",
                            b.name,
                            since.elapsed().as_secs_f32()
                        );
                    }
                }
            }
            let mut any = false;
            // SAFETY: the callback only writes to `any`, which outlives the call.
            unsafe {
                let _ = EnumThreadWindows(
                    MAIN.load(Ordering::Relaxed),
                    Some(is_hung),
                    LPARAM(&raw mut any as isize),
                );
            }
            if any && !window_hung {
                log::error!("HANG: the window has stopped answering");
            } else if window_hung && !any {
                log::warn!("the window answers again");
            }
            let new = (any && !window_hung) || now.iter().any(|n| !hung.contains(n));
            if new && !dumped {
                dumped = true;
                dump("hang", None);
            }
            (hung, window_hung) = (now, any);
        }
    }

    unsafe extern "system" fn is_hung(w: HWND, out: LPARAM) -> BOOL {
        // SAFETY: plain queries of a window; `out` is `watch`'s local.
        unsafe {
            if IsWindowVisible(w).as_bool() && IsHungAppWindow(w).as_bool() {
                *(out.0 as *mut bool) = true;
            }
        }
        true.into()
    }
}
