//! The world view and map editor's options: CodeWalker's View, Options and toolbar state, kept in
//! `[world]` so they last across starts as CodeWalker keeps its own.
//!
//! The renderer reads this struct as it is; nothing here depends on the GPU or the UI.

use serde::{Deserialize, Serialize};

use crate::{Dlss, Renderer, Tracing};

choice!(
    /// What the 3D view shows.
    ViewMode, "lowercase", {
        #[default]
        World => "World view",
        Ymap => "Ymap view",
        Model => "Model view",
    }
);

choice!(
    /// The coarsest level of detail drawn.
    MaxLod, "lowercase", {
        #[default]
        OrphanHd => "ORPHANHD",
        Hd => "HD",
        Lod => "LOD",
        Slod1 => "SLOD1",
        Slod2 => "SLOD2",
        Slod3 => "SLOD3",
        Slod4 => "SLOD4",
    }
);

choice!(
    /// How collision meshes show against the map's own drawables.
    CollisionView, "kebab-case", {
        /// In front where they are in front; where the map covers them, faintly through it.
        #[default]
        SeeThrough => "See-through",
        /// Only where they are in front of the map, as CodeWalker draws them.
        Depth => "Hidden by the map",
        /// The map left out: collision on its own.
        Only => "Collision only",
    }
);

choice!(
    /// What a click in the view picks.
    SelectionMode, "kebab-case", {
        #[default]
        Entity => "Entity",
        EntityExtension => "Entity Extension",
        ArchetypeExtension => "Archetype Extension",
        TimeCycleModifier => "Time Cycle Modifier",
        CarGenerator => "Car Generator",
        Grass => "Grass",
        WaterQuad => "Water Quad",
        WaterCalmingQuad => "Water Calming Quad",
        WaterWaveQuad => "Water Wave Quad",
        Collision => "Collision",
        NavMesh => "Nav Mesh",
        TrafficPath => "Traffic Path",
        TrainTrack => "Train Track",
        LodLights => "Lod Lights",
        InteriorInstance => "Interior Instance",
        Scenario => "Scenario",
        Audio => "Audio",
        Occlusion => "Occlusion",
    }
);

choice!(
    /// The transform the selection widget applies.
    Gizmo, "lowercase", {
        #[default]
        Select => "Select",
        Move => "Move",
        Rotate => "Rotate",
        Scale => "Scale",
    }
);

choice!(
    /// The axes the widget moves along.
    TransformSpace, "lowercase", {
        Object => "Object space",
        #[default]
        World => "World space",
    }
);

choice!(
    /// Where a moved item lands.
    SnapMode, "kebab-case", {
        #[default]
        Off => "No snapping",
        Ground => "Snap to Ground",
        Grid => "Snap to Grid",
        GridGround => "Snap to Grid and Ground",
    }
);

choice!(
    /// The camera's projection.
    CameraMode, "kebab-case", {
        #[default]
        Perspective => "Perspective",
        Orthographic => "Orthographic",
        Map => "2D Map",
    }
);

choice!(
    /// What the shaders output: the lit scene or one vertex attribute.
    RenderMode, "kebab-case", {
        #[default]
        Default => "Default",
        SingleTexture => "Single texture",
        VertexNormals => "Vertex normals",
        VertexTangents => "Vertex tangents",
        VertexColour1 => "Vertex colour 1",
        VertexColour2 => "Vertex colour 2",
        TextureCoord1 => "Texture coord 1",
        TextureCoord2 => "Texture coord 2",
        TextureCoord3 => "Texture coord 3",
    }
);

choice!(
    /// The UV set the single texture mode samples with.
    TexCoords, "kebab-case", {
        #[default]
        Coord1 => "Texture coord 1",
        Coord2 => "Texture coord 2",
        Coord3 => "Texture coord 3",
    }
);

choice!(
    /// How bounds are drawn.
    BoundsStyle, "lowercase", {
        None => "None",
        #[default]
        Boxes => "Boxes",
        Spheres => "Spheres",
    }
);

choice!(
    /// The weather region.
    Region, "UPPERCASE", {
        #[default]
        Global => "GLOBAL",
        Urban => "URBAN",
    }
);

