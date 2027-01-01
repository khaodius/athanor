//! The map item editor, as CodeWalker's: car generators, time cycle modifiers and box
//! occluders, each field applied with Enter.

use athanor_world::items::{CarGenInfo, ItemData};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgField {
    // Car generators.
    X,
    Y,
    Z,
    Heading,
    Length,
    Model,
    Flags,
    Colour1,
    Colour2,
    Colour3,
    Colour4,
    PopGroup,
    Livery,
    // Time cycle modifiers.
    TcName,
    MinX,
    MinY,
    MinZ,
    MaxX,
    MaxY,
    MaxZ,
    Percentage,
    Range,
    StartHour,
    EndHour,
    // Box occluders.
    CentreX,
    CentreY,
    CentreZ,
    SizeX,
    SizeY,
    SizeZ,
    Rotation,
    // Occlusion mesh triangles: three corners.
    AX,
    AY,
    AZ,
    BX,
    BY,
    BZ,
    CX,
    CY,
    CZ,
    // Path nodes; position uses X, Y and Z.
    Street,
    NodeFlags0,
    NodeFlags1,
    NodeFlags2,
    NodeFlags3,
    NodeFlags4,
    // Nav mesh polygons.
    PolyFlags0,
    PolyArea,
    PolyFlags1,
    PolyFlags2,
    PartFlags,
    // Nav mesh points (position uses X, Y and Z) and portals.
    NavKind,
    Angle,
    PortalFlags,
    FromX,
    FromY,
    FromZ,
    ToX,
    ToY,
    ToZ,
    PolyFrom,
    PolyTo,
    AreaFlags,
    // Scenario points; position, heading, hours and flags reuse the fields above.
    ScType,
    ModelSet,
    Interior,
    RequiredMap,
    Group,
    Probability,
    AvailableIn,
    Radius,
    TimeTillLeaves,
    // Water quads; the rectangle uses Min X/Y and Max X/Y, the height Z.
    WaterType,
    Invisible,
    LimitedDepth,
    NoStencil,
    Alpha,
    Dampening,
    Amplitude,
    DirX,
    DirY,
    // Collision: a box polygon's fourth corner, margins, materials and flags.
    DX,
    DY,
    DZ,
    Margin,
    MatType,
    ProcId,
    RoomId,
    PedDensity,
    MatFlags,
    MatColour,
    UnkFlags,
    BoundPolyFlags,
    TypeFlags,
    IncludeFlags,
    // Scenario clusters (a point's own cluster) and chain nodes; a node's position uses X, Y
    // and Z, its type the scenario type.
    ClusterX,
    ClusterY,
    ClusterZ,
    ClusterRadius,
    SpawnDelay,
    AllRequired,
    Prop,
    EdgeAction,
    EdgeNavMode,
    EdgeNavSpeed,
}

use CgField::*;

const CAR_GEN: &[CgField] =
    &[X, Y, Z, Heading, Length, Model, Flags, Colour1, Colour2, Colour3, Colour4, PopGroup, Livery];
const TCM: &[CgField] =
    &[TcName, MinX, MinY, MinZ, MaxX, MaxY, MaxZ, Percentage, Range, StartHour, EndHour];
const OCCLUDER: &[CgField] = &[CentreX, CentreY, CentreZ, SizeX, SizeY, SizeZ, Rotation];
const TRIANGLE: &[CgField] = &[AX, AY, AZ, BX, BY, BZ, CX, CY, CZ];
const PATH_NODE: &[CgField] =
    &[X, Y, Z, Street, NodeFlags0, NodeFlags1, NodeFlags2, NodeFlags3, NodeFlags4];

/// A polygon moves by its centre; its area is its cell's.
const NAV_POLY: &[CgField] =
    &[CentreX, CentreY, CentreZ, PolyFlags0, PolyFlags1, PolyFlags2, PartFlags];
const NAV_POINT: &[CgField] = &[X, Y, Z, Angle, NavKind];
const NAV_PORTAL: &[CgField] =
    &[NavKind, Angle, PortalFlags, FromX, FromY, FromZ, ToX, ToY, ToZ, PolyFrom, PolyTo, AreaFlags];

const SCENARIO: &[CgField] = &[
    X,
    Y,
    Z,
    Heading,
    ScType,
    ModelSet,
    Interior,
    RequiredMap,
    Group,
    Probability,
    AvailableIn,
    StartHour,
    EndHour,
    Radius,
    TimeTillLeaves,
    Flags,
];
const SCENARIO_CLUSTER: &[CgField] = &[
    X,
    Y,
    Z,
    Heading,
    ScType,
    ModelSet,
    Interior,
    RequiredMap,
    Group,
    Probability,
    AvailableIn,
    StartHour,
    EndHour,
    Radius,
    TimeTillLeaves,
    Flags,
    ClusterX,
    ClusterY,
    ClusterZ,
    ClusterRadius,
    SpawnDelay,
    AllRequired,
];
const SCENARIO_NODE: &[CgField] = &[X, Y, Z, ScType, Prop, EdgeAction, EdgeNavMode, EdgeNavSpeed];
const TRAIN_NODE: &[CgField] = &[X, Y, Z, NavKind];
const WATER: &[CgField] =
    &[MinX, MinY, MaxX, MaxY, Z, WaterType, Invisible, LimitedDepth, NoStencil, Alpha];
