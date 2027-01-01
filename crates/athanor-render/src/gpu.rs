//! GPU resources for streamed content: a shader-visible descriptor heap with a free list, a
//! staging ring for uploads, and default-heap buffers and textures filled from it.
//!
//! Streamed models and textures are filled on the GPU's copy queue ([`CopyQueue`]); the small
//! uploads a frame makes for itself are recorded on its own command list. The render thread
//! waits for every frame to finish before reusing its allocator, so the staging ring is free
//! again at the start of each frame and needs no fences of its own.

use anyhow::{Result, anyhow};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::device::{release_barrier, transition};

/// Shader-visible CBV/SRV/UAV descriptors, handed out one at a time.
pub struct Descriptors {
    pub heap: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    free: Vec<u32>,
    next: u32,
    capacity: u32,
}

/// Views kept back from streamed content, or a sixteenth of a small heap: fewer than
/// [`Descriptors::excess`] starts at, so eviction begins before streaming stops.
const RESERVE: u32 = 4096;

impl Descriptors {
    pub fn new(device: &ID3D12Device, capacity: u32) -> Result<Self> {
        // SAFETY: plain heap creation and queries.
        unsafe {
            let heap: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: capacity,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let gpu = heap.GetGPUDescriptorHandleForHeapStart().ptr;
            let step =
                device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            Ok(Self { heap, cpu, gpu, step, free: Vec::new(), next: 0, capacity })
        }
    }

    pub fn alloc(&mut self) -> Option<u32> {
        if let Some(i) = self.free.pop() {
            return Some(i);
        }
        (self.next < self.capacity).then(|| {
            self.next += 1;
            self.next - 1
        })
    }

    /// A view for streamed content, which can do without: none once few are left,
    /// which the frame's own targets need.
    pub fn alloc_streamed(&mut self) -> Option<u32> {
        let kept = RESERVE.min(self.capacity / 16);
        (self.used() + kept < self.capacity).then(|| self.alloc()).flatten()
    }

    /// Views in use.
    pub fn used(&self) -> u32 {
        self.next - self.free.len() as u32
    }

    /// How many views are to be freed for streaming to go on: none until an eighth is left,
    /// then back to a quarter.
    pub fn excess(&self) -> usize {
        let (used, all) = (self.used(), self.capacity);
        if used > all - all / 8 { (used - (all - all / 4)) as usize } else { 0 }
    }

    pub fn release(&mut self, i: u32) {
        self.free.push(i);
    }

    pub fn cpu(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + (i * self.step) as usize }
    }

    pub fn gpu(&self, i: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu + (i * self.step) as u64 }
    }
}

/// Streamed buffers and textures are placed in large heaps this module hands out itself,
/// instead of each being a committed resource of its own. A committed resource is a video
/// memory allocation of the driver's: freeing tens of thousands of them, as flying over a
/// project of thousands of map files does, kept the driver busy for seconds a batch, the frees
/// fell further and further behind, and video memory filled with resources already let go
/// until the driver hung. A placed resource frees by handing its range back here, which costs
/// nothing; a heap goes back to the driver only once empty, and one spare is kept.
const HEAP_BYTES: u64 = 256 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PoolKind {
    Buffers,
    Textures,
    Upload,
}

struct HeapBlock {
    heap: ID3D12Heap,
    /// Free ranges by offset: their lengths.
    free: std::collections::BTreeMap<u64, u64>,
    used: u64,
}

struct PoolInner {
    heaps: Vec<Option<HeapBlock>>,
}

struct Pool {
    device: ID3D12Device,
    kind: PoolKind,
    inner: std::sync::Mutex<PoolInner>,
    heap_bytes: std::sync::atomic::AtomicU64,
    used_bytes: std::sync::atomic::AtomicU64,
}

// SAFETY: the device and heaps are free-threaded; the ranges are behind the mutex.
unsafe impl Send for Pool {}
// SAFETY: as above.
unsafe impl Sync for Pool {}

impl Pool {
    fn heap_desc(&self) -> D3D12_HEAP_DESC {
        let (ty, flags) = match self.kind {
            PoolKind::Buffers => (D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS),
            PoolKind::Textures => {
                (D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES)
            }
            PoolKind::Upload => (D3D12_HEAP_TYPE_UPLOAD, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS),
        };
        D3D12_HEAP_DESC {
            SizeInBytes: HEAP_BYTES,
            Properties: D3D12_HEAP_PROPERTIES { Type: ty, ..Default::default() },
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: flags,
        }
    }

