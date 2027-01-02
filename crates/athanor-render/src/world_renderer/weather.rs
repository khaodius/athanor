//! Rain, snow and lightning in the world view: how much of each the frame has, the map seen from
//! above that says what stands in the rain's way, and what is drawn in the air. How surfaces take
//! it is the shaders' (`shaders/storm.hlsl`), the same for the rasterizer and the ray tracer.

use athanor_settings::WeatherEffects;
use athanor_world::storm::{self, Piece, Storm};

use super::*;

/// How far around the camera the map is looked at from above, and that picture's size in texels.
pub(super) const SHELTER_RADIUS: f32 = 48.;
pub(super) const SHELTER_SIZE: u32 = 1024;
/// What is kept out of view around the camera while anything falls: a roof behind it still
/// shelters the ground ahead.
pub(super) const SHELTER_REACH: f32 = 60.;
/// The share of the way to a new weather covered in a second.
const TURN: f32 = 2.5;
/// Splashes at once in the heaviest rain, and the size of the square they fall in.
const SPLASHES: f32 = 2600.;
const SPLASH_BOX: f32 = 26.;

/// Drops in a box of this size around the camera: how many, half their width, their length and
/// how opaque they are. The near ones are fine, the far ones stand for many.
struct Layer {
    size: f32,
    count: f32,
    half_width: f32,
    length: f32,
    opacity: f32,
}

const fn layer(size: f32, count: f32, half_width: f32, length: f32, opacity: f32) -> Layer {
    Layer { size, count, half_width, length, opacity }
}

const RAIN: [Layer; 4] = [
    layer(9., 2600., 0.0012, 0.3, 0.5),
    layer(24., 9000., 0.0019, 0.55, 0.42),
    layer(56., 14000., 0.005, 1., 0.24),
    layer(90., 8000., 0.02, 2.2, 0.08),
];
const SNOW: [Layer; 4] = [
    layer(8., 3000., 0.007, 0., 0.9),
    layer(22., 12000., 0.013, 0., 0.9),
    layer(56., 24000., 0.026, 0., 0.8),
    layer(90., 16000., 0.055, 0., 0.5),
];

#[derive(Default)]
pub(super) struct Weather {
    /// What falls and lies at this moment, on its way to what the weather brings.
    now: Storm,
    wet: f32,
    /// Seconds of weather so far.
    time: f64,
    last: Option<std::time::Instant>,
    /// How far rain and snow have fallen.
    fallen: [[f64; 3]; 2],
    /// The lightning of this moment: its seed, the way to it, and its bolt's pieces.
    strike: Option<(u32, Vec3, Vec<Piece>)>,
    /// How bright the bolt is; 0 while only the clouds light up.
    bolt: f32,
    pub shelter: Option<ShadowMap>,
}

impl Weather {
    /// Whether what stands over the ground matters this frame.
    pub fn needs_shelter(&self) -> bool {
        self.now.rain > 0. || self.now.snow > 0. || self.wet > 0. || self.now.cover > 0.
    }

    /// Whether it is dark enough with rain or snow for vehicles to have their lamps on.
    pub fn dims(&self) -> bool {
        self.now.rain > 0.3 || self.now.snow > 0.3
    }

    /// Moves the weather on to this moment, and into the frame's constants.
    pub fn advance(
        &mut self,
        brings: Storm,
        fx: &WeatherEffects,
        still: bool,
        cam: &Camera,
        fc: &mut FrameConstants,
    ) {
        let now = std::time::Instant::now();
        let dt = self.last.replace(now).map_or(f32::MAX, |l| (now - l).as_secs_f32());
        self.step(brings, fx, still, dt, cam, fc);
    }

