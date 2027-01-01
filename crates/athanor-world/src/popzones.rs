//! Population zones: `popzone.ipl`'s `zone` section, one box per line, grouped by name label,
//! as CodeWalker reads them.

use athanor_game::GameFs;

use crate::gizmo::{LineVertex, rgba};

#[derive(Debug, Clone, PartialEq)]
pub struct PopZoneBox {
    pub id: String,
    pub min: [f32; 3],
    pub max: [f32; 3],
    /// The zone's name label, such as `AIRP`.
    pub label: String,
    pub value: f32,
}

/// The boxes of an ipl's `zone` section: `id, min x, y, z, max x, y, z, label, value`.
pub fn parse(src: &str) -> Vec<PopZoneBox> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in src.lines().map(str::trim) {
        match line {
            "zone" => inside = true,
            "end" => inside = false,
            _ if inside => {
                let v: Vec<&str> = line.split(',').map(str::trim).collect();
                if v.len() < 9 {
                    continue;
                }
                let f = |s: &str| s.parse::<f32>().unwrap_or(0.);
                out.push(PopZoneBox {
                    id: v[0].to_string(),
                    min: [f(v[1]), f(v[2]), f(v[3])],
                    max: [f(v[4]), f(v[5]), f(v[6])],
                    label: v[7].to_string(),
                    value: f(v[8]),
                });
            }
            _ => {}
        }
    }
    out
}

/// Every population zone box the game has.
pub fn load(fs: &GameFs) -> Vec<PopZoneBox> {
    fs.find_name("popzone.ipl")
        .and_then(|f| fs.read(f))
        .map(|b| parse(&String::from_utf8_lossy(&b)))
        .unwrap_or_default()
}

/// Two triangles per box at height 0, coloured by the label's hash, as CodeWalker draws them.
pub fn triangles(boxes: &[PopZoneBox]) -> Vec<LineVertex> {
    let mut out = Vec::with_capacity(boxes.len() * 6);
    for b in boxes {
        let h = athanor_crypto::hash::joaat_lower(b.label.as_bytes());
        let colour = rgba((h >> 8) as u8, (h >> 16) as u8, (h >> 24) as u8, 60);
        let v = |x: f32, y: f32| LineVertex { position: [x, y, 0.], colour };
        let (a, c) = (b.min, b.max);
        out.extend([
            v(a[0], a[1]),
            v(c[0], a[1]),
            v(a[0], c[1]),
            v(a[0], c[1]),
            v(c[0], a[1]),
            v(c[0], c[1]),
        ]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_zone_section() {
        let src = "# zones\nzone\nAIRP_1, -1500.0, -3500.0, -500.0, -900.0, -2000.0, 1500.0, AIRP, 1.0\nend\n";
        let z = parse(src);
        assert_eq!(z.len(), 1);
        assert_eq!(z[0].label, "AIRP");
        assert_eq!(z[0].max, [-900., -2000., 1500.]);
        assert_eq!(triangles(&z).len(), 6);
    }
}
