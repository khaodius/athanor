//! Map file contents other than entities that the editor selects, as CodeWalker's selection
//! modes do: time cycle modifier boxes, car generators, grass batches, box occluders, distant
//! lights and interior instances. Each is a box in the world, drawn and picked in its mode.

use athanor_formats::map::{BoxOccluder, MapData, TimeCycleModifier};

use crate::math::{Mat4, Vec3};

/// What an item is, numbered as CodeWalker's selection modes are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    EntityExtension = 1,
    ArchetypeExtension = 2,
    TimeCycleModifier = 3,
    CarGenerator = 4,
    Grass = 5,
    WaterQuad = 6,
    WaterCalming = 7,
    WaterWave = 8,
    Collision = 9,
    NavMesh = 10,
    Path = 11,
    TrainTrack = 12,
    LodLight = 13,
    Interior = 14,
    Scenario = 15,
    Audio = 16,
    Occlusion = 17,
    /// A triangle of an occlusion mesh; picked in the occlusion mode with the box occluders.
    OccludeTriangle = 18,
    /// A nav mesh's cover or spawn point; picked in the nav mesh mode with the polygons.
    NavPoint = 19,
    /// A nav mesh's portal (climb, drop, ladder); picked in the nav mesh mode.
    NavPortal = 20,
    /// One bound of a collision file (a composite's child, or the file's only bound). The
    /// reference's `ymap` is the file's name and `index` is `part << 16`.
    CollisionBound = 21,
    /// A polygon of a collision mesh: `index` is `part << 16 | polygon`.
    CollisionPoly = 22,
    /// A vertex of a collision mesh: `index` is `part << 16 | vertex`.
    CollisionVertex = 23,
    /// A scenario chaining node; picked in the scenario mode with the points.
    ScenarioNode = 24,
}

impl ItemKind {
    /// The kind a selection mode index picks, if it is one of these.
    pub fn from_mode(mode: u8) -> Option<Self> {
        Some(match mode {
            1 => Self::EntityExtension,
            2 => Self::ArchetypeExtension,
            3 => Self::TimeCycleModifier,
            4 => Self::CarGenerator,
            5 => Self::Grass,
            6 => Self::WaterQuad,
            7 => Self::WaterCalming,
            8 => Self::WaterWave,
            9 => Self::Collision,
            10 => Self::NavMesh,
            11 => Self::Path,
            12 => Self::TrainTrack,
            13 => Self::LodLight,
            14 => Self::Interior,
            15 => Self::Scenario,
            16 => Self::Audio,
            17 => Self::Occlusion,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::TimeCycleModifier => "Time cycle modifier",
            Self::CarGenerator => "Car generator",
            Self::Grass => "Grass batch",
            Self::WaterQuad => "Water quad",
            Self::WaterCalming => "Water calming quad",
            Self::WaterWave => "Water wave quad",
            Self::Path => "Path node",
            Self::Collision => "Collision file",
            Self::NavMesh => "Nav mesh polygon",
            Self::Scenario => "Scenario point",
            Self::Audio => "Audio placement",
            Self::EntityExtension => "Entity extension",
            Self::ArchetypeExtension => "Archetype extension",
            Self::TrainTrack => "Train track node",
            Self::LodLight => "Distant light",
            Self::Interior => "Interior instance",
            Self::Occlusion => "Box occluder",
            Self::OccludeTriangle => "Occlusion triangle",
            Self::NavPoint => "Nav mesh point",
            Self::NavPortal => "Nav mesh portal",
            Self::CollisionBound => "Collision bound",
            Self::CollisionPoly => "Collision polygon",
            Self::CollisionVertex => "Collision vertex",
            Self::ScenarioNode => "Scenario chain node",
        }
    }

    /// A part of a collision file being edited, addressed by file name and part.
    pub fn is_collision_part(self) -> bool {
        matches!(self, Self::CollisionBound | Self::CollisionPoly | Self::CollisionVertex)
    }
}

/// A car generator's fields (`CCarGen`).
pub type CarGenInfo = athanor_formats::map::CarGenFields;

/// What an item holds, for the panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ItemData {
    TimeCycleModifier(TimeCycleModifier),
    CarGenerator(CarGenInfo),
    Grass {
        archetype: u32,
        instances: u32,
        lod_dist: u32,
        scale_range: [f32; 3],
        /// The batch's box; moving it moves the instances, which are stored relative to it.
        min: [f32; 3],
        max: [f32; 3],
    },
    Occlusion(BoxOccluder),
    NavPoint {
        area: u32,
        index: u32,
        point: athanor_formats::navmesh::NavPoint,
    },
    NavPortal {
        area: u32,
        index: u32,
        portal: athanor_formats::navmesh::NavPortal,
    },
    /// A triangle of an occlusion mesh: the mesh's index in its file and the corners.
    OccludeTriangle {
        model: u16,
        corners: [[f32; 3]; 3],
    },
    LodLight {
        /// `0xIIRRGGBB`.
        colour: u32,
        position: [f32; 3],
    },
    /// The interior instance's entity index in its map file.
    Interior {
        entity: u32,
    },
    Water(ItemKind, crate::water::WaterQuad),
    PathNode(athanor_formats::nodes::PathNode),
    Collision(athanor_formats::cachedat::BoundsItem),
    /// A nav mesh polygon: its cell's area id, its index there, its fields and the middle of
    /// its corners (moving that moves the polygon).
    NavPoly {
        area: u32,
        index: u32,
        poly: athanor_formats::navmesh::NavPoly,
        centre: [f32; 3],
    },
    /// A scenario point: its region's index and its index there, and its cluster's fields when
    /// it is in one.
    Scenario {
        region: u32,
        index: u32,
        point: crate::scenarios::ScenarioPoint,
        cluster: Option<crate::scenarios::ClusterFields>,
    },
    /// A scenario chaining node, and the fields of the edges leaving it (or arriving, for a
    /// chain's last node).
    ScenarioNode {
        region: u32,
        index: u32,
        node: crate::scenarios::ChainNode,
        edge: crate::scenarios::ChainEdge,
    },
    /// An audio placement: its file's index in the loaded list and its index there.
    Audio {
        file: u32,
        index: u32,
        placement: crate::audio::AudioPlacement,
    },
    /// An entity's or its archetype's extension, with the entity's index in its map file.
    Extension {
        archetype: bool,
        owner: u32,
        entity: u32,
        index: u32,
        ext: athanor_formats::map::ExtensionDef,
        position: [f32; 3],
    },
    TrainNode {
        track: u32,
        index: u32,
        kind: i32,
        position: [f32; 3],
    },
    /// One bound of a collision file: its type code, placement (row-major, translation in
    /// the last row), box in its own space, shape fields and material, and its composite
    /// flags when it is a composite's child.
    CollisionBound {
        file: u32,
        part: u16,
        ty: u8,
        world: [f32; 16],
        min: [f32; 3],
        max: [f32; 3],
        sphere_centre: [f32; 3],
        radius: f32,
        margin: f32,
        /// `MaterialIndex, ProceduralId, RoomId | PedDensity << 5, UnkFlags, PolyFlags,
        /// MaterialColorIndex`.
        material: [u8; 6],
        flags: Option<([u32; 2], [u32; 2])>,
        polys: u32,
        verts: u32,
    },
    /// A polygon of a collision mesh: its type, corners in the world (`count` of them),
    /// radius for spheres, capsules and cylinders, and material.
    CollisionPoly {
        file: u32,
        part: u16,
        poly: u16,
        ty: u8,
        count: u8,
        verts: [[f32; 3]; 4],
        vertex_ids: [u16; 4],
        radius: f32,
        material: athanor_formats::bounds::Material,
    },
    CollisionVertex {
        file: u32,
        part: u16,
        vertex: u16,
        position: [f32; 3],
    },
}

