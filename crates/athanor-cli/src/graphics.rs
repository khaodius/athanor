//! `ath graphics`: the world view's renderer, path tracer, DLSS, frame generation, weather
//! effects and traffic,
//! shown and set in the settings file.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use athanor_settings::{
    Dlss, DlssMode, DlssModel, FrameGen, Paths, Renderer, Settings, Tracing, TracingPreset, World,
};
use clap::Args;
use serde::Serialize;
use serde::de::DeserializeOwned;
use toml::{Table, Value};

#[derive(Debug, Args, Default)]
pub struct GraphicsArgs {
    /// How the world is drawn: rasterized or path-traced.
    #[arg(long, value_parser = parse::<Renderer>, value_name = "RENDERER")]
    pub renderer: Option<Renderer>,
    /// Ray tracing settings to start from: performance, balanced, quality or reference.
    #[arg(long, value_parser = parse::<TracingPreset>, value_name = "PRESET")]
    pub preset: Option<TracingPreset>,
    /// DLSS: off, dlaa, quality, balanced, performance or ultra-performance.
    #[arg(long, value_parser = parse::<DlssMode>, value_name = "MODE")]
    pub dlss: Option<DlssMode>,
    /// The DLSS model: auto, j, k, l or m.
    #[arg(long, value_parser = parse::<DlssModel>, value_name = "MODEL")]
    pub model: Option<DlssModel>,
    /// Frames shown for each one drawn: off, x2, x3 or x4.
    #[arg(long, value_parser = parse::<FrameGen>, value_name = "FRAMES")]
    pub frame_gen: Option<FrameGen>,
    /// Vehicles driving the world view's roads: on or off.
    #[arg(long, value_parser = clap::builder::BoolishValueParser::new(), value_name = "ON|OFF")]
    pub traffic: Option<bool>,
    /// How much traffic: 1 is the usual, 0.1 to 4.
    #[arg(long, value_name = "SHARE")]
    pub traffic_density: Option<f32>,
    /// One weather effect, by the name this command prints: rain and snow (on=off), how much of
    /// them (amount=1.5), wet_ground, snow_cover, lightning. Repeatable.
    #[arg(long, value_name = "NAME=VALUE")]
    pub weather: Vec<String>,
    /// One ray tracing setting, by the name this command prints: bounces=4. Repeatable.
    #[arg(short, long, value_name = "NAME=VALUE")]
    pub set: Vec<String>,
    /// Everything back to how it ships.
    #[arg(long)]
    pub reset: bool,
    /// Another settings file.
    #[arg(long, value_name = "FILE")]
    pub settings: Option<PathBuf>,
    /// Print as JSON.
    #[arg(long)]
    pub json: bool,
}

/// A choice by the name the settings file has for it.
fn parse<T: DeserializeOwned>(s: &str) -> Result<T, String> {
    Value::String(s.to_ascii_lowercase()).try_into().map_err(|e| e.to_string().trim().to_owned())
}

/// The table these settings are in the file.
fn table(v: &impl Serialize) -> Result<Table> {
    Table::try_from(v).context("the settings do not serialize")
}

fn set_one(t: &mut Table, what: &str, arg: &str) -> Result<()> {
    let (name, text) =
        arg.split_once('=').ok_or_else(|| anyhow!("{arg}: write it as NAME=VALUE"))?;
    let (name, text) = (name.trim().replace('-', "_"), text.trim());
    let Some(v) = t.get_mut(&name) else {
        let names: Vec<_> = t.keys().map(String::as_str).collect();
        bail!("there is no {what} {name}; there are {}", names.join(", "));
    };
    let bad = || anyhow!("{name} cannot be {text}");
    *v = match v {
        Value::Integer(_) => Value::Integer(text.parse().map_err(|_| bad())?),
        Value::Float(_) => {
            Value::Float(text.parse().ok().filter(|x: &f64| x.is_finite()).ok_or_else(bad)?)
        }
        Value::Boolean(_) => Value::Boolean(match text {
            "true" | "on" | "yes" | "1" => true,
            "false" | "off" | "no" | "0" => false,
            _ => return Err(bad()),
        }),
        _ => Value::String(text.to_ascii_lowercase()),
    };
    Ok(())
}

/// Applies the arguments; whether they ask for anything to change.
fn change(w: &mut World, a: &GraphicsArgs) -> Result<bool> {
    if a.reset {
        (w.renderer, w.tracing, w.dlss) = Default::default();
        let d = World::default();
        (w.traffic, w.traffic_density) = (d.traffic, d.traffic_density);
        w.weather_effects = d.weather_effects;
    }
    if let Some(p) = a.preset {
        w.tracing = Tracing::preset(p);
    }
    if !a.set.is_empty() {
        let mut t = table(&w.tracing)?;
        for s in &a.set {
            set_one(&mut t, "ray tracing setting", s)?;
        }
        w.tracing = Value::Table(t).try_into().map_err(|e: toml::de::Error| anyhow!("{e}"))?;
        w.tracing.sanitize();
    }
    if !a.weather.is_empty() {
        let mut t = table(&w.weather_effects)?;
        for s in &a.weather {
            set_one(&mut t, "weather effect", s)?;
        }
        w.weather_effects =
            Value::Table(t).try_into().map_err(|e: toml::de::Error| anyhow!("{e}"))?;
        w.weather_effects.sanitize();
    }
    w.renderer = a.renderer.unwrap_or(w.renderer);
    w.traffic = a.traffic.unwrap_or(w.traffic);
    if let Some(d) = a.traffic_density {
        if !(0.1..=4.).contains(&d) {
            bail!("the traffic is from 0.1 to 4 times the usual, not {d}");
        }
        w.traffic_density = d;
    }
    w.dlss = Dlss {
        mode: a.dlss.unwrap_or(w.dlss.mode),
        model: a.model.unwrap_or(w.dlss.model),
        frame_gen: a.frame_gen.unwrap_or(w.dlss.frame_gen),
    };
    Ok(a.reset
        || a.preset.is_some()
        || !a.set.is_empty()
        || !a.weather.is_empty()
        || a.renderer.is_some()
        || a.dlss.is_some()
        || a.model.is_some()
        || a.frame_gen.is_some()
        || a.traffic.is_some()
        || a.traffic_density.is_some())
}

