//! Device creation and the Direct3D 12 plumbing the passes share.

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_11_0, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1, IDXGIAdapter3, IDXGIDevice, IDXGIFactory4,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{Interface, PCSTR};

/// The adapter a D3D11 device runs on, so a D3D12 device can be made beside it.
pub fn adapter_luid(device: &ID3D11Device) -> Result<LUID> {
    // SAFETY: plain COM queries on a live device.
    unsafe {
        let dxgi: IDXGIDevice =
            device.cast().context("the window's device is not a DXGI device")?;
        let adapter = dxgi.GetAdapter()?;
        Ok(adapter.GetDesc()?.AdapterLuid)
    }
}

pub struct Gpu {
    pub device: ID3D12Device,
    pub queue: ID3D12CommandQueue,
    pub name: String,
    /// The adapter's dedicated video memory in bytes.
    pub video_memory: u64,
    adapter: Option<IDXGIAdapter3>,
}

impl Drop for Gpu {
    /// The device's heap pools go with it; resources still placed in them keep them until
    /// they go too.
    fn drop(&mut self) {
        crate::gpu::release_pools(&self.device);
    }
}

impl Gpu {
    /// This process's use of the adapter's own memory and the budget Windows gives it now, in
    /// bytes. The budget shrinks as other programs (a game, a browser) take video memory; past
    /// it, Windows pages resources out and copies crawl, long enough to reset the driver.
    pub fn memory(&self) -> Option<(u64, u64)> {
        let a = self.adapter.as_ref()?;
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: a plain query on a live adapter into a local.
        unsafe { a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.ok()?;
        Some((info.CurrentUsage, info.Budget))
    }
}

/// A D3D12 device and the world's direct queue on the adapter `luid` names. The world's queue
/// runs at normal priority, so the present queue's reprojection goes ahead of it.
pub fn create_device(luid: LUID) -> Result<Gpu> {
    // SAFETY: COM calls with locally owned descriptors.
    unsafe {
        // ATHANOR_D3D12_DEBUG=1 turns on the debug layer (Windows' Graphics Tools feature), whose
        // messages are added to creation errors.
        if std::env::var_os("ATHANOR_D3D12_DEBUG").is_some() {
            let mut debug: Option<ID3D12Debug> = None;
            if D3D12GetDebugInterface(&mut debug).is_ok()
                && let Some(d) = debug
            {
                d.EnableDebugLayer();
                log::info!("the D3D12 debug layer is on");
            } else {
                log::warn!("the D3D12 debug layer is not installed");
            }
        }
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter1 =
            factory.EnumAdapterByLuid(luid).context("finding the window's adapter")?;
        let desc = adapter.GetDesc1()?;
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)
            .context("creating the D3D12 device")?;
        let device = device.ok_or_else(|| anyhow!("D3D12CreateDevice returned no device"))?;
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        })?;
        Ok(Gpu {
            device,
            queue,
            name,
            video_memory: desc.DedicatedVideoMemory as u64,
            adapter: adapter.cast().ok(),
        })
    }
}

/// A high-priority direct queue, for the short reprojection pass each window paint.
pub fn present_queue(device: &ID3D12Device) -> Result<ID3D12CommandQueue> {
    // SAFETY: a plain queue creation.
    unsafe {
        Ok(device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        })?)
    }
}

/// A fence the render thread waits on itself, beside the shared one GPUI waits on.
pub struct CpuFence {
    fence: ID3D12Fence,
    event: HANDLE,
    value: u64,
}

// SAFETY: an event handle may be waited on and closed from any thread; the fence is free-threaded.
unsafe impl Send for CpuFence {}

impl CpuFence {
    pub fn new(device: &ID3D12Device) -> Result<Self> {
        // SAFETY: the fence and event are owned by the returned value.
        unsafe {
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            Ok(Self { fence, event, value: 0 })
        }
    }

