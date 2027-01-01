//! Writing archives: a tree of directories and files, built new or read from an archive, edited,
//! and written out packed. This covers the RPF Explorer's edit mode: new archives, adding,
//! replacing, renaming and deleting entries, folders, archives inside archives, and
//! defragmenting (every write is packed).
//!
//! As CodeWalker requires for editing, archives are written with an unencrypted (`OPEN`) or
//! AES table of contents; NG needs encryption tables the executable does not hold. Encrypted
//! files read from an archive are stored decrypted, so they read the same from the new one.

use std::borrow::Cow;

use athanor_crypto::Keys;

use crate::archive::{Archive, Encryption};
use crate::entry::{EntryKind, SIZE_IN_HEADER};
use crate::inflate::{deflate, inflate};
use crate::resource::{PageFlags, RSC7_MAGIC};
use crate::{BLOCK, RPF7_MAGIC};

const DIR_TAG: u32 = 0x7FFF_FF00;
const OPEN: u32 = 0x4E45_504F;
const AES: u32 = 0x0FFF_FFF9;
/// Stored sizes and block offsets are 24-bit fields (a resource's offset 23-bit).
const MAX_24: u32 = 0xFF_FFFF;

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error(transparent)]
    Read(#[from] crate::Error),
    #[error("NG encryption cannot be written; use OPEN or AES")]
    NgUnsupported,
    #[error("AES encryption needs the game keys")]
    NeedKeys,
    #[error("no entry at {0}")]
    NotFound(String),
    #[error("{0} is not a directory")]
    NotADirectory(String),
    #[error("{0} is not an archive")]
    NotAnArchive(String),
    #[error("an entry named {0} already exists")]
    Exists(String),
    #[error("the name block is past 64 KiB, more than file entries can address")]
    NamesTooLong,
    #[error("the archive is past the 8 GiB a block offset can address")]
    TooLarge,
    #[error("an empty or invalid name")]
    BadName,
}

/// How a file is stored.
#[derive(Clone)]
pub enum Data<'a> {
    /// A plain file: its stored bytes, deflated or not.
    Binary { stored: Cow<'a, [u8]>, uncompressed: u32, compressed: bool },
    /// A paged resource: the whole `RSC7` file, header included.
    Resource { stored: Cow<'a, [u8]>, system: PageFlags, graphics: PageFlags },
    /// An archive inside this one, opened for editing; written out with it.
    Archive(Box<Tree<'a>>),
}

#[derive(Clone)]
pub struct File<'a> {
    pub name: String,
    pub data: Data<'a>,
}

#[derive(Clone, Default)]
pub struct Dir<'a> {
    pub name: String,
    pub dirs: Vec<Dir<'a>>,
    pub files: Vec<File<'a>>,
}

/// An archive being built or edited.
#[derive(Clone)]
pub struct Tree<'a> {
    pub root: Dir<'a>,
    /// `Open` or `Aes`; `None` writes a zero tag, as some tools do.
    pub encryption: Encryption,
}

impl Default for Tree<'_> {
    fn default() -> Self {
        Self::new()
    }
}

fn split(path: &str) -> impl Iterator<Item = &str> {
    path.split(['\\', '/']).filter(|s| !s.is_empty())
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && !n.contains(['\\', '/', '\0'])
}

impl<'a> Dir<'a> {
    fn dir(&self, name: &str) -> Option<usize> {
        self.dirs.iter().position(|d| d.name.eq_ignore_ascii_case(name))
    }

    fn file(&self, name: &str) -> Option<usize> {
        self.files.iter().position(|f| f.name.eq_ignore_ascii_case(name))
    }

    fn entries(&self) -> usize {
        self.dirs.len() + self.files.len()
    }

    fn to_static(&self) -> Dir<'static> {
        Dir {
            name: self.name.clone(),
            dirs: self.dirs.iter().map(Dir::to_static).collect(),
            files: self
                .files
                .iter()
                .map(|f| File { name: f.name.clone(), data: f.data.to_static() })
                .collect(),
        }
    }
}

