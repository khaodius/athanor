# Streaming and caching

How Athanor decides what to load, keep and free, set against upstream CodeWalker's
`GameFileCache`, `RenderableCache`, `Space` and `RenderLodManager`. Upstream figures are from
its source and default `App.config`.

## Why CodeWalker starts in about 22 seconds

`GameFileCache.Init` and `Space.Init` run one after another on one thread before the world
shows:

| Step | What it does |
| --- | --- |
| `RpfManager.Init` | opens every archive, decrypts every table of contents, builds the name index |
| `InitDlc` | reads `dlclist.xml`, every DLC's `setup2.xml` and `content.xml` |
| `InitManifestDicts` | parses every `_manifest.ymf` |
| `InitGtxds`, `InitMapCaches` | `gtxd.meta` parents, `cache_y.dat` |
| `InitArchetypeDicts` | fully parses every `.ytyp` in the game |
| `InitStringDicts`, `InitVehicles`, `InitPeds`, `InitAudio` | text, vehicle, ped and audio metadata |
| `Space.Init` | map data quadtree, bounds store, every `.ynd` path file, the nav grid |

Athanor builds its index in parallel, from mapped archives, and reads metadata the world view
does not need yet on demand, which is where the difference to 3 seconds comes from. None of
CodeWalker's start-up work makes later streaming faster than ours: it mostly fills dictionaries
we fill lazily or in parallel.

## Streaming at run time

| | CodeWalker | Athanor |
| --- | --- | --- |
| Loader threads | one content thread, one file per loop | all cores but two |
| Request queue | at most 10 files queued | up to six jobs per core in flight, asked again each frame |
| Load order | first asked, first loaded | nearest first, raised away from the view centre; parent map files before children |
| File cache (system memory) | 2 GB, a file goes 10 s after its last use | map files stay 10 s after leaving range (time, not frames); models and textures go straight to video memory |
| Video memory cache | 512 MB geometry, 1 GB textures, an item goes 1 s after its last use | 21 % and 45 % of the adapter's memory, counted as allocated (64 KB pages included), fitted twice a second to what Windows grants, with prepared uploads counted as ours, shrinking only past 92 % of the grant and by at most a quarter a fit; only past the budget, longest unused first, texture dictionaries whole, embedded textures with their model, and nothing used in the last second |
| Uploads per frame | one item per cache per loop | 64 MB or 2 ms of copies when little waits, growing with the backlog to 256 MB or 5 ms; prepared on up to eight worker threads; at most 768 MB prepared and waiting, and nothing new asked for while loaded plus waiting passes the budgets |
| Out of view | nothing loads | the nearest 4096 entities the LOD walk picks outside the view load after what is in view, with their textures, up to four fifths of each budget; they are not kept as used, so they go first |
| LOD swap | a child shows when its model **and all its textures** have loaded; until then the parent draws | the same (see below) |
| Leaf culling | entity box against the frustum | bounding sphere against the frustum |

### Why CodeWalker seems to keep more of what you looked at

Two things, both now matched:

1. CodeWalker counts a model as loaded only once every texture it uses is loaded
   (`Renderable.AllTexturesLoaded` in `GetArchetypeRenderable`). Until then the LOD parent keeps
   drawing, textured. Athanor drew a child the moment its geometry arrived and filled the
   textures in later, so freshly streamed areas flashed blank, and an area coming back after its
   textures were freed looked unloaded. Children now wait for their own texture dictionaries
   too (with *Wait for children* on), and those dictionaries are asked for while they wait.
2. Map files were dropped 300 frames after leaving range: two seconds at 144 fps. They now stay
   10 seconds, CodeWalker's `CacheTime`, at any frame rate.

CodeWalker actually frees video memory sooner than we do: anything not drawn for a second goes,
budget or not. We keep everything until the budget is reached, so turning back to a view that was
behind the camera finds it still loaded. Past the budget, the longest unused and farthest go
first, large models before small: a hundred megabytes used to be thousands of small props, all
loaded again at the next turn.

### What stands in while a level loads

The nearest LOD parent that is loaded with its textures, or, for a parent whose children were on
screen a moment ago, those children. A parent further up than the one just above covers a whole
block, so it stands in only when a sixth of its children are missing. The parents of everything
drawn are kept loaded and asked for when missing, though they are not drawn: they used to be freed
first, and where one was gone the map showed a hole until the model came.

## Refinements adopted

- **Late camera read.** The render thread reads the camera again after the GPU wait and the
  editor commands, just before recording, so input during the wait shows in the same frame.
- **Guard band.** Items are prepared ahead of the frame with a view 0.04 rad wider on every side,
  starting 4 m behind the camera. The late camera reuses them when it has turned or moved within
  that band, and gathers them again otherwise.
- **Load priority.** Models and texture dictionaries load in order of distance to their bounds,
  times 1 straight ahead, 1.5 square to the view and 2 behind. Texture dictionaries were asked
  for in hash order before.