    /// Signals the queue without waiting and returns the value signalled; [`Self::wait_for`]
    /// blocks until the GPU gets there.
    pub fn signal(&mut self, queue: &ID3D12CommandQueue) -> Result<u64> {
        self.value += 1;
        // SAFETY: a live fence on a live queue.
        unsafe { queue.Signal(&self.fence, self.value)? };
        Ok(self.value)
    }

    /// The fence itself, for another queue to wait on.
    pub fn fence(&self) -> &ID3D12Fence {
        &self.fence
    }

    /// The value the next [`Self::signal`] will set.
    pub fn next(&self) -> u64 {
        self.value + 1
    }

    /// Blocks until the GPU has passed the last signal.
    pub fn wait(&self) -> Result<()> {
        self.wait_for(self.value)
    }

    /// Blocks until the GPU has passed `value`.
    pub fn wait_for(&self, value: u64) -> Result<()> {
        // SAFETY: the fence and event are live; the event is auto-reset.
        unsafe {
            if self.fence.GetCompletedValue() < value {
                self.fence.SetEventOnCompletion(value, self.event)?;
                WaitForSingleObject(self.event, INFINITE);
            }
        }
        Ok(())
    }
}

impl Drop for CpuFence {
    fn drop(&mut self) {
        // SAFETY: created in `new`, closed once.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

/// Waits, when dropped, until the GPU has run everything given to a queue. Declared after what
/// a thread's frames use, it goes before them however the thread ends: memory freed while a
/// frame still reads it hangs the device.
pub struct Idle<'a> {
    device: &'a ID3D12Device,
    queue: &'a ID3D12CommandQueue,
}

impl<'a> Idle<'a> {
    pub fn new(device: &'a ID3D12Device, queue: &'a ID3D12CommandQueue) -> Self {
        Self { device, queue }
    }
}

impl Drop for Idle<'_> {
    fn drop(&mut self) {
        finish(self.device, self.queue);
    }
}

/// Blocks until the GPU has run everything given to `queue`. A removed device runs nothing more,
/// and completes its fences, so this returns then too.
pub fn finish(device: &ID3D12Device, queue: &ID3D12CommandQueue) {
    let done = CpuFence::new(device).and_then(|mut f| {
        f.signal(queue)?;
        f.wait()
    });
    if let Err(e) = done {
        log::debug!("nothing to wait for on the GPU: {e:#}");
    }
}

pub fn descriptor_heap(
    device: &ID3D12Device,
    kind: D3D12_DESCRIPTOR_HEAP_TYPE,
    count: u32,
) -> Result<(ID3D12DescriptorHeap, usize, u32)> {
    // SAFETY: a plain heap creation.
    unsafe {
        let heap: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: count,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })?;
        let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let step = device.GetDescriptorHandleIncrementSize(kind);
        Ok((heap, start, step))
    }
}

pub fn depth_buffer(
    device: &ID3D12Device,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
) -> Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: w as u64,
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE,
        Alignment: 0,
    };
    let clear = D3D12_CLEAR_VALUE {
        Format: format,
        Anonymous: D3D12_CLEAR_VALUE_0 {
            DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 1.0, Stencil: 0 },
        },
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: every descriptor is a local that outlives the call.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
            Some(&clear),
            &mut res,
        )?;
    }
    res.ok_or_else(|| anyhow!("no depth buffer"))
}

/// A square depth texture the shaders can sample: written as D32, read as R32.
pub fn shadow_map(device: &ID3D12Device, size: u32) -> Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: size as u64,
        Height: size,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        Alignment: 0,
    };
    let clear = D3D12_CLEAR_VALUE {
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT,
        Anonymous: D3D12_CLEAR_VALUE_0 {
            DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 1.0, Stencil: 0 },
        },
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: every descriptor is a local that outlives the call.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
            Some(&clear),
            &mut res,
        )?;
    }
    res.ok_or_else(|| anyhow!("no shadow map"))
}

