//! The tools' working parts, kept free of the UI: hashing text, reading a typed hash, the table
//! of known names, and the byte-pattern search.

use athanor_crypto::hash::{joaat, joaat_lower};

/// How text becomes bytes before hashing, as CodeWalker's hash generator offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    /// Every character outside ASCII becomes `?`, as .NET's ASCII encoding does.
    Ascii,
}

/// The JOAAT hash of `text`, optionally lowercased first as the game does for most names.
pub fn hash_text(text: &str, encoding: Encoding, lower: bool) -> u32 {
    let bytes: Vec<u8> = match encoding {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Ascii => {
            text.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).collect()
        }
    };
    if lower { joaat_lower(&bytes) } else { joaat(&bytes) }
}

/// A hash as unsigned decimal, signed decimal and hex, in CodeWalker's forms.
pub fn hash_forms(h: u32) -> (String, String, String) {
    (h.to_string(), (h as i32).to_string(), format!("0x{h:X}"))
}

/// How a typed hash is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Radix {
    Hex,
    Unsigned,
    Signed,
}

/// Reads a typed hash. Hex takes an optional `0x`; whitespace around it is ignored.
pub fn parse_hash(text: &str, radix: Radix) -> Result<u32, &'static str> {
    let s = text.trim();
    match radix {
        Radix::Hex => {
            let digits = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
            if digits.is_empty() || digits.len() > 8 {
                return Err("Invalid hex value");
            }
            u32::from_str_radix(digits, 16).map_err(|_| "Invalid hex value")
        }
        Radix::Unsigned => s.parse::<u32>().map_err(|_| "Invalid unsigned value"),
        Radix::Signed => s.parse::<i32>().map(|v| v as u32).map_err(|_| "Invalid signed value"),
    }
}

/// How word-like a match is, as CodeWalker ranks hash matches: letters, digits and `_` in runs
/// longer than two count, `-`, `.` and space continue a run, anything else ends it.
pub fn match_score(s: &str) -> f64 {
    let mut run = 0usize;
    let mut rank = 0usize;
    let mut len = 0usize;
    for c in s.chars() {
        len += 1;
        if c.is_alphanumeric() || c == '_' {
            run += 1;
        } else if matches!(c, ' ' | '-' | '.') {
        } else {
            if run > 2 {
                rank += run;
            }
            run = 0;
        }
    }
    if run > 2 {
        rank += run;
    }
    if len == 0 { 0.0 } else { rank as f64 / len as f64 }
}

/// Known strings by hash: one string pool and a table sorted by hash.
#[derive(Default)]
pub struct NameTable {
    pool: String,
    /// (hash, offset, length), sorted and without repeats.
    entries: Vec<(u32, u32, u32)>,
}

impl NameTable {
    /// Hashes each name as stored and lowercased, with and without its extension.
    pub fn build<'a>(names: impl Iterator<Item = &'a [u8]>) -> Self {
        let mut t = Self::default();
        let add = |t: &mut Self, s: &str| {
            if s.is_empty() || t.pool.len() + s.len() > u32::MAX as usize {
                return;
            }
            let off = t.pool.len() as u32;
            t.pool.push_str(s);
            t.entries.push((joaat(s.as_bytes()), off, s.len() as u32));
        };
        for raw in names {
            let Ok(name) = std::str::from_utf8(raw) else { continue };
            let lower = name.to_ascii_lowercase();
            add(&mut t, &lower);
            if lower != name {
                add(&mut t, name);
            }
            if let Some(dot) = lower.rfind('.').filter(|&d| d > 0) {
                add(&mut t, &lower[..dot]);
            }
        }
        let pool = std::mem::take(&mut t.pool);
        t.entries.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0).then_with(|| {
                pool[a.1 as usize..(a.1 + a.2) as usize]
                    .cmp(&pool[b.1 as usize..(b.1 + b.2) as usize])
            })
        });
        t.entries.dedup_by(|a, b| {
            a.0 == b.0
                && pool[a.1 as usize..(a.1 + a.2) as usize]
                    == pool[b.1 as usize..(b.1 + b.2) as usize]
        });
        t.pool = pool;
        t
    }

    /// Distinct strings in the table.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Every known string with this hash.
    pub fn get(&self, h: u32) -> impl Iterator<Item = &str> {
        let start = self.entries.partition_point(|e| e.0 < h);
        self.entries[start..]
            .iter()
            .take_while(move |e| e.0 == h)
            .map(|e| &self.pool[e.1 as usize..(e.1 + e.2) as usize])
    }
}

