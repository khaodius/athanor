//! A ZIP reader for `.oiv` and update packages: the central directory is read once, entries are slices
//! of the input until they are asked for, stored ones are returned without a copy and deflated
//! ones are inflated straight into a buffer of their recorded size. ZIP64 sizes and offsets
//! are understood; encrypted entries and methods other than store and deflate are refused.

use std::borrow::Cow;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ZipError {
    #[error("not a ZIP archive (no end of central directory)")]
    NotZip,
    #[error("the ZIP archive is cut short or damaged")]
    Damaged,
    #[error("{0} is encrypted")]
    Encrypted(String),
    #[error("{0} uses compression method {1}, which cannot be read")]
    Method(String, u16),
    #[error("{0} does not inflate")]
    Inflate(String),
    #[error("{0} is not in the package")]
    Missing(String),
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// The stored name, `/` separated.
    pub name: String,
    pub method: u16,
    pub flags: u16,
    pub compressed: u64,
    pub size: u64,
    pub crc: u32,
    /// Offset of the local header.
    local: u64,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

pub struct Zip<'a> {
    data: &'a [u8],
    pub entries: Vec<Entry>,
}

#[inline]
fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes(s.try_into().unwrap()))
}
#[inline]
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}
#[inline]
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    b.get(at..at + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// Folds a name for lookups: `\` and `/` alike, case ignored, no leading separator.
pub fn fold(name: &str) -> String {
    name.trim_start_matches(['/', '\\']).replace('\\', "/").to_ascii_lowercase()
}

impl<'a> Zip<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, ZipError> {
        // The end record is in the last 64 KiB + 22 bytes.
        let from = data.len().saturating_sub(0xFFFF + 22);
        let eocd = memchr::memmem::rfind(&data[from..], b"PK\x05\x06")
            .map(|i| from + i)
            .ok_or(ZipError::NotZip)?;
        let mut count = u16_at(data, eocd + 10).ok_or(ZipError::Damaged)? as u64;
        let mut cd_size = u32_at(data, eocd + 12).ok_or(ZipError::Damaged)? as u64;
        let mut cd_off = u32_at(data, eocd + 16).ok_or(ZipError::Damaged)? as u64;
        if (count == 0xFFFF || cd_off == 0xFFFF_FFFF || cd_size == 0xFFFF_FFFF)
            && eocd >= 20
            && u32_at(data, eocd - 20) == Some(0x0706_4B50)
        {
            let z64 = u64_at(data, eocd - 12).ok_or(ZipError::Damaged)? as usize;
            if u32_at(data, z64) != Some(0x0606_4B50) {
                return Err(ZipError::Damaged);
            }
            count = u64_at(data, z64 + 32).ok_or(ZipError::Damaged)?;
            cd_size = u64_at(data, z64 + 40).ok_or(ZipError::Damaged)?;
            cd_off = u64_at(data, z64 + 48).ok_or(ZipError::Damaged)?;
        }
        let cd = data.get(cd_off as usize..(cd_off + cd_size) as usize).ok_or(ZipError::Damaged)?;
        let mut entries = Vec::with_capacity(count.min(1 << 20) as usize);
        let mut p = 0usize;
        for _ in 0..count {
            if u32_at(cd, p) != Some(0x0201_4B50) {
                return Err(ZipError::Damaged);
            }
            let flags = u16_at(cd, p + 8).ok_or(ZipError::Damaged)?;
            let method = u16_at(cd, p + 10).ok_or(ZipError::Damaged)?;
            let crc = u32_at(cd, p + 16).ok_or(ZipError::Damaged)?;
            let mut compressed = u32_at(cd, p + 20).ok_or(ZipError::Damaged)? as u64;
            let mut size = u32_at(cd, p + 24).ok_or(ZipError::Damaged)? as u64;
            let n = u16_at(cd, p + 28).ok_or(ZipError::Damaged)? as usize;
            let x = u16_at(cd, p + 30).ok_or(ZipError::Damaged)? as usize;
            let c = u16_at(cd, p + 32).ok_or(ZipError::Damaged)? as usize;
            let mut local = u32_at(cd, p + 42).ok_or(ZipError::Damaged)? as u64;
            let raw = cd.get(p + 46..p + 46 + n).ok_or(ZipError::Damaged)?;
            // Bit 11 marks UTF-8; older tools write code page 437, read here as Latin-1,
            // which covers the ASCII names packages use.
            let name = if flags & 0x800 != 0 {
                String::from_utf8_lossy(raw).into_owned()
            } else {
                raw.iter().map(|&b| b as char).collect()
            };
            let extra = cd.get(p + 46 + n..p + 46 + n + x).ok_or(ZipError::Damaged)?;
            let mut e = 0;
            while e + 4 <= extra.len() {
                let id = u16_at(extra, e).unwrap();
                let len = u16_at(extra, e + 2).unwrap() as usize;
                if id == 1 {
                    let mut q = e + 4;
                    let mut take = |v: &mut u64| {
                        if *v == 0xFFFF_FFFF
                            && let Some(w) = u64_at(extra, q)
                        {
                            *v = w;
                            q += 8;
                        }
                    };
                    take(&mut size);
                    take(&mut compressed);
                    take(&mut local);
                }
                e += 4 + len;
            }
            entries.push(Entry { name, method, flags, compressed, size, crc, local });
            p += 46 + n + x + c;
        }
        Ok(Self { data, entries })
    }

    /// Finds an entry by name; `\` and `/` alike, case ignored.
    pub fn find(&self, name: &str) -> Option<&Entry> {
        let want = fold(name);
        self.entries.iter().find(|e| fold(&e.name) == want)
    }

    /// An entry's contents.
    pub fn read_entry(&self, e: &Entry) -> Result<Cow<'a, [u8]>, ZipError> {
        if e.flags & 1 != 0 {
            return Err(ZipError::Encrypted(e.name.clone()));
        }
        let at = e.local as usize;
        if u32_at(self.data, at) != Some(0x0403_4B50) {
            return Err(ZipError::Damaged);
        }
        let n = u16_at(self.data, at + 26).ok_or(ZipError::Damaged)? as usize;
        let x = u16_at(self.data, at + 28).ok_or(ZipError::Damaged)? as usize;
        let start = at + 30 + n + x;
        let body = self.data.get(start..start + e.compressed as usize).ok_or(ZipError::Damaged)?;
        match e.method {
            0 => Ok(Cow::Borrowed(body)),
            8 => {
                if e.size == 0 {
                    return Ok(Cow::Owned(Vec::new()));
                }
                athanor_rpf::inflate(body, e.size as usize)
                    .filter(|v| v.len() == e.size as usize)
                    .map(Cow::Owned)
                    .ok_or_else(|| ZipError::Inflate(e.name.clone()))
            }
            m => Err(ZipError::Method(e.name.clone(), m)),
        }
    }

    /// An entry's contents by name.
    pub fn read(&self, name: &str) -> Result<Cow<'a, [u8]>, ZipError> {
        let e = self.find(name).ok_or_else(|| ZipError::Missing(name.to_owned()))?;
        self.read_entry(e)
    }
}