    /// A range of `len` bytes at `align`: its heap, the heap's index and the offset.
    fn alloc(&self, len: u64, align: u64) -> Option<(ID3D12Heap, u32, u64)> {
        use std::sync::atomic::Ordering;
        if len > HEAP_BYTES {
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let fit = |b: &mut HeapBlock| -> Option<u64> {
            let (off, l, start) = b.free.iter().find_map(|(&off, &l)| {
                let start = off.next_multiple_of(align);
                (start + len <= off + l).then_some((off, l, start))
            })?;
            b.free.remove(&off);
            if start > off {
                b.free.insert(off, start - off);
            }
            if start + len < off + l {
                b.free.insert(start + len, off + l - start - len);
            }
            b.used += len;
            Some(start)
        };
        for (i, b) in g.heaps.iter_mut().enumerate() {
            if let Some(b) = b
                && let Some(off) = fit(b)
            {
                self.used_bytes.fetch_add(len, Ordering::Relaxed);
                return Some((b.heap.clone(), i as u32, off));
            }
        }
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: a plain heap creation from a local description.
        unsafe { self.device.CreateHeap(&self.heap_desc(), &mut heap) }.ok()?;
        let mut b =
            HeapBlock { heap: heap?, free: std::iter::once((0, HEAP_BYTES)).collect(), used: 0 };
        let off = fit(&mut b)?;
        let h = b.heap.clone();
        self.heap_bytes.fetch_add(HEAP_BYTES, Ordering::Relaxed);
        self.used_bytes.fetch_add(len, Ordering::Relaxed);
        let i = match g.heaps.iter().position(Option::is_none) {
            Some(i) => {
                g.heaps[i] = Some(b);
                i
            }
            None => {
                g.heaps.push(Some(b));
                g.heaps.len() - 1
            }
        };
        Some((h, i as u32, off))
    }

    fn free(&self, heap: u32, off: u64, len: u64) {
        use std::sync::atomic::Ordering;
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(Some(b)) = g.heaps.get_mut(heap as usize) else { return };
        b.used -= len;
        let (mut start, mut end) = (off, off + len);
        if let Some((&p, &pl)) = b.free.range(..off).next_back()
            && p + pl == off
        {
            b.free.remove(&p);
            start = p;
        }
        if let Some(&nl) = b.free.get(&end) {
            b.free.remove(&end);
            end += nl;
        }
        b.free.insert(start, end - start);
        self.used_bytes.fetch_sub(len, Ordering::Relaxed);
        // An empty heap goes back to the driver when another empty one is kept already.
        if b.used == 0 {
            let empty = g.heaps.iter().flatten().filter(|b| b.used == 0).count();
            if empty > 1 {
                g.heaps[heap as usize] = None;
                self.heap_bytes.fetch_sub(HEAP_BYTES, Ordering::Relaxed);
            }
        }
    }
}

/// One device's pools.
struct Pools {
    buffers: Pool,
    textures: Pool,
    upload: Pool,
    meshes: MeshArena,
}

/// Mesh buffers share large buffers, a range each on 256-byte alignment: a buffer of its own
/// takes a whole 64 KB page however small, and a FiveM folder's thousands of small props
/// took gigabytes that way, which the model budget then had to free and load again.
const ARENA_BYTES: u64 = 32 << 20;
/// Meshes larger than this keep a buffer of their own.
const ARENA_MAX: u64 = 1 << 20;
const ARENA_ALIGN: u64 = 256;

struct ArenaBlock {
    buf: GpuRes,
    free: std::collections::BTreeMap<u64, u64>,
    used: u64,
}

#[derive(Default)]
struct MeshArena {
    blocks: std::sync::Mutex<Vec<Option<ArenaBlock>>>,
}

const MESH_STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER.0 | D3D12_RESOURCE_STATE_INDEX_BUFFER.0,
);

