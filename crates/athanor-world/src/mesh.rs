//! Drawables converted to one vertex format, ready to upload.
//!
//! The game has dozens of vertex layouts. Converting once at load (in parallel, off the render
//! thread) to a single 40-byte layout lets the renderer run one pipeline per material class and
//! never rebuild input layouts; the conversion costs less than the inflate that precedes it.

use athanor_crypto::hash::joaat_lower;
use athanor_formats::drawable::{
    Drawable, Element, Geometry, Lod, ParamValue, Semantic, read_component,
};
use athanor_formats::texture::Texture;

/// The one vertex layout: position, packed normal, colour, uv, packed tangent, then the second
/// colour and uv that terrain blends its layers by.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
pub struct Vertex {
    pub position: [f32; 3],
    /// R8G8B8A8_SNORM.
    pub normal: u32,
    /// R8G8B8A8_UNORM.
    pub colour: u32,
    pub uv: [f32; 2],
    /// R8G8B8A8_SNORM, w = bitangent sign.
    pub tangent: u32,
    /// R8G8B8A8_UNORM, grey when the layout has none, as CodeWalker's terrain shader assumes.
    pub colour1: u32,
    /// R16G16_FLOAT.
    pub uv1: u32,
}

pub const VERTEX_SIZE: usize = 40;
const _: () = assert!(std::mem::size_of::<Vertex>() == VERTEX_SIZE);

/// f32 to IEEE half, rounded to nearest; out of range values saturate to infinity.
#[inline]
fn half(x: f32) -> u32 {
    let b = x.to_bits();
    let sign = (b >> 16) & 0x8000;
    let exp = ((b >> 23) & 0xFF) as i32 - 127 + 15;
    let man = b & 0x7F_FFFF;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let m = (man | 0x80_0000) >> (1 - exp);
        return sign | ((m + 0x1000) >> 13);
    }
    if exp >= 31 {
        return sign | 0x7C00;
    }
    let bits = (((exp as u32) << 10) | (man >> 13)) + ((man >> 12) & 1);
    sign | bits
}

#[inline]
fn snorm4(v: [f32; 4]) -> u32 {
    let q = |f: f32| ((f.clamp(-1., 1.) * 127.).round() as i8) as u8 as u32;
    q(v[0]) | (q(v[1]) << 8) | (q(v[2]) << 16) | (q(v[3]) << 24)
}

#[inline]
fn unorm4(v: [f32; 4]) -> u32 {
    let q = |f: f32| (f.clamp(0., 1.) * 255.).round() as u32;
    q(v[0]) | (q(v[1]) << 8) | (q(v[2]) << 16) | (q(v[3]) << 24)
}

/// How a part blends, from the shader's render bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Blend {
    #[default]
    Opaque,
    /// Alpha tested.
    Cutout,
    /// Alpha blended, drawn after opaque without depth writes.
    Alpha,
}

impl Blend {
    pub fn from_bucket(bucket: u8) -> Self {
        match bucket {
            1 | 2 | 7 => Self::Alpha,
            3 => Self::Cutout,
            _ => Self::Opaque,
        }
    }

    /// How CodeWalker draws a shader preset, by file name hash. The pass comes from the preset,
    /// as CodeWalker's `ShaderRenderBucket.GroupBatches` picks it, not from the render bucket
    /// stored in the model: custom models' exporters often store a blended bucket on ordinary
    /// surfaces, which then drew without depth and flickered over whatever lay under them.
    /// `None` for presets CodeWalker does not list, which keep their bucket's pass.
    pub fn of_preset(file_hash: u32) -> Option<Self> {
        Some(match file_hash {
            // CodeWalker's basic, terrain and cable batches.
            10880875 | 14185869 | 60950417 | 129155404 | 140448747 | 146667297 | 154074948
            | 158342452 | 200682448 | 249472155 | 254152173 | 341330913 | 346521853 | 354168229
            | 364912658 | 404312839 | 413996436 | 430888562 | 443538781 | 457610770 | 482429992
            | 505619005 | 557170358 | 559317884 | 601788410 | 617726044 | 673057355 | 689627308
            | 753908000 | 810202407 | 873285799 | 1003015712 | 1009159769 | 1046220944
            | 1084945164 | 1092618307 | 1097000161 | 1107511867 | 1117835835 | 1138799003
            | 1185891401 | 1193295596 | 1196319128 | 1315370658 | 1332909972 | 1337209217
            | 1396339721 | 1434302180 | 1437909171 | 1481470665 | 1489449972 | 1534086746
            | 1539365454 | 1567099655 | 1581835696 | 1658580369 | 1685791092 | 1728634142
            | 1808536605 | 1845339284 | 1891558834 | 1891750326 | 1897917258 | 1927591706
            | 1930196358 | 2045642561 | 2049580179 | 2067933913 | 2072061694 | 2094873540
            | 2121232575 | 2131453483 | 2162256878 | 2184108982 | 2226589567 | 2247429097
            | 2344506399 | 2405328911 | 2415127391 | 2626821864 | 2635608835 | 2735427639
            | 2837548125 | 2948410525 | 2988770526 | 3030872505 | 3052800384 | 3080824371
            | 3085209681 | 3106021319 | 3254053796 | 3274951810 | 3326705511 | 3348158737
            | 3355845283 | 3362038760 | 3369161623 | 3376941572 | 3420295952 | 3424303599
            | 3444846649 | 3550605441 | 3564197994 | 3621563260 | 3631243954 | 3634763545
            | 3756536307 | 3854885487 | 3908107877 | 3939256279 | 4024079163 | 4097152976
            | 4103916155 | 4118002252 | 4162395624 | 4192928948 | 4246136089 | 4262329590
            | 4268056926 => Self::Opaque,
            // Its cutout and cloth batches.
            38543133 | 46387092 | 170694389 | 476099326 | 582493193 | 748520668 | 807996366
            | 1106229739 | 1224713457 | 1229591973 | 1264076685 | 1530399584 | 1800418130
            | 2219447268 | 2245870123 | 2322653400 | 2617558500 | 3091995132 | 3187789425
            | 3190732435 | 3192134330 | 3300978494 | 3334613197 | 3339370144 | 3959636627
            | 3986926894 | 4265705004 => Self::Cutout,
            // Its alpha, glass and decal batches.
            15603050 | 108580378 | 179247185 | 181295180 | 257450439 | 298255408 | 341123999
            | 430314084 | 485710087 | 588619930 | 600733812 | 763839200 | 837003310 | 941334042
            | 992110385 | 1041778472 | 1086592620 | 1093522222 | 1145906525 | 1263059426
            | 1314864030 | 1342302630 | 1359281054 | 1436689415 | 1462664157 | 1478174766
            | 1520288031 | 1564459451 | 1851110504 | 1896243360 | 2021887493 | 2055615352
            | 2116642565 | 2161953435 | 2189252961 | 2269053854 | 2457676400 | 2655725442
            | 2698880237 | 2706821972 | 2739041469 | 2800545026 | 2842248626 | 2866652360
            | 2918136469 | 3096299666 | 3140040342 | 3174327089 | 3203310712 | 3398951093
            | 3606424483 | 3717415672 | 3724703640 | 3733846327 | 3880384844 | 3924045432
            | 3928756789 | 3948167519 | 4018753208 | 4237090538 | 4237650253 => Self::Alpha,
            _ => return None,
        })
    }
}

