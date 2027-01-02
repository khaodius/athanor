//! Mesh simplification by quadric error (Garland and Heckbert), with half-edge collapses: an
//! edge's end moves onto its other end, so every surviving position is one of the input's and
//! texture coordinates stay valid. Open borders and the seams between materials carry extra
//! planes so silhouettes and material outlines hold their shape; a collapse that would fold
//! a triangle over or pinch the surface is skipped.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

/// A triangle mesh with one material per triangle and texture coordinates per corner.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TriMesh {
    pub positions: Vec<[f32; 3]>,
    /// Three corners per triangle: index into `positions` and texture coordinates.
    pub corners: Vec<(u32, [f32; 2])>,
    /// One per triangle.
    pub materials: Vec<u16>,
}

impl TriMesh {
    pub fn triangle_count(&self) -> usize {
        self.corners.len() / 3
    }

    /// Joins equal positions, so triangles share their corners' positions.
    pub fn weld(&mut self) {
        let mut seen: HashMap<[u32; 3], u32> = HashMap::with_capacity(self.positions.len());
        let mut remap = Vec::with_capacity(self.positions.len());
        let mut out = Vec::with_capacity(self.positions.len());
        for p in &self.positions {
            let key = p.map(|v| if v == 0. { 0 } else { v.to_bits() });
            let i = *seen.entry(key).or_insert_with(|| {
                out.push(*p);
                out.len() as u32 - 1
            });
            remap.push(i);
        }
        for c in &mut self.corners {
            c.0 = remap[c.0 as usize];
        }
        self.positions = out;
        self.drop_degenerate();
    }

    /// Takes out triangles with two corners at one position.
    pub fn drop_degenerate(&mut self) {
        let mut corners = Vec::with_capacity(self.corners.len());
        let mut materials = Vec::with_capacity(self.materials.len());
        for (t, m) in self.corners.as_chunks::<3>().0.iter().zip(&self.materials) {
            if t[0].0 != t[1].0 && t[1].0 != t[2].0 && t[0].0 != t[2].0 {
                corners.extend_from_slice(t);
                materials.push(*m);
            }
        }
        self.corners = corners;
        self.materials = materials;
    }

    /// Appends another mesh, its materials renumbered by `material`.
    pub fn append(&mut self, o: &TriMesh, material: impl Fn(u16) -> u16) {
        let base = self.positions.len() as u32;
        self.positions.extend_from_slice(&o.positions);
        self.corners.extend(o.corners.iter().map(|&(i, uv)| (i + base, uv)));
        self.materials.extend(o.materials.iter().map(|&m| material(m)));
    }

    /// Drops positions no triangle uses.
    pub fn compact(&mut self) {
        let mut remap = vec![u32::MAX; self.positions.len()];
        let mut out = Vec::new();
        for c in &mut self.corners {
            let r = &mut remap[c.0 as usize];
            if *r == u32::MAX {
                *r = out.len() as u32;
                out.push(self.positions[c.0 as usize]);
            }
            c.0 = *r;
        }
        self.positions = out;
    }
}

/// A symmetric 4x4 quadric, upper triangle.
#[derive(Debug, Clone, Copy, Default)]
struct Quadric([f64; 10]);

impl Quadric {
    fn plane(n: [f64; 3], d: f64, w: f64) -> Self {
        let [a, b, c] = n;
        Self([
            a * a * w,
            a * b * w,
            a * c * w,
            a * d * w,
            b * b * w,
            b * c * w,
            b * d * w,
            c * c * w,
            c * d * w,
            d * d * w,
        ])
    }

    fn add(&mut self, o: &Self) {
        for k in 0..10 {
            self.0[k] += o.0[k];
        }
    }