- **Parent map files first.** Map files entering range spawn by depth in the LOD file chain, so
  the coarse levels that cover the view load before the detail that waits on them.
- **Textures before the LOD swap**, as above.
- **Time-based cache ages.** Map files 10 s, video memory items 1 s minimum idle before eviction
  under pressure, grass buffers 5 s, all measured in seconds through a smoothed frame time.

- **Loading ahead of a turn.** Every eighth frame the LOD walk keeps the entities it picked
  but the view culls; their models and texture dictionaries load with whatever capacity the
  visible ones leave, until four fifths of each budget is used.
- **Limits for fast machines.** Upload budgets grow with the backlog (a quarter of it a frame),
  the preparation threads go from a quarter of the cores (at most 4) to half (at most 8), and the
  backlog, in-flight and video memory limits are raised; the video memory fit still keeps the
  process inside what Windows grants.

## Stream log

Once a second the session log (`%LOCALAPPDATA%\athanor\logs\athanor-*.log`) gets an
`athanor::stream` line: frame rate and the worst frame gap, items drawn, map files loaded and
pending, loader jobs, models and texture dictionaries asked for (`again` counts those asked for
again after being freed: high values mean thrashing), what was loaded ahead, copies and their
bytes, dictionaries loaded again at another detail (`remip`), entities left out behind
occluders, interior entities past their LOD distance and in rooms not seen through a portal
(`unseen rooms`, per frame), frames whose items were
gathered again because the camera left the guard band (`guard miss`), evictions, the frames on
which loading was held back (by the backlog, by memory, by either budget), the backlog, both
budgets against what they hold, texture views in use, and the process's video memory against
what Windows grants, then resources waiting on the release thread and its slowest release, the placed-resource heaps (used of held) and the system memory cache with its hits and misses. Budget refits by more than a tenth, use past what Windows grants, a full
texture view heap and a removed GPU device are logged as they happen.

Gaps over 25 ms between shown frames while the camera moves are logged as `camera hitch`, gaps
over 30 ms between world frames as `hitch`, with where the time went. A failed allocation, a stack
overflow, a corrupted heap, an unhandled exception, a renderer thread at one step for 10 s and a
window that stops answering are logged too, all but the first with a minidump beside the log. The
log of a run that was closed holds `closing`; one that ends without it or any of those was ended
from outside.

## Placed resources and the system memory cache

Streamed models and textures are placed resources in 256 MB heaps the renderer suballocates
(buffers, textures on 4 KB alignment where the driver allows, and upload memory, each in heaps
of their own), not committed resources. Freeing a committed resource is a driver allocation
free: flying over a FiveM folder of thousands of map files freed tens of thousands a minute,
the release thread fell 100,000 behind at up to 0.9 s a batch, video memory filled with
resources already let go, and the driver hung. Freeing a placed resource hands its range back
to the heap; an empty heap returns to the driver with one spare kept. Loading also waits while
more than 4096 frees are queued.

Parsed models and texture dictionaries stay in a system memory cache (half again the video memory budgets, within a third of the machine's memory and 16 GB, or
`ATHANOR_RAM_CACHE_MB`), least recently used first, as CodeWalker keeps its 2 GB `mainCache`: what
video memory lets go of comes back from it without being read, inflated and parsed again. A
change to the project's files clears it. Every two seconds it is fitted to what the machine has
left: it shrinks to keep 3 GB of memory free and 5 GB left to commit, and grows back slowly.

## Texture detail by distance

A texture dictionary first used past `ATHANOR_MIP_DIST` metres (48 by default) loads with its
top mip left out, two past twice that and three past four times, never below 64 texels or a
block compressed size that breaks: each step takes a quarter of the memory. Every frame
records the nearest distance each dictionary is used at; one that is now wanted sharper loads
again from the system memory cache and its textures are replaced one by one, the coarse copy
drawing until then, with the replaced views reused only after the frames in flight. Past nine
tenths of the texture budget, dictionaries the camera has left load coarser in the same way.

A dictionary's age for eviction is its own last use, stamped whenever a drawn model needs it,
not the last time one of its textures was found: lookups stop at the first dictionary holding
a texture, so the others a model needed looked unused, were freed, and were asked for again
the next frame. Eviction frees down to a thirty-second under a budget, longest unused and
farthest first (a second of idle counts as much as 50 m), nothing used in the last two
seconds. Textures embedded in a drawable live with its model and count against the model
budget. The two budgets are floors, not walls: each may use what the other leaves, the two
together held to their sum less a sixteenth, so models no longer churn at theirs while far
textures, now smaller, leave the texture budget half empty. A sharper copy on its way is held
against the texture budget until it arrives, sharpening goes a step past what the distance
needs so an approach loads a dictionary again once or twice rather than at every step, and a
dictionary whose textures cannot lose more mips is not loaded again for nothing.

