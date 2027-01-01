//! Paths that run from the file system into archives, and archives inside archives:
//! `C:\Games\GTAV\update\update.rpf\x64\dlcpacks\mpheist\dlc.rpf\x64\levels`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow, bail};
use athanor_crypto::Keys;
use athanor_rpf::{Archive, Entry, Error as RpfError};

use crate::game::{KeyOptions, find_game_dir, load_keys};

/// Shared state for one command: the game folder and keys, loaded only when an archive turns out
/// to be encrypted.
pub struct Ctx {
    pub game: Option<PathBuf>,
    pub key_opts: KeyOptions,
    pub quiet: bool,
    keys: OnceLock<Keys>,
}

impl Ctx {
    pub fn new(game: Option<PathBuf>, key_opts: KeyOptions, quiet: bool) -> Self {
        Self { game, key_opts, quiet, keys: OnceLock::new() }
    }

    pub fn game_dir(&self) -> Result<PathBuf> {
        match &self.game {
            Some(g) => Ok(g.clone()),
            None => find_game_dir(None),
        }
    }

    pub fn keys(&self) -> Result<&Keys> {
        if let Some(k) = self.keys.get() {
            return Ok(k);
        }
        let game = self.game_dir().ok();
        let (k, how) = load_keys(game.as_deref(), &self.key_opts)?;
        if !self.quiet {
            eprintln!("{how}");
        }
        Ok(self.keys.get_or_init(|| k))
    }

    #[inline]
    pub fn loaded_keys(&self) -> Option<&Keys> {
        self.keys.get()
    }

    /// Parses an archive, loading keys only if its table is encrypted.
    pub fn parse<'a>(&self, data: &'a [u8], name: &str) -> Result<Archive<'a>> {
        match Archive::parse(data, name, self.loaded_keys()) {
            Err(RpfError::NeedKeys(_)) => Ok(Archive::parse(data, name, Some(self.keys()?))?),
            r => Ok(r?),
        }
    }

    pub fn open_child<'a>(&self, parent: &Archive<'a>, e: &Entry) -> Result<Archive<'a>> {
        match parent.open_child(e, self.loaded_keys()) {
            Err(RpfError::NeedKeys(_)) => Ok(parent.open_child(e, Some(self.keys()?))?),
            r => Ok(r?),
        }
    }

    /// Reads an entry as a standalone file (`raw`) or decoded.
    pub fn read<'a>(
        &self,
        a: &Archive<'a>,
        e: &Entry,
        raw: bool,
    ) -> Result<std::borrow::Cow<'a, [u8]>> {
        let go = |k: Option<&Keys>| if raw { a.read_file(e, k) } else { a.read(e, k) };
        match go(self.loaded_keys()) {
            Err(RpfError::NeedKeys(_)) => Ok(go(Some(self.keys()?))?),
            r => Ok(r?),
        }
    }
}

/// A virtual path split into the archive file on disk and the path inside it.
#[derive(Debug)]
pub struct Split {
    pub disk: PathBuf,
    pub inner: Vec<String>,
}

fn split_at_file(input: &str) -> Option<Split> {
    let bytes = input.as_bytes();
    let mut cuts: Vec<usize> = bytes
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'\\' || **b == b'/')
        .map(|(i, _)| i)
        .collect();
    cuts.push(input.len());
    for &c in &cuts {
        let head = &input[..c];
        if head.is_empty() || head.ends_with(':') {
            continue;
        }
        let p = Path::new(head);
        if p.is_file() {
            let inner = input[c..]
                .split(['\\', '/'])
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            return Some(Split { disk: p.to_path_buf(), inner });
        }
    }
    None
}

/// Finds the archive file in `input`, trying it as given and then under the game folder.
pub fn split(ctx: &Ctx, input: &str) -> Result<Split> {
    if let Some(s) = split_at_file(input) {
        return Ok(s);
    }
    if Path::new(input).is_relative()
        && let Ok(g) = ctx.game_dir()
    {
        let joined = g.join(input);
        if let Some(s) = split_at_file(&joined.to_string_lossy()) {
            return Ok(s);
        }
    }
    bail!("no archive found in {input}")
}

