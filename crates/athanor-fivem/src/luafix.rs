//! Lua scripts rewritten so several resources' scripts can share one merged resource.
//!
//! A merge puts each source's files under `data/<source>/` and gives every script one Lua
//! state per side, under the merged resource's name. So a source's script is rewritten, outside
//! strings and comments, where it would see the difference:
//!
//! - globals another merged source's scripts define too (`Config`) are renamed for this source
//!   (`Config_<source>`), wherever they are used as a name and not as a field (`x.Config`);
//! - `LoadResourceFile` and `SaveResourceFile` on its own resource (its name, quoted, or
//!   `GetCurrentResourceName()`, or a variable, as scripts keep that name in one) take the
//!   path under its folder; a path that is not a plain string cannot be rewritten;
//! - its own name quoted on its own (`exports['name']`, `GetResourceState('name')`) becomes the
//!   merged resource's name.

use std::collections::{HashMap, HashSet};

/// What to rewrite in one source's scripts.
#[derive(Debug, Clone, Default)]
pub struct Fix {
    /// Global name and the name it takes.
    pub renames: HashMap<String, String>,
    /// The source's own name, lowercase.
    pub own: String,
    /// The merged resource's name.
    pub merged: String,
    /// The folder its files are under in the merged resource, with a trailing `/`.
    pub prefix: String,
}

impl Fix {
    /// Whether rewriting can change anything.
    pub fn is_noop(&self) -> bool {
        self.renames.is_empty() && self.own.is_empty()
    }
}

