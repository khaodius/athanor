//! A small, zero-copy XML reader for the game's `.meta` data files: one pass over the text into
//! a flat arena of elements, each holding slices of the source and its byte offset, so findings
//! can name the line an entry is on. Tolerant: a document that does not close cleanly still
//! gives every element read up to the break.

use memchr::{memchr, memchr_iter, memmem};

/// One element. Children are indices into [`Doc::nodes`].
#[derive(Debug, Clone)]
pub struct Node<'a> {
    pub name: &'a str,
    /// The raw attribute text between the name and `>`.
    attrs: &'a str,
    /// The text inside, when it has no child elements.
    pub text: &'a str,
    /// Byte offset of `<` in the source.
    pub offset: usize,
    pub children: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct Doc<'a> {
    pub src: &'a str,
    pub nodes: Vec<Node<'a>>,
    /// The first element: the document's root.
    pub root: Option<u32>,
    /// The document ended without closing everything, or closed the wrong element.
    pub broken: bool,
}

/// An element in a document, for walking it.
#[derive(Clone, Copy)]
pub struct El<'d, 'a> {
    pub doc: &'d Doc<'a>,
    pub ix: u32,
}

impl<'a> Doc<'a> {
    pub fn parse(src: &'a str) -> Self {
        let b = src.as_bytes();
        let mut d = Doc { src, ..Default::default() };
        let mut stack: Vec<u32> = Vec::new();
        let mut p = 0usize;
        while p < b.len() {
            let Some(lt) = memchr(b'<', &b[p..]).map(|i| p + i) else { break };
            if let Some(&top) = stack.last() {
                let n = &mut d.nodes[top as usize];
                if n.children.is_empty() && !src[p..lt].trim().is_empty() {
                    n.text = src[p..lt].trim();
                }
            }
            let rest = &b[lt..];
            let skip_to = |pat: &[u8]| memmem::find(rest, pat).map(|i| lt + i + pat.len());
            if rest.starts_with(b"<!--") {
                match skip_to(b"-->") {
                    Some(e) => p = e,
                    None => break,
                }
                continue;
            }
            if rest.starts_with(b"<![CDATA[") {
                let Some(e) = memmem::find(rest, b"]]>") else { break };
                if let Some(&top) = stack.last() {
                    d.nodes[top as usize].text = &src[lt + 9..lt + e];
                }
                p = lt + e + 3;
                continue;
            }
            if rest.starts_with(b"<?") || rest.starts_with(b"<!") {
                match memchr(b'>', rest) {
                    Some(e) => p = lt + e + 1,
                    None => break,
                }
                continue;
            }
            // The tag's end, past any '>' inside quoted attribute values.
            let mut q = lt + 1;
            let mut quote = 0u8;
            while q < b.len() {
                let c = b[q];
                if quote != 0 {
                    if c == quote {
                        quote = 0;
                    }
                } else if c == b'"' || c == b'\'' {
                    quote = c;
                } else if c == b'>' {
                    break;
                }
                q += 1;
            }
            if q >= b.len() {
                d.broken = true;
                break;
            }
            let tag = &src[lt + 1..q];
            p = q + 1;
            if let Some(name) = tag.strip_prefix('/') {
                let name = name.trim();
                // Close up to the matching element, tolerating a missing close tag.
                match stack
                    .iter()
                    .rposition(|&i| d.nodes[i as usize].name.eq_ignore_ascii_case(name))
                {
                    Some(at) => {
                        if at + 1 != stack.len() {
                            d.broken = true;
                        }
                        stack.truncate(at);
                    }
                    None => d.broken = true,
                }
                continue;
            }
            let self_closing = tag.ends_with('/');
            let tag = tag.trim_end_matches('/');
            let (name, attrs) = match tag.find(|c: char| c.is_ascii_whitespace()) {
                Some(i) => (&tag[..i], &tag[i..]),
                None => (tag, ""),
            };
            let ix = d.nodes.len() as u32;
            d.nodes.push(Node { name, attrs, text: "", offset: lt, children: Vec::new() });
            match stack.last() {
                Some(&parent) => d.nodes[parent as usize].children.push(ix),
                None if d.root.is_none() => d.root = Some(ix),
                None => {}
            }
            if !self_closing {
                stack.push(ix);
            }
        }
        if !stack.is_empty() {
            d.broken = true;
        }
        d
    }

    pub fn root(&self) -> Option<El<'_, 'a>> {
        self.root.map(|ix| El { doc: self, ix })
    }

