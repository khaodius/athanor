// The passes around the path tracer: its own denoiser, for cards and settings without Ray
// Reconstruction, and what turns its output into the picture.
#include "scene.hlsl"

float viewZ(float d) { return nearZ * farZ / (nearZ + d * (farZ - nearZ)); }
float3 placeOf(int2 px, float d) {
    float2 nd = (float2(px) + 0.5 - jitter) / size * float2(2, -2) + float2(-1, 1);
    return (rayFwd.xyz + rayRight.xyz * nd.x + rayUp.xyz * nd.y) * viewZ(d);
}
float4 at(uint k, int2 px) { return heapTex[k].Load(int3(px, 0)); }
float3 toYcc(float3 c) {
    return float3(dot(c, float3(0.25, 0.5, 0.25)), dot(c, float3(0.5, 0, -0.5)), dot(c, float3(-0.25, 0.5, -0.25)));
}
float3 fromYcc(float3 c) { float t = c.x - c.z; return float3(t + c.y, c.x + c.z, t - c.y); }

// k0: diffuse, specular, depth, normal. k1: motion, last depth, last normal, last diffuse.
// k2: last specular, last moments, out diffuse, out specular. k3: out moments, whether the
// history can be used.
[numthreads(8, 8, 1)]
void cs_temporal(uint2 px : SV_DispatchThreadID) {
    if (any(px >= size)) return;
    float4 diff = at(k0.x, px), spec = at(k0.y, px);
    float d = at(k0.z, px).r;
    if (d <= 0) {
        heapUav[k2.z][px] = 0; heapUav[k2.w][px] = 0; heapUav[k3.x][px] = 0;
        return;
    }
    float4 nr = at(k0.w, px);
    float3 p = placeOf(px, d);
    float4 was = mul(prevVP, float4(placeBefore(p), 1));
    float wz = was.w;
    float2 q = float2(px) + at(k1.x, px).xy;
    int2 b = int2(floor(q));
    float2 f = q - b;
    float4 hd = 0, hs = 0, hm = 0;
    float sum = 0;
    if (k3.y != 0 && wz > 0) {
        [unroll] for (int i = 0; i < 4; i++) {
            int2 o = int2(i & 1, i >> 1), t = b + o;
            if (any(t < 0) || any(t >= int2(size))) continue;
            float pd = at(k1.y, t).r;
            if (pd <= 0) continue;
            float w = (o.x ? f.x : 1 - f.x) * (o.y ? f.y : 1 - f.y);
            float3 pn = at(k1.z, t).xyz;
            // The same surface: as far away as it should be, and facing the same way.
            float slack = 0.02 + 0.03 * (1 - saturate(abs(dot(normalize(p), nr.xyz))));
            if (abs(viewZ(pd) - wz) > wz * slack || dot(pn, nr.xyz) < 0.7) continue;
            hd += at(k1.w, t) * w; hs += at(k2.x, t) * w; hm += at(k2.y, t) * w;
            sum += w;
        }
    }
    float len = 0;
    if (sum > 0.01) { hd /= sum; hs /= sum; hm /= sum; len = hm.z; }
    // The specular history is held to what is around the pixel now: reflections move on their
    // own as the camera does.
    float3 m1 = 0, m2 = 0;
    float wide = 0;
    [unroll] for (int y = -2; y <= 2; y++)
        [unroll] for (int x = -2; x <= 2; x++) {
            int2 t = clamp(int2(px) + int2(x, y), 0, int2(size) - 1);
            float3 c = toYcc(at(k0.y, t).rgb);
            m1 += c; m2 += c * c; wide += 1;
        }
    m1 /= wide; m2 /= wide;
    float3 sg = sqrt(max(m2 - m1 * m1, 0)) * lerp(1.0, 2.5, saturate(nr.w * 2));
    if (len > 0) hs.rgb = fromYcc(clamp(toYcc(hs.rgb), m1 - sg, m1 + sg));
    // Lightning would leave its light behind for as long as the history goes back.
    float most = stormFlash.b > 0.02 ? min(histLen, 3.0) : histLen;
    len = min(len + 1, most);
    float slen = min(len, lerp(min(4.0, most), most, saturate(nr.w * 2.5)));
    float ld = lum(diff.rgb);
    float2 mo = lerp(hm.xy, float2(ld, ld * ld), 1.0 / len);
    heapUav[k2.z][px] = lerp(hd, diff, 1.0 / len);
    heapUav[k2.w][px] = lerp(hs, spec, 1.0 / slen);
    heapUav[k3.x][px] = float4(mo, len, 0);
}

