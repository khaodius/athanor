//! Skeletal animation from clip dictionaries (`.ycd`): the bone tracks CodeWalker plays on peds,
//! convertible roofs and animated props. Track 0 is a bone's translation, 1 its rotation, 2 its
//! scale, 5 and 6 the root motion (mover) translation and rotation; 24 to 26 are facial
//! expression controls, kept for completeness.
//!
//! A clip's animations are decoded once, when the clip is picked, into dense per-frame tables:
//! each frame holds its own value and the next frame's in the same sequence block (the last frame
//! of a block repeats the first of the next), so sampling is two loads and a blend per track.

use std::sync::Arc;

use crate::clip::{Channel, read_sequence};
use crate::res::{Block, Resource};

/// A clip in a dictionary: its hash, its name and how long it plays.
#[derive(Debug, Clone)]
pub struct ClipInfo {
    pub hash: u32,
    /// The clip's name as stored, often a path such as `pack:/name.clip`.
    pub name: String,
    pub duration: f32,
}

impl ClipInfo {
    /// The name CodeWalker lists: the last path part, without extension, lowercase.
    pub fn short_name(&self) -> String {
        short_name(&self.name)
    }
}

/// CodeWalker's `ClipBase.ShortName`.
pub fn short_name(name: &str) -> String {
    let n = name.replace('\\', "/");
    let n = match n.rfind('/') {
        Some(i) if i + 1 < n.len() => &n[i + 1..],
        _ => &n[..],
    };
    let n = match n.find('.') {
        Some(i) if i > 0 => &n[..i],
        _ => n,
    };
    n.to_ascii_lowercase()
}

/// One bone track: a bone tag and track type, and per frame its value and the next one's.
#[derive(Debug, Clone)]
pub struct BoneTrack {
    pub bone: u16,
    pub track: u8,
    /// Whether the values are rotations (blended as quaternions).
    pub quat: bool,
    pub frames: Vec<[[f32; 4]; 2]>,
}

/// One animation's bone tracks.
#[derive(Debug, Clone)]
pub struct BoneAnim {
    pub frames: u16,
    pub duration: f32,
    pub tracks: Vec<BoneTrack>,
}

/// An animation in a clip, with its timing.
#[derive(Debug, Clone)]
pub struct BonePart {
    pub start: f32,
    pub end: f32,
    pub rate: f32,
    pub anim: Arc<BoneAnim>,
}

/// A clip's animations, played together.
#[derive(Debug, Clone)]
pub struct BoneClip {
    pub name: String,
    pub parts: Vec<BonePart>,
    /// A list's own length; `None` for a single animation.
    pub list_duration: Option<f32>,
}

/// One track's value at a moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub bone: u16,
    pub track: u8,
    pub value: [f32; 4],
}

impl BoneClip {
    /// How long one loop lasts, in seconds.
    pub fn duration(&self) -> f32 {
        if let Some(d) = self.list_duration {
            return d;
        }
        self.parts
            .first()
            .map(|p| if p.rate > 0. { (p.end - p.start) / p.rate } else { p.end - p.start })
            .unwrap_or(0.)
    }

    /// Every track's value `t` seconds in, looping, as CodeWalker's `Renderable.UpdateAnim`
    /// evaluates them: later animations of a list override earlier ones.
    pub fn sample(&self, t: f64, out: &mut Vec<Sample>) {
        out.clear();
        let t = match self.list_duration {
            Some(d) if d > 0. => t % d as f64,
            _ => t,
        };
        for p in &self.parts {
            // Each animation at its own start, end and rate (ClipAnimation and the list's
            // entries alike).
            let len = (p.end - p.start) as f64;
            let pt = if len > 0. { p.start + ((t * p.rate as f64) % len) as f32 } else { p.start };
            p.anim.sample(pt, out);
        }
    }
}

impl BoneAnim {
    /// The frame and blend at `t` seconds, as CodeWalker's `GetFramePosition` (the last frame
    /// repeats the first).
    fn position(&self, t: f32) -> (usize, f32) {
        let n = self.frames.max(1);
        let span = (n - 1).max(1) as f32;
        let pos = if self.duration > 0. { (t / self.duration * span).max(0.) } else { 0. };
        ((pos as u32 % n as u32) as usize, pos.fract())
    }

    pub fn sample(&self, t: f32, out: &mut Vec<Sample>) {
        let (f, a) = self.position(t);
        for tr in &self.tracks {
            let Some([v0, v1]) = tr.frames.get(f) else { continue };
            let value = if tr.quat { nlerp(*v0, *v1, a) } else { lerp(*v0, *v1, a) };
            out.push(Sample { bone: tr.bone, track: tr.track, value });
        }
    }
}

