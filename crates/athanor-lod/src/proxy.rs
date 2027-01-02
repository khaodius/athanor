//! Proxy meshes for the hierarchy's levels: each proxy is its children's geometry merged in
//! its own space and simplified, the first level from the HD models' least detailed LODs and
//! each level above from the level below. Written out as Wavefront OBJ with a material per
//! diffuse texture, coloured by the texture's average, for finishing in a modelling tool.

use std::fmt::Write as _;

use athanor_world::math::{Mat4, Vec3};
use rayon::prelude::*;

use crate::hierarchy::{HdEntity, Hierarchy, Model as NodeModel, Node};
use crate::simplify::{TriMesh, simplify};
use crate::source::{Detail, Material, ModelSource};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProxyOptions {
    /// Share of the merged triangles each level keeps: LOD, SLOD1, SLOD2, SLOD3.
    pub ratio: [f32; 4],
    /// Fewest and most triangles a proxy has.
    pub min_triangles: usize,
    pub max_triangles: usize,
    /// How far, in metres, simplification may move the surface at each level.
    pub max_error: [f32; 4],
}

impl Default for ProxyOptions {
    fn default() -> Self {
        Self {
            ratio: [0.25, 0.08, 0.03, 0.015],
            min_triangles: 12,
            max_triangles: 30_000,
            max_error: [0.25, 1.5, 5., 12.],
        }
    }
}

/// A proxy: its mesh around its entity's position, and its materials.
#[derive(Debug, Clone, Default)]
pub struct Proxy {
    pub name: String,
    pub mesh: TriMesh,
    pub materials: Vec<Material>,
    /// The texture dictionary most of its triangles' textures come from.
    pub txd: u32,
    /// Triangles before and after simplifying.
    pub merged_triangles: usize,
}

impl Proxy {
    pub fn bounds(&self) -> ([f32; 3], [f32; 3]) {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in &self.mesh.positions {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        if self.mesh.positions.is_empty() { ([0.; 3], [0.; 3]) } else { (lo, hi) }
    }
}

/// The placement of a map entity's fields.
pub fn placement(position: [f32; 3], rotation: [f32; 4], scale_xy: f32, scale_z: f32) -> Mat4 {
    let s = if scale_xy == 0. || scale_z == 0. {
        Vec3::new(1., 1., 1.)
    } else {
        Vec3::new(scale_xy, scale_xy, scale_z)
    };
    let [x, y, z, w] = rotation;
    Mat4::from_trs(Vec3::from_array(position), [x, y, z, -w], s)
}

/// Collects geometry into one mesh, sharing materials by texture.
#[derive(Default)]
struct Merge {
    mesh: TriMesh,
    materials: Vec<Material>,
    txd_weight: Vec<(u32, usize)>,
}

impl Merge {
    fn add(
        &mut self,
        mesh: &TriMesh,
        materials: &[Material],
        txd: u32,
        t: &Mat4,
        offset: [f32; 3],
    ) {
        let map: Vec<u16> = materials
            .iter()
            .map(|m| {
                match self
                    .materials
                    .iter()
                    .position(|x| x.texture_hash == m.texture_hash && x.opaque == m.opaque)
                {
                    Some(i) => i as u16,
                    None => {
                        self.materials.push(m.clone());
                        (self.materials.len() - 1) as u16
                    }
                }
            })
            .collect();
        let base = self.mesh.positions.len() as u32;
        self.mesh.positions.extend(mesh.positions.iter().map(|p| {
            let w = t.transform_point(Vec3::from_array(*p));
            [w.x - offset[0], w.y - offset[1], w.z - offset[2]]
        }));
        self.mesh.corners.extend(mesh.corners.iter().map(|&(i, uv)| (i + base, uv)));
        self.mesh
            .materials
            .extend(mesh.materials.iter().map(|&m| map.get(m as usize).copied().unwrap_or(0)));
        match self.txd_weight.iter_mut().find(|(d, _)| *d == txd) {
            Some(e) => e.1 += mesh.triangle_count(),
            None => self.txd_weight.push((txd, mesh.triangle_count())),
        }
    }

