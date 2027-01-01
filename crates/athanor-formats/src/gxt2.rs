//! GXT2 text tables (`.gxt2`): the game's localized strings, each keyed by the Jenkins hash of
//! its label, as CodeWalker's `Gxt2File` reads and writes them.
//!
//! ```text
//! 0x00  u32 "2TXG"   0x04 u32 count
//! 0x08  count x { u32 hash, u32 offset }      offsets from the file start
//!       u32 "2TXG"   u32 end offset
//!       UTF-8 strings, each NUL-terminated, in entry order
//! ```
//!
//! Reading borrows every string from the input; nothing is copied until a table is edited.

use std::borrow::Cow;

/// `"GXT2"` read as a little-endian word.
pub const MAGIC: u32 = 0x4758_5432;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Gxt2Error {
    #[error("not a GXT2 table")]
    Magic,
    #[error("the table is cut short")]
    Short,
}

/// One string and the hash of its label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry<'a> {
    pub hash: u32,
    pub text: Cow<'a, str>,
}

/// A text table, entries in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gxt2<'a> {
    pub entries: Vec<Entry<'a>>,
}

#[inline]
fn word(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

/// Whether `data` starts like a GXT2 table.
pub fn is_gxt2(data: &[u8]) -> bool {
    word(data, 0) == Some(MAGIC)
}

impl<'a> Gxt2<'a> {
    /// Reads a table. Strings that are not valid UTF-8 are read lossily.
    pub fn parse(data: &'a [u8]) -> Result<Self, Gxt2Error> {
        if word(data, 0) != Some(MAGIC) {
            return Err(Gxt2Error::Magic);
        }
        let count = word(data, 4).ok_or(Gxt2Error::Short)? as usize;
        let table_end = 8usize.checked_add(count.checked_mul(8).ok_or(Gxt2Error::Short)?);
        let table_end = table_end.ok_or(Gxt2Error::Short)?;
        if word(data, table_end) != Some(MAGIC) {
            return Err(if data.len() < table_end + 8 {
                Gxt2Error::Short
            } else {
                Gxt2Error::Magic
            });
        }
        let end = (word(data, table_end + 4).ok_or(Gxt2Error::Short)? as usize).min(data.len());
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let at = 8 + i * 8;
            let hash = word(data, at).ok_or(Gxt2Error::Short)?;
            let off = word(data, at + 4).ok_or(Gxt2Error::Short)? as usize;
            let s = data.get(off..end).unwrap_or(&[]);
            let len = memchr::memchr(0, s).unwrap_or(s.len());
            let text = String::from_utf8_lossy(&s[..len]);
            entries.push(Entry { hash, text });
        }
        Ok(Self { entries })
    }

    /// The text for a label hash.
    pub fn get(&self, hash: u32) -> Option<&str> {
        self.entries.iter().find(|e| e.hash == hash).map(|e| e.text.as_ref())
    }

    /// Sets the text of a label, adding it when absent. Returns whether it was added.
    pub fn set(&mut self, hash: u32, text: impl Into<String>) -> bool {
        let text = Cow::Owned(text.into());
        match self.entries.iter_mut().find(|e| e.hash == hash) {
            Some(e) => {
                e.text = text;
                false
            }
            None => {
                self.entries.push(Entry { hash, text });
                true
            }
        }
    }

    /// Removes a label. Returns whether it was there.
    pub fn remove(&mut self, hash: u32) -> bool {
        let n = self.entries.len();
        self.entries.retain(|e| e.hash != hash);
        n != self.entries.len()
    }

    /// Writes the table as CodeWalker saves it: entries in their current order.
    pub fn write(&self) -> Vec<u8> {
        let n = self.entries.len();
        let text_len: usize = self.entries.iter().map(|e| e.text.len() + 1).sum();
        let mut out = Vec::with_capacity(16 + n * 8 + text_len);
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&(n as u32).to_le_bytes());
        let mut off = 16 + n as u32 * 8;
        for e in &self.entries {
            out.extend_from_slice(&e.hash.to_le_bytes());
            out.extend_from_slice(&off.to_le_bytes());
            off += e.text.len() as u32 + 1;
        }
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        for e in &self.entries {
            out.extend_from_slice(e.text.as_bytes());
            out.push(0);
        }
        out
    }

    /// The table as CodeWalker's text form: `0xHHHHHHHH = text`, one line each. Line breaks
    /// inside a string are written as `\n` so every entry stays on its line.
    pub fn to_text(&self) -> String {
        let mut s = String::with_capacity(self.entries.len() * 48);
        for e in &self.entries {
            use std::fmt::Write;
            let _ = write!(s, "0x{:08X} = ", e.hash);
            for c in e.text.chars() {
                match c {
                    '\n' => s.push_str("\\n"),
                    '\r' => s.push_str("\\r"),
                    c => s.push(c),
                }
            }
            s.push_str("\r\n");
        }
        s
    }

    /// Reads CodeWalker's text form. A line is `0xHASH = text` or `label = text`, where a
    /// label is hashed; `\n` and `\r` turn back into line breaks. Blank lines and lines
    /// starting with `#` or `;` are skipped.
    pub fn from_text(text: &str) -> Result<Gxt2<'static>, String> {
        let mut out = Gxt2 { entries: Vec::new() };
        for (n, raw) in text.lines().enumerate() {
            let line = raw.trim_start();
            if line.trim().is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some(eq) = line.find('=') else {
                return Err(format!("line {}: expected `label = text`", n + 1));
            };
            let key = line[..eq].trim();
            let mut value = &line[eq + 1..];
            value = value.strip_prefix(' ').unwrap_or(value);
            let hash = parse_label(key).ok_or_else(|| format!("line {}: empty label", n + 1))?;
            let mut t = String::with_capacity(value.len());
            let mut it = value.chars();
            while let Some(c) = it.next() {
                if c == '\\' {
                    match it.clone().next() {
                        Some('n') => {
                            it.next();
                            t.push('\n');
                            continue;
                        }
                        Some('r') => {
                            it.next();
                            t.push('\r');
                            continue;
                        }
                        _ => {}
                    }
                }
                t.push(c);
            }
            out.set(hash, t);
        }
        Ok(out)
    }

    pub fn into_owned(self) -> Gxt2<'static> {
        Gxt2 {
            entries: self
                .entries
                .into_iter()
                .map(|e| Entry { hash: e.hash, text: Cow::Owned(e.text.into_owned()) })
                .collect(),
        }
    }
}

