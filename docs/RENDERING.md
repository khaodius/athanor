# Ray tracing and DLSS

The world view's Options tab picks the renderer. **Path traced (RTX)** lights the map by rays
alone: no shadow maps, no fixed ambient on what rays reach. It needs a GPU with DXR 1.1 and
builds the map's ray tracing structures in the background, drawing rasterized until they are
ready. Map helpers, outlines and the gizmo are drawn over it as before.

| Preset      | Paths | Bounces | Lamps tried | For |
| ----------- | ----- | ------- | ----------- | --- |
| Performance | 1     | 1       | 4           | Frame rate. |
| Balanced    | 1     | 2       | 8           | The default. |
| Quality     | 2     | 4       | 16          | Fast cards with DLSS. |
| Reference   | 4     | 8       | 32          | Still pictures: no denoiser, frames averaged while the view holds still. |

Below the preset every setting has its own control: the strength of each kind of light, the
softness of sun and lamp shadows, reflections and the roughness they stop at, ray lengths, how
much is kept behind the camera, grass, the limit on bright specks and the denoiser. The denoiser
is NVIDIA's Ray Reconstruction where it runs and the built-in one elsewhere.

**Lamp range** sets how far from the camera lamps are lit, from 10 m to 20 km, and **Most lamps
lit** how many at once, from 128 to 65,536, nearest first. A lamp lights only while it is drawn, so
for far streets raise the LOD distance too.

**Rain, snow and lightning** come with the weathers whose `weather.xml` entry has them, such as
THUNDER and BLIZZARD. Drops and flakes fall with the weather's wind and stop at roofs, rain wets
the ground and gathers in puddles, snow lies on what faces up, and thunderstorms flash and show
bolts. Both renderers have all of it. Path traced, puddles and wet roads reflect the map itself
and lightning casts shadows. Reference averages still pictures, so it leaves lightning out. The
controls are in the Options tab, under Weather.

DLSS works with both renderers: Super Resolution from Quality to Ultra Performance, or DLAA at
native resolution. Frame generation shows two to four frames for each one drawn, as far as the
card allows. It adds a drawn frame of delay; the view already follows the mouse between drawn
frames without it. When something cannot run, the panel says why.

The same from the command line, for the next start:

```sh
ath graphics
ath graphics --renderer path-traced --preset quality --dlss quality --frame-gen x2
ath graphics --set sun_size=1.5 --set bounces=3 --set grass_shadows=off
ath graphics --weather amount=1.5 --weather lightning=off
ath graphics --traffic on --traffic-density 1.5
ath graphics --reset
```

DLSS needs an RTX card and NVIDIA's library in the build. See
[Build from source](../README.md#build-from-source).
