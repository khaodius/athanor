//! The world's pipelines: one vertex layout, three blend classes (opaque, alpha-tested,
//! alpha-blended), and the sky. Lighting follows CodeWalker's: a directional light from the
//! timecycle, its ambient term, and natural and artificial ambient light from above and below,
//! weighted by the vertex colour's red and green, then tone mapped.

use anyhow::{Context, Result, anyhow};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use crate::device::{blob_bytes, compile, shader};

/// Per-draw root constants: the world matrix's three rows, then whether the part is emissive
/// (word 12) and the selection highlight's strength (word 15; negative for the hover highlight), the material (16 to 23), and
/// terrain blending (24 to 35): four layer textures, their four normal maps, the lookup mask
/// and the blend mode, each texture as an index into the descriptor heap; then the tint (36 to
/// 39): the palette's heap index, the mode and the entity's palette row.
pub const DRAW_WORDS: u32 = 52;
/// First root constant of the extra texture words: diffuse 2 and detail map.
pub const EXTRA_WORD: u32 = 40;
/// First root constant of the tint words.
pub const TINT_WORD: u32 = 36;
/// First root constant of the terrain words.
pub const TERRAIN_WORD: u32 = 24;
/// A terrain texture that is missing.
pub const NO_TEXTURE: u32 = u32::MAX;
/// The per-frame constant buffer, in float4s; see [`FrameConstants`].
pub const FRAME_VECTORS: usize = 61;

/// The per-frame constants, laid out as the shaders read them.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameConstants {
    pub vp: [[f32; 4]; 4],
    /// xyz camera position, w exposure.
    pub cam: [f32; 4],
    /// xyz towards the light, w 1 when HDR is on.
    pub light_dir: [f32; 4],
    pub light_col: [f32; 4],
    pub light_amb: [f32; 4],
    pub natural_up: [f32; 4],
    pub natural_down: [f32; 4],
    pub artificial_up: [f32; 4],
    pub artificial_down: [f32; 4],
    /// Height fog: x start distance, y extinction per metre at the base height, z most
    /// opacity, w height falloff per metre.
    pub fog: [f32; 4],
    /// rgb the fog's colour near the camera, w the base height.
    pub fog_col: [f32; 4],
    /// The view ray basis: right × tan(fov/2) × aspect, up × tan(fov/2), forward.
    pub ray_right: [f32; 4],
    pub ray_up: [f32; 4],
    pub ray_fwd: [f32; 4],
    /// x render mode, y seconds, z drawable lights, w unused.
    pub opts: [f32; 4],
    pub zenith: [f32; 4],
    pub zenith_transition: [f32; 4],
    /// Blend start, east blend, west blend, transition position.
    pub zenith_constants: [f32; 4],
    pub azimuth_east: [f32; 4],
    pub azimuth_west: [f32; 4],
    /// rgb colour, w position.
    pub azimuth_transition: [f32; 4],
    /// x sky HDR, y stars, z sun disc size, w moon disc size.
    pub sky: [f32; 4],
    /// xyz towards the sun.
    pub sun_dir: [f32; 4],
    /// rgb sun colour × HDR, w HDR.
    pub sun_col: [f32; 4],
    /// Mie phase, scatter, size, intensity.
    pub sun_constants: [f32; 4],
    pub sun_disc_col: [f32; 4],
    /// xyz towards the moon, w intensity.
    pub moon_dir: [f32; 4],
    pub moon_col: [f32; 4],
    /// World to each shadow cascade: x and y to -1..1, z to 0..1.
    pub light_vp: [[[f32; 4]; 4]; 4],
    /// x 1 when shadows are on, y one texel in UV, z depth bias.
    pub shadow: [f32; 4],
    /// CodeWalker's wind vector: x and y strength, z and w phase.
    pub wind: [f32; 4],
    /// The directional light as the timecycle gives it, for the clouds; `light_col` has its
    /// hue matched to the game's on the world by day.
    pub cloud_light: [f32; 4],
    /// The interior artificial ambient light from above and below, which lights surfaces inside
    /// interiors in place of `artificial_up` and `artificial_down`.
    pub interior_up: [f32; 4],
    pub interior_down: [f32; 4],
    /// The weather: x rain, y snow falling, z how wet the ground is, w the snow lying on it.
    pub storm: [f32; 4],
    /// rgb what a lightning flash lights the map with, w the weather's clock in seconds.
    pub storm_flash: [f32; 4],
    /// xyz towards the lightning, w how bright the clouds around it are.
    pub bolt_dir: [f32; 4],
    /// xyz the way the rain falls.
    pub rain_dir: [f32; 4],
    /// The map from above, which tells what is open to the sky: x the picture's heap index, y 1
    /// when there is one, z its depth bias, w its width in texels.
    pub shelter: [f32; 4],
    pub shelter_vp: [[f32; 4]; 4],
}

const _: () = assert!(std::mem::size_of::<FrameConstants>() == FRAME_VECTORS * 16);

const COMMON: &str = concat!(
    r#"
// hl: x emissive, y camera-facing card, z sways in the wind, w highlight. mat: x bumpiness, y specular intensity, z has a normal map, w
// has a specular map. specMask: the specular map's channel weights.
// tint: x palette heap index, y mode (0 none, 1 first colour's blue, 2 second colour's, 3 the
// grass instance's colour), z row, w 1 inside an interior.
// extra: x second diffuse and y detail map by heap index, z flags (1 second diffuse, 2 detail
// map), w decal variant (2 dirt, 5 specular only); detailSettings: CodeWalker's, y strength and
// zw tiling, or a dirt decal's channel mask.
// terL and terN: terrain layer textures and normal maps by heap index; terM: x lookup mask, y
// blend mode (0 none, 1 vertex colour, 2 mask blended by colour alpha, 3 mask), z has layer
// normal maps.
cbuffer Draw : register(b0) {
    float4 w0; float4 w1; float4 w2; float4 hl; float4 mat; float4 specMask;
    uint4 terL; uint4 terN; uint4 terM;
    uint4 tint;
    uint4 extra; float4 detailSettings;
    // Which drawable lights reach this draw's bounds, one bit each.
    uint4 lightMask;
};
"#,
    include_str!("shaders/frame.hlsl"),
    r#"// Every texture in the descriptor heap, for the draws that pick several by index.
Texture2D heapTex[HEAP_SIZE] : register(t0, space1);
// First a grid of the lights that reach each cell around the camera, 32 x 32 x 8 cells of 4 m
// with those at its edges open outward, one bit a light; then the lights.
ByteAddressBuffer lightData : register(t0, space2);
Light lightNumber(uint k) {
    uint o = 131072 + k * 80;
    uint4 a = lightData.Load4(o), b = lightData.Load4(o + 16), c = lightData.Load4(o + 32);
    uint4 d = lightData.Load4(o + 48);
    Light l;
    l.pos = asfloat(a.xyz); l.falloff = asfloat(a.w);
    l.col = asfloat(b.xyz); l.falloffExp = asfloat(b.w);
    l.dir = asfloat(c.xyz); l.kind = c.w;
    l.coneInner = asfloat(d.x); l.coneOuter = asfloat(d.y);
    l.extent = asfloat(d.z); l.flags = d.w;
    l.plane = asfloat(lightData.Load4(o + 64));
    return l;
}

// CodeWalker's deferred light: point, spot or capsule, with its attenuation curve.
float3 oneLight(Light l, float3 wp, float3 n, float3 diff, float specAmt, float3 view,
        bool inside) {
    if ((l.flags & 1) && !inside) return 0;
    if ((l.flags & 2) && inside) return 0;
    float3 sr = l.pos - wp;
    // CodeWalker's culling plane: nothing past it is lit, so a lamp stays in its own room.
    if ((l.flags & 8) && dot(sr, l.plane.xyz) - l.plane.w > 0) return 0;
    if (l.flags & 4) specAmt = 0;
    if (l.kind == 4) {
        float3 e = l.dir * (l.extent * 0.5);
        float t = saturate(dot(-sr + e, 2 * e) / max(dot(2 * e, 2 * e), 1e-4));
        sr = (l.pos - e + 2 * e * t) - wp;
    }
    float d = length(sr);
    if (d >= l.falloff || d <= 1e-4) return 0;
    float3 ld = sr / d;
    float q = d / l.falloff;
    float amt = saturate((1 - q) / (1 + q * q * l.falloffExp));
    if (l.kind == 2) {
        float ang = acos(clamp(-dot(ld, l.dir), -1, 1));
        if (ang > l.coneOuter) return 0;
        amt *= saturate(1 - (ang - l.coneInner) / max(l.coneOuter - l.coneInner, 1e-4));
    }
    float lit = saturate(dot(ld, n)) * amt;
    if (lit <= 0) return 0;
    float3 refl = reflect(view, n);
    float sp = max(exp(saturate(dot(refl, ld)) * 10) - 1, 0);
    return l.col * (diff * lit + 0.00006 * sp * specAmt * amt);
}
// Only the lights the draw's mask names: those whose range reaches its bounds.
float3 localLights(uint4 lm, float3 wp, float3 n, float3 diff, float specAmt, float3 view,
        bool inside) {
    float3 sum = 0;
    // And of those, the ones that reach the pixel's cell: a street's worth of ground reaches
    // every lamp along it, and each of its pixels tried them all.
    int3 cell = clamp(int3(floor(wp * 0.25) - floor(cam.xyz * 0.25)) + int3(16, 16, 4),
        0, int3(31, 31, 7));
    lm &= lightData.Load4(((cell.z * 32 + cell.y) * 32 + cell.x) * 16);
    [unroll] for (uint w = 0; w < 4; w++) {
        uint m = lm[w];
        [loop] while (m != 0) {
            uint k = w * 32 + firstbitlow(m);
            m &= m - 1;
            sum += oneLight(lightNumber(k), wp, n, diff, specAmt, view, inside);
        }
    }
    return sum;
}
Texture2D tex : register(t0);
// Anisotropic or trilinear, as the filtering toggle sets it; the pipelines are made again when
// it changes. A static sampler cannot back a dynamically indexed sampler array.
SamplerState smp : register(s0);
Texture2D<float> shadowMap : register(t1);
Texture2D bumpTex : register(t2);
Texture2D specTex : register(t3);
SamplerComparisonState shadowSmp : register(s2);

// How much of the directional light reaches a point: a 3x3 filtered shadow map lookup, fading
// out towards the map's edge.
float shadowAt(float3 wp) {
    if (shadowParams.x < 0.5) return 1.0;
    // The nearest cascade that holds the point, each a quarter of the atlas.
    [unroll] for (uint k = 0; k < 4; k++) {
        float4 lp = mul(lightVP[k], float4(wp, 1));
        float2 uv = lp.xy * float2(0.5, -0.5) + 0.5;
        if (any(uv <= 0.01) || any(uv >= 0.99) || lp.z >= 1.0) continue;
        float2 auv = (uv + float2(k & 1, k >> 1)) * 0.5;
        float d = lp.z - shadowParams.z * (1 + k);
        float s = 0.0;
        [unroll] for (int y = -1; y <= 1; y++)
            [unroll] for (int x = -1; x <= 1; x++)
                s += shadowMap.SampleCmpLevelZero(shadowSmp, auv + float2(x, y) * shadowParams.y, d);
        s /= 9.0;
        // Only the last cascade fades out at its edge.
        if (k < 3) return s;
        float2 e = saturate(min(uv, 1.0 - uv) * 20.0);
        return lerp(1.0, s, min(e.x, e.y));
    }
    return 1.0;
}
"#,
    include_str!("shaders/storm.hlsl"),
    r#"
// How open to the sky a point is, from the map as seen from above, along the way the rain falls.
// Past its edge everything is.
float openAt(float3 wp) {
    if (shelter.y < 0.5) return 1.0;
    float3 p = mul(shelterVP, float4(wp, 1)).xyz;
    float2 uv = p.xy * float2(0.5, -0.5) + 0.5;
    float2 edge = min(uv, 1.0 - uv);
    if (min(edge.x, edge.y) <= 0.005) return 1.0;
    float2 at = uv * shelter.w - 0.5;
    int2 b = int2(floor(at));
    float2 f = at - b;
    float z = p.z - shelter.z;
    Texture2D top = heapTex[(uint)shelter.x];
    float4 s = float4(top.Load(int3(b, 0)).r, top.Load(int3(b + int2(1, 0), 0)).r,
        top.Load(int3(b + int2(0, 1), 0)).r, top.Load(int3(b + int2(1, 1), 0)).r) >= z;
    float o = lerp(lerp(s.x, s.y, f.x), lerp(s.z, s.w, f.x), f.y);
    return lerp(1.0, o, saturate(min(edge.x, edge.y) * 20.0));
}
// A surface's: looked up a little off it, or a wall would stand in its own shelter.
float openOn(float3 wp, float3 gn, bool inside) {
    return inside ? 0.0 : openAt(wp + gn * 0.2);
}

// Water, as CodeWalker's water shader draws it. The words of a water draw: mat.xyz the
// ripples' speed, scale and bumpiness, mat.w the mode (0 surface, 1 river foam, 2 shore foam);
// extra.xyz the heap indices of graphics.ytd's waterbump, waterbump2 and waterfog, extra.w the
// river's flow map, each 0xFFFFFFFF when missing.
static const uint NO_TEX = 0xFFFFFFFF;

// The game's ripples (water_river's RippleNormal): both waterbump maps at two offsets, moved
// along the flow and cross-faded by phase. Returns the slope to add to the surface normal.
float2 waterRipples(float2 wp, float2 flow, float3 rp, uint b1, uint b2) {
    float4 fp = waterFlowParams();
    float2 f = flow * rp.x;
    float4 o = -f.xyxy * fp.xxyy + wp.xyxy;
    float m = min(length(f), 1.0);
    float2 ua = o.xy * rp.y * 2.3;
    float2 ub = (o.zw * rp.y + 0.5) * 2.3;
    float4 a = float4(heapTex[b1].Sample(smp, ua).xy, heapTex[b1].Sample(smp, ub).xy);
    float4 b = float4(heapTex[b2].Sample(smp, ua).xy, heapTex[b2].Sample(smp, ub).xy);
    float4 r = ((b - 0.5) * m + a + 0.5) * 2.0 - 2.0;
    r *= fp.zzww;
    return (r.xy + r.zw) * rp.z;
}

// The surface normal: the geometry's, tilted by the ripples as far as `amount` (the first
// vertex colour channel, or a water quad's corner alpha) says. Far off the ripples settle,
// as their mip maps would, so distant water does not sparkle or band.
float3 waterNormal(float3 wp, float3 gn, float amount, float2 flow, float3 rp, uint4 wt) {
    if (wt.x == NO_TEX || wt.y == NO_TEX) return gn;
    float fade = saturate(1.0 - distance(wp, cam.xyz) / 3000.0);
    float2 s = waterRipples(wp.xy, flow, rp, wt.x, wt.y) * amount * fade;
    if (storm.x > 0.0) s += rainRings(wp.xy, fwidth(wp.x) + fwidth(wp.y)) * openAt(wp);
    return normalize(float3(s + gn.xy, gn.z));
}

// The water's own colour where it is: graphics.ytd's water fog map spans the map's water,
// which CodeWalker places from (-4000, -4000) to (4500, 8000). Without it, CodeWalker's blue.
float3 waterColour(float3 wp, uint fogTex) {
    if (fogTex == NO_TEX) return float3(0.1, 0.18, 0.25);
    float2 tc = saturate((wp.xy + 4000.0) / float2(8500.0, 12000.0));
    tc.y = 1.0 - tc.y;
    return heapTex[fogTex].Sample(smp, tc).rgb;
}

// Lights water: its colour under the sun and sky, CodeWalker's water specular, and for the
// surface the sky reflected by the Fresnel term; then the same haze as everything else.
float4 waterLit(float3 wp, float3 n, float3 albedo, float alpha, float specAmt, bool surface) {
    float3 v = wp - cam.xyz;
    float3 vd = v / max(length(v), 1e-3);
    float sh = shadowAt(wp);
    float3 c = albedo * (lightAmb.rgb + lightCol.rgb * saturate(dot(n, lightDir.xyz)) * sh);
    c += ambientLight(albedo, n.z, natUp, natDown, 1.0);
    c += albedo * stormFlash.rgb * 0.6;
    float3 r = reflect(vd, n);
    float sp = max(exp(saturate(dot(r, lightDir.xyz)) * 10.0) - 1.0, 0.0);
    c += lightCol.rgb * (0.00006 * sp * specAmt * sh);
    if (surface) {
        float cosv = saturate(-dot(vd, n));
        float fres = 0.02 + 0.98 * pow(1.0 - cosv, 5.0);
        r.z = abs(r.z);
        c = lerp(c, skyColour(r), fres * 0.6);
        alpha = lerp(alpha, 1.0, fres);
    }
    c = atmosphere(c, wp);
    return float4(sanitize(tonemap(c)), saturate(alpha));
}
"#
);

