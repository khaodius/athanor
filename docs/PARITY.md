# CodeWalker parity

Where Athanor stands against [CodeWalker](https://github.com/dexyfex/CodeWalker) for GTA V legacy.
Ticked items are done, open ones are not, and an item that is partly done says what is left.
Last checked against both programs' sources on 1 January 2027.

## What is missing, in short

- **Rendering**: deferred shading, LOD lights that light the ground, and fragment window glass.
- **Editing**: audio zones and emitters, the map manifest (`_manifest.ymf`), undo for adding and
  deleting anything other than entities and collision parts, generating LOD lights and nav meshes.
- **Formats**: particles, cloth dictionaries, expressions, move networks, cutscenes, compiled
  shaders, vehicle and waypoint records.
- **Tools**: bulk extraction by kind, FBX import, the audio, cutscene and record viewers, the
  material and light editors.

## Rendering

- [x] Terrain layer blending (`terrain_cb_w_4lyr*`): four diffuse and normal layers mixed by the
      second vertex colour and the lookup mask, as `TerrainPS` does.
- [x] Tint palettes (`TintPaletteSampler`): trees, props and weapons pick their colour from a
      palette row chosen by the entity's tint index (trees use the second vertex colour).
- [x] Grass batches: instanced `grass_batch` drawing with wind, from the ymap's instance lists
      (the "Show grass" toggle).
- [x] Tree LOD billboards (`trees_lod`, `trees_lod2`): camera-facing cards, as `TreesLodShader`.
- [x] Rigid models placed by their bones: a fragment's default pose, else the skeleton's rest
      transforms chained to the root, as `Renderable.Init`.
- [x] Wind on foliage (CodeWalker's wind vector and `GeomWindMotion`) and static
      `globalAnimUV0/1`; clips that move textures on signs and screens (`ycd`).
- [x] Second diffuse (`DiffuseSampler2`), detail maps (`DetailSampler`, `detailSettings`).
- [x] Decal variants: dirt decals (`DirtDecalMask`), normal-only and spec-only decals, vertex
      alpha on blended surfaces.
- [x] Cables (`cable.sps`): power lines drawn as line lists, as `CableShader`.
- [x] Drawable lights (the "HD lights" toggle): point, spot and capsule lights with
      CodeWalker's attenuation, the 128 nearest within 120 m, lit forward per pixel.
- [x] LOD lights and distant lights drawn as sprites at night (the "LOD lights" toggle), as
      `DistantLightsShader`.
- [ ] Deferred shading (`DeferredScene`): a G-buffer, light volumes, LOD lights as volumes.
- [x] Skydome and cloud hats (`clouds.xml`), water, height fog.
- [x] Occluders hide what they cover, as in the game.
- [x] Post: the scene in HDR, bloom (`PPBloomFilter*`) and the filmic curve after it.
- [x] Post: GPU luminance adaptation (`PPReduceTo0D`, `PPLumBlend`), exposure easing toward
      the scene's mean luminance.
- [x] Anti-aliasing: the scene multisampled (the viewer's 1/2/4/8 setting, lowered to what the
      device supports), resolved before bloom, its depth carried into the output for the helpers.
- [x] Post: supersampling, through the resolution scale (0.25 to 2 times the view's size).
- [x] Beyond CodeWalker: a path traced renderer, DLSS and frame generation.
- [x] Shadow cascades: four, 24 m to 900 m, in one atlas, casters culled per cascade.
- [x] Skeletons (the "Show skeletons" toggle): bones and parent links over the world.
- [x] Skinned drawables posed by their skeleton (peds, vehicles), in the ped and vehicle
      viewers: GPU skinning with bones from clip dictionaries, root motion, thigh roll copy.
- [x] Car generators drawn with their vehicle model (the "Show car generators" toggle);
      wheels are left out, and a generator with no model shows CodeWalker's default car
      whatever its pop group.
- [x] Population zones (`PopZones.cs`, popzone.ipl) drawn as boxes.
- [x] Heightmaps and watermaps (`heightmap.dat`, `waterheight.dat`) drawn as CodeWalker draws
      them: height surfaces, river ribbons, lake and pool boxes.
- [ ] Fragment window glass geometry (`renderfragwindows`).
- [x] Ymap time and weather filters (the manifests' `HoursOnOff` and `WeatherTypes`).
- [x] Timecycle modifiers (`TimecycleMods.cs`), base, update and DLC files; beyond CodeWalker:
      map modifier boxes and project modifier files light the view, and a timecycle editor
      (modifiers, weather keyframes, `weather.xml`) with live preview, save and FiveM export.
- [x] Anisotropic filtering toggle; "wait for children to load".
- [x] Ymap view (only the listed map files, with dynamic LOD or root/children entities) and
      model view (one archetype at the origin); DLC level selection.
- [x] Detail distance: scales grass, car generator and drawable light distances.
- [x] Model viewer window (ModelForm), opened from the explorer for `.ydr`, `.ydd` and `.yft`:
      orbit, pan and zoom, LOD choice, drawables shown or hidden, render modes, wireframe, grid,
      turntable; embedded and shared textures (archetype dictionary and its parents); Save As,
      Save All Textures, Save Shared Textures, and OBJ export of the shown LOD.
- [x] Texture viewer window (YtdForm): mips, fit or 1:1, save one or all as DDS or PNG.
- [x] World render modes: textures, normals, tangents, vertex colours and texture coordinates;
      perspective, orthographic and 2D map cameras.
- [ ] Model viewer: skeletons, collision meshes, lights, and the material and light editors
      (ModelMatForm, ModelLightForm).

## Formats (read)

Present: RPF, ytd, ydr, ydd, yft, ybn, ymap, ytyp, ynd, ynv, rel, PSO/RBF/meta, cache.dat, dds,
heightmap.dat, waterheight.dat, popzone.ipl.

- [x] ycd bone animation (clips, clip lists, cached quaternion channels), carcols kits and
      colours, carvariations, vehicles.meta, peds.meta and peds.ymt, ped variation files
      (`CPedVariationInfo`), ped component files from folders and FiveM `ped^file` names.
- [x] gxt2 (text tables) both ways, and awc (audio wave containers) read and decoded: PCM and
      IMA ADPCM streams, multichannel blocks, encrypted files (`ath gxt2`, `ath awc`).
- [x] rel (audio game data): items by name and type with their raw words, and the placed zones,
      rules and emitters. Typed fields are still to do.
- [ ] yed (expressions), yfd (frame filters), yld (cloth), ypt
      (particles), ypdb (pose matcher), yvr and ywr (vehicle and waypoint records), mrf
      (move networks), cut (cutscenes), fxc (shaders), distantlights.dat, carmodcols,
      vehiclelayouts. `_manifest.ymf` is read for the world and shown as XML.

## Formats (write)

- [x] RPF writing: add, replace, rename, delete, new folder, new archive, archives inside
      archives, OPEN or AES tables, defragment (`athanor_rpf::Tree`; `ath new/pack/add/rm/rename/
      mkdir/defrag`). NG archives become OPEN when edited, as CodeWalker requires.
- [x] The explorer's edit mode over `athanor_rpf::Tree`.
- [ ] PSO write-back for xml edits inside binary metas, OpenFormats, hex editing (the hex view only
      reads).
- [ ] XML export and import for every resource type (`MetaXml`, `XmlMeta`), as the RPF
      Explorer's "Export XML" and "Import XML". Done: meta (ymap, ytyp, ymt), PSO and RBF
      export, ytd, ybn, ydr, ydd, yft and ynd both ways (`ath xml`, the explorer's "Export XML…"
      and, in edit mode, "Import XML…"), and ynv through the nav mesh editor and
      `ath navmesh`. Still to come: PSO and RBF import, ycd, ypt, yld, yed, ywr,
      yvr, ypdb, yfd, awc, fxc, rel, mrf, cut, cache and heightmap.
- [x] Texture editing as YtdForm has it: replace, add, remove, resize, change format and
      make mips, in the texture viewer and `ath texture`; embedded textures in models too.
- [x] Meta writing (`meta_write`): data blocks, structure and enum infos gathered from the
      game's files, CodeWalker's page layout; structures copied with everything they point to.
- [x] Building ymaps from scratch and writing them whole when they grow (`map_write`); the
      editor's own map file saves as `new_map.ymap`.
- [x] Building ytyps from scratch and writing them whole (`map_write::write_ytyp`): archetypes
      edited, removed, added (CodeWalker's defaults, or from a drawable as "New archetypes from
      YDR" does), interiors written whole (`mlo`): entities, rooms, portals and entity sets.
- [x] ynd and train tracks written whole from the editor.
- [ ] rel writing.
- [x] ybn written whole from an owned model (`ybn::Ybn`): material tables, edge links,
      triangle areas, quantization, BVH (CodeWalker's BVHBuilder), shrunk vertices and octants
      for plain meshes, composite child boxes, matrices and flags rebuilt where edited.
- [x] ynv written whole as CodeWalker's builder lays a cell out (joined corners, adjacent
      areas, polygon boxes, sector tree with points), read and written as CodeWalker's XML;
      `NavBuilder` splits world polygons into cells with cross-cell links.
- [x] Scenario regions (ymt) written whole: look-ups rebuilt from the points, the accel grid,
      chaining graph, clusters, entity overrides copied.

## Beyond CodeWalker: mod management (OpenIV's place)

- [x] `.oiv` packages: assembly.xml format 2, every command (add, delete, archive, xml and
      text edits, defragmentation), installed into a mods folder or the game folder, with a
      journal and undo (`ath oiv`, the explorer's Mods window).
- [x] ASI and ScriptHookV manager: loader and ScriptHook checks, plugins switched on and off,
      added and removed (`ath asi`, the Mods window).
- [x] Explorer: Strings tab (gxt2 edit and save), Sound tab (play and export awc), places,
      favorites, recent folders and mods markers that show what a mods file replaces.

## Editor engine (project)

- [x] Entities: move, rotate, scale, add, duplicate and delete, saved into the ymap.
- [x] Entities picked by the surface under the mouse (beyond CodeWalker, whose box test never
      gives a building's LOD shell around the camera); small props still by their boxes.
- [x] Shift+Delete removes an object at every level of detail, deletes are undone until saved,
      and a save corrects the child counts of the LODs that lost entities.
- [x] Car generators: edit and delete, saved into the ymap.
- [x] Car generators: add (CodeWalker's defaults), saved as a grown inline array.
- [x] Time cycle modifiers and box occluders: add, edit, delete, saved into the ymap.
- [x] LOD lights: add, move, delete and set every field, written to both lodlights and distlodlights maps.
- [x] Grass batches: paint on the ground (collision raycast), erase, split, add, delete, set fields; saved whole.
- [x] Occlusion meshes: triangles shown and picked in the occlusion mode, added, moved, deleted, whole meshes added and deleted; saved whole.
- [x] MLO rooms, portals and entity sets: add, copy, edit every field, delete (portals and
      entities of a removed room kept right, which CodeWalker leaves to the user); interior
      entities added into the room they land in (or the selected entity's), moved between
      rooms, portals and sets, deleted; room bounds fitted to their entities and the interior's
      to its rooms; problems the game would trip on listed. `ath interior` shows, checks, fits
      bounds and puts loose entities into rooms from the command line.
- [x] Path nodes and links (ynd): move (across areas), add (linked to the selection), delete,
      link, unlink, link flags; areas kept sorted and links renumbered; `.ynd` written whole.
- [x] Nav mesh polygons moved (shared corners follow), flags set, added (grown from the
      selected polygon's side, or a 2 m square), copied and removed (sides of the cells around
      renumbered); points and portals added, copied, set and removed; new cells made where none
      exist; cells imported from and exported to CodeWalker XML; each edited cell written
      whole. `ath navmesh` shows, checks, converts and rebuilds cells.
- [x] Scenario points (position, heading, type, model set, interior, map, group, hours,
      probability, radius, flags) added, copied, removed; chain nodes and edges (action, nav
      mode, speed) added, moved, set and removed; clusters (sphere, spawn delay, all required)
      added and removed; new region files; regions written whole with new names added to
      their look-ups. `ath scenario` shows, checks, moves and rebuilds regions.
- [x] Train tracks: nodes moved, typed, inserted after the selection, removed; track files saved.
- [x] The move and rotate widget on every movable item (car generators, LOD lights, grass
      batches, water quads, collision files, modifiers, occluders, path, train, nav and
      scenario points), with undo; arrow keys nudge, Delete removes, Ctrl+D duplicates (a car
      generator one bay to its side), End drops to the ground, Insert adds under the mouse.
- [x] Water, calming and wave quads: move, edit every field, add, duplicate, delete;
      `water.xml` and `water_heistisland.xml` written.
- [x] Collision files picked by their triangles (a project's own `.ybn` files too) and moved
      whole: composite child placements, child boxes and the BVH shifted, the `.ybn` written.
- [x] Collision bounds, polygons and vertices, as CodeWalker edits them: a click picks the
      polygon (the vertex within 10 cm, a shape bound whole), Backspace selects its bound then
      its file; bounds move, turn and scale, polygons move, turn and scale, vertices move;
      materials (type, procedural id, room, ped density, flags, colour), bound margins, shape
      sizes and composite type and include flags set; triangles, boxes, spheres, capsules and
      cylinders added, bounds of every type added, polygons, vertices and bounds deleted and
      copied, with undo; the `.ybn` written whole. Interiors' own collision is edited the same way.
- [ ] Audio zones, rules and emitters: shown and picked with their outer bounds, not yet edited
      (CodeWalker's EditAudio panels).
- [ ] Entity and archetype extensions: shown and picked, not yet edited.
- [x] Multi-selection: Ctrl+Shift+click adds entities and items, which move, turn and delete
      together. Scaling applies to one at a time, where CodeWalker scales them together.
- [x] Undo and redo of moves, turns, scales and field edits for every kind the widget moves, of
      adding and deleting entities, and of every change to a collision file.
- [ ] Undo of adding and deleting everything else (CodeWalker does not undo these either).
- [x] Snapping to the ground, a grid or both, and by angle.
- [ ] Generators: LOD lights from drawable lights, nav meshes from collision.
- [x] LOD generation (beyond CodeWalker): LOD and SLOD1-3 map files over a selection's HD
      entities with parent indices, child counts, levels and draw distances; existing
      `NAME_lod` models matched, proxies merged and simplified (`.ydr`, OBJ and `.ytyp`); box and
      mesh occluders filled inside solid entities; LOD link checks (`ath lod`).
- [x] Project files (`.cwproj`), read and written as CodeWalker writes them, with new ymap, ytyp,
      ybn, ynd, ynv, trains, scenario and audio entries.
- [ ] The map manifest (`_manifest.ymf`, EditProjectManifestPanel) generated from a project. FiveM
      resources get their `fxmanifest.lua` generated, which is a different file.

## Tools

- [x] Ped viewer (PedsForm): every ped of the game, DLC and FiveM resources; component
      drawable, alternate and texture; props by anchor; any clip dictionary's clips played with
      speed, pause and root motion; a log of missing, escrowed and unreadable files.
- [x] Vehicle viewer (VehicleForm): high detail model, wheels copied and mirrored, the
      convertible roof clip; beyond CodeWalker, mod kit parts on their bones, extras, sign
      texture liveries and paint by layer. Wheel rims (carcols wheel lists) are not shown.
- [x] `ath vehicles` and `ath peds` open the viewers; `ath actors` lists, shows and checks
      peds and vehicles from the command line.
- [x] Key extraction from the executable, cached and checked (ExtractKeysForm; `ath keys`).
- [x] Hash generator, hash lookup and binary search through every archive (JenkGenForm,
      JenkIndForm, BinarySearchForm); `ath hash`.
- [x] Extraction of files, folders and nested archives, and of one file's textures (`ath extract`,
      `ath textures`, the explorer).
- [ ] Extraction by kind across the whole game: raw resources, scripts, shaders and textures
      (ExtractRawForm, ExtractScriptsForm, ExtractShadersForm, ExtractTexForm).
- [ ] World search for entities and archetypes by name (WorldSearchForm). The prop browser and
      `ath find` search archetypes and files, not placed entities.
- [ ] FBX import (ImportFbxForm), the audio explorer (AudioExplorerForm), and the cutscene, clip,
      shader and record viewers (CutsceneForm, YcdForm, FxcForm, YvrForm, YwrForm).

Out of scope: GTA V Enhanced and the Gen9 asset converter (ConvertAssetsForm).
