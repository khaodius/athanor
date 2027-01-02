use athanor_formats::nodes::PathLink;

use super::*;

const AREA: u16 = 16 * 32 + 16;

/// Path files of two-way roads between points, in the area at the map's middle.
fn roads(points: &[[f32; 3]], ways: &[(usize, usize)], lanes: u8) -> Areas {
    let mut d = NodeDictionary::default();
    for (i, &position) in points.iter().enumerate() {
        let first_link = d.links.len() as u16;
        for &(a, b) in ways {
            let to = if a == i {
                b
            } else if b == i {
                a
            } else {
                continue;
            };
            d.links.push(PathLink {
                area: AREA,
                node: to as u16,
                flags: [0, 0, lanes << 5 | lanes << 2],
                length: 0,
            });
        }
        d.nodes.push(PathNode {
            area: AREA,
            id: i as u16,
            street: 0,
            first_link,
            link_count: (d.links.len() - first_link as usize) as u8,
            position,
            flags: [0, 0, 0, 0, 1 << 1, 15],
        });
    }
    // Speed is read from the fourth byte.
    d.nodes.iter_mut().for_each(|n| n.flags[3] = 1 << 1);
    Areas::from_iter([(AREA, Some(Arc::new(d)))])
}

/// A grid of blocks 80 m wide.
fn town() -> Areas {
    let mut p = Vec::new();
    let mut w = Vec::new();
    for y in 0..4 {
        for x in 0..4 {
            let i = p.len();
            p.push([x as f32 * 80. + 20., y as f32 * 80. + 20., 30. + x as f32 * 2.]);
            if x > 0 {
                w.push((i - 1, i));
            }
            if y > 0 {
                w.push((i - 4, i));
            }
        }
    }
    roads(&p, &w, 2)
}

fn saloon() -> Shape {
    let wheel = |x: f32, y: f32| model::Wheel {
        at: Vec3::new(x, y, -0.2),
        right: x > 0.,
        front: y > 0.,
        radius: 0.35,
    };
    model::from_parts(
        vec![wheel(-0.8, 1.4), wheel(0.8, 1.4), wheel(-0.8, -1.4), wheel(0.8, -1.4)],
        Vec3::new(-1., -2.4, -0.4),
        Vec3::new(1., 2.3, 1.),
        [None; 2],
        [None; 2],
    )
    .unwrap()
}

struct Sim {
    t: Traffic,
    areas: Areas,
    asks: Receiver<Ask>,
    tell: Sender<Told>,
    bounds: Arc<Vec<BoundsItem>>,
}

impl Sim {
    fn new(areas: Areas) -> Self {
        let (a, asks) = channel();
        let (tell, told) = channel();
        tell.send(Told::Shape(0, Some(saloon()))).unwrap();
        Self { t: Traffic::with(a, told), areas, asks, tell, bounds: Arc::default() }
    }

    fn step(&mut self, dt: f32) {
        let frustum = Frustum::from_matrix(&Mat4::orthographic(1., 1., 0.1, 1.));
        self.t.update(&View {
            camera: Vec3::new(140., 140., 60.),
            frustum: &frustum,
            dt,
            hour: 12.,
            density: 1.,
            areas: &self.areas,
            bounds: Some(&self.bounds),
        });
        for a in self.asks.try_iter() {
            if let Ask::Ground(l, _) = a {
                let g = Ground::measure(&l, |p| Some((p.z + 0.5, Vec3::new(0., 0., 1.))));
                self.tell.send(Told::Ground(l.key, Arc::new(g))).unwrap();
            }
        }
    }
}

#[test]
fn lanes_lie_right_of_the_middle() {
    let a = roads(&[[0., 0., 0.], [100., 0., 0.]], &[(0, 1)], 2);
    let l = link(&a, (AREA, 0, 0)).unwrap();
    assert_eq!((l.lanes, l.len, l.speed), (2, 100., 13.));
    // Eastward, the right is south.
    assert!((l.at(0, 50.).y + 2.75).abs() < 1e-4);
    assert!((l.at(1, 50.).y + 8.25).abs() < 1e-4);
}

#[test]
fn one_way_lanes_lie_about_the_middle() {
    let mut a = roads(&[[0., 0., 0.], [100., 0., 0.]], &[(0, 1)], 2);
    let d = Arc::make_mut(a.get_mut(&AREA).unwrap().as_mut().unwrap());
    d.links[0].flags[2] = 2 << 5;
    d.links[1].flags[2] = 2 << 2;
    let l = link(&a, (AREA, 0, 0)).unwrap();
    assert!((l.side(0) + l.side(1)).abs() < 1e-4);
    assert!(link(&a, (AREA, 1, 0)).is_none());
}

#[test]
fn closed_nodes_are_not_driven() {
    for (byte, v) in [(0, 8), (1, 10 << 3), (2, 32), (2, 128)] {
        let mut a = roads(&[[0., 0., 0.], [100., 0., 0.]], &[(0, 1)], 1);
        let d = Arc::make_mut(a.get_mut(&AREA).unwrap().as_mut().unwrap());
        d.nodes[1].flags[byte] = v;
        assert!(link(&a, (AREA, 0, 0)).is_none());
    }
}