const WORLD: &str = r#"
struct VIn {
    float3 p : POSITION;
    float4 n : NORMAL;
    float4 c : COLOR0;
    float2 uv : TEXCOORD0;
    float4 t : TANGENT;
    float4 c1 : COLOR1;
    float2 uv1 : TEXCOORD1;
};
struct VOut {
    float4 pos : SV_Position;
    // Centroid: with multisampling, thin edges (wires, fences, kerbs) would otherwise read
    // the attributes extrapolated outside the triangle and sparkle.
    centroid float3 n : NORMAL;
    centroid float4 c : COLOR0;
    centroid float2 uv : TEXCOORD0;
    centroid float3 wp : TEXCOORD1;
    centroid float4 t : TEXCOORD2;
    centroid float4 c1 : COLOR1;
    centroid float2 uv1 : TEXCOORD3;
    // The draw's light mask, and its highlight, tint palette row and whether it is inside an
    // interior: per instance when drawn instanced.
    nointerpolation uint4 lm : LMASK;
    nointerpolation float3 sel : SELECT;
};

// One entity of an instanced draw: its world rows, highlight, tint row and interior flag, and
// light mask.
struct Inst { float4 w0; float4 w1; float4 w2; float4 sel; uint4 lm; };
StructuredBuffer<Inst> insts : register(t1, space2);

// specMask.w holds one past the first instance of an instanced draw, 0 for a single entity
// whose rows are in the draw constants.
VOut vs(VIn i, uint iid : SV_InstanceID) {
    // `precise` here and in vs_depth: both give a vertex the same depth.
    precise float4 a0 = w0, a1 = w1, a2 = w2;
    float3 sel = float3(hl.a, tint.z, tint.w);
    uint4 lm = lightMask;
    uint ib = asuint(specMask.w);
    if (ib != 0) {
        Inst d = insts[ib - 1 + iid];
        a0 = d.w0; a1 = d.w1; a2 = d.w2;
        sel = d.sel.xyz;
        lm = d.lm;
    }
    float4 p = float4(i.p, 1);
    precise float3 wp = float3(dot(a0, p), dot(a1, p), dot(a2, p));
    float3 n = float3(dot(a0.xyz, i.n.xyz), dot(a1.xyz, i.n.xyz), dot(a2.xyz, i.n.xyz));
    float3 t = float3(dot(a0.xyz, i.t.xyz), dot(a1.xyz, i.t.xyz), dot(a2.xyz, i.t.xyz));
    // Tree LOD cards (hl.y): every corner sits at the card's base; spread them across the view
    // and up, facing the camera, as CodeWalker's tree LOD shader does.
    if (hl.y > 0.5) {
        float3 dir = normalize(wp - cam.xyz);
        float3 side = safeNorm(cross(dir, float3(0, 0, 1)), float3(1, 0, 0));
        wp += side * i.uv1.x + float3(0, 0, i.uv1.y);
        n = -dir;
        t = side;
    }
    // Wind (hl.z): CodeWalker's GeomWindMotion, weighted by the first vertex colour.
    if (hl.z > 0.5) {
        float3 amp = i.c.xxz * wind.xxy;
        float3 ph = wind.zzw + abs(i.c.y) * 6.283185;
        wp += sin(ph) * amp;
    }
    VOut o;
    precise float4 pos = mul(vp, float4(wp, 1));
    o.pos = pos;
    o.n = n;
    o.c = i.c;
    o.uv = i.uv;
    // Animated texture coordinates (signs, screens, billboards): outside terrain, terM.w 1
    // marks the two rows in terL.xyz and terN.xyz.
    if (terM.y == 0 && terM.w == 1) {
        float3 u = float3(i.uv, 1);
        o.uv = float2(dot(asfloat(terL.xyz), u), dot(asfloat(terN.xyz), u));
    }
    o.wp = wp;
    o.t = float4(t, i.t.w);
    o.c1 = i.c1;
    o.uv1 = i.uv1;
    o.lm = lm;
    o.sel = sel;
    return o;
}

// The depth-first pass's vertices: `vs`'s position, and its texture coordinates for the draws
// that are alpha tested.
struct DOut {
    float4 pos : SV_Position;
#ifndef DEPTH_SOLID
    centroid float2 uv : TEXCOORD0;
    centroid float2 uv1 : TEXCOORD3;
#endif
};
DOut vs_depth(VIn i, uint iid : SV_InstanceID) {
    precise float4 a0 = w0, a1 = w1, a2 = w2;
    uint ib = asuint(specMask.w);
    if (ib != 0) {
        Inst d = insts[ib - 1 + iid];
        a0 = d.w0; a1 = d.w1; a2 = d.w2;
    }
    float4 p = float4(i.p, 1);
    precise float3 wp = float3(dot(a0, p), dot(a1, p), dot(a2, p));
    if (hl.y > 0.5) {
        float3 dir = normalize(wp - cam.xyz);
        float3 side = safeNorm(cross(dir, float3(0, 0, 1)), float3(1, 0, 0));
        wp += side * i.uv1.x + float3(0, 0, i.uv1.y);
    }
    if (hl.z > 0.5) {
        float3 amp = i.c.xxz * wind.xxy;
        float3 ph = wind.zzw + abs(i.c.y) * 6.283185;
        wp += sin(ph) * amp;
    }
    DOut o;
    precise float4 pos = mul(vp, float4(wp, 1));
    o.pos = pos;
#ifndef DEPTH_SOLID
    o.uv = i.uv;
    if (terM.y == 0 && terM.w == 1) {
        float3 u = float3(i.uv, 1);
        o.uv = float2(dot(asfloat(terL.xyz), u), dot(asfloat(terN.xyz), u));
    }
    o.uv1 = i.uv1;
#endif
    return o;
}