/// The game's weather types, for when the game's own list has not loaded.
pub const WEATHERS: &[&str] = &[
    "EXTRASUNNY",
    "CLEAR",
    "CLOUDS",
    "SMOG",
    "FOGGY",
    "OVERCAST",
    "RAIN",
    "THUNDER",
    "CLEARING",
    "NEUTRAL",
    "SNOW",
    "BLIZZARD",
    "SNOWLIGHT",
    "XMAS",
    "HALLOWEEN",
];

/// A named place to fly to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub name: String,
    pub position: [f32; 3],
}

/// CodeWalker's default markers.
pub fn default_markers() -> Vec<Marker> {
    let m = |name: &str, x: f32, y: f32, z: f32| Marker { name: name.into(), position: [x, y, z] };
    vec![
        m("Legion Square", 195.0, -934.0, 30.0),
        m("Maze Bank Tower", -75.0, -819.0, 326.0),
        m("Vinewood Sign", 711.0, 1198.0, 348.0),
        m("Mount Chiliad", 501.0, 5604.0, 797.0),
        m("Fort Zancudo", -2047.0, 3132.0, 32.0),
        m("Los Santos International Airport", -1037.0, -2737.0, 20.0),
        m("Sandy Shores Airfield", 1747.0, 3273.0, 41.0),
        m("Paleto Bay", -279.0, 6226.0, 31.0),
        m("Del Perro Pier", -1850.0, -1231.0, 13.0),
        m("North Yankton", 3360.0, -4849.0, 111.0),
        m("Cayo Perico", 4840.0, -5174.0, 2.0),
    ]
}

/// The tab the side panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelTab {
    #[default]
    View,
    Markers,
    Selection,
    Options,
}

/// What the weather does to the world view besides its light and sky.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WeatherEffects {
    pub on: bool,
    /// How much rain or snow falls beside what the weather brings, 0 to 2.
    pub amount: f32,
    /// Wet ground with puddles while it rains.
    pub wet_ground: bool,
    /// Snow lying on the ground while it snows, and in the Christmas weather.
    pub snow_cover: bool,
    pub lightning: bool,
}

impl Default for WeatherEffects {
    fn default() -> Self {
        Self { on: true, amount: 1.0, wet_ground: true, snow_cover: true, lightning: true }
    }
}

impl WeatherEffects {
    pub fn sanitize(&mut self) {
        self.amount = finite_or(self.amount, 1.0).clamp(0.0, 2.0);
    }
}

