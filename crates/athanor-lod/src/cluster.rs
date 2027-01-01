//! Spatial clustering of points on the ground plane: a grid of square cells, each cell split
//! at its median along its longer side until no cluster holds more than the limit. Stable: the
//! same input always gives the same clusters in the same order.

use std::collections::HashMap;

/// Groups `points` (by index) into clusters no wider than about `cell` on X and Y, each with
/// at most `max` members. Clusters come out ordered by cell (south-west first), members in
/// input order.
pub fn cluster(points: &[[f32; 3]], cell: f32, max: usize) -> Vec<Vec<u32>> {
    let max = max.max(1);
    let cell = if cell.is_finite() && cell > 0. { cell } else { f32::MAX };
    let key = |p: &[f32; 3]| -> (i32, i32) {
        if cell == f32::MAX {
            return (0, 0);
        }
        ((p[0] / cell).floor() as i32, (p[1] / cell).floor() as i32)
    };
    let mut cells: HashMap<(i32, i32), Vec<u32>> = HashMap::with_capacity(points.len() / 4 + 1);
    for (i, p) in points.iter().enumerate() {
        cells.entry(key(p)).or_default().push(i as u32);
    }
    let mut keys: Vec<(i32, i32)> = cells.keys().copied().collect();
    keys.sort_unstable_by_key(|&(x, y)| (y, x));
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        let members = cells.remove(&k).unwrap_or_default();
        split(points, members, max, &mut out);
    }
    out
}

/// Splits a group at its median along its longer side until every part fits.
fn split(points: &[[f32; 3]], mut members: Vec<u32>, max: usize, out: &mut Vec<Vec<u32>>) {
    if members.len() <= max {
        out.push(members);
        return;
    }
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for &i in &members {
        let p = points[i as usize];
        for k in 0..2 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let axis = usize::from(hi[1] - lo[1] > hi[0] - lo[0]);
    members.sort_by(|&a, &b| {
        let (pa, pb) = (points[a as usize][axis], points[b as usize][axis]);
        pa.total_cmp(&pb).then(a.cmp(&b))
    });
    let right = members.split_off(members.len() / 2);
    let mut left = members;
    left.sort_unstable();
    let mut right = right;
    right.sort_unstable();
    split(points, left, max, out);
    split(points, right, max, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_by_cell_and_caps_size() {
        let mut pts = Vec::new();
        for i in 0..10 {
            pts.push([i as f32, 0., 0.]);
        }
        pts.push([500., 500., 0.]);
        let c = cluster(&pts, 100., 4);
        // Ten points in one cell, split into parts of at most four; the far one alone.
        assert_eq!(c.iter().map(Vec::len).sum::<usize>(), 11);
        assert!(c.iter().all(|g| g.len() <= 4));
        assert_eq!(c.last().unwrap(), &vec![10]);
        // Neighbours stay together after the median split.
        assert_eq!(c[0], vec![0, 1]);
    }

    #[test]
    fn stable_order() {
        let pts: Vec<_> =
            (0..50).map(|i| [(i * 37 % 200) as f32, (i * 11 % 90) as f32, 0.]).collect();
        assert_eq!(cluster(&pts, 50., 5), cluster(&pts, 50., 5));
    }
}