// Grass batches, as the game's instanced grass shader places them: w0.xyz the batch box's
// minimum and w0.w its LOD distance, w1.xyz the box's size, w2.xyz the scale range. Each
// instance is quantized into the box, stands on its ground normal, turns by an eighth of a turn
// per instance index (kept in its last word), and carries a colour.
VOut vs_grass(VIn i, uint4 inst : INSTANCE) {
    float3 q = float3(inst.x & 0xFFFF, inst.x >> 16, inst.y & 0xFFFF) / 65535.0;
    float3 bp = w0.xyz + w1.xyz * q;
    float2 nxy = float2((inst.y >> 16) & 255, inst.y >> 24) * (2.0 / 255.0) - 1.0;
    float3 up = normalize(float3(nxy, sqrt(saturate(1.0 - dot(nxy, nxy)))));
    float s = lerp(w2.x, w2.y, (inst.z >> 24) / 255.0) + w2.z * w2.y;
    // Fade out over the last fifth of the LOD distance.
    float d = distance(bp, cam.xyz);
    s = max(s, 0.0) * saturate((w0.w - d) / max(w0.w * 0.2, 1.0));
    // Past the batch's own LOD distance (w1.w; reached only with the detail distance raised),
    // blades thin out as their screen size shrinks, keeping a share (base / d)^2 of them, each
    // the larger to cover the same ground. Distant grass at several times the base distance
    // was a quarter of the frame's GPU time for blades a pixel or two across.
    float keep = saturate(w1.w * w1.w / max(d * d, 1e-4));
    if (keep < 1.0) {
        uint h = (inst.x * 0x9E3779B1u) ^ (inst.y * 0x85EBCA77u);
        h ^= h >> 15;
        h *= 0x2C1B3C6Du;
        h ^= h >> 12;
        s = (h & 0xFFFF) / 65535.0 < keep ? s * min(rsqrt(max(keep, 1e-3)), 2.5) : 0.0;
    }
    float sn, cs;
    sincos(((inst.w >> 8) & 7) * 0.78539816, sn, cs);
    // Turn about z, then tilt z onto the ground normal (Rodrigues, axis z × up).
    float3 ax = float3(-up.y, up.x, 0);
    float k = 1.0 / (1.0 + up.z);
    float3 lp = i.p * s;
    lp = float3(lp.x * cs - lp.y * sn, lp.x * sn + lp.y * cs, lp.z);
    float3 wp = bp + lp * up.z + cross(ax, lp) + ax * dot(ax, lp) * k;
    // Lit mostly by the ground's normal, as the game's grass shader fakes it: lit by their own,
    // blades stood square to a low sun and showed brighter than the ground they grow on; by
    // the ground's alone, a field lit as one flat sheet.
    float3 n = i.n.xyz;
    n = float3(n.x * cs - n.y * sn, n.x * sn + n.y * cs, n.z);
    n = n * up.z + cross(ax, n) + ax * dot(ax, n) * k;
    n = normalize(lerp(safeNorm(n, up), up, 0.65));
    float3 t = i.t.xyz;
    t = float3(t.x * cs - t.y * sn, t.x * sn + t.y * cs, t.z);
    t = t * up.z + cross(ax, t) + ax * dot(ax, t) * k;
    VOut o;
    o.pos = mul(vp, float4(wp, 1));
    o.n = n;
    o.c = i.c;
    o.uv = i.uv;
    o.wp = wp;
    o.t = float4(t, i.t.w);
    // The instance's ambient occlusion (its last word's low byte) darkens it with its colour;
    // 0 is read as none, for packs that leave it unset.
    uint aoB = inst.w & 255;
    float ao = aoB == 0 ? 1.0 : aoB / 255.0;
    // Darker towards the root, where the blades shade each other.
    ao *= lerp(0.45, 1.0, saturate(i.p.z * 2.5));
    o.c1 = float4(float3(inst.z & 255, (inst.z >> 8) & 255, (inst.z >> 16) & 255) / 255.0 * ao, 1);
    o.uv1 = i.uv1;
    o.lm = lightMask;
    // Row -1 marks grass: its faked normal faces up from both sides of a blade.
    o.sel = float3(0, -1, 0);
    return o;
}

float4 layerTex(uint k, float2 uv, float4 missing) {
    return k == 0xFFFFFFFF ? missing : heapTex[k].Sample(smp, uv);
}

// CodeWalker's TerrainPS: the second colour's blue mixes layers 0 and 1, and 2 and 3; its green
// mixes the two pairs. The normal maps mix the same way.
void terrainLayers(VOut i, out float4 diff, out float2 nxy) {
    float4 grey = float4(0.5, 0.5, 0.5, 1);
    float4 m = terM.x != 0xFFFFFFFF ? heapTex[terM.x].Sample(smp, i.uv1) : i.c1;
    float4 v = i.c1;
    if (terM.y == 2) v = lerp(m, v, i.c.a);
    else if (terM.y == 3) v = m;
    float4 t1 = lerp(layerTex(terL.x, i.uv, grey), layerTex(terL.y, i.uv, grey), v.b);
    float4 t2 = lerp(layerTex(terL.z, i.uv, grey), layerTex(terL.w, i.uv, grey), v.b);
    diff = lerp(t1, t2, v.g);
    nxy = 0.5;
    if (terM.z != 0) {
        float2 n1 = lerp(layerTex(terN.x, i.uv, grey).xy, layerTex(terN.y, i.uv, grey).xy, v.b);
        float2 n2 = lerp(layerTex(terN.z, i.uv, grey).xy, layerTex(terN.w, i.uv, grey).xy, v.b);
        nxy = lerp(n1, n2, v.g);
    }
}


#ifdef A2C
#define COVERAGE_OUT , out uint coverage : SV_Coverage
#else
#define COVERAGE_OUT
#endif

#ifndef DEPTH_SOLID
// The depth-first pass's alpha test: `ps`'s, a hair stricter, so no pixel gets a depth here
// that the colour pass then leaves undrawn. Without multisampling only: with it, the point a
// pixel's coordinates are read at moves with the samples still in front, and a sample this
// test kept could fail the later one.
void ps_depth(DOut i) {
    float al = tex.Sample(smp, i.uv).a;
    if (extra.z & 1) {
        float a2 = heapTex[extra.x].Sample(smp, i.uv1).a;
        al = a2 * a2 + (1 - a2) * al;
    }
    clip(al - 0.331);
}
#endif

