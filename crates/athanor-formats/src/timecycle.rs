//! The game's timecycle data files, read and written: modifiers (`timecycle_mods_*.xml`,
//! `timecycle_modifier_data`), weather keyframes (`w_*.xml`, `timecycle_keyframe_data`) and the
//! weather types of `weather.xml`.
//!
//! A modifier names variables and two values each, as CodeWalker reads them; the first is the
//! one the frame takes. A weather's keyframes give, per region (`GLOBAL`, `URBAN`), one value per
//! time sample of `time.xml` for every lighting, sky, fog and post-processing variable.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::xml::{self, Node, XmlError};

/// Shortest text that reads back to the same number, with no `-0`.
pub fn fmt_f32(v: f32) -> String {
    if v == 0.0 || !v.is_finite() { "0".into() } else { format!("{v}") }
}

fn parse_floats(s: &str) -> Vec<f32> {
    s.split_ascii_whitespace().map(|x| x.parse().unwrap_or(0.)).collect()
}

/// One variable of a modifier.
#[derive(Debug, Clone, PartialEq)]
pub struct ModVar {
    pub name: String,
    pub value1: f32,
    pub value2: f32,
}

/// A timecycle modifier: a set of variables that override the weather's keyframes where it
/// applies (an interior room, a map's modifier box, or a script).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Modifier {
    pub name: String,
    pub user_flags: i32,
    pub vars: Vec<ModVar>,
}

impl Modifier {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), ..Default::default() }
    }

    /// The name's hash, as rooms and modifier boxes name it.
    pub fn hash(&self) -> u32 {
        athanor_crypto::hash::joaat_lower(self.name.as_bytes())
    }

    pub fn get(&self, var: &str) -> Option<&ModVar> {
        self.vars.iter().find(|v| v.name.eq_ignore_ascii_case(var))
    }

    /// Sets a variable, adding it when missing.
    pub fn set(&mut self, var: &str, value1: f32, value2: f32) {
        match self.vars.iter_mut().find(|v| v.name.eq_ignore_ascii_case(var)) {
            Some(v) => (v.value1, v.value2) = (value1, value2),
            None => self.vars.push(ModVar { name: var.to_string(), value1, value2 }),
        }
    }

    pub fn remove(&mut self, var: &str) -> bool {
        let n = self.vars.len();
        self.vars.retain(|v| !v.name.eq_ignore_ascii_case(var));
        self.vars.len() != n
    }

    fn from_node(n: &Node) -> Option<Self> {
        let name = n.attr("name")?.to_string();
        let user_flags = n.attr("userFlags").and_then(|f| f.trim().parse().ok()).unwrap_or(0);
        let vars = n
            .children
            .iter()
            .map(|v| {
                let vals = parse_floats(&v.text);
                let a = vals.first().copied().unwrap_or(0.);
                ModVar {
                    name: v.name.clone(),
                    value1: a,
                    value2: vals.get(1).copied().unwrap_or(a),
                }
            })
            .collect();
        Some(Self { name, user_flags, vars })
    }

    fn to_node(&self) -> Node {
        let mut n = Node::new("modifier")
            .with_attr("name", &self.name)
            .with_attr("numMods", self.vars.len().to_string())
            .with_attr("userFlags", self.user_flags.to_string());
        n.children = self
            .vars
            .iter()
            .map(|v| {
                Node::new(&v.name).with_text(format!("{} {}", fmt_f32(v.value1), fmt_f32(v.value2)))
            })
            .collect();
        n
    }
}

/// The modifiers of one `timecycle_modifier_data` document, in its order.
pub fn parse_modifiers(text: &str) -> Result<Vec<Modifier>, XmlError> {
    let doc = xml::parse(text)?;
    Ok(doc.children_named("modifier").filter_map(Modifier::from_node).collect())
}

