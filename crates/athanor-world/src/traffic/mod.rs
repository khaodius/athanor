//! Ambient traffic: vehicles that drive the map's path nodes around the camera, for show. It
//! only reads the map, and nothing of it is ever selected, edited or saved.
//!
//! Each vehicle follows a lane from link to link, keeps its distance, slows into bends and takes
//! turns at junctions. Its front axle runs on the lane and drags the rear one behind it, which
//! is what makes it turn as a car does. A thread of its own measures the ground under the lanes
//! from the map's collision, since path nodes are too far apart to drive on. Past the vehicles,
//! at night, lights alone run along the roads, placed by the clock without any state.

mod model;

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use athanor_formats::cachedat::BoundsItem;
use athanor_formats::nodes::{NodeDictionary, PathNode};
use athanor_game::HashMap;

use self::model::{BODY, FRONT, KINDS, PAINTS, REAR, Shape, id};
use crate::assets::{Assets, ModelData};
use crate::gizmo::{LineVertex, rgba};
use crate::math::{Frustum, Mat4, Vec3};
use crate::stream::{DrawItem, EntityRef, path_area};

/// A traffic model by its id; `None` for an id that is not one.
pub(crate) fn load_model(a: &Assets, model: u32) -> Option<Option<ModelData>> {
    model::load(a, model)
}

/// Loaded path files, by area.
pub type Areas = HashMap<u16, Option<Arc<NodeDictionary>>>;
/// A node: its area, and its index there.
type Node = (u16, u16);
/// A link: the node it leaves, and its place among that node's links.
type LinkKey = (u16, u16, u8);

/// Metres around the camera that vehicles drive in, and how much further they go before they
/// are taken away.
const RANGE: f32 = 400.;
const MARGIN: f32 = 60.;
/// Vehicles at full density, and metres of lane there must be for each.
const MOST: f32 = 90.;
const LANE_EACH: f32 = 75.;
/// The most vehicles at any density.
const CAP: usize = 360;

const ACCEL: f32 = 2.;
const BRAKE: f32 = 3.;
/// Sideways acceleration drivers take a bend at.
const CORNERING: f32 = 2.6;
/// Metres kept to a standing vehicle, and seconds to a moving one.
const GAP: f32 = 2.4;
const HEADWAY: f32 = 1.3;

/// Ground heights are measured this far apart along a lane.
const STEP: f32 = 2.5;
/// The ground is looked for this far above and below where the nodes say.
const LOOK: f32 = 2.5;

/// The share of the day's traffic each hour has.
const HOURS: [f32; 24] = [
    0.4, 0.35, 0.3, 0.3, 0.35, 0.45, 0.65, 0.9, 1., 0.95, 0.85, 0.85, 0.9, 0.9, 0.9, 0.95, 1., 1.,
    1., 0.9, 0.8, 0.7, 0.6, 0.5,
];

/// Whether vehicles have their lamps on.
pub fn lamps_on(hour: f32) -> bool {
    !(6.5..19.5).contains(&hour)
}

/// Whether an item's entity is one of the traffic's.
pub fn owns(e: EntityRef) -> bool {
    e.ymap == u32::MAX && e.index >> 30 == 1
}

/// A way along one link, in its direction.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Link {
    key: LinkKey,
    to: Node,
    a: Vec3,
    b: Vec3,
    /// Along it on the flat, and to its right.
    dir: Vec3,
    right: Vec3,
    /// Its length on the flat.
    len: f32,
    lanes: u8,
    /// Sideways metres of the first lane's near edge, and a lane's width.
    inner: f32,
    width: f32,
    /// Metres a second.
    speed: f32,
    density: u8,
    big: bool,
}

fn node(areas: &Areas, n: Node) -> Option<(&NodeDictionary, &PathNode)> {
    let d = areas.get(&n.0)?.as_ref()?;
    Some((d, d.nodes.get(n.1 as usize)?))
}

/// Whether cars use a node: not pedestrians', boats', off the road, or switched off.
fn drivable(n: &PathNode) -> bool {
    let [f0, _, f2, ..] = n.flags;
    !n.is_ped() && f0 & 8 == 0 && f2 & (128 | 32 | 16) == 0 && n.special() != 19
}

/// The link by its key, when it has lanes that way. Lanes lie as CodeWalker draws them.
fn link(areas: &Areas, key: LinkKey) -> Option<Link> {
    let (d, n) = node(areas, (key.0, key.1))?;
    let l = d.links_of(n).get(key.2 as usize)?;
    let (_, m) = node(areas, (l.area, l.node))?;
    let (ahead, back) = (l.flags[2] >> 5 & 7, l.flags[2] >> 2 & 7);
    // Shortcuts join the lanes of a junction, and some links are not for driving on.
    if ahead == 0 || l.flags[2] & 3 != 0 || !drivable(n) || !drivable(m) {
        return None;
    }
    let (a, b) = (Vec3::from_array(n.position), Vec3::from_array(m.position));
    let flat = Vec3::new(b.x - a.x, b.y - a.y, 0.);
    let len = flat.length();
    if len < 0.5 {
        return None;
    }
    let dir = flat * (1. / len);
    let width = if l.flags[1] & 2 != 0 { 4. } else { 5.5 };
    let offset = (l.flags[1] >> 4 & 7) as f32 / 7. * if l.flags[1] & 128 != 0 { -0.5 } else { 0.5 };
    let inner = width * offset - if back == 0 { width * ahead as f32 * 0.5 } else { 0. };
    Some(Link {
        key,
        to: (l.area, l.node),
        a,
        b,
        dir,
        right: Vec3::new(dir.y, -dir.x, 0.),
        len,
        lanes: ahead,
        inner,
        width,
        // CodeWalker's node speeds: slow, normal, fast, faster.
        speed: [7., 13., 19., 27.][(n.flags[3] >> 1 & 3) as usize],
        density: n.flags[5] & 15,
        big: n.flags[0] & 32 == 0,
    })
}