/// One selectable item: its data and box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapItem {
    pub data: ItemData,
    /// The box's placement; the box is `min..max` in its own space.
    pub transform: Mat4,
    pub min: Vec3,
    pub max: Vec3,
    pub centre: Vec3,
}

impl MapItem {
    pub fn kind(&self) -> ItemKind {
        match self.data {
            ItemData::TimeCycleModifier(_) => ItemKind::TimeCycleModifier,
            ItemData::CarGenerator(_) => ItemKind::CarGenerator,
            ItemData::Grass { .. } => ItemKind::Grass,
            ItemData::Occlusion(_) => ItemKind::Occlusion,
            ItemData::OccludeTriangle { .. } => ItemKind::OccludeTriangle,
            ItemData::NavPoint { .. } => ItemKind::NavPoint,
            ItemData::NavPortal { .. } => ItemKind::NavPortal,
            ItemData::LodLight { .. } => ItemKind::LodLight,
            ItemData::Interior { .. } => ItemKind::Interior,
            ItemData::Water(k, _) => k,
            ItemData::PathNode(_) => ItemKind::Path,
            ItemData::Collision(_) => ItemKind::Collision,
            ItemData::NavPoly { .. } => ItemKind::NavMesh,
            ItemData::Scenario { .. } => ItemKind::Scenario,
            ItemData::ScenarioNode { .. } => ItemKind::ScenarioNode,
            ItemData::Audio { .. } => ItemKind::Audio,
            ItemData::Extension { archetype: false, .. } => ItemKind::EntityExtension,
            ItemData::Extension { archetype: true, .. } => ItemKind::ArchetypeExtension,
            ItemData::TrainNode { .. } => ItemKind::TrainTrack,
            ItemData::CollisionBound { .. } => ItemKind::CollisionBound,
            ItemData::CollisionPoly { .. } => ItemKind::CollisionPoly,
            ItemData::CollisionVertex { .. } => ItemKind::CollisionVertex,
        }
    }

    fn world_box(data: ItemData, min: [f32; 3], max: [f32; 3]) -> Self {
        let (min, max) = (Vec3::from_array(min), Vec3::from_array(max));
        Self { data, transform: Mat4::IDENTITY, min, max, centre: (min + max) * 0.5 }
    }

    fn placed(data: ItemData, at: Vec3, q: [f32; 4], half: Vec3) -> Self {
        Self {
            data,
            transform: Mat4::from_trs(at, q, Vec3::new(1., 1., 1.)),
            min: half * -1.,
            max: half,
            centre: at,
        }
    }

    /// The distance along a ray to the item's box, if it hits; to the triangle itself for an
    /// occlusion triangle.
    pub fn hit(&self, origin: Vec3, dir: Vec3) -> Option<f32> {
        if let ItemData::OccludeTriangle { corners, .. } = self.data {
            return crate::collision::ray_triangle(origin, dir, &corners.map(Vec3::from_array));
        }
        let inv = self.transform.inverse_affine();
        let o = inv.transform_point(origin);
        let d = inv.transform_dir(dir);
        crate::gizmo::ray_box(o, d, self.min, self.max)
    }

    /// Where the move and rotate widget sits on the item, when the editor can move it: its
    /// anchor (position, or the middle of its box) and, for kinds with a heading, that heading
    /// as a turn about z.
    pub fn gizmo_transform(&self) -> Option<crate::gizmo::Transform> {
        use ItemData as D;
        let at = |p: [f32; 3], q: [f32; 4]| {
            Some(crate::gizmo::Transform {
                position: Vec3::from_array(p),
                rotation: q,
                scale: Vec3::new(1., 1., 1.),
            })
        };
        const NONE: [f32; 4] = [0., 0., 0., 1.];
        match self.data {
            D::CarGenerator(c) => at(c.position, rot_z(c.orient[1].atan2(c.orient[0]))),
            D::Occlusion(b) => at(b.centre, rot_z(b.rotation[1].atan2(b.rotation[0]))),
            D::OccludeTriangle { corners: c, .. } => {
                let m = |k: usize| (c[0][k] + c[1][k] + c[2][k]) / 3.;
                at([m(0), m(1), m(2)], NONE)
            }
            D::LodLight { position, .. } => at(position, NONE),
            D::PathNode(n) => at(n.position, NONE),
            D::TrainNode { position, .. } => at(position, NONE),
            D::Scenario { point, .. } => at(point.position, rot_z(point.heading)),
            D::ScenarioNode { node, .. } => at(node.position, NONE),
            D::NavPoly { centre, .. } => at(centre, NONE),
            D::NavPoint { point, .. } => at(point.position, NONE),
            D::NavPortal { portal: p, .. } => {
                let m = |k: usize| (p.from[k] + p.to[k]) * 0.5;
                at([m(0), m(1), m(2)], NONE)
            }
            D::Grass { min, max, .. } => {
                let m = |k: usize| (min[k] + max[k]) * 0.5;
                at([m(0), m(1), m(2)], NONE)
            }
            D::TimeCycleModifier(_) | D::Water(..) | D::Collision(_) => {
                at(self.centre.to_array(), NONE)
            }
            D::CollisionBound { world, .. } => {
                let (rotation, scale) = rotation_scale(&world);
                Some(crate::gizmo::Transform { position: self.centre, rotation, scale })
            }
            D::CollisionPoly { verts, count, .. } => {
                let n = (count as usize).clamp(1, 4);
                let mut c = Vec3::ZERO;
                for v in &verts[..n] {
                    c = c + Vec3::from_array(*v);
                }
                at((c * (1. / n as f32)).to_array(), NONE)
            }
            D::CollisionVertex { position, .. } => at(position, NONE),
            _ => None,
        }
    }

