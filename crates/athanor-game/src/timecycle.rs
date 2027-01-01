//! The game's timecycle files, found as CodeWalker finds them: `time.xml`, `weather.xml` and
//! each weather's keyframes (newest copy of each, the update's over the base game's), and the
//! modifiers of `timecycle_mods_1.xml` to `_4.xml` followed by every DLC pack's
//! `timecycle_mods_*.xml`, a later file winning a name.

use athanor_formats::timecycle::{Keyframes, Modifier, WeatherFile, parse_modifiers};

use crate::{FileKind, GameFs};

/// One modifier and the file it came from.
#[derive(Debug, Clone)]
pub struct SourcedModifier {
    pub source: String,
    pub modifier: Modifier,
}

/// Everything the timecycle reads, as files.
#[derive(Debug, Clone, Default)]
pub struct TimecycleFiles {
    pub time_xml: Option<String>,
    pub weather: Option<WeatherFile>,
    /// Keyframes by file name (`w_clear.xml`), in `weather.xml` order.
    pub keyframes: Vec<(String, Keyframes)>,
    /// Modifiers in load order, each name once (the last file's copy).
    pub modifiers: Vec<SourcedModifier>,
    /// Files that did not parse, and why.
    pub errors: Vec<(String, String)>,
}

pub fn read_text(fs: &GameFs, name: &str) -> Option<String> {
    let f = fs.find_name(name)?;
    let data = fs.read(f)?;
    Some(String::from_utf8_lossy(&data).into_owned())
}

/// The modifier files, in the order the game loads them.
pub fn modifier_files(fs: &GameFs) -> Vec<String> {
    let mut out: Vec<String> = (1..=4).map(|k| format!("timecycle_mods_{k}.xml")).collect();
    let mut dlc: Vec<String> = fs
        .files_of(FileKind::Xml)
        .map(|(_, f)| fs.name(f).to_ascii_lowercase())
        .filter(|n| n.starts_with("timecycle_mods_") && !out.contains(n))
        .collect();
    dlc.sort();
    dlc.dedup();
    out.extend(dlc);
    out
}

impl TimecycleFiles {
    pub fn load(fs: &GameFs) -> Self {
        use rayon::prelude::*;
        let mut out = Self { time_xml: read_text(fs, "time.xml"), ..Default::default() };
        if let Some(text) = read_text(fs, "weather.xml") {
            match WeatherFile::parse(&text) {
                Ok(w) => out.weather = Some(w),
                Err(e) => out.errors.push(("weather.xml".into(), e.to_string())),
            }
        }
        let files: Vec<String> = out
            .weather
            .as_ref()
            .map(|w| w.types().iter().map(|t| t.timecycle_file().to_ascii_lowercase()).collect())
            .unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        let files: Vec<String> =
            files.into_iter().filter(|f| !f.is_empty() && seen.insert(f.clone())).collect();
        let read: Vec<_> = files
            .into_par_iter()
            .filter_map(|f| {
                let text = read_text(fs, &f)?;
                Some(match Keyframes::parse(&text) {
                    Ok(k) => Ok((f, k)),
                    Err(e) => Err((f, e.to_string())),
                })
            })
            .collect();
        for r in read {
            match r {
                Ok(k) => out.keyframes.push(k),
                Err(e) => out.errors.push(e),
            }
        }
        let mut index = std::collections::HashMap::new();
        for file in modifier_files(fs) {
            let Some(text) = read_text(fs, &file) else { continue };
            match parse_modifiers(&text) {
                Ok(mods) => {
                    for m in mods {
                        let s = SourcedModifier { source: file.clone(), modifier: m };
                        match index.get(&s.modifier.hash()) {
                            Some(&i) => out.modifiers[i] = s,
                            None => {
                                index.insert(s.modifier.hash(), out.modifiers.len());
                                out.modifiers.push(s);
                            }
                        }
                    }
                }
                Err(e) => out.errors.push((file, e.to_string())),
            }
        }
        out
    }

    pub fn keyframes(&self, file: &str) -> Option<&Keyframes> {
        self.keyframes.iter().find(|(f, _)| f.eq_ignore_ascii_case(file)).map(|(_, k)| k)
    }
}