/// The links leaving a node that can be driven.
fn leaving(areas: &Areas, n: Node) -> impl Iterator<Item = Link> + '_ {
    let count = node(areas, n).map_or(0, |(_, n)| n.link_count);
    (0..count).filter_map(move |i| link(areas, (n.0, n.1, i)))
}

/// Whether ways cross at a node, so that vehicles there take turns.
fn crossing(areas: &Areas, n: Node) -> bool {
    let Some((d, at)) = node(areas, n) else { return false };
    let roads = d.links_of(at).iter().filter(|l| {
        l.flags[2] & 2 == 0
            && l.flags[2] >> 2 != 0
            && node(areas, (l.area, l.node)).is_some_and(|(_, m)| drivable(m))
    });
    roads.count() > 2
}

impl Link {
    fn from(&self) -> Node {
        (self.key.0, self.key.1)
    }

    fn side(&self, lane: u8) -> f32 {
        self.inner + self.width * (lane as f32 + 0.5)
    }

    /// A point of a lane, at the height between the nodes.
    fn at(&self, lane: u8, s: f32) -> Vec3 {
        let mut p = self.a + self.dir * s + self.right * self.side(lane);
        p.z = self.a.z + (self.b.z - self.a.z) * (s / self.len).clamp(0., 1.);
        p
    }

    /// The turn into another link, left positive.
    fn turn(&self, o: &Link) -> f32 {
        let (a, b) = (self.dir, o.dir);
        (a.x * b.y - a.y * b.x).atan2(a.dot(b))
    }
}

/// The ground along a link's lanes: a height and how it falls to the right, every few metres.
struct Ground {
    step: f32,
    per_lane: usize,
    samples: Vec<[f32; 2]>,
}

impl Ground {
    fn at(&self, lane: u8, s: f32) -> [f32; 2] {
        let last = self.per_lane - 1;
        let x = (s / self.step).clamp(0., last as f32);
        let i = (x as usize).min(last.saturating_sub(1));
        let row = &self.samples[lane as usize * self.per_lane..][..self.per_lane];
        let (p, q, t) = (row[i], row[(i + 1).min(last)], x - i as f32);
        [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t]
    }

    /// Measures a link's lanes with `hit`, which finds the ground under a point.
    fn measure(l: &Link, mut hit: impl FnMut(Vec3) -> Option<(f32, Vec3)>) -> Self {
        let per_lane = (l.len / STEP).ceil() as usize + 1;
        let step = l.len / (per_lane - 1) as f32;
        let mut samples = Vec::with_capacity(per_lane * l.lanes as usize);
        for lane in 0..l.lanes {
            // Where nothing is found, as far off the nodes' line as the sample before.
            let mut off = 0.;
            for i in 0..per_lane {
                let p = l.at(lane, i as f32 * step);
                samples.push(match hit(p).filter(|(_, n)| n.z > 0.5) {
                    Some((z, n)) => {
                        off = z - p.z;
                        [z, -n.dot(l.right) / n.z]
                    }
                    None => [p.z + off, 0.],
                });
            }
        }
        Self { step, per_lane, samples }
    }
}

enum Ask {
    Shape(usize),
    Ground(Link, Arc<Vec<BoundsItem>>),
}
enum Told {
    Shape(usize, Option<Shape>),
    Ground(LinkKey, Arc<Ground>),
}

/// Reads vehicles and measures roads until the traffic is dropped.
fn work(assets: Assets, asks: Receiver<Ask>, tell: Sender<Told>) {
    let mut ground = crate::collision::Ground::default();
    for a in asks {
        let told = match a {
            Ask::Shape(k) => Told::Shape(k, model::shape(&assets, k)),
            Ask::Ground(l, bounds) => {
                let pad = l.inner.abs() + l.width * (l.lanes as f32 + 1.);
                let (lo, hi) = (l.a.min(l.b), l.a.max(l.b));
                let near: Vec<BoundsItem> = bounds
                    .iter()
                    .filter(|b| {
                        b.min[0] <= hi.x + pad
                            && b.max[0] >= lo.x - pad
                            && b.min[1] <= hi.y + pad
                            && b.max[1] >= lo.y - pad
                            && b.min[2] <= hi.z + LOOK
                            && b.max[2] >= lo.z - LOOK
                    })
                    .cloned()
                    .collect();
                let g = Ground::measure(&l, |p| {
                    let o = Vec3::new(p.x, p.y, p.z + LOOK);
                    let down = Vec3::new(0., 0., -1.);
                    let none = |_| Vec3::ZERO;
                    let (t, n) = ground.ray(&assets.fs, &near, &none, o, down, LOOK * 2.)?;
                    Some((o.z - t, n))
                });
                Told::Ground(l.key, Arc::new(g))
            }
        };
        if tell.send(told).is_err() {
            return;
        }
    }
}

/// The bend from one lane into the next: it begins `r` metres before the node and ends as far
/// after it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Bend {
    p: [Vec3; 3],
    r: f32,
    /// Its length, and the speed it is taken at.
    len: f32,
    speed: f32,
}

/// How far from the node the bend between two lanes must begin for the lanes' lines to meet.
fn reach(a: &Link, la: u8, b: &Link, lb: u8) -> f32 {
    let turn = a.turn(b);
    if turn.abs() > 2.4 {
        return 3.;
    }
    let half = (turn.abs() * 0.5).min(1.4).tan();
    // To the right the lanes meet before the node, by as far as they lie beside it.
    let inside = if turn < 0. { a.side(la).max(b.side(lb)) } else { -a.side(la).min(b.side(lb)) };
    let shift = (a.side(la) - b.side(lb)).abs();
    (inside.max(0.) * half + 2. + turn.abs() * 3.).max(if turn.abs() < 0.5 {
        shift * 2.5
    } else {
        0.
    })
}

