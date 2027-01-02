//! The game's water: `water.xml`'s water, calming and wave quads, as CodeWalker reads them.

use athanor_game::GameFs;

use crate::xml;

/// One quad: an axis-aligned rectangle of water at height `z` (calming and wave quads have no
/// height of their own).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WaterQuad {
    pub min: [f32; 2],
    pub max: [f32; 2],
    pub z: f32,
    pub kind: i32,
    pub invisible: bool,
    pub limited_depth: bool,
    pub no_stencil: bool,
    /// Alpha at the four corners.
    pub alpha: [f32; 4],
    /// Calming quads: how much they flatten the water.
    pub dampening: f32,
    /// Wave quads: amplitude and direction.
    pub amplitude: f32,
    pub direction: [f32; 2],
    /// From the island's `water_heistisland.xml` rather than the main map's `water.xml`.
    pub island: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Water {
    pub quads: Vec<WaterQuad>,
    pub calming: Vec<WaterQuad>,
    pub waves: Vec<WaterQuad>,
}

fn quad(e: &xml::Element<'_>) -> WaterQuad {
    let v = |n: &str| e.child_value(n).unwrap_or(0.);
    let b = |n: &str| {
        e.child(n).and_then(|c| c.attr("value")).is_some_and(|s| s.eq_ignore_ascii_case("true"))
    };
    WaterQuad {
        min: [v("minX"), v("minY")],
        max: [v("maxX"), v("maxY")],
        z: v("z"),
        kind: v("Type") as i32,
        invisible: b("IsInvisible"),
        limited_depth: b("HasLimitedDepth"),
        no_stencil: b("NoStencil"),
        alpha: [v("a1"), v("a2"), v("a3"), v("a4")],
        dampening: v("fDampening"),
        amplitude: v("Amplitude"),
        direction: [v("XDirection"), v("YDirection")],
        island: false,
    }
}

impl Water {
    /// Parses one `water.xml`.
    pub fn parse(src: &str) -> Option<Self> {
        let root = xml::parse(src)?;
        let list = |name: &str| -> Vec<WaterQuad> {
            root.child(name)
                .map(|l| l.children_named("Item").map(quad).collect())
                .unwrap_or_default()
        };
        Some(Self {
            quads: list("WaterQuads"),
            calming: list("CalmingQuads"),
            waves: list("WaveQuads"),
        })
    }

    /// The main map's water and, when present, the island's.
    pub fn load(fs: &GameFs) -> Self {
        let mut w = Self::default();
        // CodeWalker reads the main map's water by its path; other files share the name.
        let main = [
            "update\\update.rpf\\common\\data\\levels\\gta5\\water.xml",
            "common.rpf\\data\\levels\\gta5\\water.xml",
        ]
        .iter()
        .find_map(|p| fs.read_path(p));
        let island = fs.find_name("water_heistisland.xml").and_then(|f| fs.read(f));
        let fallback = || fs.find_name("water.xml").and_then(|f| fs.read(f));
        for (is_island, data) in [(false, main.or_else(fallback)), (true, island)] {
            let Some(data) = data else { continue };
            if let Some(mut p) = Self::parse(&String::from_utf8_lossy(&data)) {
                for q in p.quads.iter_mut().chain(&mut p.calming).chain(&mut p.waves) {
                    q.island = is_island;
                }
                w.quads.extend(p.quads);
                w.calming.extend(p.calming);
                w.waves.extend(p.waves);
            }
        }
        w
    }

