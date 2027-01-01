//! Drawables: the models of `.ydr` files, the entries of `.ydd` dictionaries and the parts of
//! `.yft` fragments.
//!
//! ```text
//! DrawableBase (0xA8)            Drawable (0xD0) adds
//! 0x10 shader group              0xA8 name
//! 0x18 skeleton                  0xB0 light attributes list
//! 0x20 sphere centre, radius     0xC8 embedded bound
//! 0x30 box min   0x40 box max
//! 0x50..0x68 model lists: high, medium, low, very low
//! 0x70..0x7C LOD distances       0x80..0x8C render masks
//! ```
//!
//! Each model list is a `{ pointer, count }` header of model pointers. A model (0x30) holds its
//! geometries, one shader index per geometry and an AABB per geometry. A geometry (0x98) points at
//! a vertex buffer and a 16-bit index buffer in the graphics pages; both are used as is for GPU
//! upload, with an input layout built from the vertex declaration.

use crate::res::{Block, Resource};
use crate::texture::{Texture, TextureDictionary};

pub const YDR_VERSION: u32 = 165;
pub const YDD_VERSION: u32 = 165;

/// Level of detail, nearest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Lod {
    High = 0,
    Medium = 1,
    Low = 2,
    VeryLow = 3,
}

impl Lod {
    pub const ALL: [Lod; 4] = [Lod::High, Lod::Medium, Lod::Low, Lod::VeryLow];

    pub const fn name(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::VeryLow => "very low",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Aabb {
    pub const EMPTY: Aabb = Aabb { min: [f32::MAX; 3], max: [f32::MIN; 3] };

    pub fn union(self, o: Aabb) -> Aabb {
        Aabb {
            min: [self.min[0].min(o.min[0]), self.min[1].min(o.min[1]), self.min[2].min(o.min[2])],
            max: [self.max[0].max(o.max[0]), self.max[1].max(o.max[1]), self.max[2].max(o.max[2])],
        }
    }

    pub fn centre(&self) -> [f32; 3] {
        [
            (self.min[0] + self.max[0]) * 0.5,
            (self.min[1] + self.max[1]) * 0.5,
            (self.min[2] + self.max[2]) * 0.5,
        ]
    }

    pub fn is_valid(&self) -> bool {
        self.min[0] <= self.max[0] && self.min[1] <= self.max[1] && self.min[2] <= self.max[2]
    }
}

/// A drawable, read in place.
#[derive(Clone, Copy, Debug)]
pub struct Drawable<'r> {
    b: Block<'r>,
    /// Plain `DrawableBase`s (fragment parts) have no name or bound fields.
    full: bool,
}

impl<'r> Drawable<'r> {
    pub fn new(b: Block<'r>) -> Self {
        Self { b, full: true }
    }

    /// A `DrawableBase` without the name and bound fields, as fragments embed them.
    pub fn base(b: Block<'r>) -> Self {
        Self { b, full: false }
    }

    /// The drawable at the root of a `.ydr`.
    pub fn from_ydr(res: &'r Resource<'r>) -> Self {
        Self::new(res.root())
    }

    pub fn block(&self) -> Block<'r> {
        self.b
    }

