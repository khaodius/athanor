//! Just enough JSON writing for line-oriented output, without a serializer in the hot loop.

use std::io::{self, Write};

pub fn string(out: &mut impl Write, s: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    let b = s.as_bytes();
    let mut start = 0;
    for (i, &c) in b.iter().enumerate() {
        let esc: &[u8] = match c {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0..=0x1f => {
                out.write_all(&b[start..i])?;
                write!(out, "\\u{c:04x}")?;
                start = i + 1;
                continue;
            }
            _ => continue,
        };
        out.write_all(&b[start..i])?;
        out.write_all(esc)?;
        start = i + 1;
    }
    out.write_all(&b[start..])?;
    out.write_all(b"\"")
}

#[cfg(test)]
mod tests {
    #[test]
    fn escapes() {
        let mut v = Vec::new();
        super::string(&mut v, "a\\b\"c\n\u{1}").unwrap();
        assert_eq!(String::from_utf8(v).unwrap(), r#""a\\b\"c\n\u0001""#);
    }
}