impl Bend {
    fn new(a: &Link, la: u8, b: &Link, lb: u8) -> Self {
        let r = reach(a, la, b, lb).min(a.len * 0.49).min(b.len * 0.49);
        let (p, q) = (a.at(la, a.len - r), b.at(lb, r));
        let cross = a.dir.x * b.dir.y - a.dir.y * b.dir.x;
        let d = q - p;
        let mut mid = (p + q) * 0.5;
        if a.dir.dot(b.dir) < -0.7 {
            // Turning round at the end of a road.
            mid = mid + a.dir * (r + 4.);
        } else if cross.abs() > 0.1 {
            // Where the lanes' lines cross, when that is ahead of one and behind the other.
            let t = (d.x * b.dir.y - d.y * b.dir.x) / cross;
            let u = (d.x * a.dir.y - d.y * a.dir.x) / cross;
            if t > 0. && u < 0. {
                mid = Vec3::new(p.x + a.dir.x * t, p.y + a.dir.y * t, mid.z);
            }
        }
        let mut s = Self { p: [p, mid, q], r, len: 0., speed: f32::MAX };
        let mut last = p;
        for i in 1..=8 {
            let x = s.at(i as f32 / 8.);
            s.len += Vec3::new(x.x - last.x, x.y - last.y, 0.).length();
            last = x;
        }
        s.len = s.len.max(0.1);
        let turn = a.turn(b).abs();
        if turn > 0.1 {
            s.speed = (CORNERING * s.len / turn).sqrt().max(3.);
        }
        s
    }

    fn at(&self, t: f32) -> Vec3 {
        let u = 1. - t;
        self.p[0] * (u * u) + self.p[1] * (2. * u * t) + self.p[2] * (t * t)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Way {
    link: Link,
    lane: u8,
}

struct Car {
    /// Its own number, for the items drawn of it.
    id: u32,
    kind: usize,
    paint: u8,
    /// How fast this driver goes, as a share of the road's speed.
    hurry: f32,
    way: Way,
    /// The way it came, and where it goes next, with the bends between.
    came: Option<(Way, Bend)>,
    next: Option<(Way, Bend)>,
    /// Metres of its front axle along the link.
    s: f32,
    v: f32,
    /// The node it has its turn at.
    turn: Option<Node>,
    /// Seconds it has stood.
    stood: f32,
    /// The axles on the ground.
    front: Vec3,
    rear: Vec3,
    slope: f32,
    steer: f32,
    /// How far its wheels have rolled.
    rolled: f32,
    fresh: bool,
    braking: bool,
    at: Mat4,
    was: Mat4,
}

/// A vehicle that moved since the last frame, for what follows the picture's motion. Positions
/// are from the camera.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mover {
    /// Takes a point into its box, which is -1 to 1 on each axis.
    pub inside: [[f32; 4]; 3],
    /// Takes a point of it to where that was the frame before.
    pub before: [[f32; 4]; 3],
}

/// A lamp that lights the road ahead of a vehicle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lamp {
    pub position: Vec3,
    pub direction: Vec3,
}

/// The frame as the traffic sees it.
pub struct View<'a> {
    pub camera: Vec3,
    pub frustum: &'a Frustum,
    /// Seconds since the last frame; 0 holds everything still.
    pub dt: f32,
    pub hour: f32,
    /// A share of the usual traffic.
    pub density: f32,
    pub areas: &'a Areas,
    /// The collision files' boxes, once they are read.
    pub bounds: Option<&'a Arc<Vec<BoundsItem>>>,
}

/// A piece of road a light runs along at night.
struct Run {
    a: Vec3,
    b: Vec3,
    dir: Vec3,
    len: f32,
    speed: f32,
    /// Its start along its whole chain, so lights pass from one piece to the next.
    from: f32,
}

/// What is kept of a path file.
struct Area {
    /// The file itself: another in its place means it was edited.
    of: Arc<NodeDictionary>,
    links: Vec<Link>,
    runs: Vec<Run>,
}

pub struct Traffic {
    asks: Sender<Ask>,
    told: Receiver<Told>,
    shapes: Vec<Option<Shape>>,
    /// Kinds that can be driven, each as often as its weight.
    choice: Vec<usize>,
    ground: HashMap<LinkKey, Option<Arc<Ground>>>,
    /// How many collision files there were when the ground was measured.
    bounds: usize,
    areas: HashMap<u16, Area>,
    /// Lanes to start on around the camera, and their length in all.
    starts: Vec<Link>,
    lanes: f32,
    looked: Option<Vec3>,
    look_in: f32,
    cars: Vec<Car>,
    made: u32,
    seed: u64,
    clock: f64,
}

