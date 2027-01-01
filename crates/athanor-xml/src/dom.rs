//! A small XML reader for the documents CodeWalker writes and reads: elements, attributes and
//! text, with comments, processing instructions and doctype skipped. Names and unescaped text
//! borrow from the input; one pass, no backtracking.

use std::borrow::Cow;

/// An element.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Node<'a> {
    pub name: &'a str,
    pub attrs: Vec<(&'a str, Cow<'a, str>)>,
    pub children: Vec<Node<'a>>,
    /// The text directly inside, pieces joined.
    pub text: Cow<'a, str>,
}

impl<'a> Node<'a> {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_ref())
    }

    /// The first child element with this name.
    pub fn child(&self, name: &str) -> Option<&Node<'a>> {
        self.children.iter().find(|c| c.name == name)
    }

    /// Every child element with this name.
    pub fn all<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'s Node<'a>> + 's {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// A child's `value` attribute.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.child(name)?.attr("value")
    }

    pub fn value_f32(&self, name: &str) -> f32 {
        self.value(name).map_or(0.0, parse_f32)
    }

    pub fn value_u32(&self, name: &str) -> u32 {
        self.value(name).map_or(0, parse_u32)
    }

    pub fn value_i32(&self, name: &str) -> i32 {
        self.value(name).map_or(0, |v| v.trim().parse().unwrap_or(parse_u32(v) as i32))
    }

    pub fn value_bool(&self, name: &str) -> bool {
        self.value(name).is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    }

    /// A child's text, trimmed; empty when missing.
    pub fn text_of(&self, name: &str) -> &str {
        self.child(name).map_or("", |c| c.text.trim())
    }

    /// A child's `x`, `y`, `z` attributes.
    pub fn xyz(&self, name: &str) -> [f32; 3] {
        self.child(name).map_or([0.0; 3], |c| {
            [c.attr("x"), c.attr("y"), c.attr("z")].map(|v| v.map_or(0.0, parse_f32))
        })
    }

    pub fn xyzw(&self, name: &str) -> [f32; 4] {
        self.child(name).map_or([0.0; 4], |c| {
            [c.attr("x"), c.attr("y"), c.attr("z"), c.attr("w")].map(|v| v.map_or(0.0, parse_f32))
        })
    }
}

/// A float as CodeWalker writes them (invariant culture); bad text reads as zero.
pub fn parse_f32(s: &str) -> f32 {
    let s = s.trim();
    if let Ok(v) = s.parse() {
        return v;
    }
    match s {
        "NaN" => f32::NAN,
        "Infinity" | "∞" => f32::INFINITY,
        "-Infinity" | "-∞" => f32::NEG_INFINITY,
        _ => 0.0,
    }
}

/// An unsigned number, decimal or `0x` hex; bad text reads as zero.
pub fn parse_u32(s: &str) -> u32 {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u32::from_str_radix(h, 16).unwrap_or(0);
    }
    s.parse::<u32>().or_else(|_| s.parse::<i64>().map(|v| v as u32)).unwrap_or(0)
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("XML error at byte {at}: {msg}")]
pub struct ParseError {
    pub at: usize,
    pub msg: &'static str,
}

/// Parses a document and returns its root element.
pub fn parse(src: &str) -> Result<Node<'_>, ParseError> {
    let mut p = Parser { s: src, b: src.as_bytes(), i: 0 };
    if p.b.starts_with(&[0xEF, 0xBB, 0xBF]) {
        p.i = 3;
    }
    loop {
        p.skip_ws();
        if p.i >= p.b.len() {
            return Err(p.err("no root element"));
        }
        if p.b[p.i] != b'<' {
            return Err(p.err("text before the root element"));
        }
        if p.skip_misc()? {
            continue;
        }
        return p.element();
    }
}