impl MeshArena {
    /// A range of `len` bytes: its block's buffer, the block and the offset.
    fn alloc(&self, device: &ID3D12Device, len: u64) -> Option<(ID3D12Resource, u32, u64)> {
        let len = len.max(1).next_multiple_of(ARENA_ALIGN);
        let mut g = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        let fit = |b: &mut ArenaBlock| -> Option<u64> {
            let (&off, &l) = b.free.iter().find(|(_, l)| **l >= len)?;
            b.free.remove(&off);
            if l > len {
                b.free.insert(off + len, l - len);
            }
            b.used += len;
            Some(off)
        };
        for (i, b) in g.iter_mut().enumerate() {
            if let Some(b) = b
                && let Some(off) = fit(b)
            {
                return Some(((*b.buf).clone(), i as u32, off));
            }
        }
        let (buf, _) = placed(
            device,
            PoolKind::Buffers,
            &buffer_desc(ARENA_BYTES),
            D3D12_RESOURCE_STATE_COMMON,
        )
        .ok()?;
        let mut b = ArenaBlock { buf, free: std::iter::once((0, ARENA_BYTES)).collect(), used: 0 };
        let off = fit(&mut b)?;
        let res = (*b.buf).clone();
        let i = match g.iter().position(Option::is_none) {
            Some(i) => {
                g[i] = Some(b);
                i
            }
            None => {
                g.push(Some(b));
                g.len() - 1
            }
        };
        Some((res, i as u32, off))
    }

    fn free(&self, block: u32, off: u64, len: u64) {
        let len = len.max(1).next_multiple_of(ARENA_ALIGN);
        let dead;
        {
            let mut g = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
            let Some(Some(b)) = g.get_mut(block as usize) else { return };
            b.used -= len;
            let (mut start, mut end) = (off, off + len);
            if let Some((&p, &pl)) = b.free.range(..off).next_back()
                && p + pl == off
            {
                b.free.remove(&p);
                start = p;
            }
            if let Some(&nl) = b.free.get(&end) {
                b.free.remove(&end);
                end += nl;
            }
            b.free.insert(start, end - start);
            // An empty block goes, unless it is the only one.
            let empty = g.iter().flatten().filter(|b| b.used == 0).count();
            let b = g[block as usize].as_ref().unwrap();
            dead = if b.used == 0 && empty > 1 { g[block as usize].take() } else { None };
        }
        // Its buffer's own range goes back to the heap pool outside this lock.
        drop(dead);
    }
}

type PoolMap = std::sync::Mutex<Vec<(usize, std::sync::Arc<Pools>)>>;
static ALL_POOLS: std::sync::OnceLock<PoolMap> = std::sync::OnceLock::new();

/// Forgets a device's pools, which hold the device: a closed model viewer's device and heaps
/// stayed otherwise.
pub fn release_pools(device: &ID3D12Device) {
    use windows::core::Interface;
    let key = device.as_raw() as usize;
    let gone: Vec<_> = {
        let mut all =
            ALL_POOLS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        all.extract_if(.., |(k, _)| *k == key).collect()
    };
    // The shared mesh buffers hold the pools through their own ranges: let them go.
    for (_, p) in &gone {
        let blocks =
            std::mem::take(&mut *p.meshes.blocks.lock().unwrap_or_else(|e| e.into_inner()));
        drop(blocks);
    }
    drop(gone);
}

fn pools(device: &ID3D12Device) -> std::sync::Arc<Pools> {
    use windows::core::Interface;
    let key = device.as_raw() as usize;
    let mut all = ALL_POOLS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, p)) = all.iter().find(|(k, _)| *k == key) {
        return p.clone();
    }
    let pool = |kind| Pool {
        device: device.clone(),
        kind,
        inner: std::sync::Mutex::new(PoolInner { heaps: Vec::new() }),
        heap_bytes: Default::default(),
        used_bytes: Default::default(),
    };
    let p = std::sync::Arc::new(Pools {
        buffers: pool(PoolKind::Buffers),
        textures: pool(PoolKind::Textures),
        upload: pool(PoolKind::Upload),
        meshes: MeshArena::default(),
    });
    all.push((key, p.clone()));
    p
}