    pub fn name(&self) -> &'r str {
        if self.full { self.b.str(0xA8).unwrap_or("") } else { "" }
    }

    pub fn shader_group(&self) -> Option<ShaderGroup<'r>> {
        self.b.deref(0x10).map(ShaderGroup)
    }

    pub fn skeleton(&self) -> Option<Skeleton<'r>> {
        self.b.deref(0x18).map(Skeleton)
    }

    pub fn sphere(&self) -> ([f32; 3], f32) {
        (self.b.vec3(0x20), self.b.f32(0x2C))
    }

    pub fn aabb(&self) -> Aabb {
        Aabb { min: self.b.vec3(0x30), max: self.b.vec3(0x40) }
    }

    pub fn lod_distance(&self, lod: Lod) -> f32 {
        self.b.f32(0x70 + lod as usize * 4)
    }

    pub fn render_mask(&self, lod: Lod) -> u32 {
        self.b.u32(0x80 + lod as usize * 4)
    }

    /// The models of one LOD.
    pub fn models(&self, lod: Lod) -> impl Iterator<Item = Model<'r>> + use<'r> {
        let list = self.b.deref(0x50 + lod as usize * 8);
        list.into_iter().flat_map(|l| l.ptr_list(0)).map(Model)
    }

    pub fn has_lod(&self, lod: Lod) -> bool {
        self.b.u64(0x50 + lod as usize * 8) != 0
    }

    /// The nearest LOD at or after `lod` that has models.
    pub fn best_lod(&self, lod: Lod) -> Option<Lod> {
        Lod::ALL[lod as usize..].iter().copied().find(|&l| self.has_lod(l))
    }

    /// The LOD to draw at a distance, from the drawable's own thresholds.
    pub fn lod_for(&self, distance: f32) -> Option<Lod> {
        let pick = Lod::ALL
            .iter()
            .copied()
            .find(|&l| self.has_lod(l) && distance <= self.lod_distance(l))
            .or_else(|| self.best_lod(Lod::VeryLow));
        pick.or_else(|| self.best_lod(Lod::High))
    }

    /// The collision bound embedded in a `.ydr`.
    pub fn bound(&self) -> Option<Block<'r>> {
        if self.full { self.b.deref(0xC8) } else { None }
    }

    /// Light attributes: `(array, count)`, each 0xA8 bytes.
    pub fn lights(&self) -> impl ExactSizeIterator<Item = Block<'r>> + use<'r> {
        let n = if self.full { 0xB0 } else { 0 };
        let l = self.b.struct_list(n, 0xA8);
        let take = if self.full { l.len() } else { 0 };
        l.take(take)
    }
}

/// A model: geometries sharing a bone binding and render mask.
#[derive(Clone, Copy, Debug)]
pub struct Model<'r>(Block<'r>);

impl<'r> Model<'r> {
    pub fn geometry_count(&self) -> usize {
        self.0.u16(0x10) as usize
    }

    pub fn geometries(&self) -> impl Iterator<Item = Geometry<'r>> + use<'r> {
        let m = self.0;
        let n = self.geometry_count();
        let (arr, _) = m.list(0x08);
        let res = m.resource();
        let maps = m.deref(0x20);
        let bounds = m.deref(0x18);
        (0..if arr.is_some() { n } else { 0 }).filter_map(move |i| {
            let g = res.at(arr.unwrap().u64(i * 8))?;
            let shader = maps.map_or(0, |s| s.u16(i * 2));
            // With several geometries the first box covers them all.
            let bi = if n > 1 { i + 1 } else { 0 };
            let aabb = bounds
                .map_or(Aabb::EMPTY, |b| Aabb { min: b.vec3(bi * 32), max: b.vec3(bi * 32 + 16) });
            Some(Geometry { b: g, shader, aabb })
        })
    }

    /// The bone a rigid model is attached to, or `None` for skinned models.
    pub fn bone_index(&self) -> Option<u16> {
        let sb = self.0.u32(0x28);
        let skinned = sb & 0xFF != 0;
        (!skinned).then_some((sb >> 24) as u16)
    }

    pub fn is_skinned(&self) -> bool {
        self.0.u32(0x28) & 0xFF != 0
    }

    pub fn render_mask(&self) -> u16 {
        self.0.u16(0x2C)
    }
}

/// One draw call's worth of vertices and indices with a shader.
#[derive(Clone, Copy, Debug)]
pub struct Geometry<'r> {
    b: Block<'r>,
    /// Index into the shader group.
    pub shader: u16,
    pub aabb: Aabb,
}

