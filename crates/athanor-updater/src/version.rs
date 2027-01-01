//! Version order, as semantic versioning defines it: numbers first, then a pre-release before
//! the version it leads up to (`0.2.0-alpha.2` < `0.2.0-alpha.10` < `0.2.0-beta.1` < `0.2.0`).

use std::cmp::Ordering;

/// The numbers and the pre-release part of a version, or `None` when it is not one.
fn split(version: &str) -> Option<([u64; 3], &str)> {
    let v = version.trim().trim_start_matches('v');
    let v = v.split_once('+').map_or(v, |(v, _)| v);
    let (numbers, pre) = v.split_once('-').unwrap_or((v, ""));
    let mut out = [0; 3];
    let mut parts = numbers.split('.');
    for n in &mut out {
        *n = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some((out, pre))
}

pub(crate) fn is_version(version: &str) -> bool {
    version.starts_with(|c: char| c.is_ascii_digit()) && split(version).is_some()
}

fn pre_order(a: &str, b: &str) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    let (mut a, mut b) = (a.split('.'), b.split('.'));
    loop {
        let (x, y) = match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) => (x, y),
        };
        let o = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            _ => x.cmp(y),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
}

/// Whether `a` is strictly newer than `b`. Text that is not a version is never newer.
pub fn is_newer(a: &str, b: &str) -> bool {
    match (split(a), split(b)) {
        (Some((a, pa)), Some((b, pb))) => a.cmp(&b).then_with(|| pre_order(pa, pb)).is_gt(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_semantic_versioning() {
        let order = [
            "0.1.0-alpha.1",
            "0.1.0-alpha.2",
            "0.1.0-alpha.10",
            "0.1.0-beta.1",
            "0.1.0",
            "0.1.9",
            "0.1.10",
            "0.2.0-alpha.1",
            "1.0.0",
        ];
        for (i, a) in order.iter().enumerate() {
            for (j, b) in order.iter().enumerate() {
                assert_eq!(is_newer(a, b), i > j, "{a} {b}");
            }
        }
        assert!(is_newer("v0.2.0", "0.1.9"));
    }

    #[test]
    fn text_is_never_newer() {
        for bad in ["latest", "", "1.2", "1.2.3.4", "1.x.3"] {
            assert!(!is_newer(bad, "0.1.0"), "{bad}");
        }
        assert!(!is_version("v0.1.0") && is_version("0.1.0-alpha.1"));
    }
}