    fn finish(self, name: String, level: usize, opt: &ProxyOptions) -> Proxy {
        let merged = self.mesh.triangle_count();
        let l = level.min(3);
        let target = ((merged as f32 * opt.ratio[l]) as usize)
            .clamp(opt.min_triangles, opt.max_triangles.max(opt.min_triangles));
        let mut mesh = simplify(&self.mesh, target, opt.max_error[l]);
        // Past the error limit and still too many: let the shape go to meet the budget.
        if mesh.triangle_count() > opt.max_triangles {
            mesh = simplify(&mesh, opt.max_triangles, f32::MAX);
        }
        let txd = self.txd_weight.iter().max_by_key(|(_, w)| *w).map_or(0, |(d, _)| *d);
        Proxy { name, mesh, materials: self.materials, txd, merged_triangles: merged }
    }
}

/// Builds every proxy of the hierarchy, level by level; entries for nodes that use an
/// existing model are `None`. `name(level, index)` names each proxy.
pub fn build_proxies(
    h: &Hierarchy,
    hd: &[HdEntity],
    models: &dyn ModelSource,
    opt: &ProxyOptions,
    name: impl Fn(usize, usize) -> String + Sync,
) -> Vec<Vec<Option<Proxy>>> {
    let mut out: Vec<Vec<Option<Proxy>>> = Vec::with_capacity(h.levels.len());
    for (level, nodes) in h.levels.iter().enumerate() {
        let below = out.last();
        let below_nodes = level.checked_sub(1).map(|l| &h.levels[l]);
        let built: Vec<Option<Proxy>> = nodes
            .par_iter()
            .enumerate()
            .map(|(i, n)| {
                if n.model != NodeModel::Proxy {
                    return None;
                }
                let mut m = Merge::default();
                for &c in &n.children {
                    let c = c as usize;
                    match below_nodes {
                        None => {
                            let f = &hd[c].fields;
                            if let Some(model) = models.model(f.archetype, Detail::Low) {
                                let t = placement(f.position, f.rotation, f.scale_xy, f.scale_z);
                                m.add(&model.mesh, &model.materials, model.txd, &t, n.position);
                            }
                        }
                        Some(bn) => add_node(
                            &mut m,
                            &bn[c],
                            below.and_then(|b| b[c].as_ref()),
                            models,
                            n.position,
                        ),
                    }
                }
                Some(m.finish(name(level, i), level, opt))
            })
            .collect();
        out.push(built);
    }
    out
}

fn add_node(
    m: &mut Merge,
    child: &Node,
    proxy: Option<&Proxy>,
    models: &dyn ModelSource,
    offset: [f32; 3],
) {
    match (child.model, proxy) {
        (NodeModel::Existing(a), _) => {
            if let Some(model) = models.model(a, Detail::Low) {
                let t = placement(child.position, child.rotation, child.scale_xy, child.scale_z);
                m.add(&model.mesh, &model.materials, model.txd, &t, offset);
            }
        }
        (NodeModel::Proxy, Some(p)) => {
            let t = Mat4::translation(child.position[0], child.position[1], child.position[2]);
            m.add(&p.mesh, &p.materials, p.txd, &t, offset);
        }
        (NodeModel::Proxy, None) => {}
    }
}

/// The proxy as a Wavefront OBJ (Z up, metres) and its material library, named `mtl`.
pub fn to_obj(p: &Proxy, mtl: &str) -> (String, String) {
    let mut obj = String::with_capacity(p.mesh.corners.len() * 40);
    let _ = writeln!(
        obj,
        "# {} : {} triangles from {}; Z up, metres",
        p.name,
        p.mesh.triangle_count(),
        p.merged_triangles
    );
    let _ = writeln!(obj, "mtllib {mtl}\no {}", p.name);
    for v in &p.mesh.positions {
        let _ = writeln!(obj, "v {} {} {}", v[0], v[1], v[2]);
    }
    for c in &p.mesh.corners {
        let _ = writeln!(obj, "vt {} {}", c.1[0], 1. - c.1[1]);
    }
    let mut order: Vec<usize> = (0..p.mesh.triangle_count()).collect();
    order.sort_by_key(|&t| p.mesh.materials[t]);
    let mut current = u16::MAX;
    for t in order {
        let mat = p.mesh.materials[t];
        if mat != current {
            current = mat;
            let _ = writeln!(obj, "usemtl {}", material_name(p, mat));
        }
        let c = |k: usize| (p.mesh.corners[t * 3 + k].0 + 1, t * 3 + k + 1);
        let (a, b, d) = (c(0), c(1), c(2));
        let _ = writeln!(obj, "f {}/{} {}/{} {}/{}", a.0, a.1, b.0, b.1, d.0, d.1);
    }
    let mut lib = String::new();
    for (i, m) in p.materials.iter().enumerate() {
        let [r, g, b, a] = m.colour.map(|c| c as f32 / 255.);
        let _ = writeln!(
            lib,
            "newmtl {}\nKd {r:.4} {g:.4} {b:.4}\nd {a:.4}\nmap_Kd {}.dds\n",
            material_name(p, i as u16),
            m.texture
        );
    }
    (obj, lib)
}

/// Most vertices one geometry takes: its indices are 16-bit.
const MAX_GEOMETRY_VERTICES: usize = 65_000;

/// The proxy as CodeWalker's drawable XML: one `default` shader per opaque material and one
/// `cutout` shader per alpha-tested one, each sampling its diffuse texture by name (looked up
/// in the archetype's texture dictionary and its parents), geometries split by material with
/// smooth normals, drawn at every distance (the entity LOD tree switches it).
pub fn to_ydr_xml(p: &Proxy) -> String {
    let (lo, hi) = p.bounds();
    let centre: [f32; 3] = std::array::from_fn(|k| (lo[k] + hi[k]) * 0.5);
    let radius = p
        .mesh
        .positions
        .iter()
        .map(|v| {
            let d: [f32; 3] = std::array::from_fn(|k| v[k] - centre[k]);
            (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
        })
        .fold(0f32, f32::max);

    // Smooth normals by position: face normals weighted by area.
    let mut normals = vec![[0f32; 3]; p.mesh.positions.len()];
    for t in p.mesh.corners.as_chunks::<3>().0 {
        let v = [t[0].0, t[1].0, t[2].0].map(|i| p.mesh.positions[i as usize]);
        let a: [f32; 3] = std::array::from_fn(|k| v[1][k] - v[0][k]);
        let b: [f32; 3] = std::array::from_fn(|k| v[2][k] - v[0][k]);
        let n = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        for c in t {
            for k in 0..3 {
                normals[c.0 as usize][k] += n[k];
            }
        }
    }
    for n in &mut normals {
        let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        *n = if l > 1e-12 { n.map(|x| x / l) } else { [0., 0., 1.] };
    }

    let mut x = String::with_capacity(p.mesh.corners.len() * 64 + 4096);
    let v3 = |v: [f32; 3]| format!("x=\"{}\" y=\"{}\" z=\"{}\"", v[0], v[1], v[2]);
    let _ = writeln!(
        x,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Drawable>\n <Name>{}</Name>",
        p.name
    );
    let _ = writeln!(
        x,
        " <BoundingSphereCenter {} />\n <BoundingSphereRadius value=\"{radius}\" />",
        v3(centre)
    );
    let _ = writeln!(x, " <BoundingBoxMin {} />\n <BoundingBoxMax {} />", v3(lo), v3(hi));
    let _ = writeln!(
        x,
        " <LodDistHigh value=\"9998\" />\n <LodDistMed value=\"9998\" />\n <LodDistLow value=\"9998\" />\n <LodDistVlow value=\"9998\" />"
    );
    let _ = writeln!(
        x,
        " <FlagsHigh value=\"1\" />\n <FlagsMed value=\"0\" />\n <FlagsLow value=\"0\" />\n <FlagsVlow value=\"0\" />"
    );
    let _ = writeln!(x, " <ShaderGroup>\n  <Shaders>");
    for m in &p.materials {
        let (name, bucket) = if m.opaque { ("default", 0) } else { ("cutout", 3) };
        let _ = writeln!(
            x,
            "   <Item>\n    <Name>{name}</Name>\n    <FileName>{name}.sps</FileName>\n    <RenderBucket value=\"{bucket}\" />\n    <Parameters>"
        );
        let _ = writeln!(
            x,
            "     <Item name=\"DiffuseSampler\" type=\"Texture\">\n      <Name>{}</Name>\n     </Item>",
            xml_text(&m.texture)
        );
        for (n, v) in [
            ("matMaterialColorScale", [1., 0., 0., 1.]),
            ("HardAlphaBlend", [1., 0., 0., 0.]),
            ("useTessellation", [0., 0., 0., 0.]),
            ("wetnessMultiplier", [1., 0., 0., 0.]),
            ("globalAnimUV1", [0., 1., 0., 0.]),
            ("globalAnimUV0", [1., 0., 0., 0.]),
        ] {
            let _ = writeln!(
                x,
                "     <Item name=\"{n}\" type=\"Vector\" x=\"{}\" y=\"{}\" z=\"{}\" w=\"{}\" />",
                v[0], v[1], v[2], v[3]
            );
        }
        let _ = writeln!(x, "    </Parameters>\n   </Item>");
    }
    let _ = writeln!(
        x,
        "  </Shaders>\n </ShaderGroup>\n <DrawableModelsHigh>\n  <Item>\n   <RenderMask value=\"255\" />\n   <Flags value=\"0\" />\n   <HasSkin value=\"0\" />\n   <BoneIndex value=\"0\" />\n   <Unknown1 value=\"0\" />\n   <Geometries>"
    );
    for mat in 0..p.materials.len() as u16 {
        // Vertices: one per (position, texture coordinates) pair, split before 16-bit runs out.
        let mut map: std::collections::HashMap<(u32, [u32; 2]), u16> = Default::default();
        let mut verts: Vec<(u32, [f32; 2])> = Vec::new();
        let mut idx: Vec<u16> = Vec::new();
        let flush = |x: &mut String, verts: &mut Vec<(u32, [f32; 2])>, idx: &mut Vec<u16>| {
            if idx.is_empty() {
                return;
            }
            let (mut a, mut b) = ([f32::MAX; 3], [f32::MIN; 3]);
            for (i, _) in verts.iter() {
                let v = p.mesh.positions[*i as usize];
                for k in 0..3 {
                    a[k] = a[k].min(v[k]);
                    b[k] = b[k].max(v[k]);
                }
            }
            let _ = writeln!(
                x,
                "    <Item>\n     <ShaderIndex value=\"{mat}\" />\n     <BoundingBoxMin {} w=\"0\" />\n     <BoundingBoxMax {} w=\"0\" />",
                v3(a),
                v3(b)
            );
            let _ = writeln!(
                x,
                "     <VertexBuffer>\n      <Flags value=\"0\" />\n      <Layout type=\"GTAV1\">\n       <Position />\n       <Normal />\n       <Colour0 />\n       <TexCoord0 />\n      </Layout>\n      <Data>"
            );
            for (i, uv) in verts.iter() {
                let v = p.mesh.positions[*i as usize];
                let n = normals[*i as usize];
                let _ = writeln!(
                    x,
                    "       {} {} {}   {} {} {}   255 255 255 255   {} {}",
                    v[0], v[1], v[2], n[0], n[1], n[2], uv[0], uv[1]
                );
            }
            let _ = writeln!(
                x,
                "      </Data>\n     </VertexBuffer>\n     <IndexBuffer>\n      <Data>"
            );
            for c in idx.chunks(24) {
                let line: Vec<String> = c.iter().map(u16::to_string).collect();
                let _ = writeln!(x, "       {}", line.join(" "));
            }
            let _ = writeln!(x, "      </Data>\n     </IndexBuffer>\n    </Item>");
            verts.clear();
            idx.clear();
        };
        for (t, &m) in p.mesh.corners.as_chunks::<3>().0.iter().zip(&p.mesh.materials) {
            if m != mat {
                continue;
            }
            if verts.len() + 3 > MAX_GEOMETRY_VERTICES {
                flush(&mut x, &mut verts, &mut idx);
                map.clear();
            }
            for &(i, uv) in t {
                let k = *map.entry((i, uv.map(f32::to_bits))).or_insert_with(|| {
                    verts.push((i, uv));
                    (verts.len() - 1) as u16
                });
                idx.push(k);
            }
        }
        flush(&mut x, &mut verts, &mut idx);
    }
    let _ = writeln!(x, "   </Geometries>\n  </Item>\n </DrawableModelsHigh>\n</Drawable>");
    x
}

fn xml_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn material_name(p: &Proxy, m: u16) -> String {
    p.materials.get(m as usize).map_or_else(
        || format!("mat{m}"),
        |x| if x.opaque { x.texture.clone() } else { format!("{}_alpha", x.texture) },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hierarchy::{Options, build};
    use std::sync::Arc;

    struct Boxes;

    impl ModelSource for Boxes {
        fn model(&self, _archetype: u32, _detail: Detail) -> Option<Arc<crate::source::Model>> {
            // A 2 m cube, subdivided so there is something to simplify.
            let b = crate::occlude::OrientedBox { centre: [0., 0., 1.], size: [2.; 3], yaw: 0. };
            let mut mesh = TriMesh::default();
            for t in b.triangles() {
                let base = mesh.positions.len() as u32;
                mesh.positions.extend_from_slice(&t);
                mesh.corners.extend([(base, [0., 0.]), (base + 1, [1., 0.]), (base + 2, [1., 1.])]);
                mesh.materials.push(0);
            }
            mesh.weld();
            let material = Material {
                texture: "brick".into(),
                texture_hash: 7,
                colour: [200, 100, 50, 255],
                opaque: true,
            };
            Some(Arc::new(crate::source::Model { mesh, materials: vec![material], txd: 99 }))
        }
    }

    #[test]
    fn proxies_merge_children_around_their_position() {
        let hd: Vec<HdEntity> = (0..4)
            .map(|i| HdEntity {
                fields: athanor_formats::map::EntityFields {
                    archetype: 1,
                    position: [i as f32 * 10., 0., 0.],
                    rotation: [0., 0., 0., 1.],
                    scale_xy: 1.,
                    scale_z: 1.,
                    lod_dist: 100.,
                    ..Default::default()
                },
                min: [i as f32 * 10. - 1., -1., 0.],
                max: [i as f32 * 10. + 1., 1., 2.],
            })
            .collect();
        let h = build(&hd, &Options::default(), |_| None);
        let p =
            build_proxies(&h, &hd, &Boxes, &ProxyOptions::default(), |l, i| format!("p{l}_{i}"));
        let lod = p[0][0].as_ref().unwrap();
        assert_eq!(lod.merged_triangles, 48);
        assert_eq!(lod.materials.len(), 1);
        assert_eq!(lod.txd, 99);
        let (lo, hi) = lod.bounds();
        let node = &h.levels[0][0];
        // Placed around the node: the first cube's left side at -16 from a centre at x 15.
        assert_eq!(node.position[0], 15.);
        assert!((lo[0] + 16.).abs() < 1e-4 && (hi[0] - 16.).abs() < 1e-4);
        // The SLOD is made from the LOD proxy.
        let slod = p[1][0].as_ref().unwrap();
        assert!(slod.mesh.triangle_count() > 0);
        let (obj, mtl) = to_obj(lod, "x.mtl");
        assert!(obj.contains("usemtl brick") && mtl.contains("map_Kd brick.dds"));
        // And as a drawable the game reads.
        let ydr = athanor_xml::drawable_import::xml_to_ydr(&to_ydr_xml(lod), None).unwrap();
        let res = athanor_formats::res::Resource::from_file(&ydr).unwrap();
        let d = athanor_formats::drawable::Drawable::from_ydr(&res);
        let m =
            athanor_world::mesh::convert(&d, athanor_formats::drawable::Lod::High, None).unwrap();
        assert_eq!(m.indices.len(), lod.mesh.triangle_count() * 3);
        assert_eq!(d.shader_group().unwrap().len(), 1);
    }
}