const CALMING: &[CgField] = &[MinX, MinY, MaxX, MaxY, Dampening];
const WAVE: &[CgField] = &[MinX, MinY, MaxX, MaxY, Amplitude, DirX, DirY];
/// A collision file moves whole: its box's low corner, the size kept.
const COLLISION: &[CgField] = &[MinX, MinY, MinZ];
/// A collision bound: where it is, its material, and for a composite's child its flags; a
/// shape's box, radius and margin, a mesh's margin (its box follows its polygons).
const BOUND_MESH: &[CgField] =
    &[X, Y, Z, Margin, MatType, ProcId, RoomId, PedDensity, UnkFlags, BoundPolyFlags, MatColour];
const BOUND_MESH_CHILD: &[CgField] = &[
    X,
    Y,
    Z,
    Margin,
    MatType,
    ProcId,
    RoomId,
    PedDensity,
    UnkFlags,
    BoundPolyFlags,
    MatColour,
    TypeFlags,
    IncludeFlags,
];
const BOUND_SHAPE: &[CgField] = &[
    X,
    Y,
    Z,
    MinX,
    MinY,
    MinZ,
    MaxX,
    MaxY,
    MaxZ,
    Radius,
    Margin,
    MatType,
    ProcId,
    RoomId,
    PedDensity,
    UnkFlags,
    BoundPolyFlags,
    MatColour,
];
const BOUND_SHAPE_CHILD: &[CgField] = &[
    X,
    Y,
    Z,
    MinX,
    MinY,
    MinZ,
    MaxX,
    MaxY,
    MaxZ,
    Radius,
    Margin,
    MatType,
    ProcId,
    RoomId,
    PedDensity,
    UnkFlags,
    BoundPolyFlags,
    MatColour,
    TypeFlags,
    IncludeFlags,
];
const POLY_TRI: &[CgField] =
    &[AX, AY, AZ, BX, BY, BZ, CX, CY, CZ, MatType, ProcId, RoomId, PedDensity, MatFlags, MatColour];
const POLY_BOX: &[CgField] = &[
    AX, AY, AZ, BX, BY, BZ, CX, CY, CZ, DX, DY, DZ, MatType, ProcId, RoomId, PedDensity, MatFlags,
    MatColour,
];
const POLY_SPHERE: &[CgField] =
    &[AX, AY, AZ, Radius, MatType, ProcId, RoomId, PedDensity, MatFlags, MatColour];
const POLY_TUBE: &[CgField] =
    &[AX, AY, AZ, BX, BY, BZ, Radius, MatType, ProcId, RoomId, PedDensity, MatFlags, MatColour];
const VERTEX: &[CgField] = &[X, Y, Z];

/// A collision material's fields: type, procedural id, room id, ped density, flags and colour
/// index, packed in two words as the game holds them.
fn mat_get(m: &athanor_formats::bounds::Material, f: CgField) -> u32 {
    match f {
        MatType => m.data1 & 0xFF,
        ProcId => (m.data1 >> 8) & 0xFF,
        RoomId => (m.data1 >> 16) & 0x1F,
        PedDensity => (m.data1 >> 21) & 7,
        MatFlags => ((m.data1 >> 24) & 0xFF) | ((m.data2 & 0xFF) << 8),
        MatColour => (m.data2 >> 8) & 0xFF,
        _ => 0,
    }
}

fn mat_set(m: &mut athanor_formats::bounds::Material, f: CgField, v: u32) {
    match f {
        MatType => m.data1 = (m.data1 & !0xFF) | (v & 0xFF),
        ProcId => m.data1 = (m.data1 & !0xFF00) | ((v & 0xFF) << 8),
        RoomId => m.data1 = (m.data1 & !(0x1F << 16)) | ((v & 0x1F) << 16),
        PedDensity => m.data1 = (m.data1 & !(7 << 21)) | ((v & 7) << 21),
        MatFlags => {
            m.data1 = (m.data1 & 0x00FF_FFFF) | ((v & 0xFF) << 24);
            m.data2 = (m.data2 & !0xFF) | ((v >> 8) & 0xFF);
        }
        MatColour => m.data2 = (m.data2 & !0xFF00) | ((v & 0xFF) << 8),
        _ => {}
    }
}

/// A bound header's material byte for a field, and how to set it.
fn bound_mat_get(b: &[u8; 6], f: CgField) -> u32 {
    match f {
        MatType => b[0] as u32,
        ProcId => b[1] as u32,
        RoomId => (b[2] & 0x1F) as u32,
        PedDensity => (b[2] >> 5) as u32,
        UnkFlags => b[3] as u32,
        BoundPolyFlags => b[4] as u32,
        MatColour => b[5] as u32,
        _ => 0,
    }
}

fn bound_mat_set(b: &mut [u8; 6], f: CgField, v: u32) {
    let v8 = v.min(255) as u8;
    match f {
        MatType => b[0] = v8,
        ProcId => b[1] = v8,
        RoomId => b[2] = (b[2] & 0xE0) | (v8 & 0x1F),
        PedDensity => b[2] = (b[2] & 0x1F) | ((v8 & 7) << 5),
        UnkFlags => b[3] = v8,
        BoundPolyFlags => b[4] = v8,
        MatColour => b[5] = v8,
        _ => {}
    }
}

/// A whole number, decimal or `0x` hex.
fn parse_u32(t: &str) -> Option<u32> {
    let t = t.trim();
    match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => t.parse().ok(),
    }
}

/// Where each path node flags field is in `PathNode::flags`; index 3 is the link count byte.
fn node_flag(f: CgField) -> usize {
    [0, 1, 2, 4, 5][f as usize - NodeFlags0 as usize]
}

