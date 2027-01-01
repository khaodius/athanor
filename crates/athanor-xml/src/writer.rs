//! The text layout CodeWalker's XML writers share (`MetaXmlBase`): one space of indent a level,
//! `<name value="..." />` for scalars, `<name>text</name>` or `<name />` for strings, raw arrays
//! ten to a line, and floats in the shortest form that reads back to the same value.

use std::fmt::Write as _;

pub const HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>";

/// An XML document being written.
#[derive(Debug, Default)]
pub struct Xml {
    pub s: String,
}

impl Xml {
    pub fn new() -> Self {
        let mut s = String::with_capacity(1 << 16);
        s.push_str(HEADER);
        s.push_str("\r\n");
        Self { s }
    }

    /// Without the `<?xml?>` line, for documents nested in others.
    pub fn bare() -> Self {
        Self { s: String::with_capacity(1 << 12) }
    }

    pub fn finish(self) -> String {
        self.s
    }

    #[inline]
    pub fn indent(&mut self, n: usize) {
        for _ in 0..n {
            self.s.push(' ');
        }
    }

    #[inline]
    pub fn push(&mut self, text: &str) {
        self.s.push_str(text);
    }

    #[inline]
    pub fn nl(&mut self) {
        self.s.push_str("\r\n");
    }

    pub fn open(&mut self, n: usize, tag: &str) {
        self.indent(n);
        self.s.push('<');
        self.s.push_str(tag);
        self.s.push('>');
        self.nl();
    }

    /// An opening tag with the meta's name, as the root of a meta document carries it.
    pub fn open_named(&mut self, n: usize, tag: &str, name: &str) {
        if name.trim().is_empty() {
            return self.open(n, tag);
        }
        self.indent(n);
        let _ = write!(self.s, "<{tag} name=\"{name}\">");
        self.nl();
    }

    /// An opening tag with no line break, for text to follow on the same line.
    pub fn open_inline(&mut self, n: usize, tag: &str) {
        self.indent(n);
        self.s.push('<');
        self.s.push_str(tag);
        self.s.push('>');
    }

    pub fn close(&mut self, n: usize, tag: &str) {
        self.indent(n);
        self.s.push_str("</");
        self.s.push_str(tag);
        self.s.push('>');
        self.nl();
    }

    pub fn value(&mut self, n: usize, tag: &str, v: impl std::fmt::Display) {
        self.indent(n);
        let _ = write!(self.s, "<{tag} value=\"{v}\" />");
        self.nl();
    }

    pub fn one_line(&mut self, n: usize, tag: &str, text: &str) {
        self.indent(n);
        let _ = write!(self.s, "<{tag}>{text}</{tag}>");
        self.nl();
    }

    pub fn self_closing(&mut self, n: usize, tag: &str) {
        self.indent(n);
        let _ = write!(self.s, "<{tag} />");
        self.nl();
    }

    /// `<tag>text</tag>`, or `<tag />` when empty. `text` is written as given.
    pub fn string(&mut self, n: usize, tag: &str, text: &str) {
        if text.is_empty() { self.self_closing(n, tag) } else { self.one_line(n, tag, text) }
    }

    /// Like [`string`](Self::string) with the text escaped.
    pub fn text(&mut self, n: usize, tag: &str, text: &str) {
        self.string(n, tag, &escape(text));
    }

    pub fn error(&mut self, n: usize, msg: &str) {
        self.indent(n);
        let _ = write!(self.s, "<error>{}</error>", escape(msg));
        self.nl();
    }

    /// CodeWalker's `WriteRawArray`: up to `row` items on the tag's line, more on their own
    /// lines `row` at a time, nothing as `<tag />`.
    pub fn raw_array<T>(
        &mut self,
        n: usize,
        tag: &str,
        items: &[T],
        fmt: impl Fn(&T) -> String,
        row: usize,
    ) {
        let row = row.max(1);
        if items.is_empty() {
            return self.self_closing(n, tag);
        }
        if items.len() <= row {
            self.open_inline(n, tag);
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    self.s.push(' ');
                }
                self.s.push_str(&fmt(v));
            }
            let _ = write!(self.s, "</{tag}>");
            self.nl();
            return;
        }
        self.open(n, tag);
        for (i, v) in items.iter().enumerate() {
            let col = i % row;
            if col == 0 {
                self.indent(n + 1);
            } else {
                self.s.push(' ');
            }
            self.s.push_str(&fmt(v));
            if col == row - 1 || i == items.len() - 1 {
                self.nl();
            }
        }
        self.close(n, tag);
    }

    /// CodeWalker's `WriteRawArrayContent`: the values `row` to a line, with no tag around them.
    pub fn raw_rows<T>(&mut self, n: usize, items: &[T], fmt: impl Fn(&T) -> String, row: usize) {
        let row = row.max(1);
        for (i, v) in items.iter().enumerate() {
            let col = i % row;
            if col == 0 {
                self.indent(n);
            } else {
                self.s.push(' ');
            }
            self.s.push_str(&fmt(v));
            if col == row - 1 || i == items.len() - 1 {
                self.nl();
            }
        }
    }

    /// CodeWalker's `WriteItemArray` with a formatter: `<Item>text</Item>` each.
    pub fn item_array<T>(&mut self, n: usize, tag: &str, items: &[T], fmt: impl Fn(&T) -> String) {
        if items.is_empty() {
            return self.self_closing(n, tag);
        }
        self.open(n, tag);
        for v in items {
            self.indent(n + 1);
            let _ = write!(self.s, "<Item>{}</Item>", fmt(v));
            self.nl();
        }
        self.close(n, tag);
    }
}

