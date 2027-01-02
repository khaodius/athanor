//! Audio wave containers (`.awc`): the game's sound banks and streamed music, read as
//! CodeWalker's `AwcFile` reads them and decoded to 16-bit PCM.
//!
//! ```text
//! 0x00  u32 "ADAT"   u16 version   u16 flags   u32 stream count   u32 data offset
//!       [u16 first chunk per stream]                       when flags & 1
//!       stream count x u32: id (29 bits) | chunk count << 29
//!       for each stream, chunk count x u64: offset (28 bits) | size << 28 | type << 56
//! ```
//!
//! A plain bank holds one sound per stream: a `format` chunk (samples, rate, codec) and a
//! `data` chunk. A multichannel bank (flags & 4) holds one source stream whose `data` chunk is
//! cut into large blocks, each carrying every channel's share in 2048-byte pieces; the other
//! streams are its channels and carry no data of their own. Audio data, or the whole file, can
//! be encrypted with Rockstar's XXTEA variant and the audio key from `magic.dat`.
//!
//! Codecs: PCM (16-bit little-endian) and IMA ADPCM in 2048-byte blocks of 4088 samples.

use std::borrow::Cow;

pub const MAGIC: u32 = 0x5441_4441; // "ADAT"
const MAGIC_BE: u32 = 0x4144_4154;

const FLAG_CHUNK_INDICES: u16 = 1;
const FLAG_SINGLE_ENCRYPTED: u16 = 2;
const FLAG_MULTICHANNEL: u16 = 4;
const FLAG_MULTI_ENCRYPTED: u16 = 8;

/// Chunk types: the low byte of the Jenkins hash of their names.
pub mod chunk {
    pub const DATA: u8 = 0x55;
    pub const FORMAT: u8 = 0xFA;
    pub const ANIMATION: u8 = 0x5C;
    pub const PEAK: u8 = 0x36;
    pub const MIDI: u8 = 0x68;
    pub const GESTURE: u8 = 0x2B;
    pub const GRANULAR_GRAINS: u8 = 0x5A;
    pub const GRANULAR_LOOPS: u8 = 0xD9;
    pub const MARKERS: u8 = 0xBD;
    pub const STREAM_FORMAT: u8 = 0x48;
    pub const SEEK_TABLE: u8 = 0xA3;

    pub fn name(t: u8) -> &'static str {
        match t {
            DATA => "data",
            FORMAT => "format",
            ANIMATION => "animation",
            PEAK => "peak",
            MIDI => "midi",
            GESTURE => "gesture",
            GRANULAR_GRAINS => "granular grains",
            GRANULAR_LOOPS => "granular loops",
            MARKERS => "markers",
            STREAM_FORMAT => "stream format",
            SEEK_TABLE => "seek table",
            _ => "unknown",
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AwcError {
    #[error("not an audio wave container")]
    Magic,
    #[error("big-endian (console) containers are not supported")]
    BigEndian,
    #[error("the file is encrypted and the audio key is not loaded")]
    NeedKey,
    #[error("the container is cut short")]
    Short,
    #[error("codec {0} cannot be decoded")]
    Codec(u8),
    #[error("this stream holds no audio")]
    NoAudio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Pcm,
    Adpcm,
    Other(u8),
}

impl Codec {
    fn from(b: u8) -> Self {
        match b {
            0 => Codec::Pcm,
            4 => Codec::Adpcm,
            o => Codec::Other(o),
        }
    }

    pub fn label(self) -> Cow<'static, str> {
        match self {
            Codec::Pcm => "PCM".into(),
            Codec::Adpcm => "ADPCM".into(),
            Codec::Other(o) => format!("codec {o}").into(),
        }
    }
}

/// A chunk of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub kind: u8,
    pub offset: u32,
    pub size: u32,
}

/// Where a sound's encoded samples are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// A `data` chunk of its own.
    Data { offset: u32, size: u32 },
    /// Channel `channel` of the multichannel source stream.
    Channel { channel: u32 },
    /// No audio (a MIDI stream, or a source stream).
    None,
}

