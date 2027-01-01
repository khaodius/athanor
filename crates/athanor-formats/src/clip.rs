//! Clip dictionaries (`.ycd`), read as far as texture coordinate animation goes: the clips
//! that move a material's `globalAnimUV0` and `globalAnimUV1` (tracks 17 and 18), as
//! CodeWalker plays them on billboards, screens and signs. Each such track is decoded once
//! into a dense table of frames, so playing it is a lookup and a lerp.

use crate::res::{Block, Resource};

/// A track's value at each frame: the frame's own value and the next one in the same block,
/// which is what a frame interpolates towards (the last frame of a block repeats the first of
/// the next, so the two are kept apart).
#[derive(Debug, Clone, Default)]
pub struct UvTrack {
    pub frames: Vec<([f32; 4], [f32; 4])>,
}

/// One animation's texture coordinate tracks.
#[derive(Debug, Clone)]
pub struct UvAnim {
    pub frames: u16,
    pub duration: f32,
    pub uv0: Option<UvTrack>,
    pub uv1: Option<UvTrack>,
}

/// One clip's animations with their timing: `start`, `end` and `rate` each.
#[derive(Debug, Clone)]
pub struct UvPart {
    pub start: f32,
    pub end: f32,
    pub rate: f32,
    pub anim: std::sync::Arc<UvAnim>,
}

/// A clip that animates texture coordinates: one animation, or a list played together.
#[derive(Debug, Clone)]
pub struct UvClip {
    pub parts: Vec<UvPart>,
    /// A list's own length, by which time wraps first; `None` for a single animation.
    pub list_duration: Option<f32>,
}

/// The identity rows: `globalAnimUV0` and `globalAnimUV1` when nothing moves them.
pub const UV_IDENTITY: [[f32; 4]; 2] = [[1., 0., 0., 0.], [0., 1., 0., 0.]];

impl UvClip {
    /// The two texture coordinate rows at `t` seconds, as CodeWalker evaluates them: each
    /// animation in turn sets both rows, the last one winning.
    pub fn rows(&self, t: f64) -> [[f32; 4]; 2] {
        let t = match self.list_duration {
            Some(d) if d > 0. => t % d as f64,
            _ => t,
        };
        let mut out = UV_IDENTITY;
        for p in &self.parts {
            let len = (p.end - p.start) as f64;
            let pt = if len > 0. { p.start + ((t * p.rate as f64) % len) as f32 } else { p.start };
            out = p.anim.rows(pt);
        }
        out
    }
}

impl UvAnim {
    /// Both rows at `t` seconds into the animation, interpolated between frames.
    pub fn rows(&self, t: f32) -> [[f32; 4]; 2] {
        let n = self.frames.max(1);
        // The last frame repeats the first, as CodeWalker assumes.
        let span = (n - 1).max(1) as f32;
        let pos = if self.duration > 0. { (t / self.duration * span).max(0.) } else { 0. };
        let f0 = (pos as u32 % n as u32) as usize;
        let a = pos.fract();
        let eval = |tr: &Option<UvTrack>, id: [f32; 4]| -> [f32; 4] {
            let Some(tr) = tr else { return id };
            let Some((v0, v1)) = tr.frames.get(f0) else { return id };
            std::array::from_fn(|k| v0[k] * (1. - a) + v1[k] * a)
        };
        [eval(&self.uv0, UV_IDENTITY[0]), eval(&self.uv1, UV_IDENTITY[1])]
    }
}

/// The texture coordinate clips of a clip dictionary, by clip hash. Clips that move nothing
/// but bones are left out.
pub fn uv_clips(res: &Resource<'_>) -> Vec<(u32, UvClip)> {
    let root = res.root();
    let mut out = Vec::new();
    // Clips at 0x28: an array of `capacity` bucket pointers, each a chain of entries.
    let Some(arr) = root.deref(0x28) else { return out };
    let cap = root.u16(0x30) as usize;
    let mut anims: Vec<(u64, Option<std::sync::Arc<UvAnim>>)> = Vec::new();
    let mut anim_at = |b: Block<'_>| -> Option<std::sync::Arc<UvAnim>> {
        let key = b.ptr();
        if let Some((_, a)) = anims.iter().find(|(k, _)| *k == key) {
            return a.clone();
        }
        let a = read_anim(b).map(std::sync::Arc::new);
        anims.push((key, a.clone()));
        a
    };
    for i in 0..cap {
        let mut entry = res.at(arr.u64(i * 8));
        let mut guard = 0;
        while let Some(e) = entry {
            guard += 1;
            if guard > 4096 {
                break;
            }
            let hash = e.u32(0);
            if let Some(c) = e.deref(8)
                && let Some(clip) = read_clip(c, &mut anim_at)
            {
                out.push((hash, clip));
            }
            entry = e.deref(16);
        }
    }
    out
}