/// Every world view option.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct World {
    // View.
    pub view_mode: ViewMode,
    pub max_lod: MaxLod,
    /// Scales LOD distances, 0.1 to 10.
    pub lod_distance: f32,
    /// Scales detail distances, 0.1 to 10.
    pub detail_distance: f32,
    pub dynamic_lod: bool,
    pub scripted_ymaps: bool,
    /// With a FiveM resource open, draw only the game's scripted map files that the resources'
    /// scripts request, as the server's players see them.
    pub scripted_as_server: bool,
    /// Draw North Yankton, the prologue map far to the north east.
    pub north_yankton: bool,
    /// Draw Cayo Perico, the heist island to the south.
    pub cayo_perico: bool,
    pub ymap_time_filter: bool,
    pub ymap_weather_filter: bool,
    pub mods: bool,
    pub dlc: bool,
    /// The newest DLC pack loaded; none for all of them.
    pub dlc_level: Option<String>,
    /// Ymap view: the map files to show, one per line.
    pub ymaps_to_load: String,
    pub ymap_children: bool,
    /// Model view: the archetype shown.
    pub model: String,

    // Window parts.
    pub status_bar: bool,
    /// The prop browser's tile size: 0 small, 1 medium, 2 large.
    pub prop_tile: u8,
    pub toolbar: bool,
    pub error_console: bool,
    pub panel_open: bool,
    pub panel_tab: PanelTab,
    pub panel_width: f32,
    /// Where the viewport and the tool panels sit, docked and sized; see [`dock`].
    pub dock: athanor_dock::Layout,
    /// The default layout's revision when `dock` was saved; an older one is reset to the
    /// new default once. Missing in old files, so it reads as 0.
    #[serde(default)]
    pub dock_rev: u32,

    // Editing.
    pub selection_mode: SelectionMode,
    pub mouse_select: bool,
    /// Highlight what a click would pick as the mouse passes over it.
    pub hover_highlight: bool,
    pub gizmo: Gizmo,
    pub transform_space: TransformSpace,
    pub snap: SnapMode,
    /// Grid size in meters for grid snapping.
    pub snap_grid: f32,
    /// Rotation snapping in degrees; 0 is off.
    pub snap_angle: f32,

    // Options, general.
    pub entities: bool,
    pub grass: bool,
    pub car_generators: bool,
    /// Vehicles driving the map's roads, and how many: 1 is the usual traffic, 0.1 to 4.
    pub traffic: bool,
    pub traffic_density: f32,
    pub timed_entities: bool,
    pub timed_entities_always: bool,
    pub interiors: bool,
    pub water_quads: bool,
    pub collision_meshes: bool,
    /// Collision and nav mesh range in cells, 1 to 15.
    pub collision_range: u32,
    pub collision_layers: [bool; 4],
    pub collision_view: CollisionView,
    /// A moved collision polygon takes vertices of its own first, so the polygons sharing its
    /// corners stay as they are instead of stretching after it.
    pub collision_detach: bool,
    pub camera_mode: CameraMode,
    /// Detail of the 2D map, 0.1 to 10.
    pub map_detail: f32,
    /// How slowly the camera eases into a turn, as CodeWalker's camera smoothing; 0 turns at once.
    pub camera_smoothing: f32,
    pub save_position: bool,
    pub save_time: bool,
    /// The camera when the app was closed, when `save_position` is on.
    pub last_position: Option<[f32; 3]>,
    pub last_yaw_pitch: Option<[f32; 2]>,

    // Options, render.
    pub render_mode: RenderMode,
    pub tex_coords: TexCoords,
    pub anisotropic: bool,
    pub hd_textures: bool,
    pub wireframe: bool,
    pub proxies: bool,
    pub wait_for_children: bool,
    /// Leave out what the map files' occluders hide, as the game does.
    pub occlusion: bool,
    /// Play the clips that move textures across signs, screens and billboards.
    pub texture_animation: bool,
    /// Soften the sun's and sky light's tints by day towards the hue the game shows, in place
    /// of CodeWalker's colours.
    pub game_light_hue: bool,
    /// Light the view with the map files' timecycle modifier boxes around the camera, as the
    /// game does. Off by default, as CodeWalker draws them: a box's tint or darkness then shows
    /// only where it is turned on. Stored under a new name, so the earlier default of on does
    /// not carry over.
    #[serde(rename = "timecycle_boxes")]
    pub timecycle_zones: bool,
    /// The world drawn at this share of the view's width and height, then scaled up: 1 is
    /// full resolution. Lower is faster when the view is limited by pixels.
    pub render_scale: f32,
    /// Draw each drawable's lower detail models with distance, by its own LOD distances.
    /// CodeWalker always draws the high detail ones.
    pub drawable_lods: bool,
    pub near_clip: f32,
    pub far_clip: f32,

    // Options, helpers.
    pub selection_bounds: bool,
    pub bounds_style: BoundsStyle,
    pub bounds_depth_clip: bool,
    /// Bounds drawn within this many meters.
    pub bounds_range: f32,
    pub selection_widget: bool,
    /// Widget size, 0.5 to 3.
    pub widget_size: f32,
    pub paths: bool,
    pub path_bounds: bool,
    pub paths_depth_clip: bool,
    pub train_paths: bool,
    pub nav_meshes: bool,
    pub pop_zones: bool,
    pub heightmaps: bool,
    pub watermaps: bool,
    pub audio_outer_bounds: bool,
    pub skeletons: bool,
    pub marker_depth_clip: bool,
    pub show_marker: bool,

    // Options, lighting.
    pub deferred: bool,
    pub hdr: bool,
    pub shadows: bool,
    pub skydome: bool,
    /// Height fog and the haze of distance.
    pub fog: bool,
    /// Rain, snow and lightning, where the weather has them.
    pub weather_effects: WeatherEffects,
    pub hd_lights: bool,
    pub lod_lights: bool,
    pub natural_ambient: bool,
    pub artificial_ambient: bool,
    /// Right-drag turns the sun.
    pub drag_light_direction: bool,
    /// Right-drag runs the clock.
    pub drag_time_of_day: bool,
    /// Hours, 0 to 24.
    pub time_of_day: f32,
    /// Game minutes per real second while the clock runs.
    pub time_speed: f32,
    pub time_running: bool,
    pub weather: String,
    pub region: Region,
    pub clouds: String,
    pub cloud_param: String,
    pub cloud_param_value: f32,

    pub markers: Vec<Marker>,

    // Options, ray tracing. Tables of their own, so last.
    pub renderer: Renderer,
    pub tracing: Tracing,
    pub dlss: Dlss,
}

