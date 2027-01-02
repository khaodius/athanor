//! The path traced view: the map as acceleration structures, traced in compute shaders with
//! inline ray queries (DXR 1.1), then denoised and scaled to the view.
//!
//! The rasterizer's own data feeds it: the same models, textures, items, lights and frame
//! constants. Each frame lists the instances and their materials; the meshes' structures are
//! built as they come into use, a budget a frame. What rays have no part in (power lines, cloud
//! hats, distant lights, the editor's overlays) is drawn over the result by the rasterizer,
//! against the traced depth.
//!
//! The shaders are compiled ahead of time, since the system's compiler knows no ray tracing:
//! `scripts/build-shaders.ps1` makes `shaders/bin`, and a test checks it is up to date.

mod accel;
mod tracer;

pub use accel::{Cards, Key, MeshAccel, Range, Slot, Triangles};
pub use tracer::{
    BLEND, Frame, GrassBatch, MOST_MOVERS, Material, Record, SOLID, Status, Texture, Tracer, WATER,
    flags, frame_jitter, list4,
};

use anyhow::{Result, anyhow};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::device::{release_barrier, transition};

/// Whether the device traces rays from compute shaders with this shader model, and can index
/// its whole descriptor heap.
pub fn supported(device: &ID3D12Device) -> Result<ID3D12Device5> {
    let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_5 };
    // SAFETY: each query writes into a local of the size given.
    unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut o5).cast(),
                size_of_val(&o5) as u32,
            )
            .map_err(|_| anyhow!("this version of Windows has no ray tracing"))?;
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut o).cast(),
            size_of_val(&o) as u32,
        )?;
        let model = device.CheckFeatureSupport(
            D3D12_FEATURE_SHADER_MODEL,
            (&raw mut sm).cast(),
            size_of_val(&sm) as u32,
        );
        if o5.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
            return Err(anyhow!("the graphics card or its driver does not trace rays (DXR 1.1)"));
        }
        if model.is_err() || sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_5.0 {
            return Err(anyhow!("the graphics driver is too old: shader model 6.5 is missing"));
        }
        if o.ResourceBindingTier.0 < D3D12_RESOURCE_BINDING_TIER_3.0 {
            return Err(anyhow!("the graphics card cannot index all its textures at once"));
        }
    }
    device.cast().map_err(|_| anyhow!("this version of Windows has no ray tracing"))
}

fn desc(size: u64, uav: bool) -> D3D12_RESOURCE_DESC {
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
        Flags: if uav {
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        } else {
            D3D12_RESOURCE_FLAG_NONE
        },
    }
}

fn committed(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource> {
    let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    // SAFETY: every description outlives the call.
    unsafe {
        device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut r)?;
    }
    r.ok_or_else(|| anyhow!("no resource"))
}

/// A buffer in video memory.
fn buffer(
    device: &ID3D12Device,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    uav: bool,
) -> Result<ID3D12Resource> {
    // Only structures' buffers are made in their state; the rest start common and are moved.
    let made = if state == D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE {
        state
    } else {
        D3D12_RESOURCE_STATE_COMMON
    };
    committed(device, D3D12_HEAP_TYPE_DEFAULT, &desc(size, uav), made)
}

fn readback(device: &ID3D12Device, size: u64) -> Result<ID3D12Resource> {
    committed(device, D3D12_HEAP_TYPE_READBACK, &desc(size, false), D3D12_RESOURCE_STATE_COPY_DEST)
}

fn transition_now(
    list: &ID3D12GraphicsCommandList4,
    res: &ID3D12Resource,
    a: D3D12_RESOURCE_STATES,
    b: D3D12_RESOURCE_STATES,
) {
    let x = transition(res, a, b);
    // SAFETY: the caller's list is open and the resource outlives the frame.
    unsafe { list.ResourceBarrier(std::slice::from_ref(&x)) };
    release_barrier(x);
}

/// An error naming what was just done when it cost the device. The runtime removes a device at
/// once for a call it finds invalid, and says so only when asked.
pub fn alive(device: &ID3D12Device, after: &str) -> Result<()> {
    // SAFETY: a query on a live device.
    unsafe { device.GetDeviceRemovedReason() }.map_err(|e| {
        let more = crate::device::debug_messages(device);
        anyhow!("the graphics device was lost after {after}: {e}{more}")
    })
}

/// Waits for writes to `res` (every resource when none) before anything after reads them.
fn uav_barrier(list: &ID3D12GraphicsCommandList4, res: Option<&ID3D12Resource>) {
    let mut b = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: std::mem::ManuallyDrop::new(res.cloned()),
            }),
        },
    };
    // SAFETY: the caller's list is open; the barrier's own reference is dropped once.
    unsafe {
        list.ResourceBarrier(std::slice::from_ref(&b));
        std::mem::ManuallyDrop::drop(&mut (*b.Anonymous.UAV).pResource);
    }
}

/// The first word and the count of a view of `bytes` from `offset` in a buffer of `width`. A view
/// that reaches past its buffer, by a byte even, makes the runtime remove the device.
fn words(width: u64, offset: u64, bytes: u64) -> (u64, u32) {
    debug_assert!(offset.is_multiple_of(16));
    let end = offset.saturating_add(bytes).min(width);
    (offset / 4, (end.saturating_sub(offset) / 4) as u32)
}

/// A view of part of a buffer as words, for shaders to read vertices and instances from:
/// `bytes` from `offset`, which is on 16 bytes. An empty one reads as zeros.
pub fn raw_view(
    device: &ID3D12Device,
    heap: &crate::gpu::Descriptors,
    index: u32,
    res: &ID3D12Resource,
    offset: u64,
    bytes: u64,
) {
    // SAFETY: a query on a live buffer.
    let (first, count) = words(unsafe { res.GetDesc() }.Width, offset, bytes);
    let (res, first, count) = if count == 0 { (None, 0, 1) } else { (Some(res), first, count) };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: first,
                NumElements: count,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    };
    // SAFETY: a view of a live buffer into a slot of its own.
    unsafe { device.CreateShaderResourceView(res, Some(&desc), heap.cpu(index)) };
}

#[cfg(test)]
pub(crate) mod tests;
