//! XML read with byte ranges, so a package can edit a game file by splicing text: whatever the
//! edit does not touch (comments, layout, attribute order) is kept byte for byte.
//!
//! [`Doc::parse`] builds a flat list of elements; [`Doc::select`] evaluates the XPath subset
//! that `.oiv` packages use; [`apply`] runs one `<add>`, `<replace>` or `<remove>` command.

use std::borrow::Cow;
use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlError {
    pub at: usize,
    pub msg: Cow<'static, str>,
}

impl std::fmt::Display for XmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (at byte {})", self.msg, self.at)
    }
}

impl std::error::Error for XmlError {}

fn err<T>(at: usize, msg: impl Into<Cow<'static, str>>) -> Result<T, XmlError> {
    Err(XmlError { at, msg: msg.into() })
}

/// One element.
#[derive(Debug, Clone)]
pub struct El {
    /// The tag name.
    pub name: Range<usize>,
    /// Attribute names and raw (still escaped) values.
    pub attrs: Vec<(Range<usize>, Range<usize>)>,
    /// From `<` of the start tag to just past `>` of the end tag (or of a self-closing tag).
    pub range: Range<usize>,
    /// Just past `>` of the start tag.
    pub tag_end: usize,
    /// Where the end tag starts (`</`), or `tag_end` for a self-closing tag.
    pub close: usize,
    pub self_closing: bool,
    pub parent: u32,
    pub children: Vec<u32>,
}

/// A parsed document. Element 0 is the root element.
#[derive(Debug, Clone)]
pub struct Doc<'a> {
    pub src: &'a str,
    pub els: Vec<El>,
}

pub const NONE: u32 = u32::MAX;

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':') || b >= 0x80
}

/// Replaces the five predefined entities and character references.
pub fn unescape(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..semi];
        let ch = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Escapes text for an element or attribute value.
pub fn escape(s: &str) -> Cow<'_, str> {
    if !s.contains(['<', '>', '&', '"']) {
        return Cow::Borrowed(s);
    }
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '&' => o.push_str("&amp;"),
            '"' => o.push_str("&quot;"),
            c => o.push(c),
        }
    }
    Cow::Owned(o)
}