/// One stream: a sound, a channel of streamed music, MIDI, or the multichannel source.
#[derive(Debug, Clone)]
pub struct Stream {
    /// The 29-bit hash id; the top three bits of the name hash are lost.
    pub id: u32,
    pub chunks: Vec<Chunk>,
    pub codec: Codec,
    pub sample_rate: u32,
    pub samples: u32,
    /// Loop start in samples, -1 when it does not loop.
    pub loop_point: i32,
    pub headroom: i16,
    pub markers: u32,
    /// The stream holds a MIDI file, `(offset, size)`.
    pub midi: Option<(u32, u32)>,
    /// The multichannel source, whose data the channel streams share.
    pub is_source: bool,
    source: Source,
}

impl Stream {
    /// Length in seconds.
    pub fn seconds(&self) -> f32 {
        if self.sample_rate == 0 { 0.0 } else { self.samples as f32 / self.sample_rate as f32 }
    }

    /// Whether the stream holds audio that [`Awc::pcm`] can decode.
    pub fn has_audio(&self) -> bool {
        !matches!(self.source, Source::None)
    }

    /// The chunk of a kind.
    pub fn chunk(&self, kind: u8) -> Option<Chunk> {
        self.chunks.iter().copied().find(|c| c.kind == kind)
    }
}

/// The multichannel layout of a streamed bank.
#[derive(Debug, Clone, Default)]
struct Multi {
    data_offset: u32,
    data_size: u32,
    block_count: u32,
    block_size: u32,
    channels: u32,
}

/// An audio wave container.
#[derive(Debug, Clone)]
pub struct Awc<'a> {
    data: Cow<'a, [u8]>,
    pub version: u16,
    pub flags: u16,
    pub whole_file_encrypted: bool,
    pub streams: Vec<Stream>,
    multi: Option<Multi>,
    key: Option<[u32; 4]>,
}

#[inline]
fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes(s.try_into().unwrap()))
}
#[inline]
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}
#[inline]
fn i32_at(b: &[u8], at: usize) -> Option<i32> {
    u32_at(b, at).map(|v| v as i32)
}

/// Whether `data` looks like a container, plain or wholly encrypted (which cannot be told
/// without the key, so any word-aligned file counts).
pub fn is_awc(data: &[u8]) -> bool {
    u32_at(data, 0).is_some_and(|m| m == MAGIC || m == MAGIC_BE)
}

const DELTA: u32 = 0x9E37_79B9;

/// Rockstar's XXTEA, decrypting in place. A trailing partial word is left alone.
pub fn xxtea_decrypt(data: &mut [u8], key: &[u32; 4]) {
    let n = data.len() / 4;
    if n < 2 {
        return;
    }
    let mut v: Vec<u32> = data.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
    let rounds = 6 + 52 / n as u32;
    let mut sum = DELTA.wrapping_mul(rounds);
    let mut y = v[0];
    while sum != 0 {
        let e = (sum >> 2) & 3;
        for p in (0..n).rev() {
            let z = v[if p > 0 { p - 1 } else { n - 1 }];
            let mx = ((z >> 5) ^ (y << 2)).wrapping_add((y >> 3) ^ (z << 4))
                ^ (sum ^ y).wrapping_add(key[(p & 3) ^ e as usize] ^ z ^ 0x7B3A_207F);
            v[p] = v[p].wrapping_sub(mx);
            y = v[p];
        }
        sum = sum.wrapping_sub(DELTA);
    }
    for (c, w) in data.as_chunks_mut::<4>().0.iter_mut().zip(&v) {
        c.copy_from_slice(&w.to_le_bytes());
    }
}

