//! The grass batch editor, as CodeWalker's grass panel: the batch's own fields, and the brush
//! that paints and erases its instances.

use athanor_formats::map_write::GrassBatchFields;
use athanor_world::grass::GrassBrush;

/// What a left press in the viewport does while a grass batch is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GrassMode {
    /// Select and fly as usual.
    #[default]
    Off,
    Paint,
    Erase,
}

/// The grass tool: its mode and brush, kept while the app runs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GrassTool {
    pub mode: GrassMode,
    pub brush: GrassBrush,
    /// Erase only from the selected batch, not from every loaded one.
    pub selected_only: bool,
    /// The smallest batch radius the optimizer splits down to.
    pub split_radius: f32,
}

impl Default for GrassTool {
    fn default() -> Self {
        Self {
            mode: GrassMode::Off,
            brush: GrassBrush::default(),
            selected_only: true,
            split_radius: 5.,
        }
    }
}

/// The batch's own fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GbField {
    Archetype,
    LodDist,
    FadeStart,
    FadeRange,
    Orient,
    ScaleX,
    ScaleY,
    ScaleZ,
}

impl GbField {
    pub const ALL: [Self; 8] = [
        Self::Archetype,
        Self::LodDist,
        Self::FadeStart,
        Self::FadeRange,
        Self::Orient,
        Self::ScaleX,
        Self::ScaleY,
        Self::ScaleZ,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Archetype => "Archetype",
            Self::LodDist => "LOD distance",
            Self::FadeStart => "LOD fade start",
            Self::FadeRange => "LOD fade range",
            Self::Orient => "Orient to terrain",
            Self::ScaleX => "Scale range X",
            Self::ScaleY => "Scale range Y",
            Self::ScaleZ => "Scale range Z",
        }
    }

    pub fn show(self, g: &GrassBatchFields) -> String {
        match self {
            Self::Archetype => format!("0x{:08X}", g.archetype),
            Self::LodDist => g.lod_dist.to_string(),
            Self::FadeStart => format!("{:.2}", g.lod_fade_start_dist),
            Self::FadeRange => format!("{:.2}", g.lod_inst_fade_range),
            Self::Orient => format!("{:.2}", g.orient_to_terrain),
            Self::ScaleX | Self::ScaleY | Self::ScaleZ => {
                format!("{:.3}", g.scale_range[self as usize - Self::ScaleX as usize])
            }
        }
    }

    /// Applies `text` to `g`. False when it does not parse.
    pub fn apply(self, g: &mut GrassBatchFields, text: &str) -> bool {
        let text = text.trim();
        let f = text.parse::<f32>().ok().filter(|v| v.is_finite());
        match self {
            Self::Archetype => match hash(text) {
                Some(h) => g.archetype = h,
                None => return false,
            },
            Self::LodDist => match text.parse::<u32>() {
                Ok(v) => g.lod_dist = v,
                Err(_) => return false,
            },
            Self::FadeStart => match f {
                Some(v) => g.lod_fade_start_dist = v,
                None => return false,
            },
            Self::FadeRange => match f {
                Some(v) => g.lod_inst_fade_range = v,
                None => return false,
            },
            Self::Orient => match f.filter(|v| (0.0..=1.0).contains(v)) {
                Some(v) => g.orient_to_terrain = v,
                None => return false,
            },
            Self::ScaleX | Self::ScaleY | Self::ScaleZ => match f {
                Some(v) => g.scale_range[self as usize - Self::ScaleX as usize] = v,
                None => return false,
            },
        }
        true
    }
}

/// The brush's fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrushField {
    Radius,
    Density,
    Colour,
    Ao,
    Scale,
    Split,
}

impl BrushField {
    pub const ALL: [Self; 6] =
        [Self::Radius, Self::Density, Self::Colour, Self::Ao, Self::Scale, Self::Split];

    pub fn label(self) -> &'static str {
        match self {
            Self::Radius => "Brush radius",
            Self::Density => "Density",
            Self::Colour => "Colour",
            Self::Ao => "AO",
            Self::Scale => "Scale",
            Self::Split => "Split radius",
        }
    }

    pub fn show(self, t: &GrassTool) -> String {
        let b = &t.brush;
        match self {
            Self::Radius => format!("{:.2}", b.radius),
            Self::Density => b.density.to_string(),
            Self::Colour => format!("#{:02X}{:02X}{:02X}", b.colour[0], b.colour[1], b.colour[2]),
            Self::Ao => b.ao.to_string(),
            Self::Scale => b.scale.to_string(),
            Self::Split => format!("{:.2}", t.split_radius),
        }
    }

    /// Applies `text` to `t`. False when it does not parse.
    pub fn apply(self, t: &mut GrassTool, text: &str) -> bool {
        let text = text.trim();
        let f = text.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
        let b = &mut t.brush;
        match self {
            Self::Radius => match f.filter(|v| *v <= 200.0) {
                Some(v) => b.radius = v,
                None => return false,
            },
            Self::Density => match text.parse::<u32>().ok().filter(|v| (1..=10_000).contains(v)) {
                Some(v) => b.density = v,
                None => return false,
            },
            Self::Colour => {
                let hex = text.trim_start_matches('#').trim_start_matches("0x");
                match u32::from_str_radix(hex, 16)
                    .ok()
                    .filter(|c| hex.len() == 6 && *c <= 0xFF_FFFF)
                {
                    Some(c) => b.colour = [(c >> 16) as u8, (c >> 8) as u8, c as u8],
                    None => return false,
                }
            }
            Self::Ao => match text.parse::<u8>() {
                Ok(v) => b.ao = v,
                Err(_) => return false,
            },
            Self::Scale => match text.parse::<u8>() {
                Ok(v) => b.scale = v,
                Err(_) => return false,
            },
            Self::Split => match f {
                Some(v) => t.split_radius = v,
                None => return false,
            },
        }
        true
    }
}

/// A hash typed as hex (`0x…`) or decimal, or a name hashed as the game does.
fn hash(text: &str) -> Option<u32> {
    if text.is_empty() {
        return None;
    }
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => text
            .parse::<u32>()
            .ok()
            .or_else(|| Some(athanor_crypto::hash::joaat_lower(text.as_bytes()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brush_fields_apply() {
        let mut t = GrassTool::default();
        assert!(BrushField::Colour.apply(&mut t, "#80FF00"));
        assert_eq!(t.brush.colour, [0x80, 0xFF, 0]);
        assert_eq!(BrushField::Colour.show(&t), "#80FF00");
        assert!(!BrushField::Radius.apply(&mut t, "-1"));
        assert!(!BrushField::Ao.apply(&mut t, "300"));
    }

    #[test]
    fn batch_fields_apply() {
        let mut g = athanor_world::grass::new_batch(0);
        assert!(GbField::Archetype.apply(&mut g, "proc_grasses01"));
        assert_ne!(g.archetype, 0);
        assert!(!GbField::Orient.apply(&mut g, "2"));
        assert!(GbField::ScaleY.apply(&mut g, "0.5"));
        assert_eq!(g.scale_range[1], 0.5);
    }
}
