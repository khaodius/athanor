//! Time of day and weather, as the game's timecycle defines them and CodeWalker applies them.
//!
//! `time.xml` names the day's keyframe samples and the sun and moon orbits. `weather.xml` lists the
//! weather types, each with a timecycle file holding, per region, every lighting and sky variable
//! at each sample. A [`Lighting`] is those values blended for an hour, a weather and a region.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use athanor_formats::timecycle::{Keyframes, Modifier, WeatherFile, WeatherParams};
use athanor_game::GameFs;
use athanor_game::timecycle::{SourcedModifier, TimecycleFiles};

use crate::math::Vec3;
use crate::xml;

/// The timecycle as the renderer reads it each frame and the editor changes it.
pub type SharedTimecycle = Arc<RwLock<Timecycle>>;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub hour: f32,
    pub duration: f32,
}

/// One weather type: its `weather.xml` entry and its keyframes.
#[derive(Debug, Clone, Default)]
pub struct WeatherType {
    pub name: String,
    pub clouds: String,
    /// The keyframe file's name, `w_clear.xml`.
    pub file: String,
    pub params: WeatherParams,
    pub keyframes: Keyframes,
}

/// The day's samples, the sun and moon orbits, every weather type and every modifier.
#[derive(Debug, Clone, Default)]
pub struct Timecycle {
    pub sun_roll: f32,
    pub sun_yaw: f32,
    pub moon_roll: f32,
    pub moon_wobble_freq: f32,
    pub moon_wobble_amp: f32,
    pub moon_wobble_offset: f32,
    pub samples: Vec<Sample>,
    pub regions: Vec<String>,
    pub weathers: Vec<WeatherType>,
    /// `weather.xml` as read, to write edited weather types back into.
    pub weather_file: Option<WeatherFile>,
    /// Modifiers in load order, each with the file it came from.
    pub modifiers: Vec<SourcedModifier>,
    mod_index: HashMap<u32, usize>,
    /// Bumped by every edit, so views know to refresh.
    pub generation: u64,
    /// Soften the sun's and sky light's tints by day towards the hue the game shows. Off, the
    /// lights reach the world as CodeWalker gives them.
    pub game_hue: bool,
}

impl Timecycle {
    /// Reads `time.xml`, `weather.xml`, every weather's keyframes and every modifier file,
    /// newest versions first.
    pub fn load(fs: &GameFs) -> Option<Self> {
        Self::from_files(TimecycleFiles::load(fs))
    }

    pub fn from_files(files: TimecycleFiles) -> Option<Self> {
        let mut tc = Self::default();
        let time = files.time_xml.as_deref()?;
        let t = xml::parse(time)?;
        if let Some(s) = t.child("suninfo") {
            tc.sun_roll = s.attr_f32("sun_roll").unwrap_or(0.);
            tc.sun_yaw = s.attr_f32("sun_yaw").unwrap_or(0.);
        }
        if let Some(m) = t.child("mooninfo") {
            tc.moon_roll = m.attr_f32("moon_roll").unwrap_or(0.);
            tc.moon_wobble_freq = m.attr_f32("moon_wobble_freq").unwrap_or(0.);
            tc.moon_wobble_amp = m.attr_f32("moon_wobble_amp").unwrap_or(0.);
            tc.moon_wobble_offset = m.attr_f32("moon_wobble_offset").unwrap_or(0.);
        }
        tc.samples = t
            .children_named("sample")
            .map(|s| Sample {
                hour: s.attr_f32("hour").unwrap_or(0.),
                duration: s.attr_f32("duration").unwrap_or(0.),
            })
            .collect();
        tc.regions =
            t.children_named("region").filter_map(|r| r.attr("name")).map(str::to_string).collect();
        let types = files.weather.as_ref()?.types();
        tc.weathers = types
            .into_iter()
            .map(|p| WeatherType {
                name: p.name.clone(),
                clouds: p.text("CloudSettingsName").unwrap_or("").to_string(),
                file: p.timecycle_file().to_string(),
                keyframes: files.keyframes(p.timecycle_file()).cloned().unwrap_or_default(),
                params: p,
            })
            .collect();
        tc.weather_file = files.weather;
        tc.modifiers = files.modifiers;
        tc.reindex();
        (!tc.weathers.is_empty()).then_some(tc)
    }