/// A texture a part samples: by name hash, and embedded in the drawable or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TexRef {
    pub hash: u32,
    pub embedded: bool,
}

/// One draw: a range of indices into the mesh's vertices.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Part {
    pub first_index: u32,
    pub index_count: u32,
    pub base_vertex: u32,
    pub diffuse: Option<TexRef>,
    pub blend: Blend,
    pub shader: u32,
    /// The shader adds its texture's colour on top of the lighting, as lit windows and signs do.
    pub emissive: bool,
    /// Normal and specular maps, and the shader's settings for them, as CodeWalker reads them.
    pub normal: Option<TexRef>,
    pub spec: Option<TexRef>,
    pub bumpiness: f32,
    pub spec_intensity: f32,
    pub spec_mask: [f32; 3],
    /// How a terrain shader blends its layers; see [`TerrainBlend`].
    pub terrain: TerrainBlend,
    /// Terrain layers 0 to 3, their normal maps and the lookup mask that weights them.
    pub layers: [Option<TexRef>; 4],
    pub layer_normals: [Option<TexRef>; 4],
    pub mask: Option<TexRef>,
    /// The tint palette, and which vertex colour's blue picks the column: 1 the first, 2 the
    /// second (trees), 0 untinted.
    pub tint: Option<TexRef>,
    pub tint_mode: u8,
    /// A camera-facing card (`trees_lod2`); see `convert_geometry`.
    pub billboard: bool,
    /// Sways in the wind by its first vertex colour, as CodeWalker's tree and `_um` shaders.
    pub wind: bool,
    /// A second diffuse (`DiffuseSampler2`) on the second texture coordinates, blended over the
    /// first by its alpha.
    pub diffuse2: Option<TexRef>,
    /// A detail normal map (`DetailSampler`) and its `detailSettings`: y strength, zw tiling.
    pub detail: Option<TexRef>,
    pub detail_settings: [f32; 4],
    /// CodeWalker's decal variant: 0 none, 2 dirt (`decal_dirt`, alpha from `DirtDecalMask`,
    /// which `detail_settings` then holds), 5 specular or normal only (alpha from the specular
    /// highlight; normal only ones shade the surface under them by their normal map).
    pub decal: u8,
    /// A power line (`cable.sps`): its indices are a line list, as CodeWalker draws them.
    pub cable: bool,
    /// A water shader, which CodeWalker draws with its water shader rather than as a textured
    /// surface: see [`Water`].
    pub water: Water,
    /// A river's flow map (`FlowSampler`): xy the direction the ripples travel.
    pub flow: Option<TexRef>,
    /// The water shader's `RippleSpeed`, `RippleScale` and `RippleBumpiness`.
    pub ripple: [f32; 3],
    /// For a shader with `globalAnimUV` parameters, its index plus one: the clip that moves
    /// its texture coordinates is the archetype's hash plus this, as CodeWalker finds it. 0
    /// for none.
    pub uv_anim: u32,
    /// The static texture coordinate rows baked into the vertices, which an animation's rows
    /// replace.
    pub uv_static: [[f32; 3]; 2],
}

/// How a water shader draws, as CodeWalker's water shader picks it from the preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Water {
    #[default]
    None,
    /// The water surface: rivers, shallows, fountains and pools.
    Surface,
    /// River foam and water decals: the foam texture scrolling along the river, as thick as
    /// the second vertex colour channel says.
    Foam,
    /// Foam breaking on a shore: the foam texture as thick as its own red and the first
    /// vertex colour channel say.
    TerrainFoam,
}