/// XML escaping of text and attribute values.
pub fn escape(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.bytes().any(|c| matches!(c, b'&' | b'<' | b'>' | b'"' | b'\'') || c < 0x20) {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => {}
            c => o.push(c),
        }
    }
    std::borrow::Cow::Owned(o)
}

/// A float as CodeWalker's `FloatUtil.ToString` writes it on .NET Framework: `G7`, or `G9` when
/// seven digits do not read back to the same value.
pub fn fl(v: f32) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0. { "Infinity".into() } else { "-Infinity".into() };
    }
    let s = net_g(v, 7);
    if s.parse::<f32>().ok() == Some(v) { s } else { net_g(v, 9) }
}

/// .NET's `G<p>` format of a float.
pub fn net_g(v: f32, p: usize) -> String {
    if v == 0. {
        return "0".into();
    }
    let e = format!("{:.*e}", p - 1, v);
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let mut o = String::with_capacity(16);
    if neg {
        o.push('-');
    }
    if exp > -5 && exp < p as i32 {
        if exp < 0 {
            o.push_str("0.");
            for _ in 0..(-exp - 1) {
                o.push('0');
            }
            o.push_str(digits);
        } else {
            let int_len = exp as usize + 1;
            if digits.len() <= int_len {
                o.push_str(digits);
                for _ in digits.len()..int_len {
                    o.push('0');
                }
            } else {
                o.push_str(&digits[..int_len]);
                o.push('.');
                o.push_str(&digits[int_len..]);
            }
        }
    } else {
        o.push_str(&digits[..1]);
        if digits.len() > 1 {
            o.push('.');
            o.push_str(&digits[1..]);
        }
        let _ = write!(o, "E{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
    }
    o
}

pub fn v3(v: [f32; 3]) -> String {
    format!("{}, {}, {}", fl(v[0]), fl(v[1]), fl(v[2]))
}

pub fn v4(v: [f32; 4]) -> String {
    format!("{}, {}, {}, {}", fl(v[0]), fl(v[1]), fl(v[2]), fl(v[3]))
}

/// `x="1" y="2" z="3"`.
pub fn xyz(v: [f32; 3]) -> String {
    format!("x=\"{}\" y=\"{}\" z=\"{}\"", fl(v[0]), fl(v[1]), fl(v[2]))
}

/// `x="1" y="2" z="3" w="4"`.
pub fn xyzw(v: [f32; 4]) -> String {
    format!("x=\"{}\" y=\"{}\" z=\"{}\" w=\"{}\"", fl(v[0]), fl(v[1]), fl(v[2]), fl(v[3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let mut x = Xml::bare();
        x.raw_array(1, "a", &[1, 2, 3], |v| v.to_string(), 10);
        x.raw_array(1, "b", &(0..12).collect::<Vec<_>>(), |v| v.to_string(), 10);
        x.raw_array(1, "c", &[0u8; 0], |v| v.to_string(), 10);
        assert_eq!(
            x.finish(),
            " <a>1 2 3</a>\r\n <b>\r\n  0 1 2 3 4 5 6 7 8 9\r\n  10 11\r\n </b>\r\n <c />\r\n"
        );
        assert_eq!(fl(0.1), "0.1");
        assert_eq!(fl(1.0), "1");
    }
}

#[cfg(test)]
mod float_tests {
    use super::fl;

    #[test]
    fn dotnet_floats() {
        assert_eq!(fl(0.), "0");
        assert_eq!(fl(-0.), "0");
        assert_eq!(fl(1.), "1");
        assert_eq!(fl(0.5), "0.5");
        assert_eq!(fl(1e-7), "1E-07");
        assert_eq!(fl(0.0001), "0.0001");
        assert_eq!(fl(0.00001), "1E-05");
        assert_eq!(fl(1234567.), "1234567");
        assert_eq!(fl(12345678.), "12345678");
        assert_eq!(fl(1e10), "1E+10");
        assert_eq!(fl(0.1), "0.1");
        assert_eq!(fl(7.629627e-8), "7.629627E-08");
        assert_eq!(fl(-123.456), "-123.456");
        assert_eq!(fl(1.0000001), "1.00000012");
    }
}