/// Rockstar's XXTEA, encrypting in place.
pub fn xxtea_encrypt(data: &mut [u8], key: &[u32; 4]) {
    let n = data.len() / 4;
    if n < 2 {
        return;
    }
    let mut v: Vec<u32> = data.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
    let mut rounds = 6 + 52 / n;
    let mut sum = 0u32;
    let mut z = v[n - 1];
    while rounds > 0 {
        sum = sum.wrapping_add(DELTA);
        let e = (sum >> 2) & 3;
        for p in 0..n {
            let y = v[(p + 1) % n];
            let mx = ((z >> 5) ^ (y << 2)).wrapping_add((y >> 3) ^ (z << 4))
                ^ (sum ^ y).wrapping_add(key[(p & 3) ^ e as usize] ^ z ^ 0x7B3A_207F);
            v[p] = v[p].wrapping_add(mx);
            z = v[p];
        }
        rounds -= 1;
    }
    for (c, w) in data.as_chunks_mut::<4>().0.iter_mut().zip(&v) {
        c.copy_from_slice(&w.to_le_bytes());
    }
}

impl<'a> Awc<'a> {
    /// Reads a container. `key` is the audio key, needed only for encrypted files.
    pub fn parse(data: &'a [u8], key: Option<&[u32; 4]>) -> Result<Self, AwcError> {
        let mut data = Cow::Borrowed(data);
        let mut whole = false;
        match u32_at(&data, 0) {
            Some(MAGIC) => {}
            Some(MAGIC_BE) => return Err(AwcError::BigEndian),
            Some(_) if data.len().is_multiple_of(4) => {
                let k = key.ok_or(AwcError::NeedKey)?;
                let mut owned = data.into_owned();
                xxtea_decrypt(&mut owned, k);
                if u32_at(&owned, 0) != Some(MAGIC) {
                    return Err(AwcError::Magic);
                }
                data = Cow::Owned(owned);
                whole = true;
            }
            _ => return Err(AwcError::Magic),
        }
        let b: &[u8] = &data;
        let version = u16_at(b, 4).ok_or(AwcError::Short)?;
        let flags = u16_at(b, 6).ok_or(AwcError::Short)?;
        let count = u32_at(b, 8).ok_or(AwcError::Short)? as usize;
        if count > b.len() / 4 {
            return Err(AwcError::Short);
        }
        let mut at = 16 + if flags & FLAG_CHUNK_INDICES != 0 { count * 2 } else { 0 };
        let mut heads = Vec::with_capacity(count);
        for _ in 0..count {
            let raw = u32_at(b, at).ok_or(AwcError::Short)?;
            heads.push((raw & 0x1FFF_FFFF, raw >> 29));
            at += 4;
        }
        let mut streams = Vec::with_capacity(count);
        for (id, n) in heads {
            let mut chunks = Vec::with_capacity(n as usize);
            for _ in 0..n {
                let lo = u32_at(b, at).ok_or(AwcError::Short)? as u64;
                let hi = u32_at(b, at + 4).ok_or(AwcError::Short)? as u64;
                let raw = lo | hi << 32;
                chunks.push(Chunk {
                    kind: (raw >> 56) as u8,
                    size: ((raw >> 28) & 0x0FFF_FFFF) as u32,
                    offset: (raw & 0x0FFF_FFFF) as u32,
                });
                at += 8;
            }
            streams.push(Stream {
                id,
                chunks,
                codec: Codec::Pcm,
                sample_rate: 0,
                samples: 0,
                loop_point: -1,
                headroom: 0,
                markers: 0,
                midi: None,
                is_source: false,
                source: Source::None,
            });
        }

        let multi_flag = flags & FLAG_MULTICHANNEL != 0;
        let mut multi: Option<Multi> = None;
        let mut channel_formats: Vec<[u8; 16]> = Vec::new();
        for s in &mut streams {
            let data_chunk = s.chunk(chunk::DATA);
            if let Some(f) = s.chunk(chunk::FORMAT) {
                let o = f.offset as usize;
                s.samples = u32_at(b, o).unwrap_or(0);
                s.loop_point = i32_at(b, o + 4).unwrap_or(-1);
                s.sample_rate = u16_at(b, o + 8).unwrap_or(0) as u32;
                s.headroom = u16_at(b, o + 10).unwrap_or(0) as i16;
                s.codec = Codec::from(b.get(o + 19).copied().unwrap_or(0));
            }
            if let Some(m) = s.chunk(chunk::MARKERS) {
                s.markers = m.size / 16;
            }
            if let Some(m) = s.chunk(chunk::MIDI) {
                s.midi = Some((m.offset, m.size));
            }
            if multi_flag && let (Some(d), Some(sf)) = (data_chunk, s.chunk(chunk::STREAM_FORMAT)) {
                let o = sf.offset as usize;
                let channels = u32_at(b, o + 8).ok_or(AwcError::Short)?;
                let m = Multi {
                    data_offset: d.offset,
                    data_size: d.size,
                    block_count: u32_at(b, o).ok_or(AwcError::Short)?,
                    block_size: u32_at(b, o + 4).ok_or(AwcError::Short)?,
                    channels,
                };
                channel_formats.clear();
                for c in 0..channels as usize {
                    let p = o + 12 + c * 16;
                    let f: [u8; 16] = b.get(p..p + 16).ok_or(AwcError::Short)?.try_into().unwrap();
                    channel_formats.push(f);
                }
                s.is_source = true;
                multi = Some(m);
            } else if let Some(d) = data_chunk
                && s.midi.is_none()
            {
                s.source = Source::Data { offset: d.offset, size: d.size };
            }
        }
        if multi.is_some() {
            for s in streams.iter_mut().filter(|s| !s.is_source) {
                let found = channel_formats
                    .iter()
                    .position(|f| u32::from_le_bytes(f[0..4].try_into().unwrap()) == s.id);
                if let Some(c) = found {
                    let f = &channel_formats[c];
                    s.samples = u32::from_le_bytes(f[4..8].try_into().unwrap());
                    s.headroom = i16::from_le_bytes(f[8..10].try_into().unwrap());
                    s.sample_rate = u16::from_le_bytes(f[10..12].try_into().unwrap()) as u32;
                    s.codec = Codec::from(f[12]);
                    s.source = Source::Channel { channel: c as u32 };
                }
            }
        }
        Ok(Self {
            data,
            version,
            flags,
            whole_file_encrypted: whole,
            streams,
            multi,
            key: key.copied(),
        })
    }