#[inline]
fn eq_ci(a: &[u8], b: &str) -> bool {
    a.eq_ignore_ascii_case(b.as_bytes())
}

/// Walks `parts` down from the root, stepping into nested archives on the way. Returns the
/// arena of archives opened (the last one holds the target) and the target entry. When the
/// target is itself an archive and `enter` is set, it is opened and its root returned.
pub fn resolve<'a>(
    ctx: &Ctx,
    root: Archive<'a>,
    parts: &[String],
    enter: bool,
) -> Result<(Vec<Archive<'a>>, Entry)> {
    let mut arena = vec![root];
    let mut cur = arena[0].root();
    let mut i = 0;
    while i < parts.len() {
        let a = arena.last().unwrap();
        if a.is_archive(&cur) {
            let child = ctx.open_child(a, &cur)?;
            arena.push(child);
            cur = arena.last().unwrap().root();
            continue;
        }
        if !cur.is_dir() {
            bail!("{} is not a folder", parts[..i].join("\\"));
        }
        let part = &parts[i];
        cur = a
            .children(&cur)
            .find(|c| eq_ci(a.name_bytes(c), part))
            .ok_or_else(|| anyhow!("{} not found", parts[..=i].join("\\")))?;
        i += 1;
    }
    let a = arena.last().unwrap();
    if enter && a.is_archive(&cur) {
        let child = ctx.open_child(a, &cur)?;
        arena.push(child);
        cur = arena.last().unwrap().root();
    }
    Ok((arena, cur))
}

/// Visits everything under `dir` in `arena[ai]` depth-first, with paths relative to `dir`.
/// With `deep`, archives inside are opened (and pushed onto the arena) and walked too.
pub fn visit<'a>(
    ctx: &Ctx,
    arena: &mut Vec<Archive<'a>>,
    ai: usize,
    dir: Entry,
    path: &mut String,
    deep: bool,
    f: &mut dyn FnMut(&[Archive<'a>], usize, &str, &Entry),
) -> Result<()> {
    visit_inner(ctx, arena, ai, dir, path, deep, f, 0)
}

fn visit_inner<'a>(
    ctx: &Ctx,
    arena: &mut Vec<Archive<'a>>,
    ai: usize,
    dir: Entry,
    path: &mut String,
    deep: bool,
    f: &mut dyn FnMut(&[Archive<'a>], usize, &str, &Entry),
    depth: u32,
) -> Result<()> {
    if depth > 64 {
        return Ok(());
    }
    let kids: Vec<Entry> = arena[ai].children(&dir).collect();
    for e in kids {
        let len = path.len();
        if len > 0 {
            path.push('\\');
        }
        path.push_str(&arena[ai].entry_name(&e));
        f(arena, ai, path, &e);
        if e.is_dir() {
            if e.index != dir.index {
                visit_inner(ctx, arena, ai, e, path, deep, f, depth + 1)?;
            }
        } else if deep && arena[ai].is_archive(&e) {
            match ctx.open_child(&arena[ai], &e) {
                Ok(child) => {
                    arena.push(child);
                    let ci = arena.len() - 1;
                    let root = arena[ci].root();
                    visit_inner(ctx, arena, ci, root, path, deep, f, depth + 1)?;
                }
                Err(err) if !ctx.quiet => eprintln!("{path}: {err:#}"),
                Err(_) => {}
            }
        }
        path.truncate(len);
    }
    Ok(())
}

/// Every `.rpf` under the game folder, in a stable order. `mods` is skipped unless asked for.
pub fn game_archives(game: &Path, mods: bool) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![game.to_path_buf()];
    while let Some(d) = stack.pop() {
        let rd = std::fs::read_dir(&d).with_context(|| format!("listing {}", d.display()))?;
        for ent in rd.flatten() {
            let p = ent.path();
            let Ok(ft) = ent.file_type() else { continue };
            if ft.is_dir() {
                if !mods && d == game && ent.file_name().eq_ignore_ascii_case("mods") {
                    continue;
                }
                stack.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("rpf")) {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}