impl<'r> Geometry<'r> {
    fn vertex_buffer(&self) -> Option<Block<'r>> {
        self.b.deref(0x18)
    }

    pub fn block(&self) -> Block<'r> {
        self.b
    }

    /// Where the geometry's buffers keep their data pointers, as offsets into the system pages:
    /// both data pointers of each of the four vertex buffers and the one of each index buffer.
    pub fn data_pointer_fields(&self) -> impl Iterator<Item = usize> + use<'r> {
        let b = self.b;
        let at = |blk: Block<'r>, o: usize| ((blk.ptr() & 0x0FFF_FFFF) as usize) + o;
        (0..4).flat_map(move |i| {
            let vb = b.deref(0x18 + 8 * i).filter(|v| v.ptr() >> 28 == 5);
            let ib = b.deref(0x38 + 8 * i).filter(|v| v.ptr() >> 28 == 5);
            let v = vb.map(|v| [at(v, 0x10), at(v, 0x20)]);
            v.into_iter().flatten().chain(ib.map(|x| at(x, 0x10)))
        })
    }

    pub fn declaration(&self) -> VertexDecl {
        let d = self.vertex_buffer().and_then(|v| v.deref(0x30));
        d.map_or(VertexDecl::default(), |d| VertexDecl {
            flags: d.u32(0),
            stride: d.u16(4),
            types: d.u64(8),
        })
    }

    pub fn vertex_stride(&self) -> usize {
        self.vertex_buffer().map_or(0, |v| v.u16(0x08) as usize)
    }

    pub fn vertex_count(&self) -> usize {
        self.vertex_buffer().map_or(0, |v| v.u32(0x18) as usize)
    }

    /// The interleaved vertices, borrowed from the graphics pages.
    pub fn vertices(&self) -> &'r [u8] {
        let Some(v) = self.vertex_buffer() else { return &[] };
        let ptr = if v.u64(0x10) != 0 { v.u64(0x10) } else { v.u64(0x20) };
        let len = v.u16(0x08) as usize * v.u32(0x18) as usize;
        v.resource().bytes(ptr, len).unwrap_or(&[])
    }

    pub fn index_count(&self) -> usize {
        self.b.deref(0x38).map_or(0, |i| i.u32(0x08) as usize)
    }

    /// The 16-bit triangle-list indices as raw bytes.
    pub fn indices(&self) -> &'r [u8] {
        let Some(i) = self.b.deref(0x38) else { return &[] };
        i.resource().bytes(i.u64(0x10), i.u32(0x08) as usize * 2).unwrap_or(&[])
    }

    pub fn index(&self, i: usize) -> u16 {
        let s = self.indices();
        s.get(i * 2..i * 2 + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn triangle_count(&self) -> usize {
        self.b.u32(0x5C) as usize
    }

    /// Skeleton bone indices for the blend indices of a skinned geometry.
    pub fn bone_ids(&self) -> impl ExactSizeIterator<Item = u16> + use<'r> {
        let n = self.b.u16(0x72) as usize;
        let arr = self.b.deref(0x68);
        let n = if arr.is_some() { n } else { 0 };
        (0..n).map(move |i| arr.unwrap().u16(i * 2))
    }
}

/// Vertex component semantics, in declaration order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Semantic {
    Position,
    BlendWeights,
    BlendIndices,
    Normal,
    Colour0,
    Colour1,
    TexCoord(u8),
    Tangent,
    Binormal,
}

impl Semantic {
    pub const fn from_index(i: u32) -> Self {
        match i {
            0 => Self::Position,
            1 => Self::BlendWeights,
            2 => Self::BlendIndices,
            3 => Self::Normal,
            4 => Self::Colour0,
            5 => Self::Colour1,
            6..=13 => Self::TexCoord((i - 6) as u8),
            14 => Self::Tangent,
            _ => Self::Binormal,
        }
    }
}

/// A vertex component's storage type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComponentType {
    Nothing,
    Half2,
    Float,
    Half4,
    FloatUnk,
    Float2,
    Float3,
    Float4,
    UByte4,
    Colour,
    Rgba8Snorm,
    Unknown(u8),
}

impl ComponentType {
    pub const fn from_code(c: u8) -> Self {
        match c {
            0 => Self::Nothing,
            1 => Self::Half2,
            2 => Self::Float,
            3 => Self::Half4,
            4 => Self::FloatUnk,
            5 => Self::Float2,
            6 => Self::Float3,
            7 => Self::Float4,
            8 => Self::UByte4,
            9 => Self::Colour,
            10 => Self::Rgba8Snorm,
            c => Self::Unknown(c),
        }
    }