    /// The item's data placed at `to` instead of [`gizmo_transform`](Self::gizmo_transform):
    /// moved by the difference, and turned about z by it for kinds with a heading (an
    /// occlusion triangle turns whole, about its middle).
    pub fn transformed(&self, to: &crate::gizmo::Transform) -> Option<ItemData> {
        use ItemData as D;
        let from = self.gizmo_transform()?;
        let d = to.position - from.position;
        let shift = |p: [f32; 3]| [p[0] + d.x, p[1] + d.y, p[2] + d.z];
        let heading = yaw(to.rotation);
        let turned = |v: [f32; 2]| {
            let len = (v[0] * v[0] + v[1] * v[1]).sqrt();
            let len = if len > 1e-6 { len } else { 1. };
            [heading.cos() * len, heading.sin() * len]
        };
        Some(match self.data {
            D::CarGenerator(mut c) => {
                c.position = shift(c.position);
                c.orient = turned(c.orient);
                D::CarGenerator(c)
            }
            D::Occlusion(mut b) => {
                b.centre = shift(b.centre);
                b.rotation = turned(b.rotation);
                D::Occlusion(b)
            }
            D::OccludeTriangle { model, corners } => {
                let q = crate::gizmo::qmul(to.rotation, crate::gizmo::qconj(from.rotation));
                let corners = corners.map(|c| {
                    let v = crate::gizmo::qrotate(q, Vec3::from_array(c) - from.position);
                    (v + to.position).to_array()
                });
                D::OccludeTriangle { model, corners }
            }
            D::LodLight { colour, position } => D::LodLight { colour, position: shift(position) },
            D::PathNode(mut n) => {
                n.position = shift(n.position);
                D::PathNode(n)
            }
            D::TrainNode { track, index, kind, position } => {
                D::TrainNode { track, index, kind, position: shift(position) }
            }
            D::Scenario { region, index, mut point, mut cluster } => {
                point.position = shift(point.position);
                point.heading = heading;
                // A cluster's own point moves its sphere with it.
                if let Some(c) = cluster.as_mut() {
                    let at = shift([c.sphere[0], c.sphere[1], c.sphere[2]]);
                    c.sphere = [at[0], at[1], at[2], c.sphere[3]];
                }
                D::Scenario { region, index, point, cluster }
            }
            D::ScenarioNode { region, index, mut node, edge } => {
                node.position = shift(node.position);
                D::ScenarioNode { region, index, node, edge }
            }
            D::NavPoly { area, index, poly, centre } => {
                D::NavPoly { area, index, poly, centre: shift(centre) }
            }
            D::NavPoint { area, index, mut point } => {
                point.position = shift(point.position);
                D::NavPoint { area, index, point }
            }
            D::NavPortal { area, index, mut portal } => {
                portal.from = shift(portal.from);
                portal.to = shift(portal.to);
                D::NavPortal { area, index, portal }
            }
            D::Grass { archetype, instances, lod_dist, scale_range, min, max } => D::Grass {
                archetype,
                instances,
                lod_dist,
                scale_range,
                min: shift(min),
                max: shift(max),
            },
            D::TimeCycleModifier(mut t) => {
                t.aabb.min = shift(t.aabb.min);
                t.aabb.max = shift(t.aabb.max);
                D::TimeCycleModifier(t)
            }
            D::Water(k, mut q) => {
                for (v, s) in [(&mut q.min, d), (&mut q.max, d)] {
                    v[0] += s.x;
                    v[1] += s.y;
                }
                // Calming and wave quads have no height of their own.
                if k == ItemKind::WaterQuad {
                    q.z += d.z;
                }
                D::Water(k, q)
            }
            D::Collision(mut b) => {
                b.min = shift(b.min);
                b.max = shift(b.max);
                D::Collision(b)
            }
            D::CollisionBound {
                file,
                part,
                ty,
                world,
                min,
                max,
                sphere_centre,
                radius,
                margin,
                material,
                flags,
                polys,
                verts,
            } => {
                // Undo the widget's start (move to it, turn and scale back), then apply where
                // it is now: the bound turns and scales about the widget, along its own axes.
                let s = Vec3::new(
                    to.scale.x / from.scale.x.max(1e-6),
                    to.scale.y / from.scale.y.max(1e-6),
                    to.scale.z / from.scale.z.max(1e-6),
                );
                let back = rows(
                    Mat4::from_trs(from.position, from.rotation, Vec3::new(1., 1., 1.))
                        .inverse_affine(),
                );
                let ahead = rows(Mat4::from_trs(to.position, to.rotation, s));
                let world = athanor_formats::bounds::mul(
                    &athanor_formats::bounds::mul(&world, &back),
                    &ahead,
                );
                D::CollisionBound {
                    file,
                    part,
                    ty,
                    world,
                    min,
                    max,
                    sphere_centre,
                    radius,
                    margin,
                    material,
                    flags,
                    polys,
                    verts,
                }
            }
            D::CollisionPoly {
                file,
                part,
                poly,
                ty,
                count,
                mut verts,
                vertex_ids,
                radius,
                material,
            } => {
                let q = crate::gizmo::qmul(to.rotation, crate::gizmo::qconj(from.rotation));
                let s = Vec3::new(
                    to.scale.x / from.scale.x.max(1e-6),
                    to.scale.y / from.scale.y.max(1e-6),
                    to.scale.z / from.scale.z.max(1e-6),
                );
                for v in &mut verts[..(count as usize).min(4)] {
                    let r = Vec3::from_array(*v) - from.position;
                    let r = Vec3::new(r.x * s.x, r.y * s.y, r.z * s.z);
                    *v = (crate::gizmo::qrotate(q, r) + to.position).to_array();
                }
                let radius = radius * s.x.max(s.y).max(s.z);
                D::CollisionPoly {
                    file,
                    part,
                    poly,
                    ty,
                    count,
                    verts,
                    vertex_ids,
                    radius,
                    material,
                }
            }
            D::CollisionVertex { file, part, vertex, .. } => {
                D::CollisionVertex { file, part, vertex, position: to.position.to_array() }
            }
            _ => return None,
        })
    }

