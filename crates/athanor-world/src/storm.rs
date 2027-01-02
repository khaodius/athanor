//! What a weather type makes fall and flash: how much rain, snow and lightning, as
//! `weather.xml` says, and the lightning itself, worked out from the clock alone.

use athanor_formats::timecycle::WeatherParams;

use crate::math::Vec3;

/// What a weather brings.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Storm {
    /// Rain and snow falling, 0 to 1.
    pub rain: f32,
    pub snow: f32,
    /// How often lightning strikes, 0 to 1.
    pub lightning: f32,
    /// Metres a second the rain and snow are blown along.
    pub wind: f32,
    /// Snow lying on the ground, 0 to 1.
    pub cover: f32,
}

impl Storm {
    /// A weather type's own values. Snow lies wherever it falls, and in the game's Christmas
    /// weather whatever the file says: its ground is white by script.
    pub fn of(p: &WeatherParams) -> Self {
        let v = |k: &str| p.value(k).unwrap_or(0.);
        let unit = |k: &str| v(k).clamp(0., 1.);
        let snow = unit("Snow");
        let christmas = p.name.eq_ignore_ascii_case("XMAS");
        Self {
            rain: unit("Rain"),
            snow,
            lightning: unit("Lightning"),
            wind: ((v("WindMin") + v("WindMax")) * 0.5).clamp(0., 12.),
            cover: if christmas { 1. } else { snow.sqrt() },
        }
    }

    /// Whether anything falls or lies.
    pub fn any(&self) -> bool {
        self.rain > 0. || self.snow > 0. || self.cover > 0. || self.lightning > 0.
    }

    /// The speed the rain falls at, in metres a second.
    pub fn rain_velocity(&self) -> Vec3 {
        Vec3::new(self.wind * 0.24, self.wind * 0.12, -10.)
    }

    /// The speed the snow falls at.
    pub fn snow_velocity(&self) -> Vec3 {
        Vec3::new(self.wind * 0.55, self.wind * 0.3, -1.3)
    }
}

/// One stroke of lightning, seen from wherever the camera is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Strike {
    /// The same for as long as it lasts, and different for every one.
    pub seed: u32,
    /// The way to it, and how far, in metres.
    pub heading: f32,
    pub distance: f32,
    /// How bright it is at this moment, 0 to 1.
    pub light: f32,
    /// Whether the bolt itself shows, or only the clouds light up.
    pub bolt: bool,
}

/// Seconds one chance for a strike lasts.
const SLOT: f64 = 5.;

fn mix(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^ x >> 16
}

/// A number from 0 to 1, the `k`th of `seed`'s.
pub fn random(seed: u32, k: u32) -> f32 {
    (mix(seed ^ k.wrapping_mul(0x9E37_79B9)) >> 8) as f32 / 16_777_216.
}

/// The lightning at `time` seconds, if any: `often` is a weather's [`Storm::lightning`].
pub fn strike(time: f64, often: f32) -> Option<Strike> {
    if often <= 0. || time < 0. {
        return None;
    }
    let slot = (time / SLOT).floor();
    let seed = mix(slot as u32 ^ 0xA53C_9E11);
    if random(seed, 0) > 0.25 + 0.55 * often {
        return None;
    }
    // A strike ends inside its slot.
    let age = (time - slot * SLOT) as f32 - random(seed, 1) * (SLOT as f32 - 1.);
    if !(0. ..0.9).contains(&age) {
        return None;
    }
    // A first stroke and up to two weaker ones along the same path, each fading.
    let strokes = 1 + (random(seed, 2) * 3.) as u32;
    let mut light = 0f32;
    let mut at = 0.;
    for k in 0..strokes.min(3) {
        if age >= at {
            light = light.max((1. - 0.25 * k as f32) * (-(age - at) * 9.).exp());
        }
        at += 0.13 + 0.14 * random(seed, 3 + k);
    }
    (light > 0.01).then(|| Strike {
        seed,
        heading: random(seed, 8) * std::f32::consts::TAU,
        distance: 500. + 2200. * random(seed, 9),
        light,
        bolt: random(seed, 10) < 0.65,
    })
}

