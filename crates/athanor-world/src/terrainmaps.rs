//! The heightmap and watermap overlays, built as CodeWalker builds them: the heightmap's lowest
//! surfaces in yellow and highest in green, and the watermap's rivers as ribbons, its lakes and
//! pools as boxes, in their own colours.

use athanor_formats::heightmap::Heightmap;
use athanor_formats::watermap::{WaterItem, WaterKind};
use athanor_game::GameFs;

use crate::gizmo::{LineVertex, rgba};

fn read<'a>(fs: &'a GameFs, name: &str) -> Option<std::borrow::Cow<'a, [u8]>> {
    fs.read(fs.find_name(name)?)
}

/// The game's heightmaps: the main map's and, when present, the heist island's.
pub fn load_heightmaps(fs: &GameFs) -> Vec<Heightmap> {
    ["heightmap.dat", "heightmapheistisland.dat"]
        .iter()
        .filter_map(|n| Heightmap::parse(&read(fs, n)?))
        .collect()
}

pub fn load_watermap(fs: &GameFs) -> Vec<WaterItem> {
    read(fs, "waterheight.dat")
        .and_then(|d| athanor_formats::watermap::parse(&d))
        .unwrap_or_default()
}

fn quad(out: &mut Vec<LineVertex>, p: [[f32; 3]; 4], colour: u32) {
    let v = |position| LineVertex { position, colour };
    out.extend([v(p[0]), v(p[1]), v(p[2]), v(p[2]), v(p[1]), v(p[3])]);
}

pub fn heightmap_triangles(maps: &[Heightmap]) -> Vec<LineVertex> {
    let mut out = Vec::new();
    for m in maps {
        let (w, h) = (m.width, m.height);
        if w < 2 || h < 2 {
            continue;
        }
        out.reserve((w - 1) * (h - 1) * 12);
        for (heights, colour) in
            [(&m.min_heights, rgba(128, 128, 0, 200)), (&m.max_heights, rgba(0, 128, 0, 60))]
        {
            for y in 1..h {
                for x in 1..w {
                    let at = |x: usize, y: usize| m.position(x, y, heights[y * w + x]);
                    quad(
                        &mut out,
                        [at(x - 1, y - 1), at(x, y - 1), at(x - 1, y), at(x, y)],
                        colour,
                    );
                }
            }
        }
    }
    out
}

pub fn watermap_triangles(items: &[WaterItem]) -> Vec<LineVertex> {
    let mut out = Vec::new();
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let add =
        |a: [f32; 3], b: [f32; 3], s: f32| [a[0] + b[0] * s, a[1] + b[1] * s, a[2] + b[2] * s];
    let norm = |a: [f32; 3]| {
        let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt().max(1e-6);
        [a[0] / l, a[1] / l, a[2] / l]
    };
    for it in items {
        let colour = it.colour & 0x00FF_FFFF | 128 << 24;
        match it.kind {
            WaterKind::River if it.vectors.len() > 1 => {
                const WIDTH: f32 = 20.;
                let pts: Vec<[f32; 3]> = it.vectors.iter().map(|v| [v[0], v[1], v[2]]).collect();
                // Each segment's edges, joined halfway with the next, and a point at each end.
                let mut quads = Vec::with_capacity(pts.len() - 1);
                for i in 1..pts.len() {
                    let (a, b) = (pts[i - 1], pts[i]);
                    let mut dir = norm(sub(b, a));
                    let mut side = norm([dir[1], -dir[0], 0.]);
                    if dir[2].abs() > 0.95 {
                        dir = [0., 1., 0.];
                        side = [1., 0., 0.];
                    }
                    let q = [
                        add(a, side, -WIDTH),
                        add(a, side, WIDTH),
                        add(b, side, -WIDTH),
                        add(b, side, WIDTH),
                    ];
                    let v = |p| LineVertex { position: p, colour };
                    if i == 1 {
                        let (s, d) = ([-side[0], -side[1], -side[2]], [-dir[0], -dir[1], -dir[2]]);
                        out.extend([v(a), v(add(a, s, WIDTH)), v(add(a, d, WIDTH))]);
                        out.extend([v(a), v(add(a, d, WIDTH)), v(add(a, s, -WIDTH))]);
                    }
                    if i == pts.len() - 1 {
                        out.extend([v(b), v(add(b, side, WIDTH)), v(add(b, dir, WIDTH))]);
                        out.extend([v(b), v(add(b, dir, WIDTH)), v(add(b, side, -WIDTH))]);
                    }
                    quads.push(q);
                }
                for i in 1..quads.len() {
                    let mid = |a: [f32; 3], b: [f32; 3]| add(a, sub(b, a), 0.5);
                    let (p3, p4) =
                        (mid(quads[i - 1][2], quads[i][0]), mid(quads[i - 1][3], quads[i][1]));
                    quads[i - 1][2] = p3;
                    quads[i][0] = p3;
                    quads[i - 1][3] = p4;
                    quads[i][1] = p4;
                }
                for q in quads {
                    quad(&mut out, q, colour);
                }
            }
            WaterKind::Lake => {
                let z = it.position[2];
                for v in &it.vectors {
                    let (x, y, hx, hy) = (v[0], v[1], v[2], v[3]);
                    quad(
                        &mut out,
                        [
                            [x + hx, y - hy, z],
                            [x + hx, y + hy, z],
                            [x - hx, y - hy, z],
                            [x - hx, y + hy, z],
                        ],
                        colour,
                    );
                }
            }
            WaterKind::Pool => {
                let [x, y, z] = it.position;
                let [hx, hy, _] = it.size;
                quad(
                    &mut out,
                    [
                        [x + hx, y - hy, z],
                        [x + hx, y + hy, z],
                        [x - hx, y - hy, z],
                        [x - hx, y + hy, z],
                    ],
                    colour,
                );
            }
            WaterKind::River => {}
        }
    }
    out
}
