//! The path traced view, DLSS and frame generation: kept in `[world.tracing]` and `[world.dlss]`.

use serde::{Deserialize, Serialize};

choice!(
    /// How the world is drawn.
    Renderer, "kebab-case", {
        #[default]
        Rasterized => "Rasterized",
        /// Every pixel by rays: the sun, lamps, reflections and bounced light.
        PathTraced => "Path traced (RTX)",
    }
);

choice!(
    /// What cleans up the path tracer's noise.
    Denoiser, "kebab-case", {
        /// Ray Reconstruction where DLSS has it, the built-in one elsewhere.
        #[default]
        Auto => "Ray Reconstruction",
        BuiltIn => "Built in",
        /// None: the frames of a still view are averaged into the exact picture.
        Accumulate => "None, average while still",
    }
);

choice!(
    /// The resolution DLSS draws at before it scales the picture up.
    DlssMode, "kebab-case", {
        #[default]
        Off => "Off",
        Dlaa => "DLAA (native)",
        Quality => "Quality",
        Balanced => "Balanced",
        Performance => "Performance",
        UltraPerformance => "Ultra Performance",
    }
);

choice!(
    /// The DLSS Super Resolution model.
    DlssModel, "kebab-case", {
        #[default]
        Auto => "NVIDIA's choice",
        J => "Preset J",
        K => "Preset K",
        L => "Preset L",
        M => "Preset M",
    }
);

choice!(
    /// Frames shown for each one drawn.
    FrameGen, "lowercase", {
        #[default]
        Off => "Off",
        X2 => "2x",
        X3 => "3x",
        X4 => "4x",
    }
);

impl FrameGen {
    /// Frames shown for each one drawn, 1 when off.
    pub const fn factor(self) -> u32 {
        self as u32 + 1
    }
}

choice!(
    /// Ready-made ray tracing settings.
    TracingPreset, "kebab-case", {
        Performance => "Performance",
        #[default]
        Balanced => "Balanced",
        Quality => "Quality",
        Reference => "Reference",
    }
);

/// NVIDIA's upscaler and frame generation.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Dlss {
    pub mode: DlssMode,
    pub model: DlssModel,
    pub frame_gen: FrameGen,
}

/// What the path tracer traces, and how strongly each light shows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tracing {
    /// Paths a pixel a frame, 1 to 16.
    pub samples: u32,
    /// Times light bounces off the map before the game's ambient light stands in, 0 to 8.
    pub bounces: u32,
    /// Lamps tried at each hit before one is lit, 1 to 32: more settles faster by night.
    pub lights: u32,
    /// The sun's width in degrees, 0 to 10: the real one is half a degree. Wider is softer.
    pub sun_size: f32,
    /// The lamps' radius in metres, 0 to 1.
    pub lamp_size: f32,
    /// How far from the camera lamps are lit, in metres, 10 to 20000. A lamp has to be drawn to
    /// light anything, so the LOD distance limits it too.
    pub lamp_range: f32,
    /// The most lamps lit, nearest first, 128 to 65536.
    pub lamp_count: u32,
    /// Strengths, 0 to 4 (emissive 0 to 20): the sky's light, bounced light, lamps, and the
    /// light lit signs and windows throw.
    pub sky: f32,
    pub bounced: f32,
    pub lamps: f32,
    pub emissive: f32,
    /// The game's own ambient light after the last bounce, 0 to 2.
    pub ambient: f32,
    pub reflections: bool,
    /// Scales how much surfaces reflect, 0 to 4.
    pub reflection_strength: f32,
    /// Surfaces rougher than this reflect no traced rays, 0 to 1.
    pub roughness_cutoff: f32,
    /// Trace what glass and water mirror.
    pub glass_reflections: bool,
    /// How far around the camera, in metres, what is out of view is kept for shadows,
    /// reflections and bounced light, 0 to 2000.
    pub range: f32,
    /// The longest bounced ray in metres, 10 to 10000.
    pub ray_length: f32,
    /// The farthest shadow caster in metres, 50 to 20000.
    pub shadow_length: f32,
    pub grass: bool,
    pub grass_shadows: bool,
    /// The brightest a single path may be, 1 to 1000: lower has fewer bright specks and loses
    /// some light.
    pub clamp: f32,
    pub denoiser: Denoiser,
    /// The built-in denoiser: the frames it remembers, 1 to 128, and its blur passes, 0 to 5.
    pub history: u32,
    pub blur_passes: u32,
}

impl Default for Tracing {
    fn default() -> Self {
        Self::preset(TracingPreset::Balanced)
    }
}

