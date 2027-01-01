//! Just enough Lua to read a resource manifest: its top-level directive calls.
//!
//! A manifest is a Lua script whose statements are calls such as `fx_version 'cerulean'`,
//! `data_file 'DLC_ITYP_REQUEST' 'stream/a.ytyp'`, `data_file('X')('p')` and
//! `files { 'a', "b", [[c]] }`. Each statement becomes a [`Directive`]: its name and its
//! arguments, strings or tables of strings, with the line it starts on and its byte span, so
//! a fix can rewrite or remove it in place. Comments (`--` and `--[[ ]]`) are skipped, and
//! anything else (locals, functions, conditions) is stepped over without failing.

/// One argument of a directive call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arg {
    Str(String),
    /// A table constructor's string values, in order; keys and other values are left out.
    List(Vec<String>),
}

impl Arg {
    /// The strings the argument holds: one, or a table's.
    pub fn strings(&self) -> &[String] {
        match self {
            Self::Str(s) => std::slice::from_ref(s),
            Self::List(v) => v,
        }
    }
}

/// A top-level call: `name arg arg ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directive {
    pub name: String,
    pub args: Vec<Arg>,
    /// One-based line of the name.
    pub line: u32,
    /// Byte span of the whole statement in the source.
    pub span: (usize, usize),
}

impl Directive {
    /// The first argument's first string.
    pub fn first(&self) -> Option<&str> {
        self.args.first().and_then(|a| a.strings().first()).map(String::as_str)
    }

    /// Every string of every argument after the first `skip`.
    pub fn strings(&self, skip: usize) -> impl Iterator<Item = &str> {
        self.args.iter().skip(skip).flat_map(|a| a.strings().iter().map(String::as_str))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(String),
    Str(String),
    Punct(u8),
    Other,
}

struct Lexer<'a> {
    s: &'a [u8],
    i: usize,
    line: u32,
}

/// The level of a long bracket opening at `s[i]` (`[[` is 0, `[==[` is 2), if one opens there.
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

impl<'a> Lexer<'a> {
    /// Skips a long bracket opened at `self.i` with `level` `=`s, returning its contents.
    fn long(&mut self, level: usize) -> &'a [u8] {
        let start = self.i + level + 2;
        let mut j = start;
        while j < self.s.len() {
            if self.s[j] == b']' {
                let mut k = j + 1;
                while self.s.get(k) == Some(&b'=') {
                    k += 1;
                }
                if k - j - 1 == level && self.s.get(k) == Some(&b']') {
                    let body = &self.s[start..j];
                    self.line += memchr::memchr_iter(b'\n', body).count() as u32;
                    self.i = k + 1;
                    return body;
                }
            }
            j += 1;
        }
        let body = &self.s[start.min(self.s.len())..];
        self.line += memchr::memchr_iter(b'\n', body).count() as u32;
        self.i = self.s.len();
        body
    }

    /// The next token, with its line and start offset.
    fn next(&mut self) -> Option<(Tok, u32, usize)> {
        let s = self.s;
        loop {
            let c = *s.get(self.i)?;
            match c {
                b'\n' => {
                    self.line += 1;
                    self.i += 1;
                }
                b' ' | b'\t' | b'\r' | 0x0B | 0x0C => self.i += 1,
                b'-' if s.get(self.i + 1) == Some(&b'-') => {
                    self.i += 2;
                    if let Some(level) = long_open(s, self.i) {
                        self.long(level);
                    } else {
                        self.i =
                            memchr::memchr(b'\n', &s[self.i..]).map_or(s.len(), |n| self.i + n);
                    }
                }
                // A UTF-8 byte order mark.
                0xEF if s[self.i..].starts_with(&[0xEF, 0xBB, 0xBF]) => self.i += 3,
                _ => break,
            }
        }
        let (start, line) = (self.i, self.line);
        let c = s[self.i];
        let tok = if c.is_ascii_alphabetic() || c == b'_' {
            let end = s[self.i..]
                .iter()
                .position(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
                .map_or(s.len(), |n| self.i + n);
            let w = String::from_utf8_lossy(&s[self.i..end]).into_owned();
            self.i = end;
            Tok::Word(w)
        } else if c == b'\'' || c == b'"' {
            let mut out = Vec::new();
            let mut j = self.i + 1;
            while j < s.len() && s[j] != c && s[j] != b'\n' {
                if s[j] == b'\\' && j + 1 < s.len() {
                    j += 1;
                    out.push(match s[j] {
                        b'n' => b'\n',
                        b't' => b'\t',
                        o => o,
                    });
                } else {
                    out.push(s[j]);
                }
                j += 1;
            }
            self.i = (j + 1).min(s.len());
            Tok::Str(String::from_utf8_lossy(&out).into_owned())
        } else if let Some(level) = long_open(s, self.i) {
            Tok::Str(String::from_utf8_lossy(self.long(level)).into_owned())
        } else if b"(){},;=[].".contains(&c) {
            self.i += 1;
            Tok::Punct(c)
        } else {
            self.i += 1;
            Tok::Other
        };
        Some((tok, line, start))
    }
}

/// Calls `f` with every string literal of a script and the word before it, past an opening
/// parenthesis: `RequestIpl("x")` and `RequestIpl "x"` give `("x", "RequestIpl")`, a table's
/// entries and other arguments `None`.
pub fn literals(text: &str, mut f: impl FnMut(&str, Option<&str>)) {
    let mut lx = Lexer { s: text.as_bytes(), i: 0, line: 1 };
    let mut call: Option<String> = None;
    while let Some((tok, _, _)) = lx.next() {
        match tok {
            Tok::Word(w) => call = Some(w),
            Tok::Punct(b'(') => {}
            Tok::Str(s) => {
                f(&s, call.as_deref());
                call = None;
            }
            _ => call = None,
        }
    }
}

