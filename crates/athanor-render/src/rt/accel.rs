//! Acceleration structures: one a mesh, kept in shared buffers and compacted once built, and
//! the scene's, built again each frame from the instances.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{buffer, transition_now, uav_barrier};

/// The buffers mesh structures are placed in; a bigger structure has one of its own size.
const BLOCK: u64 = 64 << 20;
const ALIGN: u64 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT as u64;
/// Frames a freed range or view waits before it is used again: the GPU may still read it.
const HOLD: u64 = 3;
/// Room for building: structures needing more in one go wait on a barrier.
const SCRATCH: u64 = 32 << 20;
/// The most structures and triangles built a frame, so loading spreads over frames.
const BUILDS: usize = 384;
const TRIANGLES: u32 = 3_000_000;

struct Block {
    res: ID3D12Resource,
    va: u64,
    size: u64,
    used: u64,
    free: BTreeMap<u64, u64>,
}

/// Structures' memory and the descriptor slots of the ray tracer's views, both handed back by
/// dropping what holds them and reused a few frames later.
pub struct Arena {
    device: ID3D12Device,
    blocks: Mutex<Vec<Option<Block>>>,
    dropped: Mutex<VecDeque<(u64, Freed)>>,
    frame: AtomicU64,
    pub used: AtomicU64,
}

enum Freed {
    Range(u32, u64, u64),
    Slot(u32),
    Object(#[allow(dead_code)] ID3D12Resource),
}

// SAFETY: D3D12 resources are free-threaded, and everything else is behind the locks.
unsafe impl Send for Arena {}
// SAFETY: as above.
unsafe impl Sync for Arena {}

/// A structure's place in the arena.
pub struct Range {
    arena: Arc<Arena>,
    block: u32,
    off: u64,
    len: u64,
    pub va: u64,
}

impl Drop for Range {
    fn drop(&mut self) {
        self.arena.push(Freed::Range(self.block, self.off, self.len));
    }
}

/// A slot of the shader-visible heap.
pub struct Slot {
    arena: Arc<Arena>,
    pub index: u32,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.arena.push(Freed::Slot(self.index));
    }
}

impl Arena {
    pub fn new(device: &ID3D12Device) -> Arc<Self> {
        Arc::new(Self {
            device: device.clone(),
            blocks: Default::default(),
            dropped: Default::default(),
            frame: AtomicU64::new(0),
            used: AtomicU64::new(0),
        })
    }

    fn push(&self, f: Freed) {
        self.dropped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((self.frame.load(Relaxed), f));
    }

    /// Frees a resource once no frame in flight can use it.
    pub fn retire(&self, r: ID3D12Resource) {
        self.push(Freed::Object(r));
    }

    /// A view of a mesh or a grass batch: it can wait, where the frame's own cannot.
    pub fn streamed_slot(self: &Arc<Self>, heap: &mut crate::gpu::Descriptors) -> Option<Slot> {
        Some(Slot { arena: self.clone(), index: heap.alloc_streamed()? })
    }

    pub fn slot(self: &Arc<Self>, heap: &mut crate::gpu::Descriptors) -> Result<Slot> {
        let index = heap.alloc().ok_or_else(|| anyhow!("no descriptor left for ray tracing"))?;
        Ok(Slot { arena: self.clone(), index })
    }

