//! Extracting files and whole folders out of the index, on every core.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rayon::prelude::*;

use crate::explorer::index::{DISK, Index, Kind};

#[derive(Debug, Default)]
pub struct Progress {
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub bytes: AtomicU64,
    pub failed: AtomicU64,
    pub cancel: AtomicBool,
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Resources as RSC7 files rather than inflated pages.
    pub standalone: bool,
    /// Archives inside archives become folders of their contents rather than `.rpf` files.
    pub expand_archives: bool,
    /// Folders under the selection keep their place under the target.
    pub keep_paths: bool,
}

/// Every file to write: the node and its path relative to the target folder.
fn plan(ix: &Index, picked: &[u32], opts: Options) -> Vec<(u32, PathBuf)> {
    let mut out = Vec::new();
    for &id in picked {
        let name = ix.name(id).into_owned();
        let n = ix.node(id);
        let expands = n.kind == Kind::DiskFolder
            || n.kind == Kind::Folder
            || (n.kind == Kind::Archive && (opts.expand_archives || n.archive == DISK));
        if !expands {
            out.push((id, PathBuf::from(name)));
            continue;
        }
        let mut stack = vec![(id, PathBuf::from(&name))];
        while let Some((dir, rel)) = stack.pop() {
            for &c in ix.children(dir) {
                let cn = ix.node(c);
                let cname = ix.name(c);
                let crel = if opts.keep_paths {
                    rel.join(cname.as_ref())
                } else {
                    PathBuf::from(cname.as_ref())
                };
                let descend = matches!(cn.kind, Kind::DiskFolder | Kind::Folder)
                    || (cn.kind == Kind::Archive && opts.expand_archives);
                if descend {
                    stack.push((c, crel));
                } else {
                    out.push((c, crel));
                }
            }
        }
    }
    out
}

/// Writes `picked` under `target`. Returns the errors, one line each.
pub fn run(
    ix: &Arc<Index>,
    picked: &[u32],
    target: &Path,
    opts: Options,
    p: &Progress,
) -> Vec<String> {
    let files = plan(ix, picked, opts);
    p.total.store(files.len() as u64, Ordering::Relaxed);
    // Folders first, once each, so workers do not race to create them.
    let mut dirs: Vec<PathBuf> =
        files.iter().filter_map(|(_, r)| r.parent().map(|d| target.join(d))).collect();
    dirs.sort_unstable();
    dirs.dedup();
    let mut errors: Vec<String> = dirs
        .iter()
        .filter_map(|d| std::fs::create_dir_all(d).err().map(|e| format!("{}: {e}", d.display())))
        .collect();
    let failed: Vec<String> = files
        .par_iter()
        .filter_map(|(id, rel)| {
            if p.cancel.load(Ordering::Relaxed) {
                return None;
            }
            let out = target.join(rel);
            let r = ix.read(*id, opts.standalone).and_then(|data| {
                p.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                std::fs::write(&out, &data).map_err(|e| e.to_string())
            });
            p.done.fetch_add(1, Ordering::Relaxed);
            r.err().map(|e| {
                p.failed.fetch_add(1, Ordering::Relaxed);
                format!("{}: {e}", rel.display())
            })
        })
        .collect();
    errors.extend(failed);
    errors
}