/// The video memory heaps the pools hold and the bytes placed in them, for the log: buffers,
/// textures and upload memory, each (held, used).
pub fn pool_stats(device: &ID3D12Device) -> [(u64, u64); 3] {
    use std::sync::atomic::Ordering;
    let p = pools(device);
    [&p.buffers, &p.textures, &p.upload]
        .map(|q| (q.heap_bytes.load(Ordering::Relaxed), q.used_bytes.load(Ordering::Relaxed)))
}

/// A resource that may be placed in a pool's heap: dropping it frees its range. Derefs to the
/// resource.
pub struct GpuRes {
    res: std::mem::ManuallyDrop<ID3D12Resource>,
    range: Option<(std::sync::Arc<Pools>, PoolKind, u32, u64, u64)>,
    /// A range of a shared mesh buffer: the pools, the block, the offset and the length.
    slice: Option<(std::sync::Arc<Pools>, u32, u64, u64)>,
}

impl GpuRes {
    /// Its GPU address: the shared buffer's plus the offset for a range of one.
    pub fn va(&self) -> u64 {
        // SAFETY: a query on a live resource.
        let base = unsafe { self.res.GetGPUVirtualAddress() };
        base + self.slice.as_ref().map_or(0, |s| s.2)
    }
}

// SAFETY: D3D12 resources are free-threaded; the pools lock their ranges.
unsafe impl Send for GpuRes {}
// SAFETY: as above.
unsafe impl Sync for GpuRes {}

impl std::ops::Deref for GpuRes {
    type Target = ID3D12Resource;
    fn deref(&self) -> &ID3D12Resource {
        &self.res
    }
}

impl From<ID3D12Resource> for GpuRes {
    fn from(res: ID3D12Resource) -> Self {
        Self { res: std::mem::ManuallyDrop::new(res), range: None, slice: None }
    }
}

impl Drop for GpuRes {
    fn drop(&mut self) {
        // SAFETY: dropped once, here, before its memory is handed out again.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.res) };
        if let Some((p, kind, heap, off, len)) = self.range.take() {
            let pool = match kind {
                PoolKind::Buffers => &p.buffers,
                PoolKind::Textures => &p.textures,
                PoolKind::Upload => &p.upload,
            };
            pool.free(heap, off, len);
        }
        if let Some((p, block, off, len)) = self.slice.take() {
            p.meshes.free(block, off, len);
        }
    }
}

/// A resource placed in one of the device's pools, or committed when it is too big for a
/// heap. Returns the resource and the video memory it takes.
fn placed(
    device: &ID3D12Device,
    kind: PoolKind,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Result<(GpuRes, u64)> {
    let mut desc = *desc;
    // SAFETY: size queries for valid descriptions.
    let mut info = unsafe { device.GetResourceAllocationInfo(0, std::slice::from_ref(&desc)) };
    if kind == PoolKind::Textures {
        // Small textures can sit on 4 KB instead of 64 KB when the driver allows it.
        let mut small = desc;
        small.Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT as u64;
        // SAFETY: as above.
        let i = unsafe { device.GetResourceAllocationInfo(0, std::slice::from_ref(&small)) };
        if i.Alignment == small.Alignment {
            desc = small;
            info = i;
        }
    }
    let p = pools(device);
    let pool = match kind {
        PoolKind::Buffers => &p.buffers,
        PoolKind::Textures => &p.textures,
        PoolKind::Upload => &p.upload,
    };
    let (size, align) = (info.SizeInBytes.max(1), info.Alignment.max(4096));
    if let Some((heap, i, off)) = pool.alloc(size, align) {
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: the range is this resource's alone until it is dropped.
        let made = unsafe { device.CreatePlacedResource(&heap, off, &desc, state, None, &mut res) };
        match (made, res) {
            (Ok(()), Some(res)) => {
                return Ok((
                    GpuRes {
                        res: std::mem::ManuallyDrop::new(res),
                        range: Some((p.clone(), kind, i, off, size)),
                        slice: None,
                    },
                    size,
                ));
            }
            _ => pool.free(i, off, size),
        }
    }
    let heap = match kind {
        PoolKind::Upload => D3D12_HEAP_TYPE_UPLOAD,
        _ => D3D12_HEAP_TYPE_DEFAULT,
    };
    desc.Alignment = 0;
    Ok((committed(device, heap, &desc, state)?.into(), size))
}

fn committed(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource> {
    let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: descriptors are locals that outlive the call.
    unsafe {
        device.CreateCommittedResource(
            &props,
            D3D12_HEAP_FLAG_NONE,
            desc,
            state,
            None,
            &mut res,
        )?;
    }
    res.ok_or_else(|| anyhow!("no resource"))
}

fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    }
}