fn mix(mut x: u64) -> u64 {
    x = (x ^ x >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ x >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ x >> 31
}

/// A share of 1 that is a node's own.
fn share(n: Node, salt: u64) -> f32 {
    (mix((n.0 as u64) << 16 | n.1 as u64 | salt << 32) >> 40) as f32 / (1u64 << 24) as f32
}

impl Traffic {
    pub fn new(assets: &Assets) -> Self {
        let (asks, rx) = channel();
        let (tell, told) = channel();
        let a = assets.clone();
        let worker = std::thread::Builder::new().name("traffic".into());
        if let Err(e) = worker.spawn(move || work(a, rx, tell)) {
            log::warn!("traffic: no thread: {e}");
        }
        for k in (0..KINDS.len()).filter(|&k| model::exists(assets, k)) {
            let _ = asks.send(Ask::Shape(k));
        }
        Self::with(asks, told)
    }

    fn with(asks: Sender<Ask>, told: Receiver<Told>) -> Self {
        Self {
            asks,
            told,
            shapes: vec![None; KINDS.len()],
            choice: Vec::new(),
            ground: HashMap::default(),
            bounds: 0,
            areas: HashMap::default(),
            starts: Vec::new(),
            lanes: 0.,
            looked: None,
            look_in: 0.,
            cars: Vec::new(),
            made: 0,
            seed: 0x9E37_79B9_7F4A_7C15,
            clock: 0.,
        }
    }

    pub fn count(&self) -> usize {
        self.cars.len()
    }

    /// A mark of where everything stands, for a picture that only holds while nothing moves.
    pub fn stands(&self) -> u32 {
        let of = |c: &Car| c.id.wrapping_mul(0x9E37_79B9) ^ c.s.to_bits();
        self.cars.iter().fold(self.cars.len() as u32, |a, c| a.wrapping_add(of(c)))
    }

    fn rnd(&mut self) -> f32 {
        self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        (mix(self.seed) >> 40) as f32 / (1u64 << 24) as f32
    }

    /// Moves everything on by the frame's time.
    pub fn update(&mut self, v: &View) {
        while let Ok(t) = self.told.try_recv() {
            match t {
                Told::Shape(k, Some(s)) => {
                    self.shapes[k] = Some(s);
                    self.choice.extend(std::iter::repeat_n(k, KINDS[k].weight as usize));
                }
                Told::Shape(k, None) => {
                    log::info!("traffic: {} cannot be driven", KINDS[k].name);
                }
                Told::Ground(k, g) => {
                    self.ground.insert(k, Some(g));
                }
            }
        }
        let dt = v.dt.clamp(0., 0.1);
        self.clock += dt as f64;
        self.read_areas(v);
        self.look_around(v, dt);
        for c in &mut self.cars {
            c.was = c.at;
        }
        self.cars.retain(|c| {
            let d = (c.front - v.camera).length();
            let stuck = c.stood > if v.frustum.sphere(c.front, 5.) { 90. } else { 30. };
            d < RANGE + MARGIN && !stuck
        });
        if dt > 0. {
            self.drive(v, dt);
        }
        self.start(v);
    }

    /// Keeps each loaded path file's links and night runs, and drops what an edit changed.
    fn read_areas(&mut self, v: &View) {
        let held = self.areas.len();
        self.areas.retain(|a, _| matches!(v.areas.get(a), Some(Some(_))));
        let mut changed = Vec::new();
        for (&a, d) in v.areas {
            let Some(d) = d else { continue };
            let old = self.areas.get(&a).map(|x| Arc::ptr_eq(&x.of, d));
            if old == Some(true) {
                continue;
            }
            changed.push(a);
            if old == Some(false) {
                self.ground.retain(|k, _| k.0 != a);
                let here = |l: &Link| l.key.0 == a || l.to.0 == a;
                self.cars.retain(|c| {
                    !here(&c.way.link) && !c.next.as_ref().is_some_and(|(w, _)| here(&w.link))
                });
            }
        }
        if changed.is_empty() && self.areas.len() == held {
            return;
        }
        self.looked = None;
        // Links cross into the areas around, so those are read again with it.
        let mut stale: Vec<u16> = changed.iter().flat_map(|&a| neighbours(a, 1)).collect();
        stale.sort_unstable();
        stale.dedup();
        // Many come in at once when the camera lands somewhere new.
        use rayon::prelude::*;
        let read = stale.par_iter().filter_map(|&a| {
            let d = v.areas.get(&a)?.as_ref()?;
            let links: Vec<Link> = (0..d.nodes.len().min(1 << 16))
                .flat_map(|i| leaving(v.areas, (a, i as u16)))
                .collect();
            let runs = runs(&links);
            Some((a, Area { of: d.clone(), links, runs }))
        });
        let read: Vec<(u16, Area)> = read.collect();
        self.areas.extend(read);
    }

    /// Finds the roads around the camera and has their ground measured.
    fn look_around(&mut self, v: &View, dt: f32) {
        let Some(bounds) = v.bounds else { return };
        if bounds.len() != self.bounds {
            self.bounds = bounds.len();
            self.ground.clear();
            self.looked = None;
        }
        self.look_in -= dt;
        let moved = self.looked.is_none_or(|p| (p - v.camera).length() > 30.);
        if !moved && self.look_in > 0. {
            return;
        }
        self.looked = Some(v.camera);
        self.look_in = 2.;
        if self.ground.len() > 8000 {
            self.ground.clear();
        }
        let far = |l: &Link| (l.at(0, l.len * 0.5) - v.camera).length();
        self.starts.clear();
        if let Some(c) = path_area(v.camera.x, v.camera.y) {
            for a in neighbours(c, 1) {
                let Some(a) = self.areas.get(&a) else { continue };
                self.starts.extend(a.links.iter().filter(|l| far(l) < RANGE));
            }
        }
        self.starts.sort_unstable_by(|a, b| far(a).total_cmp(&far(b)));
        self.lanes = self.starts.iter().map(|l| l.len * l.lanes as f32).sum();
        // A few at a time, so that the nearest to where the camera goes next come first.
        let waiting = self.ground.values().filter(|g| g.is_none()).count();
        let mut room = 256usize.saturating_sub(waiting);
        for l in &self.starts {
            if room == 0 {
                self.look_in = 0.25;
                break;
            }
            if let std::collections::hash_map::Entry::Vacant(e) = self.ground.entry(l.key) {
                e.insert(None);
                let _ = self.asks.send(Ask::Ground(*l, bounds.clone()));
                room -= 1;
            }
        }
    }

    /// The ground at a place along a lane, between the nodes until it is measured.
    fn height(&self, w: &Way, s: f32) -> [f32; 2] {
        let s = s.clamp(0., w.link.len);
        match self.ground.get(&w.link.key) {
            Some(Some(g)) if g.samples.len() >= (w.lane as usize + 1) * g.per_lane => {
                g.at(w.lane, s)
            }
            _ => [w.link.at(w.lane, s).z, 0.],
        }
    }

    /// Where a vehicle's path is at `s` along its link, on the ground.
    fn on_path(&self, c: &Car, s: f32) -> (Vec3, f32) {
        let len = c.way.link.len;
        // Into the bend from `a` to `b`, `d` metres past the node between them.
        let bend = |a: &Way, b: &Way, k: &Bend, d: f32| {
            let t = (0.5 + d / (2. * k.r)).clamp(0., 1.);
            let (x, y) = (self.height(a, a.link.len + d), self.height(b, d));
            let mut p = k.at(t);
            p.z = x[0] + (y[0] - x[0]) * t;
            (p, x[1] + (y[1] - x[1]) * t)
        };
        if let Some((w, k)) = c.came.as_ref().filter(|(_, k)| s < k.r) {
            return bend(w, &c.way, k, s);
        }
        if let Some((w, k)) = c.next.as_ref().filter(|(_, k)| s > len - k.r) {
            return bend(&c.way, w, k, s - len);
        }
        let h = self.height(&c.way, s);
        let mut p = c.way.link.at(c.way.lane, s);
        p.z = h[0];
        (p, h[1])
    }

    /// Picks the way on from the end of a link.
    fn onward(&mut self, areas: &Areas, w: &Way, big: bool) -> Option<(Way, Bend)> {
        let from = w.link;
        let mut ways: Vec<(f32, Way)> = Vec::new();
        for l in leaving(areas, from.to) {
            let turn = from.turn(&l);
            let back = l.to == from.from();
            // Turns are made from the lane beside them, into the lane beside them.
            let lane = if turn > 0.6 {
                0
            } else if turn < -0.6 {
                l.lanes - 1
            } else {
                w.lane.min(l.lanes - 1)
            };
            let fits = reach(&from, w.lane, &l, lane) <= from.len.min(l.len) * 0.49 + 1.;
            let beside = from.lanes == 1
                || turn.abs() < 0.6
                || if turn > 0. { w.lane == 0 } else { w.lane == from.lanes - 1 };
            let weight = if back || turn.abs() > 2.4 {
                1e-6
            } else {
                (if turn.abs() < 0.45 { 4. } else { 1. })
                    * if fits { 1. } else { 0.01 }
                    * if beside { 1. } else { 0.02 }
                    * if big && !l.big { 0.001 } else { 1. }
            };
            ways.push((weight, Way { link: l, lane }));
        }
        let all: f32 = ways.iter().map(|w| w.0).sum();
        let mut at = self.rnd() * all;
        let (_, to) = ways.iter().copied().find(|x| {
            at -= x.0;
            at <= 0.
        })?;
        Some((to, Bend::new(&from, w.lane, &to.link, to.lane)))
    }

    /// Moves every vehicle.
    fn drive(&mut self, v: &View, dt: f32) {
        // Vehicles by lane, and those with their turn at a node.
        let mut lanes: HashMap<(LinkKey, u8), Vec<(f32, usize)>> = HashMap::default();
        let mut turns: HashMap<Node, Vec<usize>> = HashMap::default();
        let mut waits: HashMap<Node, (f32, LinkKey)> = HashMap::default();
        for (i, c) in self.cars.iter().enumerate() {
            lanes.entry((c.way.link.key, c.way.lane)).or_default().push((c.s, i));
            match c.turn {
                Some(n) => turns.entry(n).or_default().push(i),
                None if c.stood > 0. => {
                    let w = waits.entry(c.way.link.to).or_insert((0., c.way.link.key));
                    if c.stood > w.0 {
                        *w = (c.stood, c.way.link.key);
                    }
                }
                None => {}
            }
        }
        for l in lanes.values_mut() {
            l.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        }
        let size: Vec<[f32; 3]> = self
            .cars
            .iter()
            .map(|c| {
                // Ahead of and behind the front axle.
                let s = self.shapes[c.kind].as_ref().expect("driven only with a shape");
                [s.max.y - s.axles[0], s.axles[0] - s.min.y, s.axles[0] - s.axles[1]]
            })
            .collect();
        let mut gone = Vec::new();
        for i in 0..self.cars.len() {
            let c = &self.cars[i];
            let (way, s, speed) = (c.way, c.s, c.v);
            let len = way.link.len;
            let mut top = way.link.speed * c.hurry;
            if let Some((_, k)) = c.came.as_ref().filter(|(_, k)| s < k.r) {
                top = top.min(k.speed);
            }
            // The nearest thing to stop for: metres to it, and its speed.
            let mut ahead: Option<(f32, f32)> = None;
            let mut see = |gap: f32, v: f32| {
                if ahead.is_none_or(|a| gap < a.0) {
                    ahead = Some((gap, v));
                }
            };
            let after = |key: (LinkKey, u8), past: Option<(f32, usize)>| {
                let l = lanes.get(&key)?;
                let at = past.map_or(0, |p| {
                    l.partition_point(|x| x.0.total_cmp(&p.0).then(x.1.cmp(&p.1)).is_le())
                });
                l.get(at).filter(|x| x.1 != i).copied()
            };
            let mut turn = c.turn;
            if let Some((_, j)) = after((way.link.key, way.lane), Some((s, i))) {
                see(self.cars[j].s - s - size[j][1] - size[i][0], self.cars[j].v);
            } else if let Some((w, k)) = &c.next {
                if let Some((x, j)) = after((w.link.key, w.lane), None) {
                    see(len - s + x - size[j][1] - size[i][0], self.cars[j].v);
                }
                top = top
                    .min((k.speed * k.speed + 2. * BRAKE * 0.7 * (len - k.r - s).max(0.)).sqrt());
            }
            if let Some((w, k)) = &c.next {
                let n = way.link.to;
                let stop = len - k.r - s - size[i][0] - 1.;
                let near = stop < speed * speed / (2. * BRAKE) + 8.;
                if near && turn != Some(n) {
                    let mine = turns.entry(n).or_default();
                    let straight = |a: &Link, b: &Link| a.turn(b).abs() < 0.5;
                    let clear = mine.iter().all(|&j| {
                        let o = &self.cars[j];
                        // Those already through it came by `came`; the rest still come.
                        let (from, to) = match (&o.came, &o.next) {
                            (Some((w, _)), _) if w.link.to == n => (w.link, o.way.link),
                            (_, Some((t, _))) => (o.way.link, t.link),
                            _ => return true,
                        };
                        from.key == way.link.key
                            || (from.dir.dot(way.link.dir) < -0.8
                                && straight(&from, &to)
                                && straight(&way.link, &w.link))
                    });
                    // Nobody is kept waiting by a stream from one side.
                    let fair = waits.get(&n).is_none_or(|w| w.0 < 5. || w.1 == way.link.key);
                    if !crossing(v.areas, n) || (clear && fair) {
                        mine.push(i);
                        turn = Some(n);
                    } else {
                        see(stop.max(0.), 0.);
                    }
                }
            } else {
                see((len - s - size[i][0]).max(0.), 0.);
            }
            // The intelligent driver model.
            let free = (speed / top.max(0.5)).powi(4);
            let close = ahead.map_or(0., |(gap, v)| {
                let want = GAP
                    + (speed * HEADWAY + speed * (speed - v) / (2. * (ACCEL * BRAKE).sqrt()))
                        .max(0.);
                (want / gap.max(0.1)).powi(2)
            });
            let a = (ACCEL * (1. - free - close)).max(-9.);
            let v1 = (speed + a * dt).max(0.);
            let inside = |k: &Bend| 2. * k.r / k.len;
            let pace = match (&c.came, &c.next) {
                (Some((_, k)), _) if s < k.r => inside(k),
                (_, Some((_, k))) if s > len - k.r => inside(k),
                _ => 1.,
            };
            let c = &mut self.cars[i];
            c.braking = a < -0.6 || v1 < 0.2;
            c.v = v1;
            c.stood = if v1 < 0.2 { c.stood + dt } else { 0. };
            c.turn = turn;
            c.s += v1 * dt * pace;
            // Clear of the node behind, another may go.
            if let Some((w, k)) = &c.came
                && c.turn == Some(w.link.to)
                && c.s > k.r + size[i][2]
            {
                c.turn = None;
            }
            if c.s >= len {
                let Some((w, k)) = c.next.take() else {
                    gone.push(i);
                    continue;
                };
                c.s -= len;
                c.came = Some((way, k));
                c.way = w;
                let big = KINDS[c.kind].big;
                let next = self.onward(v.areas, &w, big);
                self.cars[i].next = next;
            }
            self.place(i, v1 * dt, dt);
        }
        for i in gone.into_iter().rev() {
            self.cars.swap_remove(i);
        }
    }

    /// Puts a vehicle where its path now is: the front axle on it, the rear one dragged along.
    fn place(&mut self, i: usize, rolled: f32, dt: f32) {
        let c = &self.cars[i];
        let shape = self.shapes[c.kind].as_ref().expect("driven only with a shape");
        let base = shape.axles[0] - shape.axles[1];
        let (p, slope) = self.on_path(c, c.s);
        let behind = {
            let s = c.s - base;
            match &c.came {
                Some((w, _)) if s < 0. => self.height(w, w.link.len + s)[0],
                _ => self.height(&c.way, s)[0],
            }
        };
        // The springs take the steps out of the measured ground.
        let ease = if c.fresh { 1. } else { 1. - (-dt * 14.).exp() };
        let old = if c.fresh { p - c.way.link.dir * base } else { c.rear };
        let z = |was: f32, now: f32| was + (now - was) * ease;
        let front = Vec3::new(p.x, p.y, z(c.front.z, p.z));
        let drag = Vec3::new(front.x - old.x, front.y - old.y, 0.);
        let heading = if drag.length() > 0.01 { drag.normalize() } else { c.way.link.dir };
        let mut rear = front - heading * base;
        rear.z = z(c.rear.z, behind);
        let slope = z(c.slope, slope.clamp(-0.3, 0.3));
        let f = (front - rear).normalize();
        let side = Vec3::new(heading.y, -heading.x, slope);
        let r = (side - f * side.dot(f)).normalize();
        let u = r.cross(f);
        let o = front - f * shape.axles[0] + u * shape.ride;
        let at = Mat4([
            [r.x, f.x, u.x, o.x],
            [r.y, f.y, u.y, o.y],
            [r.z, f.z, u.z, o.z],
            [0., 0., 0., 1.],
        ]);
        // The front wheels point where the path goes from here.
        let ahead = self.on_path(c, (c.s + 1.).min(c.way.link.len)).0 - p;
        let to = if Vec3::new(ahead.x, ahead.y, 0.).length() > 0.2 { ahead } else { heading };
        let steer =
            (heading.x * to.y - heading.y * to.x).atan2(heading.x * to.x + heading.y * to.y);
        let steer = z(c.steer, steer.clamp(-0.6, 0.6));
        let c = &mut self.cars[i];
        (c.front, c.rear, c.slope, c.steer, c.at) = (front, rear, slope, steer, at);
        c.rolled += rolled;
        if c.fresh {
            (c.fresh, c.was) = (false, at);
        }
    }

    /// Brings vehicles in until there are as many as there should be: out of sight or far off,
    /// but anywhere when the camera has just come.
    fn start(&mut self, v: &View) {
        if self.choice.is_empty() || self.starts.is_empty() {
            return;
        }
        let hour = HOURS[(v.hour as i32).rem_euclid(24) as usize];
        let most = MOST.min(self.lanes / LANE_EACH) * v.density * hour;
        let want = (most.round() as usize).min(CAP);
        let new = self.cars.len() * 3 < want;
        if v.dt <= 0. && !new {
            return;
        }
        let tries = if new { 48 } else { 4 };
        for _ in 0..tries {
            if self.cars.len() >= want {
                break;
            }
            let pick = (self.rnd() * self.starts.len() as f32) as usize;
            let l = self.starts[pick.min(self.starts.len() - 1)];
            // Longer and busier roads first.
            let busy = (0.25 + l.density as f32 / 15.).min(1.);
            if self.rnd() * 60. > l.len || self.rnd() > busy {
                continue;
            }
            if !matches!(self.ground.get(&l.key), Some(Some(_))) {
                continue;
            }
            let lane = (self.rnd() * l.lanes as f32) as u8 % l.lanes;
            let way = Way { link: l, lane };
            let s = self.rnd() * l.len;
            let p = l.at(lane, s);
            let d = (p - v.camera).length();
            if d > RANGE || (!new && d < RANGE * 0.7 && v.frustum.sphere(p, 6.)) {
                continue;
            }
            if self.cars.iter().any(|c| (c.front - p).length() < 14.) {
                continue;
            }
            let pick = (self.rnd() * self.choice.len() as f32) as usize;
            let kind = self.choice[pick.min(self.choice.len() - 1)];
            if KINDS[kind].big && !l.big {
                continue;
            }
            let Some(next) = self.onward(v.areas, &way, KINDS[kind].big) else { continue };
            let plain = (PAINTS.len() - 1) as f32;
            let paint = KINDS[kind].paint.unwrap_or((self.rnd() * plain) as u8);
            let hurry = 0.82 + self.rnd() * 0.3;
            self.made = self.made.wrapping_add(1) % (1 << 24);
            self.cars.push(Car {
                id: self.made,
                kind,
                paint,
                hurry,
                way,
                came: None,
                next: Some(next),
                s: s.min(l.len - next.1.r),
                v: l.speed * 0.7,
                turn: None,
                stood: 0.,
                front: p,
                rear: p,
                slope: 0.,
                steer: 0.,
                rolled: 0.,
                fresh: true,
                braking: false,
                at: Mat4::IDENTITY,
                was: Mat4::IDENTITY,
            });
            self.place(self.cars.len() - 1, 0., 0.);
        }
    }

    /// Adds the vehicles in view to the frame's items, as entities nothing else names.
    pub fn items(&self, camera: Vec3, frustum: &Frustum, out: &mut Vec<DrawItem>) {
        for c in &self.cars {
            let Some(shape) = &self.shapes[c.kind] else { continue };
            let middle = c.at.transform_point((shape.min + shape.max) * 0.5);
            let radius = (shape.max - shape.min).length() * 0.5;
            if !frustum.sphere(middle, radius) {
                continue;
            }
            let distance = (middle - camera).length();
            let mut add = |part: u32, transform: Mat4, radius: f32, n: u32| {
                out.push(DrawItem {
                    archetype: id(c.kind, part),
                    transform,
                    distance,
                    radius,
                    entity: EntityRef { ymap: u32::MAX, index: 1 << 30 | c.id << 4 | n },
                    parent: None,
                    tint: c.paint,
                    lights: [0; 4],
                    interior: false,
                    casts_shadow: true,
                });
            };
            add(BODY, c.at, radius, 0);
            for (k, w) in shape.wheels.iter().enumerate().take(15) {
                let mut t = c.at.mul(&Mat4::translation(w.at.x, w.at.y, w.at.z));
                if w.front {
                    t = t.mul(&Mat4::rotation_z(c.steer));
                }
                let angle = (c.rolled / w.radius.max(0.1)).rem_euclid(std::f32::consts::TAU);
                t = t.mul(&Mat4::rotation_x(-angle));
                if w.right {
                    t = t.mul(&Mat4::rotation_y(std::f32::consts::PI));
                }
                add(if w.front { FRONT } else { REAR }, t, w.radius, k as u32 + 1);
            }
        }
    }

    /// The vehicles in view within `range` that moved, nearest first, at most `most`.
    pub fn movers(&self, camera: Vec3, frustum: &Frustum, range: f32, most: usize) -> Vec<Mover> {
        let mut near: Vec<(f32, &Car)> = self
            .cars
            .iter()
            .filter(|c| c.at != c.was)
            .map(|c| ((c.front - camera).length(), c))
            .filter(|(d, c)| *d < range && frustum.sphere(c.front, 8.))
            .collect();
        near.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        near.truncate(most);
        near.iter()
            .filter_map(|(_, c)| {
                let s = self.shapes[c.kind].as_ref()?;
                // Down to the wheels' feet, a little over the ground.
                let foot = Vec3::new(s.min.x, s.min.y, s.min.z.min(0.03 - s.ride));
                Some(mover(&c.at, &c.was, foot, s.max, camera))
            })
            .collect()
    }

    /// Whether any vehicle within `range` of `p` is moving.
    pub fn moves_near(&self, p: Vec3, range: f32) -> bool {
        self.cars.iter().any(|c| c.at != c.was && (c.front - p).length() < range)
    }

    /// The beams of vehicles within `range`, one for each pair of lamps.
    pub fn lamps(&self, camera: Vec3, range: f32) -> impl Iterator<Item = Lamp> + '_ {
        self.cars.iter().filter_map(move |c| {
            let s = self.shapes[c.kind].as_ref()?;
            if (c.front - camera).length() > range {
                return None;
            }
            // Ahead of the bumper, so the vehicle does not stand in its own light.
            let mut p = (s.heads[0] + s.heads[1]) * 0.5;
            p.y = s.max.y + 0.15;
            Some(Lamp {
                position: c.at.transform_point(p),
                direction: c.at.transform_dir(Vec3::new(0., 1., -0.1)).normalize(),
            })
        })
    }

    /// The glow of lamps seen from ahead or behind, and the lights of the traffic far off.
    pub fn glows(&self, camera: Vec3, density: f32, hour: f32, out: &mut Vec<LineVertex>) {
        const HEAD: u32 = rgba(255, 238, 205, 36);
        const TAIL: u32 = rgba(190, 16, 8, 24);
        const STOP: u32 = rgba(255, 22, 10, 36);
        for c in &self.cars {
            let Some(s) = &self.shapes[c.kind] else { continue };
            let to = camera - c.front;
            let ahead = c.at.transform_dir(Vec3::new(0., 1., 0.)).dot(to) > 0.;
            let (at, out_by, colour) = match (ahead, c.braking) {
                (true, _) => (&s.heads, 0.12, HEAD),
                (false, true) => (&s.tails, -0.12, STOP),
                (false, false) => (&s.tails, -0.12, TAIL),
            };
            out.extend(at.iter().map(|p| LineVertex {
                position: c.at.transform_point(Vec3::new(p.x, p.y + out_by, p.z)).to_array(),
                colour,
            }));
        }
        let hour = HOURS[(hour as i32).rem_euclid(24) as usize];
        let every = 85. / (density * hour).clamp(0.05, 4.);
        use rayon::prelude::*;
        let clock = self.clock;
        let areas: Vec<&Area> = self.areas.values().collect();
        out.par_extend(areas.par_iter().flat_map_iter(|a| {
            a.runs.iter().flat_map(move |r| {
                // The first light past the run's start, by how far all have come.
                let first =
                    (clock * r.speed as f64 - r.from as f64).rem_euclid(every as f64) as f32;
                let count = ((r.len - first) / every).ceil().max(0.) as u32;
                (0..count).filter_map(move |k| {
                    let t = (first + k as f32 * every) / r.len;
                    let p = r.a + (r.b - r.a) * t;
                    let to = camera - p;
                    let d = to.length();
                    if d < RANGE {
                        return None;
                    }
                    let fade = ((d - RANGE) / 60.).min(1.);
                    let q = |v: f32| (v * fade) as u8;
                    let colour = if r.dir.dot(to) > 0. {
                        rgba(q(255.), q(238.), q(205.), 76)
                    } else {
                        rgba(q(200.), q(18.), q(9.), 60)
                    };
                    Some(LineVertex { position: p.to_array(), colour })
                })
            })
        }));
    }
}