    /// [`Self::advance`] by `dt` seconds. `still`: the frames are averaged into one picture,
    /// which lightning would spoil.
    pub fn step(
        &mut self,
        brings: Storm,
        fx: &WeatherEffects,
        still: bool,
        dt: f32,
        cam: &Camera,
        fc: &mut FrameConstants,
    ) {
        let on = |b: bool, v: f32| if b && fx.on { v } else { 0. };
        let to = Storm {
            rain: on(true, brings.rain * fx.amount),
            snow: on(true, brings.snow * fx.amount),
            cover: on(fx.snow_cover, brings.cover),
            ..brings
        };
        let wet = on(fx.wet_ground && brings.rain > 0., 0.55 + 0.45 * brings.rain);
        // The first frame, and one after a long pause, starts where the weather is.
        let k = if dt > 1. { 1. } else { 1. - (-dt * TURN).exp() };
        let turn = |a: &mut f32, b: f32| {
            *a += (b - *a) * k;
            if (b - *a).abs() < 0.004 {
                *a = b;
            }
        };
        turn(&mut self.now.rain, to.rain);
        turn(&mut self.now.snow, to.snow);
        turn(&mut self.now.cover, to.cover);
        turn(&mut self.now.wind, to.wind);
        turn(&mut self.wet, wet);
        let dt = dt.min(0.1);
        self.time += dt as f64;
        let falls = [self.now.rain_velocity(), self.now.snow_velocity()];
        for (at, v) in self.fallen.iter_mut().zip(falls) {
            at.iter_mut().zip(v.to_array()).for_each(|(a, v)| *a += (v * dt) as f64);
        }

        let down = falls[0].normalize();
        fc.storm = [self.now.rain.min(1.), self.now.snow.min(1.), self.wet, self.now.cover];
        // An hour of it: a float counts hundredths of a second exactly for that long.
        fc.storm_flash = [0., 0., 0., (self.time % 3600.) as f32];
        fc.rain_dir = [down.x, down.y, down.z, 0.];
        if fc.fog[1] > 0. {
            fc.fog[1] += self.now.rain.min(1.) * 0.0004 + self.now.snow.min(1.) * 0.0007;
        }

        let often = on(fx.lightning && !still, brings.lightning);
        self.bolt = 0.;
        let Some(s) = storm::strike(self.time, often) else {
            self.strike = None;
            return;
        };
        if self.strike.as_ref().is_none_or(|k| k.0 != s.seed) {
            let (sin, cos) = s.heading.sin_cos();
            let p = cam.position;
            let foot = Vec3::new(p.x + cos * s.distance, p.y + sin * s.distance, 0.);
            let lean = Vec3::new(
                (storm::random(s.seed, 11) - 0.5) * 500.,
                (storm::random(s.seed, 12) - 0.5) * 500.,
                800. + p.z.max(0.),
            );
            let pieces = if s.bolt { storm::bolt(s.seed, foot + lean, foot) } else { Vec::new() };
            self.strike = Some((s.seed, foot + Vec3::new(0., 0., lean.z * 0.7), pieces));
        }
        let Some((_, at, _)) = &self.strike else { return };
        let to = (*at - cam.position).normalize();
        // As bright beside a stormy noon as beside midnight, when it is all there is.
        let sky = (fc.zenith[0] + fc.zenith[1] + fc.zenith[2]) / 3. * fc.sky[0];
        let near = 1. - 0.5 * ((s.distance - 500.) / 2200.);
        let light = s.light * near * (0.5 + 2.5 * sky.clamp(0., 4.));
        fc.storm_flash[..3].copy_from_slice(&[0.78 * light, 0.86 * light, light]);
        fc.bolt_dir = [to.x, to.y, to.z, 2.5];
        self.bolt = if s.bolt { s.light * (6. + 12. * sky.clamp(0., 4.)) } else { 0. };
    }