impl CgField {
    pub const ALL: [Self; 105] = [
        X,
        Y,
        Z,
        Heading,
        Length,
        Model,
        Flags,
        Colour1,
        Colour2,
        Colour3,
        Colour4,
        PopGroup,
        Livery,
        TcName,
        MinX,
        MinY,
        MinZ,
        MaxX,
        MaxY,
        MaxZ,
        Percentage,
        Range,
        StartHour,
        EndHour,
        CentreX,
        CentreY,
        CentreZ,
        SizeX,
        SizeY,
        SizeZ,
        Rotation,
        AX,
        AY,
        AZ,
        BX,
        BY,
        BZ,
        CX,
        CY,
        CZ,
        Street,
        NodeFlags0,
        NodeFlags1,
        NodeFlags2,
        NodeFlags3,
        NodeFlags4,
        PolyFlags0,
        PolyArea,
        PolyFlags1,
        PolyFlags2,
        PartFlags,
        NavKind,
        Angle,
        PortalFlags,
        FromX,
        FromY,
        FromZ,
        ToX,
        ToY,
        ToZ,
        PolyFrom,
        PolyTo,
        AreaFlags,
        ScType,
        ModelSet,
        Interior,
        RequiredMap,
        Group,
        Probability,
        AvailableIn,
        Radius,
        TimeTillLeaves,
        WaterType,
        Invisible,
        LimitedDepth,
        NoStencil,
        Alpha,
        Dampening,
        Amplitude,
        DirX,
        DirY,
        DX,
        DY,
        DZ,
        Margin,
        MatType,
        ProcId,
        RoomId,
        PedDensity,
        MatFlags,
        MatColour,
        UnkFlags,
        BoundPolyFlags,
        TypeFlags,
        IncludeFlags,
        ClusterX,
        ClusterY,
        ClusterZ,
        ClusterRadius,
        SpawnDelay,
        AllRequired,
        Prop,
        EdgeAction,
        EdgeNavMode,
        EdgeNavSpeed,
    ];