    pub const fn size(self) -> usize {
        match self {
            Self::Half2 | Self::Float | Self::UByte4 | Self::Colour | Self::Rgba8Snorm => 4,
            Self::Half4 | Self::Float2 => 8,
            Self::Float3 => 12,
            Self::Float4 => 16,
            _ => 0,
        }
    }

    /// The matching `DXGI_FORMAT` for an input layout.
    pub const fn dxgi(self) -> u32 {
        match self {
            Self::Half2 => 34,      // R16G16_FLOAT
            Self::Float => 41,      // R32_FLOAT
            Self::Half4 => 10,      // R16G16B16A16_FLOAT
            Self::Float2 => 16,     // R32G32_FLOAT
            Self::Float3 => 6,      // R32G32B32_FLOAT
            Self::Float4 => 2,      // R32G32B32A32_FLOAT
            Self::UByte4 => 30,     // R8G8B8A8_UINT
            Self::Colour => 28,     // R8G8B8A8_UNORM
            Self::Rgba8Snorm => 31, // R8G8B8A8_SNORM
            _ => 0,
        }
    }
}

/// Which components a vertex holds, their types and the stride.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct VertexDecl {
    pub flags: u32,
    pub stride: u16,
    pub types: u64,
}

/// One component of a vertex declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Element {
    pub semantic: Semantic,
    pub ty: ComponentType,
    pub offset: usize,
}

impl VertexDecl {
    pub fn component_type(&self, i: u32) -> ComponentType {
        ComponentType::from_code(((self.types >> (i * 4)) & 0xF) as u8)
    }

    pub fn elements(&self) -> impl Iterator<Item = Element> + '_ {
        let mut offset = 0;
        (0..16).filter(|i| self.flags >> i & 1 != 0).map(move |i| {
            let ty = self.component_type(i);
            let e = Element { semantic: Semantic::from_index(i), ty, offset };
            offset += ty.size();
            e
        })
    }

    pub fn element(&self, s: Semantic) -> Option<Element> {
        self.elements().find(|e| e.semantic == s)
    }
}

/// Reads one component of a vertex as floats (half and normalized types converted).
pub fn read_component(vertex: &[u8], e: Element) -> [f32; 4] {
    let o = e.offset;
    let f = |i: usize| {
        vertex
            .get(o + i * 4..o + i * 4 + 4)
            .map_or(0., |b| f32::from_le_bytes(b.try_into().unwrap()))
    };
    let h = |i: usize| {
        vertex
            .get(o + i * 2..o + i * 2 + 2)
            .map_or(0., |b| half_to_f32(u16::from_le_bytes([b[0], b[1]])))
    };
    let b = |i: usize| vertex.get(o + i).copied().unwrap_or(0);
    match e.ty {
        ComponentType::Float => [f(0), 0., 0., 0.],
        ComponentType::Float2 => [f(0), f(1), 0., 0.],
        ComponentType::Float3 => [f(0), f(1), f(2), 0.],
        ComponentType::Float4 => [f(0), f(1), f(2), f(3)],
        ComponentType::Half2 => [h(0), h(1), 0., 0.],
        ComponentType::Half4 => [h(0), h(1), h(2), h(3)],
        ComponentType::Colour => {
            [b(0) as f32 / 255., b(1) as f32 / 255., b(2) as f32 / 255., b(3) as f32 / 255.]
        }
        ComponentType::UByte4 => [b(0) as f32, b(1) as f32, b(2) as f32, b(3) as f32],
        ComponentType::Rgba8Snorm => {
            let s = |i| (b(i) as i8 as f32 / 127.).max(-1.);
            [s(0), s(1), s(2), s(3)]
        }
        _ => [0.; 4],
    }
}

/// IEEE half to single precision.
pub fn half_to_f32(h: u16) -> f32 {
    let s = ((h >> 15) as u32) << 31;
    let e = ((h >> 10) & 0x1F) as u32;
    let m = (h & 0x3FF) as u32;
    let bits = match (e, m) {
        (0, 0) => s,
        (0, m) => {
            // Subnormal: normalize.
            let shift = m.leading_zeros() - 21;
            s | ((113 - shift) << 23) | ((m << (shift + 1)) & 0x3FF) << 13
        }
        (31, 0) => s | 0x7F80_0000,
        (31, m) => s | 0x7F80_0000 | (m << 13),
        (e, m) => s | ((e + 112) << 23) | (m << 13),
    };
    f32::from_bits(bits)
}