impl Data<'_> {
    fn to_static(&self) -> Data<'static> {
        match self {
            Data::Binary { stored, uncompressed, compressed } => Data::Binary {
                stored: Cow::Owned(stored.to_vec()),
                uncompressed: *uncompressed,
                compressed: *compressed,
            },
            Data::Resource { stored, system, graphics } => Data::Resource {
                stored: Cow::Owned(stored.to_vec()),
                system: *system,
                graphics: *graphics,
            },
            Data::Archive(t) => Data::Archive(Box::new(t.to_static())),
        }
    }

    /// The file's contents as a standalone file (a resource as its `RSC7` file).
    pub fn contents(&self, keys: Option<&Keys>) -> Result<Cow<'_, [u8]>, WriteError> {
        Ok(match self {
            Data::Binary { stored, uncompressed, compressed: true } => Cow::Owned(
                inflate(stored, *uncompressed as usize).unwrap_or_else(|| stored.to_vec()),
            ),
            Data::Binary { stored, .. } | Data::Resource { stored, .. } => Cow::Borrowed(stored),
            Data::Archive(t) => Cow::Owned(t.write(keys)?),
        })
    }

    /// Bytes a file of this kind takes in the archive.
    fn stored_len(&self) -> usize {
        match self {
            Data::Binary { stored, .. } | Data::Resource { stored, .. } => stored.len(),
            Data::Archive(_) => 0,
        }
    }
}

impl File<'static> {
    /// A file from its contents, stored as CodeWalker imports one: an `RSC7` file as a
    /// resource, an archive or audio bank as is, anything else deflated.
    pub fn from_contents(name: &str, mut data: Vec<u8>) -> Self {
        let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let lower = name.to_ascii_lowercase();
        if data.len() >= 16 && word(0) == RSC7_MAGIC {
            let (system, graphics) = (PageFlags(word(8)), PageFlags(word(12)));
            return Self {
                name: name.into(),
                data: Data::Resource { stored: Cow::Owned(data), system, graphics },
            };
        }
        let plain = (lower.ends_with(".rpf") && data.len() >= 4 && word(0) == RPF7_MAGIC)
            || lower.ends_with(".awc");
        let uncompressed = data.len() as u32;
        if !plain {
            let z = deflate(&data, 9);
            // A stored size past 24 bits cannot be written; such a file stays uncompressed.
            if z.len() <= MAX_24 as usize {
                data = z;
                return Self {
                    name: name.into(),
                    data: Data::Binary { stored: Cow::Owned(data), uncompressed, compressed: true },
                };
            }
        }
        Self {
            name: name.into(),
            data: Data::Binary { stored: Cow::Owned(data), uncompressed, compressed: false },
        }
    }
}

impl<'a> Tree<'a> {
    /// An empty archive with a clear table of contents, as CodeWalker's "New RPF" makes.
    pub fn new() -> Self {
        Self { root: Dir::default(), encryption: Encryption::Open }
    }

    /// Reads an archive's tree. Plain stored files borrow the archive's bytes; encrypted ones
    /// are decrypted (which needs `keys`). Archives inside stay stored as they are until
    /// [`Tree::open_archive`] opens one. The copy keeps the source's encryption unless it was
    /// NG, which becomes `OPEN`.
    pub fn from_archive(a: &Archive<'a>, keys: Option<&Keys>) -> Result<Self, WriteError> {
        let mut root = Dir::default();
        Self::read_dir(a, &a.root(), &mut root, keys, 0)?;
        let encryption = match a.encryption() {
            Encryption::Aes => Encryption::Aes,
            _ => Encryption::Open,
        };
        Ok(Self { root, encryption })
    }

