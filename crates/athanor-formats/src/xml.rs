//! An owned XML tree for the game's plain XML data files (timecycles, weather), read and
//! written back: elements, attributes and text in their order. Comments, declarations and
//! processing instructions are dropped; CDATA is read as text. Enough for files the game parses
//! with its own small reader, not a general XML library.

use std::fmt::Write as _;

/// An element: its name, attributes and children, and its text when it has no children.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
    pub text: String,
}

impl Node {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), ..Default::default() }
    }

    pub fn with_attr(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.attrs.push((k.into(), v.into()));
        self
    }

    pub fn with_text(mut self, t: impl Into<String>) -> Self {
        self.text = t.into();
        self
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Sets an attribute, adding it after the others when missing.
    pub fn set_attr(&mut self, name: &str, value: impl Into<String>) {
        let value = value.into();
        match self.attrs.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
            Some((_, v)) => *v = value,
            None => self.attrs.push((name.to_string(), value)),
        }
    }

    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub fn child_mut(&mut self, name: &str) -> Option<&mut Node> {
        self.children.iter_mut().find(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// The child of this name, added at the end when missing.
    pub fn child_or_add(&mut self, name: &str) -> &mut Node {
        let i = match self.children.iter().position(|c| c.name.eq_ignore_ascii_case(name)) {
            Some(i) => i,
            None => {
                self.children.push(Node::new(name));
                self.children.len() - 1
            }
        };
        &mut self.children[i]
    }

    pub fn children_named<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'s Node> {
        self.children.iter().filter(move |c| c.name.eq_ignore_ascii_case(name))
    }

    /// A child's text, trimmed.
    pub fn child_text(&self, name: &str) -> Option<&str> {
        self.child(name).map(|c| c.text.trim())
    }

    /// The document, with a declaration, tab indented as the game's files are.
    pub fn to_document(&self) -> String {
        let mut out = String::with_capacity(4096);
        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n");
        self.write(&mut out, 0);
        out
    }

    fn write(&self, out: &mut String, depth: usize) {
        for _ in 0..depth {
            out.push('\t');
        }
        out.push('<');
        out.push_str(&self.name);
        for (k, v) in &self.attrs {
            let _ = write!(out, " {k}=\"");
            escape(v, out);
            out.push('"');
        }
        if self.children.is_empty() {
            if self.text.is_empty() {
                out.push_str(" />\r\n");
            } else {
                out.push('>');
                escape(&self.text, out);
                let _ = write!(out, "</{}>\r\n", self.name);
            }
            return;
        }
        out.push_str(">\r\n");
        for c in &self.children {
            c.write(out, depth + 1);
        }
        for _ in 0..depth {
            out.push('\t');
        }
        let _ = write!(out, "</{}>\r\n", self.name);
    }
}

fn escape(s: &str, out: &mut String) {
    if !s.bytes().any(|b| matches!(b, b'<' | b'>' | b'&' | b'"')) {
        out.push_str(s);
        return;
    }
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';') else { break };
        let ent = &rest[1..end];
        let c = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Why a document did not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum XmlError {
    #[error("no root element")]
    Empty,
    #[error("unclosed markup at byte {0}")]
    Unclosed(usize),
    #[error("</{found}> closes <{open}> at byte {at}")]
    Mismatch { open: String, found: String, at: usize },
    #[error("</{0}> with nothing open")]
    Stray(String),
}

/// Parses a document into its root element.
pub fn parse(src: &str) -> Result<Node, XmlError> {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut stack: Vec<Node> = Vec::new();
    let mut p = 0usize;
    let b = src.as_bytes();
    while p < b.len() {
        let Some(lt) = memchr::memchr(b'<', &b[p..]).map(|i| p + i) else { break };
        if let Some(top) = stack.last_mut()
            && top.children.is_empty()
            && !src[p..lt].trim().is_empty()
        {
            top.text = unescape(src[p..lt].trim());
        }
        let rest = &src[lt..];
        if rest.starts_with("<!--") {
            p = lt + rest.find("-->").ok_or(XmlError::Unclosed(lt))? + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>").ok_or(XmlError::Unclosed(lt))?;
            if let Some(top) = stack.last_mut() {
                top.text = rest[9..end].to_string();
            }
            p = lt + end + 3;
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            p = lt + rest.find('>').ok_or(XmlError::Unclosed(lt))? + 1;
            continue;
        }
        let gt = lt + tag_end(rest).ok_or(XmlError::Unclosed(lt))?;
        let tag = &src[lt + 1..gt];
        p = gt + 1;
        if let Some(name) = tag.strip_prefix('/') {
            let name = name.trim();
            let done = stack.pop().ok_or_else(|| XmlError::Stray(name.to_string()))?;
            if !done.name.eq_ignore_ascii_case(name) {
                return Err(XmlError::Mismatch { open: done.name, found: name.into(), at: lt });
            }
            match stack.last_mut() {
                Some(parent) => parent.children.push(done),
                None => return Ok(done),
            }
            continue;
        }
        let self_closing = tag.ends_with('/');
        let tag = tag.trim_end_matches('/');
        let (name, attrs) = match tag.find(|c: char| c.is_ascii_whitespace()) {
            Some(i) => (&tag[..i], parse_attrs(&tag[i..])),
            None => (tag, Vec::new()),
        };
        let el = Node { name: name.to_string(), attrs, ..Default::default() };
        if self_closing {
            match stack.last_mut() {
                Some(parent) => parent.children.push(el),
                None => return Ok(el),
            }
        } else {
            stack.push(el);
        }
    }
    match stack.into_iter().next() {
        Some(_) => Err(XmlError::Unclosed(src.len())),
        None => Err(XmlError::Empty),
    }
}

/// The end of a tag, past any `>` inside quoted attribute values.
fn tag_end(rest: &str) -> Option<usize> {
    let mut quote = 0u8;
    for (i, &c) in rest.as_bytes().iter().enumerate() {
        match c {
            b'"' | b'\'' if quote == 0 => quote = c,
            c if c == quote => quote = 0,
            b'>' if quote == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

fn parse_attrs(mut s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start();
        let Some(eq) = s.find('=') else { break };
        let key = s[..eq].trim();
        let after = s[eq + 1..].trim_start();
        let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
        let Some(end) = after[1..].find(q) else { break };
        out.push((key.to_string(), unescape(&after[1..1 + end])));
        s = &after[end + 2..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let x = r#"<?xml version="1.0"?>
            <!-- c -->
            <root a="1 &amp; 2" b='x>y'>
              <Item><Name>CLEAR</Name><Sun value="0.5" /></Item>
              <empty/>
            </root>"#;
        let r = parse(x).unwrap();
        assert_eq!(r.attr("a"), Some("1 & 2"));
        assert_eq!(r.attr("b"), Some("x>y"));
        let item = r.child("item").unwrap();
        assert_eq!(item.child_text("Name"), Some("CLEAR"));
        assert_eq!(item.child("Sun").unwrap().attr("value"), Some("0.5"));
        let again = parse(&r.to_document()).unwrap();
        assert_eq!(again, r);
    }

    #[test]
    fn reports_mismatched_tags() {
        assert!(matches!(parse("<a><b></a>"), Err(XmlError::Mismatch { .. })));
        assert_eq!(parse("  "), Err(XmlError::Empty));
        assert!(matches!(parse("<a><b>"), Err(XmlError::Unclosed(_))));
    }
}