/// A value as the settings file writes it, an `f32` without the digits it never had.
fn shown(v: &Value) -> String {
    match v {
        Value::Float(x) => (*x as f32).to_string(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

pub fn run(a: &GraphicsArgs, quiet: bool) -> Result<()> {
    let file = match &a.settings {
        Some(f) => f.clone(),
        None => Paths::detect().context("no folder for settings: name a file")?.settings_file(),
    };
    let mut s = Settings::load(&file)?;
    if change(&mut s.world, a)? {
        s.save(&file)?;
        if !quiet {
            eprintln!("Saved to {}. An open Athanor keeps its own: restart it.", file.display());
        }
    }
    let w = &s.world;
    let mut top = Table::new();
    top.insert("renderer".into(), Value::try_from(w.renderer)?);
    let preset = match w.tracing.matches() {
        Some(p) => Value::try_from(p)?,
        None => Value::String("custom".into()),
    };
    top.insert("preset".into(), preset);
    top.insert("traffic".into(), Value::Boolean(w.traffic));
    top.insert("traffic_density".into(), Value::Float(w.traffic_density.into()));
    let parts = [
        ("", top),
        ("dlss", table(&w.dlss)?),
        ("weather", table(&w.weather_effects)?),
        ("tracing", table(&w.tracing)?),
    ];
    if a.json {
        let one = |t: &Table| -> Vec<String> {
            t.iter()
                .map(|(k, v)| match v {
                    Value::String(s) => format!("\"{k}\":\"{s}\""),
                    v => format!("\"{k}\":{}", shown(v)),
                })
                .collect()
        };
        let [(_, top), (_, dlss), (_, weather), (_, tracing)] = &parts;
        println!(
            "{{{},\"dlss\":{{{}}},\"weather\":{{{}}},\"tracing\":{{{}}}}}",
            one(top).join(","),
            one(dlss).join(","),
            one(weather).join(","),
            one(tracing).join(",")
        );
        return Ok(());
    }
    for (name, t) in &parts {
        if !name.is_empty() {
            println!("\n{name}");
        }
        for (k, v) in t {
            println!("{k:<20} {}", shown(v));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use athanor_settings::WeatherEffects;

    use super::*;

    #[test]
    fn sets_what_is_asked_and_nothing_else() {
        let mut w = World::default();
        assert!(!change(&mut w, &GraphicsArgs::default()).unwrap());
        assert_eq!(w, World::default());
        let a = GraphicsArgs {
            renderer: Some(parse("path-traced").unwrap()),
            preset: Some(parse("Quality").unwrap()),
            dlss: Some(parse("ultra-performance").unwrap()),
            frame_gen: Some(parse("x4").unwrap()),
            traffic: Some(true),
            traffic_density: Some(2.),
            weather: vec!["amount=9".into(), "wet-ground=off".into()],
            set: vec!["bounces=99".into(), "sun-size=2".into(), "grass=off".into()],
            ..Default::default()
        };
        assert!(change(&mut w, &a).unwrap());
        assert_eq!((w.renderer, w.dlss.mode), (Renderer::PathTraced, DlssMode::UltraPerformance));
        assert_eq!((w.traffic, w.traffic_density), (true, 2.));
        let rain = WeatherEffects { amount: 2., wet_ground: false, ..Default::default() };
        assert_eq!(w.weather_effects, rain);
        assert_eq!((w.dlss.frame_gen, w.dlss.model), (FrameGen::X4, DlssModel::Auto));
        let want = Tracing {
            bounces: 8,
            sun_size: 2.,
            grass: false,
            ..Tracing::preset(TracingPreset::Quality)
        };
        assert_eq!(w.tracing, want);
        for bad in ["bounces", "bounces=lots", "sky=nan", "speed=1", "denoiser=magic"] {
            let a = GraphicsArgs { set: vec![bad.into()], ..Default::default() };
            assert!(change(&mut w, &a).is_err(), "{bad}");
        }
        let a = GraphicsArgs { weather: vec!["hail=1".into()], ..Default::default() };
        assert!(change(&mut w, &a).is_err());
        let a = GraphicsArgs { traffic_density: Some(f32::NAN), ..Default::default() };
        assert!(change(&mut w, &a).is_err());
        assert_eq!(w.tracing, want);
        assert!(parse::<DlssMode>("fast").is_err());
        change(&mut w, &GraphicsArgs { reset: true, ..Default::default() }).unwrap();
        assert_eq!(w, World::default());
    }
}