    fn reindex(&mut self) {
        self.mod_index =
            self.modifiers.iter().enumerate().map(|(i, m)| (m.modifier.hash(), i)).collect();
    }

    pub fn weather_names(&self) -> Vec<String> {
        self.weathers.iter().map(|w| w.name.clone()).collect()
    }

    fn weather(&self, name: &str) -> Option<&WeatherType> {
        self.weathers
            .iter()
            .find(|w| w.name.eq_ignore_ascii_case(name))
            .or_else(|| self.weathers.first())
    }

    /// What a weather makes fall and flash.
    pub fn storm(&self, weather: &str) -> crate::storm::Storm {
        self.weather(weather).map(|w| crate::storm::Storm::of(&w.params)).unwrap_or_default()
    }

    pub fn weather_mut(&mut self, name: &str) -> Option<&mut WeatherType> {
        self.generation += 1;
        self.weathers.iter_mut().find(|w| w.name.eq_ignore_ascii_case(name))
    }

    /// Adds a weather type copied from `from`, with its own keyframe file. False when the
    /// name is taken or `from` is missing.
    pub fn add_weather(&mut self, name: &str, from: &str) -> bool {
        let name = name.trim().to_ascii_uppercase();
        if name.is_empty() || self.weathers.iter().any(|w| w.name.eq_ignore_ascii_case(&name)) {
            return false;
        }
        let Some(mut w) = self.weathers.iter().find(|w| w.name.eq_ignore_ascii_case(from)).cloned()
        else {
            return false;
        };
        let lower = name.to_ascii_lowercase();
        w.file = format!("w_{lower}.xml");
        w.keyframes.cycle = lower;
        let path = w.params.text("TimeCycleFilename").unwrap_or("");
        let dir = path.rfind(['/', '\\']).map_or("common:/data/levels/gta5/time/", |i| &path[..=i]);
        w.params.set_text("TimeCycleFilename", format!("{dir}{}", w.file));
        w.params.name = name.clone();
        w.name = name;
        self.weathers.push(w);
        self.generation += 1;
        true
    }

    /// A modifier's name and the file it came from, by name hash.
    pub fn modifier_source(&self, hash: u32) -> Option<(&str, &str)> {
        let m = &self.modifiers[*self.mod_index.get(&hash)?];
        Some((m.modifier.name.as_str(), m.source.as_str()))
    }

    /// A modifier by name hash.
    pub fn modifier(&self, hash: u32) -> Option<&Modifier> {
        self.mod_index.get(&hash).map(|&i| &self.modifiers[i].modifier)
    }

    pub fn modifier_mut(&mut self, hash: u32) -> Option<&mut Modifier> {
        let i = *self.mod_index.get(&hash)?;
        self.generation += 1;
        Some(&mut self.modifiers[i].modifier)
    }

    /// Adds a modifier, or replaces the one of the same name.
    pub fn put_modifier(&mut self, m: Modifier, source: &str) {
        let h = m.hash();
        let s = SourcedModifier { source: source.to_string(), modifier: m };
        match self.mod_index.get(&h) {
            Some(&i) => self.modifiers[i] = s,
            None => {
                self.mod_index.insert(h, self.modifiers.len());
                self.modifiers.push(s);
            }
        }
        self.generation += 1;
    }

    pub fn remove_modifier(&mut self, hash: u32) -> bool {
        let Some(i) = self.mod_index.get(&hash).copied() else { return false };
        self.modifiers.remove(i);
        self.reindex();
        self.generation += 1;
        true
    }

    /// Renames a modifier. False when the new name is taken.
    pub fn rename_modifier(&mut self, hash: u32, name: &str) -> bool {
        let new = athanor_crypto::hash::joaat_lower(name.as_bytes());
        if new != hash && self.mod_index.contains_key(&new) {
            return false;
        }
        let Some(&i) = self.mod_index.get(&hash) else { return false };
        self.modifiers[i].modifier.name = name.to_string();
        self.reindex();
        self.generation += 1;
        true
    }

