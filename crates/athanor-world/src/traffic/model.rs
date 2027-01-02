//! The traffic's vehicles as the renderer draws them: a body whose paint is picked by the item's
//! tint row, and its wheels as models of their own, so they can turn.

use athanor_crypto::hash::joaat_lower;
use athanor_formats::drawable::{Drawable, Lod};
use athanor_formats::fragment::Fragment;
use athanor_game::FileKind;

use crate::assets::{Assets, ModelData};
use crate::math::Vec3;
use crate::mesh::{Mesh, Rows, TexRef, convert, convert_skinned, paint_layer, place};
use crate::texture::{MipLayout, TextureData};

/// A vehicle the traffic is made of.
pub(super) struct Kind {
    pub name: &'static str,
    /// How often it is picked.
    pub weight: u8,
    /// Kept off roads closed to big vehicles.
    pub big: bool,
    /// The one paint it always has, as a row of [`PAINTS`].
    pub paint: Option<u8>,
}

const fn kind(name: &'static str, weight: u8) -> Kind {
    Kind { name, weight, big: false, paint: None }
}

const TAXI: u8 = 16;

/// Vehicles of the original game's streets.
pub(super) const KINDS: [Kind; 30] = [
    kind("asea", 3),
    kind("asterope", 3),
    kind("emperor", 2),
    kind("fugitive", 3),
    kind("ingot", 2),
    kind("intruder", 3),
    kind("premier", 3),
    kind("primo", 3),
    kind("stanier", 3),
    kind("stratum", 2),
    kind("washington", 3),
    kind("tailgater", 2),
    kind("schafter2", 2),
    kind("blista", 3),
    kind("issi2", 2),
    kind("dilettante", 3),
    kind("habanero", 2),
    kind("serrano", 2),
    kind("seminole", 2),
    kind("baller", 1),
    kind("cavalcade", 2),
    kind("granger", 1),
    kind("bison", 2),
    kind("sadler", 2),
    kind("minivan", 3),
    kind("rumpo", 2),
    kind("buffalo", 1),
    kind("dominator", 1),
    Kind { paint: Some(TAXI), ..kind("taxi", 3) },
    Kind { big: true, ..kind("mule", 2) },
];

/// Paint colours, the commonest first and repeated by how common they are; the last is the
/// taxis' yellow.
pub(super) const PAINTS: [[u8; 3]; 17] = [
    [12, 13, 15],
    [214, 216, 214],
    [214, 216, 214],
    [134, 138, 142],
    [134, 138, 142],
    [64, 67, 71],
    [64, 67, 71],
    [12, 13, 15],
    [92, 96, 102],
    [88, 14, 16],
    [132, 18, 16],
    [22, 34, 66],
    [44, 66, 100],
    [126, 116, 96],
    [62, 50, 38],
    [30, 50, 38],
    [226, 158, 20],
];

const IDS: u32 = 0xF1A0_0000;
/// The parts of a vehicle, in the low bits of its model ids.
pub(super) const BODY: u32 = 0;
pub(super) const FRONT: u32 = 1;
pub(super) const REAR: u32 = 2;

/// The id a traffic model is asked for and drawn by. No file is named so.
pub(super) fn id(kind: usize, part: u32) -> u32 {
    IDS | (kind as u32) << 2 | part
}

/// The vehicle and part an id names.
fn of_id(id: u32) -> Option<(usize, u32)> {
    let (k, part) = (((id ^ IDS) >> 2) as usize, id & 3);
    (id & 0xFFF0_0000 == IDS && k < KINDS.len() && part <= REAR).then_some((k, part))
}

const LEFT_FRONT: u16 = 27922;
const FRONT_WHEELS: [u16; 2] = [LEFT_FRONT, 26418];
const REAR_WHEELS: [u16; 8] = [29921, 29922, 29923, 27902, 5857, 5858, 5859, 26398];
const RIGHT_WHEELS: [u16; 5] = [26418, 5857, 5858, 5859, 26398];

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Wheel {
    pub at: Vec3,
    pub right: bool,
    pub front: bool,
    pub radius: f32,
}