    /// The 1-based line of a byte offset.
    pub fn line_of(&self, offset: usize) -> u32 {
        let end = offset.min(self.src.len());
        memchr_iter(b'\n', &self.src.as_bytes()[..end]).count() as u32 + 1
    }
}

/// The root element's name, read without parsing the document: what kind of data file it is.
pub fn root_name(src: &str) -> Option<&str> {
    let b = src.as_bytes();
    let mut p = 0;
    loop {
        let lt = p + memchr(b'<', &b[p..])?;
        let rest = &b[lt..];
        if rest.starts_with(b"<!--") {
            p = lt + memmem::find(rest, b"-->")? + 3;
        } else if rest.starts_with(b"<?") || rest.starts_with(b"<!") {
            p = lt + memchr(b'>', rest)? + 1;
        } else {
            let tag = &src[lt + 1..];
            let end = tag.find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')?;
            return Some(&tag[..end]);
        }
    }
}

impl<'d, 'a> El<'d, 'a> {
    #[inline]
    pub fn node(&self) -> &'d Node<'a> {
        &self.doc.nodes[self.ix as usize]
    }
    #[inline]
    pub fn name(&self) -> &'a str {
        self.node().name
    }
    #[inline]
    pub fn text(&self) -> &'a str {
        self.node().text
    }
    pub fn line(&self) -> u32 {
        self.doc.line_of(self.node().offset)
    }
    pub fn children(&self) -> impl Iterator<Item = El<'d, 'a>> + 'd {
        let doc = self.doc;
        self.node().children.iter().map(move |&ix| El { doc, ix })
    }
    pub fn child(&self, name: &str) -> Option<El<'d, 'a>> {
        self.children().find(|c| c.name().eq_ignore_ascii_case(name))
    }
    /// A child's text, trimmed; `None` when absent or empty.
    pub fn child_text(&self, name: &str) -> Option<&'a str> {
        self.child(name).map(|c| c.text()).filter(|t| !t.is_empty())
    }
    /// An attribute's value.
    pub fn attr(&self, name: &str) -> Option<&'a str> {
        let mut s = self.node().attrs;
        loop {
            s = s.trim_start();
            let eq = s.find('=')?;
            let key = s[..eq].trim();
            let after = s[eq + 1..].trim_start();
            let q = after.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let end = after[1..].find(q)?;
            if key.eq_ignore_ascii_case(name) {
                return Some(&after[1..1 + end]);
            }
            s = &after[end + 2..];
        }
    }
    /// A child's `value` attribute, as numbers are written in data files.
    pub fn child_value(&self, name: &str) -> Option<&'a str> {
        let c = self.child(name)?;
        c.attr("value").or(Some(c.text())).filter(|v| !v.is_empty())
    }
    /// A child's `<Item>` elements.
    pub fn items(&self, name: &str) -> Vec<El<'d, 'a>> {
        self.child(name)
            .map(|c| c.children().filter(|i| i.name().eq_ignore_ascii_case("Item")).collect())
            .unwrap_or_default()
    }
    /// Every element below this one, depth first.
    pub fn descendants(&self) -> Vec<El<'d, 'a>> {
        let mut out = Vec::new();
        let mut stack: Vec<El> = self.children().collect();
        stack.reverse();
        while let Some(e) = stack.pop() {
            out.push(e);
            let at = stack.len();
            stack.extend(e.children());
            stack[at..].reverse();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_items_lines_and_attributes() {
        let x = "<?xml version=\"1.0\"?>\n<!-- c -->\n<Root>\n  <Items>\n    <Item type=\"A>B\">\n      <Name>X</Name>\n      <id value=\"7\" />\n    </Item>\n  </Items>\n</Root>\n";
        assert_eq!(root_name(x), Some("Root"));
        let d = Doc::parse(x);
        assert!(!d.broken);
        let r = d.root().unwrap();
        let items = r.items("Items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].attr("type"), Some("A>B"));
        assert_eq!(items[0].child_text("name"), Some("X"));
        assert_eq!(items[0].child_value("id"), Some("7"));
        assert_eq!(items[0].line(), 5);
        assert_eq!(r.descendants().len(), 4);
    }

    #[test]
    fn keeps_what_it_read_from_a_broken_file() {
        let d = Doc::parse("<R><Item><a>1</a></Item><Item><a>2</b>");
        assert!(d.broken);
        assert_eq!(d.root().unwrap().children().count(), 2);
    }
}