    /// Name and value pairs for the panel; `name` turns hashes into names.
    pub fn properties(&self, name: &dyn Fn(u32) -> String) -> Vec<(&'static str, String)> {
        let v3 = |p: [f32; 3]| format!("{:.3}, {:.3}, {:.3}", p[0], p[1], p[2]);
        match self.data {
            ItemData::TimeCycleModifier(t) => vec![
                ("Name", name(t.name)),
                ("Min", v3(t.aabb.min)),
                ("Max", v3(t.aabb.max)),
                ("Percentage", format!("{}", t.percentage)),
                ("Range", format!("{}", t.range)),
                ("Start hour", t.hours[0].to_string()),
                ("End hour", t.hours[1].to_string()),
            ],
            ItemData::CarGenerator(c) => vec![
                ("Model", if c.model == 0 { String::new() } else { name(c.model) }),
                ("Position", v3(c.position)),
                ("Orient", format!("{:.3}, {:.3}", c.orient[0], c.orient[1])),
                ("Perpendicular length", format!("{}", c.perpendicular_length)),
                ("Flags", c.flags.to_string()),
                (
                    "Body colours",
                    format!(
                        "{}, {}, {}, {}",
                        c.body_colours[0], c.body_colours[1], c.body_colours[2], c.body_colours[3]
                    ),
                ),
                ("Pop group", if c.pop_group == 0 { String::new() } else { name(c.pop_group) }),
                ("Livery", c.livery.to_string()),
            ],
            ItemData::Grass { archetype, instances, lod_dist, scale_range, min, max } => vec![
                ("Archetype", name(archetype)),
                ("Instances", instances.to_string()),
                ("LOD distance", lod_dist.to_string()),
                ("Scale range", v3(scale_range)),
                ("Min", v3(min)),
                ("Max", v3(max)),
            ],
            ItemData::NavPoint { point, .. } => vec![
                ("Position", v3(point.position)),
                ("Angle", point.angle.to_string()),
                ("Type", point.kind.to_string()),
            ],
            ItemData::NavPortal { portal: q, .. } => vec![
                ("Type", q.kind.to_string()),
                ("Angle", q.angle.to_string()),
                ("From", v3(q.from)),
                ("To", v3(q.to)),
                ("Poly from", q.poly_from.to_string()),
                ("Poly to", q.poly_to.to_string()),
                ("Area flags", format!("{:#010x}", q.area_flags)),
            ],
            ItemData::OccludeTriangle { model, corners } => vec![
                ("Mesh", model.to_string()),
                ("Corner 1", v3(corners[0])),
                ("Corner 2", v3(corners[1])),
                ("Corner 3", v3(corners[2])),
            ],
            ItemData::Occlusion(b) => vec![
                ("Centre", v3(b.centre)),
                ("Size", v3(b.size)),
                ("Rotation", format!("{:.3}, {:.3}", b.rotation[0], b.rotation[1])),
            ],
            ItemData::LodLight { colour, .. } => {
                let [r, g, b, i] = colour.to_le_bytes();
                vec![
                    ("Position", v3(self.centre.to_array())),
                    ("Colour", format!("{r}, {g}, {b}")),
                    ("Intensity", i.to_string()),
                ]
            }
            ItemData::Interior { entity } => vec![("Entity index", entity.to_string())],
            ItemData::Water(k, q) => {
                let mut v = vec![
                    ("Min", format!("{}, {}", q.min[0], q.min[1])),
                    ("Max", format!("{}, {}", q.max[0], q.max[1])),
                ];
                match k {
                    ItemKind::WaterCalming => v.push(("Dampening", q.dampening.to_string())),
                    ItemKind::WaterWave => {
                        v.push(("Amplitude", q.amplitude.to_string()));
                        v.push(("Direction", format!("{}, {}", q.direction[0], q.direction[1])));
                    }
                    _ => {
                        v.push(("Z", q.z.to_string()));
                        v.push(("Type", q.kind.to_string()));
                        v.push(("Invisible", q.invisible.to_string()));
                        v.push(("Limited depth", q.limited_depth.to_string()));
                        v.push(("No stencil", q.no_stencil.to_string()));
                        v.push((
                            "Alpha",
                            format!(
                                "{}, {}, {}, {}",
                                q.alpha[0], q.alpha[1], q.alpha[2], q.alpha[3]
                            ),
                        ));
                    }
                }
                v
            }
            ItemData::TrainNode { track, index, kind, position } => vec![
                ("Track", track.to_string()),
                ("Node", index.to_string()),
                ("Type", kind.to_string()),
                ("Position", v3(position)),
            ],
            ItemData::Collision(b) => vec![
                ("Name", name(b.name)),
                ("Min", v3(b.min)),
                ("Max", v3(b.max)),
                ("Layer", b.layer.to_string()),
            ],
            ItemData::CollisionBound {
                file,
                part,
                ty,
                world,
                min,
                max,
                polys,
                verts,
                flags,
                material,
                ..
            } => {
                let mut p = vec![
                    ("File", format!("{}.ybn", name(file))),
                    ("Bound", part.to_string()),
                    ("Type", bound_type_name(ty).to_string()),
                    ("Material", material[0].to_string()),
                    ("Position", v3([world[12], world[13], world[14]])),
                    ("Box min", v3(min)),
                    ("Box max", v3(max)),
                ];
                if polys > 0 || verts > 0 {
                    p.push(("Polygons", polys.to_string()));
                    p.push(("Vertices", verts.to_string()));
                }
                if let Some((f1, f2)) = flags {
                    p.push(("Type flags", format!("{:#010x}", f1[0])));
                    p.push(("Include flags", format!("{:#010x}", f1[1])));
                    if f2 != [0; 2] {
                        p.push(("Flags 2", format!("{:#010x}, {:#010x}", f2[0], f2[1])));
                    }
                }
                p
            }
            ItemData::CollisionPoly {
                file,
                part,
                poly,
                ty,
                count,
                verts,
                radius,
                material,
                ..
            } => {
                let mut p = vec![
                    ("File", format!("{}.ybn", name(file))),
                    ("Bound", part.to_string()),
                    ("Polygon", poly.to_string()),
                    ("Type", poly_type_name(ty).to_string()),
                ];
                const CORNER: [&str; 4] = ["Vertex 1", "Vertex 2", "Vertex 3", "Vertex 4"];
                for (k, v) in verts[..(count as usize).min(4)].iter().enumerate() {
                    p.push((CORNER[k], v3(*v)));
                }
                if matches!(ty, 1 | 2 | 4) {
                    p.push(("Radius", format!("{radius}")));
                }
                p.push(("Material", material.ty().to_string()));
                p
            }
            ItemData::CollisionVertex { file, part, vertex, position } => vec![
                ("File", format!("{}.ybn", name(file))),
                ("Bound", part.to_string()),
                ("Vertex", vertex.to_string()),
                ("Position", v3(position)),
            ],
            ItemData::Extension { archetype, owner, entity, index, ext, position } => vec![
                (
                    "Type",
                    ext.kind_name().map_or_else(|| format!("{:#010x}", ext.kind), str::to_string),
                ),
                ("Name", if ext.name == 0 { String::new() } else { name(ext.name) }),
                (if archetype { "Archetype" } else { "Entity archetype" }, name(owner)),
                ("Entity", entity.to_string()),
                ("Extension", index.to_string()),
                ("Offset", v3(ext.offset)),
                ("Position", v3(position)),
            ],
            ItemData::Audio { file, index, placement: a } => {
                let h = |v: u32| if v == 0 { String::new() } else { name(v) };
                let vol = |v: crate::audio::Volume| {
                    if a.shape == crate::audio::Shape::Sphere {
                        format!("{} r {:.2}", v3(v.position), v.radius)
                    } else {
                        format!("{} size {}", v3(v.position), v3(v.max.map(|m| m * 2.)))
                    }
                };
                let mut p = vec![
                    ("Type", a.kind.name().to_string()),
                    ("Name", h(a.name)),
                    ("File", file.to_string()),
                    ("Item", index.to_string()),
                    ("Shape", format!("{:?}", a.shape)),
                    ("Inner", vol(a.inner)),
                    ("Outer", vol(a.outer)),
                    ("Flags", format!("{:#010x}", a.flags)),
                ];
                match a.kind {
                    crate::audio::AudioKind::AmbientZone => {
                        p.push(("Rules", a.rules.to_string()));
                        p.push(("Environment rule", h(a.extra)));
                    }
                    crate::audio::AudioKind::AmbientRule => {
                        p.push(("Child sound", h(a.sound)));
                        p.push(("Category", h(a.extra)));
                    }
                    crate::audio::AudioKind::StaticEmitter => {
                        p.push(("Child sound", h(a.sound)));
                        p.push(("Radio station", h(a.extra)));
                    }
                }
                if a.minutes != (0, 0) {
                    let t = |m: u16| format!("{:02}:{:02}", m / 60, m % 60);
                    p.push(("Time", format!("{} - {}", t(a.minutes.0), t(a.minutes.1))));
                }
                p
            }
            ItemData::ScenarioNode { region, index, node: n, edge: e } => {
                let h = |v: u32| if v == 0 { String::new() } else { name(v) };
                let pick = |l: &[&str], i: u8| {
                    l.get(i as usize).map_or_else(|| i.to_string(), |s| s.to_string())
                };
                vec![
                    ("Region", region.to_string()),
                    ("Node", index.to_string()),
                    ("Position", v3(n.position)),
                    ("Scenario type", h(n.kind)),
                    ("Prop", h(n.prop)),
                    ("Incoming edges", n.incoming.to_string()),
                    ("Outgoing edges", n.outgoing.to_string()),
                    ("Edge action", pick(&crate::scenarios::EDGE_ACTIONS, e.action)),
                    ("Edge nav mode", pick(&crate::scenarios::NAV_MODES, e.nav_mode)),
                    ("Edge nav speed", pick(&crate::scenarios::NAV_SPEEDS, e.nav_speed)),
                ]
            }
            ItemData::Scenario { region, index, point: p, cluster } => {
                let h = |v: u32| if v == 0 { String::new() } else { name(v) };
                let mut c = vec![];
                if let Some(c0) = cluster {
                    c.push(("Cluster centre", v3([c0.sphere[0], c0.sphere[1], c0.sphere[2]])));
                    c.push(("Cluster radius", format!("{:.2}", c0.sphere[3])));
                    c.push(("Cluster spawn delay", format!("{:.1}", c0.next_spawn_delay)));
                    c.push(("Cluster needs all points", c0.all_required.to_string()));
                }
                let mut v = vec![
                    ("Region", region.to_string()),
                    ("Point", index.to_string()),
                    ("Type", h(p.kind)),
                    ("Model set", h(p.model_set)),
                    ("Position", v3(p.position)),
                    ("Heading", format!("{:.1}", p.heading.to_degrees())),
                    ("Group", h(p.group)),
                    ("Interior", h(p.interior)),
                    ("Required map", h(p.required_map)),
                    ("Probability", p.probability.to_string()),
                    (
                        "Available in",
                        ["Both", "SP only", "MP only"]
                            .get(p.available_in as usize)
                            .map_or_else(|| p.available_in.to_string(), |s| s.to_string()),
                    ),
                    ("Time", format!("{} - {}", p.start_hour, p.end_hour)),
                    ("Radius", p.radius.to_string()),
                    ("Time till leaves", p.time_till_leaves.to_string()),
                    ("Flags", format!("{:#010x}", p.flags)),
                    ("Cluster", p.cluster.map_or_else(String::new, |c| c.to_string())),
                ];
                v.extend(c);
                v
            }
            ItemData::NavPoly { area, index, poly, .. } => vec![
                ("Area", format!("{area} ({}, {})", area % 100, area / 100)),
                ("Polygon", index.to_string()),
                ("Part", poly.part_id().to_string()),
                ("Vertices", poly.index_count.to_string()),
                ("Portal links", poly.portal_links().to_string()),
                ("Flags", format!("{}, {}, {}", poly.flags0, poly.flags1, poly.flags2)),
            ],
            ItemData::PathNode(n) => vec![
                ("Area", n.area.to_string()),
                ("Node", n.id.to_string()),
                ("Street", if n.street == 0 { String::new() } else { name(n.street) }),
                ("Position", v3(n.position)),
                ("Links", n.link_count.to_string()),
                ("Special", n.special().to_string()),
                (
                    "Flags",
                    format!(
                        "{}, {}, {}, {}, {}, {}",
                        n.flags[0], n.flags[1], n.flags[2], n.flags[3], n.flags[4], n.flags[5]
                    ),
                ),
            ],
        }
    }
}