/// Builds a ZIP archive with stored or deflated entries; used to make packages and in tests.
#[derive(Default)]
pub struct Writer {
    out: Vec<u8>,
    central: Vec<u8>,
    count: u32,
}

fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *v = c;
        }
        t
    });
    let mut c = !0u32;
    for &b in data {
        c = t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a file, deflated when that makes it smaller.
    pub fn add(&mut self, name: &str, data: &[u8]) {
        let z = athanor_rpf::deflate(data, 6);
        let (method, body): (u16, &[u8]) = if z.len() < data.len() { (8, &z) } else { (0, data) };
        let crc = crc32(data);
        let local = self.out.len() as u32;
        let name = name.replace('\\', "/");
        let mut h = Vec::with_capacity(30 + name.len());
        h.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        h.extend_from_slice(&20u16.to_le_bytes());
        h.extend_from_slice(&0x800u16.to_le_bytes());
        h.extend_from_slice(&method.to_le_bytes());
        h.extend_from_slice(&[0; 4]);
        h.extend_from_slice(&crc.to_le_bytes());
        h.extend_from_slice(&(body.len() as u32).to_le_bytes());
        h.extend_from_slice(&(data.len() as u32).to_le_bytes());
        h.extend_from_slice(&(name.len() as u16).to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        self.out.extend_from_slice(&h);
        self.out.extend_from_slice(name.as_bytes());
        self.out.extend_from_slice(body);
        let c = &mut self.central;
        c.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        c.extend_from_slice(&20u16.to_le_bytes());
        c.extend_from_slice(&h[4..30]);
        c.extend_from_slice(&[0; 2 + 2 + 2 + 4]);
        c.extend_from_slice(&local.to_le_bytes());
        c.extend_from_slice(name.as_bytes());
        self.count += 1;
    }

    pub fn finish(mut self) -> Vec<u8> {
        let off = self.out.len() as u32;
        let size = self.central.len() as u32;
        self.out.extend_from_slice(&self.central);
        self.out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        self.out.extend_from_slice(&[0; 4]);
        self.out.extend_from_slice(&(self.count as u16).to_le_bytes());
        self.out.extend_from_slice(&(self.count as u16).to_le_bytes());
        self.out.extend_from_slice(&size.to_le_bytes());
        self.out.extend_from_slice(&off.to_le_bytes());
        self.out.extend_from_slice(&0u16.to_le_bytes());
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut w = Writer::new();
        w.add("assembly.xml", b"<package/>");
        let big = vec![7u8; 10_000];
        w.add("content\\a\\b.ytd", &big);
        let z = w.finish();
        let r = Zip::parse(&z).unwrap();
        assert_eq!(r.entries.len(), 2);
        assert_eq!(&*r.read("ASSEMBLY.XML").unwrap(), b"<package/>");
        let e = r.find("content/a/b.ytd").unwrap();
        assert_eq!(e.method, 8);
        assert_eq!(crc32(&r.read("\\content\\A\\b.ytd").unwrap()), e.crc);
        assert!(matches!(r.read("nope"), Err(ZipError::Missing(_))));
        assert!(Zip::parse(b"not a zip").is_err());
    }
}
