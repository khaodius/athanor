//! `.oiv` packages: a ZIP holding `assembly.xml` (what to install and where), the files it
//! names under `content`, and optionally `icon.png`. Format versions 2.x are read.
//!
//! ```xml
//! <package version="2.1" id="{…}" target="Five">
//!   <metadata> <name/> <version><major/><minor/><tag/></version> <author><displayName/>…
//!              <description/> <licence/> </metadata>
//!   <colors> <headerBackground useBlackTextColor="…">$AARRGGBB</headerBackground> … </colors>
//!   <content>
//!     <add source="file">game\relative\path</add>          <delete>game\relative\path</delete>
//!     <archive path="update\update.rpf" createIfNotExist="True" type="RPF7">
//!       <add/> <delete/> <archive/> (nested)  <xml path=""> <add xpath="" append="Last"/>
//!       <replace xpath=""/> <remove xpath=""/> </xml>  <pso path=""/>  <text path="">
//!       <add/> <insert where="Before" line="" condition="Equal"/> <replace line=""/>
//!       <delete/> </text>  <defragmentation archive=""/>
//!     </archive>
//!   </content>
//! </package>
//! ```

use crate::text::{Condition, TextCmd};
use crate::xml::{Append, Doc, XmlCmd};
use crate::zip::Zip;

/// One step of a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Copies `source` (a path in the package's `content` folder) to `target`.
    Add {
        source: String,
        target: String,
    },
    Delete {
        target: String,
    },
    /// Opens an archive (making it when `create` is set and it is missing) and runs `commands`
    /// inside it; their paths are relative to the archive.
    Archive {
        path: String,
        create: bool,
        kind: String,
        commands: Vec<Command>,
    },
    /// Edits an XML file.
    Xml {
        path: String,
        commands: Vec<XmlCmd>,
    },
    /// Edits a PSO file (`.ymt`) through its XML form.
    Pso {
        path: String,
        commands: Vec<XmlCmd>,
    },
    Text {
        path: String,
        create: bool,
        commands: Vec<TextCmd>,
    },
    /// Packs an archive; every archive this crate writes is packed already.
    Defragment {
        archive: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    pub name: String,
    pub version: String,
    pub author: String,
    pub web: String,
    pub description: String,
    pub licence: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub format_version: String,
    pub id: String,
    /// `Five` for GTA V.
    pub target: String,
    pub metadata: Metadata,
    /// Header colour as `0xAARRGGBB`, and whether its text is black.
    pub header_color: Option<(u32, bool)>,
    pub icon_color: Option<u32>,
    pub commands: Vec<Command>,
}

fn text_of(d: &Doc, e: Option<u32>) -> String {
    e.map(|e| d.text(e).trim().to_owned()).unwrap_or_default()
}

fn attr(d: &Doc, e: u32, n: &str) -> Option<String> {
    d.attr(e, n).map(|v| v.into_owned())
}