/// A car generator as an item: a box as long as the generator, turned to face its way.
pub fn car_gen_item(info: CarGenInfo) -> MapItem {
    let h = info.perpendicular_length * 0.5;
    let q = rot_z(info.orient[1].atan2(info.orient[0]));
    MapItem::placed(
        ItemData::CarGenerator(info),
        Vec3::from_array(info.position),
        q,
        Vec3::new(h, h, h),
    )
}

/// A time cycle modifier as an item: its box.
pub fn tcm_item(t: TimeCycleModifier) -> MapItem {
    MapItem::world_box(ItemData::TimeCycleModifier(t), t.aabb.min, t.aabb.max)
}

/// A grass batch as an item: its box.
pub fn grass_item(g: &athanor_formats::map_write::GrassBatchFields) -> MapItem {
    MapItem::world_box(
        ItemData::Grass {
            archetype: g.archetype,
            instances: g.instances.len() as u32,
            lod_dist: g.lod_dist,
            scale_range: g.scale_range,
            min: g.min,
            max: g.max,
        },
        g.min,
        g.max,
    )
}

/// An occlusion mesh's triangle as an item: its box, a little thick so flat ones show.
pub fn occlude_item(model: u16, corners: [[f32; 3]; 3]) -> MapItem {
    let (mut mn, mut mx) = ([f32::MAX; 3], [f32::MIN; 3]);
    for c in corners {
        for k in 0..3 {
            mn[k] = mn[k].min(c[k] - 0.05);
            mx[k] = mx[k].max(c[k] + 0.05);
        }
    }
    MapItem::world_box(ItemData::OccludeTriangle { model, corners }, mn, mx)
}