    /// Every variable the weathers keyframe, for picking one to add to a modifier.
    pub fn variable_names(&self) -> Vec<String> {
        athanor_formats::timecycle::variable_names(self.weathers.iter().map(|w| &w.keyframes))
    }

    /// A variable's value for an hour, weather and region, before any modifier.
    pub fn keyframe_value(&self, hour: f32, weather: &str, region: &str, name: &str) -> f32 {
        let (si, blend) = self.sample_at(hour);
        let Some(vals) = self
            .weather(weather)
            .and_then(|w| w.keyframes.region(region))
            .and_then(|r| r.get(name))
        else {
            return 0.;
        };
        blend_sample(vals, si, blend)
    }

    /// The sample an hour falls in and how much of it (vs the next) to take.
    pub fn sample_at(&self, hour: f32) -> (usize, f32) {
        let h = hour.rem_euclid(24.);
        let n = self.samples.len();
        for i in 0..n {
            let last = i + 1 >= n;
            let cur = self.samples[i];
            let nxt = self.samples[if last { 0 } else { i + 1 }];
            let nxth = if last { nxt.hour + 24. } else { nxt.hour };
            if (h >= cur.hour && h < nxth) || last {
                let start = cur.hour + cur.duration;
                let range = (nxth - cur.hour) - cur.duration;
                let blend = if range > 0. { ((h - start) / range).clamp(0., 1.) } else { 0. };
                return (i, 1. - blend);
            }
        }
        (0, 1.)
    }

    /// Sun and moon directions for an hour, as CodeWalker orbits them.
    pub fn sun_moon(&self, hour: f32) -> (Vec3, Vec3) {
        use std::f32::consts::PI;
        let t = hour.rem_euclid(24.);
        let sunroll = self.sun_roll.to_radians();
        let moonroll = self.moon_roll.to_radians();
        let dayval = 0.5 + (t - 6.) / 14.;
        let nightval = (if t > 12. { t - 7. } else { t + 17. }) / 9.;
        let (dc, nc) = (PI * dayval, PI * nightval);
        let sdir = Vec3::new(dc.sin(), -dc.cos(), 0.);
        let mdir = Vec3::new(-nc.sin(), 0., -nc.cos());
        // Rotations about the X axis by the roll (the pitch of a yaw-pitch-roll rotation).
        let rot_x = |v: Vec3, a: f32| {
            let (s, c) = a.sin_cos();
            Vec3::new(v.x, v.y * c - v.z * s, v.y * s + v.z * c)
        };
        (rot_x(sdir, sunroll).normalize(), rot_x(mdir, -moonroll).normalize())
    }

    /// Every lighting value for an hour, weather and region, with the variables the timecycle
    /// modifier `modifier` (a name hash, 0 for none) sets taking its values, as the game applies
    /// the modifier of the interior room the camera is in to the whole frame.
    pub fn lighting(
        &self,
        hour: f32,
        weather: &str,
        region: &str,
        hdr: bool,
        modifier: u32,
    ) -> Lighting {
        let mods = [(modifier, 1.)];
        self.lighting_with(hour, weather, region, hdr, if modifier != 0 { &mods } else { &[] })
    }