#[inline]
fn lerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
}

/// Normalised lerp along the shorter arc.
#[inline]
pub fn nlerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let s = if d < 0. { -1. } else { 1. };
    let q: [f32; 4] = std::array::from_fn(|k| a[k] * (1. - t) + b[k] * s * t);
    normalize(q)
}

#[inline]
fn normalize(q: [f32; 4]) -> [f32; 4] {
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if l > 1e-12 { q.map(|x| x / l) } else { [0., 0., 0., 1.] }
}

/// Every clip entry of a dictionary: its hash and its block.
fn entries<'r>(res: &'r Resource<'r>) -> Vec<(u32, Block<'r>)> {
    let root = res.root();
    let mut out = Vec::new();
    let Some(arr) = root.deref(0x28) else { return out };
    let cap = root.u16(0x30) as usize;
    for i in 0..cap {
        let mut entry = res.at(arr.u64(i * 8));
        let mut guard = 0;
        while let Some(e) = entry {
            guard += 1;
            if guard > 4096 {
                break;
            }
            if let Some(c) = e.deref(8) {
                out.push((e.u32(0), c));
            }
            entry = e.deref(16);
        }
    }
    out
}

fn clip_duration(c: Block<'_>) -> f32 {
    match c.u32(0x10) {
        1 => {
            let (s, e, r) = (c.f32(0x58), c.f32(0x5C), c.f32(0x60));
            if r > 0. { (e - s) / r } else { e - s }
        }
        2 => c.f32(0x60),
        _ => 0.,
    }
}

/// The clips of a dictionary, sorted by short name.
pub fn clips(res: &Resource<'_>) -> Vec<ClipInfo> {
    let mut v: Vec<ClipInfo> = entries(res)
        .into_iter()
        .map(|(hash, c)| ClipInfo {
            hash,
            name: c.str(0x18).unwrap_or("").to_string(),
            duration: clip_duration(c),
        })
        .collect();
    v.sort_by_cached_key(|c| c.short_name());
    v
}

/// A clip's bone animation, decoded. `None` when the dictionary has no such clip or the clip
/// moves no bones.
pub fn bone_clip(res: &Resource<'_>, hash: u32) -> Option<BoneClip> {
    let (_, c) = entries(res).into_iter().find(|(h, _)| *h == hash)?;
    let name = c.str(0x18).unwrap_or("").to_string();
    let mut cache: Vec<(u64, Option<Arc<BoneAnim>>)> = Vec::new();
    let mut anim_at = |b: Block<'_>| -> Option<Arc<BoneAnim>> {
        if let Some((_, a)) = cache.iter().find(|(k, _)| *k == b.ptr()) {
            return a.clone();
        }
        let a = read_anim(b).map(Arc::new);
        cache.push((b.ptr(), a.clone()));
        a
    };
    let clip = match c.u32(0x10) {
        1 => {
            let anim = anim_at(c.deref(0x50)?)?;
            let part = BonePart { start: c.f32(0x58), end: c.f32(0x5C), rate: c.f32(0x60), anim };
            BoneClip { name, parts: vec![part], list_duration: None }
        }
        2 => {
            let (arr, n) = c.list(0x50);
            let arr = arr?;
            let parts: Vec<BonePart> = (0..n.min(64))
                .filter_map(|i| {
                    let e = arr.offset(i * 24);
                    let anim = anim_at(e.deref(16)?)?;
                    Some(BonePart { start: e.f32(0), end: e.f32(4), rate: e.f32(8), anim })
                })
                .collect();
            if parts.is_empty() {
                return None;
            }
            BoneClip { name, parts, list_duration: Some(c.f32(0x60)) }
        }
        _ => return None,
    };
    Some(clip)
}

/// Tracks holding rotations: bone and mover rotations, and the camera's.
#[inline]
fn is_rotation(track: u8) -> bool {
    matches!(track, 1 | 6 | 8)
}

/// One channel's value at a frame (a static quaternion or vector gives its first component).
fn channel_value(ch: &Option<Channel>, frame: usize) -> f32 {
    match ch {
        Some(Channel::Static(s)) => s.first().copied().unwrap_or(0.),
        Some(Channel::Frames(f)) => {
            if f.is_empty() {
                0.
            } else {
                f[frame % f.len()]
            }
        }
        _ => 0.,
    }
}