impl Water {
    /// The water shader a preset is drawn with, by file name hash.
    pub fn of(file_hash: u32) -> Self {
        match file_hash {
            // water_river, water_riverlod, water_riverocean, water_rivershallow,
            // water_fountain, water_shallow, water_poolenv
            1529202445 | 4064804434 | 2871265627 | 1507348828 | 3945561843 | 4234404348
            | 1077877097 => Self::Surface,
            // water_decal, water_riverfoam
            1471966282 | 3053856997 => Self::Foam,
            // water_terrainfoam
            3066724854 => Self::TerrainFoam,
            _ => Self::None,
        }
    }
}

/// Terrain blending, as CodeWalker's `TerrainPS` picks it from the shader's name: the second
/// vertex colour's blue and green weight four layers, and that colour comes from the vertex,
/// the lookup mask, or the mask blended into it by the first colour's alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum TerrainBlend {
    #[default]
    None,
    Vertex,
    MaskByAlpha,
    Mask,
}

/// The `terrain_cb_*` shader presets, by file name hash, which CodeWalker draws with its
/// terrain shader.
const TERRAIN: [u32; 20] = [
    2131453483, 404312839, 1196319128, 1539365454, 2415127391, 4024079163, 1437909171, 1185891401,
    3254053796, 1567099655, 3908107877, 341330913, 673057355, 1046220944, 2344506399, 3444846649,
    3369161623, 1003015712, 1927591706, 3550605441,
];

fn terrain_blend(file_hash: u32, name_hash: u32) -> TerrainBlend {
    if !TERRAIN.contains(&file_hash) {
        return TerrainBlend::None;
    }
    match name_hash {
        // terrain_cb_w_4lyr_lod
        137526804 => TerrainBlend::Vertex,
        // The `_cm` variants: terrain_cb_w_4lyr_cm, _cm_tnt, _cm_pxm, _cm_pxm_tnt.
        295525123 | 417637541 | 3965214311 | 4186046662 => TerrainBlend::Mask,
        _ => TerrainBlend::MaskByAlpha,
    }
}

/// The emissive shader presets CodeWalker lights, by file name hash (`emissive.sps` and kin).
const EMISSIVE: [u32; 21] = [
    1332909972, 2072061694, 2635608835, 443538781, 2049580179, 1193295596, 1434302180, 1897917258,
    140448747, 1436689415, 179247185, 1314864030, 1478174766, 3733846327, 3174327089, 3924045432,
    837003310, 485710087, 2055615352, 2918136469, 2698880237,
];

/// One LOD of a drawable, converted.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub vertices: Vec<Vertex>,
    /// 16-bit, relative to each part's base vertex.
    pub indices: Vec<u16>,
    pub parts: Vec<Part>,
}

impl Mesh {
    pub fn byte_size(&self) -> usize {
        self.vertices.len() * VERTEX_SIZE + self.indices.len() * 2
    }
}

const DIFFUSE: [u32; 5] = [
    joaat_lower(b"diffusesampler"),
    joaat_lower(b"texturesampler_layer0"),
    joaat_lower(b"platebgsampler"),
    joaat_lower(b"distancemapsampler"),
    // Cloud hats draw their density map.
    joaat_lower(b"densitysampler"),
];

const BUMP: [u32; 2] = [joaat_lower(b"bumpsampler"), joaat_lower(b"platebgbumpsampler")];
const LAYERS: [u32; 4] = [
    joaat_lower(b"texturesampler_layer0"),
    joaat_lower(b"texturesampler_layer1"),
    joaat_lower(b"texturesampler_layer2"),
    joaat_lower(b"texturesampler_layer3"),
];
const LAYER_BUMPS: [u32; 4] = [
    joaat_lower(b"bumpsampler_layer0"),
    joaat_lower(b"bumpsampler_layer1"),
    joaat_lower(b"bumpsampler_layer2"),
    joaat_lower(b"bumpsampler_layer3"),
];
const LOOKUP: u32 = joaat_lower(b"lookupsampler");
const TINT: [u32; 2] = [joaat_lower(b"tintpalettesampler"), joaat_lower(b"texturesamplerdiffpal")];

/// The tint mode for a shader preset, as CodeWalker's basic shader picks it.
fn tint_mode(file_hash: u32) -> u8 {
    match file_hash {
        // trees_normal_diffspec_tnt, trees_tnt, trees_normal_spec_tnt: the second colour.
        2245870123 | 3334613197 | 1229591973 => 2,
        // The weapon palette shaders look the tint up from the diffuse alpha instead.
        231364109 | 3294641629 | 731050667 => 0,
        _ => 1,
    }
}
/// The shader presets CodeWalker sways in the wind: the trees and the `_um` (micro-movement)
/// presets.
const WIND: [u32; 12] = [
    2245870123, 3334613197, 1229591973, 2322653400, 3192134330, 1224713457, 4265705004, 1581835696,
    3326705511, 3085209681, 3190732435, 748520668,
];
const ANIM_UV: [u32; 2] = [3617324062, 3126116752];

/// A shader's static texture coordinate transform (`globalAnimUV0`, `globalAnimUV1`): the rows
/// that map `(u, v, 1)` to the coordinates it samples with. `None` for the identity.
/// `None` also when the shader has no such parameters; see [`anim_uv_params`].
fn anim_uv_of(d: &Drawable<'_>, shader: usize) -> Option<[[f32; 3]; 2]> {
    anim_uv_params(d, shader).filter(|r| *r != UV_ROWS_IDENTITY)
}