    /// [`lighting`](Self::lighting) with any number of modifiers, each by name hash and
    /// strength (0 to 1), applied in order: each pulls the variables it sets towards its value
    /// by its strength, as the game blends a modifier box's falloff and a room's modifier.
    pub fn lighting_with(
        &self,
        hour: f32,
        weather: &str,
        region: &str,
        hdr: bool,
        mods: &[(u32, f32)],
    ) -> Lighting {
        let (si, blend) = self.sample_at(hour);
        let data = self.weather(weather).and_then(|w| w.keyframes.region(region));
        let mut active: [(&Modifier, f32); 8] = [(&EMPTY, 0.); 8];
        let mut n = 0;
        for &(h, s) in mods {
            if n < active.len()
                && s > 0.
                && let Some(m) = self.modifier(h)
            {
                active[n] = (m, s.min(1.));
                n += 1;
            }
        }
        let active = &active[..n];
        let v = |name: &str| -> f32 {
            let mut x =
                data.and_then(|d| d.get(name)).map_or(0., |vals| blend_sample(vals, si, blend));
            for (m, s) in active {
                if let Some(mv) = m.get(name) {
                    x += (mv.value1 - x) * s;
                }
            }
            x
        };
        let rgba = |p: &str, a: &str| {
            [v(&format!("{p}_r")), v(&format!("{p}_g")), v(&format!("{p}_b")), v(a)]
        };
        let (sun, moon) = self.sun_moon(hour);
        let t = hour.rem_euclid(24.);
        let mut dir = if !(5.0..=21.0).contains(&t) { moon } else { sun };
        if dir.z < 0. {
            dir.z = 0.;
        }
        let mut dir_col = rgba("light_dir_col", "light_dir_mult");
        let mut amb = rgba("light_directional_amb_col", "light_directional_amb_intensity");
        let mut nat_up = rgba("light_natural_amb_up_col", "light_natural_amb_up_intensity");
        let mut nat_down = rgba("light_natural_amb_down_col", "light_natural_amb_down_intensity");
        let mut art_up = rgba("light_artificial_ext_up_col", "light_artificial_ext_up_intensity");
        let mut art_down =
            rgba("light_artificial_ext_down_col", "light_artificial_ext_down_intensity");
        // Interiors take the interior artificial ambient light in place of the exterior's.
        let mut int_up = rgba("light_artificial_int_up_col", "light_artificial_int_up_intensity");
        let mut int_down =
            rgba("light_artificial_int_down_col", "light_artificial_int_down_intensity");
        let scale = |c: &mut [f32; 4], m: f32| c[..3].iter_mut().for_each(|x| *x *= m);
        let minmult = if hdr { 0. } else { 0.5 };
        let dm = dir_col[3].max(minmult);
        scale(&mut dir_col, dm);
        let am = amb[3] * v("light_directional_amb_intensity_mult");
        scale(&mut amb, am);
        let um = nat_up[3] * v("light_natural_amb_up_intensity_mult");
        scale(&mut nat_up, um);
        let dm = nat_down[3];
        scale(&mut nat_down, dm);
        let m = art_up[3];
        scale(&mut art_up, m);
        let m = art_down[3];
        scale(&mut art_down, m);
        let m = int_up[3];
        scale(&mut int_up, m);
        let m = int_down[3];
        scale(&mut int_down, m);
        // The timecycle's light colours are linear: the game lights in linear space and encodes
        // for the display at the end, which pulls a tinted light's weaker channels up towards its
        // strongest. Lit in display space, as CodeWalker does, the same values reach the screen
        // as they are, and the sun's orange at dawn and dusk and the sky light's blue in the
        // shade came out far stronger on the world than in the game. By day the lights take the
        // hue the game shows; night, lit by the moon and the street lights, keeps its own. The
        // sky and the clouds keep the timecycle's colours as they are.
        let day = if self.game_hue { smoothstep(-0.2, 0.1, sun.z) } else { 0. };
        let mut cloud_light = dir_col;
        for c in [&mut dir_col, &mut amb, &mut nat_up, &mut nat_down] {
            display_hue(&mut c[..3], day);
        }
        let sky_hdr = v("sky_hdr");
        if !hdr {
            let clamp = |c: &mut [f32; 4], mx: f32| c[..3].iter_mut().for_each(|x| *x = x.min(mx));
            clamp(&mut dir_col, 1.);
            clamp(&mut cloud_light, 1.);
            clamp(&mut amb, 0.5);
            clamp(&mut nat_up, 0.5);
            clamp(&mut nat_down, 0.5);
            clamp(&mut art_up, 0.5);
            clamp(&mut art_down, 0.5);
            clamp(&mut int_up, 0.5);
            clamp(&mut int_down, 0.5);
        }
        let rgb = |p: &str| [v(&format!("{p}_r")), v(&format!("{p}_g")), v(&format!("{p}_b"))];
        Lighting {
            sun,
            moon,
            light_dir: dir.normalize(),
            light_col: dir_col,
            cloud_light,
            ambient: amb,
            natural_up: nat_up,
            natural_down: nat_down,
            artificial_up: art_up,
            artificial_down: art_down,
            interior_up: int_up,
            interior_down: int_down,
            hdr_intensity: if hdr { sky_hdr.max(1.) } else { 1. },
            sky_zenith: rgba("sky_zenith_col", "sky_zenith_col_inten"),
            sky_zenith_transition: rgba(
                "sky_zenith_transition_col",
                "sky_zenith_transition_col_inten",
            ),
            sky_zenith_blend: [
                v("sky_zenith_blend_start"),
                v("sky_zenith_transition_east_blend"),
                v("sky_zenith_transition_west_blend"),
                v("sky_zenith_transition_position"),
            ],
            sky_east: rgba("sky_azimuth_east_col", "sky_azimuth_east_col_inten"),
            sky_west: rgba("sky_azimuth_west_col", "sky_azimuth_west_col_inten"),
            sky_azimuth_transition: rgba(
                "sky_azimuth_transition_col",
                "sky_azimuth_transition_col_inten",
            ),
            sky_azimuth_position: v("sky_azimuth_transition_position"),
            sky_hdr,
            sun_col: rgb("sky_sun_col"),
            sun_disc_col: rgb("sky_sun_disc_col"),
            sun_disc_size: v("sky_sun_disc_size"),
            sun_hdr: v("sky_sun_hdr"),
            sun_influence: v("sky_sun_influence_radius"),
            sun_scatter: v("sky_sun_scatter_inten"),
            sun_mie: [
                v("sky_sun_miephase"),
                v("sky_sun_miescatter"),
                v("sky_sun_mie_intensity_mult"),
            ],
            moon_col: rgb("sky_moon_col"),
            moon_disc_size: v("sky_moon_disc_size"),
            moon_inten: v("sky_moon_iten"),
            stars: v("sky_stars_iten"),
            fog_start: v("fog_start"),
            fog_density: v("fog_near_col_a").max(0.),
            fog_col: rgb("fog_near_col"),
        }
    }
}