    /// Splashes on the ground, before the water's surface.
    ///
    /// # Safety
    /// `list` is open with the world's bindings set; the frame's constants name the map from
    /// above, which is readable.
    pub unsafe fn draw_splashes(
        &self,
        list: &ID3D12GraphicsCommandList,
        pass: &WorldPass,
        cam: &Camera,
    ) -> usize {
        let count = (SPLASHES * self.now.rain) as u32;
        if count == 0 || self.shelter.is_none() {
            return 0;
        }
        let mut dc = [0f32; DRAW_WORDS as usize];
        dc[0] = (cam.position.x / SPLASH_BOX).rem_euclid(1.);
        dc[1] = (cam.position.y / SPLASH_BOX).rem_euclid(1.);
        dc[3] = SPLASH_BOX;
        // SAFETY: per the caller.
        unsafe {
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.SetPipelineState(&pass.splash);
            list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, dc.as_ptr().cast(), 0);
            list.DrawInstanced(6, count, 0, 0);
        }
        1
    }

    /// Rain and snow in the air, over everything else in the scene.
    ///
    /// # Safety
    /// As [`Self::draw_splashes`].
    pub unsafe fn draw_fall(
        &self,
        list: &ID3D12GraphicsCommandList,
        pass: &WorldPass,
        cam: &Camera,
    ) -> usize {
        let p = cam.position.to_array();
        let mut draws = 0;
        for (kind, (much, layers)) in
            [(self.now.rain, &RAIN), (self.now.snow, &SNOW)].into_iter().enumerate()
        {
            for (i, l) in layers.iter().enumerate() {
                let count = (l.count * much) as u32;
                if count == 0 {
                    continue;
                }
                let mut dc = [0f32; DRAW_WORDS as usize];
                for a in 0..3 {
                    let moved = (self.fallen[kind][a] - p[a] as f64) / l.size as f64;
                    dc[a] = moved.rem_euclid(1.) as f32;
                }
                dc[3] = l.size;
                dc[4..8].copy_from_slice(&[l.half_width, l.length, l.opacity, kind as f32]);
                dc[8] = f32::from_bits((kind * 4 + i) as u32 * 20_011);
                // SAFETY: per the caller.
                unsafe {
                    if draws == 0 {
                        list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                        list.SetPipelineState(&pass.fall);
                    }
                    list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, dc.as_ptr().cast(), 0);
                    list.DrawInstanced(6, count, 0, 0);
                }
                draws += 1;
            }
        }
        draws
    }

    /// The lightning bolt's ribbons, turned to the camera; empty while none shows. `pixel` is
    /// the angle a pixel takes up.
    pub fn bolt_ribbons(&self, cam: &Camera, pixel: f32) -> Vec<LineVertex> {
        let Some((_, _, pieces)) = self.strike.as_ref().filter(|_| self.bolt > 0.) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(pieces.len() * 12);
        for &(a, b, weight) in pieces {
            let view = (a + b) * 0.5 - cam.position;
            let side = (b - a).cross(view);
            let far = view.length();
            if side.length() < 1e-3 || far < 1. {
                continue;
            }
            let side = side.normalize();
            // A hot core in a wide faint glow.
            for (width, least, light) in [(0.7, 0.8, 1.), (7., 5., 0.05)] {
                let w = side * (width * weight).max(far * pixel * least * weight.max(0.5));
                let c = gizmo::rgba(205, 220, 255, (light * weight * 255.) as u8);
                out.extend(
                    [a - w, a + w, b + w, a - w, b + w, b - w]
                        .map(|p| LineVertex { position: p.to_array(), colour: c }),
                );
            }
        }
        out
    }

    /// What [`Self::bolt_ribbons`] are to be multiplied by.
    pub fn bolt_light(&self) -> f32 {
        self.bolt
    }
}

#[cfg(test)]
mod tests {
    use athanor_formats::timecycle::{KeyVar, Keyframes, Region, WeatherParams};
    use athanor_world::timecycle::{Sample, WeatherType};

    use super::super::traced::tests::{Quad, hash, item, model, part, quad, texture};
    use super::*;
    use crate::rt::tests::{Bench, Canvas};

    const LOOK: u32 = 256;
    const ORIGIN: [f32; 3] = [300., -500., 20.];