float4 ps(VOut i, bool front : SV_IsFrontFace COVERAGE_OUT) : SV_Target {
    bool terrain = terM.y != 0;
    float4 a;
    float2 terrainNormal = 0.5;
    if (terrain) terrainLayers(i, a, terrainNormal);
    else a = tex.Sample(smp, i.uv);
    // A second diffuse on the second coordinates, over the first by its alpha (CodeWalker's
    // EnableTexture 2).
    if (!terrain && (extra.z & 1)) {
        float4 c2 = heapTex[extra.x].Sample(smp, i.uv1);
        a = c2.a * c2 + (1 - c2.a) * a;
    }
#ifdef BLEND
    // Blended surfaces take the first vertex colour's alpha, and dirt decals darken by their
    // masked channels, as CodeWalker's decal mode.
    if (extra.w == 2) {
        float4 m = detailSettings * a;
        a = float4(0, 0, 0, saturate(m.r + m.g + m.b + m.a));
    }
    a.a *= i.c.a;
#endif
#ifdef CABLE
    // CodeWalker's cable shader keeps every pixel, a dark grey (0.2) without a texture: the
    // draw's fallback texture is white, which lit the wires up white by day. mat.z holds whether
    // the cable has a diffuse texture (cables have no normal map).
    if (mat.z < 0.5) a.rgb = 0.2;
    a.a = 1;
#endif
#if defined(A2C)
    // Alpha-tested surfaces with multisampling: the samples covered follow the alpha, sharpened
    // to about a pixel around CodeWalker's cut at a third, so leaf and fence edges are smooth.
    coverage = 0xFFFFFFFF;
    if (!terrain) {
        float cov = saturate((a.a - 0.33) / max(fwidth(a.a), 0.0001) + 0.5);
        uint n = GetRenderTargetSampleCount();
        uint k = (uint)round(cov * n);
        if (k == 0) discard;
        if (k < n) coverage = (1u << k) - 1;
    }
#elif !defined(BLEND) && !defined(CABLE) && !defined(SOLID)
    // CodeWalker clips every non-decal surface at a third, opaque buckets included; its terrain
    // shader keeps every pixel.
    // SOLID draws have no texel under it: without the clip, the GPU writes their depth before
    // shading them and rejects what they hide in bulk.
    if (!terrain) clip(a.a - 0.33);
#endif
    float3 n = safeNorm(i.n, float3(0, 0, 1)) * (front || i.sel.y < -0.5 ? 1 : -1);
    uint mode = (uint)opts.x;
    float alphaMul = 1;
    float3 c;
    if (mode == 1) c = a.rgb;
    else if (mode == 2) c = n * 0.5 + 0.5;
    else if (mode == 3) c = safeNorm(i.t.xyz, float3(1, 0, 0)) * 0.5 + 0.5;
    else if (mode == 4) c = i.c.rgb;
    else if (mode == 5) c = i.c.aaa;
    else if (mode == 6) c = float3(frac(i.uv), 0);
    else if (mode == 7) c = i.c1.rgb;
    else if (mode == 8) c = float3(frac(i.uv1), 0);
    else {
        float3 diff = saturate(a.rgb);
        // Tint palettes, as CodeWalker's basic shader: a vertex colour's blue picks the column and
        // the entity's tint value the row.
        if (tint.y == 3) diff *= i.c1.rgb;
        else if (tint.y != 0) {
            uint pw, ph;
            heapTex[tint.x].GetDimensions(pw, ph);
            float tu = tint.y == 2 ? i.c1.b : i.c.b;
            uint2 px = uint2(min(uint(tu * pw), pw - 1), min((uint)i.sel.y, ph - 1));
            diff *= heapTex[tint.x].Load(int3(px, 0)).rgb;
        }
        // Normal and specular maps, as CodeWalker's basic shader applies them.
        float4 sv = mat.w > 0.5 ? specTex.Sample(smp, i.uv) : float4(0.1, 0.1, 0.1, 0.1);
        float3 gn = n;
#ifdef CABLE
        if (false) {
#else
        if (mat.z > 0.5 || (terrain && terM.z != 0)) {
#endif
            float2 nv = terrain ? terrainNormal : bumpTex.Sample(smp, i.uv).xy;
            // Detail normals, as CodeWalker's: two tilings, weighted by the specular alpha.
            if (!terrain && (extra.z & 2)) {
                float2 du = i.uv * detailSettings.zw;
                float2 dn = heapTex[extra.y].Sample(smp, du).xy - 0.5
                    + heapTex[extra.y].Sample(smp, du * 3.17).xy - 0.5;
                nv += dn * detailSettings.y * sv.w;
            }
            float2 nxy = nv * 2 - 1;
            float2 bxy = nxy * max(mat.x, 0.001);
            float bz = sqrt(abs(1 - dot(nxy, nxy)));
            float3 t = safeNorm(i.t.xyz, float3(1, 0, 0)) * (front ? 1 : -1);
            float3 b = cross(t, n) * i.t.w;
            n = safeNorm(t * bxy.x + b * bxy.y + n * bz, n);
        }
        sv.xy *= sv.xy;
        bool inside = i.sel.z > 0.5;
        Weathered wet = (Weathered)0;
        // Cables are too thin for it, and decals that only bend the light have no colour.
        #ifndef CABLE
        [branch] if (storm.z + storm.w > 0.0 && extra.w != 5 && hl.x < 0.5) {
            float3 at = i.wp;
            bool soft = i.sel.y < -0.5 || hl.y > 0.5;
            wet = weathered(at, gn, n, openOn(at, gn, inside));
            // Grass and tree cards hold no water, and little snow.
            if (soft) { wet.puddle = 0; wet.film *= 0.5; wet.snow *= 0.6; }
        #ifdef BLEND
            // Glass stands upright: what lies on it runs off.
            float flatness = saturate(gn.z * 4.0 - 1.0);
            wet.film *= flatness; wet.puddle *= flatness; wet.snow *= flatness;
        #endif
            diff = weatheredColour(diff, wet);
            n = weatheredNormal(n, gn, wet, at, fwidth(at.x) + fwidth(at.y));
            // Lamps and the sun glint on it.
            if (!soft) {
                sv.x = lerp(sv.x * (1.0 - wet.snow), 1.0, max(wet.film * 0.3, wet.puddle * 0.7));
            }
        }
        #endif
        float glint = mat.y;
        if (wet.film > 0.0) glint = lerp(glint, max(glint, 1.0), saturate(wet.film * 2.0));
        float3 refl = reflect(normalize(i.wp - cam.xyz), n);
        // Specular anti-aliasing: where the normal turns quickly across a pixel (thin wires,
        // fence posts, kerb edges) the highlight widens and dims instead of flickering.
        float3 dn = fwidth(n);
        float rough = saturate(dot(dn, dn) * 8.0);
        float specp = max(exp(saturate(dot(refl, lightDir.xyz)) * lerp(10.0, 3.0, rough)) - 1, 0)
            * (1.0 - 0.9 * rough);
        float3 spec = lightCol.rgb * 0.00006 * specp * sv.x * glint;
        // Grass barely shines in the game; a field's highlights read as white tips.
        if (i.sel.y < -0.5) {
            spec *= 0.1;
            sv.x *= 0.1;
        }
#ifdef CABLE
        // No highlights on cables, as CodeWalker lights them (specular intensity 0): a line's
        // normal turns every pixel, and the sun's and nearby lamps' highlights flickered along
        // the wires in white, red and blue.
        spec = 0;
        sv.x = 0;
#endif
        // Specular and normal only decals show where the highlight is.
        if (extra.w == 5) {
            alphaMul = mat.w > 0.5 ? saturate(specp) : (mat.z > 0.5 ? bumpTex.Sample(smp, i.uv).a : 0);
        }
        float sh = shadowAt(i.wp);
#ifdef CABLE
        // A cable's normal is the wire's direction, not a surface's, so the sun cannot light it
        // as one: lit that way the wires showed white whenever the sun stood over them. A wire is
        // a pixel thin and dark, as the game draws it, so it takes the sky's light only.
        float lf = 0.0;
#else
        float lf = saturate(dot(n, lightDir.xyz));
#endif
        // Inside an interior, as the game lights one: the sun and moon reach only through the
        // windows, where the shadow map lets them in (with shadows off, not at all, or every
        // floor would lie in full sun under its roof); the sky's light, the directional ambient
        // included, only as far as the first vertex colour says the sky is seen; and the
        // artificial ambient light is the interior's, not the street lights' warm glow, which
        // left rooms dark by day and orange at night.
        float sun = inside && shadowParams.x < 0.5 ? 0.0 : sh;
        float3 dirAmb = inside ? lightAmb.rgb * saturate(i.c.r) : lightAmb.rgb;
        c = diff * (dirAmb + lightCol.rgb * lf * sun) + spec * sun;
        c += ambientLight(diff, n.z, natUp, natDown, i.c.r);
        c += ambientLight(diff, n.z, inside ? intUp : artUp, inside ? intDown : artDown,
            saturate(i.c.g));
        if (opts.z > 0.5)
            c += localLights(i.lm, i.wp, n, diff, sv.x * glint * (1.0 - 0.9 * rough),
                normalize(i.wp - cam.xyz), inside);
        // Wet ground mirrors the sky, as far as the map says the sky is seen from it.
        if (max(wet.film, wet.puddle) > 0.0 && i.sel.y >= -0.5) {
            float cosv = saturate(-dot(normalize(i.wp - cam.xyz), n));
            float fres = 0.02 + 0.98 * pow(1.0 - cosv, 5.0);
            float3 up = float3(refl.xy, abs(refl.z));
            float amount = max(wet.film * 0.25, wet.puddle) * fres * saturate(i.c.r);
            c = lerp(c, skyColour(normalize(up)), amount);
        }
        // Lightning, from where it strikes and from the clouds it lights.
        if (stormFlash.x > 0.0)
            c += diff * stormFlash.rgb * (0.4 + saturate(dot(n, boltDir.xyz)) * (inside ? 0.0 : 1.0))
                * (inside ? saturate(i.c.r) * 0.5 : 1.0);
        // Emissive shaders add the unlit texture colour, as CodeWalker's do.
        if (hl.x > 0.5) c += diff;
        // Normal only decals (bevels, chips and seams over door frames, drains and kerbs) change
        // the light on the surface under them and add no colour of their own, as the game draws
        // them into the normal buffer alone. Drawn forward, they shade the surface by how much
        // their normal turns its light: darker where it turns away, lighter where it turns
        // towards, as far as the normal map's alpha reaches.
        if (extra.w == 5 && mat.w < 0.5 && mat.z > 0.5) {
            // The sun where it reaches, and the sky and room light, which come more from above.
            float lg = saturate(dot(gn, lightDir.xyz)) * sun + 0.35 * (0.6 + 0.4 * gn.z);
            float lp = lf * sun + 0.35 * (0.6 + 0.4 * n.z);
            float shade = lp / max(lg, 0.05) - 1.0;
            // Lightened towards a white surface under the light that reaches here, not towards
            // pure white: at night or in a dark room that drew bright patches.
            float3 lw = lightCol.rgb * lf * sun + dirAmb + natUp.rgb * i.c.r
                + (inside ? intUp.rgb : artUp.rgb) * saturate(i.c.g);
            c = shade < 0 ? float3(0, 0, 0) : lw;
            alphaMul *= saturate(abs(shade) * 0.6);
        }
        c = atmosphere(c, i.wp);
        c = tonemap(c);
    }
    c = sanitize(lerp(c, i.sel.x < 0 ? float3(0.2, 0.75, 1.0) : float3(1.0, 0.55, 0.1), abs(i.sel.x)));
#ifdef BLEND
    return float4(c, saturate(a.a * alphaMul));
#else
    return float4(c, 1);
#endif
}

// Cloud hats, as CodeWalker draws them: the sun's colour, as thick as the density map and the
// vertex alpha say, just in front of the sky.
VOut vs_clouds(VIn i) {
    VOut o = vs(i, 0);
    // At the far plane, where only the sky is: exactly 0 with reversed depth, the depth it was
    // cleared to. Any other depth is rounded differently across triangles that pass the camera,
    // and lies in front of distant land.
    o.pos.z = 0;
    return o;
}
float4 ps_clouds(VOut i) : SV_Target {
    float d = tex.Sample(smp, i.uv).g;
    // Lit by the sun as CodeWalker's are, but never darker than the sky behind them: at dawn
    // and dusk the direct light is near nothing and sun-coloured clouds would black out the sky.
    float3 dir = safeNorm(i.wp - cam.xyz, float3(0, 0, 1));
    float3 sky = skyColour(float3(dir.xy, max(dir.z, 0.0)));
    float lit = saturate(dot(dir, sunDir.xyz) * 0.5 + 0.5);
    float3 c = sky * 1.08 + cloudLight.rgb * (0.35 + 0.45 * lit) * saturate(sunDir.z * 4.0 + 0.2);
    return float4(sanitize(tonemap(c)), saturate((1.0 - d) * i.c.a));
}

// Water drawables (rivers, pools, foam), as CodeWalker's water shader draws them: the surface
// coloured by the water fog map and rippled along the river's flow map, foam from its foam
// texture scrolling with the river (mode 1) or breaking on the shore (mode 2).
float4 ps_water(VOut i) : SV_Target {
    float3 gn = safeNorm(i.n, float3(0, 0, 1));
    uint mode = (uint)mat.w;
    float4 c;
    float3 n = gn;
    if (mode == 0) {
        float2 flow = float2(0.02, 0.03);
        if (extra.w != NO_TEX) flow = heapTex[extra.w].SampleLevel(smp, i.uv, 0).xy * 2.0 - 1.0;
        n = waterNormal(i.wp, gn, i.c.r, flow, mat.xyz, extra);
        c = float4(waterColour(i.wp, extra.z), 0.9);
    } else {
        float2 uv = i.uv;
        // CodeWalker's ScaledTime: a tenth of the seconds.
        if (mode == 1) uv.x += opts.y * 0.1 * mat.x;
        c = tex.Sample(smp, uv);
        c.a *= mode == 1 ? i.c.g : c.r * i.c.r;
    }
    float4 o = waterLit(i.wp, n, c.rgb, c.a, mode == 0 ? 1.0 : 0.0, mode == 0);
    o.rgb = sanitize(lerp(o.rgb, i.sel.x < 0 ? float3(0.2, 0.75, 1.0) : float3(1.0, 0.55, 0.1), abs(i.sel.x)));
    return o;
}

// The shadow pass's alpha test: depth only, nothing lit.
void ps_shadow(VOut i) { clip(tex.Sample(smp, i.uv).a - 0.33); }
"#;

const SKY: &str = r#"
struct SOut { float4 pos : SV_Position; float2 ndc : TEXCOORD0; };

SOut vs(uint id : SV_VertexID) {
    float2 uv = float2((id << 1) & 2, id & 2);
    SOut o;
    o.ndc = uv * float2(2, -2) + float2(-1, 1);
    o.pos = float4(o.ndc, 0, 1);
    return o;
}

float4 ps(SOut i) : SV_Target {
    float3 d = normalize(rayFwd.xyz + rayRight.xyz * i.ndc.x + rayUp.xyz * i.ndc.y);
    return float4(sanitize(tonemap(skyPicture(d))), 1);
}
"#;

const LINES: &str = r#"
struct LIn { float3 pos : POSITION; float4 col : COLOR; };
struct LOut { float4 pos : SV_Position; float4 col : COLOR; };
LOut vs(LIn i) {
    LOut o;
    o.pos = mul(vp, float4(i.pos, 1));
    o.col = i.col;
    return o;
}
float4 ps(LOut i) : SV_Target { return i.col; }
"#;

const SPRITES: &str = r#"
struct SIn { float3 pos : POSITION; float4 col : COLOR; uint vid : SV_VertexID; };
struct SOut { float4 pos : SV_Position; float2 uv : TEXCOORD; float4 col : COLOR; };
static const float2 corners[6] = {
    float2(-1, -1), float2(1, -1), float2(1, 1), float2(-1, -1), float2(1, 1), float2(-1, 1)
};
// One camera-facing quad per instance, sized as CodeWalker sizes distant lights: by intensity
// and distance, up to 3 m.
SOut vs(SIn i) {
    SOut o;
    float2 c = corners[i.vid];
    float dist = length(i.pos - cam.xyz);
    float size = min(i.col.a * min(dist, 50.0) * 0.1, 3.0);
    float3 wp = i.pos + (normalize(rayRight.xyz) * c.x + normalize(rayUp.xyz) * c.y) * size;
    o.pos = mul(vp, float4(wp, 1));
    o.uv = c;
    o.col = i.col;
    return o;
}
float4 ps(SOut i) : SV_Target {
    // A corona, not a disc: a small hot core in a soft halo, at the quarter strength
    // CodeWalker gives distant lights, and fainter close to the camera, where the lamps
    // themselves are drawn.
    float r2 = dot(i.uv, i.uv);
    if (r2 >= 1.0) discard;
    float f = exp(-r2 * 28.0) * 0.6 + exp(-r2 * 5.0) * 0.4;
    f *= saturate(1.0 - r2);
    float near = lerp(0.3, 1.0, saturate((i.pos.w - 20.0) / 120.0));
    return float4(i.col.rgb * (f * 0.35 * near), 1);
}
"#;

const WATER: &str = r#"
struct WIn { float3 pos : POSITION; float4 col : COLOR; };
struct WOut { float4 pos : SV_Position; float3 wp : TEXCOORD0; float a : TEXCOORD1; };
WOut vs(WIn i) {
    WOut o;
    o.pos = mul(vp, float4(i.pos, 1));
    o.wp = i.pos;
    o.a = i.col.r;
    return o;
}
// The sea and lakes of water.xml, as CodeWalker draws its water quads: the water fog map's
// colour, rippled by the waterbump maps as strongly as the quad's corner alphas say, with
// CodeWalker's ripple settings for quads (speed 2.1, scale 0.02, bumpiness 4.5) and its
// stronger specular.
float4 ps(WOut i) : SV_Target {
    float3 n = waterNormal(i.wp, float3(0, 0, 1), i.a, float2(0.02, 0.03), mat.xyz, extra);
    return waterLit(i.wp, n, waterColour(i.wp, extra.z), waterCover(distance(i.wp, cam.xyz)), 4.2, true);
}
"#;

const FALLING: &str = r#"
struct FOut {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
    float3 wp : TEXCOORD1;
    nointerpolation float2 kind : TEXCOORD2;
};
static const float2 corners[6] = {
    float2(-1, 0), float2(1, 0), float2(1, 1), float2(-1, 0), float2(1, 1), float2(-1, 1)
};
float3 dropHash(uint i) {
    uint3 v = uint3(i, i ^ 0x9E3779B9u, i * 0x85EBCA77u) * 1664525u + 1013904223u;
    v.x += v.y * v.z; v.y += v.z * v.x; v.z += v.x * v.y;
    v ^= v >> 16;
    v.x += v.y * v.z; v.y += v.z * v.x; v.z += v.x * v.y;
    // From the bits: fxc takes a converted integer for whole however it is scaled, and drops it
    // from `frac`.
    return asfloat((v >> 9) | 0x3F800000u) - 1.0;
}
// Rain and snow in a box that goes with the camera: what falls out of one side comes in at the
// other. w0.xyz how far all of it has fallen, in boxes, less the camera's place; w0.w the box's
// size in metres. w1.x half a drop's width, w1.y its length, w1.z its opacity, w1.w 1 for snow.
FOut vs_fall(uint vid : SV_VertexID, uint iid : SV_InstanceID) {
    float3 h = dropHash(iid + asuint(w2.x));
    float box = w0.w;
    float3 p = frac(h + w0.xyz) - 0.5;
    bool snow = w1.w > 0.5;
    float3 at = p * box;
    float t = stormFlash.w;
    if (snow) at.xy += float2(sin(t * 1.3 + h.x * 40.0), cos(t * 1.1 + h.y * 40.0)) * 0.12;
    float d = max(length(at), 0.01);
    // Gone before the box's walls, where they would pop, and right at the eye.
    float a = saturate(4.0 - length(p) * 8.0) * smoothstep(box * 0.04, box * 0.13, d);
    float2 c = corners[vid];
    // Never thinner than a pixel, but fainter instead.
    float pixel = 2.0 * length(rayUp.xyz) * rainDir.w * d;
    float half_ = max(w1.x * (0.7 + 0.6 * h.z), pixel * 0.5);
    a *= min(w1.x / half_, 1.0);
    float3 side, along;
    if (snow) {
        side = normalize(rayRight.xyz) * half_;
        along = normalize(rayUp.xyz) * half_ * 2.0;
        at -= along * 0.5;
    } else {
        along = -rainDir.xyz * w1.y * (0.7 + 0.6 * h.x);
        side = safeNorm(cross(along, at), float3(1, 0, 0)) * half_;
    }
    FOut o;
    o.wp = cam.xyz + at + side * c.x + along * c.y;
    o.pos = mul(vp, float4(o.wp, 1));
    o.uv = c;
    o.kind = float2(a * w1.z, w1.w);
    return o;
}
// The light in the air at a point: the sky's, the lightning's and the lamps' around it.
float3 airLight(float3 wp) {
    float3 dir = safeNorm(wp - cam.xyz, float3(1, 0, 0));
    float3 c = skyColour(normalize(float3(dir.xy, max(dir.z, 0.15)))) + lightCol.rgb * 0.15
        + stormFlash.rgb * 0.8;
    if (opts.z > 0.5) {
        int3 cell = clamp(int3(floor(wp * 0.25) - floor(cam.xyz * 0.25)) + int3(16, 16, 4),
            0, int3(31, 31, 7));
        uint4 lm = lightData.Load4(((cell.z * 32 + cell.y) * 32 + cell.x) * 16);
        [unroll] for (uint w = 0; w < 4; w++) {
            uint m = lm[w];
            [loop] while (m != 0) {
                uint k = w * 32 + firstbitlow(m);
                m &= m - 1;
                Light l = lightNumber(k);
                float3 to = safeNorm(l.pos - wp, float3(0, 0, 1));
                c += oneLight(l, wp, to, 1.0, 0.0, -to, false) * 0.5;
            }
        }
    }
    return c;
}
float4 ps_fall(FOut i) : SV_Target {
    float a = i.kind.x;
    if (i.kind.y > 0.5) {
        float2 q = float2(i.uv.x, i.uv.y * 2.0 - 1.0);
        a *= smoothstep(1.0, 0.3, dot(q, q));
    } else {
        a *= (1.0 - i.uv.x * i.uv.x * 0.6) * smoothstep(0.0, 0.25, i.uv.y) * smoothstep(1.0, 0.6, i.uv.y);
    }
    if (a < 0.002 || openAt(i.wp) < 0.5) discard;
    float3 c = airLight(i.wp) * (i.kind.y > 0.5 ? 0.9 : 1.15);
    return float4(sanitize(tonemap(atmosphere(c, i.wp))), saturate(a));
}

// Drops breaking on whatever lies open to the sky: w0.xy the camera's place in boxes, w0.w the
// box's size.
FOut vs_splash(uint vid : SV_VertexID, uint iid : SV_InstanceID) {
    FOut o = (FOut)0;
    o.pos = float4(0, 0, 0, -1);
    float3 h = dropHash(iid);
    float t = stormFlash.w * 4.0 + h.z;
    float age = frac(t);
    float3 g = dropHash(iid * 7919u + ((uint)floor(t) & 0xFFFFu) * 104729u);
    float2 p = (frac(g.xy - w0.xy) - 0.5) * w0.w;
    float2 uv = mul(shelterVP, float4(cam.xy + p, cam.z, 1)).xy * float2(0.5, -0.5) + 0.5;
    if (any(uv <= 0.0) || any(uv >= 1.0)) return o;
    // The picture's depth runs straight down the way the rain falls.
    float z = heapTex[(uint)shelter.x].Load(int3(uv * shelter.w, 0)).r;
    if (z >= 1.0) return o;
    // Less the casters' depth bias, in the float's own steps.
    z = asfloat(asuint(z) - 1000u);
    float here = mul(shelterVP, float4(cam.xy + p, cam.z, 1)).z;
    float down = (z - here) / dot(shelterVP[2].xyz, rainDir.xyz);
    float3 at = float3(cam.xy + p, cam.z) + rainDir.xyz * down;
    float d = length(at - cam.xyz);
    float size = (0.02 + 0.05 * age) * (0.7 + 0.6 * g.z);
    float2 c = corners[vid];
    o.wp = at + safeNorm(float3(rayRight.xy, 0), float3(1, 0, 0)) * (c.x * size)
        + float3(0, 0, c.y * size * 1.1 + 0.015);
    o.pos = mul(vp, float4(o.wp, 1));
    o.uv = float2(c.x, c.y);
    o.kind = float2((1.0 - age) * saturate(2.0 - d / (w0.w * 0.25)) * 0.5, age);
    return o;
}
// A crown: a ring seen from the side, its rim thrown up in beads.
float4 ps_splash(FOut i) : SV_Target {
    float x = i.uv.x, y = i.uv.y;
    float rim = lerp(0.15, 0.75, i.kind.y) * (0.55 + 0.45 * x * x);
    float beads = 0.6 + 0.4 * sin(x * 22.0);
    float a = exp(-abs(y - rim * beads) * 9.0) * saturate(1.0 - x * x) + exp(-y * 14.0) * 0.5
        * saturate(1.0 - x * x);
    a *= i.kind.x;
    if (a < 0.01) discard;
    return float4(sanitize(tonemap(airLight(i.wp) * 1.1)), saturate(a));
}

// Lightning: its brightness in the colour's alpha, over the frame's flash.
struct BIn { float3 pos : POSITION; float4 col : COLOR; };
struct BOut { float4 pos : SV_Position; float3 wp : TEXCOORD0; float4 col : COLOR; };
BOut vs_bolt(BIn i) {
    BOut o;
    o.pos = mul(vp, float4(i.pos, 1));
    o.wp = i.pos;
    o.col = i.col;
    return o;
}
float4 ps_bolt(BOut i) : SV_Target {
    // The haze between takes of it what it takes of anything.
    float left = saturate(atmosphere(1, i.wp).g - atmosphere(0, i.wp).g);
    return float4(i.col.rgb * (i.col.a * w0.x * (0.35 + 0.65 * left)), 1);
}
"#;

/// Bytes per line vertex: position and an RGBA8 colour.
pub const LINE_STRIDE: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Opaque,
    Cutout,
    Blend,
    Sky,
    /// Cloud hats, blended over the sky behind everything else.
    Clouds,
    /// Coloured lines, hidden behind the world.
    Lines,
    /// Coloured lines over everything, for the widget.
    Overlay,
    /// Translucent coloured triangles, such as calming quads.
    Tris,
    /// The sea and lakes: `Tris` where they really are, not pulled forward.
    Water,
    /// Translucent coloured triangles over everything, such as population zones.
    TrisOver,
    /// Opaque coloured triangles, such as collision meshes.
    Solid,
    /// Coloured triangles only where the world covers them, faded by the blend factor: the
    /// hidden side of collision meshes, seen through the map.
    SolidHidden,
    /// Camera-facing glows, one per instance, added to the frame.
    Sprites,
    /// Rain, snow and splashes: quads the vertex shader makes, blended.
    Falling,
    /// Lightning, added to the frame.
    Bolt,
    /// Depth only, into the scene, before the draws that shade it.
    DepthFirst,
    /// Depth only, into the scene, alpha tested.
    DepthFirstCutout,
    /// Depth only, into the shadow map, without a pixel shader: casters whose texture has no texel
    /// the alpha test would drop.
    Shadow,
    /// Depth only, into the shadow map, alpha tested.
    ShadowCutout,
    /// Grass batches: the world layout plus one instance stream, alpha tested.
    Grass,
    /// Power lines: the world layout as a line list, opaque.
    Cable,
}