static EMPTY: Modifier = Modifier { name: String::new(), user_flags: 0, vars: Vec::new() };

/// A keyframed variable at sample `si`, blended with the next by `blend`.
#[inline]
fn blend_sample(vals: &[f32], si: usize, blend: f32) -> f32 {
    if vals.is_empty() {
        return 0.;
    }
    let i = si.min(vals.len() - 1);
    let n = if i + 1 < vals.len() { i + 1 } else { 0 };
    vals[i] * blend + vals[n] * (1. - blend)
}

/// 0 below `a`, 1 above `b`, smooth between.
fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// The inverse of the display's gamma, near enough sRGB's.
const DISPLAY_GAMMA: f32 = 1. / 2.2;

/// Gives a linear colour the hue it shows once encoded for the display, keeping its strongest
/// channel, by `amount` (0 leaves it as it is). Each channel relative to the strongest goes
/// through the display's curve, as a white surface lit by the colour would in the game.
fn display_hue(c: &mut [f32], amount: f32) {
    let m = c.iter().fold(0f32, |m, &x| m.max(x));
    if m <= 1e-6 || amount <= 0. {
        return;
    }
    for x in c {
        let t = (*x / m).max(0.);
        *x = m * (t + (t.powf(DISPLAY_GAMMA) - t) * amount);
    }
}