impl<'a> Doc<'a> {
    pub fn parse(src: &'a str) -> Result<Self, XmlError> {
        let b = src.as_bytes();
        let mut i = if b.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
        let mut els: Vec<El> = Vec::new();
        let mut stack: Vec<u32> = Vec::new();
        let mut done = false;
        while i < b.len() {
            let Some(lt) = memchr::memchr(b'<', &b[i..]) else { break };
            i += lt;
            let rest = &b[i..];
            if rest.starts_with(b"<!--") {
                let Some(e) = memchr::memmem::find(&rest[4..], b"-->") else {
                    return err(i, "a comment does not end");
                };
                i += 4 + e + 3;
            } else if rest.starts_with(b"<![CDATA[") {
                let Some(e) = memchr::memmem::find(&rest[9..], b"]]>") else {
                    return err(i, "a CDATA section does not end");
                };
                i += 9 + e + 3;
            } else if rest.starts_with(b"<?") {
                let Some(e) = memchr::memmem::find(&rest[2..], b"?>") else {
                    return err(i, "a processing instruction does not end");
                };
                i += 2 + e + 2;
            } else if rest.starts_with(b"<!") {
                // A doctype, possibly with an internal subset.
                let mut depth = 0i32;
                let mut j = 2;
                while j < rest.len() {
                    match rest[j] {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        b'>' if depth <= 0 => break,
                        _ => {}
                    }
                    j += 1;
                }
                i += j + 1;
            } else if rest.starts_with(b"</") {
                let start = i;
                let mut j = i + 2;
                while j < b.len() && is_name_byte(b[j]) {
                    j += 1;
                }
                let name = &src[i + 2..j];
                let Some(gt) = memchr::memchr(b'>', &b[j..]) else {
                    return err(i, "an end tag does not end");
                };
                let Some(top) = stack.pop() else {
                    return err(i, format!("</{name}> closes nothing"));
                };
                let el = &mut els[top as usize];
                if &src[el.name.clone()] != name {
                    return err(i, format!("</{name}> closes <{}>", &src[el.name.clone()]));
                }
                el.close = start;
                i = j + gt + 1;
                el.range.end = i;
                if stack.is_empty() {
                    done = true;
                }
            } else {
                if done {
                    return err(i, "a second root element");
                }
                let start = i;
                let mut j = i + 1;
                while j < b.len() && is_name_byte(b[j]) {
                    j += 1;
                }
                if j == i + 1 {
                    return err(i, "a tag without a name");
                }
                let name = i + 1..j;
                let mut attrs = Vec::new();
                let self_closing;
                loop {
                    while j < b.len() && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    match b.get(j) {
                        None => return err(start, "a tag does not end"),
                        Some(b'>') => {
                            self_closing = false;
                            j += 1;
                            break;
                        }
                        Some(b'/') if b.get(j + 1) == Some(&b'>') => {
                            self_closing = true;
                            j += 2;
                            break;
                        }
                        _ => {}
                    }
                    let an = j;
                    while j < b.len() && is_name_byte(b[j]) {
                        j += 1;
                    }
                    if j == an {
                        return err(j, "a bad attribute");
                    }
                    let aname = an..j;
                    while j < b.len() && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if b.get(j) != Some(&b'=') {
                        return err(j, "an attribute without a value");
                    }
                    j += 1;
                    while j < b.len() && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    let q = match b.get(j) {
                        Some(&q @ (b'"' | b'\'')) => q,
                        _ => return err(j, "an attribute value without quotes"),
                    };
                    let Some(e) = memchr::memchr(q, &b[j + 1..]) else {
                        return err(j, "an attribute value does not end");
                    };
                    attrs.push((aname, j + 1..j + 1 + e));
                    j += e + 2;
                }
                let parent = stack.last().copied().unwrap_or(NONE);
                let id = els.len() as u32;
                if parent != NONE {
                    els[parent as usize].children.push(id);
                }
                els.push(El {
                    name,
                    attrs,
                    range: start..j,
                    tag_end: j,
                    close: j,
                    self_closing,
                    parent,
                    children: Vec::new(),
                });
                if self_closing {
                    if stack.is_empty() {
                        done = true;
                    }
                } else {
                    stack.push(id);
                }
                i = j;
            }
        }
        if let Some(&open) = stack.last() {
            return err(
                els[open as usize].range.start,
                format!("<{}> is never closed", &src[els[open as usize].name.clone()]),
            );
        }
        if els.is_empty() {
            return err(0, "no root element");
        }
        Ok(Self { src, els })
    }

