# FiveM

An optional layer for server map work; the app stays a GTA V tool without it. The FiveM page
(and `ath fivem`) opens a server's `resources` folder as a workspace: its resources under
`[category]` folders, in the order the `server.cfg` beside it starts them (`ensure`, `start`,
`exec`, `ensure [category]`), each switched on or off and moved in the load order. The world
loads only the resources switched on, in that order, and the choices are kept in
`.athanor-workspace.toml` in the folder.

Vehicle and weapon packs get the same checks as maps. The Vehicles & weapons tab (and
`ath fivem addons`) reads every `vehicles.meta`, `handling.meta`, `carcols.meta`,
`carvariations.meta`, `weapons.meta`, `weaponcomponents.meta` and `weaponarchetypes.meta` and
reports what fails in game: mod kit and siren ids shared by two packs, vehicles without a model,
textures, handling or variation, weapons whose model is missing or not registered, components
nothing defines, and entries defined twice. Each vehicle opens in the vehicle viewer, each
weapon in the model viewer, and data files show in the project with what they define. The
manifest check reads what a data file holds rather than trusting its name, and lists layouts
before vehicles and components and archetypes before weapons.

Merge (page tab, or `ath fivem merge`) combines picked resources into one new resource, in load
order: each source's `stream/` files go under `stream/<source>/`, and where several stream one
name only the copy of the source started last is kept, as the server streamed it. `data_file`,
`files` and `dependencies` entries are combined with their paths rewritten; dependencies the
merge itself satisfies are dropped, and so are ones nothing in the workspace provides (reported;
`--keep-missing-deps` keeps them). Resources are merged in the
order the server starts them, so a shared library another picked resource depends on comes
first, and the merged resource `provide`s every merged name. Resources that cannot share one
resource are left out with the reason: escrowed ones, ones with scripts (unless `--scripts`),
and with `--scripts` ones bringing a second `ui_page` or loading their own files by a path built
at run time. Carried Lua scripts are rewritten to share it: globals an earlier source defines
(`Config`) are renamed, and their own files and name point at their folder and the merged name. Each pack's
`_manifest.ymf` keeps a name of its own, data files kept in `stream/` (audio, timecycles) move to
`data/<source>/` with `files` lines, and lines naming no file in their own resource are left out;
level meta, exports, `@` imports of missing resources and names shared with resources outside
the merge whose winner would change are reported. The sources are only
read; `--dry-run` writes nothing, and `--adopt` switches the sources off in the workspace and
starts the merged resource in their place.

```sh
ath fivem resources C:/server/resources
ath fivem set C:/server/resources --disable old_shop --move zz_fixes:1
ath fivem conflicts C:/server/resources -k ymap,ytyp
ath fivem manifest C:/server/resources --all --problems
ath fivem manifest C:/server/resources/[MLO]/house --fix
ath fivem budget C:/server/resources --json
ath fivem budget C:/server/resources --fix --dry-run
ath fivem budget C:/server/resources --fix --fix-textures
ath fivem budget C:/server/resources --restore
ath fivem scan C:/server/resources --fix
ath fivem addons C:/server/resources --list --game
ath fivem remove dt1_21_strm_0.ymap -i 12,13
ath fivem mlo stream/house.ymap --entity 0 --sets set_kitchen,set_tv
ath fivem proxies C:/server/resources -o interiorproxies.meta
ath fivem coords 195.17 -933.78 29.69 90
ath fivem merge C:/server/resources mlo_pack -c mlo --dry-run -v
ath fivem merge C:/server/resources mlo_pack -m 'gabz_*' -x gabz_mrpd --adopt
```

| Command     | Does |
| ----------- | ---- |
| `resources` | Lists resources in load order: on or off, category, streamed files and size. |
| `set`       | Switches resources on or off and moves them; `--reset` goes back to the server's order. |
| `conflicts` | Names more than one resource streams (ymap, ytyp, ytd, ydr, ...), and which one wins. |
| `manifest`  | Checks `fxmanifest.lua` against the files: `data_file` entries naming nothing or not shipped by `files`, meta and audio files (`handling`, `carcols`, `dat151`, wave packs, ...) nothing loads, streamed assets outside `stream/`. `--fix` adds what is missing, `--generate --write` writes a fresh one. |
| `budget`    | Files past the 16 MiB physical or virtual budget the client warns at (from the headers alone), duplicate names, textures not a power of two or without mips. `--fix` shrinks files over the physical budget strictly under it: uncompressed textures are block-compressed, sides over 2048 come down, then the largest textures are halved together; tint palettes (`_pal`) and tiny textures are never touched, and every rewritten file is checked before it replaces the original. `--dry-run` prints the per-texture report without writing, `--fix-textures` resizes odd sides and builds missing mips, `--restore` puts every original kept in `athanor-backup` (beside the `resources` folder) back. Virtual overages (geometry, collision) are reported only |
| `scan`      | One ymap name in two resources, archetypes defined twice, stacked entities in a file or across resources; `--fix` removes copies stacked in one file. |
| `remove`    | A copy of a game map file without some entities and the occluders over them, to stream in its place. |
| `mlo`       | Lists a map file's interior instances, or sets one's default entity sets, group and floor. |
| `proxies`   | An `interiorproxies.meta` for the interiors the resources define. |
| `coords`    | A position and heading as `vector3`, `vector4`, a table, arguments or JSON. |
| `merge`     | Several resources (`-r` names, `-c` categories, `-m` patterns, `-x` to leave out) merged into one named resource in load order; `--dry-run`, `--scripts`, `--replace`, `--keep-missing-deps`, `--adopt`, `--manifest`, `-v` for every overridden name, `--json`. |

`manifest`, `budget` and `scan` exit with 1 when they find errors, so a server's resources can
be checked before a restart.