    /// The fields an item's editor shows.
    pub fn for_item(d: &ItemData) -> &'static [CgField] {
        match d {
            ItemData::CarGenerator(_) => CAR_GEN,
            ItemData::TimeCycleModifier(_) => TCM,
            ItemData::Occlusion(_) => OCCLUDER,
            ItemData::OccludeTriangle { .. } => TRIANGLE,
            ItemData::PathNode(_) => PATH_NODE,
            ItemData::NavPoly { .. } => NAV_POLY,
            ItemData::NavPoint { .. } => NAV_POINT,
            ItemData::NavPortal { .. } => NAV_PORTAL,
            ItemData::Scenario { cluster: Some(_), .. } => SCENARIO_CLUSTER,
            ItemData::Scenario { .. } => SCENARIO,
            ItemData::ScenarioNode { .. } => SCENARIO_NODE,
            ItemData::TrainNode { .. } => TRAIN_NODE,
            ItemData::Water(athanor_world::items::ItemKind::WaterCalming, _) => CALMING,
            ItemData::Water(athanor_world::items::ItemKind::WaterWave, _) => WAVE,
            ItemData::Water(..) => WATER,
            ItemData::Collision(_) => COLLISION,
            ItemData::CollisionBound { ty, flags, .. } => {
                match (matches!(ty, 4 | 8 | 10), flags.is_some()) {
                    (true, false) => BOUND_MESH,
                    (true, true) => BOUND_MESH_CHILD,
                    (false, false) => BOUND_SHAPE,
                    (false, true) => BOUND_SHAPE_CHILD,
                }
            }
            ItemData::CollisionPoly { ty, .. } => match ty {
                1 => POLY_SPHERE,
                2 | 4 => POLY_TUBE,
                3 => POLY_BOX,
                _ => POLY_TRI,
            },
            ItemData::CollisionVertex { .. } => VERTEX,
            _ => &[],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            X => "Position X",
            Y => "Position Y",
            Z => "Position Z",
            Heading => "Heading",
            Length => "Perp. length",
            Model => "Model",
            Flags => "Flags",
            Colour1 => "Body colour 1",
            Colour2 => "Body colour 2",
            Colour3 => "Body colour 3",
            Colour4 => "Body colour 4",
            PopGroup => "Pop group",
            Livery => "Livery",
            TcName => "Modifier",
            MinX => "Min X",
            MinY => "Min Y",
            MinZ => "Min Z",
            MaxX => "Max X",
            MaxY => "Max Y",
            MaxZ => "Max Z",
            Percentage => "Percentage",
            Range => "Range",
            StartHour => "Start hour",
            EndHour => "End hour",
            CentreX => "Centre X",
            CentreY => "Centre Y",
            CentreZ => "Centre Z",
            SizeX => "Size X",
            SizeY => "Size Y",
            SizeZ => "Size Z",
            Rotation => "Rotation",
            AX => "Corner 1 X",
            AY => "Corner 1 Y",
            AZ => "Corner 1 Z",
            BX => "Corner 2 X",
            BY => "Corner 2 Y",
            BZ => "Corner 2 Z",
            CX => "Corner 3 X",
            CY => "Corner 3 Y",
            CZ => "Corner 3 Z",
            Street => "Street name",
            NodeFlags0 => "Flags 0",
            NodeFlags1 => "Flags 1",
            NodeFlags2 => "Flags 2",
            NodeFlags3 => "Flags 3",
            NodeFlags4 => "Flags 4",
            PolyFlags0 => "Flags 0",
            PolyArea => "Area",
            PolyFlags1 => "Flags 1",
            PolyFlags2 => "Flags 2",
            PartFlags => "Part flags",
            NavKind => "Type",
            Angle => "Angle",
            PortalFlags => "Flags",
            FromX => "From X",
            FromY => "From Y",
            FromZ => "From Z",
            ToX => "To X",
            ToY => "To Y",
            ToZ => "To Z",
            PolyFrom => "Polygon from",
            PolyTo => "Polygon to",
            AreaFlags => "Area flags",
            ScType => "Scenario type",
            ModelSet => "Model set",
            Interior => "Interior",
            RequiredMap => "Required IMAP",
            Group => "Group",
            Probability => "Probability",
            AvailableIn => "Available in MP/SP",
            Radius => "Radius",
            TimeTillLeaves => "Time till ped leaves",
            WaterType => "Type",
            Invisible => "Invisible",
            LimitedDepth => "Limited depth",
            NoStencil => "No stencil",
            Alpha => "Corner alphas",
            Dampening => "Dampening",
            Amplitude => "Amplitude",
            DirX => "Direction X",
            DirY => "Direction Y",
            DX => "Corner 4 X",
            DY => "Corner 4 Y",
            DZ => "Corner 4 Z",
            Margin => "Margin",
            MatType => "Material",
            ProcId => "Procedural ID",
            RoomId => "Room ID",
            PedDensity => "Ped density",
            MatFlags => "Material flags",
            MatColour => "Colour index",
            UnkFlags => "Unk flags",
            BoundPolyFlags => "Poly flags",
            TypeFlags => "Type flags",
            IncludeFlags => "Include flags",
            ClusterX => "Cluster centre X",
            ClusterY => "Cluster centre Y",
            ClusterZ => "Cluster centre Z",
            ClusterRadius => "Cluster radius",
            SpawnDelay => "Next spawn attempt delay",
            AllRequired => "All points required",
            Prop => "Prop",
            EdgeAction => "Edge action",
            EdgeNavMode => "Edge nav mode",
            EdgeNavSpeed => "Edge nav speed",
        }
    }

    /// The field's value in `d`, or empty when `d` is another kind.
    pub fn show(self, d: &ItemData) -> String {
        match d {
            ItemData::CarGenerator(c) => match self {
                X | Y | Z => format!("{:.4}", c.position[self as usize - X as usize]),
                Heading => format!("{:.2}", heading_deg(c)),
                Length => format!("{:.4}", c.perpendicular_length),
                Model => hash_text(c.model),
                Flags => format!("0x{:08X}", c.flags),
                Colour1 | Colour2 | Colour3 | Colour4 => {
                    c.body_colours[self as usize - Colour1 as usize].to_string()
                }
                PopGroup => hash_text(c.pop_group),
                Livery => c.livery.to_string(),
                _ => String::new(),
            },
            ItemData::TimeCycleModifier(m) => match self {
                TcName => hash_text(m.name),
                MinX | MinY | MinZ => format!("{:.4}", m.aabb.min[self as usize - MinX as usize]),
                MaxX | MaxY | MaxZ => format!("{:.4}", m.aabb.max[self as usize - MaxX as usize]),
                Percentage => format!("{:.2}", m.percentage),
                Range => format!("{:.2}", m.range),
                StartHour => m.hours[0].to_string(),
                EndHour => m.hours[1].to_string(),
                _ => String::new(),
            },
            ItemData::Occlusion(o) => match self {
                CentreX | CentreY | CentreZ => {
                    format!("{:.4}", o.centre[self as usize - CentreX as usize])
                }
                SizeX | SizeY | SizeZ => format!("{:.4}", o.size[self as usize - SizeX as usize]),
                Rotation => format!("{:.2}", o.rotation[1].atan2(o.rotation[0]).to_degrees()),
                _ => String::new(),
            },
            ItemData::Scenario { point: p, cluster, .. } => match self {
                X | Y | Z => format!("{:.4}", p.position[self as usize - X as usize]),
                Heading => format!("{:.2}", p.heading.to_degrees()),
                ScType => hash_text(p.kind),
                ModelSet => hash_text(p.model_set),
                Interior => hash_text(p.interior),
                RequiredMap => hash_text(p.required_map),
                Group => hash_text(p.group),
                Probability => p.probability.to_string(),
                AvailableIn => p.available_in.to_string(),
                StartHour => p.start_hour.to_string(),
                EndHour => p.end_hour.to_string(),
                Radius => p.radius.to_string(),
                TimeTillLeaves => p.time_till_leaves.to_string(),
                Flags => format!("0x{:08X}", p.flags),
                _ => match (self, cluster) {
                    (ClusterX | ClusterY | ClusterZ | ClusterRadius, Some(c)) => {
                        format!("{:.4}", c.sphere[self as usize - ClusterX as usize])
                    }
                    (SpawnDelay, Some(c)) => format!("{:.2}", c.next_spawn_delay),
                    (AllRequired, Some(c)) => c.all_required.to_string(),
                    _ => String::new(),
                },
            },
            ItemData::ScenarioNode { node, edge, .. } => match self {
                X | Y | Z => format!("{:.4}", node.position[self as usize - X as usize]),
                ScType => hash_text(node.kind),
                Prop => hash_text(node.prop),
                EdgeAction => named(&athanor_world::scenarios::EDGE_ACTIONS, edge.action),
                EdgeNavMode => named(&athanor_world::scenarios::NAV_MODES, edge.nav_mode),
                EdgeNavSpeed => named(&athanor_world::scenarios::NAV_SPEEDS, edge.nav_speed),
                _ => String::new(),
            },
            ItemData::TrainNode { kind, position, .. } => match self {
                X | Y | Z => format!("{:.4}", position[self as usize - X as usize]),
                NavKind => kind.to_string(),
                _ => String::new(),
            },
            ItemData::NavPoly { poly, centre, .. } => match self {
                CentreX | CentreY | CentreZ => {
                    format!("{:.4}", centre[self as usize - CentreX as usize])
                }
                PolyFlags0 => format!("0x{:04X}", poly.flags0),
                PolyArea => poly.area.to_string(),
                PolyFlags1 => format!("0x{:08X}", poly.flags1),
                PolyFlags2 => format!("0x{:08X}", poly.flags2),
                PartFlags => format!("0x{:08X}", poly.part_flags),
                _ => String::new(),
            },
            ItemData::NavPoint { point, .. } => match self {
                X | Y | Z => format!("{:.4}", point.position[self as usize - X as usize]),
                Angle => point.angle.to_string(),
                NavKind => point.kind.to_string(),
                _ => String::new(),
            },
            ItemData::NavPortal { portal: p, .. } => match self {
                NavKind => p.kind.to_string(),
                Angle => p.angle.to_string(),
                PortalFlags => format!("0x{:04X}", p.flags),
                FromX | FromY | FromZ => format!("{:.4}", p.from[self as usize - FromX as usize]),
                ToX | ToY | ToZ => format!("{:.4}", p.to[self as usize - ToX as usize]),
                PolyFrom => p.poly_from.to_string(),
                PolyTo => p.poly_to.to_string(),
                AreaFlags => format!("0x{:08X}", p.area_flags),
                _ => String::new(),
            },
            ItemData::PathNode(n) => match self {
                X | Y | Z => format!("{:.4}", n.position[self as usize - X as usize]),
                Street => hash_text(n.street),
                NodeFlags0 | NodeFlags1 | NodeFlags2 | NodeFlags3 | NodeFlags4 => {
                    n.flags[node_flag(self)].to_string()
                }
                _ => String::new(),
            },
            ItemData::OccludeTriangle { corners, .. } => match self {
                AX | AY | AZ | BX | BY | BZ | CX | CY | CZ => {
                    let i = self as usize - AX as usize;
                    format!("{:.4}", corners[i / 3][i % 3])
                }
                _ => String::new(),
            },
            ItemData::Water(_, q) => match self {
                MinX | MinY => format!("{}", q.min[self as usize - MinX as usize]),
                MaxX | MaxY => format!("{}", q.max[self as usize - MaxX as usize]),
                Z => format!("{}", q.z),
                WaterType => q.kind.to_string(),
                Invisible => q.invisible.to_string(),
                LimitedDepth => q.limited_depth.to_string(),
                NoStencil => q.no_stencil.to_string(),
                Alpha => format!("{}, {}, {}, {}", q.alpha[0], q.alpha[1], q.alpha[2], q.alpha[3]),
                Dampening => q.dampening.to_string(),
                Amplitude => q.amplitude.to_string(),
                DirX => q.direction[0].to_string(),
                DirY => q.direction[1].to_string(),
                _ => String::new(),
            },
            ItemData::Collision(b) => match self {
                MinX | MinY | MinZ => format!("{:.4}", b.min[self as usize - MinX as usize]),
                _ => String::new(),
            },
            ItemData::CollisionBound {
                world, min, max, radius, margin, material, flags, ..
            } => match self {
                X | Y | Z => format!("{:.4}", world[12 + self as usize - X as usize]),
                MinX | MinY | MinZ => format!("{:.4}", min[self as usize - MinX as usize]),
                MaxX | MaxY | MaxZ => format!("{:.4}", max[self as usize - MaxX as usize]),
                Radius => format!("{radius}"),
                Margin => format!("{margin}"),
                MatType | ProcId | RoomId | PedDensity | UnkFlags | BoundPolyFlags | MatColour => {
                    bound_mat_get(material, self).to_string()
                }
                TypeFlags => flags.map_or_else(String::new, |f| format!("{:#010x}", f.0[0])),
                IncludeFlags => flags.map_or_else(String::new, |f| format!("{:#010x}", f.0[1])),
                _ => String::new(),
            },
            ItemData::CollisionPoly { verts, radius, material, .. } => match self {
                AX | AY | AZ | BX | BY | BZ | CX | CY | CZ => {
                    let i = self as usize - AX as usize;
                    format!("{:.4}", verts[i / 3][i % 3])
                }
                DX | DY | DZ => format!("{:.4}", verts[3][self as usize - DX as usize]),
                Radius => format!("{radius}"),
                MatFlags => format!("{:#06x}", mat_get(material, self)),
                MatType | ProcId | RoomId | PedDensity | MatColour => {
                    mat_get(material, self).to_string()
                }
                _ => String::new(),
            },
            ItemData::CollisionVertex { position, .. } => match self {
                X | Y | Z => format!("{:.4}", position[self as usize - X as usize]),
                _ => String::new(),
            },
            _ => String::new(),
        }
    }

    /// Applies `text` to `d`. False when it does not parse or the field is not `d`'s.
    pub fn apply(self, d: &mut ItemData, text: &str) -> bool {
        let text = text.trim();
        let f = || text.parse::<f32>().ok().filter(|v| v.is_finite());
        match d {
            ItemData::CarGenerator(c) => return apply_car_gen(self, c, text),
            ItemData::TimeCycleModifier(m) => match self {
                TcName => match parse_hash(text) {
                    Some(h) => m.name = h,
                    None => return false,
                },
                MinX | MinY | MinZ => match f() {
                    Some(v) => m.aabb.min[self as usize - MinX as usize] = v,
                    None => return false,
                },
                MaxX | MaxY | MaxZ => match f() {
                    Some(v) => m.aabb.max[self as usize - MaxX as usize] = v,
                    None => return false,
                },
                Percentage => match f() {
                    Some(v) => m.percentage = v,
                    None => return false,
                },
                Range => match f() {
                    Some(v) => m.range = v,
                    None => return false,
                },
                StartHour | EndHour => match text.parse::<u32>().ok().filter(|h| *h <= 24) {
                    Some(h) => m.hours[self as usize - StartHour as usize] = h,
                    None => return false,
                },
                _ => return false,
            },
            ItemData::Occlusion(o) => match self {
                CentreX | CentreY | CentreZ => match f() {
                    Some(v) => o.centre[self as usize - CentreX as usize] = v,
                    None => return false,
                },
                SizeX | SizeY | SizeZ => match f().filter(|v| *v >= 0.0) {
                    Some(v) => o.size[self as usize - SizeX as usize] = v,
                    None => return false,
                },
                Rotation => match f() {
                    Some(v) => {
                        let r = v.to_radians();
                        o.rotation = [r.cos(), r.sin()];
                    }
                    None => return false,
                },
                _ => return false,
            },
            ItemData::Scenario { point: p, cluster, .. } => {
                let byte = text.parse::<u8>().ok();
                let hash = parse_hash(text);
                let ok = match self {
                    X | Y | Z => f().map(|v| p.position[self as usize - X as usize] = v).is_some(),
                    Heading => f().map(|v| p.heading = v.to_radians()).is_some(),
                    ScType => hash.map(|h| p.kind = h).is_some(),
                    ModelSet => hash.map(|h| p.model_set = h).is_some(),
                    Interior => hash.map(|h| p.interior = h).is_some(),
                    RequiredMap => hash.map(|h| p.required_map = h).is_some(),
                    Group => hash.map(|h| p.group = h).is_some(),
                    Probability => byte.map(|v| p.probability = v).is_some(),
                    AvailableIn => byte.map(|v| p.available_in = v).is_some(),
                    StartHour => byte.filter(|h| *h <= 24).map(|v| p.start_hour = v).is_some(),
                    EndHour => byte.filter(|h| *h <= 24).map(|v| p.end_hour = v).is_some(),
                    Radius => byte.map(|v| p.radius = v).is_some(),
                    TimeTillLeaves => byte.map(|v| p.time_till_leaves = v).is_some(),
                    Flags => parse_number(text).map(|v| p.flags = v).is_some(),
                    _ => match (self, cluster.as_mut()) {
                        (ClusterX | ClusterY | ClusterZ, Some(c)) => {
                            f().map(|v| c.sphere[self as usize - ClusterX as usize] = v).is_some()
                        }
                        (ClusterRadius, Some(c)) => {
                            f().filter(|v| *v > 0.).map(|v| c.sphere[3] = v).is_some()
                        }
                        (SpawnDelay, Some(c)) => {
                            f().filter(|v| *v >= 0.).map(|v| c.next_spawn_delay = v).is_some()
                        }
                        (AllRequired, Some(c)) => {
                            parse_bool(text).map(|v| c.all_required = v).is_some()
                        }
                        _ => false,
                    },
                };
                if !ok {
                    return false;
                }
            }
            ItemData::ScenarioNode { node, edge, .. } => {
                use athanor_world::scenarios::{EDGE_ACTIONS, NAV_MODES, NAV_SPEEDS};
                let ok = match self {
                    X | Y | Z => {
                        f().map(|v| node.position[self as usize - X as usize] = v).is_some()
                    }
                    ScType => parse_hash(text).map(|h| node.kind = h).is_some(),
                    Prop => parse_hash(text).map(|h| node.prop = h).is_some(),
                    EdgeAction => {
                        parse_named(&EDGE_ACTIONS, text).map(|v| edge.action = v).is_some()
                    }
                    EdgeNavMode => {
                        parse_named(&NAV_MODES, text).map(|v| edge.nav_mode = v).is_some()
                    }
                    EdgeNavSpeed => {
                        parse_named(&NAV_SPEEDS, text).map(|v| edge.nav_speed = v).is_some()
                    }
                    _ => false,
                };
                if !ok {
                    return false;
                }
            }
            ItemData::TrainNode { kind, position, .. } => match self {
                X | Y | Z => match f() {
                    Some(v) => position[self as usize - X as usize] = v,
                    None => return false,
                },
                NavKind => match text.parse::<i32>() {
                    Ok(v) => *kind = v,
                    Err(_) => return false,
                },
                _ => return false,
            },
            ItemData::NavPoly { poly, centre, .. } => {
                let n = parse_number(text);
                let n16 = n.and_then(|v| u16::try_from(v).ok());
                match self {
                    CentreX | CentreY | CentreZ => match f() {
                        Some(v) => centre[self as usize - CentreX as usize] = v,
                        None => return false,
                    },
                    PolyFlags0 => match n16 {
                        Some(v) => poly.flags0 = v,
                        None => return false,
                    },
                    PolyArea => match n16 {
                        Some(v) => poly.area = v,
                        None => return false,
                    },
                    PolyFlags1 | PolyFlags2 | PartFlags => match n {
                        Some(v) if self == PolyFlags1 => poly.flags1 = v,
                        Some(v) if self == PolyFlags2 => poly.flags2 = v,
                        Some(v) => poly.part_flags = v,
                        None => return false,
                    },
                    _ => return false,
                }
            }
            ItemData::NavPoint { point, .. } => match self {
                X | Y | Z => match f() {
                    Some(v) => point.position[self as usize - X as usize] = v,
                    None => return false,
                },
                Angle | NavKind => match text.parse::<u8>() {
                    Ok(v) if self == Angle => point.angle = v,
                    Ok(v) => point.kind = v,
                    Err(_) => return false,
                },
                _ => return false,
            },
            ItemData::NavPortal { portal: p, .. } => {
                let n = parse_number(text);
                match self {
                    NavKind | Angle => match text.parse::<u8>() {
                        Ok(v) if self == NavKind => p.kind = v,
                        Ok(v) => p.angle = v,
                        Err(_) => return false,
                    },
                    PortalFlags => match n.and_then(|v| u16::try_from(v).ok()) {
                        Some(v) => p.flags = v,
                        None => return false,
                    },
                    FromX | FromY | FromZ => match f() {
                        Some(v) => p.from[self as usize - FromX as usize] = v,
                        None => return false,
                    },
                    ToX | ToY | ToZ => match f() {
                        Some(v) => p.to[self as usize - ToX as usize] = v,
                        None => return false,
                    },
                    PolyFrom | PolyTo => match n.and_then(|v| u16::try_from(v).ok()) {
                        Some(v) if self == PolyFrom => p.poly_from = v,
                        Some(v) => p.poly_to = v,
                        None => return false,
                    },
                    AreaFlags => match n {
                        Some(v) => p.area_flags = v,
                        None => return false,
                    },
                    _ => return false,
                }
            }
            ItemData::PathNode(n) => match self {
                X | Y | Z => match f() {
                    Some(v) => n.position[self as usize - X as usize] = v,
                    None => return false,
                },
                Street => match parse_hash(text) {
                    Some(h) => n.street = h,
                    None => return false,
                },
                NodeFlags0 | NodeFlags1 | NodeFlags2 | NodeFlags3 | NodeFlags4 => {
                    match text.parse::<u8>() {
                        Ok(v) => n.flags[node_flag(self)] = v,
                        Err(_) => return false,
                    }
                }
                _ => return false,
            },
            ItemData::OccludeTriangle { corners, .. } => match self {
                AX | AY | AZ | BX | BY | BZ | CX | CY | CZ => match f() {
                    Some(v) => {
                        let i = self as usize - AX as usize;
                        corners[i / 3][i % 3] = v;
                    }
                    None => return false,
                },
                _ => return false,
            },
            ItemData::Water(_, q) => {
                let flag = || match text.to_ascii_lowercase().as_str() {
                    "true" | "yes" | "1" | "on" => Some(true),
                    "false" | "no" | "0" | "off" => Some(false),
                    _ => None,
                };
                let ok = match self {
                    MinX | MinY => f().map(|v| q.min[self as usize - MinX as usize] = v).is_some(),
                    MaxX | MaxY => f().map(|v| q.max[self as usize - MaxX as usize] = v).is_some(),
                    Z => f().map(|v| q.z = v).is_some(),
                    WaterType => text.parse::<i32>().map(|v| q.kind = v).is_ok(),
                    Invisible => flag().map(|v| q.invisible = v).is_some(),
                    LimitedDepth => flag().map(|v| q.limited_depth = v).is_some(),
                    NoStencil => flag().map(|v| q.no_stencil = v).is_some(),
                    Alpha => {
                        let v: Vec<f32> =
                            text.split([',', ' ']).filter_map(|s| s.trim().parse().ok()).collect();
                        match v.len() {
                            1 => q.alpha = [v[0]; 4],
                            4 => q.alpha = [v[0], v[1], v[2], v[3]],
                            _ => return false,
                        }
                        true
                    }
                    Dampening => f().map(|v| q.dampening = v).is_some(),
                    Amplitude => f().map(|v| q.amplitude = v).is_some(),
                    DirX | DirY => {
                        f().map(|v| q.direction[self as usize - DirX as usize] = v).is_some()
                    }
                    _ => false,
                };
                if !ok {
                    return false;
                }
                // The rectangle stays the right way round.
                for k in 0..2 {
                    if q.min[k] > q.max[k] {
                        std::mem::swap(&mut q.min[k], &mut q.max[k]);
                    }
                }
            }
            ItemData::Collision(b) => match self {
                MinX | MinY | MinZ => match f() {
                    Some(v) => {
                        let k = self as usize - MinX as usize;
                        b.max[k] += v - b.min[k];
                        b.min[k] = v;
                    }
                    None => return false,
                },
                _ => return false,
            },
            ItemData::CollisionBound {
                world, min, max, radius, margin, material, flags, ..
            } => {
                let ok = match self {
                    X | Y | Z => f().map(|v| world[12 + self as usize - X as usize] = v).is_some(),
                    MinX | MinY | MinZ => {
                        f().map(|v| min[self as usize - MinX as usize] = v).is_some()
                    }
                    MaxX | MaxY | MaxZ => {
                        f().map(|v| max[self as usize - MaxX as usize] = v).is_some()
                    }
                    Radius => f().filter(|v| *v >= 0.).map(|v| *radius = v).is_some(),
                    Margin => f().filter(|v| *v >= 0.).map(|v| *margin = v).is_some(),
                    MatType | ProcId | RoomId | PedDensity | UnkFlags | BoundPolyFlags
                    | MatColour => {
                        parse_u32(text).map(|v| bound_mat_set(material, self, v)).is_some()
                    }
                    TypeFlags | IncludeFlags => match (flags.as_mut(), parse_u32(text)) {
                        (Some(fl), Some(v)) => {
                            fl.0[(self == IncludeFlags) as usize] = v;
                            true
                        }
                        _ => false,
                    },
                    _ => false,
                };
                if !ok {
                    return false;
                }
                for k in 0..3 {
                    if min[k] > max[k] {
                        std::mem::swap(&mut min[k], &mut max[k]);
                    }
                }
            }
            ItemData::CollisionPoly { verts, radius, material, .. } => {
                let ok = match self {
                    AX | AY | AZ | BX | BY | BZ | CX | CY | CZ => {
                        let i = self as usize - AX as usize;
                        f().map(|v| verts[i / 3][i % 3] = v).is_some()
                    }
                    DX | DY | DZ => {
                        f().map(|v| verts[3][self as usize - DX as usize] = v).is_some()
                    }
                    Radius => f().filter(|v| *v >= 0.).map(|v| *radius = v).is_some(),
                    MatType | ProcId | RoomId | PedDensity | MatFlags | MatColour => {
                        parse_u32(text).map(|v| mat_set(material, self, v)).is_some()
                    }
                    _ => false,
                };
                if !ok {
                    return false;
                }
            }
            ItemData::CollisionVertex { position, .. } => match self {
                X | Y | Z => match f() {
                    Some(v) => position[self as usize - X as usize] = v,
                    None => return false,
                },
                _ => return false,
            },
            _ => return false,
        }
        true
    }
}

