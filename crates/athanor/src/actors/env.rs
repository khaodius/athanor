//! What the ped and vehicle viewers read from: the game (the world view's when it has opened
//! it, else opened here as the world view would) and the active FiveM resources folder,
//! gathered into one catalog shared by every viewer window until reloaded.

use std::path::PathBuf;
use std::sync::Arc;

use athanor_actors::{Catalog, Note};
use athanor_game::GameFs;
use gpui::{App, Global, Task};

use crate::explorer::viewers::model_window::GameAssets;
use crate::state::state;

pub struct Env {
    pub fs: Option<Arc<GameFs>>,
    pub cat: Catalog,
    /// Why the game is not open, when it is not.
    pub game_error: Option<String>,
    pub fivem: Option<PathBuf>,
    pub ms: u64,
}

impl Env {
    pub fn fs(&self) -> Option<&GameFs> {
        self.fs.as_deref()
    }

    /// Everything the catalog noted, with the game's state first.
    pub fn notes(&self) -> Vec<Note> {
        let mut v = Vec::new();
        if let Some(e) = &self.game_error {
            v.push(Note {
                warning: true,
                text: format!(
                    "The game could not be opened ({e}); only FiveM resources are listed, and their models that use game textures draw grey"
                ),
            });
        }
        if self.fivem.is_none() {
            v.push(Note {
                warning: false,
                text: "No FiveM resources folder is active; open one on the FiveM page to list its addon peds and vehicles".into(),
            });
        }
        v.extend(self.cat.notes.iter().cloned());
        v.push(Note { warning: false, text: format!("Catalog built in {} ms", self.ms) });
        v
    }
}

struct Shared(Arc<Env>);

impl Global for Shared {}

/// The shared catalog if it is built for the folder now active.
pub fn current(cx: &App) -> Option<Arc<Env>> {
    let e = cx.try_global::<Shared>()?.0.clone();
    (e.fivem == athanor_fivem::workspace::active_root()).then_some(e)
}

pub fn store(env: Arc<Env>, cx: &mut App) {
    cx.set_global(Shared(env));
}

/// Builds the catalog off the main thread.
pub fn build(cx: &mut App) -> Task<Arc<Env>> {
    let assets = cx.try_global::<GameAssets>().map(|a| a.0.fs.clone());
    let w = state(cx).read(cx).settings.world.clone();
    let fivem = athanor_fivem::workspace::active_root();
    cx.background_executor().spawn(async move {
        let t = std::time::Instant::now();
        let (fs, game_error) = match assets {
            Some(fs) => (Some(fs), None),
            None => {
                let open = || -> anyhow::Result<GameFs> {
                    let dir = athanor_cli::game::find_game_dir(None)?;
                    let (keys, _) = athanor_cli::game::load_keys(Some(&dir), &Default::default())?;
                    let opts = athanor_game::OpenOptions {
                        mods: w.mods,
                        dlc: w.dlc,
                        dlc_level: w.dlc_level.clone(),
                    };
                    Ok(GameFs::open_with(&dir, keys, &opts)?)
                };
                match open() {
                    Ok(fs) => (Some(Arc::new(fs)), None),
                    Err(e) => (None, Some(format!("{e:#}"))),
                }
            }
        };
        let cat = Catalog::build(fs.as_deref(), fivem.as_deref());
        Arc::new(Env { fs, cat, game_error, fivem, ms: t.elapsed().as_millis() as u64 })
    })
}
