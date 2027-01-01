//! Parsing the table of contents and reading entries.

use std::borrow::Cow;

use athanor_crypto::Keys;

use crate::entry::{Entry, EntryKind, SIZE_IN_HEADER};
use crate::inflate::inflate;
use crate::resource::resource_header;
use crate::{BLOCK, RPF7_MAGIC};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encryption {
    None,
    /// `OPEN`: a modded archive with a clear table of contents.
    Open,
    Aes,
    Ng,
}

impl Encryption {
    fn from_raw(v: u32) -> Self {
        match v {
            0 => Self::None,
            0x4E45_504F => Self::Open,
            0x0FFF_FFF9 => Self::Aes,
            // 0x0FEFFFFF, and anything unknown: the game treats it as NG.
            _ => Self::Ng,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Open => "open",
            Self::Aes => "AES",
            Self::Ng => "NG",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not an RPF7 archive")]
    NotRpf7,
    #[error("the archive is truncated")]
    Truncated,
    #[error("the archive is encrypted ({0}) and no keys were loaded")]
    NeedKeys(&'static str),
    #[error("the table of contents is damaged: {0}")]
    BadToc(&'static str),
    #[error("entry {0} points outside the archive")]
    OutOfRange(u32),
    #[error("entry {0} is a directory")]
    IsDirectory(u32),
    #[error("entry {0} is not an archive")]
    NotArchive(u32),
}

/// Counts of an archive's own entries (not its children's).
#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    pub directories: u32,
    pub binaries: u32,
    pub resources: u32,
    pub encrypted: u32,
    pub archives: u32,
}

/// An archive over borrowed bytes: a whole mapped file, or a slice of a parent archive.
pub struct Archive<'a> {
    data: &'a [u8],
    name: Box<str>,
    encryption: Encryption,
    /// The decrypted table of contents. Entries stay packed; [`Entry::decode`] reads them.
    toc: Box<[[u8; 16]]>,
    names: Box<[u8]>,
}

impl std::fmt::Debug for Archive<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archive")
            .field("name", &self.name)
            .field("len", &self.data.len())
            .field("encryption", &self.encryption)
            .field("entries", &self.toc.len())
            .finish()
    }
}

#[inline]
fn eq_ignore_case(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}

#[inline]
fn ends_with_ignore_case(a: &[u8], suffix: &[u8]) -> bool {
    a.len() >= suffix.len() && eq_ignore_case(&a[a.len() - suffix.len()..], suffix)
}

impl<'a> Archive<'a> {
    /// Parses the table of contents of `data`, an archive named `name` (its file name: the NG
    /// key is picked from the name and the archive's size).
    pub fn parse(data: &'a [u8], name: &str, keys: Option<&Keys>) -> Result<Self, Error> {
        if data.len() < 16 {
            return Err(Error::Truncated);
        }
        let u = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        if u(0) != RPF7_MAGIC {
            return Err(Error::NotRpf7);
        }
        let count = u(4) as usize;
        let names_len = u(8) as usize;
        let encryption = Encryption::from_raw(u(12));
        let toc_len = count.checked_mul(16).ok_or(Error::BadToc("entry count"))?;
        let end = 16usize
            .checked_add(toc_len)
            .and_then(|e| e.checked_add(names_len))
            .ok_or(Error::BadToc("sizes"))?;
        if end > data.len() || count == 0 {
            return Err(Error::Truncated);
        }

        // One copy of the table and the names, decrypted in place.
        let mut toc_bytes = data[16..16 + toc_len].to_vec();
        let mut names = data[16 + toc_len..end].to_vec();
        match encryption {
            Encryption::None | Encryption::Open => {}
            Encryption::Aes => {
                let k = keys.ok_or(Error::NeedKeys("AES"))?;
                k.decrypt_aes(&mut toc_bytes);
                k.decrypt_aes(&mut names);
            }
            Encryption::Ng => {
                let k = keys.ok_or(Error::NeedKeys("NG"))?;
                let key = k.ng_key(name.as_bytes(), data.len() as u32);
                athanor_crypto::decrypt_ng(&k.ng_tables, key, &mut toc_bytes);
                athanor_crypto::decrypt_ng(&k.ng_tables, key, &mut names);
            }
        }
        let toc: Box<[[u8; 16]]> =
            toc_bytes.chunks_exact(16).map(|c| <[u8; 16]>::try_from(c).unwrap()).collect();

        let archive = Self { data, name: name.into(), encryption, toc, names: names.into() };
        archive.validate()?;
        Ok(archive)
    }