/// A piece of a bolt: its ends and how thick and bright it is beside the trunk.
pub type Piece = (Vec3, Vec3, f32);

/// A bolt's path from the clouds at `top` to `foot`, with the branches it throws.
pub fn bolt(seed: u32, top: Vec3, foot: Vec3) -> Vec<Piece> {
    let mut out = Vec::with_capacity(160);
    let mut k = 16;
    let trunk = path(seed, &mut k, top, foot, 6, 0.16);
    out.extend(trunk.windows(2).map(|w| (w[0], w[1], 1.)));
    let fall = foot - top;
    for b in 0..4 {
        let from = trunk[8 + (random(seed, 100 + b) * 40.) as usize];
        let side = Vec3::new(random(seed, 110 + b) - 0.5, random(seed, 120 + b) - 0.5, 0.);
        let reach = 0.15 + 0.2 * random(seed, 130 + b);
        let to = from + fall * reach + side * (fall.length() * 0.45);
        // Thinner towards its end.
        let p = path(seed, &mut k, from, to, 4, 0.2);
        let n = p.len() as f32;
        out.extend(p.windows(2).enumerate().map(|(i, w)| (w[0], w[1], 0.5 * (1. - i as f32 / n))));
    }
    out
}

/// A line broken in half `times` over, each middle thrown aside by up to `rough` of its length.
fn path(seed: u32, k: &mut u32, a: Vec3, b: Vec3, times: u32, rough: f32) -> Vec<Vec3> {
    let mut p = vec![a, b];
    for _ in 0..times {
        let mut next = Vec::with_capacity(p.len() * 2);
        for w in p.windows(2) {
            let mut r = || {
                *k += 1;
                random(seed, *k) - 0.5
            };
            let l = (w[1] - w[0]).length() * rough;
            let aside = Vec3::new(r() * 2. * l, r() * 2. * l, r() * l);
            next.extend([w[0], (w[0] + w[1]) * 0.5 + aside]);
        }
        next.push(b);
        p = next;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weather(name: &str, values: &[(&str, f32)]) -> WeatherParams {
        let mut p = WeatherParams { name: name.into(), ..Default::default() };
        values.iter().for_each(|(k, v)| p.set_value(k, *v));
        p
    }

    #[test]
    fn weathers_bring_what_their_file_says() {
        let clear = Storm::of(&weather("CLEAR", &[("Sun", 1.), ("WindMax", 1.)]));
        assert!(!clear.any());
        let t = Storm::of(&weather("THUNDER", &[("Rain", 1.), ("Lightning", 1.)]));
        assert!(t.any() && t.rain == 1. && t.lightning == 1. && t.cover == 0.);
        assert_eq!(Storm::of(&weather("XMAS", &[])).cover, 1.);
    }

    #[test]
    fn lightning_strikes_now_and_then_and_only_in_a_storm() {
        let (mut lit, mut seeds) = (0, std::collections::HashSet::new());
        for i in 0..60_000 {
            let t = i as f64 * 0.01;
            assert!(strike(t, 0.).is_none());
            if let Some(s) = strike(t, 1.) {
                assert!((0. ..=1.).contains(&s.light) && s.distance >= 500.);
                seeds.insert(s.seed);
                lit += 1;
            }
        }
        // Ten minutes: a strike every seven seconds or so, dark most of the time.
        assert!((60..120).contains(&seeds.len()), "{}", seeds.len());
        assert!(lit < 60_000 / 8, "{lit}");
    }

    #[test]
    fn a_bolt_reaches_the_ground() {
        let (top, foot) = (Vec3::new(0., 0., 900.), Vec3::new(100., 50., 0.));
        let b = bolt(7, top, foot);
        assert_eq!(b[0].0, top);
        assert_eq!(b[63].1, foot);
        assert!(b.iter().all(|p| p.0.x.is_finite() && (p.0 - p.1).length() < 200.));
    }
}