pub fn transition(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // A borrowed pointer: the barrier never releases it (see `release_barrier`).
                pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Drops the resource reference a [`transition`] barrier holds.
pub fn release_barrier(b: D3D12_RESOURCE_BARRIER) {
    // SAFETY: every barrier built here is a transition whose resource was cloned in.
    unsafe {
        let mut t = std::mem::ManuallyDrop::into_inner(b.Anonymous.Transition);
        std::mem::ManuallyDrop::drop(&mut t.pResource);
    }
}

/// Compiles HLSL with the system compiler. Errors carry the compiler's message.
pub fn compile(src: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    let entry = std::ffi::CString::new(entry)?;
    let target = std::ffi::CString::new(target)?;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names outlive the call; blobs are owned on return.
    let r = unsafe {
        D3DCompile(
            src.as_ptr().cast(),
            src.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr().cast()),
            PCSTR(target.as_ptr().cast()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = r {
        let msg = errors.map(|b| blob_text(&b)).unwrap_or_default();
        return Err(anyhow!("compiling {}: {e} {msg}", entry.to_string_lossy()));
    }
    code.ok_or_else(|| anyhow!("the compiler returned no code"))
}

pub fn blob_bytes(b: &ID3DBlob) -> &[u8] {
    // SAFETY: the blob owns `GetBufferSize` bytes at `GetBufferPointer` while it lives.
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
}

fn blob_text(b: &ID3DBlob) -> String {
    String::from_utf8_lossy(blob_bytes(b)).trim_end_matches('\0').to_string()
}

pub fn shader(b: &ID3DBlob) -> D3D12_SHADER_BYTECODE {
    // SAFETY: as for `blob_bytes`; the blob outlives the pipeline creation that reads this.
    unsafe {
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: b.GetBufferPointer(),
            BytecodeLength: b.GetBufferSize(),
        }
    }
}

/// The debug layer's messages since the last call, one per line; empty without the layer.
pub fn debug_messages(device: &ID3D12Device) -> String {
    let Ok(q) = device.cast::<ID3D12InfoQueue>() else { return String::new() };
    let mut out = String::new();
    // SAFETY: each message is read into a buffer of the size the queue reports for it.
    unsafe {
        for k in 0..q.GetNumStoredMessages() {
            let mut len = 0usize;
            if q.GetMessage(k, None, &mut len).is_err() || len == 0 {
                continue;
            }
            let mut buf = vec![0u64; len.div_ceil(8)];
            let m = buf.as_mut_ptr().cast::<D3D12_MESSAGE>();
            if q.GetMessage(k, Some(m), &mut len).is_ok() {
                let m = &*m;
                let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                let text = String::from_utf8_lossy(text);
                out.push_str("\n  ");
                out.push_str(text.trim_end_matches('\0'));
            }
        }
        q.ClearStoredMessages();
    }
    out
}

/// Lowers the calling thread below normal priority: loading and preparation threads, which
/// then give way to the frame and the window when the CPU is busy.
pub fn background_thread() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: the pseudo handle of the calling thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// Raises the calling thread to the highest normal priority: the present thread, whose short
/// pass each window paint keeps the camera moving smoothly.
pub fn present_thread_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    // SAFETY: the pseudo handle of the calling thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

/// Raises the calling thread above normal priority: the render thread, so a burst of loading
/// does not delay frames.
pub fn frame_thread() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    // SAFETY: as above.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
}

/// The machine's physical memory in bytes, 0 when unknown.
pub fn system_memory() -> u64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m =
        MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: a query into a local of the declared size.
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() { m.ullTotalPhys } else { 0 }
}

/// What the machine has left, in bytes: physical memory, and what may still be committed
/// (memory and the page file together), past which allocations fail. `None` when unknown.
pub fn free_memory() -> Option<(u64, u64)> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m =
        MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: a query into a local of the declared size.
    unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok().then_some((m.ullAvailPhys, m.ullAvailPageFile))
}
