# Changelog

## Unreleased

- World view: rain, snow and lightning, as much as each weather has in `weather.xml`. Drops and
  flakes fall with the wind and stop at roofs, splash, wet the ground and gather in puddles with
  rings; snow lies on the ground, in XMAS too; thunderstorms flash and show bolts. Both renderers
  have all of it, and path traced puddles reflect the map. Options, Weather turns each off and
  sets how much falls; `ath graphics --weather amount=1.5` does too. Traffic drives with its lamps
  on in it.
- World view: traffic (Options, Show traffic). The game's own vehicles drive the map's path nodes
  around the camera: they keep to their lanes and their distance, take turns at junctions, and have
  their lamps on at night, when lights run along the roads further off. Both renderers draw it, and
  DLSS, frame generation and the denoisers follow it. It is for show: nothing of it is selected or
  saved. Off by default; `ath graphics --traffic on --traffic-density 1.5` sets it too.

## 0.1.2 - 2027-01-02

- World view: a texture or model that fails to load is asked for again, where it stayed missing for
  the rest of the session and its surfaces drew white. The log names each failure, and each model
  drawn without one of its textures.
- Path tracing: lamps are lit up to 1 km away instead of only the 128 nearest the camera. Lamp
  range (10 m to 20 km) and Most lamps lit (128 to 65,536) in the ray tracing settings change it,
  and `ath graphics --set lamp_range=5000` does from the command line.

## 0.1.1 - 2027-01-02

- Dragging to move the camera keeps the mouse inside the view, in the world view and the model, ped
  and vehicle viewers. The camera turns however far the drag goes, and the pointer comes back where
  the drag began.
- World view: the sea reaches the horizon. It stopped where the game's water files do, a few
  kilometres offshore, and the island's water stuck out past the main map's, which showed as a
  slanted cut on the horizon. Where the two files overlap the water is no longer drawn twice,
  and with Cayo Perico off the sea closes over the hole its land left. The sea bed around Cayo
  Perico no longer shows as a dark square from high up.
- World view: the map no longer flickers when the camera moves high above it. Single frames drew
  a piece of the clouds in front of everything.
- World view: with Cayo Perico off, its lamps no longer hang over the sea at night.

## 0.1.0 - 2027-01-01

- A setup program: installs for your account without administrator rights, adds a Start menu entry,
  and can put `ath` on `PATH`. The portable `.zip` stays.
- Updates in the app: Settings > Updates looks for a new version, downloads it in the background and
  installs it when Athanor quits or from "Restart to update" in the title bar. Updates are signed,
  and `ath update` does the same from the command line.
- A new logo: a furnace block with an ember at its corner. `athanor.exe` and `ath.exe` now carry it as
  their icon, and the title bar, Settings and the README show it.
- World view: a path traced renderer beside the rasterized one (Options, Ray tracing). The sun,
  sky, lamps, lit signs, reflections, glass, water, grass and trees are traced, with four presets
  and every setting behind them. It needs a card with DXR 1.1.
- DLSS Super Resolution, DLAA, Ray Reconstruction and Frame Generation up to 4x, on the cards that
  have them. The build takes NVIDIA's library from `scripts/fetch-dlss.ps1`.
- Ray tracing no longer stops the view on NVIDIA cards when a large mesh has an odd number of
  indices, and the panel says when the driver is compiling its shaders or the view has stopped.
- World view: three ways it could hang the graphics card are gone. Path tracing a large project ran
  out of texture views, which stopped the view and freed memory the card was still reading; there
  is now room for four times as many, what is out of view makes way, and running out only leaves
  distant meshes out for a moment. Moving something soon after hiding the collision view could free
  a buffer before it was filled. Switching path tracing off could free tree cards still being drawn.
- Hiding the collision view no longer freezes the picture for a fifth of a second.
- `ath graphics` shows and sets all of it from the command line.
- World view: far less drawn for the same picture. Interiors are drawn through their doors and
  windows only, distant objects and shadows use meshes reduced at load, specks are left out,
  shadow maps are kept between frames, and streaming copies run on the GPU's copy queue.
- World view: surfaces hidden behind others are no longer shaded, where measuring shows it pays,
  and frames no longer wait for a second window paint.
- World view: no more holes in the map while a level of detail loads, less pop-in, and fewer
  hitches when picking and adding props. Coarser levels stay loaded behind what is drawn, and
  thousands of small models are no longer freed and loaded again to make room for a few large
  ones.
- The map is searched for what to draw every 12 ms instead of every frame, and a pixel tries only
  the lamps near it.
- The model cache gives memory back when the machine runs short of it, and the log records
  freezes, failed allocations, stack overflows and heap corruption, with a dump.

- Snapping: Snap to Ground and Snap to Grid and Ground now put what is moved on the ground, an
  interior's floor or a prop under it; they did nothing before. Snap to Grid leaves the axes that
  are not dragged alone, and a snapped move or turn can go back to where it began.

- Prop browser: every prop and model as a grid of pictures with a fuzzy search, in a window of its
  own or docked. A click adds one where the view looks. `ath props` does the same search and
  pictures from the command line.
- Adding an entity no longer puts it in a hidden scripted map file, where it did not show, or
  does nothing without a word when nothing is selected. Undo takes an added entity back.

## 0.1.0-alpha.1

The first build. Experimental, very early and rough.

- World viewer with streaming, LODs, terrain, grass, lights, HDR, shadows, time, weather and
  timecycle modifiers.
- Map editor: entities, car generators, LOD lights, grass, occluders, water, trains, path
  nodes, nav meshes, scenarios, interiors and collision, written back whole.
- Archive explorer with editing, CodeWalker XML export and import, text tables and audio banks.
- Model, texture, vehicle and ped viewers; texture dictionary editing.
- `.oiv` and ASI mod management, FiveM resource checks and merging, LOD and occluder
  generation, timecycle editor.
- `ath`, the command line for all of the above that needs no window.