fn flag(d: &Doc, e: u32, n: &str) -> bool {
    d.attr(e, n).is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

fn color(s: &str) -> Option<u32> {
    let h = s.trim().trim_start_matches(['$', '#']);
    let h = h.strip_prefix("0x").unwrap_or(h);
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(if h.len() <= 6 { 0xFF00_0000 | v } else { v })
}

/// The raw markup inside a command, kept as written so the edit carries its own layout.
fn inner_markup(d: &Doc, e: u32) -> String {
    d.inner(e).trim_end().to_owned()
}

fn xml_cmds(d: &Doc, e: u32) -> Result<Vec<XmlCmd>, String> {
    let mut out = Vec::new();
    for &c in d.children(e) {
        let tag = d.name(c).to_ascii_lowercase();
        let xpath = attr(d, c, "xpath").ok_or_else(|| format!("<{tag}> without xpath"))?;
        out.push(match tag.as_str() {
            "add" => XmlCmd::Add {
                append: match attr(d, c, "append").unwrap_or_default().to_ascii_lowercase().as_str()
                {
                    "first" => Append::First,
                    "before" => Append::Before,
                    "after" => Append::After,
                    _ => Append::Last,
                },
                content: inner_markup(d, c),
                xpath,
            },
            "replace" => XmlCmd::Replace { content: inner_markup(d, c), xpath },
            "remove" => XmlCmd::Remove { xpath },
            o => return Err(format!("unknown XML command <{o}>")),
        });
    }
    Ok(out)
}

fn text_cmds(d: &Doc, e: u32) -> Result<Vec<TextCmd>, String> {
    let mut out = Vec::new();
    for &c in d.children(e) {
        // Text commands keep their text as written, trimmed of the surrounding line breaks.
        let value = d.text(c).trim_matches(['\r', '\n']).trim().to_owned();
        let cond = || Condition::parse(d.attr(c, "condition").as_deref());
        out.push(match d.name(c).to_ascii_lowercase().as_str() {
            "add" => TextCmd::Add(value),
            "insert" => TextCmd::Insert {
                before: d.attr(c, "where").is_some_and(|w| w.trim().eq_ignore_ascii_case("before")),
                line: attr(d, c, "line").unwrap_or_default(),
                condition: cond()?,
                text: value,
            },
            "replace" => TextCmd::Replace {
                line: attr(d, c, "line").unwrap_or_default(),
                condition: cond()?,
                text: value,
            },
            "delete" => TextCmd::Delete { line: value, condition: cond()? },
            o => return Err(format!("unknown text command <{o}>")),
        });
    }
    Ok(out)
}

fn commands(d: &Doc, e: u32) -> Result<Vec<Command>, String> {
    let mut out = Vec::new();
    for &c in d.children(e) {
        let tag = d.name(c).to_ascii_lowercase();
        let need = |n: &str| attr(d, c, n).ok_or_else(|| format!("<{tag}> without {n}"));
        out.push(match tag.as_str() {
            "add" => Command::Add { source: need("source")?, target: text_of(d, Some(c)) },
            "delete" => Command::Delete { target: text_of(d, Some(c)) },
            "archive" => Command::Archive {
                path: need("path")?,
                create: flag(d, c, "createIfNotExist"),
                kind: attr(d, c, "type").unwrap_or_else(|| "RPF7".into()),
                commands: commands(d, c)?,
            },
            "xml" => Command::Xml { path: need("path")?, commands: xml_cmds(d, c)? },
            "pso" => Command::Pso { path: need("path")?, commands: xml_cmds(d, c)? },
            "text" => Command::Text {
                path: need("path")?,
                create: flag(d, c, "createIfNotExist"),
                commands: text_cmds(d, c)?,
            },
            "defragmentation" => {
                Command::Defragment { archive: attr(d, c, "archive").unwrap_or_default() }
            }
            o => return Err(format!("unknown package command <{o}>")),
        });
    }
    Ok(out)
}

impl Package {
    /// Reads `assembly.xml`.
    pub fn parse_assembly(text: &str) -> Result<Self, String> {
        let d = Doc::parse(text).map_err(|e| format!("assembly.xml: {e}"))?;
        if !d.name(0).eq_ignore_ascii_case("package") {
            return Err("assembly.xml has no <package> root".into());
        }
        let format_version = attr(&d, 0, "version").unwrap_or_default();
        if !format_version.trim().starts_with('2') {
            return Err(format!(
                "package format {format_version} is not supported (only 2.x, as OpenIV 2.x and later write)"
            ));
        }
        let meta = d.child(0, "metadata");
        let m = |n: &str| text_of(&d, meta.and_then(|m| d.child(m, n)));
        let version = meta.and_then(|m| d.child(m, "version")).map(|v| {
            let p = |n: &str| text_of(&d, d.child(v, n));
            let (maj, min, tag) = (p("major"), p("minor"), p("tag"));
            let mut s = if maj.is_empty() && min.is_empty() {
                d.text(v).trim().to_owned()
            } else {
                format!(
                    "{}.{}",
                    if maj.is_empty() { "0" } else { &maj },
                    if min.is_empty() { "0" } else { &min }
                )
            };
            if !tag.is_empty() {
                s.push(' ');
                s.push_str(&tag);
            }
            s
        });
        let author = meta.and_then(|m| d.child(m, "author"));
        let colors = d.child(0, "colors");
        let header = colors.and_then(|c| d.child(c, "headerBackground"));
        let content = d.child(0, "content").ok_or("assembly.xml has no <content>")?;
        Ok(Package {
            format_version,
            id: attr(&d, 0, "id").unwrap_or_default(),
            target: attr(&d, 0, "target").unwrap_or_else(|| "Five".into()),
            metadata: Metadata {
                name: m("name"),
                version: version.unwrap_or_default(),
                author: author
                    .map(|a| {
                        let dn = text_of(&d, d.child(a, "displayName"));
                        if dn.is_empty() { d.text(a).trim().to_owned() } else { dn }
                    })
                    .unwrap_or_default(),
                web: author
                    .map(|a| {
                        let w = text_of(&d, d.child(a, "web"));
                        if w.is_empty() { text_of(&d, d.child(a, "actionLink")) } else { w }
                    })
                    .unwrap_or_default(),
                description: m("description"),
                licence: {
                    let l = m("licence");
                    if l.is_empty() { m("license") } else { l }
                },
            },
            header_color: header
                .and_then(|h| color(&d.text(h)).map(|c| (c, flag(&d, h, "useBlackTextColor")))),
            icon_color: colors
                .and_then(|c| d.child(c, "iconBackground"))
                .and_then(|i| color(&d.text(i))),
            commands: commands(&d, content)?,
        })
    }

    /// Reads a package's `assembly.xml` from its ZIP.
    pub fn from_zip(zip: &Zip) -> Result<Self, String> {
        let raw = zip.read("assembly.xml").map_err(|e| e.to_string())?;
        let text = decode_text(&raw);
        Self::parse_assembly(&text)
    }

    /// The name and version, for lists.
    pub fn title(&self) -> String {
        let n = if self.metadata.name.is_empty() { "Unnamed package" } else { &self.metadata.name };
        if self.metadata.version.is_empty() {
            n.to_owned()
        } else {
            format!("{n} {}", self.metadata.version)
        }
    }

    /// Every content file the package refers to.
    pub fn sources(&self) -> Vec<&str> {
        fn go<'a>(cs: &'a [Command], out: &mut Vec<&'a str>) {
            for c in cs {
                match c {
                    Command::Add { source, .. } => out.push(source),
                    Command::Archive { commands, .. } => go(commands, out),
                    _ => {}
                }
            }
        }
        let mut v = Vec::new();
        go(&self.commands, &mut v);
        v
    }
}