/// A box occluder as an item: its box, turned about z.
pub fn occluder_item(b: BoxOccluder) -> MapItem {
    let half = Vec3::new(b.size[0] * 0.5, b.size[1] * 0.5, b.size[2] * 0.5);
    let q = rot_z(b.rotation[1].atan2(b.rotation[0]));
    MapItem::placed(ItemData::Occlusion(b), Vec3::from_array(b.centre), q, half)
}

/// The item for edited data of a kind the editor saves: car generators, time cycle modifiers
/// and box occluders.
pub fn editable_item(data: ItemData) -> Option<MapItem> {
    match data {
        ItemData::CarGenerator(c) => Some(car_gen_item(c)),
        ItemData::TimeCycleModifier(t) => Some(tcm_item(t)),
        ItemData::Occlusion(b) => Some(occluder_item(b)),
        ItemData::OccludeTriangle { model, corners } => Some(occlude_item(model, corners)),
        ItemData::LodLight { colour, position } => Some(light_item(position, colour)),
        _ => None,
    }
}

fn rot_z(angle: f32) -> [f32; 4] {
    let (s, c) = (angle * 0.5).sin_cos();
    [0., 0., s, c]
}

/// The turn about z of a rotation, in radians.
fn yaw(q: [f32; 4]) -> f32 {
    let [x, y, z, w] = q;
    (2. * (w * z + x * y)).atan2(1. - 2. * (y * y + z * z))
}

/// An item by map file, kind and index among that kind's items there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ItemRef {
    pub ymap: u32,
    pub kind: ItemKind,
    pub index: u32,
}

/// The items of a map file, apart from distant lights and interiors, which come from what the
/// map already holds.
pub fn map_items(m: &MapData<'_>) -> Vec<MapItem> {
    let mut out = Vec::new();
    for t in m.time_cycle_modifiers() {
        out.push(tcm_item(t));
    }
    for c in m.car_generators() {
        out.push(car_gen_item(c.fields()));
    }
    for g in m.grass_batches() {
        let bb = g.aabb();
        out.push(MapItem::world_box(
            ItemData::Grass {
                archetype: g.archetype(),
                instances: g.len() as u32,
                lod_dist: g.lod_dist(),
                scale_range: g.scale_range(),
                min: bb.min,
                max: bb.max,
            },
            bb.min,
            bb.max,
        ));
    }
    for b in m.box_occluders() {
        out.push(occluder_item(b));
    }
    for (i, o) in m.occlude_model_fields().enumerate() {
        for t in o.triangles() {
            out.push(occlude_item(i as u16, t));
        }
    }
    out
}

/// A water quad as an item: its rectangle, a metre thick at its height.
pub fn water_item(kind: ItemKind, q: &crate::water::WaterQuad) -> MapItem {
    MapItem::world_box(
        ItemData::Water(kind, *q),
        [q.min[0], q.min[1], q.z - 0.5],
        [q.max[0], q.max[1], q.z + 0.5],
    )
}

/// A path node as an item: a metre box.
pub fn path_item(n: &athanor_formats::nodes::PathNode) -> MapItem {
    let p = n.position;
    MapItem::world_box(
        ItemData::PathNode(*n),
        [p[0] - 0.5, p[1] - 0.5, p[2] - 0.5],
        [p[0] + 0.5, p[1] + 0.5, p[2] + 0.5],
    )
}

/// A train track node as an item: a metre box.
pub fn train_item(track: u32, index: u32, position: [f32; 3], kind: i32) -> MapItem {
    let p = position;
    MapItem::world_box(
        ItemData::TrainNode { track, index, kind, position },
        [p[0] - 0.5, p[1] - 0.5, p[2] - 0.5],
        [p[0] + 0.5, p[1] + 0.5, p[2] + 0.5],
    )
}

/// A bound type code's name, as CodeWalker names the types.
pub fn bound_type_name(ty: u8) -> &'static str {
    match ty {
        0 => "Sphere",
        1 => "Capsule",
        3 => "Box",
        4 => "Geometry",
        8 => "GeometryBVH",
        10 => "Composite",
        12 => "Disc",
        13 => "Cylinder",
        15 => "Cloth",
        _ => "Unknown",
    }
}

/// A collision polygon type code's name.
pub fn poly_type_name(ty: u8) -> &'static str {
    ["Triangle", "Sphere", "Capsule", "Box", "Cylinder"]
        .get(ty as usize)
        .copied()
        .unwrap_or("Unknown")
}

/// A row-major matrix (translation in the last row) as a [`Mat4`].
pub fn mat4_of(b: &[f32; 16]) -> Mat4 {
    Mat4(std::array::from_fn(|r| std::array::from_fn(|c| b[c * 4 + r])))
}

/// A [`Mat4`] as a row-major matrix with the translation in the last row.
pub fn rows(m: Mat4) -> [f32; 16] {
    std::array::from_fn(|i| m.0[i % 4][i / 4])
}

