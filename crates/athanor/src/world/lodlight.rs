//! The LOD light editor, as CodeWalker's: position, colour and intensity, type and hours,
//! direction, falloff, cone and corona, each field applied with Enter.

use athanor_formats::map_write::LodLightFields;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlField {
    X,
    Y,
    Z,
    Colour,
    Intensity,
    Type,
    Hours,
    State,
    DirX,
    DirY,
    DirZ,
    Falloff,
    FalloffExponent,
    ConeInner,
    ConeOuter,
    Corona,
    Hash,
}

use LlField::*;

impl LlField {
    pub const ALL: [Self; 17] = [
        X,
        Y,
        Z,
        Colour,
        Intensity,
        Type,
        Hours,
        State,
        DirX,
        DirY,
        DirZ,
        Falloff,
        FalloffExponent,
        ConeInner,
        ConeOuter,
        Corona,
        Hash,
    ];

    pub fn label(self) -> &'static str {
        match self {
            X => "Position X",
            Y => "Position Y",
            Z => "Position Z",
            Colour => "Colour",
            Intensity => "Intensity",
            Type => "Type",
            Hours => "Hours on",
            State => "State",
            DirX => "Direction X",
            DirY => "Direction Y",
            DirZ => "Direction Z",
            Falloff => "Falloff",
            FalloffExponent => "Falloff exponent",
            ConeInner => "Cone inner",
            ConeOuter => "Cone outer / cap",
            Corona => "Corona intensity",
            Hash => "Hash",
        }
    }

    pub fn show(self, l: &LodLightFields) -> String {
        match self {
            X | Y | Z => format!("{:.4}", l.position[self as usize - X as usize]),
            Colour => format!("#{:06X}", l.rgbi & 0xFF_FFFF),
            Intensity => (l.rgbi >> 24).to_string(),
            Type => match l.light_type() {
                1 => "point".into(),
                2 => "spot".into(),
                4 => "capsule".into(),
                n => n.to_string(),
            },
            Hours => hours_text(l.hours()),
            State => ((l.time_and_state_flags >> 24) & 3).to_string(),
            DirX | DirY | DirZ => format!("{:.4}", l.direction[self as usize - DirX as usize]),
            Falloff => format!("{:.3}", l.falloff),
            FalloffExponent => format!("{:.3}", l.falloff_exponent),
            ConeInner => l.cone_inner.to_string(),
            ConeOuter => l.cone_outer_or_cap.to_string(),
            Corona => l.corona_intensity.to_string(),
            Hash => format!("0x{:08X}", l.hash),
        }
    }

    /// Applies `text` to `l`. False when it does not parse.
    pub fn apply(self, l: &mut LodLightFields, text: &str) -> bool {
        let text = text.trim();
        let f = || text.parse::<f32>().ok().filter(|v| v.is_finite());
        let byte = || text.parse::<u8>().ok();
        let flags = &mut l.time_and_state_flags;
        match self {
            X | Y | Z => match f() {
                Some(v) => l.position[self as usize - X as usize] = v,
                None => return false,
            },
            Colour => {
                let hex = text.trim_start_matches('#').trim_start_matches("0x");
                match u32::from_str_radix(hex, 16).ok().filter(|c| *c <= 0xFF_FFFF) {
                    Some(c) => l.rgbi = (l.rgbi & 0xFF00_0000) | c,
                    None => return false,
                }
            }
            Intensity => match byte() {
                Some(i) => l.rgbi = (l.rgbi & 0xFF_FFFF) | (u32::from(i) << 24),
                None => return false,
            },
            Type => {
                let t = match text.to_ascii_lowercase().as_str() {
                    "point" | "1" => 1,
                    "spot" | "2" => 2,
                    "capsule" | "4" => 4,
                    _ => return false,
                };
                *flags = (*flags & !(7 << 26)) | (t << 26);
            }
            Hours => match parse_hours(text) {
                Some(h) => *flags = (*flags & !0xFF_FFFF) | h,
                None => return false,
            },
            State => match text.parse::<u32>().ok().filter(|s| *s <= 3) {
                Some(s) => *flags = (*flags & !(3 << 24)) | (s << 24),
                None => return false,
            },
            DirX | DirY | DirZ => match f() {
                Some(v) => l.direction[self as usize - DirX as usize] = v,
                None => return false,
            },
            Falloff => match f() {
                Some(v) => l.falloff = v,
                None => return false,
            },
            FalloffExponent => match f() {
                Some(v) => l.falloff_exponent = v,
                None => return false,
            },
            ConeInner => match byte() {
                Some(v) => l.cone_inner = v,
                None => return false,
            },
            ConeOuter => match byte() {
                Some(v) => l.cone_outer_or_cap = v,
                None => return false,
            },
            Corona => match byte() {
                Some(v) => l.corona_intensity = v,
                None => return false,
            },
            Hash => {
                let hex = text.trim_start_matches("0x").trim_start_matches("0X");
                match u32::from_str_radix(hex, 16) {
                    Ok(h) => l.hash = h,
                    Err(_) => return false,
                }
            }
        }
        true
    }
}

/// The hours a light is on, as ranges: `0-5, 20-23`; every hour is `all`, none is `none`.
pub fn hours_text(bits: u32) -> String {
    if bits & 0xFF_FFFF == 0xFF_FFFF {
        return "all".into();
    }
    let mut parts = Vec::new();
    let mut h = 0;
    while h < 24 {
        if bits & (1 << h) != 0 {
            let start = h;
            while h + 1 < 24 && bits & (1 << (h + 1)) != 0 {
                h += 1;
            }
            parts.push(if start == h { start.to_string() } else { format!("{start}-{h}") });
        }
        h += 1;
    }
    if parts.is_empty() { "none".into() } else { parts.join(", ") }
}

/// Reads hours typed as [`hours_text`] writes them.
pub fn parse_hours(text: &str) -> Option<u32> {
    match text.trim().to_ascii_lowercase().as_str() {
        "all" => return Some(0xFF_FFFF),
        "none" | "" => return Some(0),
        _ => {}
    }
    let mut bits = 0u32;
    for part in text.split([',', ' ']).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim().parse::<u32>().ok()?, b.trim().parse::<u32>().ok()?),
            None => {
                let h = part.trim().parse::<u32>().ok()?;
                (h, h)
            }
        };
        if a > 23 || b > 23 || a > b {
            return None;
        }
        for h in a..=b {
            bits |= 1 << h;
        }
    }
    Some(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_round_trip() {
        for bits in [0, 0xFF_FFFF, 0b111, (1 << 20) | (1 << 21) | 1] {
            assert_eq!(parse_hours(&hours_text(bits)), Some(bits));
        }
        assert_eq!(parse_hours("5-3"), None);
    }

    #[test]
    fn fields_apply() {
        let mut l = LodLightFields::new([0.; 3]);
        assert!(Type.apply(&mut l, "spot"));
        assert_eq!(l.light_type(), 2);
        assert!(Colour.apply(&mut l, "#FF0000"));
        assert!(Intensity.apply(&mut l, "10"));
        assert_eq!(l.rgbi, 0x0AFF_0000);
        assert!(!ConeInner.apply(&mut l, "300"));
    }
}