/// The areas within `r` cells of one.
pub fn neighbours(area: u16, r: i32) -> impl Iterator<Item = u16> {
    let (x, y) = ((area % 32) as i32, (area / 32) as i32);
    (-r..=r)
        .flat_map(move |dy| (-r..=r).map(move |dx| (x + dx, y + dy)))
        .filter(|(x, y)| (0..32).contains(x) && (0..32).contains(y))
        .map(|(x, y)| (y * 32 + x) as u16)
}

/// A vehicle's motion from its transforms now and the frame before.
fn mover(at: &Mat4, was: &Mat4, min: Vec3, max: Vec3, camera: Vec3) -> Mover {
    let from = |m: &Mat4| {
        let mut m = *m;
        m.0[0][3] -= camera.x;
        m.0[1][3] -= camera.y;
        m.0[2][3] -= camera.z;
        m
    };
    let back = from(at).inverse_affine();
    let before = from(was).mul(&back).0;
    // The ground under the wheels stays out, and what sticks out of the sides stays in.
    let (min, max) = (min + Vec3::new(-0.15, -0.05, 0.), max + Vec3::new(0.15, 0.05, 0.05));
    let (c, h) = (((min + max) * 0.5).to_array(), ((max - min) * 0.5).to_array());
    let inside = std::array::from_fn(|k| {
        let mut r = back.0[k];
        r[3] -= c[k];
        r.map(|x| x / h[k])
    });
    Mover { inside, before: [before[0], before[1], before[2]] }
}