/// The turn and per-axis scale of a row-major matrix.
pub fn rotation_scale(b: &[f32; 16]) -> ([f32; 4], Vec3) {
    let axis = |k: usize| Vec3::new(b[k * 4], b[k * 4 + 1], b[k * 4 + 2]);
    let s = Vec3::new(axis(0).length(), axis(1).length(), axis(2).length());
    let inv = |x: f32| if x > 1e-9 { 1. / x } else { 0. };
    let (x, y, z) = (axis(0) * inv(s.x), axis(1) * inv(s.y), axis(2) * inv(s.z));
    // Columns of the rotation are the turned axes.
    let r = [[x.x, y.x, z.x], [x.y, y.y, z.y], [x.z, y.z, z.z]];
    let tr = r[0][0] + r[1][1] + r[2][2];
    let q = if tr > 0. {
        let k = (tr + 1.).sqrt() * 2.;
        [(r[2][1] - r[1][2]) / k, (r[0][2] - r[2][0]) / k, (r[1][0] - r[0][1]) / k, 0.25 * k]
    } else if r[0][0] > r[1][1] && r[0][0] > r[2][2] {
        let k = (1. + r[0][0] - r[1][1] - r[2][2]).sqrt() * 2.;
        [0.25 * k, (r[0][1] + r[1][0]) / k, (r[0][2] + r[2][0]) / k, (r[2][1] - r[1][2]) / k]
    } else if r[1][1] > r[2][2] {
        let k = (1. + r[1][1] - r[0][0] - r[2][2]).sqrt() * 2.;
        [(r[0][1] + r[1][0]) / k, 0.25 * k, (r[1][2] + r[2][1]) / k, (r[0][2] - r[2][0]) / k]
    } else {
        let k = (1. + r[2][2] - r[0][0] - r[1][1]).sqrt() * 2.;
        [(r[0][2] + r[2][0]) / k, (r[1][2] + r[2][1]) / k, 0.25 * k, (r[1][0] - r[0][1]) / k]
    };
    (crate::gizmo::qnormalize(q), s)
}

/// A part of a collision file being edited, as an item: a bound by its placed box, a
/// polygon by its corners' box, a vertex by a small box.
pub fn collision_part_item(r: ItemRef, y: &athanor_formats::ybn::Ybn) -> Option<MapItem> {
    use athanor_formats::ybn::{apply, node_box, poly_radius, poly_vertices};
    let (part, sub) = ((r.index >> 16) as u16, (r.index & 0xFFFF) as usize);
    let (n, world) = y.part(part)?;
    let file = r.ymap;
    match r.kind {
        ItemKind::CollisionBound => {
            let (min, max) = node_box(n);
            let g = n.geometry();
            let data = ItemData::CollisionBound {
                file,
                part,
                ty: n.head[0x10],
                world,
                min,
                max,
                sphere_centre: n.sphere_centre(),
                radius: n.sphere_radius(),
                margin: n.margin(),
                material: n.material_bytes(),
                flags: y.part_flags(part),
                polys: g.map_or(0, |g| g.polys.len() as u32),
                verts: g.map_or(0, |g| g.verts.len() as u32),
            };
            let mid = [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5, (min[2] + max[2]) * 0.5];
            Some(MapItem {
                data,
                transform: mat4_of(&world),
                min: Vec3::from_array(min),
                max: Vec3::from_array(max),
                centre: Vec3::from_array(apply(&world, mid)),
            })
        }
        ItemKind::CollisionPoly => {
            let g = n.geometry()?;
            let raw = g.polys.get(sub)?;
            let (vi, count) = poly_vertices(raw);
            let mut verts = [[0f32; 3]; 4];
            let mut ids = [0u16; 4];
            for k in 0..count {
                verts[k] = apply(&world, *g.verts.get(vi[k])?);
                ids[k] = vi[k] as u16;
            }
            let radius = poly_radius(raw).unwrap_or(0.);
            let r_world =
                radius * (world[0] * world[0] + world[1] * world[1] + world[2] * world[2]).sqrt();
            let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
            for v in &verts[..count.max(1)] {
                for k in 0..3 {
                    lo[k] = lo[k].min(v[k] - r_world - 0.05);
                    hi[k] = hi[k].max(v[k] + r_world + 0.05);
                }
            }
            let data = ItemData::CollisionPoly {
                file,
                part,
                poly: sub as u16,
                ty: raw[0] & 7,
                count: count as u8,
                verts,
                vertex_ids: ids,
                radius,
                material: g.mats.get(sub).copied().unwrap_or_default(),
            };
            Some(MapItem::world_box(data, lo, hi))
        }
        ItemKind::CollisionVertex => {
            let g = n.geometry()?;
            let p = apply(&world, *g.verts.get(sub)?);
            let d = 0.15;
            Some(MapItem::world_box(
                ItemData::CollisionVertex { file, part, vertex: sub as u16, position: p },
                [p[0] - d, p[1] - d, p[2] - d],
                [p[0] + d, p[1] + d, p[2] + d],
            ))
        }
        _ => None,
    }
}

/// A collision file as an item: its box.
pub fn collision_item(b: &athanor_formats::cachedat::BoundsItem) -> MapItem {
    MapItem::world_box(ItemData::Collision(*b), b.min, b.max)
}

/// A nav mesh polygon as an item: its corners' box, a little thickened so flat ones can be hit.
pub fn nav_poly_item(mesh: &athanor_formats::navmesh::NavMesh, index: u32) -> Option<MapItem> {
    let poly = *mesh.polys.get(index as usize)?;
    let (mut mn, mut mx) = ([f32::MAX; 3], [f32::MIN; 3]);
    for v in mesh.poly_vertices(&poly) {
        for i in 0..3 {
            mn[i] = mn[i].min(v[i]);
            mx[i] = mx[i].max(v[i]);
        }
    }
    if mn[0] > mx[0] {
        return None;
    }
    mn[2] -= 0.1;
    mx[2] += 0.1;
    let centre = mesh.poly_centre(index as usize)?;
    Some(MapItem::world_box(ItemData::NavPoly { area: mesh.area, index, poly, centre }, mn, mx))
}

/// A nav mesh point (a half-metre box) or portal (a box from one end to the other) as an item.
pub fn nav_extra_item(
    mesh: &athanor_formats::navmesh::NavMesh,
    kind: ItemKind,
    index: u32,
) -> Option<MapItem> {
    let area = mesh.area;
    if kind == ItemKind::NavPoint {
        let point = *mesh.points.get(index as usize)?;
        let p = point.position;
        return Some(MapItem::world_box(
            ItemData::NavPoint { area, index, point },
            [p[0] - 0.25, p[1] - 0.25, p[2] - 0.25],
            [p[0] + 0.25, p[1] + 0.25, p[2] + 0.25],
        ));
    }
    let portal = *mesh.portals.get(index as usize)?;
    let (a, b) = (portal.from, portal.to);
    let mn = [a[0].min(b[0]) - 0.25, a[1].min(b[1]) - 0.25, a[2].min(b[2]) - 0.25];
    let mx = [a[0].max(b[0]) + 0.25, a[1].max(b[1]) + 0.25, a[2].max(b[2]) + 0.25];
    Some(MapItem::world_box(ItemData::NavPortal { area, index, portal }, mn, mx))
}

