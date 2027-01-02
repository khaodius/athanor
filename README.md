<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="assets/icons/athanor-lockup-light.svg">
    <img src="assets/icons/athanor-lockup-dark.svg" alt="Athanor" width="280">
  </picture>
</h1>

<p align="center">
  A native world viewer, map editor and archive explorer for Grand Theft Auto V on Windows.
</p>

<p align="center">
  <a href="https://github.com/khaodius/athanor/releases"><img src="https://img.shields.io/github/v/release/khaodius/athanor?include_prereleases&amp;display_name=tag&amp;sort=semver" alt="Release"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-blue" alt="Platform: Windows 10 and 11">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="https://github.com/khaodius/athanor/releases">Download</a> ·
  <a href="#getting-started">Getting started</a> ·
  <a href="#command-line">Command line</a> ·
  <a href="#documentation">Documentation</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

Athanor opens the whole of GTA V's map, streams it around the camera as the game does, and lets
you edit it in place. The same program browses and edits the game's archives, views its models,
textures, vehicles and peds, and checks, repairs and merges FiveM resources. Everything that needs
no window is also a command.

It is written in Rust, drawn on the GPU with [GPUI](https://www.gpui.rs) and rendered with
Direct3D 12. Archives are read straight from memory-mapped files and decoded on every core.

> [!IMPORTANT]
> Athanor is in alpha. Features are missing, and files and settings can change between releases.
> Keep a backup of any archive or map file before you save over it.

## Features

### World and maps

- **World viewer**: the full map with the game's levels of detail, terrain blending, grass, water,
  wind, decals, lights, HDR, bloom and cascaded shadows. Time, weather and DLC level choose what
  shows, and timecycle modifiers light it. Collision, paths, nav meshes, scenarios and population
  zones can be drawn over it, traffic can drive its roads, and rain, snow and lightning come with
  the weather.
- **Path tracing**: an optional DXR 1.1 renderer that traces the sun, sky, lamps, reflections,
  glass and bounced light, with DLSS Super Resolution, Ray Reconstruction and frame generation up
  to 4x on the cards that have them. See [Ray tracing and DLSS](docs/RENDERING.md).
- **Map editor**: entities, interiors, collision, car generators, LOD lights, grass, occluders,
  water, train tracks, path nodes, nav meshes and scenarios, moved with a gizmo, snapped to the
  ground or a grid, added, copied and deleted, with undo.
- **Prop browser**: every prop and model as a grid of pictures with a fuzzy search. A click places
  one on the surface the view looks at.
- **Generators**: LOD and SLOD maps, proxy meshes and occluders for custom maps.
- **Timecycle and weather editor**: every edit lights the view on the next frame.

### Archives and assets

- **Archive explorer**: browse, search and extract every archive, including archives inside
  archives. Edit mode adds, replaces, renames and deletes files, builds new archives and
  defragments them.
- **CodeWalker XML**: export and import, with textures as `.dds` beside the file.
- **Viewers**: models with their textures, LODs and OBJ export; vehicles with mod kits, extras,
  liveries and paint; peds with components, props and animations.
- **Texture editing**: replace, add, remove, resize and convert textures and build mips, in
  dictionaries and in models that embed them.
- **Text and audio**: edit text tables, and play and export audio banks.

### Mods and servers

- **Mod management**: install `.oiv` packages with a preview and undo, manage ASI plugins and
  loaders, and see whether the game will load mods at all.
- **FiveM workspaces**: a server's resources in load order, with manifest, streaming budget,
  conflict and addon checks, automatic fixes, and many resources merged into one. See
  [FiveM](docs/FIVEM.md).

Themes, palettes, accent colors, fonts, density and key bindings are all set in the app.

## Getting started

### Requirements

- Windows 10 or 11, x86-64
- A Direct3D 12 graphics card; path tracing needs DXR 1.1, and DLSS an RTX card
- Your own copy of GTA V, the legacy PC edition

### Install

1. Download `athanor-<version>-x64-setup.exe` from the
   [releases page](https://github.com/khaodius/athanor/releases) and run it. It installs for your
   account, without administrator rights, and can put `ath` on your `PATH`. To install nothing,
   take the `.zip` instead and unpack it anywhere.
2. Start Athanor. It finds the game through the registry and opens the world viewer. To use
   another copy of the game, set its folder in Settings or pass `--game`.

| File | What it is |
| ---- | ---------- |
| `athanor.exe` | The app. |
| `ath.exe` | The command line. |
| `magic.dat` | CodeWalker's encrypted key data. See [Keys](#keys). |

Settings and themes are kept in `%APPDATA%\athanor`, and caches and logs in
`%LOCALAPPDATA%\athanor`. Uninstalling from Windows' Settings leaves those two folders; delete them
to remove everything.

### Updates

Athanor looks for a new version at start and every six hours, downloads it in the background and
installs it when you quit, or at once with **Restart to update** in the title bar. Each step can be
turned off in Settings > Updates, and `ath update` does the same from the command line. Every
update is checked against a signing key built into the app before it is installed.

<details>
<summary>Verifying a download</summary>

Every release includes `SHA256SUMS.txt` with the SHA-256 of each file.

```powershell
# PowerShell, in the download folder: compare the output with SHA256SUMS.txt
Get-FileHash .\athanor-* -Algorithm SHA256
Get-Content .\SHA256SUMS.txt
```

The executables are not code-signed yet, so SmartScreen may warn about an unknown publisher the
first time.

</details>

## Keyboard

| Action | Keys |
| ------ | ---- |
| World view, explorer, project | `Ctrl+1`, `Ctrl+2`, `Ctrl+3` |
| Command palette | `Ctrl+Shift+P` |
| Save the world's edits | `Ctrl+S` |
| Search the archives | `Ctrl+F` |
| Extract the selection | `Ctrl+E` |
| Show or hide the sidebar | `Ctrl+B` |
| Settings | `Ctrl+,` |
| Zoom in, out, reset | `Ctrl+=`, `Ctrl+-`, `Ctrl+0` |

Every binding can be changed in Settings.

## Command line

`ath` does without a window what the app does with one. Paths run from the file system into
archives, and into archives inside archives.

```sh
ath ls update/update.rpf/x64/dlcpacks -r -g "*.ymap"       # list, through nested archives
ath extract x64i.rpf/levels/gta5/vehicles.rpf -o vehicles  # extract in parallel
ath find "prop_bench_01*"                                  # search the whole game
ath props find bench wood --scope props                    # search placeable props
ath lod generate stream/ -o lods --name mymap --occluders  # build LODs for a custom map
ath fivem budget C:/server/resources --fix --dry-run       # preview streaming fixes
ath fivem merge C:/server/resources mlo_pack -c mlo        # merge resources into one
```

`ath help` and `ath <command> --help` list every option, and
[Command line](docs/COMMAND-LINE.md) describes every command, exit status and environment
variable.

## Performance

- **No copies on the way in.** Archives are memory-mapped, and one inside another is a slice of
  the same mapping, so opening a DLC pack reads two tables and nothing else.
- **Every core.** Large files are decrypted in parallel, AES runs on AES-NI, and extraction reads,
  inflates and writes on all cores. Resources keep their stored compression instead of being
  inflated and deflated again.
- **A viewport of its own.** The 3D view renders on its own thread and Direct3D 12 device and
  hands frames to the window on the GPU, so neither waits for the other.
- **Streaming that holds its budget.** What is loaded, kept and freed follows the camera and free
  memory. [Streaming](docs/STREAMING.md) describes how.

## Keys

GTA V's archives are encrypted, and Athanor obtains the keys the way CodeWalker does. The AES key
is found in your own `GTA5.exe` by its digest. The remaining keys and tables come from
`magic.dat`, the file CodeWalker ships, which is itself encrypted with that AES key. Every value is
checked before use, and the verified set is cached until the game updates. No game key is
distributed in the clear.

## Documentation

| Document | Covers |
| -------- | ------ |
| [Command line](docs/COMMAND-LINE.md) | Every `ath` command, timecycle and LOD tools, environment variables |
| [FiveM](docs/FIVEM.md) | Workspaces, checks, fixes and merging |
| [Ray tracing and DLSS](docs/RENDERING.md) | Presets, settings and requirements |
| [CodeWalker parity](docs/PARITY.md) | What is covered so far and what is not |
| [Architecture](docs/ARCHITECTURE.md) | Crates, archive reading, keys and viewports |
| [Releasing](docs/RELEASING.md) | Publishing a version, and the update key |
| [Streaming](docs/STREAMING.md) | How the world view decides what to load and free |

## Build from source

You need [Rust](https://rustup.rs) 1.88 or newer and the Visual Studio Build Tools with the C++
workload, which brings the Windows SDK.

```sh
git clone https://github.com/khaodius/athanor.git
cd athanor
cargo build --release
```

`athanor.exe` and `ath.exe` land in `target\x86_64-pc-windows-msvc\release`. They link the C
runtime statically, so they need no Visual C++ redistributable.

For DLSS and frame generation, fetch NVIDIA's library before building. Its license keeps it out of
this repository, and without it the build leaves DLSS out:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\fetch-dlss.ps1
```

Keep the `nvngx_*.dll` files the build puts beside the program. After changing a ray tracing
shader, run `scripts\build-shaders.ps1`. The format crates are plain Rust over byte slices, so
their tests also run on Linux with `cargo host-test -p <crate>`.

<details>
<summary>Crates</summary>

| Crate | Holds |
| ----- | ----- |
| `athanor` | The app. |
| `athanor-cli` | The `ath` commands, shared with the app. |
| `athanor-crypto` | Key extraction, the AES and NG ciphers, the game's hashes. |
| `athanor-rpf` | RPF7 archives, read and written. |
| `athanor-formats` | The game's resource and meta formats, read and written. |
| `athanor-xml` | CodeWalker XML export and import. |
| `athanor-texture` | Texture decoding, block compression, resizing and mips. |
| `athanor-zip` | ZIP archives. |
| `athanor-updater` | Signed updates from GitHub releases, and `athanor-sign`. |
| `athanor-game` | The game folder, DLC, manifests and the file cache. |
| `athanor-world` | World streaming, LODs and the editor's model of a map. |
| `athanor-catalog` | Every placeable archetype: names, fuzzy search and pictures. |
| `athanor-actors` | Peds, vehicles, variations and clips. |
| `athanor-lod` | LOD hierarchies, proxy meshes and occluders. |
| `athanor-fivem` | FiveM workspaces, manifests, budgets, scans and merges. |
| `athanor-mods` | `.oiv` packages, ASI plugins, text tables and audio banks. |
| `athanor-render` | The Direct3D 12 renderer and viewport hand-off. |
| `athanor-dock` | Docking panels, tabs and pop-out windows. |
| `athanor-settings` | The settings file, theme files and their paths. |
| `athanor-theme` | Palettes and the theme built from the settings. |

</details>

## Acknowledgements

Athanor would not exist without [CodeWalker](https://github.com/dexyfex/CodeWalker) by dexyfex and
its contributors, the reference for how the game's files and keys work. Athanor is a separate
project written from scratch in Rust, and is neither affiliated with CodeWalker nor its successor.

## License

[MIT](LICENSE). CodeWalker is MIT licensed by dexyfex, and `magic.dat` is its file, shipped
unchanged. The bundled fonts keep their own licenses, listed in
[assets/fonts](assets/fonts/README.md).

Athanor is not affiliated with or endorsed by Rockstar Games or Take-Two Interactive. Grand Theft
Auto V and its files belong to their owners; Athanor reads them from your own copy and ships none
of them.