## Occlusion

The box occluders and occlusion meshes of the map files drawn this frame, within 1 km and in
view, are drawn on the CPU into a 320 x 180 depth buffer, rows split across all cores, and
an entity whose bounds (grown by the 1.5 m the camera may move before the frame is drawn) lie
behind them wherever they show is left out, as the game culls. Since the frame may be drawn
from up to 1.5 m away, the area tested also grows by how far that move can slide the edges
of the nearest occluders over it (parallax), so nothing next to a near wall drops out while
flying past it. Occluders cut by the near plane
are clipped, an occluder holding the camera is skipped, nothing is culled while the camera is
in an interior room, and bounds crossing the edge of the view always count as seen. The
buffer is drawn from the frame's own camera, so it is never frames behind as a GPU depth
pyramid read back would be. Occluded entities keep their models and dictionaries loaded.
"Hide what occluders cover" in the render options turns it off, for an interior a pack placed
inside a game occluder it did not edit out.

Interior entities past their own LOD distance are left out, as in the game: a FiveM folder's
hundred interiors otherwise each drew every prop from across the map. From outside an
interior, as in the game, only the limbo (the shell's outside) and the rooms behind a portal
in view are drawn; with the camera in a room, or for an interior without portals, all are.
Lamps in an interior's rooms light only interior surfaces, flagged so or not. Items are sorted by
archetype and then distance, so an archetype's copies fall into runs of the same mesh and
texture detail, each one instanced draw a part.

Items are gathered for the next frame while the GPU draws the last one, with a guard band
around the view so the camera read just before recording can still use them. The band widens
at once to half again the camera's last move and turn between the two reads, and narrows
slowly once it calms, so a fast flight or a quick turn no longer gathers every frame twice.

## Not adopted

- The single content thread and the 10-file queue: they are why CodeWalker streams slowly.
- Unloading video memory one second after last use regardless of budget: it throws away what
  the user just looked at.

## FiveM load order

Only what FiveM loads is applied: files under each resource's own `stream` folder, and files
its manifest names in `data_file` lines (wildcards included). Backups and other copies a
resource carries elsewhere, of any kind, are left out, and how many of each kind is logged.

A project folder of FiveM resources is applied in the order the server starts them: resources
in a `[category]` folder in name order, case ignored, nested categories likewise, and files in
no resource last. Later files win, so where several resources stream a file of the same name
(a `.ymap`, a `.ytyp`'s archetypes, a model or texture dictionary) the one started last shows,
as on the server. Each such name is logged at load under `athanor::fivem` with the winning resource
and the ones it overrides, and an interior that cannot be read is logged with the reason (no
`.ytyp` defines it, the `.ytyp` is escrowed or unreadable, or it is not an interior there).

## What a frame draws

Measured on an RTX 5080 over a city of FiveM interiors before this: 20 to 33 ms of GPU time a
frame while flying (shadows 5 to 8, opaque 8 to 14, copies up to 15) and 8 to 18 ms of CPU.

- Interiors are drawn through their portals. From outside, a room's entity draws only when it
  lies in the directions of a portal into the room, chained through the rooms between, and beyond
  that portal. Rooms within 60 m that no portal shows stay loaded.
- Entities under 1.5 pixels across are left out, an interior's under 3 from outside it.
- Meshes get reduced versions as they load (`athanor-world/src/reduce.rs`): vertices snapped to nested
  grids of 1/512 to 1/8 of the mesh, each grid's cell the most a surface moves. The view draws the
  coarsest within 0.75 pixels, a shadow cascade the coarsest within one of its texels. Foliage and
  railings keep the versions that keep their surface. `ATHANOR_FULL_MESHES=1` draws the originals.
- Shadow cascades are kept while the view, the light and what is loaded hold still, and otherwise
  redrawn in turn, every 2 to 8 frames, near ones the most often.
- Models and textures are copied on the GPU's copy queue, beside the drawing.
- The LOD walk runs across all cores, and what it finds stands for 12 ms while the camera stays
  inside the band it was culled with.
- A pixel tries only the drawable lights that reach its cell of a 32 x 32 x 8 grid of 4 m cells
  around the camera, among those that reach its draw.
- Draws whose texture has no transparent texel (checked as it loads) skip the alpha test, so the
  GPU can reject what they hide before shading it, and draw into the shadow map with no pixel
  shader at all.
- Large surfaces are drawn into the depth buffer first, and shaded after: solid ones, and without
  multisampling the alpha-tested ones too. Every 600 frames a few frames are timed with and
  without this pass and the faster way is kept.
- A frame starts as soon as the window has painted since the last one started.

The `perf:` line in the session log, every ten seconds, gives each stage's CPU and GPU time,
the triangles, vertices and pixels of the depth and opaque passes, and what the depth-first pass
gained in its trials.