/// What driving a vehicle takes: where its wheels and lamps are, and its box.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Shape {
    pub wheels: Vec<Wheel>,
    pub min: Vec3,
    pub max: Vec3,
    /// The front and rear axles' places along the vehicle.
    pub axles: [f32; 2],
    /// How high the origin is over the ground.
    pub ride: f32,
    /// Left and right.
    pub heads: [Vec3; 2],
    pub tails: [Vec3; 2],
}

/// A fragment's transform of a child as rows.
fn rows(m: [f32; 16], offset: [f32; 3]) -> Rows {
    std::array::from_fn(|i| [m[i], m[4 + i], m[8 + i], m[12 + i] + offset[i]])
}

fn bounds(m: &Mesh) -> Option<(Vec3, Vec3)> {
    m.vertices
        .iter()
        .map(|v| Vec3::from_array(v.position))
        .fold(None, |b, p| Some(b.map_or((p, p), |(lo, hi): (Vec3, Vec3)| (lo.min(p), hi.max(p)))))
}

struct WheelModel<'r> {
    drawable: Drawable<'r>,
    /// How the fragment turns it, without its place.
    turn: Rows,
}

/// The wheel models of a fragment, front and rear, and where each wheel goes.
fn wheels<'r>(f: &Fragment<'r>) -> ([Option<WheelModel<'r>>; 2], Vec<(Vec3, bool, bool)>) {
    let mut models = [None, None];
    let mut at = Vec::new();
    let Some(pl) = f.physics_lod(0) else { return (models, at) };
    let offset = pl.position_offset();
    for (i, c) in pl.children().enumerate() {
        let tag = c.bone_tag();
        let front = FRONT_WHEELS.contains(&tag);
        if !front && !REAR_WHEELS.contains(&tag) {
            continue;
        }
        let Some(t) = pl.transform(i).map(|t| rows(t, offset)) else { continue };
        let right = RIGHT_WHEELS.contains(&tag);
        at.push((Vec3::new(t[0][3], t[1][3], t[2][3]), right, front));
        let slot = &mut models[!front as usize];
        // The left ones are as modelled; a right one is turned around, which the item does.
        if let Some(d) = c.drawable().map(|d| d.drawable()).filter(|d| d.has_lod(Lod::High))
            && (slot.is_none() || !right)
        {
            let mut turn =
                if right { [[-1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., -1., 0.]] } else { t };
            turn.iter_mut().for_each(|r| r[3] = 0.);
            *slot = Some(WheelModel { drawable: d, turn });
        }
    }
    (models, at)
}

pub(super) fn exists(a: &Assets, kind: usize) -> bool {
    a.fs.find(joaat_lower(KINDS[kind].name.as_bytes()), FileKind::Yft).is_some()
}

/// Reads what driving the vehicle takes. `None` without its file, its wheels or a sound box.
pub(super) fn shape(a: &Assets, kind: usize) -> Option<Shape> {
    let res = a.fs.resource(a.fs.find(joaat_lower(KINDS[kind].name.as_bytes()), FileKind::Yft)?)?;
    let f = Fragment::from_yft(&res);
    let d = f.drawable()?.drawable();
    let pose = f.bone_pose();
    let lod = Lod::ALL.into_iter().find(|&l| d.has_lod(l))?;
    let (min, max) = bounds(&convert(&d, lod, pose.as_deref())?)?;
    let (models, at) = wheels(&f);
    let radius: [Option<f32>; 2] = std::array::from_fn(|k| {
        let m = models[k].as_ref().or(models[1 - k].as_ref())?;
        let (lo, hi) = bounds(&convert(&m.drawable, Lod::High, None)?)?;
        Some((hi.z - lo.z) * 0.5)
    });
    let wheels: Vec<Wheel> = at
        .into_iter()
        .filter_map(|(at, right, front)| {
            Some(Wheel { at, right, front, radius: radius[!front as usize]? })
        })
        .collect();
    let place = crate::mesh::bone_transforms(&d, pose.as_deref()).unwrap_or_default();
    let bone = |name: &str| {
        let i = d.skeleton()?.bones().position(|b| b.name().eq_ignore_ascii_case(name))?;
        let t = place.get(i)?;
        Some(Vec3::new(t[0][3], t[1][3], t[2][3]))
    };
    from_parts(
        wheels,
        min,
        max,
        [bone("headlight_l"), bone("headlight_r")],
        [bone("taillight_l"), bone("taillight_r")],
    )
}

/// A shape from a vehicle's wheels, box and lamps, guessing the lamps it does not name.
pub(super) fn from_parts(
    wheels: Vec<Wheel>,
    min: Vec3,
    max: Vec3,
    heads: [Option<Vec3>; 2],
    tails: [Option<Vec3>; 2],
) -> Option<Shape> {
    let mean = |front: bool| {
        let (n, sum) = wheels
            .iter()
            .filter(|w| w.front == front)
            .fold((0., 0.), |(n, s), w| (n + 1., s + w.at.y));
        (n > 0.).then(|| sum / n)
    };
    let axles = [mean(true)?, mean(false)?];
    let size = max - min;
    if axles[0] - axles[1] < 1. || size.max_element() > 20. || !size.length().is_finite() {
        return None;
    }
    let ride = wheels.iter().map(|w| w.radius - w.at.z).fold(f32::MIN, f32::max);
    let lamp = |k: usize, y: f32| {
        let x = if k == 0 { min.x } else { max.x } * 0.7;
        Vec3::new(x, y, min.z + size.z * 0.45)
    };
    Some(Shape {
        heads: std::array::from_fn(|k| heads[k].unwrap_or_else(|| lamp(k, max.y))),
        tails: std::array::from_fn(|k| tails[k].unwrap_or_else(|| lamp(k, min.y))),
        wheels,
        min,
        max,
        axles,
        ride,
    })
}

/// A palette of one column: each row a colour the item's tint row picks.
fn palette(colours: &[[u8; 3]]) -> TextureData {
    let data = colours.iter().flat_map(|c| [c[0], c[1], c[2], 255]).collect();
    let height = colours.len() as u32;
    TextureData {
        dxgi: 28,
        width: 1,
        height,
        mips: vec![MipLayout { width: 1, height, row_pitch: 4, rows: height, offset: 0 }],
        data,
    }
}

const PAINT: u32 = joaat_lower(b"traffic_paint");
const RIMS: u32 = joaat_lower(b"traffic_rims");
const TRIM: u32 = joaat_lower(b"traffic_trim");

/// Gives painted parts the palette their layer takes its colour from.
fn paint(d: &Drawable<'_>, mesh: &mut Mesh, shaders: &[u16]) {
    for (p, &s) in mesh.parts.iter_mut().zip(shaders) {
        let hash = match paint_layer(d, s as usize) {
            0 => continue,
            1..=3 => PAINT,
            4 => RIMS,
            _ => TRIM,
        };
        (p.tint, p.tint_mode) = (Some(TexRef { hash, embedded: true }), 1);
    }
}

/// One level of a drawable, painted. Triangles of the bones `hide` names collapse.
fn level(d: &Drawable<'_>, lod: Lod, pose: Option<&[Rows]>, hide: &[bool]) -> Option<Mesh> {
    let on = |b: u16| Some(hide.get(b as usize).copied().unwrap_or(false) as u16);
    let s = convert_skinned(d, lod, pose, &on)?;
    let mut mesh = s.mesh;
    paint(d, &mut mesh, &s.shaders);
    if hide.contains(&true) {
        let hidden: Vec<bool> = s
            .skin
            .iter()
            .map(|v| v.bones.iter().zip(v.weights).any(|(&b, w)| b == 1 && w > 127))
            .collect();
        for p in &mesh.parts {
            let range = p.first_index as usize..(p.first_index + p.index_count) as usize;
            for t in mesh.indices[range].as_chunks_mut::<3>().0 {
                let gone = |&i: &u16| {
                    hidden.get(p.base_vertex as usize + i as usize).copied().unwrap_or(false)
                };
                if t.iter().any(gone) {
                    *t = [t[0]; 3];
                }
            }
        }
    }
    Some(mesh)
}

/// Loads a traffic model by its id; `None` for any other id.
pub(crate) fn load(a: &Assets, model: u32) -> Option<Option<ModelData>> {
    let (kind, part) = of_id(model)?;
    if a.world.archetype(model).is_some() {
        return None;
    }
    Some(load_part(a, model, kind, part))
}

fn load_part(a: &Assets, model: u32, kind: usize, part: u32) -> Option<ModelData> {
    let name = joaat_lower(KINDS[kind].name.as_bytes());
    let res = a.fs.resource(a.fs.find(name, FileKind::Yft)?)?;
    let f = Fragment::from_yft(&res);
    let body = f.drawable()?.drawable();
    let mut m = ModelData { archetype: model, txd: name, ..Default::default() };
    let parents = a.vehicle_txds.get_or_init(|| athanor_game::vehicle_txd_parents(&a.fs));
    let mut next = Some(name);
    while let Some(t) = next.filter(|t| !m.sd_chain.contains(t)) {
        m.sd_chain.push(t);
        next = parents.get(&t).copied();
    }
    for t in a.world.txd.parents_of(name).chain([joaat_lower(b"vehshare")]) {
        if !m.sd_chain.contains(&t) {
            m.sd_chain.push(t);
        }
    }
    if part == BODY {
        let pose = f.bone_pose();
        // Extras are alternatives of one another: the first alone is kept.
        let mut first = true;
        let hide: Vec<bool> = body.skeleton().map_or_else(Vec::new, |s| {
            s.bones()
                .map(|b| {
                    let extra = b.name().to_ascii_lowercase().starts_with("extra_");
                    extra && !std::mem::take(&mut first)
                })
                .collect()
        });
        for lod in Lod::ALL {
            m.lod_dist[lod as usize] = body.lod_distance(lod);
            m.lods[lod as usize] = level(&body, lod, pose.as_deref(), &hide);
        }
    } else {
        let (models, _) = wheels(&f);
        let [front, rear] = models;
        let w = if part == FRONT { front.or(rear) } else { rear.or(front) }?;
        for lod in Lod::ALL {
            m.lod_dist[lod as usize] = w.drawable.lod_distance(lod);
            m.lods[lod as usize] = level(&w.drawable, lod, None, &[]).map(|mut mesh| {
                place(&mut mesh.vertices, &w.turn);
                mesh
            });
        }
    }
    if let Some(td) = body.shader_group().and_then(|g| g.texture_dictionary()) {
        m.embedded.extend(td.textures().filter_map(|t| {
            Some((t.name_hash(), TextureData::from_texture(&t, a.options.max_texture)?))
        }));
    }
    m.embedded.push((PAINT, palette(&PAINTS)));
    m.embedded.push((RIMS, palette(&[[128, 130, 134]])));
    m.embedded.push((TRIM, palette(&[[40, 38, 36]])));
    m.lods.iter().any(Option::is_some).then_some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_name_their_parts() {
        for k in 0..KINDS.len() {
            for p in [BODY, FRONT, REAR] {
                assert_eq!(of_id(id(k, p)), Some((k, p)));
            }
        }
        assert_eq!(of_id(id(KINDS.len(), BODY)), None);
        assert_eq!(of_id(joaat_lower(b"taxi")), None);
        assert_eq!(of_id(IDS | 3), None);
    }

    #[test]
    fn palettes_hold_a_colour_a_row() {
        let p = palette(&PAINTS);
        assert_eq!((p.width, p.height as usize, p.data.len()), (1, PAINTS.len(), PAINTS.len() * 4));
        assert_eq!(&p.data[TAXI as usize * 4..][..4], &[226, 158, 20, 255]);
    }
}
