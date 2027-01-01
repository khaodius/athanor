//! `ath update`: looks for a new version and installs it, as Settings > Updates does.

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;
use athanor_settings::{Paths, Settings};
use athanor_updater::{Applied, Updater};
use clap::Args;

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Only say whether there is a new version.
    #[arg(long)]
    pub check: bool,
    /// Read releases with the GitHub CLI's sign-in, for a private repository. Also on when the
    /// app's settings say so.
    #[arg(long)]
    pub github_cli: bool,
}

pub fn run(a: &UpdateArgs, quiet: bool) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    let updater = Updater::new(current);
    updater.clean_up();
    let cli = a.github_cli
        || Paths::detect()
            .and_then(|p| Settings::load(&p.settings_file()).ok())
            .is_some_and(|s| s.updates.github_cli);
    let Some(update) = updater.check(cli)? else {
        println!("Athanor {current} is up to date.");
        return Ok(());
    };
    println!("Athanor {} is available (this is {current}): {}", update.version, update.notes_url);
    if a.check {
        return Ok(());
    }
    let (done, stop) = (AtomicU64::new(0), AtomicBool::new(false));
    let show = !quiet && std::io::stderr().is_terminal();
    let downloaded = std::thread::scope(|s| {
        if show {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let n = done.load(Ordering::Relaxed);
                    eprint!("\rDownloading {}%", n * 100 / update.asset.size.max(1));
                    let _ = std::io::stderr().flush();
                    std::thread::sleep(Duration::from_millis(100));
                }
                eprintln!("\rDownloaded.      ");
            });
        }
        let r = updater.download(&update, cli, &done);
        stop.store(true, Ordering::Relaxed);
        r
    })?;
    match updater.install(&downloaded, false)? {
        Applied::Restart(_) => println!("Athanor {} is installed.", update.version),
        Applied::Quit => println!("Athanor {} is being installed.", update.version),
    }
    if !quiet {
        println!("An Athanor that is open keeps the old version until it restarts.");
    }
    Ok(())
}