/// A `timecycle_modifier_data` document holding `mods`, as the game and FiveM's
/// `TIMECYCLEMOD_FILE` read it.
pub fn write_modifiers<'a>(mods: impl IntoIterator<Item = &'a Modifier>) -> String {
    let mut root = Node::new("timecycle_modifier_data").with_attr("version", "1.000000");
    root.children = mods.into_iter().map(Modifier::to_node).collect();
    root.to_document()
}

/// One keyframed variable: a value per time sample.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyVar {
    pub name: String,
    pub values: Vec<f32>,
}

/// A region's keyframes, with a name index for lookups each frame.
#[derive(Debug, Clone, Default)]
pub struct Region {
    pub name: String,
    vars: Vec<KeyVar>,
    index: HashMap<String, u32>,
}

impl Region {
    pub fn new(name: impl Into<String>, vars: Vec<KeyVar>) -> Self {
        let mut r = Self { name: name.into(), vars, index: HashMap::new() };
        r.reindex();
        r
    }

    fn reindex(&mut self) {
        self.index = self
            .vars
            .iter()
            .enumerate()
            .map(|(i, v)| (v.name.to_ascii_lowercase(), i as u32))
            .collect();
    }

    pub fn vars(&self) -> &[KeyVar] {
        &self.vars
    }

    /// A variable's values, by name (any case).
    pub fn get(&self, name: &str) -> Option<&[f32]> {
        let i = match self.index.get(name) {
            Some(&i) => i,
            None => *self.index.get(&name.to_ascii_lowercase())?,
        };
        Some(&self.vars[i as usize].values)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Vec<f32>> {
        let i = *self.index.get(&name.to_ascii_lowercase())?;
        Some(&mut self.vars[i as usize].values)
    }

    /// Sets a variable's values, adding it when missing.
    pub fn set(&mut self, name: &str, values: Vec<f32>) {
        match self.get_mut(name) {
            Some(v) => *v = values,
            None => {
                self.index.insert(name.to_ascii_lowercase(), self.vars.len() as u32);
                self.vars.push(KeyVar { name: name.to_string(), values });
            }
        }
    }
}

impl PartialEq for Region {
    fn eq(&self, o: &Self) -> bool {
        self.name == o.name && self.vars == o.vars
    }
}

/// One weather's keyframe file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Keyframes {
    /// The `cycle` element's name, the weather's in lower case.
    pub cycle: String,
    pub regions: Vec<Region>,
}

impl Keyframes {
    /// The region of this name, or the first.
    pub fn region(&self, name: &str) -> Option<&Region> {
        self.regions.iter().find(|r| r.name.eq_ignore_ascii_case(name)).or(self.regions.first())
    }

    pub fn region_mut(&mut self, name: &str) -> Option<&mut Region> {
        let i = self.regions.iter().position(|r| r.name.eq_ignore_ascii_case(name)).unwrap_or(0);
        self.regions.get_mut(i)
    }

    /// Reads a `timecycle_keyframe_data` document. The last cycle wins, as in CodeWalker.
    pub fn parse(text: &str) -> Result<Self, XmlError> {
        let doc = xml::parse(text)?;
        let Some(cycle) = doc.children.last() else { return Ok(Self::default()) };
        let regions = cycle
            .children
            .iter()
            .map(|r| {
                let vars = r
                    .children
                    .iter()
                    .map(|v| KeyVar { name: v.name.clone(), values: parse_floats(&v.text) })
                    .collect();
                Region::new(r.attr("name").unwrap_or("GLOBAL"), vars)
            })
            .collect();
        Ok(Self { cycle: cycle.attr("name").unwrap_or("").to_string(), regions })
    }

    pub fn write(&self) -> String {
        let mut out = String::with_capacity(self.regions.len() * 64 * 1024);
        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n");
        out.push_str("<timecycle_keyframe_data version=\"1.000000\">\r\n");
        let _ =
            write!(out, "\t<cycle name=\"{}\" regions=\"{}\">\r\n", self.cycle, self.regions.len());
        for r in &self.regions {
            let _ = write!(out, "\t\t<region name=\"{}\">\r\n", r.name);
            for v in &r.vars {
                let _ = write!(out, "\t\t\t<{}>", v.name);
                for (i, x) in v.values.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    out.push_str(&fmt_f32(*x));
                }
                let _ = write!(out, "</{}>\r\n", v.name);
            }
            out.push_str("\t\t</region>\r\n");
        }
        out.push_str("\t</cycle>\r\n</timecycle_keyframe_data>\r\n");
        out
    }
}