fn read_clip(
    c: Block<'_>,
    anim_at: &mut impl FnMut(Block<'_>) -> Option<std::sync::Arc<UvAnim>>,
) -> Option<UvClip> {
    match c.u32(0x10) {
        // ClipAnimation: the animation at 0x50, start, end and rate after it.
        1 => {
            let anim = anim_at(c.deref(0x50)?)?;
            let part = UvPart { start: c.f32(0x58), end: c.f32(0x5C), rate: c.f32(0x60), anim };
            Some(UvClip { parts: vec![part], list_duration: None })
        }
        // ClipAnimationList: 24-byte entries at 0x50 (start, end, rate, pad, animation),
        // the list's duration at 0x60.
        2 => {
            let (arr, n) = c.list(0x50);
            let arr = arr?;
            let parts: Vec<UvPart> = (0..n.min(64))
                .filter_map(|i| {
                    let e = arr.offset(i * 24);
                    let anim = anim_at(e.deref(16)?)?;
                    Some(UvPart { start: e.f32(0), end: e.f32(4), rate: e.f32(8), anim })
                })
                .collect();
            (!parts.is_empty()).then(|| UvClip { parts, list_duration: Some(c.f32(0x60)) })
        }
        _ => None,
    }
}

/// An animation's tracks 17 and 18, or `None` when it has neither.
fn read_anim(a: Block<'_>) -> Option<UvAnim> {
    let frames = a.u16(0x14);
    let limit = a.u16(0x16).max(1);
    let duration = a.f32(0x18);
    // Bone ids at 0x50: 4 bytes each, the track in the last.
    let (ids, nids) = a.list(0x50);
    let ids = ids?;
    let tracks: Vec<u8> = (0..nids).map(|i| ids.u8(i * 4 + 3)).collect();
    let i17 = tracks.iter().position(|&t| t == 17);
    let i18 = tracks.iter().position(|&t| t == 18);
    if (i17.is_none() && i18.is_none()) || frames == 0 {
        return None;
    }
    // Sequences at 0x40: pointers to blocks of `limit` frames each.
    let (seqs, nseq) = a.list(0x40);
    let seqs = seqs?;
    let blocks: Vec<Option<Vec<Vec<Option<Channel>>>>> = (0..nseq.min(4096))
        .map(|i| a.resource().at(seqs.u64(i * 8)).and_then(read_sequence))
        .collect();
    let track = |bi: Option<usize>| -> Option<UvTrack> {
        let bi = bi?;
        let frames: Vec<([f32; 4], [f32; 4])> = (0..frames as usize)
            .map(|f| {
                let s = f / limit as usize;
                let f0 = f % limit as usize;
                let seq = blocks.get(s).and_then(|b| b.as_ref()).and_then(|b| b.get(bi));
                match seq {
                    Some(chs) => (vector(chs, f0), vector(chs, f0 + 1)),
                    None => ([0.; 4], [0.; 4]),
                }
            })
            .collect();
        Some(UvTrack { frames })
    };
    Some(UvAnim { frames, duration, uv0: track(i17), uv1: track(i18) })
}

/// A channel's values, decoded.
#[derive(Debug, Clone)]
pub(crate) enum Channel {
    /// A constant per component (static float, vector or quaternion).
    Static(Vec<f32>),
    /// One value per frame.
    Frames(Vec<f32>),
    /// A cached quaternion: the rotation's component at this index (0 to 3) is made up from
    /// the other three, which channels 0 to 2 hold.
    Cached(u8),
}

/// A bone track's vector at a frame: its channels in order, each giving one component, a
/// static vector three and a static quaternion four.
fn vector(chs: &[Option<Channel>], frame: usize) -> [f32; 4] {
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
            Some(Channel::Cached(_)) | None => c += 1,
        }
    }
    v
}

/// Little-endian bits from a byte slice, `len` of them (at most 32) from bit `start`.
fn bits(data: &[u8], start: usize, len: usize) -> u32 {
    let mut r = 0u64;
    let first = start / 8;
    for k in 0..((start % 8 + len).div_ceil(8)).min(8) {
        r |= (*data.get(first + k).unwrap_or(&0) as u64) << (8 * k);
    }
    let r = r >> (start % 8);
    if len >= 32 { r as u32 } else { (r & ((1u64 << len) - 1)) as u32 }
}

