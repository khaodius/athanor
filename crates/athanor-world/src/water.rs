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
}
