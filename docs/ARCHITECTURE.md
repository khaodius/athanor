# Architecture

## Crates

```text
athanor ──► athanor-cli ──► athanor-rpf ──► athanor-crypto
     │
     ├────────► athanor-render ──► gpui_interop
     ├────────► athanor-theme  ──► athanor-settings
     └────────► gpui (bite-gpui)
```

The format crates (`athanor-crypto`, `athanor-rpf`) are plain Rust over byte slices: no GPUI, no
renderer, no allocation they can avoid. Only `athanor-rpf`'s `Mapping` touches Win32. The file
format crates still to come (`ydr`, `ytd`, `yft`, `ymap`, `ytyp`, `ybn`, `ynd`, meta and PSO)
sit beside `athanor-rpf` on the same footing, so the command line, the tests and the app all use
them the same way.

## Reading an archive

1. `Mapping::open` maps the file read-only with every share mode.
2. `Archive::parse` copies the table of contents and the name block out of the mapping,
   decrypts them in place (AES, or NG with the key the archive's name and size pick), and checks
   that the root is a directory, which also catches a wrong key.
3. `Archive::entry` decodes one packed 16-byte record on demand.
4. `Archive::read` returns a borrowed slice for a plain file; encrypted or deflated data is
   decrypted into one buffer and inflated into another of the known size.
5. `Archive::open_child` parses an archive stored in another as a slice of the same mapping.

## Keys

`athanor_crypto::scan_exe` hashes 8-byte-aligned windows of the executable with SHA-1 and looks the
digest up in the known set. Hits for the NG keys and tables anchor a run: each sibling is checked
once at the offset a contiguous layout puts it, and a complete group stops being hashed. When the
executable holds only the AES key, `Keys::from_aes_and_magic` unmasks `magic.dat` with .NET's
`System.Random` seeded from the key's Jenkins hash, decrypts it with AES, inflates it and splits
it. Every value of the final set is checked against its digest before use.

## Viewports

A viewport is a render thread with its own Direct3D 12 device, created on the adapter the
window's Direct3D 11 device runs on (matched by LUID). It renders into a ring of four committed,
shared textures (`gpui_interop::SharedSurface`) and signals a shared fence
(`gpui_interop::Fence`) after each frame. The window's `gpu_canvas` paints the newest frame as a
`DirectXSource::Shared` surface; GPUI opens the texture on its own device, caches the view, and
waits on the fence on the GPU.

The thread never writes the slot the window was last given or the two it painted most recently,
so one slot is always free. It renders a new frame only after the window has taken the previous
one, so it runs at the window's rate and idles with it. Rings retired by a resize stay open for a
few generations, because GPUI caches opened textures by handle value and a closed handle's value
can be reused.

### Path tracing, DLSS and frame generation

`athanor-render/src/rt` holds the path tracer. It is compute with inline ray queries (DXR 1.1, shader
model 6.5), so there is no shader table. Each model LOD in view gets an opaque and a see-through
bottom level structure, built nearest first within a budget a frame and compacted later; grass
blades and tree cards are turned by compute first and built from that. The top level is built each
frame from the draw list, in coordinates from the camera. Shaders read materials, vertices and
textures through the bindless heap. `world_renderer/traced.rs` joins it to the world renderer,
and the rasterizer draws until the structures are ready.

The DXIL is compiled ahead by `scripts/build-shaders.ps1` and committed, with a hash of its
sources that a test checks. The rasterizer's shaders are still compiled at run time.

`ngx.rs` calls NVIDIA NGX directly: Super Resolution, Ray Reconstruction and Frame Generation.
`build.rs` links the library when it is in `vendor/dlss` or where `DLSS_SDK` points. Generated
frames go into textures shared beside the drawn one, and the present thread shows them in turn,
paced by the time between drawn frames. While they are on, that thread does not reproject.

## Settings

`athanor-settings` holds everything the settings screen changes, as one TOML file at
`%APPDATA%\athanor\settings.toml` (`ATHANOR_CONFIG_DIR` moves it). Unknown or out-of-range values
are clamped by `Settings::sanitize`, missing ones take their defaults, and a file that will not
parse is left untouched while the defaults run. Every change goes through
`AppState::update_settings`, which rebuilds the theme when the appearance changed, rebinds keys
when the bindings did, and writes the file 400 ms after the last change through a temporary file
and a rename. Theme files sit in `themes\` beside it, in the same format deltos uses.

## Explorer

The explorer builds one flat index of the game folder: disk folders, every archive, every
archive nested inside one, and every entry, as 40-byte nodes whose children form one contiguous
run. Top-level archives are mapped and parsed in parallel; names go into one NUL-separated pool
with a lowercase copy at the same offsets, so a search is one parallel `memmem` scan over the pool
followed by a binary search from match offset to node. The file list and the hex and text views
are virtualized, so only visible rows are laid out. Extraction plans the file list first, creates
each folder once, then reads and writes files on every core.