#[test]
fn bends_join_the_lanes() {
    let points = [[0., 0., 0.], [100., 0., 0.], [100., 100., 0.], [100., -100., 0.]];
    let a = roads(&points, &[(0, 1), (1, 2), (1, 3)], 1);
    let from = link(&a, (AREA, 0, 0)).unwrap();
    for to in leaving(&a, (AREA, 1)).filter(|l| l.to != from.from()) {
        let k = Bend::new(&from, 0, &to, 0);
        assert!((k.at(0.) - from.at(0, from.len - k.r)).length() < 1e-3);
        assert!((k.at(1.) - to.at(0, k.r)).length() < 1e-3);
        // It leaves along the one and comes in along the other.
        let out = (k.at(0.01) - k.at(0.)).normalize();
        let into = (k.at(1.) - k.at(0.99)).normalize();
        assert!(out.dot(from.dir) > 0.99, "{out:?}");
        assert!(into.dot(to.dir) > 0.99, "{into:?}");
        assert!(k.speed < 10.);
    }
}

#[test]
fn traffic_fills_the_roads_and_keeps_apart() {
    let mut s = Sim::new(town());
    let (mut moved, mut met, mut pairs, mut jumps) = (0., 0u32, 0u32, 0u32);
    let mut last: HashMap<u32, Vec3> = HashMap::default();
    for i in 0..60 * 120 {
        s.step(1. / 60.);
        let now: HashMap<u32, Vec3> = s.t.cars.iter().map(|c| (c.id, c.front)).collect();
        for (k, p) in &now {
            if let Some(q) = last.get(k) {
                let d = (*p - *q).length();
                moved += d;
                jumps += (d > 0.6) as u32;
            }
        }
        last = now;
        if i % 10 == 0 {
            for (k, a) in s.t.cars.iter().enumerate() {
                for b in &s.t.cars[k + 1..] {
                    pairs += 1;
                    met += ((a.front + a.rear - b.front - b.rear) * 0.5).length().lt(&1.9) as u32;
                }
            }
        }
    }
    let n = s.t.count();
    println!("{n} vehicles, {moved} m, {met} of {pairs} pairs meet, {jumps} jumps");
    assert!(n > 20);
    assert!(moved / 120. / n as f32 > 2.5, "they hardly move");
    assert_eq!(jumps, 0);
    assert!((met as f32) < pairs as f32 * 1e-3);
}

#[test]
fn vehicles_stand_on_the_ground_upright() {
    let mut s = Sim::new(town());
    for _ in 0..600 {
        s.step(1. / 60.);
    }
    let shape = saloon();
    for c in &s.t.cars {
        let right = c.at.transform_dir(Vec3::new(1., 0., 0.));
        let ahead = c.at.transform_dir(Vec3::new(0., 1., 0.));
        let up = c.at.transform_dir(Vec3::new(0., 0., 1.));
        assert!((right.cross(ahead) - up).length() < 1e-3);
        assert!(up.z > 0.95);
        // Every wheel's foot is on its axle's ground.
        for w in &shape.wheels {
            let foot = c.at.transform_point(Vec3::new(w.at.x, w.at.y, w.at.z - w.radius));
            let axle = if w.front { c.front } else { c.rear };
            assert!((foot.z - axle.z).abs() < 0.03, "{} {}", foot.z, axle.z);
        }
        let way = c.way.link.at(c.way.lane, c.s);
        assert!((c.front.z - way.z - 0.5).abs() < 0.2);
    }
}

#[test]
fn held_time_holds_everything() {
    let mut s = Sim::new(town());
    for _ in 0..120 {
        s.step(1. / 60.);
    }
    let before: HashMap<u32, Mat4> = s.t.cars.iter().map(|c| (c.id, c.at)).collect();
    s.step(0.);
    for c in &s.t.cars {
        assert!(before.get(&c.id).is_none_or(|m| *m == c.at));
        assert_eq!(c.at, c.was);
    }
    assert!(!s.t.moves_near(Vec3::new(140., 140., 30.), 1000.));
}

#[test]
fn an_edited_file_drops_its_vehicles() {
    let mut s = Sim::new(town());
    for _ in 0..120 {
        s.step(1. / 60.);
    }
    assert!(s.t.count() > 0);
    let d = s.areas.get_mut(&AREA).unwrap().as_mut().unwrap();
    for n in &mut Arc::make_mut(d).nodes {
        n.flags[2] |= 128;
    }
    s.step(1. / 60.);
    assert_eq!(s.t.count(), 0);
}

#[test]
fn a_mover_takes_points_back() {
    let camera = Vec3::new(100., 50., 20.);
    let was = Mat4::translation(110., 50., 20.);
    let at = Mat4::translation(110., 53., 20.).mul(&Mat4::rotation_z(0.3));
    let m = mover(&at, &was, Vec3::splat(-1.), Vec3::splat(1.), camera);
    let apply = |r: &[[f32; 4]; 3], p: Vec3| {
        Vec3::from_array(r.map(|r| r[0] * p.x + r[1] * p.y + r[2] * p.z + r[3]))
    };
    let corner = Vec3::new(0.5, 0.9, -0.3);
    let p = at.transform_point(corner) - camera;
    assert!((apply(&m.before, p) - (was.transform_point(corner) - camera)).length() < 1e-3);
    assert!(apply(&m.inside, p).abs().max_element() < 1.);
    let out = at.transform_point(Vec3::new(0., 1.5, 0.)) - camera;
    assert!(apply(&m.inside, out).abs().max_element() > 1.);
}

#[test]
fn far_lights_run_from_link_to_link() {
    let a = roads(&[[0., 0., 0.], [100., 0., 0.], [250., 0., 0.]], &[(0, 1), (1, 2)], 1);
    let links: Vec<Link> = (0..3).flat_map(|i| leaving(&a, (AREA, i))).collect();
    let r = runs(&links);
    assert_eq!(r.len(), 4);
    let first = r.iter().find(|r| r.a.x == 0.).unwrap();
    let second = r.iter().find(|r| r.a.x == 100. && r.dir.x > 0.).unwrap();
    assert!((second.from - first.from - first.len).abs() < 1e-2);
}