/// A weather type's entry in `weather.xml`: its numbers (`<Sun value="..."/>` and the like) and
/// names (`<TimeCycleFilename>` and the like), in the file's order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WeatherParams {
    pub name: String,
    pub values: Vec<(String, f32)>,
    pub texts: Vec<(String, String)>,
}

impl WeatherParams {
    pub fn value(&self, k: &str) -> Option<f32> {
        self.values.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| *v)
    }

    pub fn text(&self, k: &str) -> Option<&str> {
        self.texts.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
    }

    pub fn set_value(&mut self, k: &str, v: f32) {
        match self.values.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(k)) {
            Some((_, x)) => *x = v,
            None => self.values.push((k.to_string(), v)),
        }
    }

    pub fn set_text(&mut self, k: &str, v: impl Into<String>) {
        let v = v.into();
        match self.texts.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(k)) {
            Some((_, x)) => *x = v,
            None => self.texts.push((k.to_string(), v)),
        }
    }

    /// The keyframe file's name, without its `common:/data/...` folder.
    pub fn timecycle_file(&self) -> &str {
        let p = self.text("TimeCycleFilename").unwrap_or("");
        p.rsplit(['/', '\\']).next().unwrap_or(p)
    }

    fn from_node(n: &Node) -> Option<Self> {
        let name = n.child_text("Name")?.to_string();
        let mut p = Self { name, ..Default::default() };
        for c in &n.children {
            if c.name.eq_ignore_ascii_case("Name") {
                continue;
            }
            if let Some(v) = c.attr("value") {
                p.values.push((c.name.clone(), v.trim().parse().unwrap_or(0.)));
            } else if c.children.is_empty() {
                p.texts.push((c.name.clone(), c.text.trim().to_string()));
            }
        }
        Some(p)
    }

    /// Writes these values over an `Item` element, keeping what they do not name.
    fn apply_to(&self, n: &mut Node) {
        n.child_or_add("Name").text = self.name.clone();
        for (k, v) in &self.values {
            n.child_or_add(k).set_attr("value", fmt_f32(*v));
        }
        for (k, v) in &self.texts {
            n.child_or_add(k).text = v.clone();
        }
    }
}

/// `weather.xml`, kept whole so that writing it back changes only what was edited.
#[derive(Debug, Clone, PartialEq)]
pub struct WeatherFile {
    pub doc: Node,
}

impl WeatherFile {
    pub fn parse(text: &str) -> Result<Self, XmlError> {
        Ok(Self { doc: xml::parse(text)? })
    }

    pub fn types(&self) -> Vec<WeatherParams> {
        self.doc
            .child("WeatherTypes")
            .map(|t| t.children_named("Item").filter_map(WeatherParams::from_node).collect())
            .unwrap_or_default()
    }

    /// Replaces the weather type of the same name, or adds it after the others, starting from
    /// a copy of the first type so that it has every field the game expects.
    pub fn set_type(&mut self, p: &WeatherParams) {
        let types = self.doc.child_or_add("WeatherTypes");
        let found = types.children.iter_mut().find(|i| {
            i.name.eq_ignore_ascii_case("Item")
                && i.child_text("Name").is_some_and(|n| n.eq_ignore_ascii_case(&p.name))
        });
        match found {
            Some(item) => p.apply_to(item),
            None => {
                let mut item = types
                    .children_named("Item")
                    .next()
                    .cloned()
                    .unwrap_or_else(|| Node::new("Item").with_attr("type", "CWeatherType"));
                p.apply_to(&mut item);
                types.children.push(item);
            }
        }
    }