// One pass of an edge-avoiding wavelet filter. k0: diffuse, specular, depth, normal. k1: out
// diffuse, out specular, moments, the step in pixels.
[numthreads(8, 8, 1)]
void cs_atrous(uint2 px : SV_DispatchThreadID) {
    if (any(px >= size)) return;
    float d = at(k0.z, px).r;
    float4 diff = at(k0.x, px), spec = at(k0.y, px);
    if (d <= 0) { heapUav[k1.x][px] = 0; heapUav[k1.y][px] = 0; return; }
    float4 nr = at(k0.w, px);
    float3 p = placeOf(px, d);
    float4 mo = at(k1.z, px);
    int step = int(k1.w);
    // How noisy the pixel is: over time once there is a history, by its neighbours before.
    float var = max(mo.y - mo.x * mo.x, 0);
    if (mo.z < 4) var = max(var, mo.x * mo.x * 4.0 / max(mo.z, 1));
    float sl = 1.0 / (4.0 * sqrt(var / max(mo.z, 1)) + 0.02 * mo.x + 1e-4);
    float ld = lum(diff.rgb), ls = lum(spec.rgb);
    float ss = 1.0 / (0.6 * ls + 1e-3) * 0.6;
    float pix = viewZ(d) * cone;
    // A sharp reflection is barely blurred, a rough one as far as the light on the surface.
    float rough = saturate(nr.w * 1.6);
    float3 sumD = diff.rgb, sumS = spec.rgb;
    float wd = 1, ws = 1;
    static const float kern[3] = { 0.375, 0.25, 0.0625 };
    [unroll] for (int y = -2; y <= 2; y++)
        [unroll] for (int x = -2; x <= 2; x++) {
            if (x == 0 && y == 0) continue;
            int2 t = int2(px) + int2(x, y) * step;
            if (any(t < 0) || any(t >= int2(size))) continue;
            float td = at(k0.z, t).r;
            if (td <= 0) continue;
            float4 tn = at(k0.w, t);
            float k = kern[abs(x)] * kern[abs(y)] / (0.375 * 0.375);
            // How far off the pixel's own plane, in pixels.
            float off = abs(dot(placeOf(t, td) - p, nr.xyz)) / (pix * (1.0 + step));
            float g = k * exp(-off * 1.5);
            float nn = saturate(dot(nr.xyz, tn.xyz));
            float4 c = at(k0.x, t), s = at(k0.y, t);
            float a = g * pow(nn, 32.0) * exp(-abs(lum(c.rgb) - ld) * sl);
            float b = g * pow(nn, lerp(256.0, 32.0, rough)) * rough * rough
                * exp(-abs(lum(s.rgb) - ls) * ss) * exp(-abs(tn.w - nr.w) * 12.0);
            sumD += c.rgb * a; wd += a;
            sumS += s.rgb * b; ws += b;
        }
    heapUav[k1.x][px] = float4(sumD / wd, diff.a);
    heapUav[k1.y][px] = float4(sumS / ws, spec.a);
}

// The light put back on its surfaces, and what lies in front of them over that. k0: diffuse,
// specular, albedo, reflectance. k1: overlay, out.
[numthreads(8, 8, 1)]
void cs_compose(uint2 px : SV_DispatchThreadID) {
    if (any(px >= size)) return;
    float4 o = at(k1.x, px);
    float3 c = at(k0.x, px).rgb * at(k0.z, px).rgb + at(k0.y, px).rgb * at(k0.w, px).rgb;
    heapUav[k1.y][px] = float4(sanitize(c * o.a + o.rgb), 1);
}

// The mean of every frame since the view last changed: with no denoiser, the exact picture in
// the end. k0: this frame, the mean so far, out, frames so far.
[numthreads(8, 8, 1)]
void cs_accumulate(uint2 px : SV_DispatchThreadID) {
    if (any(px >= size)) return;
    float3 c = at(k0.x, px).rgb;
    if (k0.w > 0) c = lerp(at(k0.y, px).rgb, c, 1.0 / (k0.w + 1.0));
    heapUav[k0.z][px] = float4(c, 1);
}

