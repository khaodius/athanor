//! GPU timestamps around a frame's passes, read back two frames later without waiting.

use anyhow::Result;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

/// Timestamps per frame; the spans between them are the passes.
pub const MARKS: usize = 10;
/// What each span between two marks covers.
pub const SPANS: [&str; MARKS - 1] = [
    "copies",
    "shadows",
    "depth",
    "opaque",
    "grass",
    "sky and water",
    "blended",
    "post",
    "overlay",
];
/// Passes whose pipeline statistics are counted: the depth-first pass and the opaque one.
pub const COUNTED: [&str; 2] = ["depth", "opaque"];
/// One frame in this many is counted.
const COUNT_EVERY: u64 = 32;
const COUNT_BYTES: usize = std::mem::size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>();
/// Frames whose timestamps can be in flight at once.
const SLOTS: usize = 2;

/// `N` marks a frame; the spans between them are timed.
pub struct GpuTimer<const N: usize> {
    heap: ID3D12QueryHeap,
    counters: ID3D12QueryHeap,
    readback: ID3D12Resource,
    /// Ticks per second, 0 until the queue's frequency is known.
    freq: u64,
    resolved: [bool; SLOTS],
    /// Whether the slot's frame counted its passes too.
    counted: [bool; SLOTS],
    /// Each span's milliseconds; the last entry is unused.
    sums: [f64; N],
    frames: u32,
    /// Triangles, vertices shaded and pixels shaded by each counted pass.
    counts: [[u64; 3]; COUNTED.len()],
    count_frames: u32,
}

impl<const N: usize> GpuTimer<N> {
    const COUNTS_AT: usize = SLOTS * N * 8;