const UV_ROWS_IDENTITY: [[f32; 3]; 2] = [[1., 0., 0.], [0., 1., 0.]];

/// The `globalAnimUV` rows when the shader has the parameters, identity or not.
fn anim_uv_params(d: &Drawable<'_>, shader: usize) -> Option<[[f32; 3]; 2]> {
    let s = d.shader_group()?.shader(shader)?;
    let mut rows = UV_ROWS_IDENTITY;
    let mut any = false;
    for (h, v) in s.params() {
        if let (Some(k), ParamValue::Vector(v)) = (ANIM_UV.iter().position(|&a| a == h), v) {
            rows[k] = [v[0], v[1], v[2]];
            any = true;
        }
    }
    any.then_some(rows)
}
const SPEC: u32 = joaat_lower(b"specsampler");
const DIFFUSE2: [u32; 2] = [joaat_lower(b"diffusesampler2"), joaat_lower(b"diffuseextrasampler")];
const DIRT_MASK: u32 = joaat_lower(b"dirtdecalmask");

/// The decal variant of a shader preset; see [`Part::decal`].
fn decal_of(file_hash: u32) -> u8 {
    match file_hash {
        // decal_dirt
        2655725442 => 2,
        // decal_spec_only, decal_normal_only, decal_amb_only
        3880384844 | 341123999 | 600733812 => 5,
        // mirror_decal, reflect_decal: their diffuse sampler holds the normal map, as
        // decal_normal_only's does; drawn as normal only decals.
        2706821972 | 2457676400 => 5,
        _ => 0,
    }
}
/// Shader presets CodeWalker never draws: shadow proxies, vertex colour only proxies and
/// grass fur (`decal_shadow_only`, `trees_shadow_proxy`, `cpv_only`, `grass_fur`,
/// `grass_fur_mask`). Drawn, a shadow proxy lies on the surface it stands in for and fights it.
const HIDDEN: [u32; 5] = [1238547107, 1695474112, 83630553, 3333227093, 4256676773];
const DETAIL: u32 = joaat_lower(b"detailsampler");
const BLANK: u32 = 1678728908;

/// A part's material: its textures and the shader settings the pixel shader uses.
fn material_of(d: &Drawable<'_>, shader: usize, part: &mut Part) {
    let (diffuse, blend, name, emissive) = diffuse_of(d, shader);
    part.diffuse = diffuse;
    part.blend = blend;
    part.shader = name;
    part.emissive = emissive;
    let Some(s) = d.shader_group().and_then(|g| g.shader(shader)) else { return };
    let tex = |t: Texture<'_>| {
        (t.name_hash() != BLANK).then(|| TexRef { hash: t.name_hash(), embedded: t.has_data() })
    };
    part.bumpiness = 1.;
    part.wind = WIND.contains(&s.file_hash());
    part.decal = decal_of(s.file_hash());
    // Specular and normal only decals add no colour of their own. Exporters put the normal map
    // in `decal_normal_only`'s and `mirror_decal`'s diffuse sampler too, and drawn as colour it
    // showed custom interiors' door frames, drains and floors purple.
    if part.decal == 5 {
        part.diffuse = None;
    }
    part.terrain = terrain_blend(s.file_hash(), s.name_hash());
    let terrain = part.terrain != TerrainBlend::None;
    part.water = Water::of(s.file_hash());
    if part.water != Water::None {
        water_material(&s, part, tex);
        return;
    }
    for (h, v) in s.params() {
        match v {
            ParamValue::Texture(Some(t)) if terrain && h == LOOKUP => part.mask = tex(t),
            ParamValue::Texture(Some(t)) if TINT.contains(&h) => {
                part.tint = tex(t);
                part.tint_mode = if part.tint.is_some() { tint_mode(s.file_hash()) } else { 0 };
            }
            ParamValue::Texture(Some(t)) if terrain && LAYERS.contains(&h) => {
                part.layers[LAYERS.iter().position(|&l| l == h).unwrap()] = tex(t)
            }
            ParamValue::Texture(Some(t)) if terrain && LAYER_BUMPS.contains(&h) => {
                part.layer_normals[LAYER_BUMPS.iter().position(|&l| l == h).unwrap()] = tex(t)
            }
            ParamValue::Texture(Some(t)) if BUMP.contains(&h) => part.normal = tex(t),
            ParamValue::Texture(Some(t)) if h == SPEC => part.spec = tex(t),
            ParamValue::Texture(Some(t)) if DIFFUSE2.contains(&h) => part.diffuse2 = tex(t),
            ParamValue::Texture(Some(t)) if h == DETAIL => part.detail = tex(t),
            ParamValue::Vector(v) if h == joaat_lower(b"detailsettings") && part.decal != 2 => {
                part.detail_settings = v
            }
            ParamValue::Vector(v) if h == DIRT_MASK && part.decal == 2 => part.detail_settings = v,
            ParamValue::Vector(v) if h == joaat_lower(b"bumpiness") => part.bumpiness = v[0],
            ParamValue::Vector(v) if h == joaat_lower(b"specularintensitymult") => {
                part.spec_intensity = v[0]
            }
            ParamValue::Vector(v) if h == joaat_lower(b"specmapintmask") => {
                part.spec_mask = [v[0], v[1], v[2]]
            }
            _ => {}
        }
    }
}

