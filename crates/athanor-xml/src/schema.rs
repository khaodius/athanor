//! CodeWalker's built-in structure and enum infos, so meta files can be built from XML without
//! the game's own files at hand. Infos the game's files carry can be added on top with
//! [`Schema::absorb`](athanor_formats::meta_write::Schema::absorb) for types this list lacks.

use std::sync::OnceLock;

use athanor_formats::meta::{Field, FieldType};
use athanor_formats::meta_write::{EnumDef, Schema, StructDef};

#[path = "meta_schema.rs"]
mod data;

/// The built-in schema.
pub fn builtin() -> &'static Schema {
    static S: OnceLock<Schema> = OnceLock::new();
    S.get_or_init(|| {
        let mut s = Schema::default();
        for &(name, key, unknown, size, fields) in data::STRUCTS {
            let fields = fields
                .iter()
                .map(|&(name, offset, ty, sub, ref_index, ref_key)| Field {
                    name,
                    offset,
                    ty: FieldType::from_code(ty),
                    sub,
                    ref_index,
                    ref_key,
                })
                .collect();
            s.structs.insert(name, StructDef { name, key, unknown, size, fields });
        }
        for &(name, key, entries) in data::ENUMS {
            s.enums.insert(name, EnumDef { name, key, entries: entries.to_vec() });
        }
        s
    })
}

/// The built-in schema with `extra`'s infos added where it has none.
pub fn with(extra: Option<&Schema>) -> Schema {
    let mut s = builtin().clone();
    if let Some(e) = extra {
        for (k, v) in &e.structs {
            s.structs.entry(*k).or_insert_with(|| v.clone());
        }
        for (k, v) in &e.enums {
            s.enums.entry(*k).or_insert_with(|| v.clone());
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use athanor_crypto::hash::joaat;

    #[test]
    fn has_map_types() {
        let s = builtin();
        let md = &s.structs[&joaat(b"CMapData")];
        assert_eq!(md.size, 512);
        assert!(md.fields.iter().any(|f| f.name == joaat(b"entities") && f.offset == 96));
        assert!(s.has(joaat(b"CEntityDef")));
        assert!(s.has(joaat(b"CMapTypes")));
        assert!(s.has(joaat(b"CBaseArchetypeDef")));
        assert!(s.has(joaat(b"CMloArchetypeDef")));
    }
}