/// One sequence block: per bone track (by bone id index), its channels.
pub(crate) fn read_sequence(s: Block<'_>) -> Option<Vec<Vec<Option<Channel>>>> {
    let data_len = s.u32(4) as usize;
    let frame_offset = s.u32(12) as usize;
    let num_frames = s.u16(0x16) as usize;
    let frame_len = s.u16(0x18) as usize;
    let chunk = s.u8(0x1E) as usize;
    let data = s.slice(32, data_len);
    if data.len() < data_len || num_frames == 0 {
        return None;
    }
    let rd_u16 =
        |o: usize| -> Option<u16> { Some(u16::from_le_bytes([*data.get(o)?, *data.get(o + 1)?])) };
    let rd_u32 = |o: usize| -> Option<u32> {
        Some(u32::from_le_bytes(data.get(o..o + 4)?.try_into().ok()?))
    };
    let rd_f32 = |o: usize| rd_u32(o).map(f32::from_bits);
    let mut list_off = frame_offset + frame_len * num_frames;
    let mut info_off = list_off + 18;
    let mut pos = 0usize;
    struct Item {
        seq: usize,
        index: usize,
        kind: u8,
        ch: Channel,
        // QuantizeFloat: value bits, quantum, offset; IndirectQuantize: frame bits and values.
        q: Option<(usize, f32, f32)>,
        ind: Option<(usize, Vec<f32>)>,
    }
    let mut items: Vec<Item> = Vec::new();
    for kind in 0..9u8 {
        let count = rd_u16(list_off)? as usize;
        list_off += 2;
        for _ in 0..count {
            let bitsv = rd_u16(info_off)? as usize;
            info_off += 2;
            let seq = bitsv >> 2;
            let index = bitsv & 3;
            let start = pos;
            let mut it =
                Item { seq, index, kind, ch: Channel::Static(Vec::new()), q: None, ind: None };
            match kind {
                // Static quaternion: xyz, w made up.
                0 => {
                    let v = [rd_f32(pos)?, rd_f32(pos + 4)?, rd_f32(pos + 8)?];
                    let w = (1. - (v[0] * v[0] + v[1] * v[1] + v[2] * v[2])).max(0.).sqrt();
                    it.ch = Channel::Static(vec![v[0], v[1], v[2], w]);
                    pos += 12;
                }
                1 => {
                    it.ch = Channel::Static(vec![rd_f32(pos)?, rd_f32(pos + 4)?, rd_f32(pos + 8)?]);
                    pos += 12;
                }
                2 => {
                    it.ch = Channel::Static(vec![rd_f32(pos)?]);
                    pos += 4;
                }
                // Raw float: 32 frame bits each.
                3 => it.ch = Channel::Frames(vec![0.; num_frames]),
                4 => {
                    let vb = rd_u32(pos)? as usize;
                    it.q = Some((vb.min(32), rd_f32(pos + 4)?, rd_f32(pos + 8)?));
                    it.ch = Channel::Frames(vec![0.; num_frames]);
                    pos += 12;
                }
                5 => {
                    let fb = (rd_u32(pos)? as usize).min(32);
                    let vb = (rd_u32(pos + 4)? as usize).clamp(1, 32);
                    let ni = rd_u32(pos + 8)? as usize;
                    let (qu, off) = (rd_f32(pos + 12)?, rd_f32(pos + 16)?);
                    pos += 20;
                    let n = ((ni * 32) / vb).min(((1u64 << fb) - 1) as usize).min(1 << 20);
                    let vals: Vec<f32> = (0..n)
                        .map(|i| bits(data, pos * 8 + i * vb, vb) as f32 * qu + off)
                        .collect();
                    pos += ni * 4;
                    it.ind = Some((fb, vals));
                    it.ch = Channel::Frames(vec![0.; num_frames]);
                }
                6 => {
                    let ni = rd_u32(pos)? as usize;
                    let counts = rd_u32(pos + 4)?;
                    let (qu, off) = (rd_f32(pos + 8)?, rd_f32(pos + 12)?);
                    let bit = (pos + 16) * 8;
                    it.ch = Channel::Frames(linear(data, bit, counts, qu, off, num_frames, chunk));
                    pos = start + ni * 4;
                }
                // Cached quaternions: the channel's index is which component is made up.
                7 | 8 => {
                    it.ch = Channel::Cached((it.index & 3) as u8);
                    it.index = if kind == 7 { 3 } else { 4 };
                }
                _ => {}
            }
            items.push(it);
        }
        // Channel infos pad to four.
        let rem = count % 4;
        if rem > 0 {
            info_off += (4 - rem) * 2;
        }
    }
    // Frame data: each frame's bits, in channel order.
    for f in 0..num_frames {
        let mut bp = (frame_offset + frame_len * f) * 8;
        for it in &mut items {
            let (n, v) = match (it.kind, &it.q, &it.ind) {
                (3, ..) => (32, None),
                (4, Some((vb, qu, off)), _) => (*vb, Some((*qu, *off))),
                (5, _, Some((fb, _))) => (*fb, None),
                _ => continue,
            };
            let b = bits(data, bp, n);
            bp += n;
            let val = match (it.kind, v, &it.ind) {
                (3, ..) => f32::from_bits(b),
                (4, Some((qu, off)), _) => b as f32 * qu + off,
                (5, _, Some((_, vals))) => vals.get(b as usize).copied().unwrap_or(0.),
                _ => 0.,
            };
            if let Channel::Frames(fr) = &mut it.ch {
                fr[f] = val;
            }
        }
    }
    let nseq = items.iter().map(|i| i.seq + 1).max().unwrap_or(0);
    let mut out: Vec<Vec<Option<Channel>>> = vec![Vec::new(); nseq];
    for it in items {
        let s = &mut out[it.seq];
        if s.len() <= it.index {
            s.resize(it.index + 1, None);
        }
        s[it.index] = Some(it.ch);
    }
    Some(out)
}

