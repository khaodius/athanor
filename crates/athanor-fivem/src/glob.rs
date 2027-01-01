//! Manifest path patterns, as FiveM matches them: relative to the resource, `/` or `\`
//! separated, case folded (the server runs on NTFS as often as not), `*` and `?` within one
//! folder name and `**` across any number of folders.

/// A path in the form patterns match: lowercase, `/` separated, no leading `./` or `/`.
pub fn norm(p: &str) -> String {
    let mut s = p.replace('\\', "/").to_ascii_lowercase();
    while let Some(r) = s.strip_prefix("./").or_else(|| s.strip_prefix('/')) {
        s = r.to_string();
    }
    s
}

/// Whether `path` (normalized) matches `pattern` (normalized).
pub fn matches(pattern: &str, path: &str) -> bool {
    let p: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let s: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    segs(&p, &s)
}

/// Whether the pattern has wildcards at all.
pub fn is_glob(pattern: &str) -> bool {
    pattern.contains(['*', '?'])
}

fn segs(p: &[&str], s: &[&str]) -> bool {
    match p.split_first() {
        None => s.is_empty(),
        Some((&"**", rest)) => (0..=s.len()).any(|k| segs(rest, &s[k..])),
        Some((first, rest)) => {
            !s.is_empty() && one(first.as_bytes(), s[0].as_bytes()) && segs(rest, &s[1..])
        }
    }
}

/// `*` and `?` within one name, iteratively with one backtrack point.
fn one(p: &[u8], s: &[u8]) -> bool {
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some((pi, si));
            pi += 1;
        } else if let Some((sp, ss)) = star {
            pi = sp + 1;
            si = ss + 1;
            star = Some((sp, ss + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(matches("data/*.meta", "data/handling.meta"));
        assert!(!matches("data/*.meta", "data/sub/handling.meta"));
        assert!(matches("data/**/*.meta", "data/sub/x/handling.meta"));
        assert!(matches("data/**/*.meta", "data/handling.meta"));
        assert!(matches("**", "a/b"));
        assert!(matches("audio/dlc_?x/*", "audio/dlc_ax/a.awc"));
        assert_eq!(norm(".\\Data\\Handling.meta"), "data/handling.meta");
        assert!(matches(&norm("stream/A.ytyp"), "stream/a.ytyp"));
    }
}