/// A mapped upload buffer, filled front to back during a frame and reset after it.
pub struct Staging {
    buffer: ID3D12Resource,
    ptr: *mut u8,
    size: u64,
    used: u64,
    /// One-off buffers for uploads bigger than the ring, freed with the frame.
    oversize: Vec<ID3D12Resource>,
}

// SAFETY: the mapping is only touched by the render thread that owns the staging buffer.
unsafe impl Send for Staging {}

impl Staging {
    pub fn new(device: &ID3D12Device, size: u64) -> Result<Self> {
        let buffer = committed(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            &buffer_desc(size),
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let mut ptr = std::ptr::null_mut();
        // SAFETY: upload heaps stay mapped for their lifetime.
        unsafe { buffer.Map(0, None, Some(&mut ptr))? };
        Ok(Self { buffer, ptr: ptr.cast(), size, used: 0, oversize: Vec::new() })
    }

    pub fn reset(&mut self) {
        self.used = 0;
        self.oversize.clear();
    }

    /// Room for `len` bytes at `align`: the buffer, the offset, and the bytes to fill.
    pub fn alloc(
        &mut self,
        device: &ID3D12Device,
        len: u64,
        align: u64,
    ) -> Result<(ID3D12Resource, u64, &mut [u8])> {
        let start = self.used.div_ceil(align) * align;
        if start + len <= self.size {
            self.used = start + len;
            // SAFETY: the range is inside the mapped buffer and handed out once per frame.
            let s = unsafe {
                std::slice::from_raw_parts_mut(self.ptr.add(start as usize), len as usize)
            };
            return Ok((self.buffer.clone(), start, s));
        }
        let b = committed(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            &buffer_desc(len),
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let mut ptr = std::ptr::null_mut();
        // SAFETY: as above, for a buffer of exactly `len` bytes.
        unsafe { b.Map(0, None, Some(&mut ptr))? };
        self.oversize.push(b.clone());
        // SAFETY: the buffer lives in `oversize` until the frame is done.
        let s = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), len as usize) };
        Ok((b, 0, s))
    }
}

/// A buffer in video memory, filled through the staging ring.
pub fn upload_buffer(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    staging: &mut Staging,
    bytes: &[u8],
    final_state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource> {
    let dst = committed(
        device,
        D3D12_HEAP_TYPE_DEFAULT,
        &buffer_desc(bytes.len() as u64),
        D3D12_RESOURCE_STATE_COMMON,
    )?;
    let (src, offset, s) = staging.alloc(device, bytes.len() as u64, 16)?;
    s.copy_from_slice(bytes);
    // SAFETY: both buffers live until the frame completes; buffers decay to COMMON and promote
    // to COPY_DEST implicitly.
    unsafe {
        list.CopyBufferRegion(&dst, 0, &src, offset, bytes.len() as u64);
        let b = transition(&dst, D3D12_RESOURCE_STATE_COPY_DEST, final_state);
        list.ResourceBarrier(std::slice::from_ref(&b));
        release_barrier(b);
    }
    Ok(dst)
}

/// A mip as it lies in a texture's source bytes.
pub struct SourceMip<'a> {
    pub row_pitch: u32,
    pub rows: u32,
    pub bytes: &'a [u8],
}