/// The lighting and sky for one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Lighting {
    pub sun: Vec3,
    pub moon: Vec3,
    /// Towards the light that casts: the sun by day, the moon by night, never below the horizon.
    pub light_dir: Vec3,
    pub light_col: [f32; 4],
    /// The directional light as the timecycle gives it, before its hue is matched to the game's
    /// on the world: the clouds are lit by it.
    pub cloud_light: [f32; 4],
    pub ambient: [f32; 4],
    pub natural_up: [f32; 4],
    pub natural_down: [f32; 4],
    pub artificial_up: [f32; 4],
    pub artificial_down: [f32; 4],
    /// The interior artificial ambient light from above and below, for surfaces inside
    /// interiors in place of `artificial_up` and `artificial_down`.
    pub interior_up: [f32; 4],
    pub interior_down: [f32; 4],
    pub hdr_intensity: f32,
    pub sky_zenith: [f32; 4],
    pub sky_zenith_transition: [f32; 4],
    /// Blend start, east blend, west blend, transition position.
    pub sky_zenith_blend: [f32; 4],
    pub sky_east: [f32; 4],
    pub sky_west: [f32; 4],
    pub sky_azimuth_transition: [f32; 4],
    pub sky_azimuth_position: f32,
    pub sky_hdr: f32,
    pub sun_col: [f32; 3],
    pub sun_disc_col: [f32; 3],
    pub sun_disc_size: f32,
    pub sun_hdr: f32,
    pub sun_influence: f32,
    pub sun_scatter: f32,
    /// Mie phase, scatter and intensity multiplier.
    pub sun_mie: [f32; 3],
    pub moon_col: [f32; 3],
    pub moon_disc_size: f32,
    pub moon_inten: f32,
    pub stars: f32,
    pub fog_start: f32,
    pub fog_density: f32,
    pub fog_col: [f32; 3],
}