const FOAM: u32 = joaat_lower(b"foamsampler");
const FLOW: u32 = joaat_lower(b"flowsampler");
const RIPPLE: [u32; 3] =
    [joaat_lower(b"ripplespeed"), joaat_lower(b"ripplescale"), joaat_lower(b"ripplebumpiness")];

/// A water shader's textures and ripples, as CodeWalker's water shader reads them. The surface
/// takes its colour from the game's water fog map, not from any of its own textures: the
/// river's flow and fog maps are data, and drawn as colour they showed rivers purple, pink and
/// brown. Foam draws its foam texture, or its diffuse when it has none.
fn water_material(
    s: &athanor_formats::drawable::Shader<'_>,
    part: &mut Part,
    tex: impl Fn(Texture<'_>) -> Option<TexRef>,
) {
    let mut foam = None;
    let mut diffuse = None;
    for (h, v) in s.params() {
        match v {
            ParamValue::Texture(Some(t)) if h == FOAM => foam = tex(t),
            ParamValue::Texture(Some(t)) if h == DIFFUSE[0] => diffuse = tex(t),
            ParamValue::Texture(Some(t)) if h == FLOW => part.flow = tex(t),
            ParamValue::Texture(Some(t)) if BUMP.contains(&h) => part.normal = tex(t),
            ParamValue::Vector(v) if RIPPLE.contains(&h) => {
                part.ripple[RIPPLE.iter().position(|&r| r == h).unwrap()] = v[0]
            }
            _ => {}
        }
    }
    part.diffuse = if part.water == Water::Surface { None } else { foam.or(diffuse) };
    part.blend = Blend::Alpha;
    part.spec = None;
    part.emissive = false;
}

/// Samplers CodeWalker's basic shader binds elsewhere or leaves out, and so never takes as
/// the base colour: normal, specular, detail and tint maps, the second diffuse, height and
/// environment maps.
const NOT_DIFFUSE: [u32; 11] = [
    joaat_lower(b"bumpsampler"),
    joaat_lower(b"platebgbumpsampler"),
    joaat_lower(b"specsampler"),
    joaat_lower(b"detailsampler"),
    joaat_lower(b"tintpalettesampler"),
    joaat_lower(b"texturesamplerdiffpal"),
    joaat_lower(b"diffusesampler2"),
    joaat_lower(b"diffuseextrasampler"),
    joaat_lower(b"heightsampler"),
    joaat_lower(b"environmentsampler"),
    joaat_lower(b"lookupsampler"),
];

/// The texture a shader would show as its base colour, as CodeWalker's basic shader picks it:
/// its diffuse sampler, else the first texture of a sampler it has no other use for. A shader
/// with neither (`decal_normal_only`, `spec_decal`, a material whose diffuse is `blank`) draws
/// without one, white. Falling back to any texture took normal maps as colour, and custom
/// interiors' normal only decals over door frames and drains showed purple.
fn diffuse_of(d: &Drawable<'_>, shader: usize) -> (Option<TexRef>, Blend, u32, bool) {
    let Some(s) = d.shader_group().and_then(|g| g.shader(shader)) else {
        return (None, Blend::Opaque, 0, false);
    };
    let blend =
        Blend::of_preset(s.file_hash()).unwrap_or_else(|| Blend::from_bucket(s.render_bucket()));
    let mut best: Option<(usize, Texture)> = None;
    let mut other: Option<Texture> = None;
    for (h, t) in s.textures() {
        if t.name_hash() == BLANK {
            continue;
        }
        if let Some(rank) = DIFFUSE.iter().position(|&d| d == h) {
            if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                best = Some((rank, t));
            }
        } else if !NOT_DIFFUSE.contains(&h) && !LAYER_BUMPS.contains(&h) {
            other.get_or_insert(t);
        }
    }
    let tex = best.map(|(_, t)| t).or(other);
    let r = tex.map(|t| TexRef { hash: t.name_hash(), embedded: t.has_data() });
    (r, blend, s.name_hash(), EMISSIVE.contains(&s.file_hash()))
}

struct Layout {
    pos: Option<Element>,
    normal: Option<Element>,
    colour: Option<Element>,
    uv: Option<Element>,
    tangent: Option<Element>,
    colour1: Option<Element>,
    uv1: Option<Element>,
}

/// `cable.sps`: power lines.
const CABLE: u32 = 3854885487;

/// `trees_lod2.sps`: camera-facing cards for distant trees.
const TREES_LOD2: u32 = 4113118754;

/// A `trees_lod2` geometry's card size (`treeLod2Params.xy`), when the shader is one.
fn billboard_of(d: &Drawable<'_>, shader: usize) -> Option<[f32; 2]> {
    let s = d.shader_group()?.shader(shader)?;
    if s.file_hash() != TREES_LOD2 {
        return None;
    }
    let h = joaat_lower(b"treelod2params");
    let p = s.params().find_map(|(k, v)| match v {
        ParamValue::Vector(v) if k == h => Some([v[0], v[1]]),
        _ => None,
    });
    Some(p.unwrap_or([1., 1.]))
}

