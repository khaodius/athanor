//! Editing archives on disk: new, pack, add, remove, rename, make folders and defragment, as
//! the RPF Explorer's edit mode does. Paths run into archives inside archives as they do for
//! reading; the outermost archive file is rewritten packed.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use athanor_rpf::{Encryption, File, Tree};

use crate::vfs::{Ctx, split};

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("rpf.tmp");
    std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

fn encryption(aes: bool) -> Encryption {
    if aes { Encryption::Aes } else { Encryption::Open }
}

/// Reads the archive file at `disk`, applies `f` to the tree for the path inside it (opening
/// archives inside on the way), and writes the file back.
fn edit(ctx: &Ctx, input: &str, f: impl FnOnce(&mut Tree, &str, &Ctx) -> Result<()>) -> Result<()> {
    let s = split(ctx, input)?;
    let data = std::fs::read(&s.disk).with_context(|| format!("reading {}", s.disk.display()))?;
    let name = s.disk.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let a = ctx.parse(&data, &name)?;
    let was_ng = a.encryption() == Encryption::Ng;
    let keys = ctx.loaded_keys();
    let mut tree = Tree::from_archive(&a, keys).or_else(|e| match e {
        athanor_rpf::WriteError::Read(athanor_rpf::Error::NeedKeys(_)) => {
            Tree::from_archive(&a, Some(ctx.keys()?)).map_err(anyhow::Error::from)
        }
        e => Err(e.into()),
    })?;
    let (inner, rest) = descend(ctx, &mut tree, &s.inner)?;
    f(inner, &rest, ctx)?;
    let keys = if tree.encryption == Encryption::Aes { Some(ctx.keys()?) } else { None };
    let bytes = tree.write(keys)?;
    drop(a);
    write_atomic(&s.disk, &bytes)?;
    if was_ng && !ctx.quiet {
        eprintln!("{} was NG encrypted and is now OPEN, as editing requires", s.disk.display());
    }
    Ok(())
}

/// Steps into archives named along `parts`; returns the innermost tree and the path left in it.
fn descend<'t, 'a>(
    ctx: &Ctx,
    tree: &'t mut Tree<'a>,
    parts: &[String],
) -> Result<(&'t mut Tree<'a>, String)> {
    for i in 0..parts.len() {
        let here = parts[..=i].join("\\");
        let is_archive =
            tree.file(&here).is_some_and(|f| {
                f.name.to_ascii_lowercase().ends_with(".rpf")
                    && matches!(f.data, athanor_rpf::Data::Binary { compressed: false, .. })
            }) || matches!(tree.file(&here).map(|f| &f.data), Some(athanor_rpf::Data::Archive(_)));
        if is_archive {
            let keys = match ctx.loaded_keys() {
                Some(k) => Some(k),
                None => ctx.keys().ok(),
            };
            let inner = tree.open_archive(&here, keys)?;
            return descend(ctx, inner, &parts[i + 1..]);
        }
    }
    Ok((tree, parts.join("\\")))
}

/// Adds a local file, or a folder's files under a folder of its name.
fn add_local(tree: &mut Tree, dir: &str, local: &Path) -> Result<usize> {
    let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if local.is_dir() {
        let sub = if dir.is_empty() { name } else { format!("{dir}\\{name}") };
        tree.create_dir(&sub)?;
        let mut n = 0;
        let mut kids: Vec<PathBuf> =
            std::fs::read_dir(local)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
        kids.sort();
        for k in kids {
            n += add_local(tree, &sub, &k)?;
        }
        return Ok(n);
    }
    let bytes = std::fs::read(local).with_context(|| format!("reading {}", local.display()))?;
    tree.add(dir, File::from_contents(&name, bytes))?;
    Ok(1)
}

pub fn new(path: &Path, aes: bool, ctx: &Ctx) -> Result<()> {
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    let t = Tree { encryption: encryption(aes), ..Tree::new() };
    let keys = if aes { Some(ctx.keys()?) } else { None };
    write_atomic(path, &t.write(keys)?)
}

pub fn pack(folder: &Path, out: &Path, aes: bool, ctx: &Ctx) -> Result<()> {
    if !folder.is_dir() {
        bail!("{} is not a folder", folder.display());
    }
    let mut t = Tree { encryption: encryption(aes), ..Tree::new() };
    let mut n = 0;
    let mut kids: Vec<PathBuf> =
        std::fs::read_dir(folder)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
    kids.sort();
    for k in kids {
        n += add_local(&mut t, "", &k)?;
    }
    let keys = if aes { Some(ctx.keys()?) } else { None };
    write_atomic(out, &t.write(keys)?)?;
    if !ctx.quiet {
        eprintln!("packed {n} files into {}", out.display());
    }
    Ok(())
}

pub fn add(ctx: &Ctx, target: &str, files: &[PathBuf]) -> Result<()> {
    edit(ctx, target, |t, dir, ctx| {
        let mut n = 0;
        for f in files {
            n += add_local(t, dir, f)?;
        }
        if !ctx.quiet {
            eprintln!("added {n} files");
        }
        Ok(())
    })
}

pub fn remove(ctx: &Ctx, paths: &[String]) -> Result<()> {
    for p in paths {
        edit(ctx, p, |t, rest, _| {
            if rest.is_empty() {
                bail!("{p} names an archive, not an entry in one");
            }
            Ok(t.delete(rest)?)
        })?;
    }
    Ok(())
}

pub fn rename(ctx: &Ctx, path: &str, new_name: &str) -> Result<()> {
    edit(ctx, path, |t, rest, _| {
        if rest.is_empty() {
            bail!("{path} names an archive, not an entry in one");
        }
        Ok(t.rename(rest, new_name)?)
    })
}

pub fn mkdir(ctx: &Ctx, path: &str) -> Result<()> {
    edit(ctx, path, |t, rest, _| {
        t.create_dir(rest)?;
        Ok(())
    })
}

pub fn defrag(ctx: &Ctx, path: &Path) -> Result<()> {
    let before = std::fs::metadata(path)?.len();
    edit(ctx, &path.to_string_lossy(), |_, _, _| Ok(()))?;
    let after = std::fs::metadata(path)?.len();
    if !ctx.quiet {
        eprintln!("{}: {before} bytes to {after}", path.display());
    }
    Ok(())
}