/// An area's lanes as chains, each link joined to the one straightest on from it, so that a
/// light leaving one comes in at the start of the next.
fn runs(links: &[Link]) -> Vec<Run> {
    let mut of: HashMap<Node, Vec<usize>> = HashMap::default();
    for (i, l) in links.iter().enumerate() {
        of.entry(l.from()).or_default().push(i);
    }
    let on = |l: &Link| {
        let next = of.get(&l.to)?.iter().filter(|&&i| links[i].to != l.from());
        next.map(|&i| (l.turn(&links[i]).abs(), i))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .filter(|x| x.0 < 1.)
            .map(|x| x.1)
    };
    let mut joined = vec![false; links.len()];
    for l in links {
        if let Some(i) = on(l) {
            joined[i] = true;
        }
    }
    let mut done = vec![false; links.len()];
    let mut out = Vec::new();
    // Chains from their first links, then what is left: rings.
    let firsts = (0..links.len()).filter(|&i| !joined[i]);
    for start in firsts.chain(0..links.len()) {
        let speed = links[start].speed;
        let mut from = share(links[start].from(), links[start].key.2 as u64) * 4000.;
        let mut at = Some(start);
        while let Some(i) = at.filter(|&i| !std::mem::replace(&mut done[i], true)) {
            let l = &links[i];
            for lane in 0..l.lanes {
                let up = Vec3::new(0., 0., 0.7);
                out.push(Run {
                    a: l.at(lane, 0.) + up,
                    b: l.at(lane, l.len) + up,
                    dir: l.dir,
                    len: l.len,
                    speed,
                    from: from + share((lane as u16, 0), 7) * 3000.,
                });
            }
            from += l.len;
            at = on(l);
        }
    }
    out
}

#[cfg(test)]
mod tests;