/// An extension as an item: a metre box at its offset in the owning entity's space.
pub fn extension_item(
    archetype: bool,
    entity: u32,
    e: &crate::assets::EntityInst,
    index: u32,
    ext: &athanor_formats::map::ExtensionDef,
) -> MapItem {
    let o = Vec3::from_array(ext.offset);
    let h = Vec3::new(0.5, 0.5, 0.5);
    let position = e.transform.transform_point(o);
    MapItem {
        data: ItemData::Extension {
            archetype,
            owner: e.archetype,
            entity,
            index,
            ext: *ext,
            position: position.to_array(),
        },
        transform: e.transform,
        min: o - h,
        max: o + h,
        centre: position,
    }
}

/// An audio placement as an item: the volume CodeWalker picks it by.
pub fn audio_item(file: u32, index: u32, placement: &crate::audio::AudioPlacement) -> MapItem {
    let v = placement.hit_volume();
    let at = Vec3::from_array(v.position);
    MapItem {
        data: ItemData::Audio { file, index, placement: *placement },
        transform: Mat4::from_trs(at, v.rotation, Vec3::new(1., 1., 1.)),
        min: Vec3::from_array(v.min),
        max: Vec3::from_array(v.max),
        centre: at,
    }
}

/// A scenario point as an item: a metre box.
pub fn scenario_item(
    region: &crate::scenarios::ScenarioRegion,
    ri: u32,
    index: u32,
) -> Option<MapItem> {
    let point = *region.points.get(index as usize)?;
    let p = point.position;
    let cluster = point.cluster.and_then(|c| region.clusters.get(c as usize)).map(|c| c.fields());
    Some(MapItem::world_box(
        ItemData::Scenario { region: ri, index, point, cluster },
        [p[0] - 0.5, p[1] - 0.5, p[2] - 0.5],
        [p[0] + 0.5, p[1] + 0.5, p[2] + 0.5],
    ))
}

/// A scenario chaining node as an item: a box a little smaller than a point's, so a point at
/// the same place is picked first.
pub fn scenario_node_item(
    region: &crate::scenarios::ScenarioRegion,
    ri: u32,
    index: u32,
) -> Option<MapItem> {
    let node = *region.nodes.get(index as usize)?;
    let p = node.position;
    let i = index as u16;
    let edge = region
        .edges
        .iter()
        .find(|e| e.from == i)
        .or_else(|| region.edges.iter().find(|e| e.to == i))
        .copied()
        .unwrap_or_default();
    Some(MapItem::world_box(
        ItemData::ScenarioNode { region: ri, index, node, edge },
        [p[0] - 0.35, p[1] - 0.35, p[2] - 0.35],
        [p[0] + 0.35, p[1] + 0.35, p[2] + 0.35],
    ))
}

/// A distant light as an item: a half-metre box.
pub fn light_item(position: [f32; 3], colour: u32) -> MapItem {
    let h = Vec3::new(0.5, 0.5, 0.5);
    MapItem::placed(
        ItemData::LodLight { colour, position },
        Vec3::from_array(position),
        [0., 0., 0., 1.],
        h,
    )
}

/// An interior instance as an item: a 3 m box at the entity, turned with it.
pub fn interior_item(entity: u32, position: Vec3, rotation: [f32; 4]) -> MapItem {
    let h = Vec3::new(1.5, 1.5, 1.5);
    MapItem::placed(ItemData::Interior { entity }, position, rotation, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_moves_and_turns_items() {
        let info = CarGenInfo {
            position: [1., 2., 3.],
            orient: [5., 0.],
            perpendicular_length: 2.6,
            model: 0,
            flags: 0,
            body_colours: [-1; 4],
            pop_group: 0,
            livery: -1,
        };
        let it = car_gen_item(info);
        let mut t = it.gizmo_transform().unwrap();
        t.position = t.position + Vec3::new(10., 0., -1.);
        t.rotation = rot_z(std::f32::consts::FRAC_PI_2);
        let ItemData::CarGenerator(c) = it.transformed(&t).unwrap() else { panic!() };
        assert_eq!(c.position, [11., 2., 2.]);
        // Turned a quarter, its length kept.
        assert!(c.orient[0].abs() < 1e-4 && (c.orient[1] - 5.).abs() < 1e-4, "{:?}", c.orient);

        let q =
            crate::water::WaterQuad { min: [0., 0.], max: [10., 20.], z: 1., ..Default::default() };
        let it = water_item(ItemKind::WaterQuad, &q);
        let mut t = it.gizmo_transform().unwrap();
        assert_eq!(t.position.to_array(), [5., 10., 1.]);
        t.position = Vec3::new(105., 10., 3.);
        let ItemData::Water(_, w) = it.transformed(&t).unwrap() else { panic!() };
        assert_eq!((w.min, w.max, w.z), ([100., 0.], [110., 20.], 3.));

        let b =
            athanor_formats::cachedat::BoundsItem { name: 7, min: [0.; 3], max: [4.; 3], layer: 0 };
        let it = collision_item(&b);
        let mut t = it.gizmo_transform().unwrap();
        t.position = t.position + Vec3::new(1., 1., 1.);
        let ItemData::Collision(m) = it.transformed(&t).unwrap() else { panic!() };
        assert_eq!((m.min, m.max), ([1.; 3], [5.; 3]));
    }

    #[test]
    fn turned_box_is_hit_in_its_own_space() {
        let it = MapItem::placed(
            ItemData::LodLight { colour: 0, position: [10., 0., 0.] },
            Vec3::new(10., 0., 0.),
            rot_z(std::f32::consts::FRAC_PI_4),
            Vec3::new(2., 0.1, 1.),
        );
        // Along the box's long axis, turned 45 degrees: hit. Beside it: miss.
        let d = Vec3::new(1., 1., 0.).normalize();
        assert!(it.hit(Vec3::new(10., 0., 0.) - d * 5., d).is_some());
        let side = Vec3::new(-1., 1., 0.).normalize();
        assert!(it.hit(Vec3::new(10., 0., 0.) + side * 1.5 - d * 5., d).is_none());
    }
}