fn apply_car_gen(field: CgField, c: &mut CarGenInfo, text: &str) -> bool {
    let f = || text.parse::<f32>().ok().filter(|v| v.is_finite());
    match field {
        X | Y | Z => match f() {
            Some(v) => c.position[field as usize - X as usize] = v,
            None => return false,
        },
        Heading => match f() {
            Some(v) => {
                let r = v.to_radians();
                c.orient = [r.cos(), r.sin()];
            }
            None => return false,
        },
        Length => match f() {
            Some(v) => c.perpendicular_length = v,
            None => return false,
        },
        Model => match parse_hash(text) {
            Some(h) => c.model = h,
            None => return false,
        },
        Flags => match parse_number(text) {
            Some(h) => c.flags = h,
            None => return false,
        },
        Colour1 | Colour2 | Colour3 | Colour4 => match text.parse::<i32>() {
            Ok(v) => c.body_colours[field as usize - Colour1 as usize] = v,
            Err(_) => return false,
        },
        PopGroup => match parse_hash(text) {
            Some(h) => c.pop_group = h,
            None => return false,
        },
        Livery => match text.parse::<i8>() {
            Ok(v) => c.livery = v,
            Err(_) => return false,
        },
        _ => return false,
    }
    true
}

/// The heading in degrees, as CodeWalker shows it: atan2 of the orient vector.
pub fn heading_deg(c: &CarGenInfo) -> f32 {
    c.orient[1].atan2(c.orient[0]).to_degrees()
}

