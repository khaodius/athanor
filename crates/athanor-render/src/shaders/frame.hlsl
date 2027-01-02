// What every world shader reads: the frame's constants, the sky, the haze and the ambient
// light. Compiled into the rasterizer's shaders at run time and the ray tracer's ahead of time.
// A unit vector, or `f` when `v` is too short to have a direction: zero normals and tangents
// in the game's meshes would otherwise put NaNs into the scene, which bloom spreads into
// flashing blocks.
float3 safeNorm(float3 v, float3 f) {
    float l = dot(v, v);
    return l > 1e-12 ? v * rsqrt(l) : f;
}
// Drops NaNs (min and max return the other operand) and keeps a colour inside half floats.
float3 sanitize(float3 c) { return min(max(c, 0), 60000); }
// The drawables' own lights near the camera; opts.z of them.
struct Light {
    float3 pos; float falloff;
    float3 col; float falloffExp;
    float3 dir; uint kind;
    float coneInner; float coneOuter; float extent;
    // Bit 0 interior surfaces only, 1 exterior only, 2 no highlights, 3 culling plane used.
    uint flags;
    float4 plane;
};
cbuffer Frame : register(b1) {
    row_major float4x4 vp;
    float4 cam;
    float4 lightDir;
    float4 lightCol;
    float4 lightAmb;
    float4 natUp;
    float4 natDown;
    float4 artUp;
    float4 artDown;
    float4 fog;
    float4 fogCol;
    float4 rayRight;
    float4 rayUp;
    float4 rayFwd;
    float4 opts;
    float4 zenithCol;
    float4 zenithTransCol;
    float4 zenithConst;
    float4 azEastCol;
    float4 azWestCol;
    float4 azTrans;
    float4 skyParams;
    float4 sunDir;
    float4 sunColHdr;
    float4 sunConst;
    float4 sunDiscCol;
    float4 moonDir;
    float4 moonCol;
    row_major float4x4 lightVP[4];
    float4 shadowParams;
    float4 wind;
    float4 cloudLight;
    float4 intUp;
    float4 intDown;
    // The weather: x rain, y snow falling, z how wet the ground is, w the snow lying on it.
    float4 storm;
    // rgb what a lightning flash lights the map with this moment, w the weather's clock.
    float4 stormFlash;
    // xyz towards the lightning, w how bright the clouds around it are.
    float4 boltDir;
    // xyz the way the rain falls.
    float4 rainDir;
    // The map from above: what stands between a place and the sky. x the picture's place in the
    // descriptor heap, y 1 when there is one, z its depth bias, w its width in texels.
    float4 shelter;
    row_major float4x4 shelterVP;
};
// Exposure only; the filmic curve CodeWalker's final pass applies runs after bloom.
float3 tonemap(float3 c) {
    if (cam.w <= 0.0) return saturate(c);
    return c * cam.w;
}

// The sky's colour along a view direction: azimuth east to west across the horizon, blended up
// to the zenith, then the sun's Mie scatter.
float3 skyColourHaze(float3 d, bool haze) {
    float zen = max(d.z, 0.0);
    float az = sqrt(saturate(d.x * -0.5 + 0.5));
    float atp = azTrans.w;
    float3 horiz = az < atp
        ? lerp(azEastCol.rgb, azTrans.rgb, az / max(atp, 1e-4))
        : lerp(azTrans.rgb, azWestCol.rgb, (az - atp) / max(1.0 - atp, 1e-4));
    float tb = lerp(zenithConst.y, zenithConst.z, az);
    float3 toTrans = zenithTransCol.rgb - horiz;
    float3 low = horiz + toTrans * tb;
    float z0 = zenithConst.x;
    float up = saturate(saturate((zen - z0) / max(1.0 - z0, 1e-4)) / max(zenithConst.w, 1e-4));
    float3 c = lerp(low, zenithCol.rgb, up);
    if (zen < z0) c = horiz + toTrans * tb * (zen / max(z0, 1e-4));
    c *= skyParams.x;
    // Lightning lights the clouds, most of all around itself.
    if (stormFlash.x > 0.0) {
        float near = saturate(dot(d, boltDir.xyz));
        c += stormFlash.rgb * (0.25 + boltDir.w * pow(near, 24.0));
    }
    // Mie scattering around the sun.
    float mu = dot(d, sunDir.xyz);
    float k = abs(sunConst.y - sunConst.x * mu);
    float phase = (mu * mu + 1.0) / max(pow(k, 1.5), 1e-4);
    // Below the horizon the map hides the sun: no scatter there.
    float above = smoothstep(-0.01, 0.015, d.z);
    float m = phase * sunConst.z * above;
    float3 lit = c * saturate(1.0 - m) + saturate(m) * sunColHdr.rgb * sunConst.w;
    // Haze in front of the map: warmed towards the sun's colour, never brighter than the sky
    // there. The sun's own glow, HDR bright, washed the hills on the sun's side white, as if
    // the light came through them.
    if (haze) {
        float3 sc = sunColHdr.rgb / max(max(sunColHdr.r, max(sunColHdr.g, sunColHdr.b)), 1e-4);
        float br = max(c.r, max(c.g, c.b));
        return lerp(c, sc * br, saturate(m) * 0.5);
    }
    // Past the map's edge the view looks under the horizon: the horizon's own haze, flat, so
    // the sun's glow never shows through there.
    float3 under = horiz * skyParams.x;
    return lerp(under, lit, smoothstep(-0.01, 0.01, d.z));
}
float3 skyColour(float3 d) { return skyColourHaze(d, false); }