    pub fn name(&self, e: u32) -> &'a str {
        &self.src[self.els[e as usize].name.clone()]
    }

    pub fn attr(&self, e: u32, name: &str) -> Option<Cow<'a, str>> {
        self.els[e as usize]
            .attrs
            .iter()
            .find(|(n, _)| self.src[n.clone()].eq_ignore_ascii_case(name))
            .map(|(_, v)| unescape(&self.src[v.clone()]))
    }

    pub fn children(&self, e: u32) -> &[u32] {
        &self.els[e as usize].children
    }

    /// The first child with this name, case ignored.
    pub fn child(&self, e: u32, name: &str) -> Option<u32> {
        self.children(e).iter().copied().find(|&c| self.name(c).eq_ignore_ascii_case(name))
    }

    /// The raw markup inside an element.
    pub fn inner(&self, e: u32) -> &'a str {
        let el = &self.els[e as usize];
        if el.self_closing { "" } else { &self.src[el.tag_end..el.close] }
    }

    /// The element as written.
    pub fn outer(&self, e: u32) -> &'a str {
        &self.src[self.els[e as usize].range.clone()]
    }

    /// All text inside, tags dropped, entities replaced, CDATA kept as is.
    pub fn text(&self, e: u32) -> String {
        let s = self.inner(e);
        let b = s.as_bytes();
        let mut out = String::new();
        let mut i = 0;
        while i < b.len() {
            match memchr::memchr(b'<', &b[i..]) {
                None => {
                    out.push_str(&unescape(&s[i..]));
                    break;
                }
                Some(k) => {
                    out.push_str(&unescape(&s[i..i + k]));
                    i += k;
                    let r = &s[i..];
                    if let Some(body) = r.strip_prefix("<![CDATA[") {
                        let e = body.find("]]>").unwrap_or(body.len());
                        out.push_str(&body[..e]);
                        i += (e + 12).min(r.len());
                    } else if let Some(body) = r.strip_prefix("<!--") {
                        i += body.find("-->").map_or(r.len(), |e| e + 7);
                    } else {
                        i += r.find('>').map_or(r.len(), |e| e + 1);
                    }
                }
            }
        }
        out
    }

    fn descendants_or_self(&self, e: u32, out: &mut Vec<u32>) {
        out.push(e);
        for &c in self.children(e) {
            self.descendants_or_self(c, out);
        }
    }

    /// Evaluates an XPath. Supported: absolute and relative location paths, `//`, `*`, `.`,
    /// `..`, and predicates with positions, `last()`, `@attr`, child names, `text()`, `.`,
    /// `=`, `!=`, `contains()`, `starts-with()`, `not()`, `and`, `or`. Results are in
    /// document order, without duplicates.
    pub fn select(&self, xpath: &str) -> Result<Vec<u32>, XmlError> {
        let path = xpath.trim();
        if path.is_empty() {
            return err(0, "an empty XPath");
        }
        // The context of an absolute path is the document, whose only child is the root.
        let (mut ctx, rest, mut desc) = if let Some(r) = path.strip_prefix("//") {
            (vec![NONE], r, true)
        } else if let Some(r) = path.strip_prefix('/') {
            (vec![NONE], r, false)
        } else {
            (vec![0], path, false)
        };
        for (step, next_desc) in split_steps(rest) {
            let step = step.trim();
            let (name, preds) = split_preds(step)?;
            let mut next = Vec::new();
            for &c in &ctx {
                // The candidates this step looks at, grouped by the node they hang off, so
                // positions count per parent as in XPath.
                let bases: Vec<u32> = if desc {
                    if c == NONE {
                        let mut v = vec![NONE];
                        self.descendants_or_self(0, &mut v);
                        v
                    } else {
                        let mut v = Vec::new();
                        self.descendants_or_self(c, &mut v);
                        v
                    }
                } else {
                    vec![c]
                };
                for base in bases {
                    let mut cand: Vec<u32> = match name {
                        "." => vec![base],
                        ".." => {
                            if base == NONE || self.els[base as usize].parent == NONE {
                                vec![]
                            } else {
                                vec![self.els[base as usize].parent]
                            }
                        }
                        _ => {
                            let kids: &[u32] =
                                if base == NONE { &[0] } else { self.children(base) };
                            kids.iter()
                                .copied()
                                .filter(|&e| name == "*" || self.name(e) == name)
                                .collect()
                        }
                    };
                    for p in &preds {
                        let expr = Expr::parse(p)?;
                        let n = cand.len();
                        let mut kept = Vec::with_capacity(n);
                        for (i, &e) in cand.iter().enumerate() {
                            if self.test(&expr, e, i + 1, n) {
                                kept.push(e);
                            }
                        }
                        cand = kept;
                    }
                    next.extend(cand);
                }
            }
            next.sort_unstable();
            next.dedup();
            ctx = next;
            desc = next_desc;
        }
        ctx.retain(|&e| e != NONE);
        Ok(ctx)
    }

    fn test(&self, ex: &Expr, e: u32, pos: usize, last: usize) -> bool {
        match ex {
            Expr::Num(n) => *n as usize == pos,
            Expr::Last => pos == last,
            Expr::Or(a, b) => self.test(a, e, pos, last) || self.test(b, e, pos, last),
            Expr::And(a, b) => self.test(a, e, pos, last) && self.test(b, e, pos, last),
            Expr::Not(a) => !self.test(a, e, pos, last),
            Expr::Cmp(a, eq, b) => {
                let l = self.values(a, e, pos, last);
                let r = self.values(b, e, pos, last);
                let hit = l.iter().any(|x| r.iter().any(|y| x == y));
                if *eq { hit } else { !l.is_empty() && !hit }
            }
            Expr::Func(f, a, b) => {
                let l = self.values(a, e, pos, last);
                let r = self.values(b, e, pos, last);
                let Some(needle) = r.first() else { return false };
                l.iter().any(|h| match f {
                    Func::Contains => h.contains(needle.as_str()),
                    Func::StartsWith => h.starts_with(needle.as_str()),
                })
            }
            Expr::Val(v) => !self.values(v, e, pos, last).is_empty(),
        }
    }

    fn values(&self, v: &Val, e: u32, pos: usize, last: usize) -> Vec<String> {
        match v {
            Val::Str(s) => vec![s.clone()],
            Val::Num(n) => vec![format_num(*n)],
            Val::Position => vec![pos.to_string()],
            Val::Last => vec![last.to_string()],
            Val::Attr(a) => self.attr(e, a).map(|s| vec![s.into_owned()]).unwrap_or_default(),
            Val::Text | Val::Dot => vec![self.text(e).trim().to_owned()],
            Val::Child(path) => {
                // A relative path from this element, e.g. `Name` or `a/b`.
                let mut ctx = vec![e];
                for step in path.split('/') {
                    let mut next = Vec::new();
                    for &c in &ctx {
                        if let Some(a) = step.strip_prefix('@') {
                            if let Some(v) = self.attr(c, a) {
                                return vec![v.into_owned()];
                            }
                            continue;
                        }
                        next.extend(
                            self.children(c).iter().copied().filter(|&k| self.name(k) == step),
                        );
                    }
                    ctx = next;
                }
                ctx.iter().map(|&c| self.text(c).trim().to_owned()).collect()
            }
        }
    }
}

