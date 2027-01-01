//! LOD and occluder generation from the editor: over the selected entity's map file, whole or
//! around the selection, on a worker thread. The files go to the project folder's `generated`
//! folder, never over the files in use, and what was done is logged line by line.

use std::path::PathBuf;

use athanor_formats::res::Resource;
use athanor_lod::generate::{
    OccluderKind, Settings, SourceMap, gather_schema, generate, required_types, with_project_types,
};
use athanor_lod::occlude::OccluderOptions;
use athanor_lod::source::GameModels;
use athanor_world::Assets;
use gpui::Context;

use super::WorldView;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum LodJob {
    /// The LOD hierarchy, with proxies and box occluders.
    Lods,
    /// Box occluders only.
    Occluders,
}

impl WorldView {
    /// Generates for the selected entity's map file: every entity in it, or only those within
    /// `radius` metres of the selection.
    pub(super) fn generate_lods(
        &mut self,
        job: LodJob,
        radius: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        let vp = self.viewport.read(cx);
        let Some(sel) = vp.selection() else {
            self.notice("Select an entity of the map file to generate for", cx);
            return;
        };
        let Some(assets) = vp.assets() else {
            self.notice("The world has not loaded yet", cx);
            return;
        };
        if sel.entity.interior_parts().is_some() {
            self.notice("Select an entity outside interiors: interiors keep their own LODs", cx);
            return;
        }
        if sel.unsaved {
            self.notice("Save first: generation reads the map file as saved", cx);
            return;
        }
        let out = crate::ui::viewport::project_dir(&self.state, cx).join("generated");
        let what = match job {
            LodJob::Lods => "LODs",
            LodJob::Occluders => "occluders",
        };
        self.notice(format!("Generating {what} for {}…", sel.ymap_name), cx);
        let centre = sel.fields.position;
        let ymap = sel.entity.ymap;
        let path = sel.ymap_path.clone();
        let name = sel.ymap_name.clone();
        let work = cx.background_executor().spawn(async move {
            run(&assets, ymap, path, &name, job, radius.map(|r| (centre, r)), out)
        });
        cx.spawn(async move |this, cx| {
            let text = match work.await {
                Ok(t) => t,
                Err(e) => format!("Generation failed: {e}"),
            };
            let _ = this.update(cx, |this, cx| this.notice(text, cx));
        })
        .detach();
    }
}

fn run(
    assets: &Assets,
    ymap: u32,
    path: Option<PathBuf>,
    name: &str,
    job: LodJob,
    within: Option<([f32; 3], f32)>,
    out: PathBuf,
) -> Result<String, String> {
    let fs = &*assets.fs;
    let res = match &path {
        Some(p) => {
            let bytes = std::fs::read(p).map_err(|e| format!("reading {}: {e}", p.display()))?;
            Resource::from_file(&bytes).map_err(|e| format!("{}: {e}", p.display()))?
        }
        None => {
            let f = assets.ymap_file(ymap).ok_or("the map file is not known")?;
            fs.resource(f).ok_or("the map file could not be read")?
        }
    };
    let stem = name.trim_end_matches(".ymap").to_ascii_lowercase();
    let world = with_project_types(fs, &assets.world);
    let occluders = Some((OccluderOptions::default(), OccluderKind::Boxes));
    let s = match job {
        LodJob::Lods => Settings { base: stem.clone(), occluders, ..Default::default() },
        LodJob::Occluders => Settings {
            base: stem.clone(),
            lod: None,
            occluders,
            write_obj: false,
            ..Default::default()
        },
    };
    let schema = gather_schema(fs, &world, &[&res], &required_types(&s));
    let maps = [SourceMap { name: stem.clone(), res }];
    let data = athanor_formats::map::MapData::from_ymap(&maps[0].res).ok_or("not a map file")?;
    let positions: Vec<[f32; 3]> = data.entities().map(|e| e.position()).collect();
    let select = |_: usize, e: usize| {
        within.is_none_or(|(c, r)| {
            positions
                .get(e)
                .is_some_and(|p| (0..3).map(|k| (p[k] - c[k]).powi(2)).sum::<f32>() <= r * r)
        })
    };
    let models = GameModels::new(fs, &world);
    let names = |h: u32| fs.name_of(h).map(str::to_owned);
    let g = generate(&maps, &names, &world, &models, &schema, &s, &select)?;
    let dir = out.join(&stem);
    for (n, bytes) in &g.files {
        let p = dir.join(n);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("creating {}: {e}", parent.display()))?;
        }
        std::fs::write(&p, bytes).map_err(|e| format!("writing {}: {e}", p.display()))?;
    }
    for n in &g.notes {
        log::info!(target: "athanor::lod", "{stem}: {n}");
    }
    Ok(format!(
        "{} files written to {}: {} entities under LODs, {} occluders. Details in the log",
        g.files.len(),
        dir.display(),
        g.hierarchy.linked(),
        g.occluders
    ))
}