/// The shaders of a drawable, and the textures embedded with them.
#[derive(Clone, Copy, Debug)]
pub struct ShaderGroup<'r>(Block<'r>);

impl<'r> ShaderGroup<'r> {
    pub fn texture_dictionary(&self) -> Option<TextureDictionary<'r>> {
        self.0.deref(0x08).map(TextureDictionary::new)
    }

    pub fn len(&self) -> usize {
        self.0.u16(0x18) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn shaders(&self) -> impl Iterator<Item = Shader<'r>> + use<'r> {
        self.0.ptr_list(0x10).map(Shader)
    }

    pub fn shader(&self, i: usize) -> Option<Shader<'r>> {
        let (arr, n) = self.0.list(0x10);
        if i >= n {
            return None;
        }
        self.0.resource().at(arr?.u64(i * 8)).map(Shader)
    }
}

/// A shader instance: the effect's name hash and its parameter values.
#[derive(Clone, Copy, Debug)]
pub struct Shader<'r>(Block<'r>);

/// A shader parameter's value.
#[derive(Clone, Copy, Debug)]
pub enum ParamValue<'r> {
    /// A texture: embedded with pixels, or a reference by name to one in a `.ytd`.
    Texture(Option<Texture<'r>>),
    Vector([f32; 4]),
    /// An array of `count` vectors.
    Array(Block<'r>, usize),
}

impl<'r> Shader<'r> {
    /// JOAAT of the effect, e.g. `normal_spec`.
    pub fn name_hash(&self) -> u32 {
        self.0.u32(0x08)
    }

    /// JOAAT of the preset file, e.g. `normal_spec.sps`.
    pub fn file_hash(&self) -> u32 {
        self.0.u32(0x18)
    }

    pub fn render_bucket(&self) -> u8 {
        self.0.u8(0x11)
    }

    pub fn param_count(&self) -> usize {
        self.0.u8(0x10) as usize
    }

    /// `(name hash, value)` for each parameter.
    pub fn params(&self) -> impl Iterator<Item = (u32, ParamValue<'r>)> + use<'r> {
        let n = self.param_count();
        let p = self.0.deref(0x00);
        let res = self.0.resource();
        // Parameters: n x 16 bytes, then the vector data, then n name hashes.
        let data_len: usize = p.map_or(0, |p| {
            (0..n)
                .map(|i| match p.u8(i * 16) {
                    0 => 0,
                    k => 16 * k as usize,
                })
                .sum()
        });
        (0..if p.is_some() { n } else { 0 }).map(move |i| {
            let p = p.unwrap();
            let kind = p.u8(i * 16);
            let ptr = p.u64(i * 16 + 8);
            let hash = p.u32(n * 16 + data_len + i * 4);
            let v = match kind {
                0 => ParamValue::Texture(res.at(ptr).map(Texture::new)),
                1 => ParamValue::Vector(res.at(ptr).map_or([0.; 4], |b| b.vec4(0))),
                k => match res.at(ptr) {
                    Some(b) => ParamValue::Array(b, k as usize),
                    None => ParamValue::Vector([0.; 4]),
                },
            };
            (hash, v)
        })
    }

    /// The textures the shader samples, as `(parameter hash, texture)`.
    pub fn textures(&self) -> impl Iterator<Item = (u32, Texture<'r>)> + use<'r> {
        self.params().filter_map(|(h, v)| match v {
            ParamValue::Texture(Some(t)) => Some((h, t)),
            _ => None,
        })
    }

    pub fn param(&self, hash: u32) -> Option<ParamValue<'r>> {
        self.params().find(|(h, _)| *h == hash).map(|(_, v)| v)
    }
}

/// A skeleton: bones with their rest pose and the hierarchy.
#[derive(Clone, Copy, Debug)]
pub struct Skeleton<'r>(Block<'r>);

/// A bone's rest pose, read in place (0x50 bytes).
#[derive(Clone, Copy, Debug)]
pub struct Bone<'r>(Block<'r>);