    /// Assets over an empty game folder.
    fn assets() -> Assets {
        let dir = std::env::temp_dir().join(format!("athanor-storm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("GTA5.exe"), []).unwrap();
        let keys = athanor_crypto::Keys {
            aes: [0; 32],
            ng_keys: vec![[0; 17 * 4]; 101].into_boxed_slice().try_into().unwrap(),
            ng_tables: vec![[[0; 256]; 16]; 17].into_boxed_slice().try_into().unwrap(),
            lut: [0; 256],
            awc: None,
            source: athanor_crypto::KeySource::Executable,
        };
        let fs = athanor_game::GameFs::open(&dir, keys, false).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        Assets::new(fs.into(), athanor_game::WorldIndex::default().into())
    }

    /// A dull noon, or a dark night, under three weathers.
    fn timecycle() -> Timecycle {
        let hours = [0., 5., 6., 7., 10., 12., 16., 17., 18., 19., 20., 21., 22.];
        let mut vars = Vec::new();
        let mut var = |name: String, day: f32, night: f32| {
            let values = hours.map(|h| if (6. ..20.).contains(&h) { day } else { night }).to_vec();
            vars.push(KeyVar { name, values });
        };
        for (name, much, c, day, night) in [
            ("light_dir_col", "light_dir_mult", [1., 0.97, 0.92], 0.35, 0.02),
            (
                "light_directional_amb_col",
                "light_directional_amb_intensity",
                [0.8, 0.9, 1.],
                0.1,
                0.01,
            ),
            (
                "light_natural_amb_up_col",
                "light_natural_amb_up_intensity",
                [0.8, 0.9, 1.],
                0.4,
                0.03,
            ),
            (
                "light_natural_amb_down_col",
                "light_natural_amb_down_intensity",
                [0.9, 0.9, 1.],
                0.2,
                0.02,
            ),
            ("sky_zenith_col", "sky_zenith_col_inten", [0.3, 0.34, 0.4], 1., 0.05),
            (
                "sky_zenith_transition_col",
                "sky_zenith_transition_col_inten",
                [0.36, 0.4, 0.45],
                1.,
                0.05,
            ),
            ("sky_azimuth_east_col", "sky_azimuth_east_col_inten", [0.45, 0.48, 0.52], 1., 0.05),
            ("sky_azimuth_west_col", "sky_azimuth_west_col_inten", [0.45, 0.48, 0.52], 1., 0.05),
            (
                "sky_azimuth_transition_col",
                "sky_azimuth_transition_col_inten",
                [0.45, 0.48, 0.52],
                1.,
                0.05,
            ),
        ] {
            // The sky's are not multiplied by their strength here.
            let k = |m: f32| if much.starts_with("sky") { m } else { 1. };
            for (ch, v) in ["r", "g", "b"].iter().zip(c) {
                var(format!("{name}_{ch}"), v * k(day), v * k(night));
            }
            var(much.into(), day, night);
        }
        var("light_directional_amb_intensity_mult".into(), 1., 1.);
        var("light_natural_amb_up_intensity_mult".into(), 1., 1.);
        var("sky_hdr".into(), 1., 1.);
        var("sky_azimuth_transition_position".into(), 0.5, 0.5);
        let weather = |name: &str, values: &[(&str, f32)]| WeatherType {
            name: name.into(),
            params: WeatherParams {
                name: name.into(),
                values: values.iter().map(|&(k, v)| (k.into(), v)).collect(),
                texts: Vec::new(),
            },
            keyframes: Keyframes {
                cycle: name.to_lowercase(),
                regions: vec![Region::new("GLOBAL", vars.clone())],
            },
            ..Default::default()
        };
        let mut tc = Timecycle::default();
        tc.samples = hours.iter().map(|&hour| Sample { hour, duration: 0. }).collect();
        tc.sun_roll = 122.;
        tc.weathers = vec![
            weather("CLOUDS", &[]),
            weather("THUNDER", &[("Rain", 1.), ("Lightning", 1.), ("WindMax", 4.)]),
            weather("BLIZZARD", &[("Snow", 1.), ("WindMax", 6.)]),
        ];
        tc
    }

    /// A street with a canopy over half of it, a wall behind, a pool, and a red block.
    fn street(b: &mut Bench, solid: &mut Vec<bool>) -> ModelSlot {
        let speck = |c: [u8; 3], by: u32| {
            move |x: u32, y: u32| {
                let k = (x * 7 + y * 13 + x * y * 5) % 8 * by;
                [c[0] + k as u8, c[1] + k as u8, c[2] + k as u8, 255]
            }
        };
        let road = texture(b, solid, speck([82, 82, 86], 3));
        let wall = texture(b, solid, speck([150, 130, 110], 4));
        let red = texture(b, solid, speck([180, 40, 30], 2));
        let (up, front, left) = ([0, 0, 127], [0, -127, 0], [-127, 0, 0]);
        let mut quads: Vec<Quad> = Vec::new();
        for i in 0..144 {
            let (x, y) = ((i % 12) as f32 * 10. - 55., (i / 12) as f32 * 10. - 55.);
            quads.push(quad([x, y, 0.], [5., 0., 0.], [0., 5., 0.], up, part("road")));
        }
        let mut block = |c: [f32; 3], h: [f32; 3], t: &str| {
            let [x, y, z] = c;
            let p = || part(t);
            quads.push(quad([x, y, z + h[2]], [h[0], 0., 0.], [0., h[1], 0.], up, p()));
            quads.push(quad([x, y, z - h[2]], [h[0], 0., 0.], [0., -h[1], 0.], [0, 0, -127], p()));
            quads.push(quad([x, y - h[1], z], [h[0], 0., 0.], [0., 0., h[2]], front, p()));
            quads.push(quad([x - h[0], y, z], [0., -h[1], 0.], [0., 0., h[2]], left, p()));
            quads.push(quad([x + h[0], y, z], [0., h[1], 0.], [0., 0., h[2]], [127, 0, 0], p()));
        };
        block([0., 24., 5.], [30., 2., 5.], "wall");
        block([6., 8., 3.6], [4., 5., 0.15], "wall");
        block([2.3, 3.4, 1.7], [0.15, 0.15, 1.7], "wall");
        block([9.7, 3.4, 1.7], [0.15, 0.15, 1.7], "wall");
        block([-3., 6., 0.7], [1., 2., 0.7], "red");
        block([6., 8., 0.5], [1., 1., 0.5], "red");
        quads.push(quad(
            [-1.5, 1., 0.06],
            [1.2, 0., 0.],
            [0., 1.2, 0.],
            up,
            Part { water: Water::Surface, ripple: [1., 0.02, 1.], ..part("") },
        ));
        // Wound as the game's meshes are.
        quads.iter_mut().for_each(|q| q.u = q.u.map(|x| -x));
        let named = vec![(hash("road"), road), (hash("wall"), wall), (hash("red"), red)];
        model(b, named, &quads)
    }

    /// The street under each weather, by both renderers.
    #[test]
    fn storms_reach_the_picture() {
        let Some(mut b) = Bench::new() else {
            eprintln!("no ray tracing device: skipped");
            return;
        };
        let mut wr =
            WorldRenderer::new(&b.device, HDR_FORMAT, DXGI_FORMAT_D32_FLOAT, assets()).unwrap();
        wr.timecycle_rx = None;
        wr.timecycle = Some(std::sync::Arc::new(std::sync::RwLock::new(timecycle())));
        let cam = Camera {
            position: Vec3::new(ORIGIN[0], ORIGIN[1] - 6., ORIGIN[2] + 1.8),
            yaw: 0.,
            pitch: -0.05,
            ..Default::default()
        };
        std::mem::swap(&mut b.heap, &mut wr.heap);
        let mut solid = std::mem::take(&mut wr.solid_srv);
        let town = street(&mut b, &mut solid);
        wr.solid_srv = solid;
        std::mem::swap(&mut b.heap, &mut wr.heap);
        wr.models.insert(1, town);
        b.submit();
        let only = std::env::var("ATHANOR_TEST_SCENES").unwrap_or_default();
        let look: u32 =
            std::env::var("ATHANOR_TEST_SIZE").ok().and_then(|s| s.parse().ok()).unwrap_or(LOOK);
        let mut pictures: HashMap<&str, Vec<[f32; 4]>> = HashMap::default();
        for (name, weather, hour, renderer, strike) in [
            ("dry", "CLOUDS", 12., Renderer::Rasterized, false),
            ("rain", "THUNDER", 12., Renderer::Rasterized, false),
            ("flash", "THUNDER", 0., Renderer::Rasterized, true),
            ("snow", "BLIZZARD", 12., Renderer::Rasterized, false),
            ("traced-dry", "CLOUDS", 12., Renderer::PathTraced, false),
            ("traced-rain", "THUNDER", 12., Renderer::PathTraced, false),
            ("traced-flash", "THUNDER", 0., Renderer::PathTraced, true),
            ("traced-snow", "BLIZZARD", 12., Renderer::PathTraced, false),
        ] {
            if !only.is_empty() && !only.split(',').any(|o| o == name) {
                continue;
            }
            wr.env.weather = weather.into();
            wr.env.hour = hour;
            wr.env.renderer = renderer;
            wr.env.tracing.denoiser = Denoiser::BuiltIn;
            wr.env.weather_effects.lightning = strike;
            // Another weather's place is no place to start from.
            wr.weather.last = None;
            if strike {
                wr.weather.time = lit_moment();
            }
            let canvas = Canvas::sized(&b, look);
            let mut left = 12;
            while left > 0 {
                let mut it = item(1, ORIGIN, &cam);
                it.radius = 90.;
                wr.prepared = Some((cam, 1., vec![it], 0., wr.guard));
                if strike {
                    wr.weather.last = Some(std::time::Instant::now());
                }
                let to = Targets {
                    color: &canvas.target,
                    depth: &canvas.depth,
                    made: &[],
                    rtv: canvas.rtv,
                    dsv: canvas.dsv,
                    width: look,
                    height: look,
                };
                wr.record(&b.device, &b.list, &cam, 1., to).unwrap();
                b.submit();
                if renderer == Renderer::PathTraced && wr.rays.status.instances == 0 {
                    assert_eq!(wr.rays.status.tracing, None);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                left -= 1;
            }
            let p = canvas.read(&mut b, &format!("storm-{name}"));
            assert!(p.iter().flatten().all(|v| v.is_finite()), "{name}");
            pictures.insert(name, p);
        }
        if look != LOOK || !only.is_empty() {
            return;
        }
        // The mean brightness around a pixel, and how much it changes from one to the next
        // across the wall.
        let mean = |name: &str, x: u32, y: u32| {
            let p = &pictures[name];
            let of = |k: u32| p[((y + k / 9 - 4) * LOOK + x + k % 9 - 4) as usize];
            (0..81).map(|k| of(k)[..3].iter().sum::<f32>()).sum::<f32>() / 243.
        };
        let streaks = |name: &str| {
            let p = &pictures[name];
            let row = |y: u32| &p[(y * LOOK) as usize..][..140];
            (55..110)
                .flat_map(|y| row(y).windows(2).map(|w| (w[0][1] - w[1][1]).abs()))
                .sum::<f32>()
        };
        for by in ["", "traced-"] {
            let n = |s: &str| format!("{by}{s}");
            let open = |s: &str| mean(&n(s), 160, 224);
            let roofed = |s: &str| mean(&n(s), 226, 150);
            let values = ["dry", "rain", "snow"].map(|s| (open(s), roofed(s), streaks(&n(s))));
            eprintln!("{by} {values:?} sky {}", mean(&n("flash"), 110, 20));
            let [dry, rain, snow] = values;
            assert!((rain.0 - dry.0).abs() > 0.04 * dry.0, "the ground takes the rain");
            assert!(snow.0 > 1.25 * dry.0, "the ground is white");
            for w in [rain, snow] {
                assert!((w.1 - dry.1).abs() < 0.2 * dry.1, "the roof keeps the floor dry");
                assert!(w.2 > 1.5 * dry.2, "something falls");
            }
        }
    }

    /// A moment a bolt is at its brightest north of the camera.
    fn lit_moment() -> f64 {
        (0..200_000)
            .map(|k| k as f64 * 0.02)
            .find(|&t| {
                storm::strike(t, 1.).is_some_and(|s| {
                    let north = (s.heading.sin() > 0.9) && s.distance > 900.;
                    s.bolt && north && s.light > 0.8
                })
            })
            .unwrap()
    }
}