fn hash_text(h: u32) -> String {
    if h == 0 { String::new() } else { format!("0x{h:08X}") }
}

/// A number as hex (`0x…`) or decimal.
/// A value shown by its name in `names`, or its number past them.
fn named(names: &[&str], v: u8) -> String {
    names.get(v as usize).map_or_else(|| v.to_string(), |n| n.to_string())
}

/// A name from `names` (any case, spaces ignored) or its index.
fn parse_named(names: &[&str], text: &str) -> Option<u8> {
    let t: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    names
        .iter()
        .position(|n| n.replace(' ', "").eq_ignore_ascii_case(&t))
        .map(|i| i as u8)
        .or_else(|| text.parse::<u8>().ok())
}

fn parse_bool(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_number(text: &str) -> Option<u32> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => text.parse::<u32>().ok().or_else(|| text.parse::<i32>().ok().map(|v| v as u32)),
    }
}

/// A hash typed as a number, or a name hashed as the game does. Empty is 0.
fn parse_hash(text: &str) -> Option<u32> {
    if text.is_empty() {
        return Some(0);
    }
    parse_number(text).or_else(|| Some(athanor_crypto::hash::joaat_lower(text.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn car_gen_fields_round_trip() {
        let mut d = ItemData::CarGenerator(CarGenInfo {
            position: [0.0; 3],
            orient: [1.0, 0.0],
            perpendicular_length: 2.0,
            model: 0,
            flags: 0,
            body_colours: [-1; 4],
            pop_group: 0,
            livery: -1,
        });
        assert!(Heading.apply(&mut d, "90"));
        assert_eq!(Heading.show(&d), "90.00");
        assert!(Model.apply(&mut d, "adder"));
        assert!(Colour3.apply(&mut d, "-1"));
        assert!(!X.apply(&mut d, "abc"));
        assert!(!TcName.apply(&mut d, "x"));
    }
}