/// One blend class, solid and in wireframe.
pub struct Fill {
    pub solid: ID3D12PipelineState,
    pub wire: ID3D12PipelineState,
}

impl Fill {
    pub fn get(&self, wire: bool) -> &ID3D12PipelineState {
        if wire { &self.wire } else { &self.solid }
    }
}

pub struct WorldPass {
    pub root: ID3D12RootSignature,
    /// Opaque draws whose texture has no texel the alpha test would drop.
    pub solid_opaque: Fill,
    /// The depth-first pass: solid draws, then the alpha-tested ones, which only draw in it
    /// without multisampling.
    pub depth_first: [ID3D12PipelineState; 2],
    pub opaque: Fill,
    pub cutout: Fill,
    pub blend: Fill,
    pub sky: ID3D12PipelineState,
    pub clouds: ID3D12PipelineState,
    pub lines: ID3D12PipelineState,
    pub overlay: ID3D12PipelineState,
    pub tris: ID3D12PipelineState,
    pub tris_over: ID3D12PipelineState,
    pub solid: ID3D12PipelineState,
    /// The hidden parts of `solid`'s meshes; set the blend factor to their opacity.
    pub solid_hidden: ID3D12PipelineState,
    pub sprites: ID3D12PipelineState,
    pub water: ID3D12PipelineState,
    /// Rain and snow in the air, and drops breaking on the ground.
    pub fall: ID3D12PipelineState,
    pub splash: ID3D12PipelineState,
    pub bolt: ID3D12PipelineState,
    /// Water drawables: rivers, pools and foam.
    pub water_geom: ID3D12PipelineState,
    /// Shadow casters: solid, then alpha tested.
    pub shadow: [ID3D12PipelineState; 2],
    pub grass: ID3D12PipelineState,
    pub cable: ID3D12PipelineState,
    /// Whether textures are filtered anisotropically.
    pub anisotropic: bool,
    /// Added to the mip level of every texture: a scene DLSS scales up reads them as sharp as
    /// its output needs.
    pub mip_bias: f32,
}