// Height fog and aerial perspective: light lost to and scattered by haze that thins with
// height. Near the camera the haze takes a darker horizon colour; far off it takes the sky's
// colour along the view, so distant buildings fade into the horizon behind them.
float3 atmosphere(float3 c, float3 wp) {
    float3 v = wp - cam.xyz;
    float dist = length(v);
    float d = max(dist - fog.x, 0.0);
    if (d <= 0.0 || fog.y <= 0.0) return c;
    float k = max(fog.w, 1e-6);
    float kz = k * v.z;
    // The mean density along the ray: the integral of exp(-k h) over the ray's heights.
    float along = abs(kz) > 1e-4 ? (1.0 - exp(-kz)) / kz : 1.0;
    float optical = fog.y * d * exp(-k * (cam.z - fogCol.w)) * along;
    float f = (1.0 - exp(-optical)) * fog.z;
    float3 dir = v / max(dist, 1e-3);
    float3 farCol = skyColourHaze(float3(dir.xy, max(dir.z, 0.02)), true);
    float3 fc = lerp(fogCol.rgb, farCol, saturate(d / 1500.0));
    return lerp(c, fc, f);
}

float3 ambientLight(float3 diff, float nz, float4 upCol, float4 downCol, float amount) {
    float bf = nz * 0.5 + 0.5;
    return diff * (upCol.rgb * saturate(1.0 - bf) + downCol.rgb * saturate(bf)) * amount;
}

// CodeWalker's gFlowParams: two saw-tooth offsets half a cycle apart and the triangle weights
// that cross-fade them, so the ripples travel without ever jumping back.
float4 waterFlowParams() {
    float t = fmod(opts.y, 1000.0);
    float ta = t * 2.0;
    float t1 = frac(ta * 0.25) * 4.0;
    float t2 = frac((ta + 2.0) * 0.25) * 4.0;
    float s1 = (t1 < 2.0 ? t1 : 4.0 - t1) * 0.25;
    float s2 = (t2 < 2.0 ? t2 : 4.0 - t2) * 0.25;
    return float4(t1 * 0.5, t2 * 0.5, s1, s2);
}

// How much the sea hides what is under it. Near the camera the bed shows through a little; far
// off nothing does, or the square of sea bed modelled around an island shows as one.
float waterCover(float dist) { return lerp(0.9, 1.0, smoothstep(50.0, 400.0, dist)); }

// The sky with its sun, moon and stars.
float3 skyPicture(float3 d) {
    float3 c = skyColour(d);
    // Sun and moon discs.
    float sd = dot(d, sunDir.xyz);
    float sunR = 0.0045 * max(skyParams.z, 0.2);
    // Sun and moon set behind the horizon rather than showing through the ground.
    float above = smoothstep(0.0, 0.01, d.z);
    c += sunDiscCol.rgb * sunColHdr.w * smoothstep(cos(sunR * 1.15), cos(sunR), sd) * above;
    float md = dot(d, moonDir.xyz);
    float moonR = 0.006 * max(skyParams.w, 0.2);
    c += moonCol.rgb * moonDir.w * smoothstep(cos(moonR * 1.1), cos(moonR), md) * above;
    // Stars above the horizon at night.
    float3 cell = floor(d * 400.0);
    float h = frac(sin(dot(cell, float3(12.9898, 78.233, 37.719))) * 43758.5453);
    // Faded out while the sun is up: the timecycle keeps their intensity all day, and in the
    // game the bright sky hides them.
    c += step(0.9985, h) * skyParams.y * saturate(d.z * 4.0) * saturate(0.5 - sunDir.z * 6.0);
    return c;
}
