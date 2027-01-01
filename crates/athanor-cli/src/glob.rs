//! Case-insensitive globs over archive paths: `*` (within a path part), `**` (across parts) and
//! `?`. A pattern with no separator matches file names; one with a separator matches the whole
//! path. Separators are `/` or `\`, interchangeably.

#[derive(Debug, Clone)]
pub struct Glob {
    pat: Box<[u8]>,
    whole_path: bool,
}

#[inline]
fn norm(b: u8) -> u8 {
    if b == b'\\' { b'/' } else { b.to_ascii_lowercase() }
}

impl Glob {
    pub fn new(pattern: &str) -> Self {
        let pat: Box<[u8]> = pattern.bytes().map(norm).collect();
        let whole_path = pat.contains(&b'/');
        Self { pat, whole_path }
    }

    /// Matches `path` (an archive-relative path with either separator).
    pub fn matches(&self, path: &str) -> bool {
        let p = path.as_bytes();
        let subject = if self.whole_path {
            p
        } else {
            let cut = p.iter().rposition(|&b| b == b'/' || b == b'\\').map_or(0, |i| i + 1);
            &p[cut..]
        };
        matches(&self.pat, subject)
    }
}

/// Iterative matcher. Keeps two backtrack points: the latest `*` (stays within a path part) and
/// the latest `**` (crosses parts). A `*` after a `**` must not discard the `**`'s backtrack,
/// or `a/**/*.x` could never cross a separator. A `**/` resumes only at the start of a part.
fn matches(pat: &[u8], s: &[u8]) -> bool {
    let (mut p, mut i) = (0usize, 0usize);
    // (pattern index after the star, subject index to resume at)
    let mut shallow: Option<(usize, usize)> = None;
    // (pattern index after the star, subject index to resume at, resume only after a `/`)
    let mut deep: Option<(usize, usize, bool)> = None;
    while i < s.len() {
        let c = norm(s[i]);
        if p < pat.len() {
            match pat[p] {
                b'*' => {
                    if pat.get(p + 1) == Some(&b'*') {
                        p += 2;
                        // `**/` also matches zero parts.
                        let part = pat.get(p) == Some(&b'/');
                        if part {
                            p += 1;
                        }
                        deep = Some((p, i, part));
                        shallow = None;
                    } else {
                        p += 1;
                        shallow = Some((p, i));
                    }
                    continue;
                }
                b'?' if c != b'/' => {
                    p += 1;
                    i += 1;
                    continue;
                }
                x if x == c => {
                    p += 1;
                    i += 1;
                    continue;
                }
                _ => {}
            }
        }
        if let Some((sp, si)) = shallow
            && norm(s[si]) != b'/'
        {
            shallow = Some((sp, si + 1));
            p = sp;
            i = si + 1;
            continue;
        }
        let Some((sp, si, part)) = deep else { return false };
        let next = if part {
            match s[si..].iter().position(|&b| b == b'/' || b == b'\\') {
                Some(k) => si + k + 1,
                None => return false,
            }
        } else {
            si + 1
        };
        deep = Some((sp, next, part));
        shallow = None;
        p = sp;
        i = next;
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_paths() {
        assert!(Glob::new("*.YDR").matches("levels\\gta5\\props\\bench.ydr"));
        assert!(!Glob::new("*.ydr").matches("bench.ytd"));
        assert!(Glob::new("prop_?ench*").matches("x\\prop_bench_01a.ydr"));
        assert!(Glob::new("levels/*/props/*.ydr").matches("levels\\gta5\\props\\a.ydr"));
        assert!(!Glob::new("levels/*.ydr").matches("levels\\gta5\\a.ydr"));
        assert!(Glob::new("levels/**/*.ydr").matches("levels\\gta5\\props\\a.ydr"));
        assert!(Glob::new("levels/**/a.ydr").matches("levels\\a.ydr"));
        assert!(Glob::new("*").matches("anything"));
        assert!(Glob::new("levels/**/props/*.ydr").matches("levels/gta5/a/props/b.ydr"));
        assert!(!Glob::new("levels/**/a.ydr").matches("levels/xa.ydr"));
        assert!(!Glob::new("levels/**/*.ydr").matches("levels/gta5/a.ytd"));
        assert!(Glob::new("**/*.ymap").matches("x64/levels/a.ymap"));
    }
}