/// Strings from a text file, one per line, with surrounding quotes taken off, as CodeWalker
/// loads extra strings.
pub fn parse_string_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| {
            let s = l.trim();
            if s.len() > 2 && s.starts_with('"') && s.ends_with('"') {
                s[1..s.len() - 1].to_string()
            } else {
                s.to_string()
            }
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// What the binary search looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternKind {
    Hex,
    Ascii,
    Utf16,
}

/// The bytes to look for. Text is lowercased when the search ignores case; hex never is.
pub fn build_pattern(
    text: &str,
    kind: PatternKind,
    ignore_case: bool,
) -> Result<Vec<u8>, &'static str> {
    let bytes = match kind {
        PatternKind::Hex => {
            let digits: Vec<u8> = text
                .trim()
                .split(|c: char| c.is_whitespace() || c == ',' || c == '-')
                .flat_map(|w| {
                    w.strip_prefix("0x").or_else(|| w.strip_prefix("0X")).unwrap_or(w).bytes()
                })
                .collect();
            if !digits.len().is_multiple_of(2) {
                return Err("Hex needs two digits per byte");
            }
            let val = |d: u8| (d as char).to_digit(16).map(|v| v as u8);
            digits
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| Some(val(p[0])? << 4 | val(p[1])?))
                .collect::<Option<Vec<u8>>>()
                .ok_or("Not a hex string")?
        }
        PatternKind::Ascii => {
            if !text.is_ascii() {
                return Err("ASCII text only; use UTF-16 for other characters");
            }
            text.as_bytes().to_vec()
        }
        PatternKind::Utf16 => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
    };
    if bytes.is_empty() {
        return Err("Type something to search for");
    }
    Ok(if ignore_case && kind != PatternKind::Hex { bytes.to_ascii_lowercase() } else { bytes })
}