/// A track's value at a frame of its sequence block, as `AnimSequence.EvaluateVector` and
/// `EvaluateQuaternion` give it.
fn evaluate(chs: &[Option<Channel>], frame: usize, quat: bool) -> [f32; 4] {
    let cached = chs.iter().find_map(|c| match c {
        Some(Channel::Cached(i)) => Some(*i),
        _ => None,
    });
    if let Some(qi) = cached {
        let x = channel_value(chs.first().unwrap_or(&None), frame);
        let y = channel_value(chs.get(1).unwrap_or(&None), frame);
        let z = channel_value(chs.get(2).unwrap_or(&None), frame);
        let w = (1. - (x * x + y * y + z * z)).max(0.).sqrt();
        let q = match qi {
            0 => [w, x, y, z],
            1 => [x, w, y, z],
            2 => [x, y, w, z],
            _ => [x, y, z, w],
        };
        return normalize(q);
    }
    let mut v = [0f32; 4];
    let mut c = 0;
    for ch in chs {
        if c >= 4 {
            break;
        }
        match ch {
            Some(Channel::Static(s)) => {
                for x in s {
                    if c < 4 {
                        v[c] = *x;
                    }
                    c += 1;
                }
            }
            Some(Channel::Frames(f)) => {
                v[c] = if f.is_empty() { 0. } else { f[frame % f.len()] };
                c += 1;
            }
            _ => c += 1,
        }
    }
    if quat { normalize(v) } else { v }
}

/// An animation's bone tracks, or `None` when it has none.
fn read_anim(a: Block<'_>) -> Option<BoneAnim> {
    let frames = a.u16(0x14);
    let limit = a.u16(0x16).max(1) as usize;
    let duration = a.f32(0x18);
    let (ids, nids) = a.list(0x50);
    let ids = ids?;
    if frames == 0 || nids == 0 {
        return None;
    }
    // Bone ids: tag, flags, track.
    let tracks: Vec<(u16, u8)> =
        (0..nids.min(4096)).map(|i| (ids.u16(i * 4), ids.u8(i * 4 + 3))).collect();
    let (seqs, nseq) = a.list(0x40);
    let seqs = seqs?;
    let blocks: Vec<Option<Vec<Vec<Option<Channel>>>>> = (0..nseq.min(4096))
        .map(|i| a.resource().at(seqs.u64(i * 8)).and_then(read_sequence))
        .collect();
    let mut out = Vec::with_capacity(tracks.len());
    for (ti, &(bone, track)) in tracks.iter().enumerate() {
        // Texture coordinate tracks are played by the UV clip path.
        if matches!(track, 17 | 18) {
            continue;
        }
        let quat = is_rotation(track);
        let id = if quat { [0., 0., 0., 1.] } else { [0.; 4] };
        let values: Vec<[[f32; 4]; 2]> = (0..frames as usize)
            .map(|f| {
                let s = f / limit;
                let f0 = f % limit;
                match blocks.get(s).and_then(|b| b.as_ref()).and_then(|b| b.get(ti)) {
                    Some(chs) if !chs.is_empty() => {
                        [evaluate(chs, f0, quat), evaluate(chs, f0 + 1, quat)]
                    }
                    _ => [id, id],
                }
            })
            .collect();
        out.push(BoneTrack { bone, track, quat, frames: values });
    }
    (!out.is_empty()).then_some(BoneAnim { frames, duration, tracks: out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names() {
        assert_eq!(short_name("pack:/Idle.clip"), "idle");
        assert_eq!(short_name("a\\b\\walk_fwd.anim.clip"), "walk_fwd");
        assert_eq!(short_name("plain"), "plain");
    }

    #[test]
    fn nlerp_takes_short_arc() {
        let a = [0., 0., 0., 1.];
        let b = [0., 0., 0., -1.];
        let q = nlerp(a, b, 0.5);
        assert!((q[3].abs() - 1.).abs() < 1e-5);
    }

    #[test]
    fn cached_quaternion_rebuilds_missing_component() {
        let chs = vec![
            Some(Channel::Static(vec![0.])),
            Some(Channel::Static(vec![0.])),
            Some(Channel::Static(vec![0.6])),
            Some(Channel::Cached(3)),
        ];
        let q = evaluate(&chs, 0, true);
        assert!((q[2] - 0.6).abs() < 1e-5 && (q[3] - 0.8).abs() < 1e-5);
    }

    #[test]
    fn sampling_blends_frames() {
        let tr = BoneTrack {
            bone: 0,
            track: 0,
            quat: false,
            frames: vec![[[0.; 4], [1., 0., 0., 0.]], [[1., 0., 0., 0.], [2., 0., 0., 0.]]],
        };
        let a = BoneAnim { frames: 2, duration: 1., tracks: vec![tr] };
        let mut out = Vec::new();
        a.sample(0.5, &mut out);
        assert!((out[0].value[0] - 0.5).abs() < 1e-5);
    }
}