    fn validate(&self) -> Result<(), Error> {
        let n = self.toc.len() as u64;
        if !self.entry(0).is_dir() {
            // A wrong key yields noise here first, so this doubles as the key check.
            return Err(Error::BadToc("the first entry is not the root directory"));
        }
        for i in 0..self.toc.len() as u32 {
            let e = self.entry(i);
            if !self.names.is_empty() && e.name_offset as usize >= self.names.len() {
                return Err(Error::BadToc("a name offset is past the name block"));
            }
            if let EntryKind::Directory { first, count } = e.kind
                && first as u64 + count as u64 > n
            {
                return Err(Error::BadToc("a directory spans past the table"));
            }
        }
        Ok(())
    }

    #[inline]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    #[inline]
    pub fn bytes(&self) -> &'a [u8] {
        self.data
    }

    #[inline]
    pub fn encryption(&self) -> Encryption {
        self.encryption
    }

    #[inline]
    pub fn entry_count(&self) -> u32 {
        self.toc.len() as u32
    }

    #[inline]
    pub fn entry(&self, index: u32) -> Entry {
        Entry::decode(index, &self.toc[index as usize])
    }

    #[inline]
    pub fn root(&self) -> Entry {
        self.entry(0)
    }

    /// The entry's name, as raw bytes (the game's names are ASCII).
    #[inline]
    pub fn name_bytes(&self, e: &Entry) -> &[u8] {
        let tail = self.names.get(e.name_offset as usize..).unwrap_or(&[]);
        let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        &tail[..end.min(256)]
    }

    #[inline]
    pub fn entry_name(&self, e: &Entry) -> Cow<'_, str> {
        String::from_utf8_lossy(self.name_bytes(e))
    }

    /// The entries directly inside a directory.
    #[inline]
    pub fn children(&self, dir: &Entry) -> impl ExactSizeIterator<Item = Entry> + '_ {
        let (first, count) = match dir.kind {
            EntryKind::Directory { first, count } => (first, count),
            _ => (0, 0),
        };
        (first..first + count).map(move |i| self.entry(i))
    }

    /// Whether a binary entry holds another archive.
    #[inline]
    pub fn is_archive(&self, e: &Entry) -> bool {
        matches!(e.kind, EntryKind::Binary { .. })
            && ends_with_ignore_case(self.name_bytes(e), b".rpf")
    }

    /// Whether this entry's data is encrypted.
    #[inline]
    pub fn is_encrypted(&self, e: &Entry) -> bool {
        match e.kind {
            EntryKind::Binary { encrypted, .. } => encrypted,
            // Nothing in the record says so; scripts are the resources the game encrypts.
            EntryKind::Resource { .. } => ends_with_ignore_case(self.name_bytes(e), b".ysc"),
            EntryKind::Directory { .. } => false,
        }
    }

    pub fn stats(&self) -> Stats {
        let mut s = Stats::default();
        for i in 0..self.entry_count() {
            let e = self.entry(i);
            match e.kind {
                EntryKind::Directory { .. } => s.directories += 1,
                EntryKind::Binary { .. } => {
                    s.binaries += 1;
                    s.archives += self.is_archive(&e) as u32;
                }
                EntryKind::Resource { .. } => s.resources += 1,
            }
            s.encrypted += self.is_encrypted(&e) as u32;
        }
        s
    }

    /// Finds an entry by a path relative to the archive root, `\` or `/` separated, ignoring case.
    pub fn lookup(&self, path: &str) -> Option<Entry> {
        let mut cur = self.root();
        for part in path.split(['\\', '/']).filter(|p| !p.is_empty()) {
            if !cur.is_dir() {
                return None;
            }
            cur = self
                .children(&cur)
                .find(|c| eq_ignore_case(self.name_bytes(c), part.as_bytes()))?;
        }
        Some(cur)
    }

    /// Visits every entry depth-first with its path from the root (`\` separated), reusing one
    /// path buffer for the whole walk. The root itself is not visited.
    pub fn walk(&self, mut f: impl FnMut(&str, &Entry)) {
        let mut path = String::with_capacity(256);
        self.walk_dir(&self.root(), &mut path, &mut f, 0);
    }

    fn walk_dir(
        &self,
        dir: &Entry,
        path: &mut String,
        f: &mut impl FnMut(&str, &Entry),
        depth: u32,
    ) {
        // Deeper than any real archive: a cycle in a hostile table.
        if depth > 64 {
            return;
        }
        for c in self.children(dir) {
            let len = path.len();
            if len > 0 {
                path.push('\\');
            }
            path.push_str(&self.entry_name(&c));
            f(path, &c);
            if c.is_dir() && c.index != dir.index {
                self.walk_dir(&c, path, f, depth + 1);
            }
            path.truncate(len);
        }
    }

    /// Byte range of an entry's stored data, and the size the NG key is derived from.
    fn stored(&self, e: &Entry) -> Result<(usize, usize, u32), Error> {
        let (offset, len, key_len) = match e.kind {
            EntryKind::Directory { .. } => return Err(Error::IsDirectory(e.index)),
            EntryKind::Binary { offset, size, uncompressed, .. } => {
                let len = if size == 0 { uncompressed } else { size };
                (offset, len as usize, uncompressed)
            }
            EntryKind::Resource { offset, .. } => {
                let len = self.resource_size(e)?;
                (offset, len as usize, len)
            }
        };
        let start = offset as u64 * BLOCK;
        let end = start + len as u64;
        if end > self.data.len() as u64 {
            return Err(Error::OutOfRange(e.index));
        }
        Ok((start as usize, end as usize, key_len))
    }

    /// A resource's stored size, header included. Sizes past 24 bits are packed into four
    /// bytes of the resource's own header.
    pub fn resource_size(&self, e: &Entry) -> Result<u32, Error> {
        let EntryKind::Resource { offset, size, system, graphics } = e.kind else {
            return Err(Error::IsDirectory(e.index));
        };
        if size == SIZE_IN_HEADER {
            let at = offset as usize * BLOCK as usize;
            let h = self.data.get(at..at + 16).ok_or(Error::OutOfRange(e.index))?;
            return Ok(u32::from_le_bytes([h[7], h[14], h[5], h[2]]));
        }
        Ok(if size == 0 { system.size() + graphics.size() } else { size })
    }

    fn decrypt(
        &self,
        e: &Entry,
        buf: &mut [u8],
        key_len: u32,
        keys: Option<&Keys>,
    ) -> Result<(), Error> {
        match self.encryption {
            Encryption::Aes => keys.ok_or(Error::NeedKeys("AES"))?.decrypt_aes(buf),
            // An archive marked unencrypted with encrypted files is a modded one; NG is what
            // those files use.
            _ => keys.ok_or(Error::NeedKeys("NG"))?.decrypt_ng(buf, self.name_bytes(e), key_len),
        }
        Ok(())
    }

    /// The entry's contents: inflated, decrypted, with no resource header. Borrows the mapping
    /// when the file is stored plain.
    pub fn read(&self, e: &Entry, keys: Option<&Keys>) -> Result<Cow<'a, [u8]>, Error> {
        let (start, end, key_len) = self.stored(e)?;
        match e.kind {
            EntryKind::Binary { size, uncompressed, encrypted, .. } => {
                let raw = &self.data[start..end];
                let src: Cow<'a, [u8]> = if encrypted {
                    let mut v = raw.to_vec();
                    self.decrypt(e, &mut v, key_len, keys)?;
                    Cow::Owned(v)
                } else {
                    Cow::Borrowed(raw)
                };
                if size == 0 {
                    return Ok(src);
                }
                Ok(inflate(&src, uncompressed as usize).map(Cow::Owned).unwrap_or(src))
            }
            EntryKind::Resource { .. } => {
                let payload = &self.data[(start + 16).min(end)..end];
                let src: Cow<'a, [u8]> = if self.is_encrypted(e) {
                    let mut v = payload.to_vec();
                    self.decrypt(e, &mut v, key_len, keys)?;
                    Cow::Owned(v)
                } else {
                    Cow::Borrowed(payload)
                };
                // A resource that does not inflate is stored as is.
                Ok(inflate(&src, e.data_size() as usize).map(Cow::Owned).unwrap_or(src))
            }
            EntryKind::Directory { .. } => Err(Error::IsDirectory(e.index)),
        }
    }

    /// The entry as a standalone file: a binary file's contents, or a resource as an `RSC7` file
    /// (header and deflated pages, decrypted). Resources keep their stored compression rather
    /// than being inflated and deflated again.
    pub fn read_file(&self, e: &Entry, keys: Option<&Keys>) -> Result<Cow<'a, [u8]>, Error> {
        let EntryKind::Resource { system, graphics, .. } = e.kind else {
            return self.read(e, keys);
        };
        let (start, end, key_len) = self.stored(e)?;
        let payload = &self.data[(start + 16).min(end)..end];
        let mut out = Vec::with_capacity(16 + payload.len());
        out.extend_from_slice(&resource_header(system, graphics));
        out.extend_from_slice(payload);
        if self.is_encrypted(e) {
            self.decrypt(e, &mut out[16..], key_len, keys)?;
        }
        Ok(Cow::Owned(out))
    }

    /// Opens an archive stored inside this one. Archives are stored plain, so this is a slice of
    /// the same bytes plus one table of contents.
    pub fn open_child(&self, e: &Entry, keys: Option<&Keys>) -> Result<Archive<'a>, Error> {
        if !self.is_archive(e) {
            return Err(Error::NotArchive(e.index));
        }
        let (start, end, _) = self.stored(e)?;
        Archive::parse(&self.data[start..end], &self.entry_name(e), keys)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds an unencrypted (`OPEN`) archive in memory.
    pub(crate) struct Builder {
        names: Vec<u8>,
        toc: Vec<[u8; 16]>,
        data: Vec<(u32, Vec<u8>)>,
    }

    pub(crate) enum Node<'n> {
        Dir(&'n str, Vec<Node<'n>>),
        File(&'n str, Vec<u8>, bool),
        Res(&'n str, Vec<u8>, u32),
    }

    impl Builder {
        fn name(&mut self, n: &str) -> u32 {
            let o = self.names.len() as u32;
            self.names.extend_from_slice(n.as_bytes());
            self.names.push(0);
            o
        }

        pub(crate) fn build(root: Vec<Node>) -> Vec<u8> {
            let mut b = Builder { names: Vec::new(), toc: vec![[0; 16]], data: Vec::new() };
            let root_name = b.name("");
            b.dir(0, root_name, root);
            let names_len = b.names.len().div_ceil(16) * 16;
            b.names.resize(names_len, 0);
            let header = 16 + b.toc.len() * 16 + names_len;
            let mut blocks = (header as u64).div_ceil(BLOCK) as u32;
            let mut out = Vec::new();
            out.extend_from_slice(&RPF7_MAGIC.to_le_bytes());
            out.extend_from_slice(&(b.toc.len() as u32).to_le_bytes());
            out.extend_from_slice(&(names_len as u32).to_le_bytes());
            out.extend_from_slice(&0x4E45_504Fu32.to_le_bytes());
            // Patch offsets now that the header size is known.
            let mut placed = Vec::new();
            for (idx, bytes) in &b.data {
                let off = blocks;
                blocks += (bytes.len() as u64).div_ceil(BLOCK).max(1) as u32;
                let r = &mut b.toc[*idx as usize];
                let o = off.to_le_bytes();
                r[5] = o[0];
                r[6] = o[1];
                r[7] = (r[7] & 0x80) | o[2];
                placed.push((off, bytes));
            }
            for r in &b.toc {
                out.extend_from_slice(r);
            }
            out.extend_from_slice(&b.names);
            for (off, bytes) in placed {
                out.resize(off as usize * BLOCK as usize, 0);
                out.extend_from_slice(bytes);
            }
            out.resize(out.len().div_ceil(BLOCK as usize) * BLOCK as usize, 0);
            out
        }

        fn dir(&mut self, at: usize, name_offset: u32, kids: Vec<Node>) {
            let first = self.toc.len() as u32;
            self.toc.extend(std::iter::repeat_n([0u8; 16], kids.len()));
            let mut r = [0u8; 16];
            r[0..4].copy_from_slice(&name_offset.to_le_bytes());
            r[4..8].copy_from_slice(&0x7FFF_FF00u32.to_le_bytes());
            r[8..12].copy_from_slice(&first.to_le_bytes());
            r[12..16].copy_from_slice(&(kids.len() as u32).to_le_bytes());
            self.toc[at] = r;
            for (i, k) in kids.into_iter().enumerate() {
                let at = first as usize + i;
                match k {
                    Node::Dir(n, sub) => {
                        let no = self.name(n);
                        self.dir(at, no, sub);
                    }
                    Node::File(n, bytes, compress) => {
                        let no = self.name(n);
                        let uncompressed = bytes.len() as u32;
                        let stored = if compress {
                            miniz_oxide::deflate::compress_to_vec(&bytes, 6)
                        } else {
                            bytes
                        };
                        let size = if compress { stored.len() as u32 } else { 0 };
                        let mut r = [0u8; 16];
                        r[0..2].copy_from_slice(&(no as u16).to_le_bytes());
                        r[2..5].copy_from_slice(&size.to_le_bytes()[..3]);
                        r[8..12].copy_from_slice(&uncompressed.to_le_bytes());
                        self.toc[at] = r;
                        self.data.push((at as u32, stored));
                    }
                    Node::Res(n, pages, sys_flags) => {
                        let no = self.name(n);
                        let mut stored =
                            resource_header(crate::PageFlags(sys_flags), crate::PageFlags(0))
                                .to_vec();
                        stored.extend(miniz_oxide::deflate::compress_to_vec(&pages, 6));
                        let mut r = [0u8; 16];
                        r[0..2].copy_from_slice(&(no as u16).to_le_bytes());
                        r[2..5].copy_from_slice(&(stored.len() as u32).to_le_bytes()[..3]);
                        r[7] = 0x80;
                        r[8..12].copy_from_slice(&sys_flags.to_le_bytes());
                        self.toc[at] = r;
                        self.data.push((at as u32, stored));
                    }
                }
            }
        }
    }

    fn sample() -> Vec<u8> {
        let inner = Builder::build(vec![Node::File("deep.txt", b"inside".to_vec(), false)]);
        Builder::build(vec![
            Node::Dir(
                "levels",
                vec![
                    Node::File("plain.txt", b"hello world".to_vec(), false),
                    Node::File("packed.bin", vec![42u8; 5000], true),
                    Node::Res("thing.ytd", vec![7u8; 8192], 1 << 17),
                ],
            ),
            Node::File("child.rpf", inner, false),
        ])
    }

    #[test]
    fn walks_reads_and_nests() {
        let bytes = sample();
        let a = Archive::parse(&bytes, "test.rpf", None).unwrap();
        assert_eq!(a.encryption(), Encryption::Open);

        let mut paths = Vec::new();
        a.walk(|p, _| paths.push(p.to_string()));
        assert_eq!(
            paths,
            ["levels", "levels\\plain.txt", "levels\\packed.bin", "levels\\thing.ytd", "child.rpf"]
        );

        let plain = a.lookup("LEVELS/Plain.TXT").unwrap();
        let data = a.read(&plain, None).unwrap();
        assert!(matches!(data, Cow::Borrowed(_)), "plain files are not copied");
        assert_eq!(&*data, b"hello world");

        let packed = a.lookup("levels\\packed.bin").unwrap();
        assert_eq!(&*a.read(&packed, None).unwrap(), &vec![42u8; 5000][..]);

        let res = a.lookup("levels/thing.ytd").unwrap();
        assert_eq!(&*a.read(&res, None).unwrap(), &vec![7u8; 8192][..]);
        let file = a.read_file(&res, None).unwrap();
        assert_eq!(&file[0..4], b"RSC7");

        let child = a.lookup("child.rpf").unwrap();
        let c = a.open_child(&child, None).unwrap();
        let deep = c.lookup("deep.txt").unwrap();
        assert_eq!(&*c.read(&deep, None).unwrap(), b"inside");

        let s = a.stats();
        assert_eq!((s.directories, s.binaries, s.resources, s.archives), (2, 3, 1, 1));
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(Archive::parse(&[0u8; 8], "x", None), Err(Error::Truncated)));
        assert!(matches!(Archive::parse(&[0u8; 64], "x", None), Err(Error::NotRpf7)));
        let mut bytes = sample();
        bytes[12..16].copy_from_slice(&0x0FEF_FFFFu32.to_le_bytes());
        assert!(matches!(Archive::parse(&bytes, "x", None), Err(Error::NeedKeys("NG"))));
    }
}
