//! Train tracks: `traintracks.xml` lists the tracks, each a text file of node positions, as
//! CodeWalker reads them.

use athanor_game::GameFs;

use crate::xml;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrainTrack {
    /// The track file's name, such as `trains1.dat`.
    pub file: String,
    pub config: String,
    pub ping_pong: bool,
    pub stops_at_stations: bool,
    pub speed: f32,
    pub braking_dist: f32,
    /// Positions and node types (1, 2 and 5 are stations), joined in order.
    pub nodes: Vec<([f32; 3], i32)>,
}

/// A track file: a node count line, then `x y z type` per line.
pub fn parse_nodes(src: &str) -> Vec<([f32; 3], i32)> {
    src.lines()
        .skip(1)
        .filter_map(|l| {
            let v: Vec<&str> = l.split_whitespace().collect();
            if v.len() != 4 {
                return None;
            }
            let f = |s: &str| s.parse::<f32>().ok();
            Some(([f(v[0])?, f(v[1])?, f(v[2])?], v[3].parse().ok()?))
        })
        .collect()
}

/// A track file as CodeWalker saves one: the node count, then `x y z type` per line.
pub fn write_nodes(nodes: &[([f32; 3], i32)]) -> String {
    use std::fmt::Write;
    let mut s = format!("{}\r\n", nodes.len());
    for (p, t) in nodes {
        let _ = write!(s, "{} {} {} {t}\r\n", p[0], p[1], p[2]);
    }
    s
}

/// Every track the game lists, with its nodes.
pub fn load(fs: &GameFs) -> Vec<TrainTrack> {
    let read = |name: &str| {
        let f = fs.find_name(name)?;
        Some(String::from_utf8_lossy(&fs.read(f)?).into_owned())
    };
    let Some(list) = read("traintracks.xml") else { return Vec::new() };
    let Some(root) = xml::parse(&list) else { return Vec::new() };
    let flag =
        |e: &xml::Element<'_>, n: &str| e.attr(n).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    root.children_named("train_track")
        .map(|t| {
            let path = t.attr("filename").unwrap_or("");
            let file = path.rsplit(['/', '\\', ':']).next().unwrap_or(path).to_string();
            TrainTrack {
                nodes: read(&file).map(|s| parse_nodes(&s)).unwrap_or_default(),
                config: t.attr("trainConfigName").unwrap_or("").to_string(),
                ping_pong: flag(t, "isPingPongTrack"),
                stops_at_stations: flag(t, "stopsAtStations"),
                speed: t.attr_f32("speed").unwrap_or(0.),
                braking_dist: t.attr_f32("brakingDist").unwrap_or(0.),
                file,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn track_nodes() {
        let n = super::parse_nodes("3\r\n1 2 3 0\r\n4.5 -6 7 1\r\nbad line\r\n");
        assert_eq!(n, vec![([1., 2., 3.], 0), ([4.5, -6., 7.], 1)]);
        assert_eq!(super::parse_nodes(&super::write_nodes(&n)), n);
    }
}