/// A linear float channel's frames: per chunk a start value and a bit offset to its deltas,
/// each frame's delta in a fixed number of low bits and a unary high part, then a sign.
fn linear(
    data: &[u8],
    bit: usize,
    counts: u32,
    qu: f32,
    off: f32,
    frames: usize,
    chunk: usize,
) -> Vec<f32> {
    let (c1, c2, c3) = (
        (counts & 0xFF) as usize,
        ((counts >> 8) & 0xFF) as usize,
        ((counts >> 16) & 0xFF) as usize,
    );
    let chunk = chunk.max(1);
    let n_chunks = frames.div_ceil(chunk);
    let delta_base = bit + n_chunks * (c1 + c2);
    let stream = data.len() * 8;
    let mut bp = bit;
    let read = |bp: &mut usize, n: usize| -> i64 {
        if n == 0 {
            return 0;
        }
        let v = bits(data, *bp, n.min(32));
        *bp += n;
        v as i64
    };
    let offs: Vec<i64> = (0..n_chunks).map(|_| read(&mut bp, c1)).collect();
    let vals: Vec<i64> = (0..n_chunks).map(|_| read(&mut bp, c2)).collect();
    let mut out = vec![off; frames];
    for i in 0..n_chunks {
        let mut p = delta_base + offs[i] as usize;
        let mut value = vals[i];
        let mut inc = 0i64;
        for j in 0..chunk {
            let f = i * chunk + j;
            if f >= frames {
                break;
            }
            out[f] = value as f32 * qu + off;
            if j + 1 >= chunk {
                break;
            }
            let mut delta = read(&mut p, c3);
            let so = p;
            loop {
                let b = read(&mut p, 1);
                if b != 0 || p >= stream {
                    break;
                }
            }
            delta |= ((p - so - 1) as i64) << c3;
            if delta != 0 && read(&mut p, 1) == 1 {
                delta = -delta;
            }
            inc += delta;
            value += inc;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_read_across_bytes() {
        let d = [0b1010_1100u8, 0b0000_0011];
        assert_eq!(bits(&d, 2, 4), 0b1011);
        assert_eq!(bits(&d, 6, 4), 0b1110);
        assert_eq!(bits(&[0xFF; 8], 3, 32), u32::MAX);
    }

    #[test]
    fn anim_rows_lerp_and_wrap() {
        let tr = UvTrack {
            frames: vec![
                ([1., 0., 0., 0.], [1., 0., 0.5, 0.]),
                ([1., 0., 0.5, 0.], [1., 0., 1., 0.]),
            ],
        };
        let a = UvAnim { frames: 2, duration: 1., uv0: Some(tr), uv1: None };
        let r = a.rows(0.5);
        assert!((r[0][2] - 0.25).abs() < 1e-5);
        assert_eq!(r[1], UV_IDENTITY[1]);
    }
}