    /// Whether the container is a multichannel (streamed) bank.
    pub fn is_multichannel(&self) -> bool {
        self.multi.is_some()
    }

    fn data_encrypted(&self, multi: bool) -> bool {
        !self.whole_file_encrypted
            && self.flags & if multi { FLAG_MULTI_ENCRYPTED } else { FLAG_SINGLE_ENCRYPTED } != 0
    }

    /// The bytes of a chunk, as stored.
    pub fn chunk_bytes(&self, c: Chunk) -> &[u8] {
        let (o, s) = (c.offset as usize, c.size as usize);
        self.data.get(o..o.saturating_add(s)).unwrap_or(&[])
    }

    /// The stream's encoded samples, decrypted.
    pub fn raw(&self, stream: usize) -> Result<Cow<'_, [u8]>, AwcError> {
        let s = self.streams.get(stream).ok_or(AwcError::NoAudio)?;
        match s.source {
            Source::None => Err(AwcError::NoAudio),
            Source::Data { offset, size } => {
                let bytes = self
                    .data
                    .get(offset as usize..offset as usize + size as usize)
                    .ok_or(AwcError::Short)?;
                if self.data_encrypted(false) {
                    let k = self.key.as_ref().ok_or(AwcError::NeedKey)?;
                    let mut v = bytes.to_vec();
                    xxtea_decrypt(&mut v, k);
                    Ok(Cow::Owned(v))
                } else {
                    Ok(Cow::Borrowed(bytes))
                }
            }
            Source::Channel { channel } => self.channel_data(channel).map(Cow::Owned),
        }
    }

    /// Gathers one channel's 2048-byte pieces from every block of the multichannel source.
    fn channel_data(&self, channel: u32) -> Result<Vec<u8>, AwcError> {
        let m = self.multi.as_ref().ok_or(AwcError::NoAudio)?;
        let all = self
            .data
            .get(m.data_offset as usize..(m.data_offset as usize + m.data_size as usize))
            .ok_or(AwcError::Short)?;
        let encrypted = self.data_encrypted(true);
        let key = if encrypted { Some(self.key.as_ref().ok_or(AwcError::NeedKey)?) } else { None };
        let bsize = m.block_size.max(1) as usize;
        let nch = m.channels as usize;
        let mut out = Vec::new();
        let mut scratch = Vec::new();
        for blk in 0..m.block_count as usize {
            let start = blk * bsize;
            if start >= all.len() {
                break;
            }
            let end = (start + bsize).min(all.len());
            let block: &[u8] = if let Some(k) = key {
                scratch.clear();
                scratch.extend_from_slice(&all[start..end]);
                xxtea_decrypt(&mut scratch, k);
                &scratch
            } else {
                &all[start..end]
            };
            // Channel headers: start block, block count, unused, sample count, unused x2.
            let mut counts = Vec::with_capacity(nch);
            for c in 0..nch {
                counts.push(u32_at(block, c * 24 + 4).ok_or(AwcError::Short)? as usize);
            }
            let mut p = nch * 24 + counts.iter().sum::<usize>() * 4;
            p += (0x800 - p % 0x800) % 0x800;
            for (c, &n) in counts.iter().enumerate() {
                let len = n * 2048;
                if c == channel as usize {
                    let piece = block.get(p..(p + len).min(block.len())).unwrap_or(&[]);
                    out.extend_from_slice(piece);
                    break;
                }
                p += len;
            }
        }
        Ok(out)
    }

    /// The stream decoded to 16-bit mono samples.
    pub fn pcm(&self, stream: usize) -> Result<Vec<i16>, AwcError> {
        let s = self.streams.get(stream).ok_or(AwcError::NoAudio)?;
        let raw = self.raw(stream)?;
        match s.codec {
            Codec::Pcm => {
                let n = (raw.len() / 2).min(if s.samples > 0 {
                    s.samples as usize
                } else {
                    usize::MAX
                });
                Ok(raw[..n * 2]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| i16::from_le_bytes([c[0], c[1]]))
                    .collect())
            }
            Codec::Adpcm => Ok(decode_adpcm(&raw, s.samples as usize)),
            Codec::Other(o) => Err(AwcError::Codec(o)),
        }
    }

    /// The stream as a mono 16-bit WAV file.
    pub fn wav(&self, stream: usize) -> Result<Vec<u8>, AwcError> {
        let s = &self.streams[stream.min(self.streams.len().saturating_sub(1))];
        let pcm = self.pcm(stream)?;
        Ok(wav(&pcm, 1, s.sample_rate.max(1)))
    }

    /// The MIDI file a stream carries.
    pub fn midi(&self, stream: usize) -> Option<&[u8]> {
        let (o, s) = self.streams.get(stream)?.midi?;
        self.data.get(o as usize..o as usize + s as usize)
    }
}