/// A label as typed: `0x1234ABCD` (or bare 8 hex digits) is a hash, anything else is hashed.
pub fn parse_label(key: &str) -> Option<u32> {
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let hex = key.strip_prefix("0x").or_else(|| key.strip_prefix("0X"));
    if let Some(h) = hex {
        return u32::from_str_radix(h, 16).ok();
    }
    if key.len() == 8
        && key.bytes().all(|b| b.is_ascii_hexdigit())
        && key.bytes().any(|b| b.is_ascii_digit())
        && let Ok(h) = u32::from_str_radix(key, 16)
    {
        return Some(h);
    }
    Some(athanor_crypto::hash::joaat_lower(key.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut t = Gxt2::default();
        t.set(0x1234_5678, "Hello");
        t.set(0xDEAD_BEEF, "Wörld\nline");
        let bytes = t.write();
        assert_eq!(&bytes[0..4], b"2TXG");
        let back = Gxt2::parse(&bytes).unwrap();
        assert_eq!(back, t);
        assert_eq!(back.get(0xDEAD_BEEF), Some("Wörld\nline"));
        let text = back.to_text();
        assert!(text.starts_with("0x12345678 = Hello\r\n"));
        let again = Gxt2::from_text(&text).unwrap();
        assert_eq!(again.entries, back.into_owned().entries);
    }

    #[test]
    fn labels() {
        assert_eq!(parse_label("0x0000000A"), Some(10));
        assert_eq!(parse_label("DEADBEE1"), Some(0xDEAD_BEE1));
        assert_eq!(
            parse_label("FM_COR_AUTD"),
            Some(athanor_crypto::hash::joaat_lower(b"FM_COR_AUTD"))
        );
        assert!(Gxt2::parse(b"nope").is_err());
        assert_eq!(Gxt2::parse(&[0x32, 0x54, 0x58, 0x47, 5, 0, 0, 0]), Err(Gxt2Error::Short));
    }
}
