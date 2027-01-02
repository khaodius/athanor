//! The lamps the path tracer lights the map by, and where each reaches: nested grids around the
//! camera, every one twice as coarse and as far as the one before, so a street at the far end of
//! the map costs a pixel no more than the one under the camera.

use athanor_world::math::Vec3;

use super::GpuLight;

/// Each grid's cells, and the size in metres of the finest one's; `light.hlsl` has the same.
const GRID: [i32; 3] = [32, 32, 16];
const CELL: f32 = 8.;
const CELLS: usize = (GRID[0] * GRID[1] * GRID[2]) as usize;
/// Enough grids for the farthest lamp range.
const LEVELS: usize = 9;
/// Words before the cells: where the lamps begin in bytes, and how many grids there are.
const HEAD: usize = 4;

/// The grids around `cam` for lamps up to `range` away, as the shader reads them: the head, two
/// words a cell (where its list begins in bytes, and its length), then the lists of lamp
/// numbers. The lamps themselves follow directly.
pub(crate) fn lamp_grids(lamps: &[GpuLight], cam: Vec3, range: f32, out: &mut Vec<u32>) {
    let cam = cam.to_array();
    let half = CELL * (GRID[0] / 2) as f32;
    let far = lamps.iter().map(reach).fold(range, |f, r| f.max(range + r));
    let levels = (0..LEVELS)
        .find(|&k| half * (1 << k) as f32 - CELL * (1 << k) as f32 >= far)
        .map_or(LEVELS, |k| k + 1);
    out.clear();
    out.resize(HEAD + levels * CELLS * 2, 0);
    // Counted, then filled in place: each cell's list is one run.
    each(lamps, cam, levels, |_, c| out[HEAD + c * 2 + 1] += 1);
    let mut at = out.len() as u32;
    for c in out[HEAD..].as_chunks_mut::<2>().0 {
        c[0] = at * 4;
        at += c[1];
        c[1] = 0;
    }
    // The lamps are read 16 bytes at a time.
    out.resize((at as usize).next_multiple_of(4), 0);
    each(lamps, cam, levels, |k, c| {
        let c = HEAD + c * 2;
        let to = out[c] / 4 + out[c + 1];
        out[to as usize] = k;
        out[c + 1] += 1;
    });
    out[0] = out.len() as u32 * 4;
    out[1] = levels as u32;
}

/// A little over a lamp's reach, so rounding never cuts its light off at a cell's edge.
fn reach(l: &GpuLight) -> f32 {
    l.falloff + l.extent.abs() + 0.05
}

/// Calls `f` with every lamp's number and each cell its light reaches.
fn each(lamps: &[GpuLight], cam: [f32; 3], levels: usize, mut f: impl FnMut(u32, usize)) {
    for level in 0..levels {
        let size = CELL * (1 << level) as f32;
        let first: [i32; 3] = std::array::from_fn(|a| (cam[a] / size).floor() as i32 - GRID[a] / 2);
        for (k, l) in lamps.iter().enumerate() {
            let (p, r) = (l.position, reach(l));
            let cell = |a: usize, v: f32| ((v / size).floor() as i32).saturating_sub(first[a]);
            let lo: [i32; 3] = std::array::from_fn(|a| cell(a, p[a] - r).max(0));
            let hi: [i32; 3] = std::array::from_fn(|a| cell(a, p[a] + r).min(GRID[a] - 1));
            // How far the lamp is from a cell's span along an axis, squared.
            let gap = |a: usize, c: i32| {
                let at = (c + first[a]) as f32 * size;
                (at - p[a]).max(p[a] - at - size).max(0.).powi(2)
            };
            for z in lo[2]..=hi[2] {
                let dz = gap(2, z);
                for y in lo[1]..=hi[1] {
                    let dy = dz + gap(1, y);
                    for x in lo[0]..=hi[0] {
                        if dy + gap(0, x) <= r * r {
                            let c = (z * GRID[1] + y) * GRID[0] + x;
                            f(k as u32, level * CELLS + c as usize);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lamps listed for a point, found as the shader finds them.
    fn listed(g: &[u32], cam: [f32; 3], p: [f32; 3]) -> Option<Vec<u32>> {
        (0..g[1] as usize).find_map(|level| {
            let size = CELL * (1 << level) as f32;
            let c: [i32; 3] = std::array::from_fn(|a| {
                (p[a] / size).floor() as i32 - (cam[a] / size).floor() as i32 + GRID[a] / 2
            });
            if (0..3).any(|a| c[a] < 0 || c[a] >= GRID[a]) {
                return None;
            }
            let c = level * CELLS + ((c[2] * GRID[1] + c[1]) * GRID[0] + c[0]) as usize;
            let (at, n) = (g[HEAD + c * 2] as usize / 4, g[HEAD + c * 2 + 1] as usize);
            Some(g[at..at + n].to_vec())
        })
    }

    #[test]
    fn every_lamp_is_listed_where_it_reaches() {
        let mut seed = 5u32;
        let mut rnd = |lo: f32, hi: f32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            lo + (hi - lo) * ((seed >> 8) as f32 / 16777216.)
        };
        let cam = [-812.3, 1544.9, 61.2];
        for range in [60., 900., 20_000.] {
            let lamps: Vec<GpuLight> = (0..1500)
                .map(|k| {
                    // As many near as far.
                    let d = range * 0.57 * rnd(0., 1.).powi(3);
                    GpuLight {
                        position: [
                            cam[0] + rnd(-d, d),
                            cam[1] + rnd(-d, d),
                            cam[2] + rnd(-d, d) * 0.1,
                        ],
                        falloff: rnd(2., 40.),
                        colour: [1.; 3],
                        falloff_exponent: 1.,
                        direction: [0., 0., -1.],
                        kind: [1, 2, 4][k % 3],
                        cone_inner: 0.,
                        cone_outer: 0.,
                        extent: if k % 3 == 2 { rnd(0., 10.) } else { 0. },
                        flags: 0,
                        plane: [0.; 4],
                    }
                })
                .collect();
            let mut g = Vec::new();
            lamp_grids(&lamps, Vec3::from_array(cam), range, &mut g);
            assert_eq!(g[0] as usize, g.len() * 4);
            assert!(g.len().is_multiple_of(4));
            for (k, l) in lamps.iter().enumerate() {
                for _ in 0..8 {
                    let r = l.falloff * 0.57;
                    let p: [f32; 3] = std::array::from_fn(|a| l.position[a] + rnd(-r, r));
                    let list = listed(&g, cam, p).expect("inside the grids");
                    assert!(list.contains(&(k as u32)), "lamp {k} at {p:?}, range {range}");
                }
            }
        }
    }

    #[test]
    fn no_lamps_leaves_every_cell_empty() {
        let mut g = vec![7; 9];
        lamp_grids(&[], Vec3::ZERO, 1000., &mut g);
        assert!(g[HEAD..].as_chunks::<2>().0.iter().all(|c| c[1] == 0));
        assert_eq!(g[0] as usize, g.len() * 4);
    }
}