    pub fn new(device: &ID3D12Device) -> Result<Self> {
        let bytes = (Self::COUNTS_AT + SLOTS * COUNTED.len() * COUNT_BYTES) as u64;
        // SAFETY: plain creation calls with valid descriptions.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: (SLOTS * N) as u32,
                    NodeMask: 0,
                },
                &mut heap,
            )?;
            let mut counters: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS,
                    Count: (SLOTS * COUNTED.len()) as u32,
                    NodeMask: 0,
                },
                &mut counters,
            )?;
            let mut readback: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_UNKNOWN,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: D3D12_RESOURCE_FLAG_NONE,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut readback,
            )?;
            Ok(Self {
                heap: heap.ok_or_else(|| anyhow::anyhow!("no timestamp query heap"))?,
                counters: counters.ok_or_else(|| anyhow::anyhow!("no statistics query heap"))?,
                readback: readback.ok_or_else(|| anyhow::anyhow!("no timestamp readback"))?,
                freq: 0,
                resolved: [false; SLOTS],
                counted: [false; SLOTS],
                sums: [0.; N],
                frames: 0,
                counts: Default::default(),
                count_frames: 0,
            })
        }
    }

    pub fn set_frequency(&mut self, ticks_per_second: u64) {
        self.freq = ticks_per_second;
    }

    /// Adds what `frame`'s slot measured last time, which has finished on the GPU by the time
    /// the frame two before this one has. Returns that frame's spans.
    pub fn collect(&mut self, frame: u64) -> Option<[f32; N]> {
        let slot = (frame % SLOTS as u64) as usize;
        if !std::mem::take(&mut self.resolved[slot]) || self.freq == 0 {
            return None;
        }
        let begin = slot * N * 8;
        let counted = std::mem::take(&mut self.counted[slot]);
        let counts_at = Self::COUNTS_AT + slot * COUNTED.len() * COUNT_BYTES;
        // From the slot's timestamps to the end of its counters: both lie in the buffer.
        let range = D3D12_RANGE { Begin: begin, End: counts_at + COUNTED.len() * COUNT_BYTES };
        let mut ptr = std::ptr::null_mut();
        // SAFETY: the readback buffer is mapped for the read and unmapped with nothing written;
        // the range lies inside it and the GPU has finished writing it.
        let t: [u64; N] = unsafe {
            if self.readback.Map(0, Some(&range), Some(&mut ptr)).is_err() {
                return None;
            }
            if counted {
                for (k, sum) in self.counts.iter_mut().enumerate() {
                    let c = std::ptr::read_unaligned(
                        ptr.cast::<u8>()
                            .add(counts_at + k * COUNT_BYTES)
                            .cast::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>(),
                    );
                    sum[0] += c.IAPrimitives;
                    sum[1] += c.VSInvocations;
                    sum[2] += c.PSInvocations;
                }
                self.count_frames += 1;
            }
            let t = std::ptr::read_unaligned(ptr.cast::<u8>().add(begin).cast::<[u64; N]>());
            self.readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            t
        };
        let ms = 1000. / self.freq as f64;
        let mut spans = [0f32; N];
        for k in 0..N - 1 {
            let d = t[k + 1].saturating_sub(t[k]) as f64 * ms;
            self.sums[k] += d;
            spans[k] = d as f32;
        }
        self.frames += 1;
        Some(spans)
    }

    /// Whether this frame counts its passes.
    pub fn counts(frame: u64) -> bool {
        frame % COUNT_EVERY == 5
    }

    /// Starts or ends counting pass `k` of [`COUNTED`]; call only in frames that count.
    ///
    /// # Safety
    /// `list` is an open direct command list.
    pub unsafe fn count(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        frame: u64,
        k: usize,
        on: bool,
    ) {
        let slot = (frame % SLOTS as u64) as usize;
        let i = (slot * COUNTED.len() + k) as u32;
        // SAFETY: per the caller; the index is inside the heap.
        unsafe {
            if on {
                list.BeginQuery(&self.counters, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, i);
            } else {
                list.EndQuery(&self.counters, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, i);
                self.counted[slot] = true;
            }
        }
    }

    /// # Safety
    /// `list` is an open direct command list.
    pub unsafe fn mark(&self, list: &ID3D12GraphicsCommandList, frame: u64, mark: usize) {
        let slot = (frame % SLOTS as u64) as usize;
        // SAFETY: per the caller; the index is inside the heap.
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, (slot * N + mark) as u32) };
    }

    /// Copies the frame's timestamps out once its marks are all recorded.
    ///
    /// # Safety
    /// As [`Self::mark`], with every mark of the frame recorded on `list`.
    pub unsafe fn resolve(&mut self, list: &ID3D12GraphicsCommandList, frame: u64) {
        let slot = (frame % SLOTS as u64) as usize;
        // SAFETY: per the caller; the range is inside the heap and the buffer.
        unsafe {
            list.ResolveQueryData(
                &self.heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                (slot * N) as u32,
                N as u32,
                &self.readback,
                (slot * N * 8) as u64,
            );
            if self.counted[slot] {
                list.ResolveQueryData(
                    &self.counters,
                    D3D12_QUERY_TYPE_PIPELINE_STATISTICS,
                    (slot * COUNTED.len()) as u32,
                    COUNTED.len() as u32,
                    &self.readback,
                    (Self::COUNTS_AT + slot * COUNTED.len() * COUNT_BYTES) as u64,
                );
            }
        }
        self.resolved[slot] = true;
    }

    /// Average milliseconds of each span since the last call, and the frames measured.
    pub fn take(&mut self) -> ([f32; N], u32) {
        let n = self.frames.max(1) as f64;
        let avg = self.sums.map(|s| (s / n) as f32);
        let frames = self.frames;
        self.sums = [0.; N];
        self.frames = 0;
        (avg, frames)
    }

    /// Average triangles, vertices shaded and pixels shaded of each counted pass since the last
    /// call; `None` when no frame was counted.
    pub fn take_counts(&mut self) -> Option<[[u64; 3]; COUNTED.len()]> {
        let n = std::mem::take(&mut self.count_frames) as u64;
        let c = std::mem::take(&mut self.counts);
        (n > 0).then(|| c.map(|p| p.map(|v| v / n)))
    }
}