    fn error(&self, p: [f32; 3]) -> f64 {
        let [x, y, z] = p.map(f64::from);
        let q = &self.0;
        q[0] * x * x
            + 2. * q[1] * x * y
            + 2. * q[2] * x * z
            + 2. * q[3] * x
            + q[4] * y * y
            + 2. * q[5] * y * z
            + 2. * q[6] * y
            + q[7] * z * z
            + 2. * q[8] * z
            + q[9]
    }
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f64; 3] {
    [(a[0] - b[0]) as f64, (a[1] - b[1]) as f64, (a[2] - b[2]) as f64]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn len(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

#[derive(Debug, PartialEq)]
struct Candidate {
    cost: f64,
    from: u32,
    to: u32,
    stamp: (u32, u32),
}

impl Eq for Candidate {}

impl Ord for Candidate {
    fn cmp(&self, o: &Self) -> Ordering {
        // Cheapest first from a max-heap.
        o.cost.total_cmp(&self.cost).then(o.from.cmp(&self.from)).then(o.to.cmp(&self.to))
    }
}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// Weight of the planes that hold borders and material seams in place.
const BORDER_WEIGHT: f64 = 32.;

/// Simplifies `m` (welded first) down to about `target` triangles, or until the next
/// collapse would move the surface further than `max_error` metres. Returns the result,
/// compacted.
pub fn simplify(m: &TriMesh, target: usize, max_error: f32) -> TriMesh {
    let mut m = m.clone();
    m.weld();
    let tris = m.triangle_count();
    if tris <= target {
        return m;
    }
    let nv = m.positions.len();
    let mut tri_v: Vec<[u32; 3]> =
        m.corners.as_chunks::<3>().0.iter().map(|t| [t[0].0, t[1].0, t[2].0]).collect();
    let mut uv: Vec<[[f32; 2]; 3]> =
        m.corners.as_chunks::<3>().0.iter().map(|t| [t[0].1, t[1].1, t[2].1]).collect();
    let mut alive = vec![true; tris];
    let mut vtris: Vec<Vec<u32>> = vec![Vec::new(); nv];
    let mut quad = vec![Quadric::default(); nv];
    for (t, v) in tri_v.iter().enumerate() {
        let p = v.map(|i| m.positions[i as usize]);
        let n = cross(sub(p[1], p[0]), sub(p[2], p[0]));
        let area = len(n);
        if area > 1e-12 {
            let n = n.map(|x| x / area);
            let d = -dot(n, p[0].map(f64::from));
            let q = Quadric::plane(n, d, area * 0.5);
            for &i in v {
                quad[i as usize].add(&q);
            }
        }
        for &i in v {
            vtris[i as usize].push(t as u32);
        }
    }

    // Borders and material seams: edges with one triangle, or whose triangles differ in
    // material, get a plane through the edge at right angles to the face.
    let mut edges: HashMap<(u32, u32), (u32, u16, u16)> = HashMap::with_capacity(tris * 2);
    for (t, v) in tri_v.iter().enumerate() {
        for k in 0..3 {
            let (a, b) = (v[k], v[(k + 1) % 3]);
            let key = (a.min(b), a.max(b));
            let e = edges.entry(key).or_insert((0, m.materials[t], m.materials[t]));
            e.0 += 1;
            e.2 = m.materials[t];
        }
    }
    let mut locked = vec![false; nv];
    for v in &tri_v {
        let p = v.map(|i| m.positions[i as usize]);
        let n = cross(sub(p[1], p[0]), sub(p[2], p[0]));
        let nl = len(n);
        if nl <= 1e-12 {
            continue;
        }
        for k in 0..3 {
            let (a, b) = (v[k], v[(k + 1) % 3]);
            let (count, m0, m1) = edges[&(a.min(b), a.max(b))];
            if count == 1 || m0 != m1 {
                let (pa, pb) = (m.positions[a as usize], m.positions[b as usize]);
                let e = sub(pb, pa);
                let el = len(e);
                if el <= 1e-9 {
                    continue;
                }
                let bn = cross(e, n.map(|x| x / nl));
                let bl = len(bn);
                if bl <= 1e-12 {
                    continue;
                }
                let bn = bn.map(|x| x / bl);
                let d = -dot(bn, pa.map(f64::from));
                let q = Quadric::plane(bn, d, el * el * BORDER_WEIGHT);
                quad[a as usize].add(&q);
                quad[b as usize].add(&q);
            }
            if count > 2 {
                // Non-manifold edges stay put.
                locked[a as usize] = true;
                locked[b as usize] = true;
            }
        }
    }
    drop(edges);

    let mut stamp = vec![0u32; nv];
    let mut heap = BinaryHeap::with_capacity(tris * 3);
    let neighbours = |vtris: &Vec<Vec<u32>>, tri_v: &Vec<[u32; 3]>, alive: &Vec<bool>, v: u32| {
        let mut n: Vec<u32> = vtris[v as usize]
            .iter()
            .filter(|&&t| alive[t as usize])
            .flat_map(|&t| tri_v[t as usize])
            .filter(|&x| x != v)
            .collect();
        n.sort_unstable();
        n.dedup();
        n
    };
    let push = |heap: &mut BinaryHeap<Candidate>,
                quad: &[Quadric],
                stamp: &[u32],
                locked: &[bool],
                pos: &[[f32; 3]],
                a: u32,
                b: u32| {
        // Collapse a onto b.
        if locked[a as usize] {
            return;
        }
        let mut q = quad[a as usize];
        q.add(&quad[b as usize]);
        let cost = q.error(pos[b as usize]).max(0.);
        heap.push(Candidate {
            cost,
            from: a,
            to: b,
            stamp: (stamp[a as usize], stamp[b as usize]),
        });
    };
    for v in 0..nv as u32 {
        for n in neighbours(&vtris, &tri_v, &alive, v) {
            push(&mut heap, &quad, &stamp, &locked, &m.positions, v, n);
        }
    }

    let max_cost = (max_error as f64).powi(2);
    let mut live = tris;
    while live > target {
        let Some(c) = heap.pop() else { break };
        if c.stamp != (stamp[c.from as usize], stamp[c.to as usize]) {
            continue;
        }
        if c.cost > max_cost * quad_area_scale(&quad[c.from as usize]) {
            break;
        }
        let (u, v) = (c.from, c.to);
        // Triangles around u that do not hold v move; those that hold both go.
        let around_u: Vec<u32> =
            vtris[u as usize].iter().copied().filter(|&t| alive[t as usize]).collect();
        let (gone, moved): (Vec<u32>, Vec<u32>) =
            around_u.iter().partition(|&&t| tri_v[t as usize].contains(&v));
        if gone.is_empty() {
            continue;
        }
        // Link condition: u and v share only the far corners of the triangles that go.
        let nu = neighbours(&vtris, &tri_v, &alive, u);
        let nvv = neighbours(&vtris, &tri_v, &alive, v);
        let shared = nu.iter().filter(|x| nvv.binary_search(x).is_ok()).count();
        if shared != gone.len() {
            continue;
        }
        // No triangle may turn over.
        let pv = m.positions[v as usize];
        let flips = moved.iter().any(|&t| {
            let tv = tri_v[t as usize];
            let p = tv.map(|i| m.positions[i as usize]);
            let q = tv.map(|i| if i == u { pv } else { m.positions[i as usize] });
            let n0 = cross(sub(p[1], p[0]), sub(p[2], p[0]));
            let n1 = cross(sub(q[1], q[0]), sub(q[2], q[0]));
            let (l0, l1) = (len(n0), len(n1));
            l1 <= 1e-12 || (l0 > 1e-12 && dot(n0, n1) / (l0 * l1) < 0.2)
        });
        if flips {
            continue;
        }
        // Texture coordinates at v for each material, from the triangles that go.
        let mut uv_at_v: Vec<(u16, [f32; 2])> = Vec::with_capacity(2);
        for &t in &gone {
            let k = tri_v[t as usize].iter().position(|&x| x == v).unwrap_or(0);
            uv_at_v.push((m.materials[t as usize], uv[t as usize][k]));
            alive[t as usize] = false;
            live -= 1;
        }
        for &t in &moved {
            let k = tri_v[t as usize].iter().position(|&x| x == u).unwrap_or(0);
            tri_v[t as usize][k] = v;
            let mat = m.materials[t as usize];
            if let Some((_, w)) = uv_at_v.iter().find(|(mm, _)| *mm == mat) {
                uv[t as usize][k] = *w;
            }
            vtris[v as usize].push(t);
        }
        vtris[u as usize].clear();
        vtris[v as usize].retain(|&t| alive[t as usize]);
        let qu = quad[u as usize];
        quad[v as usize].add(&qu);
        locked[v as usize] |= locked[u as usize];
        stamp[u as usize] = stamp[u as usize].wrapping_add(1);
        stamp[v as usize] = stamp[v as usize].wrapping_add(1);
        // Only collapses along v's edges cost anything new; the rest are checked again when
        // they come up.
        for n in neighbours(&vtris, &tri_v, &alive, v) {
            push(&mut heap, &quad, &stamp, &locked, &m.positions, v, n);
            push(&mut heap, &quad, &stamp, &locked, &m.positions, n, v);
        }
    }

    let mut out = TriMesh { positions: m.positions, ..Default::default() };
    for t in 0..tris {
        if alive[t] {
            for k in 0..3 {
                out.corners.push((tri_v[t][k], uv[t][k]));
            }
            out.materials.push(m.materials[t]);
        }
    }
    out.compact();
    out
}

/// Quadric errors are summed over area, so the error limit scales with the area a vertex
/// stands for; this is that area (at least one square metre).
fn quad_area_scale(q: &Quadric) -> f64 {
    // The plane normals are unit, so the trace of the 3x3 part is the summed weight.
    (q.0[0] + q.0[4] + q.0[7]).max(1.)
}

/// A flat grid of n by n quads on z = 0, one material.
#[cfg(test)]
fn tests_grid(n: u32) -> TriMesh {
    let mut m = TriMesh::default();
    for y in 0..=n {
        for x in 0..=n {
            m.positions.push([x as f32, y as f32, 0.]);
        }
    }
    let at = |x: u32, y: u32| y * (n + 1) + x;
    for y in 0..n {
        for x in 0..n {
            let uv = |x: u32, y: u32| [x as f32 / n as f32, y as f32 / n as f32];
            for t in [[(x, y), (x + 1, y), (x + 1, y + 1)], [(x, y), (x + 1, y + 1), (x, y + 1)]] {
                for (cx, cy) in t {
                    m.corners.push((at(cx, cy), uv(cx, cy)));
                }
                m.materials.push(0);
            }
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::tests_grid as grid;

    #[test]
    fn a_flat_grid_collapses_to_few_triangles_and_keeps_its_outline() {
        let g = grid(16);
        assert_eq!(g.triangle_count(), 512);
        let s = simplify(&g, 8, 0.01);
        assert!(s.triangle_count() <= 32, "{} triangles left", s.triangle_count());
        // The square's corners survive, and nothing leaves the plane.
        for c in [[0., 0., 0.], [16., 0., 0.], [0., 16., 0.], [16., 16., 0.]] {
            assert!(s.positions.contains(&c), "corner {c:?} lost");
        }
        assert!(s.positions.iter().all(|p| p[2] == 0.));
        // Area is kept: no folds, no holes.
        let area: f64 = s
            .corners
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| {
                let p = [t[0].0, t[1].0, t[2].0].map(|i| s.positions[i as usize]);
                len(cross(sub(p[1], p[0]), sub(p[2], p[0]))) * 0.5
            })
            .sum();
        assert!((area - 256.).abs() < 1e-3, "area {area}");
        // Texture coordinates still follow position on the plane.
        for &(i, uv) in &s.corners {
            let p = s.positions[i as usize];
            assert!((uv[0] - p[0] / 16.).abs() < 1e-5 && (uv[1] - p[1] / 16.).abs() < 1e-5);
        }
    }

    #[test]
    fn a_bent_surface_keeps_its_fold_under_a_small_error_limit() {
        let mut g = grid(8);
        // Fold along x = 4.
        for p in &mut g.positions {
            if p[0] > 4. {
                p[2] = p[0] - 4.;
            }
        }
        let s = simplify(&g, 1, 0.001);
        // The fold line's ends stay.
        assert!(s.positions.contains(&[4., 0., 0.]) && s.positions.contains(&[4., 8., 0.]));
        assert!(s.triangle_count() >= 4);
    }
}
#[cfg(test)]
mod bench {
    /// `cargo test --release -p athanor-lod big_grid -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn big_grid() {
        let mut g = super::tests_grid(300);
        for p in &mut g.positions {
            p[2] = (p[0] * 0.1).sin() * 3. + (p[1] * 0.07).cos() * 2.;
        }
        let t = std::time::Instant::now();
        let s = super::simplify(&g, 5000, 0.5);
        eprintln!("{} -> {} in {:?}", g.triangle_count(), s.triangle_count(), t.elapsed());
    }
}