    /// The main map's (`island` false) or the island's quads as a `water.xml`, laid out as the
    /// game's: removed quads (no area) are left out.
    pub fn to_xml(&self, island: bool) -> String {
        use std::fmt::Write;
        let mut o = String::with_capacity(256 * (self.quads.len() + 8));
        o.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<WaterData>\r\n");
        let keep =
            |q: &&WaterQuad| q.island == island && q.max[0] > q.min[0] && q.max[1] > q.min[1];
        let val = |o: &mut String, name: &str, v: &dyn std::fmt::Display| {
            let _ = write!(o, "   <{name} value=\"{v}\" />\r\n");
        };
        let rect = |o: &mut String, q: &WaterQuad| {
            val(o, "minX", &q.min[0]);
            val(o, "maxX", &q.max[0]);
            val(o, "minY", &q.min[1]);
            val(o, "maxY", &q.max[1]);
        };
        o.push_str(" <WaterQuads>\r\n");
        for q in self.quads.iter().filter(keep) {
            o.push_str("  <Item>\r\n");
            rect(&mut o, q);
            val(&mut o, "Type", &q.kind);
            val(&mut o, "IsInvisible", &q.invisible);
            val(&mut o, "HasLimitedDepth", &q.limited_depth);
            val(&mut o, "z", &q.z);
            for (k, a) in q.alpha.iter().enumerate() {
                val(&mut o, ["a1", "a2", "a3", "a4"][k], a);
            }
            val(&mut o, "NoStencil", &q.no_stencil);
            o.push_str("  </Item>\r\n");
        }
        o.push_str(" </WaterQuads>\r\n <CalmingQuads>\r\n");
        for q in self.calming.iter().filter(keep) {
            o.push_str("  <Item>\r\n");
            rect(&mut o, q);
            val(&mut o, "fDampening", &q.dampening);
            o.push_str("  </Item>\r\n");
        }
        o.push_str(" </CalmingQuads>\r\n <WaveQuads>\r\n");
        for q in self.waves.iter().filter(keep) {
            o.push_str("  <Item>\r\n");
            rect(&mut o, q);
            val(&mut o, "Amplitude", &q.amplitude);
            val(&mut o, "XDirection", &q.direction[0]);
            val(&mut o, "YDirection", &q.direction[1]);
            o.push_str("  </Item>\r\n");
        }
        o.push_str(" </WaveQuads>\r\n</WaterData>\r\n");
        o
    }
}

/// How far from the map's middle the open sea reaches: past the default far clip.
const SEA_REACH: f32 = 120_000.0;
/// Quads this near height 0 are sea; the rest are lakes and pools.
const SEA_LEVEL: f32 = 1.0;
/// The corner alpha of every quad on the outer edge of the game's two water files.
const SEA_ALPHA: f32 = 26.0;

impl WaterQuad {
    fn has_area(&self) -> bool {
        self.max[0] > self.min[0] && self.max[1] > self.min[1]
    }

    fn is_sea(&self) -> bool {
        self.z.abs() < SEA_LEVEL && self.has_area()
    }

    /// The part of a whole (type 0) quad from `min` to `max`, its corner alphas blended.
    fn part(&self, min: [f32; 2], max: [f32; 2]) -> Self {
        let a = self.alpha;
        let at = |x: f32, y: f32| {
            let u = (x - self.min[0]) / (self.max[0] - self.min[0]);
            let v = (y - self.min[1]) / (self.max[1] - self.min[1]);
            (a[0] * (1. - u) + a[1] * u) * (1. - v) + (a[2] * (1. - u) + a[3] * u) * v
        };
        Self {
            min,
            max,
            alpha: [at(min[0], min[1]), at(max[0], min[1]), at(min[0], max[1]), at(max[0], max[1])],
            ..*self
        }
    }

    /// Appends what `cut` leaves of this whole quad: up to four parts.
    fn without(&self, cut: &Self, out: &mut Vec<Self>) {
        let lo = [self.min[0].max(cut.min[0]), self.min[1].max(cut.min[1])];
        let hi = [self.max[0].min(cut.max[0]), self.max[1].min(cut.max[1])];
        if lo[0] >= hi[0] || lo[1] >= hi[1] {
            out.push(*self);
            return;
        }
        for (min, max) in [
            (self.min, [self.max[0], lo[1]]),
            ([self.min[0], hi[1]], self.max),
            ([self.min[0], lo[1]], [lo[0], hi[1]]),
            ([hi[0], lo[1]], [self.max[0], hi[1]]),
        ] {
            if max[0] > min[0] && max[1] > min[1] {
                out.push(self.part(min, max));
            }
        }
    }
}

impl Water {
    /// The water to draw: the visible quads, the island's cut where the main map's already
    /// cover them (the two files overlap, and water drawn twice is darker), and the open sea
    /// around them all. Without `island` its quads are left out and the open sea lies there
    /// instead: they go round its land, which would be a hole in the sea while it is not drawn.
    /// Made for drawing only; what is edited and saved stays `quads`.
    pub fn surface(&self, island: bool) -> Vec<WaterQuad> {
        let quads: Vec<&WaterQuad> =
            self.quads.iter().filter(|q| q.has_area() && (island || !q.island)).collect();
        let mut out = Vec::with_capacity(quads.len() + 64);
        let main: Vec<&WaterQuad> = quads
            .iter()
            .copied()
            .filter(|q| !q.island && !q.invisible && q.kind == 0 && q.is_sea())
            .collect();
        let (mut parts, mut next) = (Vec::new(), Vec::new());
        for &q in quads.iter().filter(|q| !q.invisible) {
            if !(q.island && q.kind == 0 && q.is_sea()) {
                out.push(*q);
                continue;
            }
            parts.clear();
            parts.push(*q);
            for m in &main {
                next.clear();
                for p in &parts {
                    p.without(m, &mut next);
                }
                std::mem::swap(&mut parts, &mut next);
            }
            out.extend_from_slice(&parts);
        }
        open_sea(&quads, &mut out);
        out
    }
}