impl<'r> Skeleton<'r> {
    pub fn bone_count(&self) -> usize {
        self.0.u16(0x5E) as usize
    }

    pub fn bones(&self) -> impl ExactSizeIterator<Item = Bone<'r>> + use<'r> {
        let n = self.bone_count();
        let arr = self.0.deref(0x20);
        let n = if arr.is_some() { n } else { 0 };
        (0..n).map(move |i| Bone(arr.unwrap().offset(i * 0x50)))
    }

    pub fn parent(&self, i: usize) -> Option<usize> {
        let p = self.0.deref(0x38)?.i16(i * 2);
        (p >= 0).then_some(p as usize)
    }

    /// The bone's rest transform, row-major 4x4 as stored (bone to parent).
    pub fn transform(&self, i: usize) -> Option<[f32; 16]> {
        let m = self.0.deref(0x30)?.offset(i * 64);
        Some(std::array::from_fn(|k| m.f32(k * 4)))
    }

    pub fn inverse_bind(&self, i: usize) -> Option<[f32; 16]> {
        let m = self.0.deref(0x28)?.offset(i * 64);
        Some(std::array::from_fn(|k| m.f32(k * 4)))
    }
}

impl<'r> Bone<'r> {
    pub fn rotation(&self) -> [f32; 4] {
        self.0.vec4(0x00)
    }

    pub fn translation(&self) -> [f32; 3] {
        self.0.vec3(0x10)
    }

    pub fn scale(&self) -> [f32; 3] {
        self.0.vec3(0x20)
    }

    pub fn parent(&self) -> Option<usize> {
        let p = self.0.i16(0x32);
        (p >= 0).then_some(p as usize)
    }

    pub fn name(&self) -> &'r str {
        self.0.str(0x38).unwrap_or("")
    }

    pub fn flags(&self) -> u16 {
        self.0.u16(0x40)
    }

    pub fn index(&self) -> i16 {
        self.0.i16(0x42)
    }

    /// The id animations address the bone by.
    pub fn tag(&self) -> u16 {
        self.0.u16(0x44)
    }
}

/// A drawable dictionary (`.ydd`): drawables by name hash.
#[derive(Clone, Copy, Debug)]
pub struct DrawableDictionary<'r>(Block<'r>);

impl<'r> DrawableDictionary<'r> {
    pub fn from_ydd(res: &'r Resource<'r>) -> Self {
        Self(res.root())
    }

    pub fn len(&self) -> usize {
        self.0.u16(0x38) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `(name hash, drawable)` pairs.
    pub fn entries(&self) -> impl Iterator<Item = (u32, Drawable<'r>)> + use<'r> {
        let hashes = self.0.deref(0x20);
        let (arr, n) = self.0.list(0x30);
        let res = self.0.resource();
        (0..if arr.is_some() { n } else { 0 }).filter_map(move |i| {
            let d = res.at(arr.unwrap().u64(i * 8))?;
            Some((hashes.map_or(0, |h| h.u32(i * 4)), Drawable::new(d)))
        })
    }

    pub fn get(&self, hash: u32) -> Option<Drawable<'r>> {
        self.entries().find(|(h, _)| *h == hash).map(|(_, d)| d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves() {
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0xC000), -2.0);
        assert_eq!(half_to_f32(0x0000), 0.0);
        assert_eq!(half_to_f32(0x0001), 5.960_464_5e-8);
        assert_eq!(half_to_f32(0x7BFF), 65504.0);
    }

    #[test]
    fn default_declaration() {
        // Position (float3), normal (float3), colour, uv (float2): CodeWalker's PNCT.
        let d =
            VertexDecl { flags: 0b100_1001 | (1 << 4), stride: 36, types: 0x7755_5555_5599_6996 };
        let e: Vec<_> = d.elements().map(|e| (e.semantic, e.offset)).collect();
        assert_eq!(
            e,
            [
                (Semantic::Position, 0),
                (Semantic::Normal, 12),
                (Semantic::Colour0, 24),
                (Semantic::TexCoord(0), 28)
            ]
        );
    }
}
