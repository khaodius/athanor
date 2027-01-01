//! Line edits of plain text files, as `.oiv` packages' `<text>` commands make them: add a line,
//! insert before or after a matching line, replace a matching line, delete matching lines.
//! Lines match with surrounding space ignored and case ignored.

/// How a command's `line` picks lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    Equal,
    StartWith,
    /// `*` matches any run, `?` one character.
    Mask,
}

impl Condition {
    pub fn parse(s: Option<&str>) -> Result<Self, String> {
        Ok(match s.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("equal") | Some("equals") => Condition::Equal,
            Some("startwith") | Some("startswith") => Condition::StartWith,
            Some("mask") => Condition::Mask,
            Some(o) => return Err(format!("unknown text condition \"{o}\"")),
        })
    }

    pub fn matches(self, line: &str, pattern: &str) -> bool {
        let l = line.trim().to_lowercase();
        let p = pattern.trim().to_lowercase();
        match self {
            Condition::Equal => l == p,
            Condition::StartWith => l.starts_with(&p),
            Condition::Mask => wildcard(l.as_bytes(), p.as_bytes()),
        }
    }
}

/// `*` and `?` matching, iterative with one backtrack point.
fn wildcard(s: &[u8], p: &[u8]) -> bool {
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if j < p.len() && (p[j] == b'?' || p[j] == s[i]) {
            i += 1;
            j += 1;
        } else if j < p.len() && p[j] == b'*' {
            star = Some((j, i));
            j += 1;
        } else if let Some((sj, si)) = star {
            j = sj + 1;
            i = si + 1;
            star = Some((sj, si + 1));
        } else {
            return false;
        }
    }
    while j < p.len() && p[j] == b'*' {
        j += 1;
    }
    j == p.len()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextCmd {
    /// Appends a line at the end.
    Add(String),
    Insert {
        before: bool,
        line: String,
        condition: Condition,
        text: String,
    },
    Replace {
        line: String,
        condition: Condition,
        text: String,
    },
    Delete {
        line: String,
        condition: Condition,
    },
}

/// Runs the commands in order. Returns the new text and a note for each command that matched
/// nothing (which is not an error: OpenIV skips such a command too).
pub fn apply(text: &str, cmds: &[TextCmd]) -> (String, Vec<String>) {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let ends_nl = text.ends_with('\n');
    let mut lines: Vec<String> =
        text.lines().map(|l| l.trim_end_matches('\r').to_owned()).collect();
    let mut notes = Vec::new();
    for c in cmds {
        match c {
            TextCmd::Add(t) => lines.extend(t.lines().map(str::to_owned)),
            TextCmd::Insert { before, line, condition, text } => {
                match lines.iter().position(|l| condition.matches(l, line)) {
                    Some(i) => {
                        let at = if *before { i } else { i + 1 };
                        let new: Vec<String> = text.lines().map(str::to_owned).collect();
                        lines.splice(at..at, new);
                    }
                    None => notes.push(format!("no line matches \"{line}\"; nothing inserted")),
                }
            }
            TextCmd::Replace { line, condition, text } => {
                let mut hit = false;
                let mut i = 0;
                while i < lines.len() {
                    if condition.matches(&lines[i], line) {
                        let new: Vec<String> = text.lines().map(str::to_owned).collect();
                        let n = new.len();
                        lines.splice(i..=i, new);
                        i += n;
                        hit = true;
                    } else {
                        i += 1;
                    }
                }
                if !hit {
                    notes.push(format!("no line matches \"{line}\"; nothing replaced"));
                }
            }
            TextCmd::Delete { line, condition } => {
                let n = lines.len();
                lines.retain(|l| !condition.matches(l, line));
                if lines.len() == n {
                    notes.push(format!("no line matches \"{line}\"; nothing deleted"));
                }
            }
        }
    }
    let mut out = lines.join(nl);
    if ends_nl || text.is_empty() {
        out.push_str(nl);
    }
    (out, notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_edits() {
        let t = "a\r\nB line\r\nc\r\n";
        let (o, n) = apply(
            t,
            &[
                TextCmd::Insert {
                    before: true,
                    line: "b LINE".into(),
                    condition: Condition::Equal,
                    text: "x".into(),
                },
                TextCmd::Insert {
                    before: false,
                    line: "c".into(),
                    condition: Condition::Equal,
                    text: "y".into(),
                },
                TextCmd::Replace {
                    line: "a".into(),
                    condition: Condition::StartWith,
                    text: "A!".into(),
                },
                TextCmd::Delete { line: "*line".into(), condition: Condition::Mask },
                TextCmd::Add("z".into()),
                TextCmd::Delete { line: "nope".into(), condition: Condition::Equal },
            ],
        );
        assert_eq!(o, "A!\r\nx\r\nc\r\ny\r\nz\r\n");
        assert_eq!(n.len(), 1);
        assert!(wildcard(b"abc", b"a?c") && wildcard(b"abc", b"*") && !wildcard(b"abc", b"a*d"));
    }
}