// Anti-aliasing over time, and the way up to the output's size where DLSS is not there to do
// it. k0: colour, depth, motion, last output. k1: out, whether the history can be used.
[numthreads(8, 8, 1)]
void cs_taa(uint2 px : SV_DispatchThreadID) {
    if (any(px >= outSize)) return;
    float2 uv = (px + 0.5) / outSize;
    // The output pixel in the render's pixels, which are shifted by the jitter.
    float2 rp = uv * size + jitter;
    int2 b = int2(floor(rp));
    float3 m1 = 0, m2 = 0, c = 0;
    float wsum = 0, near = 0;
    int2 nearAt = clamp(b, 0, int2(size) - 1);
    float scale = max((float)outSize.x / size.x, 1.0);
    [unroll] for (int y = -1; y <= 1; y++)
        [unroll] for (int x = -1; x <= 1; x++) {
            int2 t = clamp(b + int2(x, y), 0, int2(size) - 1);
            float3 s = at(k0.x, t).rgb;
            s = toYcc(s / (1 + lum(s)));
            m1 += s; m2 += s * s;
            float2 o = (float2(b + int2(x, y)) + 0.5 - rp) * scale;
            float w = exp(-2.29 * dot(o, o)) + 1e-5;
            c += s * w; wsum += w;
            float z = at(k0.y, t).r;
            if (z > near) { near = z; nearAt = t; }
        }
    c /= wsum; m1 /= 9; m2 /= 9;
    float2 mv = at(k0.z, nearAt).xy / size;
    float2 was = uv + mv;
    float3 outc = c;
    if (k1.y != 0 && all(was > 0) && all(was < 1)) {
        // The history through a Catmull-Rom filter in five taps, which keeps it sharp.
        float2 sp = was * outSize, tc = floor(sp - 0.5) + 0.5, f = sp - tc;
        float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f)), w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
        float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f)), w3 = f * f * (-0.5 + 0.5 * f);
        float2 w12 = w1 + w2, inv = 1.0 / outSize;
        float2 p0 = (tc - 1) * inv, p3 = (tc + 2) * inv, p12 = (tc + w2 / w12) * inv;
        Texture2D ht = heapTex[k0.w];
        float4 h = 0;
        h += float4(ht.SampleLevel(clampLin, float2(p12.x, p0.y), 0).rgb, 1) * (w12.x * w0.y);
        h += float4(ht.SampleLevel(clampLin, float2(p0.x, p12.y), 0).rgb, 1) * (w0.x * w12.y);
        h += float4(ht.SampleLevel(clampLin, p12, 0).rgb, 1) * (w12.x * w12.y);
        h += float4(ht.SampleLevel(clampLin, float2(p3.x, p12.y), 0).rgb, 1) * (w3.x * w12.y);
        h += float4(ht.SampleLevel(clampLin, float2(p12.x, p3.y), 0).rgb, 1) * (w12.x * w3.y);
        float3 hc = max(h.rgb / h.a, 0);
        hc = toYcc(hc / (1 + lum(hc)));
        float3 sg = sqrt(max(m2 - m1 * m1, 0)) * 1.25;
        hc = clamp(hc, m1 - sg, m1 + sg);
        float2 o = frac(rp) - 0.5;
        float close = exp(-2.29 * dot(o, o) * scale * scale);
        outc = lerp(hc, c, max(0.08 * close, 0.02) + 0.1 * saturate(length(mv * size) / 40.0));
    }
    outc = fromYcc(outc);
    outc = max(outc, 0);
    outc /= max(1 - lum(outc), 1e-3);
    heapUav[k1.x][px] = float4(sanitize(outc), 1);
}

// How far each pixel of the rasterizer's scene moved, from its depth: the camera moved the map,
// which stands still, and what moves by itself moved besides. k0: depth, out.
[numthreads(8, 8, 1)]
void cs_motion(uint2 px : SV_DispatchThreadID) {
    if (any(px >= size)) return;
    float d = at(k0.x, px).r;
    float2 nd = (float2(px) + 0.5 - jitter) / size * float2(2, -2) + float2(-1, 1);
    float3 v = rayFwd.xyz + rayRight.xyz * nd.x + rayUp.xyz * nd.y;
    float4 p = d > 0 ? float4(placeBefore(v * viewZ(d)), 1) : float4(v, 0);
    float4 c1 = mul(prevVP, p);
    float2 was = c1.w > 0 ? (c1.xy / c1.w * float2(0.5, -0.5) + 0.5) * size : float2(px) + 0.5 - jitter;
    heapUav[k0.y][px] = float4(was - (float2(px) + 0.5 - jitter), 0, 0);
}

// A copy into another format. k0: in, out.
[numthreads(8, 8, 1)]
void cs_copy(uint2 px : SV_DispatchThreadID) {
    if (any(px >= k1.xy)) return;
    heapUav[k0.y][px] = at(k0.x, px);
}
