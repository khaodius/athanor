//! A skeleton taken out of its resource, posed by animation samples as CodeWalker's
//! `Renderable.UpdateAnim` poses it: each bone's rest translation, rotation and scale replaced
//! by its tracks, chained to the root, then multiplied by the inverse bind pose to give the
//! matrices a skinned mesh is drawn with.

use athanor_formats::anim::Sample;
use athanor_formats::drawable::Skeleton;

/// A 3x4 affine matrix: `p' = row · [p, 1]`.
pub type Rows = [[f32; 4]; 3];

pub const IDENTITY: Rows = [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]];
pub const ZERO: Rows = [[0.; 4]; 3];

/// `a` after `b`.
#[inline]
pub fn mul(a: &Rows, b: &Rows) -> Rows {
    std::array::from_fn(|r| {
        let c = |k: usize| a[r][0] * b[0][k] + a[r][1] * b[1][k] + a[r][2] * b[2][k];
        [c(0), c(1), c(2), c(3) + a[r][3]]
    })
}

/// Rotation by a unit quaternion (x, y, z, w), then scale first: `T R S`.
#[inline]
pub fn compose(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> Rows {
    let [x, y, z, w] = q;
    let r = [
        [1. - 2. * (y * y + z * z), 2. * (x * y - z * w), 2. * (x * z + y * w)],
        [2. * (x * y + z * w), 1. - 2. * (x * x + z * z), 2. * (y * z - x * w)],
        [2. * (x * z - y * w), 2. * (y * z + x * w), 1. - 2. * (x * x + y * y)],
    ];
    std::array::from_fn(|i| [r[i][0] * s[0], r[i][1] * s[1], r[i][2] * s[2], t[i]])
}

/// The inverse of an affine matrix.
pub fn invert(m: &Rows) -> Rows {
    let a = |r: usize, c: usize| m[r][c];
    let det = a(0, 0) * (a(1, 1) * a(2, 2) - a(1, 2) * a(2, 1))
        - a(0, 1) * (a(1, 0) * a(2, 2) - a(1, 2) * a(2, 0))
        + a(0, 2) * (a(1, 0) * a(2, 1) - a(1, 1) * a(2, 0));
    if det.abs() < 1e-12 {
        return IDENTITY;
    }
    let i = 1. / det;
    let r = [
        [
            (a(1, 1) * a(2, 2) - a(1, 2) * a(2, 1)) * i,
            (a(0, 2) * a(2, 1) - a(0, 1) * a(2, 2)) * i,
            (a(0, 1) * a(1, 2) - a(0, 2) * a(1, 1)) * i,
        ],
        [
            (a(1, 2) * a(2, 0) - a(1, 0) * a(2, 2)) * i,
            (a(0, 0) * a(2, 2) - a(0, 2) * a(2, 0)) * i,
            (a(0, 2) * a(1, 0) - a(0, 0) * a(1, 2)) * i,
        ],
        [
            (a(1, 0) * a(2, 1) - a(1, 1) * a(2, 0)) * i,
            (a(0, 1) * a(2, 0) - a(0, 0) * a(2, 1)) * i,
            (a(0, 0) * a(1, 1) - a(0, 1) * a(1, 0)) * i,
        ],
    ];
    let t = [m[0][3], m[1][3], m[2][3]];
    std::array::from_fn(|k| {
        [r[k][0], r[k][1], r[k][2], -(r[k][0] * t[0] + r[k][1] * t[1] + r[k][2] * t[2])]
    })
}

/// A stored row-vector 4x4 (translation in the fourth row) as rows.
pub fn rows_of(m: [f32; 16]) -> Rows {
    [[m[0], m[4], m[8], m[12]], [m[1], m[5], m[9], m[13]], [m[2], m[6], m[10], m[14]]]
}

/// Applies a matrix to a point.
#[inline]
pub fn apply(m: &Rows, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}

#[inline]
fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

#[inline]
fn qrot(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let m = compose([0.; 3], q, [1.; 3]);
    apply(&m, v)
}

#[derive(Debug, Clone)]
pub struct Bone {
    pub name: String,
    /// The lowercase hash of the name.
    pub name_hash: u32,
    pub tag: u16,
    pub parent: Option<usize>,
    pub rotation: [f32; 4],
    pub translation: [f32; 3],
    pub scale: [f32; 3],
    pub bind_inv: Rows,
}

/// A skeleton, owned.
#[derive(Debug, Clone, Default)]
pub struct Skel {
    pub bones: Vec<Bone>,
    /// Bones in an order that puts every parent before its children.
    order: Vec<usize>,
    /// Bone index by tag, sorted by tag, for the lookups every animation frame makes.
    tags: Vec<(u16, usize)>,
}

/// One bone's local transform while posing.
#[derive(Clone, Copy)]
struct Local {
    t: [f32; 3],
    q: [f32; 4],
    s: [f32; 3],
}

impl Skel {
    pub fn from_skeleton(sk: &Skeleton<'_>) -> Self {
        let n = sk.bone_count();
        let mut bones: Vec<Bone> = sk
            .bones()
            .enumerate()
            .map(|(i, b)| Bone {
                name: b.name().to_string(),
                name_hash: athanor_crypto::hash::joaat_lower(b.name().as_bytes()),
                tag: b.tag(),
                parent: sk
                    .parent(i)
                    .filter(|&p| p < n && p != i)
                    .or(b.parent().filter(|&p| p < n && p != i)),
                rotation: b.rotation(),
                translation: b.translation(),
                scale: b.scale(),
                bind_inv: IDENTITY,
            })
            .collect();
        let mut s = Self::default();
        std::mem::swap(&mut s.bones, &mut bones);
        s.build_order();
        let rest = s.rest_world();
        for (i, b) in s.bones.iter_mut().enumerate() {
            b.bind_inv = match sk.inverse_bind(i) {
                Some(m) if m.iter().any(|v| *v != 0.) => rows_of(m),
                _ => invert(&rest[i]),
            };
        }
        s
    }

    fn build_order(&mut self) {
        let n = self.bones.len();
        let mut state = vec![0u8; n];
        let mut order = Vec::with_capacity(n);
        for i in 0..n {
            // Walk up to the first placed ancestor, then place downwards.
            let mut chain = Vec::new();
            let mut c = Some(i);
            while let Some(k) = c {
                if state[k] != 0 || chain.len() > n {
                    break;
                }
                state[k] = 1;
                chain.push(k);
                c = self.bones[k].parent;
            }
            order.extend(chain.into_iter().rev());
        }
        self.order = order;
        let mut tags: Vec<(u16, usize)> =
            self.bones.iter().enumerate().map(|(i, b)| (b.tag, i)).collect();
        // The first bone of a tag wins, as a linear search would find it.
        tags.sort_by_key(|&(t, i)| (t, i));
        tags.dedup_by_key(|&mut (t, _)| t);
        self.tags = tags;
    }

    pub fn len(&self) -> usize {
        self.bones.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bones.is_empty()
    }

    #[inline]
    pub fn by_tag(&self, tag: u16) -> Option<usize> {
        self.tags.binary_search_by_key(&tag, |&(t, _)| t).ok().map(|k| self.tags[k].1)
    }

    pub fn by_name(&self, hash: u32) -> Option<usize> {
        self.bones.iter().position(|b| b.name_hash == hash)
    }

    fn rest(&self) -> Vec<Local> {
        self.bones.iter().map(|b| Local { t: b.translation, q: b.rotation, s: b.scale }).collect()
    }

    fn chain(&self, local: &[Local]) -> Vec<Rows> {
        let mut world = vec![IDENTITY; self.bones.len()];
        for &i in &self.order {
            let l = local[i];
            let m = compose(l.t, l.q, l.s);
            world[i] = match self.bones[i].parent {
                Some(p) => mul(&world[p], &m),
                None => m,
            };
        }
        world
    }

    /// Each bone's place in the model at rest.
    pub fn rest_world(&self) -> Vec<Rows> {
        self.chain(&self.rest())
    }

    /// Each bone's place in the model with `samples` applied; `root_motion` moves the root by
    /// the clip's mover tracks, as CodeWalker's "Enable root motion".
    pub fn posed_world(&self, samples: &[Sample], root_motion: bool) -> Vec<Rows> {
        let mut local = self.rest();
        let mut rm_pos = [0f32; 3];
        let mut rm_rot = [0f32, 0., 0., 1.];
        for s in samples {
            match s.track {
                5 => {
                    for k in 0..3 {
                        rm_pos[k] += s.value[k];
                    }
                    continue;
                }
                6 => {
                    rm_rot = qmul(rm_rot, s.value);
                    continue;
                }
                _ => {}
            }
            let Some(i) = self.by_tag(s.bone) else { continue };
            let l = &mut local[i];
            match s.track {
                0 => l.t = [s.value[0], s.value[1], s.value[2]],
                1 => l.q = s.value,
                2 => l.s = [s.value[0], s.value[1], s.value[2]],
                _ => {}
            }
        }
        // Thigh roll bones follow their thighs, as CodeWalker copies them.
        for (roll, thigh) in [(23639u16, 58271u16), (6442, 51826)] {
            if let (Some(r), Some(t)) = (self.by_tag(roll), self.by_tag(thigh))
                && self.bones[r].parent != Some(t)
            {
                local[r].q = local[t].q;
            }
        }
        if root_motion && let Some(r) = self.by_tag(0) {
            let rot = qrot(rm_rot, local[r].t);
            local[r].t = [rm_pos[0] + rot[0], rm_pos[1] + rot[1], rm_pos[2] + rot[2]];
            local[r].q = qmul(rm_rot, local[r].q);
        }
        self.chain(&local)
    }

    /// Skinning matrices from bone places: each bone's place after its inverse bind pose.
    /// Bones in `hidden` (and everything under them) collapse to nothing.
    pub fn skin(&self, world: &[Rows], hidden: &[bool]) -> Vec<Rows> {
        let mut out: Vec<Rows> =
            world.iter().zip(&self.bones).map(|(w, b)| mul(w, &b.bind_inv)).collect();
        if hidden.iter().any(|&h| h) {
            let mut hid = vec![false; self.bones.len()];
            for &i in &self.order {
                hid[i] = hidden.get(i).copied().unwrap_or(false)
                    || self.bones[i].parent.is_some_and(|p| hid[p]);
                if hid[i] {
                    out[i] = ZERO;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &Rows, b: &Rows) -> bool {
        a.iter().flatten().zip(b.iter().flatten()).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn invert_roundtrips() {
        let m = compose([1., 2., 3.], [0., 0., 0.38268343, 0.9238795], [1., 2., 1.]);
        assert!(close(&mul(&m, &invert(&m)), &IDENTITY));
    }

    #[test]
    fn chain_and_skin() {
        let bone = |tag: u16, parent: Option<usize>, t: [f32; 3]| Bone {
            name: String::new(),
            name_hash: 0,
            tag,
            parent,
            rotation: [0., 0., 0., 1.],
            translation: t,
            scale: [1.; 3],
            bind_inv: IDENTITY,
        };
        let mut s = Skel {
            bones: vec![bone(1, Some(1), [0., 0., 1.]), bone(0, None, [5., 0., 0.])],
            ..Default::default()
        };
        s.bones[0].parent = Some(1);
        s.build_order();
        let rest = s.rest_world();
        assert!((rest[0][0][3] - 5.).abs() < 1e-5 && (rest[0][2][3] - 1.).abs() < 1e-5);
        for (b, r) in s.bones.iter_mut().zip(&rest) {
            b.bind_inv = invert(r);
        }
        // At rest the skin is the identity.
        let sk = s.skin(&rest, &[]);
        assert!(close(&sk[0], &IDENTITY));
        // Moving the root moves the child.
        let posed = s.posed_world(&[Sample { bone: 0, track: 0, value: [6., 0., 0., 0.] }], false);
        assert!((posed[0][0][3] - 6.).abs() < 1e-5);
        // Hiding the root hides the child.
        let hidden = s.skin(&rest, &[false, true]);
        assert_eq!(hidden[0], ZERO);
    }
}