/// Converts a geometry's vertices. A billboard (`trees_lod2`) keeps its texture coordinates
/// from the second set, and stores in the second uv the corner's offset from the card's base
/// point, sideways and up, in metres: the first set picks the corner and the third scales it,
/// as CodeWalker's tree LOD shader reads them.
fn convert_geometry(g: &Geometry<'_>, out: &mut Vec<Vertex>, card: Option<[f32; 2]>) -> usize {
    let decl = g.declaration();
    let stride = g.vertex_stride().max(decl.stride as usize);
    let l = Layout {
        pos: decl.element(Semantic::Position),
        normal: decl.element(Semantic::Normal),
        colour: decl.element(Semantic::Colour0),
        uv: decl.element(Semantic::TexCoord(0)),
        tangent: decl.element(Semantic::Tangent),
        colour1: decl.element(Semantic::Colour1),
        uv1: decl.element(Semantic::TexCoord(1)),
    };
    let uv2 = decl.element(Semantic::TexCoord(2));
    let bytes = g.vertices();
    if stride == 0 || l.pos.is_none() {
        return 0;
    }
    let n = (bytes.len() / stride).min(g.vertex_count());
    out.reserve(n);
    for v in bytes.chunks_exact(stride).take(n) {
        let p = read_component(v, l.pos.unwrap());
        let nrm = l.normal.map_or([0., 0., 1., 0.], |e| read_component(v, e));
        let col = l.colour.map_or([1.; 4], |e| read_component(v, e));
        let uv = l.uv.map_or([0.; 4], |e| read_component(v, e));
        let tan = l.tangent.map_or([1., 0., 0., 1.], |e| read_component(v, e));
        let col1 = l.colour1.map_or([0.5, 0.5, 0.5, 1.], |e| read_component(v, e));
        let mut uv = uv;
        let mut uv1 = l.uv1.map_or([0.; 4], |e| read_component(v, e));
        if let Some(size) = card {
            let sc = uv2.map_or([1.; 4], |e| read_component(v, e));
            let corner = [size[0] * (0.5 - uv[0]) * sc[0], size[1] * (0.5 - uv[1]) * sc[1]];
            uv = uv1;
            uv1 = [corner[0], corner[1], 0., 0.];
        }
        out.push(Vertex {
            position: [p[0], p[1], p[2]],
            normal: snorm4(nrm),
            colour: unorm4(col),
            uv: [uv[0], uv[1]],
            tangent: snorm4(tan),
            colour1: unorm4(col1),
            uv1: half(uv1[0]) | (half(uv1[1]) << 16),
        });
    }
    n
}

/// A rigid model's placement in the drawable: three rows, `x' = row0.xyz · p + row0.w`.
pub type Rows = [[f32; 4]; 3];

/// Where each bone puts the models attached to it, as CodeWalker places them: a fragment's
/// default pose when there is one, else the skeleton's rest transforms chained up to the root.
/// `None` when the drawable has no skeleton.
pub(crate) fn bone_transforms(d: &Drawable<'_>, pose: Option<&[Rows]>) -> Option<Vec<Rows>> {
    let sk = d.skeleton()?;
    if let Some(p) = pose {
        return Some(p.to_vec());
    }
    let n = sk.bone_count();
    // Stored row-vector style: p' = [p, 1] M, translation in the fourth row.
    let rows = |m: [f32; 16]| -> Rows {
        [[m[0], m[4], m[8], m[12]], [m[1], m[5], m[9], m[13]], [m[2], m[6], m[10], m[14]]]
    };
    let mul = |a: &Rows, b: &Rows| -> Rows {
        // a after b: a (b p).
        std::array::from_fn(|r| {
            let c = |k: usize| a[r][0] * b[0][k] + a[r][1] * b[1][k] + a[r][2] * b[2][k];
            [c(0), c(1), c(2), c(3) + a[r][3]]
        })
    };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mut t = rows(sk.transform(i)?);
        let mut p = sk.parent(i);
        let mut guard = 0;
        while let Some(pi) = p.filter(|&pi| pi < n && guard < 256) {
            t = mul(&rows(sk.transform(pi)?), &t);
            p = sk.parent(pi);
            guard += 1;
        }
        out.push(t);
    }
    Some(out)
}

/// Moves vertices by a bone transform: positions, normals and tangents.
pub fn place(v: &mut [Vertex], t: &Rows) {
    let pt = |p: [f32; 3], w: f32| -> [f32; 3] {
        std::array::from_fn(|r| t[r][0] * p[0] + t[r][1] * p[1] + t[r][2] * p[2] + t[r][3] * w)
    };
    let unpack = |u: u32| -> [f32; 4] {
        std::array::from_fn(|k| ((u >> (k * 8)) as u8 as i8) as f32 / 127.)
    };
    for x in v {
        x.position = pt(x.position, 1.);
        let n = unpack(x.normal);
        let n = pt([n[0], n[1], n[2]], 0.);
        x.normal = snorm4([n[0], n[1], n[2], unpack(x.normal)[3]]);
        let tg = unpack(x.tangent);
        let tn = pt([tg[0], tg[1], tg[2]], 0.);
        x.tangent = snorm4([tn[0], tn[1], tn[2], tg[3]]);
    }
}

/// Converts one LOD of a drawable. `None` when the drawable has no models there. `pose` is a
/// fragment's default bone pose, which places its rigid models.
pub fn convert(d: &Drawable<'_>, lod: Lod, pose: Option<&[Rows]>) -> Option<Mesh> {
    convert_inner(d, lod, pose, None)
}

/// A vertex's bones and weights, for a view that poses the mesh by a skeleton: four bone
/// indices into the target skeleton and their weights (0 to 255). All weights zero leaves the
/// vertex where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C)]
pub struct SkinVertex {
    pub bones: [u16; 4],
    pub weights: [u8; 4],
}