    pub fn write(&self) -> String {
        self.doc.to_document()
    }
}

/// Every variable name the keyframes hold, for picking one to add to a modifier.
pub fn variable_names<'a>(kf: impl IntoIterator<Item = &'a Keyframes>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for k in kf {
        for r in &k.regions {
            for v in r.vars() {
                if seen.insert(v.name.to_ascii_lowercase()) {
                    out.push(v.name.clone());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<timecycle_modifier_data version="1.000000">
	<modifier name="int_Test" numMods="2" userFlags="0">
		<light_artificial_int_down_col_r>1.000 0.500</light_artificial_int_down_col_r>
		<postfx_desaturation>0.2 0.2</postfx_desaturation>
	</modifier>
	<modifier name="other" numMods="0" userFlags="3"/>
</timecycle_modifier_data>"#;

    #[test]
    fn modifiers_round_trip() {
        let m = parse_modifiers(MODS).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].vars[0].value2, 0.5);
        assert_eq!(m[1].user_flags, 3);
        assert_eq!(m[0].hash(), athanor_crypto::hash::joaat_lower(b"int_test"));
        let again = parse_modifiers(&write_modifiers(&m)).unwrap();
        assert_eq!(again, m);
    }

    #[test]
    fn modifier_vars_edit() {
        let mut m = Modifier::new("x");
        m.set("postfx_bright_pass_thresh", 1., 2.);
        m.set("POSTFX_BRIGHT_PASS_THRESH", 3., 3.);
        assert_eq!(m.vars.len(), 1);
        assert_eq!(m.get("postfx_bright_pass_thresh").unwrap().value1, 3.);
        assert!(m.remove("postfx_bright_pass_thresh"));
        assert!(m.vars.is_empty());
    }

    #[test]
    fn keyframes_round_trip() {
        let src = r#"<timecycle_keyframe_data version="1.000000">
            <cycle name="clear" regions="2">
              <region name="GLOBAL"><light_dir_col_r>1 0.5 0.25</light_dir_col_r></region>
              <region name="URBAN"><light_dir_col_r>2 2 2</light_dir_col_r></region>
            </cycle></timecycle_keyframe_data>"#;
        let mut k = Keyframes::parse(src).unwrap();
        assert_eq!(k.cycle, "clear");
        assert_eq!(k.region("urban").unwrap().get("LIGHT_DIR_COL_R"), Some(&[2., 2., 2.][..]));
        k.region_mut("GLOBAL").unwrap().set("fog_start", vec![1., 2., 3.]);
        let again = Keyframes::parse(&k.write()).unwrap();
        assert_eq!(again, k);
        assert_eq!(variable_names([&k]), vec!["light_dir_col_r", "fog_start"]);
    }

    #[test]
    fn weather_types_edit_in_place() {
        let src = r#"<CWeatherTypeHandler>
            <WeatherGpuFx/>
            <WeatherTypes>
              <Item type="CWeatherType">
                <Name>CLEAR</Name><Sun value="1.0"/><Rain value="0.0"/>
                <TimeCycleFilename>common:/data/levels/gta5/time/w_clear.xml</TimeCycleFilename>
              </Item>
            </WeatherTypes></CWeatherTypeHandler>"#;
        let mut w = WeatherFile::parse(src).unwrap();
        let mut t = w.types().remove(0);
        assert_eq!(t.timecycle_file(), "w_clear.xml");
        t.set_value("Rain", 0.5);
        w.set_type(&t);
        let mut n = t.clone();
        n.name = "MYWEATHER".into();
        n.set_text("TimeCycleFilename", "common:/data/levels/gta5/time/w_myweather.xml");
        w.set_type(&n);
        let again = WeatherFile::parse(&w.write()).unwrap().types();
        assert_eq!(again.len(), 2);
        assert_eq!(again[0].value("rain"), Some(0.5));
        assert_eq!(again[1].name, "MYWEATHER");
        assert_eq!(again[1].value("Sun"), Some(1.0));
    }
}