    /// Starts a frame: what was dropped long enough ago is free again.
    pub fn next_frame(&self, heap: &mut crate::gpu::Descriptors) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        loop {
            let f = {
                let mut d = self.dropped.lock().unwrap_or_else(|e| e.into_inner());
                match d.front() {
                    Some((at, _)) if at + HOLD <= now => d.pop_front().unwrap().1,
                    _ => return,
                }
            };
            match f {
                Freed::Range(b, off, len) => self.free(b, off, len),
                Freed::Slot(i) => heap.release(i),
                Freed::Object(_) => {}
            }
        }
    }

    fn alloc(self: &Arc<Self>, len: u64) -> Result<Range> {
        let len = len.max(1).next_multiple_of(ALIGN);
        let fit = |b: &mut Block| -> Option<u64> {
            let (&off, &l) = b.free.iter().find(|(_, l)| **l >= len)?;
            b.free.remove(&off);
            if l > len {
                b.free.insert(off + len, l - len);
            }
            b.used += len;
            Some(off)
        };
        let mut g = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        let mut at = None;
        for (i, b) in g.iter_mut().enumerate() {
            if let Some(b) = b
                && b.size - b.used >= len
                && let Some(off) = fit(b)
            {
                at = Some((i, off, b.va));
                break;
            }
        }
        let (i, off, va) = match at {
            Some(x) => x,
            None => {
                let size = BLOCK.max(len);
                let res = buffer(
                    &self.device,
                    size,
                    D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                    true,
                )?;
                // SAFETY: a query on a live buffer.
                let va = unsafe { res.GetGPUVirtualAddress() };
                let mut b =
                    Block { res, va, size, used: 0, free: std::iter::once((0, size)).collect() };
                let off = fit(&mut b).expect("a new block has room");
                let i = g.iter().position(Option::is_none).unwrap_or(g.len());
                if i == g.len() {
                    g.push(Some(b));
                } else {
                    g[i] = Some(b);
                }
                (i, off, va)
            }
        };
        self.used.fetch_add(len, Relaxed);
        Ok(Range { arena: self.clone(), block: i as u32, off, len, va: va + off })
    }

    fn free(&self, block: u32, off: u64, len: u64) {
        self.used.fetch_sub(len, Relaxed);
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
        if b.used == 0 {
            // Its ranges were all held back three frames: nothing in flight reads it.
            drop(b.res.clone());
            g[block as usize] = None;
        }
    }
}

/// Tree cards, whose corners turn with the camera: rebuilt from positions made for where it is.
pub struct Cards {
    /// The turned positions, 12 bytes a vertex.
    pub positions: ID3D12Resource,
    /// Where the camera stood from the entity when they were made; none before they are.
    pub eye: Option<athanor_world::Vec3>,
    pub arena: Arc<Arena>,
}

impl Drop for Cards {
    /// The frame before may still turn them or build from them.
    fn drop(&mut self) {
        self.arena.retire(self.positions.clone());
    }
}

/// A mesh's structures. Its solid parts and its see-through ones are apart, so rays that only
/// ask what is solid never meet a decal.
pub struct MeshAccel {
    pub solid: Option<Range>,
    pub blend: Option<Range>,
    /// The mesh's parts in the structures' order: the solid ones, then the others.
    pub parts: Vec<u16>,
    pub solid_parts: u16,
    /// The mesh buffer as shaders read it.
    pub view: Slot,
    pub cards: Option<Cards>,
}

/// One part's triangles as a structure is built from them.
#[derive(Clone, Copy)]
pub struct Triangles {
    pub vertices: u64,
    pub stride: u64,
    pub vertex_count: u32,
    /// None for plain triangles without indices.
    pub indices: Option<(u64, u32)>,
    /// No texel of its texture would be dropped by the alpha test.
    pub opaque: bool,
}

/// Which structure a compaction is of: the archetype, the level of detail, and whether it is
/// the see-through parts'.
pub type Key = (u32, u8, bool);

struct Built {
    key: Key,
    va: u64,
}

pub struct Builder {
    device: ID3D12Device5,
    pub arena: Arc<Arena>,
    scratch: ID3D12Resource,
    scratch_size: u64,
    scratch_used: u64,
    /// Compacted sizes, written by the builds and read two frames later.
    sizes: ID3D12Resource,
    readback: [ID3D12Resource; 2],
    built: [Vec<Built>; 2],
    parity: usize,
    triangles: u32,
    builds: usize,
    tlas: Option<(ID3D12Resource, u64)>,
    tlas_scratch: Option<(ID3D12Resource, u64)>,
}