pub const SKIN_SIZE: usize = 12;
const _: () = assert!(std::mem::size_of::<SkinVertex>() == SKIN_SIZE);

/// Converts one LOD as [`convert`] does, with each vertex's bones beside it. `remap` takes a
/// bone index of the drawable's own skeleton to one of the skeleton that will pose it (`None`
/// leaves the vertex unposed). Skinned geometry keeps its blend weights; a rigid model follows
/// its bone with full weight.
pub fn convert_skinned(
    d: &Drawable<'_>,
    lod: Lod,
    pose: Option<&[Rows]>,
    remap: &dyn Fn(u16) -> Option<u16>,
) -> Option<Skinned> {
    let mut skin = Vec::new();
    let mut shaders = Vec::new();
    let mesh = convert_inner(d, lod, pose, Some((&mut skin, &mut shaders, remap)))?;
    Some(Skinned { mesh, skin, shaders })
}

/// A mesh with its vertices' bones and each part's shader index in the drawable's shader
/// group, so a view can find a part's material parameters (a vehicle's paint layer).
pub struct Skinned {
    pub mesh: Mesh,
    pub skin: Vec<SkinVertex>,
    pub shaders: Vec<u16>,
}

/// A vehicle shader's paint layer, from its `matDiffuseColor` parameter as the game reads it:
/// `(2, L, L)` picks layer L (1 primary, 2 secondary, 3 pearlescent, 4 wheel, 5 default,
/// 6 interior trim, 7 dashboard). 0 when the shader takes no paint.
pub fn paint_layer(d: &Drawable<'_>, shader: usize) -> u8 {
    let Some(s) = d.shader_group().and_then(|g| g.shader(shader)) else { return 0 };
    match s.param(joaat_lower(b"matdiffusecolor")) {
        Some(athanor_formats::drawable::ParamValue::Vector(v)) if v[0] == 2. && v[1] == v[2] => {
            let l = v[1];
            if (1. ..=7.).contains(&l) && l.fract() == 0. { l as u8 } else { 0 }
        }
        _ => 0,
    }
}

/// The bones of one geometry's vertices.
fn skin_geometry(
    g: &Geometry<'_>,
    model_bone: Option<u16>,
    bone_count: usize,
    n: usize,
    remap: &dyn Fn(u16) -> Option<u16>,
    out: &mut Vec<SkinVertex>,
) {
    if let Some(b) = model_bone {
        let v = remap(b).map_or_else(SkinVertex::default, |t| SkinVertex {
            bones: [t, 0, 0, 0],
            weights: [255, 0, 0, 0],
        });
        out.extend(std::iter::repeat_n(v, n));
        return;
    }
    let decl = g.declaration();
    let stride = g.vertex_stride().max(decl.stride as usize);
    let (Some(we), Some(ie)) =
        (decl.element(Semantic::BlendWeights), decl.element(Semantic::BlendIndices))
    else {
        out.extend(std::iter::repeat_n(SkinVertex::default(), n));
        return;
    };
    let ids: Vec<u16> = g.bone_ids().collect();
    let use_ids = !ids.is_empty() && ids.len() != bone_count;
    let scale = |ty| if ty == athanor_formats::drawable::ComponentType::UByte4 { 1. } else { 255. };
    let (ws, is) = (scale(we.ty), scale(ie.ty));
    for v in g.vertices().chunks_exact(stride.max(1)).take(n) {
        let w = read_component(v, we);
        let i = read_component(v, ie);
        let idx: [u16; 4] = std::array::from_fn(|k| (i[k] * is + 0.25) as u16);
        // A third index of 255 marks cloth, which CodeWalker poses by the cloth simulation;
        // here it stays in its bind pose.
        if idx[2] > 254 {
            out.push(SkinVertex::default());
            continue;
        }
        let mut sv = SkinVertex::default();
        for k in 0..4 {
            let wk = (w[k] * ws).round().clamp(0., 255.) as u8;
            if wk == 0 {
                continue;
            }
            let b = if use_ids { ids.get(idx[k] as usize).copied() } else { Some(idx[k]) };
            if let Some(t) = b.and_then(remap) {
                sv.bones[k] = t;
                sv.weights[k] = wk;
            }
        }
        out.push(sv);
    }
}

