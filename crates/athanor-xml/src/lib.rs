//! CodeWalker-compatible XML for GTA V legacy files.
//!
//! Export writes what CodeWalker's `MetaXml.GetXml` writes for a file, and import builds the
//! binary file back from that XML as `XmlMeta.GetData` does, so files move between this tool,
//! CodeWalker and anything else that speaks its XML. Textures travel as `.dds` files in a folder
//! named after the file, beside the XML (`foo.ytd.xml` and `foo/`).
//!
//! [`export`] and [`import`] pick the format from the file name the way CodeWalker does:
//! `name.ytd` exports to `name.ytd.xml`, and `name.ytd.xml` imports to `name.ytd`.

pub mod cloth;
pub mod dom;
pub mod drawable;
pub mod drawable_import;
pub mod fragment;
pub mod fragment_import;
pub mod meta_export;
pub mod meta_import;
pub mod names;
pub mod psorbf;
pub mod schema;
pub mod shader_params;
pub mod writer;
pub mod ybn;
pub mod ynd;
pub mod ytd;

use std::path::{Path, PathBuf};

pub use meta_export::{meta_summary, meta_to_xml};
pub use meta_import::xml_to_meta;
pub use psorbf::{pso_summary, pso_to_xml, rbf_to_xml};
pub use writer::escape;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Parse(#[from] dom::ParseError),
    #[error("no structure info for {0}; add the game's files that define it")]
    UnknownType(String),
    #[error("file not found: {0}")]
    Missing(String),
    #[error("texture: {0}")]
    Texture(String),
    #[error("{0}")]
    Tex(#[from] athanor_texture::Error),
    #[error("{0}")]
    Resource(#[from] athanor_formats::res::Error),
    #[error("{0}")]
    Build(#[from] athanor_formats::builder::BuildError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Unsupported(String),
}

/// The kinds of file that have an XML form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Resource meta: `.ymap`, `.ytyp`, `.ymt` and other `RSC7` meta.
    Meta,
    Pso,
    Rbf,
    Ytd,
    Ybn,
    Ydr,
    Ydd,
    Yft,
    Ynd,
}

impl Kind {
    /// The kind of a binary file by its name and first bytes.
    pub fn of_file(name: &str, data: &[u8]) -> Option<Kind> {
        let ext = ext_of(name);
        let rsc = data.len() >= 8 && &data[0..4] == b"RSC7";
        let version = if rsc { u32::from_le_bytes(data[4..8].try_into().unwrap()) } else { 0 };
        match ext.as_str() {
            "ytd" if rsc => Some(Kind::Ytd),
            "ybn" if rsc => Some(Kind::Ybn),
            "ydr" if rsc => Some(Kind::Ydr),
            "ydd" if rsc => Some(Kind::Ydd),
            "yft" if rsc => Some(Kind::Yft),
            "ynd" if rsc => Some(Kind::Ynd),
            _ if rsc && version == athanor_formats::meta::META_VERSION => Some(Kind::Meta),
            _ if athanor_formats::pso::is_pso(data) => Some(Kind::Pso),
            _ if athanor_formats::rbf::is_rbf(data) => Some(Kind::Rbf),
            _ => None,
        }
    }

    /// The kind an XML file builds, by its name (`name.ytd.xml`), and the binary file's name.
    pub fn of_xml(name: &str) -> Option<(Kind, String)> {
        let lower = name.to_ascii_lowercase();
        let stem = lower.strip_suffix(".xml")?;
        let out = name[..stem.len()].to_string();
        if let Some(s) = stem.strip_suffix(".pso") {
            return Some((Kind::Pso, name[..s.len()].to_string()));
        }
        if let Some(s) = stem.strip_suffix(".rbf") {
            return Some((Kind::Rbf, name[..s.len()].to_string()));
        }
        let kind = match ext_of(stem).as_str() {
            "ytd" => Kind::Ytd,
            "ybn" => Kind::Ybn,
            "ydr" => Kind::Ydr,
            "ydd" => Kind::Ydd,
            "yft" => Kind::Yft,
            "ynd" => Kind::Ynd,
            _ => Kind::Meta,
        };
        Some((kind, out))
    }
}

fn ext_of(name: &str) -> String {
    Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// The texture folder beside an XML file: `dir/foo.ytd.xml` keeps its textures in `dir/foo`.
pub fn texture_folder(xml_path: &Path) -> PathBuf {
    let name = xml_path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let lower = name.to_ascii_lowercase();
    let base = lower.strip_suffix(".xml").unwrap_or(&lower);
    let stem_len =
        Path::new(base).file_stem().and_then(|s| s.to_str()).map_or(base.len(), str::len);
    xml_path.with_file_name(&name[..stem_len])
}

/// A file as XML, as CodeWalker exports it. `name` is the file's name (`foo.ymap`); textures go
/// into `textures` when given. Returns the XML and the name CodeWalker gives it.
pub fn export(name: &str, data: &[u8], textures: Option<&Path>) -> Result<(String, String), Error> {
    let kind = Kind::of_file(name, data)
        .ok_or_else(|| Error::Unsupported(format!("{name} has no XML form here yet")))?;
    let xml = match kind {
        Kind::Meta => {
            let res = athanor_formats::Resource::from_file(data)?;
            let m = athanor_formats::meta::Meta::new(&res);
            meta_to_xml(&m)
                .ok_or_else(|| Error::Unsupported(format!("{name} has no root structure")))?
        }
        Kind::Ytd => ytd::ytd_to_xml(data, textures)?,
        Kind::Ybn => ybn::ybn_to_xml(data)?,
        Kind::Ydr => drawable::ydr_to_xml(data, textures)?,
        Kind::Ydd => drawable::ydd_to_xml(data, textures)?,
        Kind::Yft => fragment::yft_to_xml(data, textures)?,
        Kind::Ynd => ynd::ynd_to_xml(data)?,
        Kind::Pso => {
            let p = athanor_formats::pso::Pso::parse(data)
                .ok_or_else(|| Error::Unsupported(format!("{name} is not a PSO file")))?;
            pso_to_xml(&p)
                .ok_or_else(|| Error::Unsupported(format!("{name} has no root structure")))?
        }
        Kind::Rbf => {
            let r = athanor_formats::rbf::parse(data)
                .ok_or_else(|| Error::Unsupported(format!("{name} is not an RBF file")))?;
            rbf_to_xml(&r)
        }
    };
    let out = match kind {
        Kind::Pso => format!("{name}.pso.xml"),
        Kind::Rbf => format!("{name}.rbf.xml"),
        _ => format!("{name}.xml"),
    };
    Ok((xml, out))
}

/// Exports a file on disk to `out_dir` (or beside it), textures in their folder. Returns the
/// XML file written.
pub fn export_file(path: &Path, out_dir: Option<&Path>) -> Result<PathBuf, Error> {
    let data = std::fs::read(path)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let dir = out_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).to_path_buf());
    let tex = dir.join(Path::new(name).file_stem().unwrap_or_default());
    let (xml, out) = export(name, &data, Some(&tex))?;
    let out = dir.join(out);
    std::fs::write(&out, xml)?;
    Ok(out)
}

/// A binary file from XML, as CodeWalker imports it. `name` is the XML file's name
/// (`foo.ymap.xml`); textures are read from `textures`. Returns the data and the file's name.
pub fn import(
    name: &str,
    xml: &str,
    textures: Option<&Path>,
    schema: Option<&athanor_formats::meta_write::Schema>,
) -> Result<(Vec<u8>, String), Error> {
    let (kind, out) = Kind::of_xml(name)
        .ok_or_else(|| Error::Unsupported(format!("{name} is not an .xml file")))?;
    let data = match kind {
        Kind::Meta => xml_to_meta(xml, schema)?,
        Kind::Ytd => ytd::xml_to_ytd(xml, textures)?,
        Kind::Ybn => ybn::xml_to_ybn(xml)?,
        Kind::Ydr => drawable_import::xml_to_ydr(xml, textures)?,
        Kind::Ydd => drawable_import::xml_to_ydd(xml, textures)?,
        Kind::Yft => fragment_import::xml_to_yft(xml, textures)?,
        Kind::Ynd => ynd::xml_to_ynd(xml)?,
        Kind::Pso | Kind::Rbf => {
            return Err(Error::Unsupported(format!("importing {name} is not supported yet")));
        }
    };
    Ok((data, out))
}

/// Imports an XML file on disk into `out_dir` (or beside it). Returns the file written.
pub fn import_file(
    path: &Path,
    out_dir: Option<&Path>,
    schema: Option<&athanor_formats::meta_write::Schema>,
) -> Result<PathBuf, Error> {
    let xml = std::fs::read_to_string(path)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file.xml");
    let (data, out) = import(name, &xml, Some(&texture_folder(path)), schema)?;
    let dir = out_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).to_path_buf());
    let out = dir.join(out);
    std::fs::write(&out, data)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(Kind::of_xml("a.ytd.xml"), Some((Kind::Ytd, "a.ytd".into())));
        assert_eq!(Kind::of_xml("A.YMAP.XML"), Some((Kind::Meta, "A.YMAP".into())));
        assert_eq!(Kind::of_xml("x.ymt.pso.xml"), Some((Kind::Pso, "x.ymt".into())));
        assert_eq!(texture_folder(Path::new("/d/foo.ytd.xml")), Path::new("/d/foo"));
    }
}