/// The globals a Lua file defines at its top level: `Name = ...` and `function Name...` at the
/// start of a line, case kept. Names the file declares `local` (decompiled scripts declare
/// `local L0_1` and assign it at the top level later) are its own, not globals.
pub fn globals(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut locals = HashSet::new();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("local ") else { continue };
        let rest = rest.trim_start();
        let rest = rest.strip_prefix("function ").unwrap_or(rest);
        let names = rest.split('=').next().unwrap_or("");
        for n in names.split(',') {
            let n = n.trim();
            let end = n
                .bytes()
                .position(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
                .unwrap_or(n.len());
            if end > 0 {
                locals.insert(n[..end].to_string());
            }
        }
    }
    for line in text.lines() {
        let (rest, func) = match line.strip_prefix("function ") {
            Some(r) => (r.trim_start(), true),
            None => (line, false),
        };
        let end = rest
            .bytes()
            .position(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
            .unwrap_or(rest.len());
        let name = &rest[..end];
        if name.is_empty() || name.as_bytes()[0].is_ascii_digit() || is_keyword(name) {
            continue;
        }
        let after = rest[end..].trim_start();
        let assigns = after.starts_with('=') && !after.starts_with("==");
        if (func || assigns) && !locals.contains(name) {
            out.insert(name.to_string());
        }
    }
    out
}

fn is_keyword(w: &str) -> bool {
    matches!(
        w,
        "and"
            | "break"
            | "do"
            | "else"
            | "elseif"
            | "end"
            | "false"
            | "for"
            | "function"
            | "goto"
            | "if"
            | "in"
            | "local"
            | "nil"
            | "not"
            | "or"
            | "repeat"
            | "return"
            | "then"
            | "true"
            | "until"
            | "while"
    )
}

/// The level of a long bracket opening at `s[i]` (`[[` is 0, `[==[` is 2).
fn long_open(s: &[u8], i: usize) -> Option<usize> {
    if s.get(i) != Some(&b'[') {
        return None;
    }
    let mut j = i + 1;
    while s.get(j) == Some(&b'=') {
        j += 1;
    }
    (s.get(j) == Some(&b'[')).then_some(j - i - 1)
}

/// The end (exclusive) of a long bracket of `level` opened at `i`.
fn long_end(s: &[u8], i: usize, level: usize) -> usize {
    let mut j = i + level + 2;
    while j < s.len() {
        if s[j] == b']' {
            let mut k = j + 1;
            let mut n = 0;
            while s.get(k) == Some(&b'=') {
                k += 1;
                n += 1;
            }
            if n == level && s.get(k) == Some(&b']') {
                return k + 1;
            }
        }
        j += 1;
    }
    s.len()
}

/// The end (exclusive) of a quoted string opened at `i`.
fn quoted_end(s: &[u8], i: usize) -> usize {
    let q = s[i];
    let mut j = i + 1;
    while j < s.len() {
        match s[j] {
            b'\\' => j += 2,
            c if c == q => return j + 1,
            b'\n' => return j,
            _ => j += 1,
        }
    }
    s.len()
}

fn skip_ws(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && s[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn ident_end(s: &[u8], i: usize) -> usize {
    let mut j = i;
    while j < s.len() && (s[j].is_ascii_alphanumeric() || s[j] == b'_') {
        j += 1;
    }
    j
}

/// Rewrites one script as `fix` says. `Err` names what cannot be rewritten (a resource file
/// loaded by a path built at run time).
pub fn rewrite(text: &str, fix: &Fix) -> Result<String, String> {
    let s = text.as_bytes();
    let mut out = String::with_capacity(text.len() + 64);
    let mut i = 0;
    let mut last = 0;
    // The last significant byte before here, to tell a field (`x.Config`) from a name.
    let mut prev: u8 = b' ';
    while i < s.len() {
        let c = s[i];
        if c == b'-' && s.get(i + 1) == Some(&b'-') {
            i = match long_open(s, i + 2) {
                Some(l) => long_end(s, i + 2, l),
                None => s[i..].iter().position(|&b| b == b'\n').map_or(s.len(), |p| i + p),
            };
            continue;
        }
        if c == b'\'' || c == b'"' {
            let e = quoted_end(s, i);
            if !fix.own.is_empty()
                && e - i >= 2
                && text[i + 1..e - 1].eq_ignore_ascii_case(&fix.own)
            {
                out.push_str(&text[last..i]);
                out.push(c as char);
                out.push_str(&fix.merged);
                out.push(c as char);
                last = e;
            }
            i = e;
            prev = b'"';
            continue;
        }
        if let Some(l) = long_open(s, i) {
            i = long_end(s, i, l);
            prev = b'"';
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let e = ident_end(s, i);
            let word = &text[i..e];
            let field = prev == b'.' || prev == b':';
            if !field && let Some(to) = fix.renames.get(word) {
                out.push_str(&text[last..i]);
                out.push_str(to);
                last = e;
            } else if !field
                && !fix.own.is_empty()
                && (word == "LoadResourceFile" || word == "SaveResourceFile")
                && let Some((at, end)) = own_file_path(text, e, fix)?
            {
                // The path's string: put it under the source's folder; the resource named
                // as a string becomes the merged one.
                out.push_str(&text[last..i]);
                out.push_str(&own_to_merged(&text[i..at + 1], fix));
                let q = s[at];
                let path = &text[at + 1..end - 1];
                let path = path.trim_start_matches("./").trim_start_matches('/');
                out.push_str(&fix.prefix);
                out.push_str(path);
                out.push(q as char);
                last = end;
                i = end;
                prev = b'"';
                continue;
            }
            i = e;
            prev = b'a';
            continue;
        }
        if !c.is_ascii_whitespace() {
            prev = c;
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    Ok(out)
}

/// After `LoadResourceFile` at `i`: when its resource is this source's own, the span of the
/// path string (start at its quote, end past its closing quote). `Ok(None)` when it names
/// another resource; `Err` when it is this source's but the path is not a plain string.
fn own_file_path(text: &str, i: usize, fix: &Fix) -> Result<Option<(usize, usize)>, String> {
    let s = text.as_bytes();
    let mut j = skip_ws(s, i);
    if s.get(j) != Some(&b'(') {
        // Kept under another name (`L = LoadResourceFile`, as decompiled scripts do): its
        // calls cannot be followed.
        return Err(format!("LoadResourceFile kept under another name near: {}", snippet(text, i)));
    }
    j = skip_ws(s, j + 1);
    // The resource: a string, GetCurrentResourceName(), or a variable holding it.
    match s.get(j) {
        Some(b'\'' | b'"') => {
            let e = quoted_end(s, j);
            if !text[j + 1..e - 1].eq_ignore_ascii_case(&fix.own) {
                return Ok(None);
            }
            j = e;
        }
        Some(c) if c.is_ascii_alphabetic() || *c == b'_' => {
            let st = j;
            let e = ident_end(s, st);
            j = skip_ws(s, e);
            if s.get(j) == Some(&b'(') {
                if &text[st..e] != "GetCurrentResourceName" {
                    return Ok(None);
                }
                j = skip_ws(s, j + 1);
                if s.get(j) != Some(&b')') {
                    return Ok(None);
                }
                j += 1;
            }
        }
        _ => return Ok(None),
    }
    j = skip_ws(s, j);
    if s.get(j) != Some(&b',') {
        return Ok(None);
    }
    j = skip_ws(s, j + 1);
    match s.get(j) {
        Some(b'\'' | b'"') => {
            let e = quoted_end(s, j);
            let k = skip_ws(s, e);
            // A path continued at run time (`'x/' .. name`) cannot be moved.
            if s.get(k) == Some(&b'.') && s.get(k + 1) == Some(&b'.') {
                return Err(format!(
                    "a resource file loaded by a path built at run time near: {}",
                    snippet(text, i)
                ));
            }
            Ok(Some((j, e)))
        }
        _ => Err(format!(
            "a resource file loaded by a path built at run time near: {}",
            snippet(text, i)
        )),
    }
}

/// `span` with the source's own name, quoted, turned into the merged resource's.
fn own_to_merged(span: &str, fix: &Fix) -> String {
    let mut out = String::with_capacity(span.len());
    let b = span.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if (b[i] == b'\'' || b[i] == b'"') && span.len() >= i + fix.own.len() + 2 {
            let end = i + 1 + fix.own.len();
            if b.get(end) == Some(&b[i]) && span[i + 1..end].eq_ignore_ascii_case(&fix.own) {
                out.push(b[i] as char);
                out.push_str(&fix.merged);
                out.push(b[i] as char);
                i = end + 1;
                continue;
            }
        }
        out.push(b[i] as char);
        i += 1;
    }
    out
}

fn snippet(text: &str, i: usize) -> String {
    let start = text[..i].rfind('\n').map_or(0, |p| p + 1);
    let end = text[i..].find('\n').map_or(text.len(), |p| i + p);
    text[start..end].trim().chars().take(80).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix() -> Fix {
        Fix {
            renames: [("Config".to_string(), "Config_zmap".to_string())].into(),
            own: "tstudio_zmapdata".into(),
            merged: "hrp_maps1".into(),
            prefix: "data/tstudio_zmapdata/".into(),
        }
    }

    #[test]
    fn rewrites_names_paths_and_own_name() {
        let src = "Config = {}\nConfig.Doors = 1 -- Config in a comment\nlocal t = { x = Config }\n\
                   print('Config', a.Config, b:Config())\n\
                   local f = LoadResourceFile(GetCurrentResourceName(), 'elevators/a.json')\n\
                   local g = LoadResourceFile(\"tstudio_zmapdata\", \"./b.json\")\n\
                   local h = LoadResourceFile('other', 'c.json')\n\
                   local r = GetCurrentResourceName()\nlocal k = LoadResourceFile(r, 'd.json')\n\
                   exports['tstudio_zmapdata']:x() TriggerEvent('tstudio_zmapdata:open')\n";
        let out = rewrite(src, &fix()).unwrap();
        assert!(
            out.starts_with("Config_zmap = {}\nConfig_zmap.Doors = 1 -- Config in a comment\n")
        );
        assert!(out.contains("{ x = Config_zmap }"));
        assert!(out.contains("print('Config', a.Config, b:Config())"));
        assert!(
            out.contains("(GetCurrentResourceName(), 'data/tstudio_zmapdata/elevators/a.json')")
        );
        assert!(out.contains("(\"hrp_maps1\", \"data/tstudio_zmapdata/b.json\")"));
        assert!(out.contains("LoadResourceFile('other', 'c.json')"));
        assert!(out.contains("LoadResourceFile(r, 'data/tstudio_zmapdata/d.json')"));
        assert!(out.contains("exports['hrp_maps1']"));
        assert!(out.contains("'tstudio_zmapdata:open'"));
        let dynamic = "LoadResourceFile(GetCurrentResourceName(), 'x/' .. name)";
        assert!(rewrite(dynamic, &fix()).is_err());
        assert!(rewrite("LoadResourceFile(GetCurrentResourceName(), path)", &fix()).is_err());
        assert!(rewrite("L0_1 = LoadResourceFile\nL0_1(a, 'x')", &fix()).is_err());
        assert_eq!(
            globals("local L0_1, L1_1\nL0_1 = 1\nL1_1 = 2\nG = 3\n"),
            ["G".to_string()].into()
        );
        assert_eq!(
            globals("Config = {}\nfunction Foo() end\nlocal x = 1\nif a == b then end"),
            ["Config".to_string(), "Foo".to_string()].into()
        );
    }
}