/// Appends the sea from the files' outer edges to the horizon. The files stop a few
/// kilometres offshore, each at a rectangle of its own, and their edges would show as steps
/// on the horizon. Only what is open to the outside is filled: dry land the quads leave out
/// is ringed by them.
fn open_sea(quads: &[&WaterQuad], out: &mut Vec<WaterQuad>) {
    let inside =
        |q: &&WaterQuad| q.is_sea() && q.min.iter().chain(&q.max).all(|v| v.abs() < SEA_REACH);
    let sea: Vec<&WaterQuad> = quads.iter().copied().filter(inside).collect();
    if sea.is_empty() {
        return;
    }
    // A grid with a line at every quad's edge: each cell is wholly covered or wholly not.
    let lines = |k: usize| {
        let mut v: Vec<f32> = sea.iter().flat_map(|q| [q.min[k], q.max[k]]).collect();
        v.extend([-SEA_REACH, SEA_REACH]);
        v.sort_unstable_by(f32::total_cmp);
        v.dedup();
        v
    };
    let (xs, ys) = (lines(0), lines(1));
    let (w, h) = (xs.len() - 1, ys.len() - 1);
    const COVERED: u8 = 1;
    const OPEN: u8 = 2;
    let mut cells = vec![0u8; w * h];
    for q in &sea {
        let at = |v: &[f32], x: f32| v.partition_point(|&l| l < x);
        let (x0, x1) = (at(&xs, q.min[0]), at(&xs, q.max[0]));
        for y in at(&ys, q.min[1])..at(&ys, q.max[1]) {
            cells[y * w + x0..y * w + x1].fill(COVERED);
        }
    }
    // The quads lie inside the reach, so the first cell is outside them all.
    cells[0] = OPEN;
    let mut stack = vec![0usize];
    while let Some(i) = stack.pop() {
        let (x, y) = (i % w, i / w);
        for (ok, n) in [
            (x > 0, i.wrapping_sub(1)),
            (x + 1 < w, i + 1),
            (y > 0, i.wrapping_sub(w)),
            (y + 1 < h, i + w),
        ] {
            if ok && cells[n] == 0 {
                cells[n] = OPEN;
                stack.push(n);
            }
        }
    }
    // Rows of open cells joined into runs, and equal runs of following rows into one quad.
    let runs = |y: usize| {
        let row = &cells[y * w..(y + 1) * w];
        let mut v: Vec<(usize, usize)> = Vec::new();
        for (x, _) in row.iter().enumerate().filter(|(_, c)| **c == OPEN) {
            match v.last_mut() {
                Some(r) if r.1 == x => r.1 = x + 1,
                _ => v.push((x, x + 1)),
            }
        }
        v
    };
    let (mut y0, mut now) = (0, runs(0));
    for y in 1..=h {
        let next = if y < h { runs(y) } else { Vec::new() };
        if y < h && next == now {
            continue;
        }
        out.extend(now.iter().map(|&(a, b)| WaterQuad {
            min: [xs[a], ys[y0]],
            max: [xs[b], ys[y]],
            alpha: [SEA_ALPHA; 4],
            ..Default::default()
        }));
        (y0, now) = (y, next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_quads() {
        let src = r#"<?xml version="1.0"?><WaterData><WaterQuads><Item><minX value="-1592" />
            <maxX value="-1304" /><minY value="-1744" /><maxY value="-1624" /><Type value="0" />
            <IsInvisible value="false" /><z value="1.5" /><a1 value="26" /><a2 value="26" />
            <a3 value="26" /><a4 value="26" /></Item></WaterQuads><CalmingQuads><Item>
            <minX value="0" /><maxX value="10" /><minY value="0" /><maxY value="10" />
            <fDampening value="0.5" /></Item></CalmingQuads><WaveQuads /></WaterData>"#;
        let w = Water::parse(src).unwrap();
        assert_eq!(w.quads.len(), 1);
        assert_eq!(w.quads[0].min, [-1592., -1744.]);
        assert_eq!(w.quads[0].z, 1.5);
        assert_eq!(w.calming[0].dampening, 0.5);
        assert!(w.waves.is_empty());
    }

    #[test]
    fn writes_what_it_reads() {
        let mut w = Water::default();
        w.quads.push(WaterQuad {
            min: [-10., -20.5],
            max: [30., 40.],
            z: 1.5,
            kind: 2,
            limited_depth: true,
            alpha: [26., 0., 1., 2.],
            ..Default::default()
        });
        w.quads.push(WaterQuad { island: true, max: [1., 1.], ..Default::default() });
        w.calming.push(WaterQuad { max: [5., 5.], dampening: 0.25, ..Default::default() });
        w.waves.push(WaterQuad {
            max: [5., 5.],
            amplitude: 3.,
            direction: [0.5, -1.],
            ..Default::default()
        });
        // A removed quad: no area.
        w.waves.push(WaterQuad::default());
        let back = Water::parse(&w.to_xml(false)).unwrap();
        assert_eq!(back.quads, vec![w.quads[0]]);
        assert_eq!(back.calming, w.calming);
        assert_eq!(back.waves, vec![w.waves[0]]);
        let island = Water::parse(&w.to_xml(true)).unwrap();
        assert_eq!(island.quads.len(), 1);
        assert!(island.calming.is_empty());
    }

    fn sea(min: [f32; 2], max: [f32; 2], island: bool) -> WaterQuad {
        WaterQuad { min, max, alpha: [26.; 4], island, ..Default::default() }
    }

    /// How many quads cover a point.
    fn over(quads: &[WaterQuad], x: f32, y: f32) -> usize {
        let hit = |q: &&WaterQuad| q.min[0] < x && x < q.max[0] && q.min[1] < y && y < q.max[1];
        quads.iter().filter(hit).count()
    }

    #[test]
    fn the_sea_reaches_the_horizon_once_everywhere() {
        // The game's layout: the main map's water round its land, and the island's rectangle
        // over its south east corner.
        let w = Water {
            quads: vec![
                sea([-4000., -4000.], [4500., -3000.], false),
                sea([-4000., 7000.], [4500., 8000.], false),
                sea([-4000., -3000.], [-3000., 7000.], false),
                sea([3000., -3000.], [4500., 7000.], false),
                // Round the island's land.
                sea([2700., -4300.], [6700., -3150.], true),
                sea([2700., -7150.], [6700., -5900.], true),
                sea([2700., -5900.], [3900., -4300.], true),
                sea([5600., -5900.], [6700., -4300.], true),
                // A lake, which is not sea.
                WaterQuad { z: 30., ..sea([0., 0.], [100., 100.], false) },
            ],
            ..Default::default()
        };
        let mut at = Vec::new();
        for x in (-119_963..120_000).step_by(1700) {
            for y in (-119_963..120_000).step_by(1700) {
                at.push((x as f32, y as f32));
            }
        }
        for x in (-4963..7500).step_by(100) {
            for y in (-7963..9000).step_by(100) {
                at.push((x as f32, y as f32));
            }
        }
        for island in [true, false] {
            let s = w.surface(island);
            for &(x, y) in &at {
                let land = x > -3000. && x < 3000. && y > -3000. && y < 7000.;
                let isle = island && x > 3900. && x < 5600. && y > -5900. && y < -4300.;
                let lake = x > 0. && x < 100. && y > 0. && y < 100.;
                let want = usize::from(!(land || isle) || lake);
                assert_eq!(over(&s, x, y), want, "at {x}, {y}, island {island}");
            }
            assert!(s.len() < 30, "{} quads", s.len());
            assert!(s.iter().all(|q| q.alpha == [26.; 4]));
        }
    }

    #[test]
    fn no_water_stays_none() {
        assert!(Water::default().surface(true).is_empty());
        let gone = Water { quads: vec![WaterQuad::default()], ..Default::default() };
        assert!(gone.surface(true).is_empty());
    }

    #[test]
    fn parts_keep_the_alpha_ramp() {
        let q = WaterQuad { alpha: [0., 100., 0., 100.], ..sea([0., 0.], [10., 10.], true) };
        let mut v = Vec::new();
        q.without(&sea([5., -5.], [20., 20.], false), &mut v);
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].max, v[0].alpha), ([5., 10.], [0., 50., 0., 50.]));
    }
}
