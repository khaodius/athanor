//! Where the world view's options meet the renderer. The renderer reads the whole `World`;
//! the pieces it does not act on yet are kept in the settings until it does.

use athanor_render::{GizmoMode, Viewport};
use athanor_settings::{Gizmo, TransformSpace, Viewer, World};
use athanor_world::{EntityFields, EntityRef, Vec3};

/// Pushes every option to the renderer.
pub fn apply(vp: &Viewport, w: &World, v: &Viewer) {
    vp.set_world_options(w);
    vp.set_smoothing(w.camera_smoothing);
    vp.set_msaa(v.msaa);
    let mut c = vp.camera();
    let fov = v.fov.to_radians();
    if (c.fov_y - fov).abs() > 1e-4 {
        c.fov_y = fov;
        vp.set_camera(c);
    }
    let mode = match w.gizmo {
        Gizmo::Select => GizmoMode::None,
        Gizmo::Move => GizmoMode::Move,
        Gizmo::Rotate => GizmoMode::Rotate,
        Gizmo::Scale => GizmoMode::Scale,
    };
    vp.set_gizmo(mode, w.transform_space == TransformSpace::World);
}

/// The clock, in hours.
pub fn set_time_of_day(vp: &Viewport, hours: f32) {
    vp.set_time_of_day(hours);
}

/// Sets any entity's fields, selected or not.
pub fn edit_entity(vp: &Viewport, r: EntityRef, f: EntityFields) -> bool {
    vp.edit_entity(r, f);
    true
}

/// Puts the camera at `p`, keeping where it looks.
pub fn go_to(vp: &Viewport, p: [f32; 3]) {
    vp.go_to(Vec3::new(p[0], p[1], p[2]));
}

/// Turns the camera to `yaw` and `pitch` in radians.
pub fn look_at(vp: &Viewport, yaw: f32, pitch: f32) {
    let mut c = vp.camera();
    c.yaw = yaw;
    c.pitch = pitch;
    vp.set_camera(c);
}