fn format_num(n: f64) -> String {
    if n.fract() == 0.0 { format!("{}", n as i64) } else { n.to_string() }
}

/// Splits a location path into steps, each with whether `//` follows it.
fn split_steps(path: &str) -> Vec<(&str, bool)> {
    let b = path.as_bytes();
    let mut out = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, 0u8, 0usize);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else {
            match c {
                b'\'' | b'"' => quote = c,
                b'[' | b'(' => depth += 1,
                b']' | b')' => depth -= 1,
                b'/' if depth == 0 => {
                    let desc = b.get(i + 1) == Some(&b'/');
                    out.push((&path[start..i], desc));
                    i += if desc { 2 } else { 1 };
                    start = i;
                    continue;
                }
                _ => {}
            }
        }
        i += 1;
    }
    out.push((&path[start..], false));
    out.retain(|(s, _)| !s.trim().is_empty());
    out
}

/// Splits `name[p1][p2]` into the name and its predicates.
fn split_preds(step: &str) -> Result<(&str, Vec<&str>), XmlError> {
    let Some(open) = step.find('[') else { return Ok((step, Vec::new())) };
    let name = step[..open].trim();
    let b = step.as_bytes();
    let mut preds = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, 0u8, 0usize);
    for (i, &c) in b.iter().enumerate().skip(open) {
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
            continue;
        }
        match c {
            b'\'' | b'"' => quote = c,
            b'[' => {
                if depth == 0 {
                    start = i + 1;
                }
                depth += 1;
            }
            b']' => {
                depth -= 1;
                if depth == 0 {
                    preds.push(&step[start..i]);
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return err(0, format!("unbalanced brackets in {step}"));
    }
    Ok((name, preds))
}

#[derive(Debug, Clone, PartialEq)]
enum Val {
    Str(String),
    Num(f64),
    Attr(String),
    Child(String),
    Text,
    Dot,
    Position,
    Last,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Func {
    Contains,
    StartsWith,
}

#[derive(Debug, Clone, PartialEq)]
enum Expr {
    Num(f64),
    Last,
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Cmp(Val, bool, Val),
    Func(Func, Val, Val),
    Val(Val),
}

struct Lex<'s> {
    s: &'s str,
    i: usize,
}

impl<'s> Lex<'s> {
    fn ws(&mut self) {
        while self.s[self.i..].starts_with(|c: char| c.is_whitespace()) {
            self.i += 1;
        }
    }

    fn eat(&mut self, t: &str) -> bool {
        self.ws();
        if self.s[self.i..].starts_with(t) {
            // Words must not run into a name.
            let after = self.s[self.i + t.len()..].chars().next();
            if t.chars().all(|c| c.is_ascii_alphabetic())
                && after.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-')
            {
                return false;
            }
            self.i += t.len();
            true
        } else {
            false
        }
    }

    fn fail<T>(&self, what: &str) -> Result<T, XmlError> {
        err(self.i, format!("{what} in predicate [{}]", self.s))
    }
}

impl Expr {
    fn parse(s: &str) -> Result<Expr, XmlError> {
        let mut l = Lex { s, i: 0 };
        let e = Self::or(&mut l)?;
        l.ws();
        if l.i != s.len() {
            return l.fail("unexpected text");
        }
        // A bare number is a position; `last()` alone is the last.
        Ok(match e {
            Expr::Val(Val::Num(n)) => Expr::Num(n),
            Expr::Val(Val::Last) => Expr::Last,
            e => e,
        })
    }

    fn or(l: &mut Lex) -> Result<Expr, XmlError> {
        let mut a = Self::and(l)?;
        while l.eat("or") {
            a = Expr::Or(Box::new(a), Box::new(Self::and(l)?));
        }
        Ok(a)
    }

    fn and(l: &mut Lex) -> Result<Expr, XmlError> {
        let mut a = Self::unary(l)?;
        while l.eat("and") {
            a = Expr::And(Box::new(a), Box::new(Self::unary(l)?));
        }
        Ok(a)
    }

    fn unary(l: &mut Lex) -> Result<Expr, XmlError> {
        if l.eat("not") {
            if !l.eat("(") {
                return l.fail("expected (");
            }
            let e = Self::or(l)?;
            if !l.eat(")") {
                return l.fail("expected )");
            }
            return Ok(Expr::Not(Box::new(e)));
        }
        for (name, f) in [("contains", Func::Contains), ("starts-with", Func::StartsWith)] {
            if l.eat(name) {
                if !l.eat("(") {
                    return l.fail("expected (");
                }
                let a = Self::val(l)?;
                if !l.eat(",") {
                    return l.fail("expected ,");
                }
                let b = Self::val(l)?;
                if !l.eat(")") {
                    return l.fail("expected )");
                }
                return Ok(Expr::Func(f, a, b));
            }
        }
        if l.eat("(") {
            let e = Self::or(l)?;
            if !l.eat(")") {
                return l.fail("expected )");
            }
            return Ok(e);
        }
        let a = Self::val(l)?;
        if l.eat("!=") {
            return Ok(Expr::Cmp(a, false, Self::val(l)?));
        }
        if l.eat("=") {
            return Ok(Expr::Cmp(a, true, Self::val(l)?));
        }
        Ok(Expr::Val(a))
    }

    fn val(l: &mut Lex) -> Result<Val, XmlError> {
        l.ws();
        let r = &l.s[l.i..];
        let Some(c) = r.chars().next() else { return l.fail("a value is missing") };
        if c == '\'' || c == '"' {
            let Some(e) = r[1..].find(c) else { return l.fail("a string does not end") };
            l.i += e + 2;
            return Ok(Val::Str(r[1..e + 1].to_owned()));
        }
        if c.is_ascii_digit() || (c == '-' && r[1..].starts_with(|c: char| c.is_ascii_digit())) {
            let n =
                r.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(r.len());
            l.i += n;
            return r[..n].parse().map(Val::Num).or_else(|_| l.fail("a bad number"));
        }
        for (t, v) in [
            ("text()", Val::Text),
            ("position()", Val::Position),
            ("last()", Val::Last),
            (".", Val::Dot),
        ] {
            if r.starts_with(t) {
                l.i += t.len();
                return Ok(v);
            }
        }
        let attr = c == '@';
        let body = if attr { &r[1..] } else { r };
        let n = body
            .find(|c: char| {
                !(c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '/' | '@' | '.'))
            })
            .unwrap_or(body.len());
        if n == 0 {
            return l.fail("expected a value");
        }
        l.i += n + attr as usize;
        let name = body[..n].to_owned();
        Ok(if attr { Val::Attr(name) } else { Val::Child(name) })
    }
}