impl Builder {
    pub fn new(device: &ID3D12Device5, plain: &ID3D12Device) -> Result<Self> {
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let readback = || super::readback(plain, BUILDS as u64 * 2 * 8);
        Ok(Self {
            device: device.clone(),
            arena: Arena::new(plain),
            scratch: buffer(plain, SCRATCH, uav, true)?,
            scratch_size: SCRATCH,
            scratch_used: 0,
            sizes: buffer(plain, BUILDS as u64 * 2 * 8, uav, true)?,
            readback: [readback()?, readback()?],
            built: Default::default(),
            parity: 0,
            triangles: 0,
            builds: 0,
            tlas: None,
            tlas_scratch: None,
        })
    }

    /// Starts a frame's builds. `find` hands over the range a key's structure is in now, if it
    /// is still there, for the ones built two frames ago to be copied into ranges of just
    /// their size.
    pub fn begin(
        &mut self,
        list: &ID3D12GraphicsCommandList4,
        parity: usize,
        mut find: impl FnMut(Key, &mut dyn FnMut(&mut Range)),
    ) -> Result<()> {
        self.parity = parity;
        self.triangles = 0;
        self.builds = 0;
        self.scratch_used = 0;
        // The frame before may still be tracing what this one builds over, and building with
        // the memory this one builds with.
        uav_barrier(list, None);
        let built = std::mem::take(&mut self.built[parity]);
        if built.is_empty() {
            return Ok(());
        }
        let mut sizes = vec![0u64; built.len()];
        // SAFETY: the frame that wrote this buffer has finished; it holds that many sizes.
        unsafe {
            let mut p = std::ptr::null_mut();
            let r = &self.readback[parity];
            r.Map(0, Some(&D3D12_RANGE { Begin: 0, End: built.len() * 8 }), Some(&mut p))?;
            std::ptr::copy_nonoverlapping(p.cast::<u64>(), sizes.as_mut_ptr(), built.len());
            r.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
        let mut copied = false;
        for (b, size) in built.iter().zip(sizes) {
            find(b.key, &mut |r| {
                if r.va != b.va || size == 0 || size + size / 16 >= r.len {
                    return;
                }
                // Without room for the copy, the structure stays as it is.
                let Ok(to) = self.arena.alloc(size) else { return };
                // SAFETY: both ranges are live; the source is freed frames after this copy.
                unsafe {
                    list.CopyRaytracingAccelerationStructure(
                        to.va,
                        r.va,
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
                    );
                }
                *r = to;
                copied = true;
            });
        }
        if copied {
            uav_barrier(list, None);
        }
        Ok(())
    }

    /// Forgets the structures waiting to be compacted, when all of them are dropped: another
    /// built at the same place later would be taken for one of them.
    pub fn forget(&mut self) {
        self.built.iter_mut().for_each(Vec::clear);
    }

    /// Whether this frame may build more.
    pub fn room(&self) -> bool {
        self.builds < BUILDS && self.triangles < TRIANGLES
    }

    /// Records the build of one structure; into `at` again when it is given.
    pub fn build(
        &mut self,
        list: &ID3D12GraphicsCommandList4,
        parts: &[Triangles],
        key: Option<Key>,
        at: Option<Range>,
    ) -> Result<Range> {
        let geometry: Vec<D3D12_RAYTRACING_GEOMETRY_DESC> = parts
            .iter()
            .map(|t| D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: if t.opaque {
                    D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE
                } else {
                    D3D12_RAYTRACING_GEOMETRY_FLAG_NO_DUPLICATE_ANYHIT_INVOCATION
                },
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        Transform3x4: 0,
                        IndexFormat: if t.indices.is_some() {
                            DXGI_FORMAT_R16_UINT
                        } else {
                            DXGI_FORMAT_UNKNOWN
                        },
                        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                        IndexCount: t.indices.map_or(0, |i| i.1),
                        VertexCount: t.vertex_count,
                        IndexBuffer: t.indices.map_or(0, |i| i.0),
                        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                            StartAddress: t.vertices,
                            StrideInBytes: t.stride,
                        },
                    },
                },
            })
            .collect();
        let mut flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE;
        if key.is_some() {
            flags |= D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION;
        }
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: flags,
            NumDescs: geometry.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: geometry.as_ptr(),
            },
        };
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: the inputs point at a local that outlives the call.
        unsafe { self.device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
        let to = match at {
            Some(r) if r.len >= info.ResultDataMaxSizeInBytes => r,
            _ => self.arena.alloc(info.ResultDataMaxSizeInBytes)?,
        };
        let need = info.ScratchDataSizeInBytes.max(1).next_multiple_of(ALIGN);
        if self.scratch_used + need > self.scratch_size {
            uav_barrier(list, Some(&self.scratch));
            self.scratch_used = 0;
            if need > self.scratch_size {
                let plain: ID3D12Device = windows::core::Interface::cast(&self.device)?;
                let bigger = buffer(&plain, need, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, true)?;
                self.arena.retire(std::mem::replace(&mut self.scratch, bigger));
                self.scratch_size = need;
            }
        }
        let built = &mut self.built[self.parity];
        let post = key.filter(|_| built.len() < BUILDS * 2).map(|key| {
            built.push(Built { key, va: to.va });
            // SAFETY: a query on a live buffer.
            let va = unsafe { self.sizes.GetGPUVirtualAddress() };
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                DestBuffer: va + (built.len() as u64 - 1) * 8,
                InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
            }
        });
        // SAFETY: every address is of a live buffer in the state a build needs; the geometry
        // description outlives the call.
        unsafe {
            let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: to.va,
                Inputs: inputs,
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: self.scratch.GetGPUVirtualAddress()
                    + self.scratch_used,
            };
            list.BuildRaytracingAccelerationStructure(
                &desc,
                post.as_ref().map(std::slice::from_ref),
            );
        }
        self.scratch_used += need;
        self.builds += 1;
        self.triangles +=
            parts.iter().map(|t| t.indices.map_or(t.vertex_count, |i| i.1) / 3).sum::<u32>();
        Ok(to)
    }

    /// Finishes the frame's builds: rays may meet them after this.
    pub fn end(&mut self, list: &ID3D12GraphicsCommandList4) {
        if self.builds == 0 {
            return;
        }
        uav_barrier(list, None);
        let n = self.built[self.parity].len() as u64;
        if n > 0 {
            let (uav, src) =
                (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
            transition_now(list, &self.sizes, uav, src);
            // SAFETY: both buffers are live and hold that many sizes.
            unsafe {
                list.CopyBufferRegion(&self.readback[self.parity], 0, &self.sizes, 0, n * 8);
            }
            transition_now(list, &self.sizes, src, uav);
        }
    }

    /// Builds the scene from `count` instance descriptions at `descs`; returns its address.
    pub fn scene(
        &mut self,
        list: &ID3D12GraphicsCommandList4,
        descs: u64,
        count: u32,
    ) -> Result<u64> {
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: count,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: descs,
            },
        };
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: a query with a local description.
        unsafe { self.device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
        let plain: ID3D12Device = windows::core::Interface::cast(&self.device)?;
        let arena = self.arena.clone();
        let fit = |b: &mut Option<(ID3D12Resource, u64)>, need: u64, state| -> Result<u64> {
            if b.as_ref().is_none_or(|b| b.1 < need) {
                let size = (need + need / 2).next_multiple_of(1 << 16);
                if let Some((old, _)) = b.replace((buffer(&plain, size, state, true)?, size)) {
                    arena.retire(old);
                }
            }
            // SAFETY: a query on a live buffer.
            Ok(unsafe { b.as_ref().unwrap().0.GetGPUVirtualAddress() })
        };
        let to = fit(
            &mut self.tlas,
            info.ResultDataMaxSizeInBytes,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        )?;
        let scratch = fit(
            &mut self.tlas_scratch,
            info.ScratchDataSizeInBytes,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: to,
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch,
        };
        // SAFETY: every address is of a live buffer in the state a build needs.
        unsafe { list.BuildRaytracingAccelerationStructure(&desc, None) };
        uav_barrier(list, None);
        Ok(to)
    }
}