/// A 2D texture in video memory with its mips, filled through the staging ring.
pub fn upload_texture(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    staging: &mut Staging,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
    mips: &[SourceMip<'_>],
) -> Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: width as u64,
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: mips.len() as u16,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let tex = committed(device, D3D12_HEAP_TYPE_DEFAULT, &desc, D3D12_RESOURCE_STATE_COPY_DEST)?;
    let n = mips.len();
    let mut layouts = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
    let mut rows = vec![0u32; n];
    let mut row_bytes = vec![0u64; n];
    let mut total = 0u64;
    // SAFETY: the output arrays hold `n` entries each.
    unsafe {
        device.GetCopyableFootprints(
            &desc,
            0,
            n as u32,
            0,
            Some(layouts.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            Some(row_bytes.as_mut_ptr()),
            Some(&mut total),
        );
    }
    let (src, base, s) =
        staging.alloc(device, total, D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64)?;
    fill_mips(s, mips, &layouts, &rows, &row_bytes);
    for (i, l) in layouts.iter().enumerate() {
        let mut fp = *l;
        fp.Offset += base;
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        let srcl = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(src.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
        };
        // SAFETY: both locations reference live resources for the duration of the call.
        unsafe { list.CopyTextureRegion(&dst, 0, 0, 0, &srcl, None) };
        drop(std::mem::ManuallyDrop::into_inner(dst.pResource));
        drop(std::mem::ManuallyDrop::into_inner(srcl.pResource));
    }
    // SAFETY: a transition of a live texture.
    unsafe {
        let b = transition(
            &tex,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        );
        list.ResourceBarrier(std::slice::from_ref(&b));
        release_barrier(b);
    }
    Ok(tex)
}

/// Writes a 2D shader resource view of `tex` into descriptor `slot`.
pub fn texture_view(
    device: &ID3D12Device,
    heap: &Descriptors,
    slot: u32,
    tex: &ID3D12Resource,
    format: DXGI_FORMAT,
    mips: u32,
) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: mips,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    };
    // SAFETY: the descriptor slot belongs to `heap` and the texture is live.
    unsafe { device.CreateShaderResourceView(tex, Some(&desc), heap.cpu(slot)) };
}

/// The device, for creating resources on worker threads: D3D12 devices are free-threaded.
#[derive(Clone)]
pub struct SharedDevice(pub ID3D12Device);

// SAFETY: ID3D12Device's creation methods may be called from any thread.
unsafe impl Send for SharedDevice {}
// SAFETY: as above.
unsafe impl Sync for SharedDevice {}

/// A mapped upload buffer of its own, filled on a worker thread.
fn filled_upload(device: &ID3D12Device, len: u64, fill: impl FnOnce(&mut [u8])) -> Result<GpuRes> {
    let (b, _) =
        placed(device, PoolKind::Upload, &buffer_desc(len), D3D12_RESOURCE_STATE_GENERIC_READ)?;
    let mut ptr = std::ptr::null_mut();
    // SAFETY: an upload buffer of exactly `len` bytes, mapped only here and unmapped after.
    unsafe {
        b.Map(0, None, Some(&mut ptr))?;
        fill(std::slice::from_raw_parts_mut(ptr.cast::<u8>(), len as usize));
        b.Unmap(0, None);
    }
    Ok(b)
}

/// A buffer created and filled off the render thread: recording it is one copy and a barrier.
pub struct PreparedBuffer {
    pub dst: GpuRes,
    src: GpuRes,
    len: u64,
    final_state: D3D12_RESOURCE_STATES,
}

// SAFETY: plain D3D12 resources, used by one thread at a time.
unsafe impl Send for PreparedBuffer {}

impl PreparedBuffer {
    pub fn new(
        device: &ID3D12Device,
        len: u64,
        final_state: D3D12_RESOURCE_STATES,
        fill: impl FnOnce(&mut [u8]),
    ) -> Result<Self> {
        let (dst, _) =
            placed(device, PoolKind::Buffers, &buffer_desc(len), D3D12_RESOURCE_STATE_COMMON)?;
        let src = filled_upload(device, len, fill)?;
        Ok(Self { dst, src, len, final_state })
    }

    /// A mesh's vertex and index buffer: a range of a shared buffer when small, which other
    /// ranges may be drawn from while this one is filled. Recorded on a [`CopyQueue`] only.
    pub fn mesh(device: &ID3D12Device, len: u64, fill: impl FnOnce(&mut [u8])) -> Result<Self> {
        if len <= ARENA_MAX {
            let p = pools(device);
            if let Some((res, block, off)) = p.meshes.alloc(device, len) {
                let dst = GpuRes {
                    res: std::mem::ManuallyDrop::new(res),
                    range: None,
                    slice: Some((p.clone(), block, off, len)),
                };
                let src = filled_upload(device, len, fill)?;
                return Ok(Self { dst, src, len, final_state: MESH_STATE });
            }
        }
        Self::new(device, len, MESH_STATE, fill)
    }

    pub fn bytes(&self) -> u64 {
        self.len
    }