impl WorldPass {
    /// `descriptors` is the size of the shader-visible heap, which draws index into.
    /// The world draws into `hdr` (the scene before the post pass); the editor's lines and
    /// coloured meshes draw into `color` after it.
    /// Sets the root signature and every binding a frame's draws share: the addresses of the
    /// frame's constants, lights and instances, and the views standing in for maps a part lacks
    /// and of the shadow map.
    ///
    /// # Safety
    /// `list` is open with `heap` set, and the addresses are of live buffers.
    pub unsafe fn bind(
        &self,
        list: &ID3D12GraphicsCommandList,
        heap: &crate::gpu::Descriptors,
        [frame, lights, instances]: [u64; 3],
        [white, shadow]: [u32; 2],
    ) {
        // SAFETY: per the caller.
        unsafe {
            list.SetGraphicsRootSignature(&self.root);
            list.SetGraphicsRootConstantBufferView(1, frame);
            list.SetGraphicsRootDescriptorTable(2, heap.gpu(white));
            list.SetGraphicsRootDescriptorTable(3, heap.gpu(shadow));
            list.SetGraphicsRootDescriptorTable(4, heap.gpu(white));
            list.SetGraphicsRootDescriptorTable(5, heap.gpu(white));
            list.SetGraphicsRootDescriptorTable(6, heap.gpu(0));
            list.SetGraphicsRootShaderResourceView(7, lights);
            list.SetGraphicsRootShaderResourceView(8, instances);
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
        }
    }

    pub fn new(
        device: &ID3D12Device,
        color: DXGI_FORMAT,
        hdr: DXGI_FORMAT,
        depth: DXGI_FORMAT,
        descriptors: u32,
        samples: u32,
        anisotropic: bool,
        mip_bias: f32,
    ) -> Result<Self> {
        let root = root_signature(device, descriptors, anisotropic, mip_bias)
            .context("the world root signature")?;
        // The heap array is sized to the root signature's table: an unbounded array in the shader
        // needs an unbounded range there, or the pipelines are refused.
        let common = format!("#define HEAP_SIZE {descriptors}\n{COMMON}");
        let src = format!("{common}{WORLD}");
        let vs = compile(&src, "vs", "vs_5_1")?;
        let ps_opaque = compile(&src, "ps", "ps_5_1")?;
        let ps_solid = compile(&format!("#define SOLID\n{src}"), "ps", "ps_5_1")?;
        let vs_depth_solid = compile(&format!("#define DEPTH_SOLID\n{src}"), "vs_depth", "vs_5_1")?;
        let vs_depth = compile(&src, "vs_depth", "vs_5_1")?;
        let ps_depth = compile(&src, "ps_depth", "ps_5_1")?;
        // With multisampling, alpha-tested surfaces cover samples by their alpha.
        let a2c = if samples > 1 { "#define A2C\n" } else { "" };
        let ps_cutout = compile(&format!("{a2c}#define CUTOUT\n{src}"), "ps", "ps_5_1")?;
        let ps_blend = compile(&format!("#define BLEND\n{src}"), "ps", "ps_5_1")?;
        let ps_shadow = compile(&src, "ps_shadow", "ps_5_1")?;
        let ps_cable = compile(&format!("#define CABLE\n{src}"), "ps", "ps_5_1")?;
        let ps_water = compile(&src, "ps_water", "ps_5_1")?;
        let clouds_vs = compile(&src, "vs_clouds", "vs_5_1")?;
        let grass_vs = compile(&src, "vs_grass", "vs_5_1")?;
        let clouds_ps = compile(&src, "ps_clouds", "ps_5_1")?;
        let sky = format!("{common}{SKY}");
        let sky_vs = compile(&sky, "vs", "vs_5_1")?;
        let sky_ps = compile(&sky, "ps", "ps_5_1")?;
        let lines = format!("{common}{LINES}");
        let lines_vs = compile(&lines, "vs", "vs_5_1")?;
        let lines_ps = compile(&lines, "ps", "ps_5_1")?;
        let sprites = format!("{common}{SPRITES}");
        let sprites_vs = compile(&sprites, "vs", "vs_5_1")?;
        let sprites_ps = compile(&sprites, "ps", "ps_5_1")?;
        let water = format!("{common}{WATER}");
        let water_vs = compile(&water, "vs", "vs_5_1")?;
        let water_ps = compile(&water, "ps", "ps_5_1")?;
        let falling = format!("{common}{FALLING}");
        let fall = ["vs_fall", "vs_splash", "vs_bolt"]
            .map(|e| compile(&falling, e, "vs_5_1"))
            .into_iter()
            .zip(["ps_fall", "ps_splash", "ps_bolt"].map(|e| compile(&falling, e, "ps_5_1")))
            .map(|(v, p)| Ok((v?, p?)))
            .collect::<Result<Vec<_>>>()?;
        // The world draws multisampled into the scene; the helpers single-sampled into the
        // output after the post pass, and the shadow map has one sample.
        let p = |vs, ps, class, wire| {
            let (target, n) = match class {
                Class::Lines
                | Class::Overlay
                | Class::Tris
                | Class::TrisOver
                | Class::Solid
                | Class::SolidHidden => (color, 1),
                Class::Shadow | Class::ShadowCutout => (hdr, 1),
                _ => (hdr, samples),
            };
            pipeline(device, &root, vs, ps, target, depth, class, wire, n)
                .with_context(|| format!("the {class:?} pipeline (wire {wire}, {n} samples)"))
        };
        let fill = |ps, class| -> Result<Fill> {
            Ok(Fill { solid: p(&vs, ps, class, false)?, wire: p(&vs, ps, class, true)? })
        };
        Ok(Self {
            sky: p(&sky_vs, &sky_ps, Class::Sky, false)?,
            clouds: p(&clouds_vs, &clouds_ps, Class::Clouds, false)?,
            opaque: fill(&ps_opaque, Class::Opaque)?,
            solid_opaque: fill(&ps_solid, Class::Opaque)?,
            depth_first: [
                p(&vs_depth_solid, &ps_depth, Class::DepthFirst, false)?,
                p(&vs_depth, &ps_depth, Class::DepthFirstCutout, false)?,
            ],
            cutout: fill(&ps_cutout, Class::Cutout)?,
            blend: fill(&ps_blend, Class::Blend)?,
            lines: p(&lines_vs, &lines_ps, Class::Lines, false)?,
            overlay: p(&lines_vs, &lines_ps, Class::Overlay, false)?,
            tris: p(&lines_vs, &lines_ps, Class::Tris, false)?,
            tris_over: p(&lines_vs, &lines_ps, Class::TrisOver, false)?,
            solid: p(&lines_vs, &lines_ps, Class::Solid, false)?,
            solid_hidden: p(&lines_vs, &lines_ps, Class::SolidHidden, false)?,
            sprites: p(&sprites_vs, &sprites_ps, Class::Sprites, false)?,
            fall: p(&fall[0].0, &fall[0].1, Class::Falling, false)?,
            splash: p(&fall[1].0, &fall[1].1, Class::Falling, false)?,
            bolt: p(&fall[2].0, &fall[2].1, Class::Bolt, false)?,
            water: pipeline(
                device,
                &root,
                &water_vs,
                &water_ps,
                hdr,
                depth,
                Class::Water,
                false,
                samples,
            )
            .with_context(|| format!("the water pipeline ({samples} samples)"))?,
            water_geom: p(&vs, &ps_water, Class::Blend, false)?,
            shadow: [
                p(&vs_depth_solid, &ps_shadow, Class::Shadow, false)?,
                p(&vs, &ps_shadow, Class::ShadowCutout, false)?,
            ],
            grass: p(&grass_vs, &ps_cutout, Class::Grass, false)?,
            cable: p(&vs, &ps_cable, Class::Cable, false)?,
            anisotropic,
            mip_bias,
            root,
        })
    }
}