    fn read_dir(
        a: &Archive<'a>,
        e: &crate::Entry,
        out: &mut Dir<'a>,
        keys: Option<&Keys>,
        depth: u32,
    ) -> Result<(), WriteError> {
        if depth > 64 {
            return Err(crate::Error::BadToc("directories nest too deep").into());
        }
        for c in a.children(e) {
            let name = a.entry_name(&c).into_owned();
            match c.kind {
                EntryKind::Directory { .. } => {
                    if c.index == e.index {
                        continue;
                    }
                    let mut d = Dir { name, ..Dir::default() };
                    Self::read_dir(a, &c, &mut d, keys, depth + 1)?;
                    out.dirs.push(d);
                }
                EntryKind::Binary { size, uncompressed, encrypted, .. } => {
                    let data = if encrypted {
                        // Decrypted and inflated, then stored plain.
                        let raw = a.read(&c, keys)?.into_owned();
                        Data::Binary {
                            uncompressed: raw.len() as u32,
                            stored: Cow::Owned(raw),
                            compressed: false,
                        }
                    } else {
                        let start = c.offset_bytes();
                        let len = if size == 0 { uncompressed } else { size } as usize;
                        let stored = a
                            .bytes()
                            .get(start..start + len)
                            .ok_or(crate::Error::OutOfRange(c.index))?;
                        Data::Binary {
                            stored: Cow::Borrowed(stored),
                            uncompressed,
                            compressed: size != 0,
                        }
                    };
                    out.files.push(File { name, data });
                }
                EntryKind::Resource { system, graphics, .. } => {
                    let stored: Cow<'a, [u8]> = if a.is_encrypted(&c) {
                        Cow::Owned(a.read_file(&c, keys)?.into_owned())
                    } else {
                        let start = c.offset_bytes();
                        let len = a.resource_size(&c)? as usize;
                        Cow::Borrowed(
                            a.bytes()
                                .get(start..start + len)
                                .ok_or(crate::Error::OutOfRange(c.index))?,
                        )
                    };
                    out.files
                        .push(File { name, data: Data::Resource { stored, system, graphics } });
                }
            }
        }
        Ok(())
    }

    /// A copy that owns every byte.
    pub fn to_static(&self) -> Tree<'static> {
        Tree { root: self.root.to_static(), encryption: self.encryption }
    }

    /// The directory at `path` ("" is the root), names matched without case.
    pub fn dir(&self, path: &str) -> Option<&Dir<'a>> {
        let mut d = &self.root;
        for part in split(path) {
            d = &d.dirs[d.dir(part)?];
        }
        Some(d)
    }

    pub fn dir_mut(&mut self, path: &str) -> Option<&mut Dir<'a>> {
        let mut d = &mut self.root;
        for part in split(path) {
            let i = d.dir(part)?;
            d = &mut d.dirs[i];
        }
        Some(d)
    }

    /// Splits a path into its parent directory and last name.
    fn parent(path: &str) -> (String, &str) {
        let parts: Vec<&str> = split(path).collect();
        match parts.split_last() {
            Some((last, rest)) => (rest.join("\\"), last),
            None => (String::new(), ""),
        }
    }

    /// Makes the directory at `path` and any missing parents.
    pub fn create_dir(&mut self, path: &str) -> Result<&mut Dir<'a>, WriteError> {
        let mut d = &mut self.root;
        for part in split(path) {
            if d.file(part).is_some() {
                return Err(WriteError::Exists(part.into()));
            }
            let i = match d.dir(part) {
                Some(i) => i,
                None => {
                    d.dirs.push(Dir { name: part.into(), ..Dir::default() });
                    d.dirs.len() - 1
                }
            };
            d = &mut d.dirs[i];
        }
        Ok(d)
    }

    /// The file at `path`.
    pub fn file(&self, path: &str) -> Option<&File<'a>> {
        let (dir, name) = Self::parent(path);
        let d = self.dir(&dir)?;
        d.files.get(d.file(name)?)
    }

    /// Adds `file` to the directory at `dir` (made if missing), replacing a file of the same
    /// name, as CodeWalker's import does.
    pub fn add(&mut self, dir: &str, file: File<'a>) -> Result<(), WriteError> {
        if !valid_name(&file.name) {
            return Err(WriteError::BadName);
        }
        let d = self.create_dir(dir)?;
        if d.dir(&file.name).is_some() {
            return Err(WriteError::Exists(file.name));
        }
        match d.file(&file.name) {
            Some(i) => d.files[i] = file,
            None => d.files.push(file),
        }
        Ok(())
    }

    /// Deletes the file or directory (with everything in it) at `path`.
    pub fn delete(&mut self, path: &str) -> Result<(), WriteError> {
        let (dir, name) = Self::parent(path);
        let d = self.dir_mut(&dir).ok_or_else(|| WriteError::NotFound(path.into()))?;
        if let Some(i) = d.file(name) {
            d.files.remove(i);
        } else if let Some(i) = d.dir(name) {
            d.dirs.remove(i);
        } else {
            return Err(WriteError::NotFound(path.into()));
        }
        Ok(())
    }

    /// Renames the file or directory at `path`, keeping it where it is.
    pub fn rename(&mut self, path: &str, new_name: &str) -> Result<(), WriteError> {
        if !valid_name(new_name) {
            return Err(WriteError::BadName);
        }
        let (dir, name) = Self::parent(path);
        let d = self.dir_mut(&dir).ok_or_else(|| WriteError::NotFound(path.into()))?;
        let clash = |i: Option<usize>, own: Option<usize>| i.is_some() && i != own;
        let (fi, di) = (d.file(name), d.dir(name));
        if clash(d.file(new_name), fi) || clash(d.dir(new_name), di) {
            return Err(WriteError::Exists(new_name.into()));
        }
        if let Some(i) = fi {
            d.files[i].name = new_name.into();
        } else if let Some(i) = di {
            d.dirs[i].name = new_name.into();
        } else {
            return Err(WriteError::NotFound(path.into()));
        }
        Ok(())
    }

    /// Opens the archive stored at `path` for editing in place; it is written back with this
    /// one. Returns the inner tree.
    pub fn open_archive(
        &mut self,
        path: &str,
        keys: Option<&Keys>,
    ) -> Result<&mut Tree<'a>, WriteError> {
        let (dir, name) = Self::parent(path);
        let d = self.dir_mut(&dir).ok_or_else(|| WriteError::NotFound(path.into()))?;
        let i = d.file(name).ok_or_else(|| WriteError::NotFound(path.into()))?;
        let f = &mut d.files[i];
        if let Data::Binary { stored, compressed: false, .. } = &f.data {
            let inner = match stored {
                Cow::Borrowed(b) => {
                    let a = Archive::parse(b, &f.name, keys)
                        .map_err(|_| WriteError::NotAnArchive(path.into()))?;
                    Tree::from_archive(&a, keys)?
                }
                Cow::Owned(v) => {
                    let a = Archive::parse(v, &f.name, keys)
                        .map_err(|_| WriteError::NotAnArchive(path.into()))?;
                    Tree::from_archive(&a, keys)?.to_static()
                }
            };
            f.data = Data::Archive(Box::new(inner));
        }
        match &mut f.data {
            Data::Archive(t) => Ok(t),
            _ => Err(WriteError::NotAnArchive(path.into())),
        }
    }

    /// Visits every file with its path.
    pub fn walk(&self, mut f: impl FnMut(&str, &File<'a>)) {
        fn go<'a>(d: &Dir<'a>, path: &mut String, f: &mut impl FnMut(&str, &File<'a>)) {
            for sub in &d.dirs {
                let len = path.len();
                if len > 0 {
                    path.push('\\');
                }
                path.push_str(&sub.name);
                go(sub, path, f);
                path.truncate(len);
            }
            for file in &d.files {
                let len = path.len();
                if len > 0 {
                    path.push('\\');
                }
                path.push_str(&file.name);
                f(path, file);
                path.truncate(len);
            }
        }
        go(&self.root, &mut String::new(), &mut f);
    }

    /// Writes the archive, packed: the table, then every file in table order on 512-byte
    /// blocks. Children of each directory are sorted by name, which the game relies on.
    pub fn write(&self, keys: Option<&Keys>) -> Result<Vec<u8>, WriteError> {
        let tag = match self.encryption {
            Encryption::None => 0,
            Encryption::Open => OPEN,
            Encryption::Aes => AES,
            Encryption::Ng => return Err(WriteError::NgUnsupported),
        };
        if tag == AES && keys.is_none() {
            return Err(WriteError::NeedKeys);
        }

        enum Item<'t, 'a> {
            Dir(&'t Dir<'a>),
            File(&'t File<'a>),
        }
        fn name_of<'t>(i: &Item<'t, '_>) -> &'t str {
            match i {
                Item::Dir(d) => &d.name,
                Item::File(f) => &f.name,
            }
        }

        // The table in CodeWalker's order: the root, then each directory's children together,
        // directories taken from a stack.
        let mut items: Vec<Item> = vec![Item::Dir(&self.root)];
        let mut ranges: Vec<(u32, u32)> = vec![(0, 0)];
        let mut stack = vec![0usize];
        while let Some(at) = stack.pop() {
            let Item::Dir(d) = items[at] else { unreachable!() };
            let first = items.len();
            let mut kids: Vec<Item> = d.dirs.iter().map(Item::Dir).collect();
            kids.extend(d.files.iter().map(Item::File));
            kids.sort_by(|a, b| name_of(a).as_bytes().cmp(name_of(b).as_bytes()));
            ranges[at] = (first as u32, d.entries() as u32);
            for k in kids {
                let dir = matches!(k, Item::Dir(_));
                items.push(k);
                ranges.push((0, 0));
                if dir {
                    stack.push(items.len() - 1);
                }
            }
        }

        // Names, each once, null-terminated, padded to 16.
        let mut names = Vec::new();
        let mut offsets = Vec::with_capacity(items.len());
        let mut seen: std::collections::HashMap<&str, u32> = Default::default();
        for i in &items {
            let n = name_of(i);
            let o = *seen.entry(n).or_insert_with(|| {
                let o = names.len() as u32;
                names.extend_from_slice(n.as_bytes());
                names.push(0);
                o
            });
            offsets.push(o);
        }
        if names.len() > u16::MAX as usize {
            return Err(WriteError::NamesTooLong);
        }
        names.resize(names.len().div_ceil(16) * 16, 0);

        // Archives inside are written first: their size goes in this table.
        let nested: Vec<Option<Vec<u8>>> = items
            .iter()
            .map(|i| match i {
                Item::File(File { data: Data::Archive(t), .. }) => t.write(keys).map(Some),
                _ => Ok(None),
            })
            .collect::<Result<_, _>>()?;

        let header = 16 + items.len() * 16 + names.len();
        let mut block = (header as u64).div_ceil(BLOCK);
        let mut toc = vec![[0u8; 16]; items.len()];
        let mut placed: Vec<(u64, &[u8], Option<u32>)> = Vec::new();
        for (k, it) in items.iter().enumerate() {
            let r = &mut toc[k];
            match it {
                Item::Dir(_) => {
                    let (first, count) = ranges[k];
                    r[0..4].copy_from_slice(&offsets[k].to_le_bytes());
                    r[4..8].copy_from_slice(&DIR_TAG.to_le_bytes());
                    r[8..12].copy_from_slice(&first.to_le_bytes());
                    r[12..16].copy_from_slice(&count.to_le_bytes());
                }
                Item::File(f) => {
                    let bytes: &[u8] = match (&f.data, &nested[k]) {
                        (_, Some(v)) => v,
                        (d, None) => match d {
                            Data::Binary { stored, .. } | Data::Resource { stored, .. } => stored,
                            Data::Archive(_) => unreachable!(),
                        },
                    };
                    debug_assert!(nested[k].is_some() || bytes.len() == f.data.stored_len());
                    let len = bytes.len() as u64;
                    let resource = matches!(f.data, Data::Resource { .. });
                    if block > if resource { 0x7F_FFFF } else { MAX_24 as u64 } {
                        return Err(WriteError::TooLarge);
                    }
                    r[0..2].copy_from_slice(&(offsets[k] as u16).to_le_bytes());
                    let off = (block as u32).to_le_bytes();
                    r[5..8].copy_from_slice(&off[..3]);
                    let mut patch = None;
                    match &f.data {
                        Data::Resource { system, graphics, .. } => {
                            let size = if len >= MAX_24 as u64 {
                                patch = Some(len as u32);
                                SIZE_IN_HEADER
                            } else {
                                len as u32
                            };
                            r[2..5].copy_from_slice(&size.to_le_bytes()[..3]);
                            r[7] |= 0x80;
                            r[8..12].copy_from_slice(&system.0.to_le_bytes());
                            r[12..16].copy_from_slice(&graphics.0.to_le_bytes());
                        }
                        Data::Binary { uncompressed, compressed, .. } => {
                            let size = if *compressed { len as u32 } else { 0 };
                            r[2..5].copy_from_slice(&size.to_le_bytes()[..3]);
                            r[8..12].copy_from_slice(&uncompressed.to_le_bytes());
                        }
                        Data::Archive(_) => {
                            r[8..12].copy_from_slice(&(len as u32).to_le_bytes());
                        }
                    }
                    placed.push((block, bytes, patch));
                    block += len.div_ceil(BLOCK).max(1);
                }
            }
        }

        let mut table: Vec<u8> = toc.iter().flatten().copied().collect();
        if tag == AES {
            let k = keys.ok_or(WriteError::NeedKeys)?;
            athanor_crypto::encrypt_aes(&k.aes, &mut table);
            athanor_crypto::encrypt_aes(&k.aes, &mut names);
        }
        let total = block * BLOCK;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&RPF7_MAGIC.to_le_bytes());
        out.extend_from_slice(&(items.len() as u32).to_le_bytes());
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&table);
        out.extend_from_slice(&names);
        for (at, bytes, patch) in placed {
            out.resize((at * BLOCK) as usize, 0);
            let start = out.len();
            out.extend_from_slice(bytes);
            // A resource past 24 bits keeps its size in four bytes of its own header.
            if let (Some(n), true) = (patch, bytes.len() >= 16) {
                let b = n.to_le_bytes();
                out[start + 7] = b[0];
                out[start + 14] = b[1];
                out[start + 5] = b[2];
                out[start + 2] = b[3];
            }
        }
        out.resize(total as usize, 0);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::{Builder, Node};

    fn res(pages: &[u8]) -> Vec<u8> {
        let mut v = crate::resource_header(PageFlags(1 << 17), PageFlags(0)).to_vec();
        v.extend(deflate(pages, 6));
        v
    }

    #[test]
    fn builds_edits_and_reads_back() {
        let mut t = Tree::new();
        t.add("", File::from_contents("readme.txt", b"hello".to_vec())).unwrap();
        t.add("levels/gta5", File::from_contents("thing.ytd", res(&[7u8; 8192]))).unwrap();
        t.add("levels/gta5", File::from_contents("packed.bin", vec![3u8; 9000])).unwrap();
        let mut inner = Tree::new();
        inner.add("x", File::from_contents("deep.txt", b"inside".to_vec())).unwrap();
        t.add("", File::from_contents("child.rpf", inner.write(None).unwrap())).unwrap();
        let bytes = t.write(None).unwrap();
        assert_eq!(bytes.len() % BLOCK as usize, 0);

        let a = Archive::parse(&bytes, "new.rpf", None).unwrap();
        let mut paths = Vec::new();
        a.walk(|p, _| paths.push(p.to_string()));
        assert_eq!(
            paths,
            [
                "child.rpf",
                "levels",
                "levels\\gta5",
                "levels\\gta5\\packed.bin",
                "levels\\gta5\\thing.ytd",
                "readme.txt",
            ]
        );
        assert_eq!(&*a.read(&a.lookup("readme.txt").unwrap(), None).unwrap(), b"hello");
        let p = a.lookup("levels/gta5/packed.bin").unwrap();
        assert_eq!(&*a.read(&p, None).unwrap(), &[3u8; 9000][..]);
        let r = a.lookup("levels/gta5/thing.ytd").unwrap();
        assert_eq!(&*a.read(&r, None).unwrap(), &[7u8; 8192][..]);
        let c = a.open_child(&a.lookup("child.rpf").unwrap(), None).unwrap();
        assert_eq!(&*c.read(&c.lookup("x/deep.txt").unwrap(), None).unwrap(), b"inside");

        // Read back, edit (including inside the child), write again.
        let mut t2 = Tree::from_archive(&a, None).unwrap();
        t2.rename("readme.txt", "notes.txt").unwrap();
        t2.delete("levels/gta5/packed.bin").unwrap();
        let ci = t2.open_archive("child.rpf", None).unwrap();
        ci.add("x", File::from_contents("deep.txt", b"replaced".to_vec())).unwrap();
        ci.create_dir("empty").unwrap();
        assert!(matches!(t2.delete("nope"), Err(WriteError::NotFound(_))));
        assert!(matches!(t2.rename("notes.txt", "levels"), Err(WriteError::Exists(_))));
        let bytes2 = t2.write(None).unwrap();
        let b = Archive::parse(&bytes2, "new.rpf", None).unwrap();
        assert!(b.lookup("readme.txt").is_none());
        assert_eq!(&*b.read(&b.lookup("notes.txt").unwrap(), None).unwrap(), b"hello");
        assert!(b.lookup("levels/gta5/packed.bin").is_none());
        let r = b.lookup("levels/gta5/thing.ytd").unwrap();
        assert_eq!(&*b.read(&r, None).unwrap(), &[7u8; 8192][..]);
        let c = b.open_child(&b.lookup("child.rpf").unwrap(), None).unwrap();
        assert_eq!(&*c.read(&c.lookup("x/deep.txt").unwrap(), None).unwrap(), b"replaced");
        assert!(c.lookup("empty").unwrap().is_dir());
    }

    #[test]
    fn copies_an_existing_archive_unchanged() {
        let src = Builder::build(vec![
            Node::Dir("a", vec![Node::File("one.txt", b"1".to_vec(), false)]),
            Node::File("two.bin", vec![9u8; 3000], true),
        ]);
        let a = Archive::parse(&src, "s.rpf", None).unwrap();
        let t = Tree::from_archive(&a, None).unwrap();
        // Unencrypted files borrow the source.
        assert!(matches!(
            t.file("two.bin").unwrap().data,
            Data::Binary { stored: Cow::Borrowed(_), compressed: true, .. }
        ));
        let out = t.write(None).unwrap();
        let b = Archive::parse(&out, "s.rpf", None).unwrap();
        assert_eq!(&*b.read(&b.lookup("two.bin").unwrap(), None).unwrap(), &[9u8; 3000][..]);
        assert_eq!(&*b.read(&b.lookup("a/one.txt").unwrap(), None).unwrap(), b"1");
        assert!(matches!(
            Tree { encryption: Encryption::Ng, ..t }.write(None),
            Err(WriteError::NgUnsupported)
        ));
    }
}