impl Lighting {
    /// A plain daylight set for when the game's timecycle is unavailable.
    pub fn fallback() -> Self {
        Self {
            sun: Vec3::new(0.35, 0.25, 0.9).normalize(),
            moon: Vec3::new(-0.35, -0.25, -0.9).normalize(),
            light_dir: Vec3::new(0.35, 0.25, 0.9).normalize(),
            light_col: [1.0, 0.95, 0.85, 1.],
            cloud_light: [1.0, 0.95, 0.85, 1.],
            ambient: [0.1, 0.1, 0.1, 1.],
            natural_up: [0.25, 0.28, 0.32, 1.],
            natural_down: [0.15, 0.14, 0.12, 1.],
            interior_up: [0.3, 0.29, 0.27, 1.],
            interior_down: [0.4, 0.38, 0.35, 1.],
            hdr_intensity: 1.,
            sky_zenith: [0.25, 0.45, 0.8, 1.],
            sky_zenith_transition: [0.45, 0.6, 0.85, 1.],
            sky_east: [0.65, 0.75, 0.9, 1.],
            sky_west: [0.65, 0.75, 0.9, 1.],
            sky_azimuth_transition: [0.6, 0.7, 0.85, 1.],
            sky_hdr: 1.,
            sun_col: [1., 0.9, 0.7],
            sun_disc_col: [1., 0.95, 0.85],
            sun_disc_size: 1.,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tc() -> Timecycle {
        let hours = [0., 5., 6., 7., 10., 12., 16., 17., 18., 19., 20., 21., 22.];
        Timecycle {
            samples: hours.iter().map(|&h| Sample { hour: h, duration: 0. }).collect(),
            sun_roll: 122.,
            ..Default::default()
        }
    }

    #[test]
    fn samples_blend_between_keyframes() {
        let t = tc();
        assert_eq!(t.sample_at(12.0), (5, 1.0));
        let (i, b) = t.sample_at(14.0);
        assert_eq!(i, 5);
        assert!((b - 0.5).abs() < 1e-5);
        let (i, b) = t.sample_at(23.0);
        assert_eq!(i, 12);
        assert!((b - 0.5).abs() < 1e-5);
    }

    #[test]
    fn display_hue_softens_tints_and_keeps_the_strongest_channel() {
        let mut c = [4.0, 2.2, 1.0];
        display_hue(&mut c, 1.0);
        assert!((c[0] - 4.0).abs() < 1e-5);
        assert!((c[1] - 4.0 * 0.55f32.powf(DISPLAY_GAMMA)).abs() < 1e-5);
        assert!(c[2] > 1.0 && c[2] < c[1]);
        let mut n = [0.1, 0.2, 0.6];
        display_hue(&mut n, 0.0);
        assert_eq!(n, [0.1, 0.2, 0.6]);
    }

    fn with_room(t: &mut Timecycle) -> u32 {
        let mut vars = Vec::new();
        for k in ["r", "g", "b"] {
            vars.push(athanor_formats::timecycle::KeyVar {
                name: format!("light_artificial_int_down_col_{k}"),
                values: vec![0.1; 13],
            });
        }
        vars.push(athanor_formats::timecycle::KeyVar {
            name: "light_artificial_int_down_intensity".into(),
            values: vec![0.1; 13],
        });
        t.weathers.push(WeatherType {
            name: "CLEAR".into(),
            keyframes: Keyframes {
                cycle: "clear".into(),
                regions: vec![athanor_formats::timecycle::Region::new("GLOBAL", vars)],
            },
            ..Default::default()
        });
        let mods = athanor_formats::timecycle::parse_modifiers(
            r#"<timecycle_modifier_data version="1.0">
                <modifier name="int_Test" numMods="2" userFlags="0">
                    <LIGHT_ARTIFICIAL_INT_DOWN_COL_R>1.0 1.0</LIGHT_ARTIFICIAL_INT_DOWN_COL_R>
                    <light_artificial_int_down_intensity>2.0 2.0</light_artificial_int_down_intensity>
                </modifier>
            </timecycle_modifier_data>"#,
        )
        .unwrap();
        for m in mods {
            t.put_modifier(m, "test.xml");
        }
        athanor_crypto::hash::joaat_lower(b"int_test")
    }

    #[test]
    fn a_room_modifier_overrides_the_variables_it_sets() {
        let mut t = tc();
        let h = with_room(&mut t);
        assert!(t.modifier(h).is_some());
        let base = t.lighting(12., "CLEAR", "GLOBAL", true, 0);
        assert!((base.interior_down[0] - 0.01).abs() < 1e-5);
        let l = t.lighting(12., "CLEAR", "GLOBAL", true, h);
        // r from the modifier, g and b from the keyframes, all scaled by its intensity.
        assert!((l.interior_down[0] - 2.0).abs() < 1e-5);
        assert!((l.interior_down[1] - 0.2).abs() < 1e-5);
    }

    #[test]
    fn a_zone_blends_by_its_strength_and_edits_show() {
        let mut t = tc();
        let h = with_room(&mut t);
        let half = t.lighting_with(12., "CLEAR", "GLOBAL", true, &[(h, 0.5)]);
        // Intensity 0.1 -> 1.05, red 0.1 -> 0.55.
        assert!((half.interior_down[0] - 0.55 * 1.05).abs() < 1e-4);
        t.modifier_mut(h).unwrap().set("light_artificial_int_down_intensity", 0.1, 0.1);
        let l = t.lighting_with(12., "CLEAR", "GLOBAL", true, &[(h, 1.)]);
        assert!((l.interior_down[0] - 0.1).abs() < 1e-5);
        assert!(t.rename_modifier(h, "int_other"));
        assert!(t.modifier(h).is_none());
        assert!(t.add_weather("mine", "CLEAR"));
        assert_eq!(t.weathers[1].file, "w_mine.xml");
        assert!(!t.add_weather("MINE", "CLEAR"));
    }

    #[test]
    fn zone_strength_fades_over_its_range() {
        use athanor_formats::drawable::Aabb;
        let z = athanor_formats::map::TimeCycleModifier {
            name: 1,
            aabb: Aabb { min: [0.; 3], max: [10.; 3] },
            percentage: 80.,
            range: 10.,
            hours: [0, 0],
        };
        let s = |x: f32| crate::stream::zone_strength(&z, Vec3::new(x, 5., 5.), 12);
        assert_eq!(s(5.), Some(0.8));
        assert!((s(15.).unwrap() - 0.4).abs() < 1e-5);
        assert_eq!(s(25.), None);
        let night = athanor_formats::map::TimeCycleModifier { hours: [20, 4], ..z };
        assert!(crate::stream::zone_strength(&night, Vec3::new(5., 5., 5.), 12).is_none());
        assert!(crate::stream::zone_strength(&night, Vec3::new(5., 5., 5.), 2).is_some());
    }

    #[test]
    fn sun_is_up_at_noon_and_down_at_midnight() {
        let t = tc();
        assert!(t.sun_moon(13.0).0.z > 0.5);
        assert!(t.sun_moon(1.0).0.z < 0.0);
    }
}