impl Default for World {
    fn default() -> Self {
        Self {
            view_mode: ViewMode::World,
            max_lod: MaxLod::OrphanHd,
            lod_distance: 1.0,
            detail_distance: 1.0,
            dynamic_lod: true,
            scripted_ymaps: true,
            scripted_as_server: true,
            north_yankton: true,
            cayo_perico: true,
            ymap_time_filter: true,
            ymap_weather_filter: true,
            mods: true,
            dlc: true,
            dlc_level: None,
            ymaps_to_load: String::new(),
            ymap_children: false,
            model: String::new(),
            status_bar: true,
            prop_tile: 1,
            toolbar: true,
            error_console: false,
            panel_open: true,
            panel_tab: PanelTab::View,
            panel_width: 300.0,
            dock: dock::default_layout(),
            dock_rev: dock::REVISION,
            selection_mode: SelectionMode::Entity,
            mouse_select: true,
            hover_highlight: true,
            gizmo: Gizmo::Select,
            transform_space: TransformSpace::World,
            snap: SnapMode::Off,
            snap_grid: 1.0,
            snap_angle: 0.0,
            entities: true,
            grass: true,
            car_generators: false,
            traffic: false,
            traffic_density: 1.0,
            timed_entities: true,
            timed_entities_always: false,
            interiors: true,
            water_quads: true,
            collision_meshes: false,
            collision_range: 4,
            collision_layers: [true; 4],
            collision_view: CollisionView::SeeThrough,
            collision_detach: true,
            camera_mode: CameraMode::Perspective,
            map_detail: 1.0,
            camera_smoothing: 10.0,
            save_position: true,
            save_time: true,
            last_position: None,
            last_yaw_pitch: None,
            render_mode: RenderMode::Default,
            tex_coords: TexCoords::Coord1,
            anisotropic: true,
            hd_textures: true,
            wireframe: false,
            proxies: false,
            wait_for_children: true,
            occlusion: true,
            texture_animation: true,
            game_light_hue: false,
            timecycle_zones: false,
            render_scale: 1.0,
            drawable_lods: false,
            near_clip: 0.5,
            far_clip: 100_000.0,
            selection_bounds: true,
            bounds_style: BoundsStyle::Boxes,
            bounds_depth_clip: true,
            bounds_range: 100.0,
            selection_widget: true,
            widget_size: 1.0,
            paths: false,
            path_bounds: true,
            paths_depth_clip: true,
            train_paths: false,
            nav_meshes: false,
            pop_zones: false,
            heightmaps: false,
            watermaps: false,
            audio_outer_bounds: false,
            skeletons: false,
            marker_depth_clip: false,
            show_marker: true,
            deferred: true,
            hdr: true,
            shadows: true,
            skydome: true,
            fog: true,
            weather_effects: WeatherEffects::default(),
            hd_lights: true,
            lod_lights: true,
            natural_ambient: true,
            artificial_ambient: true,
            drag_light_direction: false,
            drag_time_of_day: true,
            time_of_day: 12.0,
            time_speed: 0.5,
            time_running: false,
            weather: "EXTRASUNNY".into(),
            region: Region::Global,
            clouds: "contrails".into(),
            cloud_param: String::new(),
            cloud_param_value: 0.0,
            markers: default_markers(),
            renderer: Renderer::Rasterized,
            tracing: Tracing::default(),
            dlss: Dlss::default(),
        }
    }
}