fn root_signature(
    device: &ID3D12Device,
    descriptors: u32,
    anisotropic: bool,
    mip_bias: f32,
) -> Result<ID3D12RootSignature> {
    let range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let shadow_range = D3D12_DESCRIPTOR_RANGE { BaseShaderRegister: 1, ..range };
    let bump_range = D3D12_DESCRIPTOR_RANGE { BaseShaderRegister: 2, ..range };
    let spec_range = D3D12_DESCRIPTOR_RANGE { BaseShaderRegister: 3, ..range };
    let heap_range = D3D12_DESCRIPTOR_RANGE {
        NumDescriptors: descriptors,
        BaseShaderRegister: 0,
        RegisterSpace: 1,
        ..range
    };
    let table = |r: &D3D12_DESCRIPTOR_RANGE| D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                NumDescriptorRanges: 1,
                pDescriptorRanges: r,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
    };
    let consts = |reg: u32, n: u32, vis| D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: reg,
                RegisterSpace: 0,
                Num32BitValues: n,
            },
        },
        ShaderVisibility: vis,
    };
    let params = [
        consts(0, DRAW_WORDS, D3D12_SHADER_VISIBILITY_ALL),
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 1, RegisterSpace: 0 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &shadow_range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
        table(&bump_range),
        table(&spec_range),
        // Every texture, which the splashes' vertices read the map from above in.
        D3D12_ROOT_PARAMETER {
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..table(&heap_range)
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 2 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
        // 8: the instances of instanced draws.
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 1, RegisterSpace: 2 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_VERTEX,
        },
    ];
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_ANISOTROPIC,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        MipLODBias: mip_bias,
        MaxAnisotropy: 8,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
    };
    let sampler = if anisotropic {
        sampler
    } else {
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            MaxAnisotropy: 1,
            ..sampler
        }
    };
    let samplers = [
        sampler,
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_BORDER,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_BORDER,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_BORDER,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL,
            ShaderRegister: 2,
            ..sampler
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: samplers.len() as u32,
        pStaticSamplers: samplers.as_ptr(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    // SAFETY: every pointer in `desc` is to a local that outlives the call.
    unsafe {
        D3D12SerializeRootSignature(
            &desc,
            D3D_ROOT_SIGNATURE_VERSION_1,
            &mut blob,
            Some(&mut err),
        )?;
        let blob = blob.ok_or_else(|| anyhow!("no root signature blob"))?;
        Ok(device.CreateRootSignature(0, blob_bytes(&blob))?)
    }
}

fn element(name: &'static [u8], format: DXGI_FORMAT, offset: u32) -> D3D12_INPUT_ELEMENT_DESC {
    element_n(name, 0, format, offset)
}

fn element_n(
    name: &'static [u8],
    index: u32,
    format: DXGI_FORMAT,
    offset: u32,
) -> D3D12_INPUT_ELEMENT_DESC {
    D3D12_INPUT_ELEMENT_DESC {
        SemanticName: PCSTR(name.as_ptr()),
        SemanticIndex: index,
        Format: format,
        InputSlot: 0,
        AlignedByteOffset: offset,
        InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
        InstanceDataStepRate: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    vs: &ID3DBlob,
    ps: &ID3DBlob,
    color: DXGI_FORMAT,
    depth: DXGI_FORMAT,
    class: Class,
    wire: bool,
    samples: u32,
) -> Result<ID3D12PipelineState> {
    let coloured = matches!(class, Class::Lines | Class::Overlay);
    let line = coloured || class == Class::Cable;
    let coloured = coloured
        || matches!(
            class,
            Class::Tris
                | Class::Water
                | Class::Bolt
                | Class::TrisOver
                | Class::Solid
                | Class::SolidHidden
        );
    let per_instance = |mut e: D3D12_INPUT_ELEMENT_DESC| {
        if class == Class::Sprites {
            e.InputSlotClass = D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA;
            e.InstanceDataStepRate = 1;
        }
        e
    };
    let line_layout = [
        per_instance(element(b"POSITION\0", DXGI_FORMAT_R32G32B32_FLOAT, 0)),
        per_instance(element(b"COLOR\0", DXGI_FORMAT_R8G8B8A8_UNORM, 12)),
    ];
    let additive = matches!(class, Class::Sprites | Class::Bolt);
    let layout = [
        element(b"POSITION\0", DXGI_FORMAT_R32G32B32_FLOAT, 0),
        element(b"NORMAL\0", DXGI_FORMAT_R8G8B8A8_SNORM, 12),
        element(b"COLOR\0", DXGI_FORMAT_R8G8B8A8_UNORM, 16),
        element(b"TEXCOORD\0", DXGI_FORMAT_R32G32_FLOAT, 20),
        element(b"TANGENT\0", DXGI_FORMAT_R8G8B8A8_SNORM, 28),
        element_n(b"COLOR\0", 1, DXGI_FORMAT_R8G8B8A8_UNORM, 32),
        element_n(b"TEXCOORD\0", 1, DXGI_FORMAT_R16G16_FLOAT, 36),
    ];
    let grass_layout = [
        layout[0],
        layout[1],
        layout[2],
        layout[3],
        layout[4],
        layout[5],
        layout[6],
        D3D12_INPUT_ELEMENT_DESC {
            InputSlot: 1,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
            InstanceDataStepRate: 1,
            ..element(b"INSTANCE\0", DXGI_FORMAT_R32G32B32A32_UINT, 0)
        },
    ];
    let shadow = matches!(class, Class::Shadow | Class::ShadowCutout);
    let depth_first = matches!(class, Class::DepthFirst | Class::DepthFirstCutout);
    let depth_only = shadow || depth_first;
    let mut rtv = [DXGI_FORMAT_UNKNOWN; 8];
    if !depth_only {
        rtv[0] = color;
    }
    let blending = matches!(
        class,
        Class::Blend
            | Class::Clouds
            | Class::Lines
            | Class::Overlay
            | Class::Sprites
            | Class::Falling
            | Class::Bolt
            | Class::Tris
            | Class::Water
            | Class::TrisOver
            | Class::SolidHidden
    );
    // Clouds and water span kilometres and pass under or over the camera. The bias is worked out
    // from a triangle's depth slope and nearest depth, which are rounding noise or huge there:
    // for single frames it pulled whole triangles of cloud in front of the map.
    let pulled =
        blending && !matches!(class, Class::Clouds | Class::Water | Class::Falling | Class::Bolt);
    let factor = class == Class::SolidHidden;
    let mut blend = D3D12_BLEND_DESC::default();
    blend.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
        BlendEnable: blending.into(),
        LogicOpEnable: false.into(),
        SrcBlend: if factor {
            D3D12_BLEND_BLEND_FACTOR
        } else if blending && !additive {
            D3D12_BLEND_SRC_ALPHA
        } else {
            D3D12_BLEND_ONE
        },
        DestBlend: if factor {
            D3D12_BLEND_INV_BLEND_FACTOR
        } else if additive {
            D3D12_BLEND_ONE
        } else if blending {
            D3D12_BLEND_INV_SRC_ALPHA
        } else {
            D3D12_BLEND_ZERO
        },
        BlendOp: D3D12_BLEND_OP_ADD,
        SrcBlendAlpha: D3D12_BLEND_ONE,
        DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D12_BLEND_OP_ADD,
        LogicOp: D3D12_LOGIC_OP_NOOP,
        RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
        VS: shader(vs),
        PS: if matches!(class, Class::Shadow | Class::DepthFirst) {
            D3D12_SHADER_BYTECODE::default()
        } else {
            shader(ps)
        },
        BlendState: blend,
        SampleMask: u32::MAX,
        RasterizerState: D3D12_RASTERIZER_DESC {
            FillMode: if wire { D3D12_FILL_MODE_WIREFRAME } else { D3D12_FILL_MODE_SOLID },
            // The game's meshes mix windings and rely on two-sided materials; draw both faces.
            CullMode: D3D12_CULL_MODE_NONE,
            DepthClipEnable: true.into(),
            // Shadow casters are pushed back a little so surfaces do not shadow themselves.
            // Decals and other blended surfaces lie on the ones under them; pulled forward a
            // little (towards 1 with reversed depth) so they do not fight them.
            // Collision lies on the drawn surfaces it was made from; pulled forward further, so
            // it shows over them rather than fighting them.
            DepthBias: if shadow {
                1000
            } else if class == Class::Solid {
                64
            } else if pulled {
                16
            } else if depth_first {
                // A few steps away (reversed depth): the same surface, shaded after, always
                // passes the test against its own depth.
                -4
            } else {
                0
            },
            SlopeScaledDepthBias: if shadow || class == Class::Solid {
                2.0
            } else if pulled {
                1.0
            } else {
                0.
            },
            DepthBiasClamp: 0.,
            ..Default::default()
        },
        DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
            DepthEnable: (!matches!(class, Class::Overlay | Class::TrisOver)).into(),
            DepthWriteMask: if blending || class == Class::Sky {
                D3D12_DEPTH_WRITE_MASK_ZERO
            } else {
                D3D12_DEPTH_WRITE_MASK_ALL
            },
            // The world uses reversed depth; the shadow map does not.
            DepthFunc: if shadow {
                D3D12_COMPARISON_FUNC_LESS_EQUAL
            } else if factor {
                // Behind what is drawn there (reversed depth).
                D3D12_COMPARISON_FUNC_LESS
            } else {
                D3D12_COMPARISON_FUNC_GREATER_EQUAL
            },
            ..Default::default()
        },
        InputLayout: if class == Class::Grass {
            D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: grass_layout.as_ptr(),
                NumElements: grass_layout.len() as u32,
            }
        } else if coloured || class == Class::Sprites {
            D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: line_layout.as_ptr(),
                NumElements: line_layout.len() as u32,
            }
        } else {
            D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: layout.as_ptr(),
                NumElements: if matches!(class, Class::Sky | Class::Falling) {
                    0
                } else {
                    layout.len() as u32
                },
            }
        },
        PrimitiveTopologyType: if line {
            D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE
        } else {
            D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE
        },
        NumRenderTargets: if depth_only { 0 } else { 1 },
        RTVFormats: rtv,
        DSVFormat: if shadow { DXGI_FORMAT_D32_FLOAT } else { depth },
        SampleDesc: DXGI_SAMPLE_DESC { Count: samples.max(1), Quality: 0 },
        ..Default::default()
    };
    // SAFETY: the descriptor and everything it points to outlive the call.
    let pso = unsafe { device.CreateGraphicsPipelineState(&desc) };
    drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
    pso.map_err(|e| anyhow!("{e}{}", crate::device::debug_messages(device)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{CpuFence, release_barrier, transition};
    use crate::gpu::{Descriptors, SourceMip, Staging, texture_view, upload_texture};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D::{
        D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    };
    use windows::core::Interface;

    const SIZE: u32 = 256;
    const HDR: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
    const DEPTH: DXGI_FORMAT = DXGI_FORMAT_D32_FLOAT;

    fn target(device: &ID3D12Device, format: DXGI_FORMAT, samples: u32) -> ID3D12Resource {
        let depth = format == DEPTH;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: SIZE as u64,
            Height: SIZE,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
            Flags: if depth {
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
            } else {
                D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
            },
            ..Default::default()
        };
        let state = if depth {
            D3D12_RESOURCE_STATE_DEPTH_WRITE
        } else {
            D3D12_RESOURCE_STATE_RENDER_TARGET
        };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: a plain creation call.
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    state,
                    None,
                    &mut r,
                )
                .unwrap();
        }
        r.unwrap()
    }

    /// The same overlapping solid, alpha-tested and coverage-tested triangles with and without
    /// the depth-first pass: the pixels must match.
    #[test]
    fn depth_first_draws_the_same_picture() {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a plain creation call.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.is_err() {
            eprintln!("no D3D12 device: skipped");
            return;
        }
        let device = device.unwrap();
        for samples in [1, 4] {
            let (plain, shaded) = draw(&device, samples, false, None, None);
            let (first, fewer) = draw(&device, samples, true, None, None);
            assert!(fewer > 0 && fewer < shaded, "{fewer} pixels shaded, {shaded} without");
            // Every pixel is covered as much as before: nothing hidden shows, nothing is lost.
            assert!(plain.iter().zip(&first).all(|(a, b)| a[3] == b[3]));
            let covered = plain.iter().filter(|p| p[3] != 0).count();
            assert!(covered > plain.len() / 4, "{covered} pixels drawn");
            // With multisampling, a triangle's coordinates on an edge pixel are read among the
            // samples still in front, which draw order always could move.
            let differ = plain.iter().zip(&first).filter(|(a, b)| a != b).count();
            let allowed = if samples > 1 { plain.len() / 200 } else { 0 };
            assert!(differ <= allowed, "{differ} of {} pixels, {samples} samples", plain.len());
        }
    }

    /// Casters with a solid texture leave the same depth in the shadow map with and without
    /// the alpha test.
    #[test]
    fn solid_shadow_casters_need_no_alpha_test() {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a plain creation call.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.is_err() {
            eprintln!("no D3D12 device: skipped");
            return;
        }
        let device = device.unwrap();
        // Two depths a texel of the read back buffer, the first half of it.
        let depths = |k: usize| -> Vec<u32> {
            let (v, _) = draw(&device, 1, false, None, Some(k));
            let two = |t: &[u16; 4]| [0, 2].map(|i| t[i] as u32 | (t[i + 1] as u32) << 16);
            v[..v.len() / 2].iter().flat_map(two).collect()
        };
        let (solid, tested) = (depths(0), depths(1));
        let covered = solid.iter().filter(|&&d| f32::from_bits(d) < 1.).count();
        assert!(covered > solid.len() / 4, "{covered} texels covered");
        assert!(solid == tested);
    }

    /// A hundred lights of every kind over the same triangles: trying only those the grid names
    /// for a pixel's cell draws what trying all of them does.
    #[test]
    fn the_light_grid_loses_no_light() {
        use crate::world_renderer::{GpuLight, light_grid};
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a plain creation call.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.is_err() {
            eprintln!("no D3D12 device: skipped");
            return;
        }
        let device = device.unwrap();
        let mut seed = 3u32;
        let mut rnd = |lo: f32, hi: f32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            lo + (hi - lo) * ((seed >> 8) as f32 / 16777216.)
        };
        let lights: Vec<GpuLight> = (0..100)
            .map(|k| GpuLight {
                position: [rnd(-70., 70.), rnd(0., 80.), rnd(-40., 40.)],
                falloff: rnd(2., 25.),
                colour: [rnd(0.5, 6.), rnd(0.5, 6.), rnd(0.5, 6.)],
                falloff_exponent: rnd(0., 4.),
                direction: [0., 1., 0.],
                kind: [1, 2, 4][k % 3],
                cone_inner: 0.4,
                cone_outer: 1.2,
                extent: if k % 3 == 2 { rnd(0., 10.) } else { 0. },
                flags: 0,
                plane: [0.; 4],
            })
            .collect();
        let mut grid = Vec::new();
        light_grid(&lights, athanor_world::Vec3::ZERO, &mut grid);
        let named: u32 = grid.iter().flatten().map(|m| m.count_ones()).sum();
        assert!((named as usize) < grid.len() * lights.len() / 4, "{named} lights named");
        let bytes = |grid: &[[u32; 4]]| -> Vec<u8> {
            let mut v: Vec<u8> = grid.iter().flatten().flat_map(|w| w.to_le_bytes()).collect();
            // SAFETY: `GpuLight` is plain floats and words.
            v.extend_from_slice(unsafe {
                std::slice::from_raw_parts(lights.as_ptr().cast(), size_of_val(&lights[..]))
            });
            v
        };
        let every = vec![[u32::MAX, u32::MAX, u32::MAX, 0xF]; grid.len()];
        let (all, _) = draw(&device, 1, false, Some(&bytes(&every)), None);
        let (near, _) = draw(&device, 1, false, Some(&bytes(&grid)), None);
        let (none, _) = draw(&device, 1, false, None, None);
        let lit = all.iter().zip(&none).filter(|(a, b)| a != b).count();
        assert!(lit > all.len() / 8, "{lit} pixels lit");
        let differ = all.iter().zip(&near).filter(|(a, b)| a != b).count();
        assert_eq!(differ, 0, "of {lit} lit pixels");
    }

    /// The picture, and the pixels its colour pass shaded.
    fn draw(
        device: &ID3D12Device,
        samples: u32,
        depth_first: bool,
        lights: Option<&[u8]>,
        shadow: Option<usize>,
    ) -> (Vec<[u16; 4]>, u64) {
        let pass =
            WorldPass::new(device, DXGI_FORMAT_B8G8R8A8_UNORM, HDR, DEPTH, 64, samples, true, 0.)
                .unwrap();
        let mut heap = Descriptors::new(device, 64).unwrap();
        let mut staging = Staging::new(device, 8 << 20).unwrap();
        // SAFETY: a straight run of one list on one queue, waited for before anything it uses
        // is dropped; every pointer handed over outlives its call.
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            // A white texel, a pattern of alpha, and one without.
            let white = heap.alloc().unwrap();
            let ramp = heap.alloc().unwrap();
            let solid = heap.alloc().unwrap();
            let px = [255u8; 4];
            let w = upload_texture(
                device,
                &list,
                &mut staging,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                1,
                1,
                &[SourceMip { row_pitch: 4, rows: 1, bytes: &px }],
            )
            .unwrap();
            texture_view(device, &heap, white, &w, DXGI_FORMAT_R8G8B8A8_UNORM, 1);
            let bytes: Vec<u8> = (0..64 * 64u32)
                .flat_map(|i| {
                    let (x, y) = (i % 64, i / 64);
                    [200, (x * 4) as u8, (y * 4) as u8, (((x * 37) ^ (y * 21)) & 255) as u8]
                })
                .collect();
            let r = upload_texture(
                device,
                &list,
                &mut staging,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                64,
                64,
                &[SourceMip { row_pitch: 256, rows: 64, bytes: &bytes }],
            )
            .unwrap();
            texture_view(device, &heap, ramp, &r, DXGI_FORMAT_R8G8B8A8_UNORM, 1);

            let opaque: Vec<u8> =
                bytes.chunks(4).flat_map(|p| [p[1] / 2 + 60, p[2] / 2 + 60, 90, 255]).collect();
            let o = upload_texture(
                device,
                &list,
                &mut staging,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                64,
                64,
                &[SourceMip { row_pitch: 256, rows: 64, bytes: &opaque }],
            )
            .unwrap();
            texture_view(device, &heap, solid, &o, DXGI_FORMAT_R8G8B8A8_UNORM, 1);

            // 600 triangles through one another, seen along +y with reversed depth.
            let mut seed = 7u32;
            let mut rnd = |lo: f32, hi: f32| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                lo + (hi - lo) * ((seed >> 8) as f32 / 16777216.)
            };
            let mut v: Vec<u8> = Vec::new();
            for _ in 0..600 {
                let d = rnd(5., 60.);
                let (cx, cz) = (rnd(-d, d), rnd(-d, d));
                let col = [rnd(40., 255.) as u8, rnd(40., 255.) as u8, 120, 255];
                for _ in 0..3 {
                    let p = [cx + rnd(-8., 8.), d + rnd(-3., 3.), cz + rnd(-8., 8.)];
                    p.iter().for_each(|f| v.extend(f.to_le_bytes()));
                    v.extend([0, 0x81u8, 0, 0]);
                    v.extend(col);
                    v.extend(rnd(0., 2.).to_le_bytes());
                    v.extend(rnd(0., 2.).to_le_bytes());
                    v.extend([127, 0, 0, 127]);
                    v.extend(col);
                    v.extend([0; 4]);
                }
            }
            let stride = 40;
            let (buf, off, dst) = staging.alloc(device, v.len() as u64, 256).unwrap();
            dst.copy_from_slice(&v);
            let vbv = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: buf.GetGPUVirtualAddress() + off,
                SizeInBytes: v.len() as u32,
                StrideInBytes: stride,
            };
            let fc = FrameConstants {
                vp: [[1., 0., 0., 0.], [0., 0., 1., 0.], [0., 0., 0., 0.1], [0., 1., 0., 0.]],
                cam: [0., 0., 0., 1.],
                light_dir: [0.3, -0.9, 0.3, 0.],
                light_col: [1.; 4],
                light_amb: [0.3; 4],
                zenith_constants: [0., 0., 0., 1.],
                opts: [0., 0., if lights.is_some() { 100. } else { 0. }, 0.],
                ..Default::default()
            };
            let lit = lights.map(|l| {
                let (buf, off, dst) = staging.alloc(device, l.len() as u64, 256).unwrap();
                dst.copy_from_slice(l);
                buf.GetGPUVirtualAddress() + off
            });
            let (buf, off, dst) = staging.alloc(device, 1024, 256).unwrap();
            dst[..std::mem::size_of_val(&fc)].copy_from_slice(std::slice::from_raw_parts(
                (&raw const fc).cast(),
                std::mem::size_of_val(&fc),
            ));
            let cb = buf.GetGPUVirtualAddress() + off;

            let (color, depth) = (target(device, HDR, samples), target(device, DEPTH, samples));
            let (_rh, rtv, _) =
                crate::device::descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1).unwrap();
            let (_dh, dsv, _) =
                crate::device::descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1).unwrap();
            let rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv };
            let dsv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv };
            device.CreateRenderTargetView(&color, None, rtv);
            device.CreateDepthStencilView(&depth, None, dsv);
            list.OMSetRenderTargets(1, Some(&rtv), false, Some(&dsv));
            list.ClearRenderTargetView(rtv, &[0.; 4], None);
            list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 0., 0, None);
            list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: SIZE as f32,
                Height: SIZE as f32,
                MaxDepth: 1.,
                ..Default::default()
            }]);
            list.RSSetScissorRects(&[RECT {
                right: SIZE as i32,
                bottom: SIZE as i32,
                ..Default::default()
            }]);
            list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            list.SetGraphicsRootSignature(&pass.root);
            list.SetGraphicsRootConstantBufferView(1, cb);
            for slot in [2, 3, 4, 5] {
                list.SetGraphicsRootDescriptorTable(slot, heap.gpu(white));
            }
            list.SetGraphicsRootDescriptorTable(6, heap.gpu(0));
            list.SetGraphicsRootShaderResourceView(7, lit.unwrap_or(cb));
            list.SetGraphicsRootShaderResourceView(8, cb);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.IASetVertexBuffers(0, Some(&[vbv]));
            let mut dc = [0f32; DRAW_WORDS as usize];
            (dc[0], dc[5], dc[10]) = (1., 1., 1.);
            dc[48..][..4].fill(f32::from_bits(u32::MAX));
            list.SetGraphicsRoot32BitConstants(0, DRAW_WORDS, dc.as_ptr().cast(), 0);
            if let Some(k) = shadow {
                list.OMSetRenderTargets(0, None, false, Some(&dsv));
                list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 1., 0, None);
                list.SetPipelineState(&pass.shadow[k]);
                list.SetGraphicsRootDescriptorTable(2, heap.gpu(solid));
                list.DrawInstanced(1800, 1, 0, 0);
            }
            let main = [&pass.solid_opaque.solid, &pass.opaque.solid, &pass.cutout.solid];
            let mut timer = crate::timer::GpuTimer::<3>::new(device).unwrap();
            timer.set_frequency(queue.GetTimestampFrequency().unwrap());
            // A frame that counts, in the second slot.
            let frame = 5;
            timer.mark(&list, frame, 0);
            timer.count(&list, frame, 0, true);
            let texture = |k: usize| heap.gpu(if k == 0 { solid } else { ramp });
            if depth_first {
                // As the renderer: alpha-tested draws only without multisampling.
                for k in 0..if samples > 1 { 1 } else { 3 } {
                    list.SetPipelineState(&pass.depth_first[k.min(1)]);
                    list.SetGraphicsRootDescriptorTable(2, texture(k));
                    list.DrawInstanced(600, 1, k as u32 * 600, 0);
                }
            }
            timer.count(&list, frame, 0, false);
            timer.mark(&list, frame, 1);
            timer.count(&list, frame, 1, true);
            for (k, pso) in main.into_iter().enumerate().filter(|_| shadow.is_none()) {
                list.SetPipelineState(pso);
                list.SetGraphicsRootDescriptorTable(2, texture(k));
                list.DrawInstanced(600, 1, k as u32 * 600, 0);
            }

            timer.count(&list, frame, 1, false);
            timer.mark(&list, frame, 2);
            timer.resolve(&list, frame);

            // Each pixel as the resolve averages its samples.
            let single = if shadow.is_some() {
                let b = transition(
                    &depth,
                    D3D12_RESOURCE_STATE_DEPTH_WRITE,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
                list.ResourceBarrier(std::slice::from_ref(&b));
                release_barrier(b);
                depth.clone()
            } else if samples > 1 {
                let s = target(device, HDR, 1);
                let b = [
                    transition(
                        &color,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
                    ),
                    transition(
                        &s,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        D3D12_RESOURCE_STATE_RESOLVE_DEST,
                    ),
                ];
                list.ResourceBarrier(&b);
                b.into_iter().for_each(release_barrier);
                list.ResolveSubresource(&s, 0, &color, 0, HDR);
                let b = transition(
                    &s,
                    D3D12_RESOURCE_STATE_RESOLVE_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
                list.ResourceBarrier(std::slice::from_ref(&b));
                release_barrier(b);
                s
            } else {
                let b = transition(
                    &color,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
                list.ResourceBarrier(std::slice::from_ref(&b));
                release_barrier(b);
                color.clone()
            };
            let bytes = SIZE as usize * SIZE as usize * 8;
            let mut back: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: bytes as u64,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut back,
                )
                .unwrap();
            let back = back.unwrap();
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(back.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: if shadow.is_some() { DXGI_FORMAT_R32_FLOAT } else { HDR },
                            Width: SIZE,
                            Height: SIZE,
                            Depth: 1,
                            RowPitch: SIZE * if shadow.is_some() { 4 } else { 8 },
                        },
                    },
                },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(single.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            drop(std::mem::ManuallyDrop::into_inner(dst.pResource));
            drop(std::mem::ManuallyDrop::into_inner(src.pResource));
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let mut fence = CpuFence::new(device).unwrap();
            fence.signal(&queue).unwrap();
            fence.wait().unwrap();
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).unwrap();
            let out: Vec<[u16; 4]> =
                std::slice::from_raw_parts(p.cast::<[u16; 4]>(), (SIZE * SIZE) as usize).to_vec();
            back.Unmap(0, None);
            if shadow.is_some() {
                return (out, 0);
            }
            let spans = timer.collect(frame + 2).expect("a measured frame");
            assert!(spans[1] > 0. && spans[1] < 60_000., "{spans:?}");
            let [depth, colour] = timer.take_counts().expect("a counted frame");
            // Triangles, by pass: the depth-first one draws the solid third with multisampling.
            assert_eq!(colour[0], 600);
            assert_eq!(
                depth[0],
                if !depth_first {
                    0
                } else if samples > 1 {
                    200
                } else {
                    600
                }
            );
            (out, colour[2])
        }
    }
}