struct Parser<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn err(&self, msg: &'static str) -> ParseError {
        ParseError { at: self.i, msg }
    }

    fn skip_ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn find(&mut self, pat: &str) -> Result<usize, ParseError> {
        memchr::memmem::find(&self.b[self.i..], pat.as_bytes())
            .map(|o| self.i + o)
            .ok_or(self.err("unterminated construct"))
    }

    /// Skips a comment, `<?...?>` or `<!...>` at the cursor. True when one was skipped.
    fn skip_misc(&mut self) -> Result<bool, ParseError> {
        let rest = &self.b[self.i..];
        if rest.starts_with(b"<!--") {
            self.i = self.find("-->")? + 3;
            return Ok(true);
        }
        if rest.starts_with(b"<?") {
            self.i = self.find("?>")? + 2;
            return Ok(true);
        }
        if rest.starts_with(b"<!") && !rest.starts_with(b"<![CDATA[") {
            self.i = self.find(">")? + 1;
            return Ok(true);
        }
        Ok(false)
    }

    fn name(&mut self) -> Result<&'a str, ParseError> {
        let st = self.i;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c.is_ascii_whitespace() || matches!(c, b'>' | b'/' | b'=') {
                break;
            }
            self.i += 1;
        }
        if self.i == st {
            return Err(self.err("expected a name"));
        }
        Ok(&self.s[st..self.i])
    }

    fn element(&mut self) -> Result<Node<'a>, ParseError> {
        self.i += 1; // '<'
        let name = self.name()?;
        let mut node = Node { name, ..Default::default() };
        loop {
            self.skip_ws();
            match self.b.get(self.i) {
                Some(b'/') => {
                    if self.b.get(self.i + 1) != Some(&b'>') {
                        return Err(self.err("expected />"));
                    }
                    self.i += 2;
                    return Ok(node);
                }
                Some(b'>') => {
                    self.i += 1;
                    break;
                }
                Some(_) => {
                    let an = self.name()?;
                    self.skip_ws();
                    if self.b.get(self.i) != Some(&b'=') {
                        return Err(self.err("expected = after an attribute name"));
                    }
                    self.i += 1;
                    self.skip_ws();
                    let q = *self.b.get(self.i).ok_or(self.err("unexpected end"))?;
                    if q != b'"' && q != b'\'' {
                        return Err(self.err("expected a quoted attribute value"));
                    }
                    self.i += 1;
                    let st = self.i;
                    let end = memchr::memchr(q, &self.b[st..])
                        .ok_or(self.err("unterminated attribute"))?
                        + st;
                    self.i = end + 1;
                    node.attrs.push((an, unescape(&self.s[st..end])));
                }
                None => return Err(self.err("unexpected end in a tag")),
            }
        }
        let mut text: Option<Cow<'a, str>> = None;
        loop {
            let st = self.i;
            let lt = memchr::memchr(b'<', &self.b[st..]).ok_or(self.err("unclosed element"))? + st;
            if lt > st {
                let t = unescape(&self.s[st..lt]);
                text = Some(match text {
                    None => t,
                    Some(prev) => Cow::Owned(prev.into_owned() + &t),
                });
            }
            self.i = lt;
            let rest = &self.b[lt..];
            if rest.starts_with(b"</") {
                self.i += 2;
                let close = self.name()?;
                if close != name {
                    return Err(self.err("mismatched closing tag"));
                }
                self.skip_ws();
                if self.b.get(self.i) != Some(&b'>') {
                    return Err(self.err("expected >"));
                }
                self.i += 1;
                node.text = text.unwrap_or(Cow::Borrowed(""));
                return Ok(node);
            }
            if rest.starts_with(b"<![CDATA[") {
                let st = lt + 9;
                self.i = st;
                let end = self.find("]]>")?;
                let t = Cow::Borrowed(&self.s[st..end]);
                text = Some(match text {
                    None => t,
                    Some(prev) => Cow::Owned(prev.into_owned() + &t),
                });
                self.i = end + 3;
                continue;
            }
            if self.skip_misc()? {
                continue;
            }
            let child = self.element()?;
            node.children.push(child);
        }
    }
}

/// Replaces the five named entities and numeric references.
pub fn unescape(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    let mut o = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        o.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest.find(';') else { break };
        let ent = &rest[1..semi];
        let rep = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32)
            }
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match rep {
            Some(c) => {
                o.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                o.push('&');
                rest = &rest[1..];
            }
        }
    }
    o.push_str(rest);
    Cow::Owned(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codewalker_layout() {
        let doc = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<!-- c -->\r\n<CMapData name=\"x\">\r\n <flags value=\"5\" />\r\n <name>a &amp; b</name>\r\n <entities itemType=\"CEntityDef\">\r\n  <Item><a/></Item>\r\n </entities>\r\n <e />\r\n</CMapData>\r\n";
        let r = parse(doc).unwrap();
        assert_eq!(r.name, "CMapData");
        assert_eq!(r.attr("name"), Some("x"));
        assert_eq!(r.value_u32("flags"), 5);
        assert_eq!(r.text_of("name"), "a & b");
        assert_eq!(r.child("entities").unwrap().all("Item").count(), 1);
        assert!(r.child("e").unwrap().children.is_empty());
        assert!(parse("<a><b></a>").is_err());
    }
}
