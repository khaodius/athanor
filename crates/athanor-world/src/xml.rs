//! Just enough XML for the game's data files: elements, attributes and text, no entities beyond
//! the five basic ones, no namespaces. Comments, declarations and CDATA are skipped.

/// An element: its name, attributes and children; text is kept when it has no child elements.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Element<'a> {
    pub name: &'a str,
    pub attrs: Vec<(&'a str, &'a str)>,
    pub children: Vec<Element<'a>>,
    pub text: &'a str,
}

impl<'a> Element<'a> {
    pub fn attr(&self, name: &str) -> Option<&'a str> {
        self.attrs.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
    }

    pub fn attr_f32(&self, name: &str) -> Option<f32> {
        self.attr(name)?.trim().parse().ok()
    }

    pub fn child(&self, name: &str) -> Option<&Element<'a>> {
        self.children.iter().find(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub fn children_named<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'s Element<'a>> {
        self.children.iter().filter(move |c| c.name.eq_ignore_ascii_case(name))
    }

    /// A child's text, trimmed.
    pub fn child_text(&self, name: &str) -> Option<&'a str> {
        self.child(name).map(|c| c.text.trim())
    }

    /// A child's `value` attribute as a number.
    pub fn child_value(&self, name: &str) -> Option<f32> {
        self.child(name)?.attr_f32("value")
    }
}

/// Parses a document into its root element.
pub fn parse(src: &str) -> Option<Element<'_>> {
    let mut stack: Vec<Element> = Vec::new();
    let mut p = 0usize;
    let b = src.as_bytes();
    let mut root = None;
    while p < b.len() {
        let Some(lt) = src[p..].find('<').map(|i| p + i) else { break };
        // Text up to here belongs to the open element.
        if let Some(top) = stack.last_mut()
            && top.children.is_empty()
            && !src[p..lt].trim().is_empty()
        {
            top.text = &src[p..lt];
        }
        let rest = &src[lt..];
        if rest.starts_with("<!--") {
            p = lt + rest.find("-->")? + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>")?;
            if let Some(top) = stack.last_mut() {
                top.text = &rest[9..end];
            }
            p = lt + end + 3;
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            p = lt + rest.find('>')? + 1;
            continue;
        }
        let gt = lt + rest.find('>')?;
        let tag = &src[lt + 1..gt];
        p = gt + 1;
        if let Some(name) = tag.strip_prefix('/') {
            let done = stack.pop()?;
            if !done.name.eq_ignore_ascii_case(name.trim()) {
                return None;
            }
            match stack.last_mut() {
                Some(parent) => parent.children.push(done),
                None => {
                    root = Some(done);
                    break;
                }
            }
            continue;
        }
        let self_closing = tag.ends_with('/');
        let tag = tag.trim_end_matches('/');
        let (name, attrs) = match tag.find(|c: char| c.is_ascii_whitespace()) {
            Some(i) => (&tag[..i], parse_attrs(&tag[i..])),
            None => (tag, Vec::new()),
        };
        let el = Element { name, attrs, children: Vec::new(), text: "" };
        if self_closing {
            match stack.last_mut() {
                Some(parent) => parent.children.push(el),
                None => return Some(el),
            }
        } else {
            stack.push(el);
        }
    }
    root
}

fn parse_attrs(mut s: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start();
        let Some(eq) = s.find('=') else { break };
        let key = s[..eq].trim();
        let after = s[eq + 1..].trim_start();
        let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
        let Some(end) = after[1..].find(q) else { break };
        out.push((key, &after[1..1 + end]));
        s = &after[end + 2..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_attributes_text() {
        let x = r#"<?xml version="1.0"?>
            <!-- c -->
            <root a="1" b='x y'>
              <Item><Name>CLEAR</Name><Sun value="0.5" /></Item>
              <empty/>
            </root>"#;
        let r = parse(x).unwrap();
        assert_eq!(r.attr("b"), Some("x y"));
        let item = r.child("item").unwrap();
        assert_eq!(item.child_text("Name"), Some("CLEAR"));
        assert_eq!(item.child_value("Sun"), Some(0.5));
        assert!(r.child("empty").is_some());
    }
}
