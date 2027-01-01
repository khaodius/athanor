//! "Export XML" and "Import XML", as CodeWalker's RPF Explorer has them: files to CodeWalker's
//! XML in a folder the person picks (textures as `.dds` in a folder named after each file), and
//! XML files back to binary, added to the folder on screen like any other import.

use std::path::{Path, PathBuf};

use gpui::{Context, PathPromptOptions, Window};

use super::ExplorerView;
use crate::explorer::edit::Op;

/// The extensions with an XML form here. PSO and RBF files are recognised by their contents.
const XML_EXTS: [&str; 12] =
    ["ymap", "ytyp", "ymt", "ymf", "ytd", "ybn", "ydr", "ydd", "yft", "ynd", "pso", "rbf"];

fn has_xml(name: &str) -> bool {
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("");
    XML_EXTS.iter().any(|x| ext.eq_ignore_ascii_case(x))
}

impl ExplorerView {
    /// Exports the selected files that have an XML form to a folder the person picks.
    pub(super) fn export_xml(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = self.index.clone() else { return };
        let picked: Vec<u32> = self
            .selected_nodes()
            .into_iter()
            .filter(|&id| !ix.node(id).kind.is_container() && has_xml(&ix.name(id)))
            .collect();
        if picked.is_empty() {
            self.edit_note = Some((
                false,
                "Select .ymap, .ytyp, .ymt, .ytd, .ybn, .ydr, .ydd or .yft files to export as XML."
                    .into(),
            ));
            cx.notify();
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Export XML here".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut dirs))) = rx.await else { return };
            let Some(dir) = dirs.pop() else { return };
            let job = cx.background_executor().spawn(async move {
                let mut done = 0usize;
                let mut errors: Vec<String> = Vec::new();
                for id in picked {
                    let name = ix.name(id).into_owned();
                    let res = ix.read(id, false).map_err(|e| e.to_string()).and_then(|data| {
                        let stem = Path::new(&name).file_stem().unwrap_or_default().to_owned();
                        let (xml, out) = athanor_xml::export(&name, &data, Some(&dir.join(stem)))
                            .map_err(|e| e.to_string())?;
                        std::fs::write(dir.join(out), xml).map_err(|e| e.to_string())
                    });
                    match res {
                        Ok(()) => done += 1,
                        Err(e) => errors.push(format!("{name}: {e}")),
                    }
                }
                (done, errors, dir)
            });
            let (done, errors, dir) = job.await;
            let _ = this.update(cx, |this, cx| {
                this.edit_note = Some(summary("Exported", done, &errors, &dir));
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks for XML files, builds each back into its binary file and imports those into the
    /// folder on screen. Textures come from the folder beside each XML file.
    pub(super) fn import_xml(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_edit(cx) {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Import XML".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            if paths.is_empty() {
                return;
            }
            let tmp = std::env::temp_dir().join(format!(
                "athanor_import_xml_{}_{}",
                std::process::id(),
                rand_tag()
            ));
            let out = tmp.clone();
            let job = cx.background_executor().spawn(async move {
                let _ = std::fs::create_dir_all(&out);
                let mut built: Vec<PathBuf> = Vec::new();
                let mut errors: Vec<String> = Vec::new();
                for p in paths {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
                    match athanor_xml::import_file(&p, Some(&out), None) {
                        Ok(f) => built.push(f),
                        Err(e) => errors.push(format!("{name}: {e}")),
                    }
                }
                (built, errors)
            });
            let (built, errors) = job.await;
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    if !errors.is_empty() {
                        this.edit_note = Some(summary("Built", built.len(), &errors, &tmp));
                        cx.notify();
                    }
                    if !built.is_empty() {
                        this.run_op(Op::Import(built), window, cx);
                    }
                })
            });
        })
        .detach();
    }
}

fn rand_tag() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

/// The status line after an export or import: how many went through, and which did not and why.
fn summary(verb: &str, done: usize, errors: &[String], dir: &Path) -> (bool, String) {
    let files = |n: usize| if n == 1 { "1 file".to_string() } else { format!("{n} files") };
    if errors.is_empty() {
        return (true, format!("{verb} {} to {}", files(done), dir.display()));
    }
    let first = &errors[0];
    let more =
        if errors.len() > 1 { format!(" (and {} more)", errors.len() - 1) } else { String::new() };
    (done > 0, format!("{verb} {}; {} failed. {first}{more}", files(done), errors.len()))
}
