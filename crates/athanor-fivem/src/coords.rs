//! Positions as script code: `vector3`/`vector4` Lua for spawns, blips and doors, with the
//! heading as `GetEntityHeading` gives it (degrees, 0 north, counter-clockwise, 0 to 360).

/// The ways a position is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// `vector3(x, y, z)`
    Vector3,
    /// `vector4(x, y, z, heading)`
    Vector4,
    /// The heading alone.
    Heading,
    /// `{ x = .., y = .., z = .., h = .. }`
    Table,
    /// `x, y, z` as a native's arguments take them.
    Args,
    /// `[x, y, z, heading]` for JSON configs.
    Json,
}

impl Form {
    pub const ALL: [Form; 6] =
        [Self::Vector3, Self::Vector4, Self::Heading, Self::Table, Self::Args, Self::Json];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Vector3 => "vector3",
            Self::Vector4 => "vector4",
            Self::Heading => "heading",
            Self::Table => "table",
            Self::Args => "x, y, z",
            Self::Json => "json",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|f| f.label().eq_ignore_ascii_case(s) || (s == "args" && *f == Self::Args))
    }
}

/// A heading from a yaw in radians about Z, 0 along +Y (north), as the camera and
/// `atan2(-dx, dy)` give it.
pub fn heading_from_yaw(yaw: f32) -> f32 {
    let h = yaw.to_degrees().rem_euclid(360.);
    // -0.0001 folds to 359.9999, which prints as 360.00.
    if h >= 359.995 { 0. } else { h }
}

/// The heading of a world rotation quaternion `[x, y, z, w]`.
pub fn heading_from_quat([x, y, z, w]: [f32; 4]) -> f32 {
    heading_from_yaw((2. * (w * z + x * y)).atan2(1. - 2. * (y * y + z * z)))
}

/// A number with `decimals` places, without a trailing `-0`.
fn num(v: f32, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    if s.trim_start_matches('-').bytes().all(|b| b == b'0' || b == b'.') {
        s.trim_start_matches('-').to_string()
    } else {
        s
    }
}

/// `p` and `heading` written as `form`.
pub fn format(form: Form, p: [f32; 3], heading: f32, decimals: usize) -> String {
    let [x, y, z] = p.map(|v| num(v, decimals));
    let h = num(heading, decimals);
    match form {
        Form::Vector3 => format!("vector3({x}, {y}, {z})"),
        Form::Vector4 => format!("vector4({x}, {y}, {z}, {h})"),
        Form::Heading => h,
        Form::Table => format!("{{ x = {x}, y = {y}, z = {z}, h = {h} }}"),
        Form::Args => format!("{x}, {y}, {z}"),
        Form::Json => format!("[{x}, {y}, {z}, {h}]"),
    }
}

/// Several points as a Lua list of `vector4`s, one per line, for spawn tables.
pub fn list(points: &[([f32; 3], f32)], decimals: usize) -> String {
    let mut s = String::from("{\n");
    for (p, h) in points {
        s.push_str("    ");
        s.push_str(&format(Form::Vector4, *p, *h, decimals));
        s.push_str(",\n");
    }
    s.push('}');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_lua() {
        let p = [195.17, -933.775, 29.6872];
        assert_eq!(format(Form::Vector3, p, 0., 2), "vector3(195.17, -933.78, 29.69)");
        assert_eq!(format(Form::Vector4, p, 90., 2), "vector4(195.17, -933.78, 29.69, 90.00)");
        assert_eq!(
            format(Form::Table, [0., -0.001, 1.], 0., 1),
            "{ x = 0.0, y = 0.0, z = 1.0, h = 0.0 }"
        );
        assert_eq!(Form::parse("VECTOR4"), Some(Form::Vector4));
    }

    #[test]
    fn headings_follow_the_game() {
        // Facing west (-X) is 90 in the game.
        assert!((heading_from_yaw(std::f32::consts::FRAC_PI_2) - 90.).abs() < 1e-3);
        assert!((heading_from_yaw(-std::f32::consts::FRAC_PI_2) - 270.).abs() < 1e-3);
        let half = std::f32::consts::FRAC_PI_4;
        let q = [0., 0., half.sin(), half.cos()];
        assert!((heading_from_quat(q) - 90.).abs() < 1e-3);
        assert_eq!(heading_from_yaw(-1e-7), 0.);
    }
}