const IMA_INDEX: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const IMA_STEP: [i16; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Decodes the game's IMA ADPCM: 2048-byte blocks, each a 4-byte header (step index, unused,
/// predictor) and 2044 bytes of nibbles, low nibble first. Stops after `samples` samples
/// (0 decodes everything).
pub fn decode_adpcm(data: &[u8], samples: usize) -> Vec<i16> {
    let limit = if samples == 0 { data.len() * 2 } else { samples };
    let mut out = Vec::with_capacity(limit.min(data.len() * 2));
    for block in data.chunks(2048) {
        if out.len() >= limit || block.len() < 4 {
            break;
        }
        let mut index = (block[0] as i32).clamp(0, 88);
        let mut pred = i16::from_le_bytes([block[2], block[3]]) as i32;
        for &byte in &block[4..] {
            for nib in [byte & 0x0F, byte >> 4] {
                let step = IMA_STEP[index as usize] as i32;
                let mut diff = (((nib & 7) as i32 * 2 + 1) * step) >> 3;
                if nib & 8 != 0 {
                    diff = -diff;
                }
                pred = (pred + diff).clamp(-32768, 32767);
                index = (index + IMA_INDEX[nib as usize] as i32).clamp(0, 88);
                out.push(pred as i16);
            }
            if out.len() >= limit {
                break;
            }
        }
    }
    out.truncate(limit);
    out
}

/// A 16-bit PCM WAV file. `samples` are interleaved when `channels` > 1.
pub fn wav(samples: &[i16], channels: u16, rate: u32) -> Vec<u8> {
    let data_len = samples.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    // Little-endian hosts only (the build targets x86_64): the samples are already in order.
    out.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk_word(kind: u8, size: u32, offset: u32) -> u64 {
        (offset as u64 & 0x0FFF_FFFF) | ((size as u64 & 0x0FFF_FFFF) << 28) | ((kind as u64) << 56)
    }

    /// A one-stream bank with a PCM sound.
    fn pcm_bank(samples: &[i16]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&MAGIC.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&0xFF00u16.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&(0x0123_4567u32 | 2 << 29).to_le_bytes());
        let fmt_at = 16 + 4 + 16;
        let data_at = fmt_at + 20 + 12; // 16-aligned
        b.extend_from_slice(&chunk_word(chunk::FORMAT, 20, fmt_at as u32).to_le_bytes());
        b.extend_from_slice(
            &chunk_word(chunk::DATA, samples.len() as u32 * 2, data_at as u32).to_le_bytes(),
        );
        b.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        b.extend_from_slice(&(-1i32).to_le_bytes());
        b.extend_from_slice(&22050u16.to_le_bytes());
        b.extend_from_slice(&0i16.to_le_bytes());
        b.extend_from_slice(&[0; 7]);
        b.push(0); // PCM
        b.resize(data_at, 0);
        b.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        b
    }

    #[test]
    fn pcm_stream() {
        let s = [0i16, 1000, -1000, 32767, -32768];
        let bank = pcm_bank(&s);
        let a = Awc::parse(&bank, None).unwrap();
        assert_eq!(a.streams.len(), 1);
        let st = &a.streams[0];
        assert_eq!(
            (st.id, st.sample_rate, st.samples, st.codec),
            (0x0123_4567, 22050, 5, Codec::Pcm)
        );
        assert_eq!(a.pcm(0).unwrap(), s);
        let w = a.wav(0).unwrap();
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(w.len(), 44 + 10);
    }

    #[test]
    fn whole_file_encryption() {
        let key = [0x1111_2222, 0x3333_4444, 0x5555_6666, 0x7777_8888];
        let mut bank = pcm_bank(&[1, 2, 3, 4]);
        bank.resize(bank.len().next_multiple_of(4), 0);
        let plain = bank.clone();
        xxtea_encrypt(&mut bank, &key);
        assert_ne!(bank, plain);
        assert_eq!(Awc::parse(&bank, None).unwrap_err(), AwcError::NeedKey);
        let a = Awc::parse(&bank, Some(&key)).unwrap();
        assert!(a.whole_file_encrypted);
        assert_eq!(a.pcm(0).unwrap(), [1, 2, 3, 4]);
    }

    #[test]
    fn adpcm_silence_and_limits() {
        // A block of zero nibbles from predictor 0 decays around zero; length is capped.
        let mut block = vec![0u8; 2048];
        block[2..4].copy_from_slice(&100i16.to_le_bytes());
        let pcm = decode_adpcm(&block, 100);
        assert_eq!(pcm.len(), 100);
        assert_eq!(pcm[0], 100);
        assert_eq!(decode_adpcm(&block, 0).len(), 4088);
    }
}
