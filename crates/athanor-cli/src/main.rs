//! `ath`: the console front end. GUI modes start the app next to it.

use std::process::ExitCode;

fn main() -> ExitCode {
    // SAFETY: nothing has started a thread yet.
    unsafe { athanor_settings::adopt_old_env() };
    match athanor_cli::run(std::env::args_os()) {
        athanor_cli::Outcome::Done(code) => code,
        athanor_cli::Outcome::Gui(..) => {
            let app = std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(|d| d.join("athanor.exe")));
            match app.filter(|a| a.is_file()) {
                Some(app) => {
                    let args: Vec<_> = std::env::args_os().skip(1).collect();
                    match std::process::Command::new(app).args(args).spawn() {
                        Ok(_) => ExitCode::SUCCESS,
                        Err(e) => {
                            eprintln!("error: starting athanor.exe: {e}");
                            ExitCode::FAILURE
                        }
                    }
                }
                None => {
                    eprintln!("error: athanor.exe is not next to ath.exe");
                    ExitCode::FAILURE
                }
            }
        }
    }
}