/// Text from a file that may be UTF-8 (with or without a BOM) or UTF-16 with a BOM.
pub fn decode_text(raw: &[u8]) -> String {
    if let Some(b) = raw.strip_prefix(&[0xFF, 0xFE]) {
        let w: Vec<u16> =
            b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&w);
    }
    if let Some(b) = raw.strip_prefix(&[0xFE, 0xFF]) {
        let w: Vec<u16> =
            b.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&w);
    }
    let b = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    String::from_utf8_lossy(b).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const ASSEMBLY: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="2.2" id="{X}" target="Five">
  <metadata>
    <name>Test Mod</name>
    <version><major>1</major><minor>2</minor><tag>Beta</tag></version>
    <author><displayName>Someone</displayName><web>example.com</web></author>
    <description><![CDATA[Line one
Line <two>]]></description>
  </metadata>
  <colors><headerBackground useBlackTextColor="True">$FF336699</headerBackground></colors>
  <content>
    <add source="loose.txt">loose.txt</add>
    <archive path="update\update.rpf" createIfNotExist="False" type="RPF7">
      <add source="a.ytd">x64\a.ytd</add>
      <archive path="x64\inner.rpf" createIfNotExist="True" type="RPF7">
        <delete>old.ydr</delete>
      </archive>
      <text path="t.txt" createIfNotExist="True">
        <insert where="Before" line="b" condition="StartWith">x</insert>
        <delete>c</delete>
      </text>
      <xml path="common\data\dlclist.xml">
        <add xpath="/SMandatoryPacksData/Paths" append="First">
          <Item>dlcpacks:/mine/</Item>
        </add>
        <remove xpath="/A/B[2]"/>
      </xml>
      <defragmentation archive="update\update.rpf"/>
    </archive>
  </content>
</package>"#;

    #[test]
    fn parse_assembly() {
        let p = Package::parse_assembly(ASSEMBLY).unwrap();
        assert_eq!(p.title(), "Test Mod 1.2 Beta");
        assert_eq!(p.metadata.author, "Someone");
        assert_eq!(p.metadata.description, "Line one\nLine <two>");
        assert_eq!(p.header_color, Some((0xFF33_6699, true)));
        assert_eq!(p.sources(), ["loose.txt", "a.ytd"]);
        let Command::Archive { path, commands, .. } = &p.commands[1] else { panic!() };
        assert_eq!(path, "update\\update.rpf");
        assert_eq!(commands.len(), 5);
        let Command::Xml { commands: x, .. } = &commands[3] else { panic!() };
        assert_eq!(
            x[0],
            XmlCmd::Add {
                xpath: "/SMandatoryPacksData/Paths".into(),
                append: Append::First,
                content: "\n          <Item>dlcpacks:/mine/</Item>".into(),
            }
        );
        let Command::Text { commands: t, create: true, .. } = &commands[2] else { panic!() };
        assert_eq!(
            t[0],
            TextCmd::Insert {
                before: true,
                line: "b".into(),
                condition: Condition::StartWith,
                text: "x".into()
            }
        );
        assert!(Package::parse_assembly("<package version=\"1.0\"><content/></package>").is_err());
    }
}