    /// The video memory the buffer takes: a buffer of its own is placed on 64 KB pages, so a
    /// small mesh costs a whole page, which its byte length does not show; a range of a
    /// shared one costs its length on 256 bytes.
    pub fn alloc_bytes(&self) -> u64 {
        if self.dst.slice.is_some() {
            return self.len.max(1).next_multiple_of(ARENA_ALIGN);
        }
        self.len.max(1).next_multiple_of(64 << 10)
    }

    /// Records the copy on a [`CopyQueue`]'s list; returns the buffer and the upload buffer,
    /// which must live until the list has run.
    pub fn record_copy(self, list: &ID3D12GraphicsCommandList) -> (GpuRes, GpuRes) {
        let off = self.dst.slice.as_ref().map_or(0, |s| s.2);
        // SAFETY: both buffers are live and the range is this buffer's; buffers promote from
        // COMMON to COPY_DEST and decay back once the list has run.
        unsafe { list.CopyBufferRegion(&*self.dst, off, &*self.src, 0, self.len) };
        (self.dst, self.src)
    }

    /// Records the copy on a direct list; returns the upload buffer, which must live until the
    /// list has run.
    pub fn record(self, list: &ID3D12GraphicsCommandList) -> (GpuRes, GpuRes) {
        debug_assert!(self.dst.slice.is_none());
        // SAFETY: both buffers are live; buffers decay to COMMON and promote to COPY_DEST.
        unsafe {
            list.CopyBufferRegion(&*self.dst, 0, &*self.src, 0, self.len);
            let b = transition(&self.dst, D3D12_RESOURCE_STATE_COPY_DEST, self.final_state);
            list.ResourceBarrier(std::slice::from_ref(&b));
            release_barrier(b);
        }
        (self.dst, self.src)
    }
}

/// A texture created and filled off the render thread.
pub struct PreparedTexture {
    pub tex: GpuRes,
    src: GpuRes,
    layouts: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    pub format: DXGI_FORMAT,
    total: u64,
    /// The video memory the texture takes, alignment included.
    alloc: u64,
}

// SAFETY: as for PreparedBuffer.
unsafe impl Send for PreparedTexture {}

impl PreparedTexture {
    pub fn new(
        device: &ID3D12Device,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
        mips: &[SourceMip<'_>],
    ) -> Result<Self> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: width as u64,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: mips.len() as u16,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let (tex, alloc) = placed(device, PoolKind::Textures, &desc, D3D12_RESOURCE_STATE_COMMON)?;
        let n = mips.len();
        let mut layouts = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
        let mut rows = vec![0u32; n];
        let mut row_bytes = vec![0u64; n];
        let mut total = 0u64;
        // SAFETY: the output arrays hold `n` entries each.
        unsafe {
            device.GetCopyableFootprints(
                &desc,
                0,
                n as u32,
                0,
                Some(layouts.as_mut_ptr()),
                Some(rows.as_mut_ptr()),
                Some(row_bytes.as_mut_ptr()),
                Some(&mut total),
            );
        }
        let src =
            filled_upload(device, total, |s| fill_mips(s, mips, &layouts, &rows, &row_bytes))?;
        Ok(Self { tex, src, layouts, format, total, alloc })
    }

    pub fn bytes(&self) -> u64 {
        self.total
    }

    pub fn alloc_bytes(&self) -> u64 {
        self.alloc
    }

    pub fn mips(&self) -> u32 {
        self.layouts.len() as u32
    }

    /// Records the copies on a [`CopyQueue`]'s list; returns the texture and the upload
    /// buffer, which must live until the list has run. The texture is left in COMMON, from
    /// which a draw sampling it promotes it by itself.
    pub fn record_copy(self, list: &ID3D12GraphicsCommandList) -> (GpuRes, GpuRes) {
        self.copy_mips(list);
        (self.tex, self.src)
    }