fn convert_inner(
    d: &Drawable<'_>,
    lod: Lod,
    pose: Option<&[Rows]>,
    mut skin: Option<(&mut Vec<SkinVertex>, &mut Vec<u16>, &dyn Fn(u16) -> Option<u16>)>,
) -> Option<Mesh> {
    if !d.has_lod(lod) {
        return None;
    }
    let bone_count = d.skeleton().map_or(0, |s| s.bone_count());
    let bones = bone_transforms(d, pose);
    let mut mesh = Mesh::default();
    // Models without the final-render bit are shadow and reflection proxies, which CodeWalker
    // hides.
    for m in d.models(lod).filter(|m| m.render_mask() & 1 != 0) {
        // Skinned models stay in their bind pose; rigid ones go where their bone is.
        let placed = m.bone_index().and_then(|b| bones.as_ref()?.get(b as usize));
        for g in m.geometries() {
            if d.shader_group()
                .and_then(|sg| sg.shader(g.shader as usize))
                .is_some_and(|s| HIDDEN.contains(&s.file_hash()))
            {
                continue;
            }
            let base = mesh.vertices.len() as u32;
            let card = billboard_of(d, g.shader as usize);
            let n = convert_geometry(&g, &mut mesh.vertices, card);
            if n == 0 {
                continue;
            }
            if let Some((out, _, remap)) = skin.as_mut() {
                let start = out.len();
                skin_geometry(&g, m.bone_index(), bone_count, n, *remap, out);
                out.resize(start + n, SkinVertex::default());
            }
            if let Some(t) = placed {
                place(&mut mesh.vertices[base as usize..], t);
            }
            if card.is_none()
                && let Some(r) = anim_uv_of(d, g.shader as usize)
            {
                for v in &mut mesh.vertices[base as usize..] {
                    let [u, w] = v.uv;
                    v.uv = std::array::from_fn(|k| r[k][0] * u + r[k][1] * w + r[k][2]);
                }
            }
            let first = mesh.indices.len() as u32;
            let idx = g.indices();
            let cable = d
                .shader_group()
                .and_then(|sg| sg.shader(g.shader as usize))
                .is_some_and(|s| s.file_hash() == CABLE);
            let prim = if cable { 2 } else { 3 };
            let count = (idx.len() / 2).min(g.index_count()) / prim * prim;
            mesh.indices.extend(
                idx.as_chunks::<2>().0.iter().take(count).map(|b| u16::from_le_bytes([b[0], b[1]])),
            );
            let mut part = Part {
                first_index: first,
                index_count: count as u32,
                base_vertex: base,
                diffuse: None,
                blend: Blend::Opaque,
                shader: 0,
                emissive: false,
                normal: None,
                spec: None,
                bumpiness: 1.,
                spec_intensity: 0.,
                spec_mask: [0.; 3],
                terrain: TerrainBlend::None,
                layers: [None; 4],
                layer_normals: [None; 4],
                mask: None,
                tint: None,
                tint_mode: 0,
                billboard: false,
                wind: false,
                diffuse2: None,
                detail: None,
                detail_settings: [0.; 4],
                decal: 0,
                cable: false,
                water: Water::None,
                flow: None,
                ripple: [1.; 3],
                uv_anim: 0,
                uv_static: UV_ROWS_IDENTITY,
            };
            if card.is_none()
                && let Some(r) = anim_uv_params(d, g.shader as usize)
            {
                part.uv_anim = g.shader as u32 + 1;
                if r != UV_ROWS_IDENTITY {
                    part.uv_static = r;
                }
            }
            material_of(d, g.shader as usize, &mut part);
            part.billboard = card.is_some();
            part.cable = cable;
            if cable {
                // Power lines name a "cable" texture on their own sampler, a near-white profile
                // the game's cable shader reads beside its colour parameters. CodeWalker colours
                // a cable from its diffuse sampler only, dark grey without one; taking that
                // texture as the colour drew the wires white by day and in the ambient light's
                // blue or the city's red at night.
                let has_diffuse = d
                    .shader_group()
                    .and_then(|sg| sg.shader(g.shader as usize))
                    .is_some_and(|s| s.textures().any(|(h, _)| h == DIFFUSE[0]));
                if !has_diffuse {
                    part.diffuse = None;
                }
            }
            mesh.parts.push(part);
            if let Some((_, shaders, _)) = skin.as_mut() {
                shaders.push(g.shader);
            }
        }
    }
    (!mesh.parts.is_empty()).then_some(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves() {
        assert_eq!(half(0.), 0);
        assert_eq!(half(1.), 0x3C00);
        assert_eq!(half(-2.), 0xC000);
        assert_eq!(half(0.5), 0x3800);
        assert_eq!(half(65504.), 0x7BFF);
        assert_eq!(half(1e6), 0x7C00);
        assert_eq!(half(1.0 / 3.0), 0x3555);
    }

    #[test]
    fn packing() {
        assert_eq!(snorm4([1., -1., 0., 1.]), 0x7F00_817F);
        assert_eq!(unorm4([1., 0., 0., 1.]), 0xFF00_00FF);
        assert_eq!(Blend::from_bucket(3), Blend::Cutout);
        // normal_spec stays opaque whatever bucket its file stores; decal and glass blend.
        assert_eq!(Blend::of_preset(joaat_lower(b"normal_spec.sps")), Some(Blend::Opaque));
        assert_eq!(Blend::of_preset(joaat_lower(b"decal_dirt.sps")), Some(Blend::Alpha));
        assert_eq!(Blend::of_preset(joaat_lower(b"glass_pv.sps")), Some(Blend::Alpha));
        assert_eq!(Blend::of_preset(joaat_lower(b"trees_normal_spec.sps")), Some(Blend::Cutout));
        assert_eq!(Blend::of_preset(joaat_lower(b"trees_lod2.sps")), None);
        assert_eq!(HIDDEN[0], joaat_lower(b"decal_shadow_only.sps"));
        for n in [&b"decal_normal_only.sps"[..], b"mirror_decal.sps", b"reflect_decal.sps"] {
            assert_eq!(decal_of(joaat_lower(n)), 5);
        }
    }
}

#[cfg(test)]
mod water_tests {
    use super::Water;

    #[test]
    fn water_presets() {
        assert_eq!(Water::of(1529202445), Water::Surface);
        assert_eq!(Water::of(3053856997), Water::Foam);
        assert_eq!(Water::of(3066724854), Water::TerrainFoam);
        assert_eq!(Water::of(3854885487), Water::None);
    }
}
