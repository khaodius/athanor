//! Texture dictionaries as CodeWalker's YTD XML: one `<Item>` per texture with its header fields
//! and the name of a `.dds` file beside the XML, in a folder named after the dictionary. The same
//! items describe the dictionaries embedded in drawables.

use std::path::Path;

use athanor_formats::texture::Format;
use athanor_texture::{Tex, image};

use crate::Error;
use crate::dom::Node;
use crate::writer::{Xml, escape};

const USAGES: [&str; 30] = [
    "UNKNOWN",
    "DEFAULT",
    "TERRAIN",
    "CLOUDDENSITY",
    "CLOUDNORMAL",
    "CABLE",
    "FENCE",
    "ENVEFF",
    "SCRIPT",
    "WATERFLOW",
    "WATERFOAM",
    "WATERFOG",
    "WATEROCEAN",
    "WATER",
    "FOAMOPACITY",
    "FOAM",
    "DIFFUSEMIPSHARPEN",
    "DIFFUSEDETAIL",
    "DIFFUSEDARK",
    "DIFFUSEALPHAOPAQUE",
    "DIFFUSE",
    "DETAIL",
    "NORMAL",
    "SPECULAR",
    "EMISSIVE",
    "TINTPALETTE",
    "SKIPPROCESSING",
    "DONOTOPTIMIZE",
    "TEST",
    "COUNT",
];

const USAGE_FLAGS: [&str; 25] = [
    "NOT_HALF",
    "HD_SPLIT",
    "X2",
    "X4",
    "Y4",
    "X8",
    "X16",
    "X32",
    "X64",
    "Y64",
    "X128",
    "X256",
    "X512",
    "Y512",
    "X1024",
    "Y1024",
    "X2048",
    "Y2048",
    "EMBEDDEDSCRIPTRT",
    "UNK19",
    "UNK20",
    "UNK21",
    "FLAG_FULL",
    "MAPS_HALF",
    "UNK24",
];

/// The usage as .NET prints the `TextureUsage` enum.
pub fn usage_name(u: u32) -> String {
    USAGES.get(u as usize).map_or_else(|| u.to_string(), |s| s.to_string())
}

/// Usage flags as .NET prints a `[Flags]` enum: names joined by `, `, or the number when a bit
/// has no name or none is set.
pub fn usage_flags_name(f: u32) -> String {
    if f == 0 || f >> USAGE_FLAGS.len() != 0 {
        return f.to_string();
    }
    let names: Vec<&str> =
        (0..USAGE_FLAGS.len()).filter(|&b| f & (1 << b) != 0).map(|b| USAGE_FLAGS[b]).collect();
    names.join(", ")
}

pub fn parse_usage(s: &str) -> u32 {
    let s = s.trim();
    s.parse()
        .ok()
        .or_else(|| USAGES.iter().position(|u| u.eq_ignore_ascii_case(s)).map(|i| i as u32))
        .unwrap_or(0)
}

pub fn parse_usage_flags(s: &str) -> u32 {
    let s = s.trim();
    if let Ok(v) = s.parse() {
        return v;
    }
    s.split(',')
        .filter_map(|n| USAGE_FLAGS.iter().position(|u| u.eq_ignore_ascii_case(n.trim())))
        .fold(0, |a, b| a | (1 << b))
}

/// Writes each texture as an `<Item>` and, with a folder, its `.dds` file there.
pub fn write_items(x: &mut Xml, n: usize, list: &[Tex], dds: Option<&Path>) -> Result<(), Error> {
    if let Some(dir) = dds {
        std::fs::create_dir_all(dir)?;
    }
    for t in list {
        x.open(n, "Item");
        let c = n + 1;
        x.text(c, "Name", &t.name);
        x.value(c, "Unk32", t.unk32);
        x.string(c, "Usage", &usage_name(t.usage & 0x1F));
        x.string(c, "UsageFlags", &usage_flags_name(t.usage >> 5));
        x.value(c, "ExtraFlags", t.flags);
        x.value(c, "Width", t.width);
        x.value(c, "Height", t.height);
        x.value(c, "MipLevels", t.levels);
        x.string(c, "Format", &athanor_texture::codec::cw_format_name(t.format));
        let file = format!("{}.dds", if t.name.is_empty() { "null" } else { &t.name });
        x.string(c, "FileName", &escape(&file));
        if let Some(dir) = dds {
            std::fs::write(dir.join(&file), image::to_dds(t))?;
        }
        x.close(n, "Item");
    }
    Ok(())
}