/// The world view's dockable panels and their default places.
pub mod dock {
    use athanor_dock::{Axis, Child, DropTarget, Edge, Layout, Node, PanelId, Stack, TreeId, Zone};

    /// The 3D view. It always stays in the main window.
    pub const VIEWPORT: PanelId = PanelId(0);
    pub const VIEW: PanelId = PanelId(1);
    pub const MARKERS: PanelId = PanelId(2);
    pub const SELECTION: PanelId = PanelId(3);
    pub const OPTIONS: PanelId = PanelId(4);
    /// The timecycle and weather editor.
    pub const TIMECYCLE: PanelId = PanelId(5);
    /// The prop browser. Not in the layout until it is opened, and closed with its window.
    pub const PROPS: PanelId = PanelId(6);
    /// The tool panels, in their default tab order.
    pub const TOOLS: [PanelId; 5] = [VIEW, MARKERS, SELECTION, OPTIONS, TIMECYCLE];

    /// Bumped when [`default_layout`] changes enough that saved layouts should start over.
    pub const REVISION: u32 = 1;

    /// The viewport with the tool panels in one narrow stack down its right side.
    pub fn default_layout() -> Layout {
        Layout::new(Node::Split {
            axis: Axis::Row,
            children: vec![
                Child { size: 0.84, node: Node::Stack(Stack::new(VIEWPORT)) },
                Child {
                    size: 0.16,
                    node: Node::Stack(Stack { panels: TOOLS.to_vec(), active: 0 }),
                },
            ],
        })
    }

    /// Drops unknown panels, and puts back any panel a saved layout lost: the viewport into
    /// the main window, a tool panel beside the other tool panels.
    pub fn sanitize(layout: &mut Layout) {
        layout.normalize();
        if layout.validate().is_err() {
            *layout = default_layout();
            return;
        }
        layout.retain(|p| p == VIEWPORT || p == PROPS || TOOLS.contains(&p));
        if layout.find(VIEWPORT).is_some_and(|l| l.tree != TreeId::Main) {
            layout.remove(VIEWPORT);
        }
        if !layout.contains(VIEWPORT) {
            let zone = if layout.main.is_empty() { Zone::Center } else { Zone::Edge(Edge::Left) };
            let target = DropTarget::Root { tree: TreeId::Main, zone };
            if layout.insert(VIEWPORT, target).is_err() {
                *layout = default_layout();
                return;
            }
        }
        for p in TOOLS {
            if layout.contains(p) {
                continue;
            }
            let anchor = TOOLS.iter().copied().find(|&q| layout.contains(q));
            let target = match anchor {
                Some(anchor) => DropTarget::Stack { anchor, zone: Zone::Center },
                None => DropTarget::Root { tree: TreeId::Main, zone: Zone::Edge(Edge::Right) },
            };
            if layout.insert(p, target).is_err() {
                *layout = default_layout();
                return;
            }
        }
    }
}

fn finite_or(v: f32, d: f32) -> f32 {
    if v.is_finite() { v } else { d }
}

