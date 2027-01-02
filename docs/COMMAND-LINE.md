# Command line

`ath` works without a window. `athanor` takes the same commands, and with none opens the
world viewer as CodeWalker does; `menu`, `explorer`, `project`, `vehicles` and `peds` open those
windows.

Paths run from the file system into archives, and into archives inside archives, with `\` or
`/`. A relative path is tried as given, then under the game folder.

```sh
ath ls x64a.rpf
ath ls update/update.rpf/x64/dlcpacks -r -g "*.ymap"
ath ls x64e.rpf/levels/gta5/props -l --json
ath extract x64i.rpf/levels/gta5/vehicles.rpf -o vehicles -g "*.yft"
ath extract update/update.rpf --expand -o update
ath cat common.rpf/data/levels/gta5/gta5.meta
ath find "prop_bench_01*"
ath info update/update.rpf/x64/dlcpacks/mpheist/dlc.rpf
ath keys
ath hash adder prop_bench_01a
ath props find bench wood --scope props
ath props picture prop_bench_01a -o pictures
```

| Command   | Does |
| --------- | ---- |
| `ls`      | Lists an archive or a folder in one; `-r` walks everything below, archives included, `-l` adds kind, sizes and the encrypted flag, `--json` writes one object per line, `-g` filters by glob (`*`, `**`, `?`). |
| `extract` | Extracts in parallel. Resources come out as standalone `RSC7` files with their stored compression; `--decoded` writes the inflated pages instead. `--expand` unpacks archives inside, `--flat` drops folders, `--skip-existing` leaves files in place. |
| `graphics` | Shows and sets the renderer, ray tracing, DLSS, frame generation, weather effects and traffic. See [Ray tracing and DLSS](RENDERING.md). |
| `update`  | Looks for a new version and installs it; `--check` only looks. `--github-cli` reads a private repository with the GitHub CLI's sign-in. |
| `cat`     | Writes one file to standard output. |
| `find`    | Searches every archive in the game folder by name or path; `--mods` includes the mods folder. |
| `info`    | Shows an archive's encryption and counts. |
| `keys`    | Extracts the keys, checks every value against its digest and caches them. |
| `hash`    | Prints Jenkins (joaat) hashes as unsigned, signed and hex. |
| `inspect`, `textures`, `index` | Summarize a resource file, export its textures as `.dds`, or index every archive, archetype and map. |
| `collision` | Lists the static collision files active at a place, with a FiveM resource over the game (`--project`). |
| `new`, `pack`, `add`, `rm`, `rename`, `mkdir`, `defrag` | Make and edit archives: OPEN or AES tables, archives inside archives. |
| `xml`     | CodeWalker XML export and import, textures as `.dds` beside it. |
| `texture` | Edit a texture dictionary or a model's embedded textures: replace, add, remove, resize, convert, mips. |
| `interior`, `navmesh`, `scenario` | Show, check and rebuild interiors, nav mesh cells and scenario regions. |
| `props`   | Finds placeable archetypes by a fuzzy search and draws pictures of them as `.png`; `--project` adds a resource's own. |
| `actors`  | Peds and vehicles of the game, DLC and FiveM resources: list, show variations, kits and clips, check addons. |
| `oiv`, `asi` | Install, list and undo `.oiv` packages; manage ASI plugins and loaders. |
| `gxt2`, `awc` | Dump, build and edit text tables; export audio streams as `.wav`. |
| `fivem`, `timecycle`, `lod` | See [FiveM](FIVEM.md), [Timecycle and weather](#timecycle-and-weather) and [LODs and occluders](#lods-and-occluders). |

`ath help` and `ath <command> --help` list every option.

The game folder comes from `--game`, then `ATHANOR_GAME_DIR`, then the Steam, Rockstar, Epic and
OpenIV registry entries. `-j` sets the worker count and `-q` prints only results. Exit status is
0 on success, 1 on failure and 2 on a usage error.

## Environment variables

| Variable | Does |
| -------- | ---- |
| `ATHANOR_GAME_DIR` | The GTA V folder, when `--game` is not given. |
| `ATHANOR_MAGIC` | A `magic.dat` to use in place of the built-in one. |
| `ATHANOR_CONFIG_DIR` | Where settings, themes and logs go, in place of `%APPDATA%\athanor`. |
| `ATHANOR_GITHUB_TOKEN` | A token to read releases with in place of the GitHub CLI's, when its sign-in is turned on. |
| `ATHANOR_DLSS_DIR` | A folder to look for NVIDIA's DLSS libraries in first. |
| `ATHANOR_RAM_CACHE_MB` | The budget of the world view's cache of file data, in megabytes. |

## Timecycle and weather

The Timecycle panel in the world view edits the game's timecycle modifiers (the ones interior
rooms and map modifier boxes name) and the weather types' keyframes and `weather.xml` values.
Every edit lights the view on the next frame: a selected modifier can be previewed over the
whole view at any strength, and the view applies the room the camera is in and the map
modifier boxes around it, by their percentage, range and hours, as the game does. A project's
resources' `timecycle_mods` files load over the game's, so custom interiors light with their
own modifiers.

Save writes the edited and new modifiers to `timecycle\timecycle_mods_athanor.xml` in the project
folder, and edited weathers' `w_*.xml` with `weather.xml` beside them. Export writes the
modifiers as the `athanor_timecycle` resource with its `TIMECYCLEMOD_FILE` manifest.

```sh
ath timecycle mods -f "int_*"
ath timecycle show int_hospital_blue
ath timecycle weathers
ath timecycle keyframes extrasunny -r urban -f "light_dir*"
ath timecycle export "int_hospital*" -o timecycle_mods_mine.xml
ath timecycle set timecycle_mods_mine.xml int_mine postfx_desaturation 0.4
ath timecycle check timecycle_mods_mine.xml
ath timecycle fivem timecycle_mods_mine.xml -o C:/server/resources/my_timecycle
```

| Command     | Does |
| ----------- | ---- |
| `mods`      | The game's modifiers (base, update and DLC packs) with their variable counts, hashes and files. |
| `show`      | One modifier's variables, from the game or from a file. |
| `weathers`  | Weather types, their keyframe files and `weather.xml` values. |
| `keyframes` | A weather's keyframes, one value per time sample, for a region. |
| `export`    | Game modifiers by name or glob into one `timecycle_mods` file. |
| `extract`   | `time.xml`, `weather.xml`, every `w_*.xml` and the modifier files into a folder. |
| `set`, `unset` | Edit a modifier file from the command line. |
| `check`     | Syntax, duplicate names, `numMods`, value counts, and variables the game does not know. Exits with 1 on issues. |
| `fivem`     | A resource from modifier files, with `fxmanifest.lua` declaring them. |

## LODs and occluders

Heavy custom maps draw every HD entity out to its own distance unless something stands in
for it further out. `ath lod` (and the LOD buttons on the Selection tab, over the selected
entity's map file) builds that: a LOD map file over the HD entities and SLOD files above it,
with parent indices, child counts, levels, flags and draw distances set so each level hands
over to the next with no gap. An HD archetype with a `NAME_lod` model of its own gets it as its
parent; the rest are grouped by area under proxies made from their geometry, merged and
simplified, built as `.ydr` drawables (OBJ copies beside them to rework by hand) with a
`.ytyp` for them. Occluders are boxes filled inside
the solid parts of large entities, never outside them, so they hide only what the entity would.
The source map files come back relinked in the output folder; the inputs are not touched.

```sh
ath lod generate stream/ -o lods --name mymap --levels 2 --occluders
ath lod generate stream/house.ymap -o lods --no-proxies --hd-lod-dist 150
ath lod generate stream/ -o lods --within 195,-933,29,300 --archetype "mymap_*"
ath lod occluders stream/ -o occl --kind meshes --voxel 0.25
ath lod check stream/ lods/
```

| Command      | Does |
| ------------ | ---- |
| `generate`   | LOD and up to three SLOD map files, proxy meshes and archetypes, optional occluders; `--lod-map` names LOD models by hand. |
| `occluders`  | Box occluders or occlusion meshes inside large solid entities, added to their map files. |
| `check`      | LOD links as the game follows them: parents past the end of a file, levels out of order, wrong child counts, draw distance gaps, missing parent files. |