/// `<name>` holding the items, or `<name />` with none.
pub fn write_dict(
    x: &mut Xml,
    n: usize,
    tag: &str,
    list: &[Tex],
    dds: Option<&Path>,
) -> Result<(), Error> {
    if list.is_empty() {
        x.self_closing(n, tag);
        return Ok(());
    }
    x.open(n, tag);
    write_items(x, n + 1, list, dds)?;
    x.close(n, tag);
    Ok(())
}

/// Reads one `<Item>`: its fields, and its pixels from the `.dds` file it names in `dds`.
pub fn read_item(node: &Node<'_>, dds: Option<&Path>) -> Result<Tex, Error> {
    let name = node.text_of("Name").to_string();
    let format = athanor_texture::format_by_name(node.text_of("Format")).unwrap_or(Format::Dxt5);
    let mut t = Tex {
        name: name.clone(),
        raw_name: None,
        hash: None,
        width: node.value_u32("Width"),
        height: node.value_u32("Height"),
        depth: 1,
        levels: node.value_u32("MipLevels").max(1),
        format,
        usage: (parse_usage(node.text_of("Usage")) & 0x1F)
            | (parse_usage_flags(node.text_of("UsageFlags")) << 5),
        flags: node.value_u32("ExtraFlags"),
        unk32: node.value_u32("Unk32") as u16,
        vft: 0,
        src_stride: None,
        data: Vec::new(),
    };
    let file = node.text_of("FileName");
    if let (false, Some(dir)) = (file.is_empty(), dds) {
        let path = dir.join(file);
        let bytes = std::fs::read(&path).map_err(|_| Error::Missing(path.display().to_string()))?;
        let img = image::from_dds(&name, &bytes)
            .map_err(|e| Error::Texture(format!("{}: {e}", path.display())))?;
        t.width = img.width;
        t.height = img.height;
        t.levels = img.levels;
        t.format = img.format;
        t.data = img.data;
    }
    Ok(t)
}

/// Every `<Item>` of a dictionary element.
pub fn read_dict(node: &Node<'_>, dds: Option<&Path>) -> Result<Vec<Tex>, Error> {
    node.all("Item").map(|i| read_item(i, dds)).collect()
}

/// A `.ytd` as XML, its textures written as `.dds` files into `dds` when given.
pub fn ytd_to_xml(file: &[u8], dds: Option<&Path>) -> Result<String, Error> {
    let list: Vec<Tex> =
        athanor_texture::read_textures(file, "ytd")?.into_iter().map(|(_, t)| t).collect();
    let mut x = Xml::new();
    write_dict(&mut x, 0, "TextureDictionary", &list, dds)?;
    Ok(x.finish())
}

/// A `.ytd` from XML, its pixels read from the `.dds` files in `dds`.
pub fn xml_to_ytd(xml: &str, dds: Option<&Path>) -> Result<Vec<u8>, Error> {
    let root = crate::dom::parse(xml)?;
    let list = read_dict(&root, dds)?;
    Ok(athanor_texture::ytd::write(&list)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_names() {
        assert_eq!(usage_flags_name(0), "0");
        assert_eq!(usage_flags_name((1 << 24) | 4), "X2, UNK24");
        assert_eq!(parse_usage_flags("X2, UNK24"), (1 << 24) | 4);
        assert_eq!(parse_usage("DIFFUSE"), 20);
        assert_eq!(usage_name(22), "NORMAL");
    }

    #[test]
    fn round_trip_with_dds_folder() {
        let dir = std::env::temp_dir().join(format!("athanor-xml-ytd-{}", std::process::id()));
        let mut px = Vec::new();
        for i in 0..64 * 64 {
            px.extend_from_slice(&[(i % 251) as u8, (i % 13) as u8, 7, 255]);
        }
        let mut t = Tex::from_rgba(
            "Wall_Diffuse",
            64,
            64,
            &px,
            Format::Dxt1,
            true,
            athanor_texture::Quality::Fast,
        )
        .unwrap();
        t.usage = 20 | (1 << 29);
        t.unk32 = 2;
        let ytd = athanor_texture::ytd::write(std::slice::from_ref(&t)).unwrap();
        let xml = ytd_to_xml(&ytd, Some(&dir)).unwrap();
        assert!(xml.contains("<Usage>DIFFUSE</Usage>"), "{xml}");
        assert!(xml.contains("<UsageFlags>UNK24</UsageFlags>"), "{xml}");
        assert!(xml.contains("<Format>D3DFMT_DXT1</Format>"), "{xml}");
        assert!(xml.contains("<FileName>Wall_Diffuse.dds</FileName>"), "{xml}");
        let back = xml_to_ytd(&xml, Some(&dir)).unwrap();
        let r = athanor_texture::read_textures(&back, "ytd").unwrap();
        assert_eq!(r[0].1, t);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