impl World {
    /// Clamps every number into its range.
    pub fn sanitize(&mut self) {
        let d = Self::default();
        self.prop_tile = self.prop_tile.min(2);
        self.lod_distance = finite_or(self.lod_distance, 1.0).clamp(0.1, 10.0);
        self.detail_distance = finite_or(self.detail_distance, 1.0).clamp(0.1, 10.0);
        self.traffic_density = finite_or(self.traffic_density, 1.0).clamp(0.1, 4.0);
        self.render_scale = finite_or(self.render_scale, 1.0).clamp(0.25, 2.0);
        self.tracing.sanitize();
        self.weather_effects.sanitize();
        self.map_detail = finite_or(self.map_detail, 1.0).clamp(0.1, 10.0);
        self.camera_smoothing = finite_or(self.camera_smoothing, 10.0).clamp(0.0, 30.0);
        self.panel_width = finite_or(self.panel_width, d.panel_width).clamp(220.0, 640.0);
        if self.dock_rev < dock::REVISION {
            self.dock = dock::default_layout();
            self.dock_rev = dock::REVISION;
        }
        dock::sanitize(&mut self.dock);
        self.snap_grid = finite_or(self.snap_grid, 1.0).clamp(0.01, 1000.0);
        self.snap_angle = finite_or(self.snap_angle, 0.0).clamp(0.0, 180.0);
        self.collision_range = self.collision_range.clamp(1, 15);
        self.near_clip = finite_or(self.near_clip, d.near_clip).clamp(0.01, 100.0);
        self.far_clip = finite_or(self.far_clip, d.far_clip).clamp(100.0, 1_000_000.0);
        self.bounds_range = finite_or(self.bounds_range, d.bounds_range).clamp(1.0, 10_000.0);
        self.widget_size = finite_or(self.widget_size, 1.0).clamp(0.5, 3.0);
        self.time_of_day = finite_or(self.time_of_day, 12.0).rem_euclid(24.0);
        self.time_speed = finite_or(self.time_speed, 0.5).clamp(0.0, 60.0);
        self.cloud_param_value = finite_or(self.cloud_param_value, 0.0).clamp(-10.0, 10.0);
        if self.weather.trim().is_empty() {
            self.weather = d.weather;
        }
        if self.dlc_level.as_ref().is_some_and(|l| l.trim().is_empty()) {
            self.dlc_level = None;
        }
        self.last_position = self.last_position.filter(|p| p.iter().all(|v| v.is_finite()));
        self.last_yaw_pitch = self.last_yaw_pitch.filter(|p| p.iter().all(|v| v.is_finite()));
        self.markers.retain(|m| m.position.iter().all(|v| v.is_finite()));
    }

    /// The clock as `hh:mm`.
    pub fn clock(&self) -> String {
        let m = (self.time_of_day * 60.0).round() as u32 % (24 * 60);
        format!("{:02}:{:02}", m / 60, m % 60)
    }

    /// Moves the clock by `hours`, wrapping around midnight.
    pub fn advance_time(&mut self, hours: f32) {
        self.time_of_day = (self.time_of_day + hours).rem_euclid(24.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use athanor_dock::{DropTarget, TreeId, Zone};

    #[test]
    fn clock_wraps() {
        let mut w = World { time_of_day: 23.5, ..World::default() };
        w.advance_time(1.0);
        assert_eq!(w.clock(), "00:30");
        w.advance_time(-1.0);
        assert_eq!(w.clock(), "23:30");
    }

    #[test]
    fn sanitize_clamps() {
        let mut w = World {
            lod_distance: f32::NAN,
            collision_range: 99,
            time_of_day: 25.0,
            ..World::default()
        };
        w.sanitize();
        assert_eq!(w.lod_distance, 1.0);
        assert_eq!(w.collision_range, 15);
        assert!((w.time_of_day - 1.0).abs() < 1e-5);
    }

    #[test]
    fn dock_round_trips_and_heals() {
        let w = World::default();
        let text = toml::to_string(&w).unwrap();
        let back: World = toml::from_str(&text).unwrap();
        assert_eq!(back.dock, w.dock);

        let mut lost = w.dock.clone();
        lost.remove(dock::SELECTION);
        lost.remove(dock::VIEWPORT);
        dock::sanitize(&mut lost);
        assert!(lost.contains(dock::SELECTION) && lost.contains(dock::VIEWPORT));
        assert!(lost.validate().is_ok());
    }

    #[test]
    fn the_prop_browser_is_kept_where_it_is_and_not_put_back() {
        use athanor_dock::Rect;
        let mut l = dock::default_layout();
        dock::sanitize(&mut l);
        assert!(!l.contains(dock::PROPS));
        let at = DropTarget::Stack { anchor: dock::VIEW, zone: Zone::Center };
        l.insert(dock::PROPS, at).unwrap();
        l.detach(dock::PROPS, Some(Rect { x: 1., y: 2., w: 760., h: 640. })).unwrap();
        l.activate(dock::VIEW);
        dock::sanitize(&mut l);
        assert!(matches!(l.find(dock::PROPS).unwrap().tree, TreeId::Floating(_)));
        l.remove(dock::PROPS);
        dock::sanitize(&mut l);
        assert_eq!(l.main, dock::default_layout().main);
    }
}