/// Extensions from a list like `.ydr, ytd`, lowercased, each with its dot.
pub fn parse_exts(text: &str) -> Vec<String> {
    text.split([',', ';', ' '])
        .map(|e| e.trim().trim_start_matches('*').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .map(|e| if e.starts_with('.') { e } else { format!(".{e}") })
        .collect()
}

/// Whether a file name (lowercased) passes the only-these and ignore-these lists.
pub fn ext_allowed(lower_name: &[u8], only: &[String], ignore: &[String]) -> bool {
    let ends = |e: &String| lower_name.ends_with(e.as_bytes());
    (only.is_empty() || only.iter().any(ends)) && !ignore.iter().any(ends)
}

/// A pattern ready to scan with: the bytes forwards, and reversed when asked and different.
pub struct Searcher {
    forward: memchr::memmem::Finder<'static>,
    backward: Option<memchr::memmem::Finder<'static>>,
    ignore_case: bool,
}

impl Searcher {
    pub fn new(pattern: &[u8], both_directions: bool, ignore_case: bool) -> Self {
        let rev: Vec<u8> = pattern.iter().rev().copied().collect();
        Self {
            forward: memchr::memmem::Finder::new(pattern).into_owned(),
            backward: (both_directions && rev != pattern)
                .then(|| memchr::memmem::Finder::new(&rev).into_owned()),
            ignore_case,
        }
    }

    /// The start of every match in `data`, ascending. Matches of one direction do not overlap.
    /// `scratch` holds the lowercased copy when case is ignored, reused between files.
    pub fn find(&self, data: &[u8], scratch: &mut Vec<u8>, limit: usize) -> Vec<u64> {
        let hay = if self.ignore_case {
            scratch.clear();
            scratch.extend(data.iter().map(u8::to_ascii_lowercase));
            scratch.as_slice()
        } else {
            data
        };
        let mut out: Vec<u64> = self.forward.find_iter(hay).take(limit).map(|i| i as u64).collect();
        if let Some(b) = &self.backward {
            out.extend(b.find_iter(hay).take(limit).map(|i| i as u64));
            out.sort_unstable();
            out.truncate(limit);
        }
        out
    }
}

/// Bytes as `4A 03 74 6E`, and the same as text with dots for what does not print.
pub fn hex_and_text(bytes: &[u8]) -> (String, String) {
    let hex = bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
    let text =
        bytes.iter().map(|&b| if (0x20..0x7F).contains(&b) { b as char } else { '.' }).collect();
    (hex, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_text() {
        assert_eq!(hash_text("adder", Encoding::Utf8, false), 0xB779_A091);
        assert_eq!(hash_text("ADDER", Encoding::Utf8, true), 0xB779_A091);
        assert_ne!(hash_text("ADDER", Encoding::Utf8, false), 0xB779_A091);
        assert_eq!(hash_text("é", Encoding::Ascii, false), joaat(b"?"));
        assert_eq!(hash_text("é", Encoding::Utf8, false), joaat("é".as_bytes()));
        let (u, s, x) = hash_forms(0xB779_A091);
        assert_eq!(u, "3078201489");
        assert_eq!(s, "-1216765807");
        assert_eq!(x, "0xB779A091");
    }

    #[test]
    fn reads_typed_hashes() {
        assert_eq!(parse_hash("0xB779A091", Radix::Hex), Ok(0xB779_A091));
        assert_eq!(parse_hash(" b779a091 ", Radix::Hex), Ok(0xB779_A091));
        assert!(parse_hash("123456789", Radix::Hex).is_err());
        assert!(parse_hash("xyz", Radix::Hex).is_err());
        assert_eq!(parse_hash("3078201489", Radix::Unsigned), Ok(0xB779_A091));
        assert_eq!(parse_hash("-1216765807", Radix::Signed), Ok(0xB779_A091));
        assert!(parse_hash("-1", Radix::Unsigned).is_err());
    }

    #[test]
    fn finds_known_names() {
        let names: [&[u8]; 3] = [b"Adder.yft", b"adder_hi.yft", b"common.rpf"];
        let t = NameTable::build(names.into_iter());
        assert_eq!(t.get(joaat(b"adder")).collect::<Vec<_>>(), ["adder"]);
        assert_eq!(t.get(joaat(b"adder.yft")).collect::<Vec<_>>(), ["adder.yft"]);
        assert_eq!(t.get(joaat(b"Adder.yft")).collect::<Vec<_>>(), ["Adder.yft"]);
        assert_eq!(t.get(joaat(b"common")).count(), 1);
        assert_eq!(t.get(joaat(b"nothing")).count(), 0);
        // adder.yft, Adder.yft, adder, adder_hi.yft, adder_hi, common.rpf, common
        assert_eq!(t.len(), 7);
        assert!(match_score("adder_hi") > match_score("a$b$c"));
        assert_eq!(parse_string_lines("\"one\"\r\n two \n\n"), ["one", "two"]);
    }

    #[test]
    fn builds_patterns() {
        assert_eq!(
            build_pattern("4a03746e", PatternKind::Hex, true),
            Ok(vec![0x4A, 3, 0x74, 0x6E])
        );
        assert_eq!(build_pattern("0x4A 03", PatternKind::Hex, false), Ok(vec![0x4A, 3]));
        assert!(build_pattern("4a0", PatternKind::Hex, false).is_err());
        assert!(build_pattern("zz", PatternKind::Hex, false).is_err());
        assert_eq!(build_pattern("AbC", PatternKind::Ascii, true), Ok(b"abc".to_vec()));
        assert_eq!(build_pattern("AbC", PatternKind::Ascii, false), Ok(b"AbC".to_vec()));
        assert_eq!(build_pattern("Hi", PatternKind::Utf16, true), Ok(vec![b'h', 0, b'i', 0]));
        assert!(build_pattern("", PatternKind::Ascii, false).is_err());
        assert!(build_pattern("é", PatternKind::Ascii, false).is_err());
    }

    #[test]
    fn searches_bytes() {
        let mut scratch = Vec::new();
        let s = Searcher::new(b"abc", false, true);
        assert_eq!(s.find(b"xxABCxabcabc", &mut scratch, 100), [2, 6, 9]);
        assert_eq!(s.find(b"xxABCxabcabc", &mut scratch, 2), [2, 6]);
        let s = Searcher::new(b"abc", false, false);
        assert_eq!(s.find(b"xxABCxabc", &mut scratch, 100), [6]);
        let s = Searcher::new(b"abc", true, false);
        assert_eq!(s.find(b"cba..abc", &mut scratch, 100), [0, 5]);
        let s = Searcher::new(b"aa", true, false);
        assert_eq!(s.find(b"aaaa", &mut scratch, 100), [0, 2]);
    }

    #[test]
    fn filters_extensions() {
        let only = parse_exts(".ysc, rel");
        assert_eq!(only, [".ysc", ".rel"]);
        assert!(ext_allowed(b"x.ysc", &only, &[]));
        assert!(!ext_allowed(b"x.ydr", &only, &[]));
        let ignore = parse_exts("*.ydr");
        assert!(!ext_allowed(b"x.ydr", &[], &ignore));
        assert!(ext_allowed(b"x.ymap", &[], &ignore));
        assert_eq!(hex_and_text(b"A\x00").0, "41 00");
        assert_eq!(hex_and_text(b"A\x00").1, "A.");
    }
}
