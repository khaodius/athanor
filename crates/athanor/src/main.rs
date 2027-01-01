//! Athanor: GTA V world viewer, map editor and archive explorer.
//!
//! The same binary takes every `ath` command; with none, or with a window's name (`world`,
//! `explorer`, `project`, `vehicles`, `peds`, `menu`), it opens that window as CodeWalker does.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod actors;
mod app;
mod explorer;
mod fivem;
mod project;
mod state;
mod tools;
mod ui;
mod update;
mod world;

use std::process::ExitCode;

#[global_allocator]
static ALLOCATOR: athanor_render::log::Allocator = athanor_render::log::Allocator;

fn main() -> ExitCode {
    // SAFETY: nothing has started a thread yet.
    unsafe { athanor_settings::adopt_old_env() };
    // The session log, the panic hook and crash dumps come first, so nothing escapes them.
    if let Some(paths) = athanor_settings::Paths::detect() {
        athanor_render::log::init(&paths.logs());
    }
    // A GUI-subsystem process has no console; reattach to the one it was started from, if any,
    // so commands print where they were typed. Started from Explorer there is none, and this is
    // a no-op.
    // SAFETY: a plain Win32 call with no pointers.
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    match athanor_cli::run(std::env::args_os()) {
        athanor_cli::Outcome::Done(code) => code,
        athanor_cli::Outcome::Gui(mode, arg) => {
            // The uninstaller looks for this name, to ask for Athanor to be closed first. The
            // handle stays open until the process ends.
            // SAFETY: a plain Win32 call with a static name.
            unsafe {
                use windows::Win32::System::Threading::CreateMutexW;
                let _ = CreateMutexW(None, false, windows::core::w!("AthanorRunning"));
            }
            app::run(mode, arg);
            ExitCode::SUCCESS
        }
    }
}