impl Tracing {
    pub fn preset(p: TracingPreset) -> Self {
        use TracingPreset as P;
        let balanced = Self {
            samples: 1,
            bounces: 2,
            lights: 8,
            sun_size: 0.53,
            lamp_size: 0.08,
            lamp_range: 1000.,
            lamp_count: 4096,
            sky: 1.,
            bounced: 1.,
            lamps: 1.,
            emissive: 4.,
            ambient: 1.,
            reflections: true,
            reflection_strength: 1.,
            roughness_cutoff: 0.6,
            glass_reflections: true,
            range: 250.,
            ray_length: 1000.,
            shadow_length: 3000.,
            grass: true,
            grass_shadows: true,
            clamp: 30.,
            denoiser: Denoiser::Auto,
            history: 32,
            blur_passes: 4,
        };
        match p {
            P::Performance => Self {
                bounces: 1,
                lights: 4,
                roughness_cutoff: 0.35,
                range: 120.,
                ray_length: 300.,
                grass_shadows: false,
                blur_passes: 3,
                ..balanced
            },
            P::Balanced => balanced,
            P::Quality => Self {
                samples: 2,
                bounces: 4,
                lights: 16,
                roughness_cutoff: 0.8,
                range: 500.,
                ray_length: 3000.,
                clamp: 60.,
                ..balanced
            },
            P::Reference => Self {
                samples: 4,
                bounces: 8,
                lights: 32,
                roughness_cutoff: 1.,
                range: 800.,
                ray_length: 10_000.,
                shadow_length: 10_000.,
                clamp: 1000.,
                denoiser: Denoiser::Accumulate,
                ..balanced
            },
        }
    }

    /// The preset these are, if any.
    pub fn matches(&self) -> Option<TracingPreset> {
        TracingPreset::ALL.iter().copied().find(|&p| Self::preset(p) == *self)
    }

    /// Clamps every number into its range.
    pub fn sanitize(&mut self) {
        let d = Self::default();
        self.samples = self.samples.clamp(1, 16);
        self.bounces = self.bounces.min(8);
        self.lights = self.lights.clamp(1, 32);
        self.lamp_count = self.lamp_count.clamp(128, 65_536);
        self.history = self.history.clamp(1, 128);
        self.blur_passes = self.blur_passes.min(5);
        for (v, or, lo, hi) in [
            (&mut self.sun_size, d.sun_size, 0., 10.),
            (&mut self.lamp_size, d.lamp_size, 0., 1.),
            (&mut self.lamp_range, d.lamp_range, 10., 20_000.),
            (&mut self.sky, d.sky, 0., 4.),
            (&mut self.bounced, d.bounced, 0., 4.),
            (&mut self.lamps, d.lamps, 0., 4.),
            (&mut self.emissive, d.emissive, 0., 20.),
            (&mut self.ambient, d.ambient, 0., 2.),
            (&mut self.reflection_strength, d.reflection_strength, 0., 4.),
            (&mut self.roughness_cutoff, d.roughness_cutoff, 0., 1.),
            (&mut self.range, d.range, 0., 2000.),
            (&mut self.ray_length, d.ray_length, 10., 10_000.),
            (&mut self.shadow_length, d.shadow_length, 50., 20_000.),
            (&mut self.clamp, d.clamp, 1., 1000.),
        ] {
            *v = if v.is_finite() { v.clamp(lo, hi) } else { or };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_in_range_and_told_apart() {
        for &p in TracingPreset::ALL {
            let t = Tracing::preset(p);
            let mut s = t;
            s.sanitize();
            assert_eq!(s, t, "{p:?}");
            assert_eq!(t.matches(), Some(p));
        }
        let mut t = Tracing { sky: f32::NAN, samples: 0, clamp: 1e9, ..Default::default() };
        t.sanitize();
        assert_eq!((t.sky, t.samples, t.clamp), (1., 1, 1000.));
        assert_eq!(t.matches(), None);
    }

    #[test]
    fn they_round_trip() {
        let t = Tracing::preset(TracingPreset::Reference);
        assert_eq!(toml::from_str::<Tracing>(&toml::to_string(&t).unwrap()).unwrap(), t);
        let d = Dlss {
            mode: DlssMode::UltraPerformance,
            frame_gen: FrameGen::X4,
            ..Default::default()
        };
        assert_eq!(toml::from_str::<Dlss>(&toml::to_string(&d).unwrap()).unwrap(), d);
        assert_eq!(FrameGen::X4.factor(), 4);
    }
}