/// Where `<add>` puts its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Append {
    First,
    Last,
    Before,
    After,
}

/// One edit of an XML file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmlCmd {
    Add { xpath: String, append: Append, content: String },
    Replace { xpath: String, content: String },
    Remove { xpath: String },
}

impl XmlCmd {
    pub fn xpath(&self) -> &str {
        match self {
            XmlCmd::Add { xpath, .. }
            | XmlCmd::Replace { xpath, .. }
            | XmlCmd::Remove { xpath } => xpath,
        }
    }
}

fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

/// The whitespace before `at` on its line, when only whitespace is there.
fn indent_before(text: &str, at: usize) -> Option<&str> {
    let ls = line_start(text, at);
    let s = &text[ls..at];
    s.chars().all(|c| c == ' ' || c == '\t').then_some(s)
}

/// The indent one level deeper than `base`, guessed from the file.
fn step_indent(doc: &Doc, e: u32, base: &str) -> String {
    for &c in doc.children(e) {
        if let Some(ci) = indent_before(doc.src, doc.els[c as usize].range.start)
            && ci.len() > base.len()
        {
            return ci.to_owned();
        }
    }
    let unit = if doc.src.contains("\n\t") { "\t" } else { "  " };
    format!("{base}{unit}")
}

/// Re-indents a block of markup: its common indent is replaced with `indent`.
fn indent_block(content: &str, indent: &str, nl: &str) -> String {
    let body = content.trim_end();
    // Leading blank lines go; the first real line keeps its indent for the common measure.
    let start = body
        .find(|c: char| !c.is_whitespace())
        .map_or(body.len(), |i| body[..i].rfind('\n').map_or(0, |n| n + 1));
    let lines: Vec<&str> = body[start..].lines().map(|l| l.trim_end_matches('\r')).collect();
    let common = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        if i > 0 {
            out.push_str(nl);
        }
        let b = l.get(common..).unwrap_or(l.trim_start()).trim_end();
        if !b.is_empty() {
            out.push_str(indent);
        }
        out.push_str(b);
    }
    out
}

