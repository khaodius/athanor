//! One reader over the two shapes the game's data tables come in: XML (`.meta`, every DLC and
//! FiveM resource) and PSO (the base game's `.ymt`). Fields are named as CodeWalker's XML names
//! them, which are also the PSO schema's field names, so each table is parsed once for both.

use athanor_crypto::hash::joaat_lower;
use athanor_formats::pso::PStruct;
use athanor_world::xml::Element;

#[derive(Clone, Copy)]
pub enum Node<'n, 'a> {
    Xml(&'n Element<'a>),
    Pso(PStruct<'n, 'a>),
}

impl<'n, 'a> Node<'n, 'a> {
    /// A string field.
    pub fn text(&self, name: &str) -> Option<String> {
        match self {
            Node::Xml(e) => e.child_text(name).map(str::to_string),
            Node::Pso(p) => p.string(name).map(str::to_string),
        }
    }

    /// A string or hash field, as its lowercase name hash.
    pub fn hash(&self, name: &str) -> Option<u32> {
        match self {
            Node::Xml(e) => e.child_text(name).filter(|s| !s.is_empty()).map(hash_text),
            Node::Pso(p) => match p.string(name) {
                Some(s) => Some(joaat_lower(s.as_bytes())),
                None => p.hash(name).filter(|&h| h != 0),
            },
        }
    }

    /// A number: XML's `value` attribute (or the text), PSO's field by its schema type.
    pub fn num(&self, name: &str) -> Option<f64> {
        match self {
            Node::Xml(e) => {
                let c = e.child(name)?;
                let v = c.attr("value").unwrap_or(c.text).trim();
                if let Some(h) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
                    return u64::from_str_radix(h, 16).ok().map(|x| x as f64);
                }
                match v {
                    "true" => Some(1.),
                    "false" => Some(0.),
                    _ => v.parse().ok(),
                }
            }
            Node::Pso(p) => {
                use athanor_formats::pso::ty;
                let f = p.field(name)?;
                match f.ty {
                    ty::BOOL | ty::U8 => p.u8(name).map(f64::from),
                    ty::S8 => p.u8(name).map(|b| b as i8 as f64),
                    ty::U16 => p.u16(name).map(f64::from),
                    ty::S16 => p.u16(name).map(|b| b as i16 as f64),
                    ty::F32 => p.f32(name).map(f64::from),
                    ty::S32 | ty::ENUM => p.u32(name).map(|b| b as i32 as f64),
                    _ => p.u32(name).map(f64::from),
                }
            }
        }
    }

    /// An enum field: XML's name looked up in `names`, PSO's value.
    pub fn enum_index(&self, name: &str, names: &[&str]) -> Option<usize> {
        match self {
            Node::Xml(e) => {
                let t = e.child_text(name)?;
                names.iter().position(|n| n.eq_ignore_ascii_case(t))
            }
            Node::Pso(p) => p.u32(name).map(|v| v as usize),
        }
    }

    /// An enum field's name: XML's text, or PSO's value named by `names`.
    pub fn enum_name(&self, name: &str, names: &[&str]) -> Option<String> {
        match self {
            Node::Xml(e) => e.child_text(name).map(str::to_string),
            Node::Pso(p) => {
                let v = p.u32(name)? as usize;
                Some(names.get(v).map_or_else(|| v.to_string(), |s| s.to_string()))
            }
        }
    }

    /// The items of an array of structures.
    pub fn items(&self, name: &str) -> Vec<Node<'n, 'a>> {
        match self {
            Node::Xml(e) => e
                .child(name)
                .map(|c| c.children_named("Item").map(Node::Xml).collect())
                .unwrap_or_default(),
            Node::Pso(p) => p.structs(name).into_iter().map(Node::Pso).collect(),
        }
    }

    /// A nested structure.
    pub fn sub(&self, name: &str) -> Option<Node<'n, 'a>> {
        match self {
            Node::Xml(e) => e.child(name).map(Node::Xml),
            Node::Pso(p) => p.sub(name).map(Node::Pso),
        }
    }

    /// An array of small numbers: XML's whitespace separated text (or items), PSO's bytes.
    pub fn bytes(&self, name: &str) -> Vec<u8> {
        match self {
            Node::Xml(e) => {
                let Some(c) = e.child(name) else { return Vec::new() };
                let items: Vec<u8> = c
                    .children_named("Item")
                    .filter_map(|i| {
                        let v = i.attr("value").unwrap_or(i.text).trim();
                        match v {
                            "true" => Some(1),
                            "false" => Some(0),
                            _ => v.parse().ok(),
                        }
                    })
                    .collect();
                if !items.is_empty() {
                    return items;
                }
                c.text
                    .split_ascii_whitespace()
                    .filter_map(|v| match v {
                        "true" => Some(1),
                        "false" => Some(0),
                        _ => v.parse().ok(),
                    })
                    .collect()
            }
            Node::Pso(p) => p.u8s(name),
        }
    }

    /// An array of strings or hashes, as lowercase name hashes.
    pub fn hashes(&self, name: &str) -> Vec<u32> {
        match self {
            Node::Xml(e) => e
                .child(name)
                .map(|c| {
                    c.children_named("Item")
                        .map(|i| i.text.trim())
                        .filter(|t| !t.is_empty())
                        .map(hash_text)
                        .collect()
                })
                .unwrap_or_default(),
            Node::Pso(p) => p.string_hashes(name),
        }
    }

    /// An array of strings (XML only; PSO's hash strings come back as hex names).
    pub fn strings(&self, name: &str) -> Vec<String> {
        match self {
            Node::Xml(e) => e
                .child(name)
                .map(|c| {
                    c.children_named("Item")
                        .map(|i| i.text.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            Node::Pso(p) => {
                p.string_hashes(name).into_iter().map(|h| format!("hash_{h:08X}")).collect()
            }
        }
    }
}

/// A name's lowercase hash, or a `hash_XXXXXXXX` / `0x...` name's value.
pub fn hash_text(t: &str) -> u32 {
    let t = t.trim();
    if let Some(h) = t.strip_prefix("hash_").or_else(|| t.strip_prefix("0x"))
        && let Ok(v) = u32::from_str_radix(h, 16)
    {
        return v;
    }
    joaat_lower(t.as_bytes())
}
