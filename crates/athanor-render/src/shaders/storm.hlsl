// Rain, snow and lightning on the map's surfaces, the same in the rasterizer and the ray
// tracer. Each shader finds for itself how open to the sky a point is.

float2 stormHash(float2 p) {
    float3 q = frac(p.xyx * float3(0.1031, 0.1030, 0.0973));
    q += dot(q, q.yzx + 33.33);
    return frac((q.xx + q.yz) * q.zy);
}
float stormNoise(float2 p) {
    float2 i = floor(p), f = p - i;
    f = f * f * (3.0 - 2.0 * f);
    return lerp(lerp(stormHash(i).x, stormHash(i + float2(1, 0)).x, f.x),
                lerp(stormHash(i + float2(0, 1)).x, stormHash(i + 1).x, f.x), f.y);
}

// The rings drops leave on water: the slope they give it. `pix` is a pixel's width there, past
// which they are too fine to draw.
float2 rainRings(float2 wp, float pix) {
    float show = storm.x * saturate(1.5 - pix * 60.0);
    if (show <= 0.0) return 0;
    float2 slope = 0;
    [unroll] for (int k = 0; k < 2; k++) {
        float2 g = wp * (k == 0 ? 3.1 : 4.7) + k * 17.3, c = floor(g);
        float2 h = stormHash(c);
        float t = stormFlash.w * (1.3 + h.x * 0.6) + h.y * 7.0;
        // Each time a cell's ring has run out, another drop lands elsewhere in it.
        float2 at = stormHash(c + floor(t) * 3.7) * 0.5 + 0.25;
        float age = frac(t);
        float2 d = g - c - at;
        float r = length(d), x = (r - age * 0.45) * 26.0;
        slope += d / max(r, 1e-3) * (sin(x) * exp(-x * x * 0.12) * (1.0 - age) * (1.0 - age)
            * smoothstep(0.5, 0.35, r));
    }
    return slope * (0.35 * show);
}

// What the weather makes of a surface.
struct Weathered {
    // How much of it water darkens, and how much stands under a puddle.
    float film, puddle;
    float snow;
};
// `gn` is the surface's own normal and `n` the one its normal map gives it; `open` how much of
// the sky's water reaches it.
Weathered weathered(float3 wp, float3 gn, float3 n, float open) {
    Weathered w = (Weathered)0;
    if (storm.z > 0.0) {
        // Walls take less of it than floors.
        w.film = storm.z * open * lerp(0.3, 1.0, saturate(gn.z * 1.4));
        float low = stormNoise(wp.xy * 0.23) * 0.65 + stormNoise(wp.xy * 0.9 + 11.0) * 0.35;
        w.puddle = smoothstep(0.72 - 0.28 * storm.z, 0.86 - 0.28 * storm.z, low)
            * smoothstep(0.965, 0.995, gn.z) * storm.z * open;
    }
    if (storm.w > 0.0) {
        float drift = stormNoise(wp.xy * 1.7) * 0.25 + stormNoise(wp.xy * 7.0) * 0.1;
        w.snow = smoothstep(0.35, 0.75, lerp(gn.z, n.z, 0.5) + drift - 0.15) * open * storm.w;
        w.film *= 1.0 - w.snow;
        w.puddle *= 1.0 - w.snow;
    }
    return w;
}
float3 weatheredColour(float3 c, Weathered w) {
    c *= 1.0 - 0.42 * max(w.film * 0.8, w.puddle);
    return lerp(c, float3(0.8, 0.84, 0.9), w.snow);
}
// Water fills what the normal map carves; snow lies over it.
float3 weatheredNormal(float3 n, float3 gn, Weathered w, float3 wp, float pix) {
    n = lerp(n, gn, max(max(w.film * 0.35, w.puddle), w.snow * 0.7));
    if (w.puddle > 0.01) n.xy += rainRings(wp.xy, pix) * w.puddle;
    return safeNorm(n, gn);
}