/// The directives of a manifest, in order.
pub fn parse(text: &str) -> Vec<Directive> {
    let mut lx = Lexer { s: text.as_bytes(), i: 0, line: 1 };
    let mut toks = Vec::new();
    while let Some(t) = lx.next() {
        toks.push((t.0, t.1, t.2, lx.i));
    }
    let mut out = Vec::new();
    let mut k = 0;
    while k < toks.len() {
        let Tok::Word(name) = &toks[k].0 else {
            k += 1;
            continue;
        };
        // `x = ...` and `local x` are not calls; `a.b` is skipped whole.
        if matches!(toks.get(k + 1).map(|t| &t.0), Some(Tok::Punct(b'=' | b'.')))
            || matches!(
                name.as_str(),
                "local"
                    | "function"
                    | "end"
                    | "if"
                    | "then"
                    | "else"
                    | "return"
                    | "for"
                    | "do"
                    | "while"
            )
        {
            k += 1;
            continue;
        }
        let (line, start) = (toks[k].1, toks[k].2);
        let mut end = toks[k].3;
        let mut args = Vec::new();
        let mut j = k + 1;
        loop {
            match toks.get(j).map(|t| &t.0) {
                Some(Tok::Str(s)) => {
                    args.push(Arg::Str(s.clone()));
                    end = toks[j].3;
                    j += 1;
                }
                Some(Tok::Punct(b'{')) => {
                    let (list, nj) = table(&toks, j + 1);
                    args.push(Arg::List(list));
                    end = toks.get(nj - 1).map_or(end, |t| t.3);
                    j = nj;
                }
                Some(Tok::Punct(b'(')) => {
                    // `(a, b, {..})`: every value inside, one argument each.
                    j += 1;
                    let mut depth = 1;
                    while let Some(t) = toks.get(j) {
                        match &t.0 {
                            Tok::Punct(b'(') => depth += 1,
                            Tok::Punct(b')') => {
                                depth -= 1;
                                if depth == 0 {
                                    end = t.3;
                                    j += 1;
                                    break;
                                }
                            }
                            Tok::Str(s) if depth == 1 => args.push(Arg::Str(s.clone())),
                            Tok::Punct(b'{') if depth == 1 => {
                                let (list, nj) = table(&toks, j + 1);
                                args.push(Arg::List(list));
                                j = nj;
                                continue;
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                }
                _ => break,
            }
        }
        // A word alone is a bare expression, not a directive (for example a stray `end`).
        if !args.is_empty() {
            if matches!(toks.get(j).map(|t| &t.0), Some(Tok::Punct(b';'))) {
                end = toks[j].3;
                j += 1;
            }
            out.push(Directive { name: name.clone(), args, line, span: (start, end) });
        }
        k = j.max(k + 1);
    }
    out
}

/// The strings of a table constructor whose `{` came just before `j`; returns them and the
/// index past the closing `}`. Nested tables are flattened.
fn table(toks: &[(Tok, u32, usize, usize)], mut j: usize) -> (Vec<String>, usize) {
    let mut v = Vec::new();
    let mut depth = 1;
    while let Some(t) = toks.get(j) {
        match &t.0 {
            Tok::Punct(b'{') => depth += 1,
            Tok::Punct(b'}') => {
                depth -= 1;
                if depth == 0 {
                    return (v, j + 1);
                }
            }
            // `key = 'value'`: the value only.
            Tok::Str(s) => v.push(s.clone()),
            _ => {}
        }
        j += 1;
    }
    (v, j)
}

/// A Lua string literal for `s`, single-quoted as manifests usually are.
pub fn quote(s: &str) -> String {
    if s.contains(['\'', '\\', '\n']) {
        let mut o = String::with_capacity(s.len() + 2);
        o.push('"');
        for c in s.chars() {
            match c {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                '\n' => o.push_str("\\n"),
                c => o.push(c),
            }
        }
        o.push('"');
        o
    } else {
        format!("'{s}'")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_call_form() {
        let m = "\u{feff}fx_version 'cerulean'\n\
                 game \"gta5\"\n\
                 --[[ data_file 'X' 'no.ytyp' ]]\n\
                 data_file 'DLC_ITYP_REQUEST' 'stream/a.ytyp' -- data_file 'X' 'no2'\n\
                 data_file('DLC_ITYP_REQUEST')('B.ytyp')\n\
                 files {\n  'c.meta',\n  [[d/*.meta]],\n}\n\
                 local x = 1\n\
                 client_scripts({ 'a.lua', 'b.lua' });\n\
                 this_is_a_map 'yes'";
        let d = parse(m);
        let names: Vec<&str> = d.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "fx_version",
                "game",
                "data_file",
                "data_file",
                "files",
                "client_scripts",
                "this_is_a_map"
            ]
        );
        assert_eq!(d[2].strings(0).collect::<Vec<_>>(), ["DLC_ITYP_REQUEST", "stream/a.ytyp"]);
        assert_eq!(d[3].strings(1).collect::<Vec<_>>(), ["B.ytyp"]);
        assert_eq!(d[4].strings(0).collect::<Vec<_>>(), ["c.meta", "d/*.meta"]);
        assert_eq!(d[4].line, 6);
        assert_eq!(d[5].strings(0).count(), 2);
        assert_eq!(&m[d[5].span.0..d[5].span.1], "client_scripts({ 'a.lua', 'b.lua' });");
        assert_eq!(d[6].first(), Some("yes"));
    }

    #[test]
    fn quotes() {
        assert_eq!(quote("a/b.meta"), "'a/b.meta'");
        assert_eq!(quote("it's"), "\"it's\"");
    }
}