/// Runs one command on an XML text and returns the new text. The command's XPath must select
/// something; it acts on the first node selected.
pub fn apply(text: &str, cmd: &XmlCmd) -> Result<String, XmlError> {
    let doc = Doc::parse(text)?;
    let hits = doc.select(cmd.xpath())?;
    let Some(&e) = hits.first() else {
        return err(0, format!("XPath {} selects nothing", cmd.xpath()));
    };
    let nl = newline(text);
    let el = &doc.els[e as usize];
    let own = indent_before(text, el.range.start).unwrap_or("").to_owned();
    let mut out = String::with_capacity(text.len() + 256);
    match cmd {
        XmlCmd::Remove { .. } => {
            if e == 0 {
                return err(0, "the root element cannot be removed");
            }
            let mut start = el.range.start;
            let mut end = el.range.end;
            if indent_before(text, start).is_some() {
                let rest = &text[end..];
                let trail = rest.len() - rest.trim_start_matches([' ', '\t']).len();
                let after = &rest[trail..];
                if after.starts_with("\r\n") || after.starts_with('\n') || after.is_empty() {
                    start = line_start(text, start);
                    end += trail + if after.starts_with("\r\n") { 2 } else { after.len().min(1) };
                }
            }
            out.push_str(&text[..start]);
            out.push_str(&text[end..]);
        }
        XmlCmd::Replace { content, .. } => {
            let block = indent_block(content, &own, nl);
            out.push_str(&text[..el.range.start]);
            out.push_str(block.trim_start());
            out.push_str(&text[el.range.end..]);
        }
        XmlCmd::Add { append, content, .. } => match append {
            Append::Before => {
                let block = indent_block(content, &own, nl);
                out.push_str(&text[..el.range.start]);
                out.push_str(block.trim_start());
                out.push_str(nl);
                out.push_str(&own);
                out.push_str(&text[el.range.start..]);
            }
            Append::After => {
                let block = indent_block(content, &own, nl);
                out.push_str(&text[..el.range.end]);
                out.push_str(nl);
                out.push_str(&block);
                out.push_str(&text[el.range.end..]);
            }
            Append::First | Append::Last => {
                let inner = step_indent(&doc, e, &own);
                let block = indent_block(content, &inner, nl);
                if el.self_closing {
                    // <Paths/> becomes <Paths>…</Paths>.
                    let slash = text[..el.tag_end - 1].rfind('/').unwrap_or(el.tag_end - 2);
                    out.push_str(text[..slash].trim_end());
                    out.push('>');
                    out.push_str(nl);
                    out.push_str(&block);
                    out.push_str(nl);
                    out.push_str(&own);
                    out.push_str("</");
                    out.push_str(doc.name(e));
                    out.push('>');
                    out.push_str(&text[el.tag_end..]);
                } else if *append == Append::First {
                    out.push_str(&text[..el.tag_end]);
                    out.push_str(nl);
                    out.push_str(&block);
                    out.push_str(&text[el.tag_end..]);
                } else if indent_before(text, el.close).is_some()
                    && line_start(text, el.close) > el.tag_end
                {
                    // The end tag is on a line of its own: the block goes on the line above.
                    let ls = line_start(text, el.close);
                    out.push_str(&text[..ls]);
                    out.push_str(&block);
                    out.push_str(nl);
                    out.push_str(&text[ls..]);
                } else {
                    out.push_str(text[..el.close].trim_end_matches([' ', '\t']));
                    if !text[el.tag_end..el.close].trim().is_empty()
                        || !text[..el.close].ends_with('\n')
                    {
                        out.push_str(nl);
                    }
                    out.push_str(&block);
                    out.push_str(nl);
                    out.push_str(&own);
                    out.push_str(&text[el.close..]);
                }
            }
        },
    }
    // The edit must leave a well-formed document.
    Doc::parse(&out).map_err(|e| XmlError {
        at: e.at,
        msg: format!("the edit at {} left broken XML: {}", cmd.xpath(), e.msg).into(),
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DLCLIST: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<SMandatoryPacksData>\n\t<Paths>\n\t\t<Item>dlcpacks:/mpbeach/</Item>\n\t\t<Item>dlcpacks:/mpheist/</Item>\n\t\t<!-- comment -->\n\t\t<Item>dlcpacks:/patchday21ng/</Item>\n\t</Paths>\n</SMandatoryPacksData>\n";

    fn texts(d: &Doc, xp: &str) -> Vec<String> {
        d.select(xp).unwrap().iter().map(|&e| d.text(e)).collect()
    }

    #[test]
    fn select_paths() {
        let d = Doc::parse(DLCLIST).unwrap();
        assert_eq!(d.name(0), "SMandatoryPacksData");
        assert_eq!(texts(&d, "/SMandatoryPacksData/Paths/Item").len(), 3);
        assert_eq!(texts(&d, "//Item[2]"), ["dlcpacks:/mpheist/"]);
        assert_eq!(texts(&d, "//Item[last()]"), ["dlcpacks:/patchday21ng/"]);
        assert_eq!(texts(&d, "//Item[text()='dlcpacks:/mpbeach/']"), ["dlcpacks:/mpbeach/"]);
        assert_eq!(texts(&d, "//Item[contains(., 'heist')]"), ["dlcpacks:/mpheist/"]);
        assert_eq!(texts(&d, "//Item[not(contains(., 'mp'))]"), ["dlcpacks:/patchday21ng/"]);
        assert_eq!(texts(&d, "Paths/Item[1]"), ["dlcpacks:/mpbeach/"]);
        assert!(d.select("/Nope").unwrap().is_empty());
        let x = Doc::parse("<a><b n=\"1\"><c>x</c></b><b n=\"2\"><c>y</c></b></a>").unwrap();
        assert_eq!(texts(&x, "/a/b[@n='2']/c"), ["y"]);
        assert_eq!(texts(&x, "/a/b[c='x']"), ["x"]);
        assert_eq!(texts(&x, "//b[@n='1' or @n='2']").len(), 2);
        assert_eq!(texts(&x, "/a/*[2]"), ["y"]);
    }

    #[test]
    fn edits_keep_layout() {
        let add = |append, xp: &str| {
            apply(
                DLCLIST,
                &XmlCmd::Add {
                    xpath: xp.into(),
                    append,
                    content: "<Item>dlcpacks:/new/</Item>".into(),
                },
            )
            .unwrap()
        };
        let last = add(Append::Last, "/SMandatoryPacksData/Paths");
        assert!(
            last.contains("patchday21ng/</Item>\n\t\t<Item>dlcpacks:/new/</Item>\n\t</Paths>"),
            "{last}"
        );
        let first = add(Append::First, "/SMandatoryPacksData/Paths");
        assert!(
            first
                .contains("<Paths>\n\t\t<Item>dlcpacks:/new/</Item>\n\t\t<Item>dlcpacks:/mpbeach/"),
            "{first}"
        );
        let before = add(Append::Before, "//Item[2]");
        assert!(
            before.contains(
                "mpbeach/</Item>\n\t\t<Item>dlcpacks:/new/</Item>\n\t\t<Item>dlcpacks:/mpheist/"
            ),
            "{before}"
        );
        let after = add(Append::After, "//Item[1]");
        assert_eq!(after, before);
        let removed = apply(DLCLIST, &XmlCmd::Remove { xpath: "//Item[2]".into() }).unwrap();
        assert!(!removed.contains("mpheist") && removed.contains("<!-- comment -->"));
        assert!(removed.contains("mpbeach/</Item>\n\t\t<!-- comment -->"), "{removed}");
        let rep = apply(
            DLCLIST,
            &XmlCmd::Replace { xpath: "//Item[1]".into(), content: "<Item>x</Item>".into() },
        )
        .unwrap();
        assert!(rep.contains("\t\t<Item>x</Item>\n\t\t<Item>dlcpacks:/mpheist/"));
        assert!(apply(DLCLIST, &XmlCmd::Remove { xpath: "/Nope".into() }).is_err());
        let selfc = apply(
            "<A>\n  <P/>\n</A>",
            &XmlCmd::Add { xpath: "/A/P".into(), append: Append::Last, content: "<I>1</I>".into() },
        )
        .unwrap();
        assert_eq!(selfc, "<A>\n  <P>\n    <I>1</I>\n  </P>\n</A>");
        let inline = apply(
            "<A><P><I>1</I></P></A>",
            &XmlCmd::Add { xpath: "/A/P".into(), append: Append::Last, content: "<I>2</I>".into() },
        )
        .unwrap();
        assert!(Doc::parse(&inline).is_ok());
        assert_eq!(Doc::parse(&inline).unwrap().select("//I").unwrap().len(), 2);
    }

    #[test]
    fn malformed() {
        assert!(Doc::parse("<a><b></a>").is_err());
        assert!(Doc::parse("<a></a><b/>").is_err());
        assert!(Doc::parse("").is_err());
        let d = Doc::parse("<a x='1 &amp; 2'><![CDATA[<raw>]]> &lt;t&gt;</a>").unwrap();
        assert_eq!(d.attr(0, "x").as_deref(), Some("1 & 2"));
        assert_eq!(d.text(0), "<raw> <t>");
    }
}
