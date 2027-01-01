//! Cloud hats: `clouds.xml`'s fragments, each a few drawables centred on the camera, as
//! CodeWalker draws the one chosen in its Clouds list.

use athanor_game::GameFs;

use crate::xml;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CloudLayer {
    /// The drawable's name; its archetype has the same name.
    pub file: String,
    /// Shown only while the camera is at least this high.
    pub height_trigger: f32,
    pub height_fade: f32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CloudHat {
    pub name: String,
    pub position: [f32; 3],
    pub rotation: [f32; 3],
    pub scale: [f32; 3],
    pub layers: Vec<CloudLayer>,
}

fn vec3(e: &xml::Element<'_>, name: &str, default: f32) -> [f32; 3] {
    e.child(name).map_or([default; 3], |c| {
        [
            c.attr_f32("x").unwrap_or(default),
            c.attr_f32("y").unwrap_or(default),
            c.attr_f32("z").unwrap_or(default),
        ]
    })
}

/// Parses `clouds.xml`.
pub fn parse(src: &str) -> Vec<CloudHat> {
    let Some(root) = xml::parse(src) else { return Vec::new() };
    let Some(frags) = root.child("mCloudHatFrags") else { return Vec::new() };
    frags
        .children_named("Item")
        .map(|f| CloudHat {
            name: f.child_text("mName").unwrap_or("").to_string(),
            position: vec3(f, "mPosition", 0.),
            rotation: vec3(f, "mRotation", 0.),
            scale: vec3(f, "mScale", 1.),
            layers: f
                .child("mLayers")
                .map(|l| {
                    l.children_named("Item")
                        .map(|i| CloudLayer {
                            file: i.child_text("mFilename").unwrap_or("").to_string(),
                            height_trigger: i.child_value("mHeightTigger").unwrap_or(0.),
                            height_fade: i.child_value("mHeightFadeRange").unwrap_or(0.),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect()
}

pub fn load(fs: &GameFs) -> Vec<CloudHat> {
    fs.find_name("clouds.xml")
        .and_then(|f| fs.read(f))
        .map(|d| parse(&String::from_utf8_lossy(&d)))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn hats_and_layers() {
        let src = r#"<CloudHatManager><mCloudHatFrags><Item><mPosition x="0" y="0" z="-50" />
            <mScale x="1" y="1" z="1" /><mName>contrails</mName><mLayers><Item>
            <mFilename>Contrails_DRW</mFilename><mHeightTigger value="10" /></Item></mLayers>
            </Item></mCloudHatFrags></CloudHatManager>"#;
        let h = super::parse(src);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].name, "contrails");
        assert_eq!(h[0].position, [0., 0., -50.]);
        assert_eq!(h[0].layers[0].file, "Contrails_DRW");
        assert_eq!(h[0].layers[0].height_trigger, 10.);
    }
}