    fn copy_mips(&self, list: &ID3D12GraphicsCommandList) {
        for (i, l) in self.layouts.iter().enumerate() {
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some((*self.tex).clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
            };
            let srcl = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some((*self.src).clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *l },
            };
            // SAFETY: both locations reference live resources for the duration of the call.
            unsafe { list.CopyTextureRegion(&dst, 0, 0, 0, &srcl, None) };
            drop(std::mem::ManuallyDrop::into_inner(dst.pResource));
            drop(std::mem::ManuallyDrop::into_inner(srcl.pResource));
        }
    }

    /// Records the copies on a direct list; returns the texture and the upload buffer, which
    /// must live until the list has run.
    pub fn record(self, list: &ID3D12GraphicsCommandList) -> (GpuRes, GpuRes) {
        self.copy_mips(list);
        // SAFETY: a transition of a live texture.
        unsafe {
            let b = transition(
                &self.tex,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            );
            list.ResourceBarrier(std::slice::from_ref(&b));
            release_barrier(b);
        }
        (self.tex, self.src)
    }
}

/// Writes each mip's rows into an upload buffer laid out as `layouts`. What the source lacks,
/// a short row or missing rows, is written as zeros: upload memory is reused, and a texture
/// would otherwise show what an earlier one left there.
fn fill_mips(
    s: &mut [u8],
    mips: &[SourceMip<'_>],
    layouts: &[D3D12_PLACED_SUBRESOURCE_FOOTPRINT],
    rows: &[u32],
    row_bytes: &[u64],
) {
    for (i, m) in mips.iter().enumerate() {
        let l = &layouts[i];
        let dst_pitch = l.Footprint.RowPitch as usize;
        let width = row_bytes[i] as usize;
        let copy = width.min(m.row_pitch as usize);
        for r in 0..rows[i] as usize {
            let to = l.Offset as usize + r * dst_pitch;
            let Some(dst) = s.get_mut(to..to + width) else { break };
            let from = r * m.row_pitch as usize;
            let src = if (r as u32) < m.rows { m.bytes.get(from..from + copy) } else { None };
            match src {
                Some(src) => {
                    dst[..copy].copy_from_slice(src);
                    dst[copy..].fill(0);
                }
                None => dst.fill(0),
            }
        }
    }
}

/// Streaming's copies, on the GPU's copy engine beside the drawing. On the frame's own list
/// they held up its draws for as long as they ran, 10 to 15 ms a frame flying over new ground;
/// here they run while the frame before still draws, and only the frame that first uses what
/// they fill waits for them.
pub struct CopyQueue {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    value: u64,
    /// One a frame in flight.
    allocators: [ID3D12CommandAllocator; 2],
    list: ID3D12GraphicsCommandList,
    recorded: bool,
}

impl CopyQueue {
    pub fn new(device: &ID3D12Device) -> Result<Self> {
        // SAFETY: plain creation calls.
        unsafe {
            let queue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })?;
            let a: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let b: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &a, None)?;
            list.Close()?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(Self { queue, fence, value: 0, allocators: [a, b], list, recorded: false })
        }
    }

    /// The list for this frame's copies, opened on first use. `parity` is the frame's: the
    /// frame two before it, which used the same allocator, has finished.
    pub fn list(&mut self, parity: usize) -> Result<ID3D12GraphicsCommandList> {
        if !self.recorded {
            // SAFETY: the allocator's last list has run, as the caller's frame waited for it.
            unsafe {
                self.allocators[parity].Reset()?;
                self.list.Reset(&self.allocators[parity], None)?;
            }
            self.recorded = true;
        }
        Ok(self.list.clone())
    }

    /// Starts the frame's copies, if there are any.
    pub fn submit(&mut self) -> Result<()> {
        use windows::core::Interface;
        if !std::mem::take(&mut self.recorded) {
            return Ok(());
        }
        // SAFETY: a list recorded on this thread; the resources it names live until the frame
        // that waits for it has finished.
        unsafe {
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.value += 1;
            self.queue.Signal(&self.fence, self.value)?;
        }
        Ok(())
    }

    /// Blocks until every copy submitted has run.
    pub fn finish(&self, device: &ID3D12Device) {
        crate::device::finish(device, &self.queue);
    }

    /// Makes `queue`'s next work wait for every copy submitted.
    pub fn wait_on(&self, queue: &ID3D12CommandQueue) -> Result<()> {
        // SAFETY: a live fence and queue.
        unsafe {
            if self.value > 0 && self.fence.GetCompletedValue() < self.value {
                queue.Wait(&self.fence, self.value)?;
            }
        }
        Ok(())
    }
}
