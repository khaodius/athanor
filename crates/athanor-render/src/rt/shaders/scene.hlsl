// What every ray tracing shader shares: the bindings, the materials, and reading a hit's
// triangle back into a surface. Positions are relative to the camera, which keeps the map's
// far corners as precise as its middle; `cam.xyz` is added where a shader needs the world's.
#include "../../shaders/frame.hlsl"
#include "../../shaders/storm.hlsl"

// One part of a drawn mesh, resolved for this frame: the words of the rasterizer's draw
// constants plus where its triangles are.
struct Mat {
    // The mesh buffer's view, the part's first index and first vertex in bytes, F_ flags.
    uint vb, ib, vbOff, flags;
    // Diffuse, normal and specular maps, and a grass batch's instances, by heap index.
    uint tex, nrm, spc, grass;
    float bump, specI;
    uint tintPal, tintMode;
    // Specular channel mask; the instance the batch's first blade is, less its place in it.
    float3 specMask;
    uint grassFirst;
    uint4 terL, terN, terM;
    uint4 extra;
    float4 detail;
};
static const uint F_EMISSIVE = 1, F_NORMAL = 2, F_SPEC = 4, F_BLEND = 8, F_TESTED = 16;
static const uint F_WATER = 32, F_GRASS = 64, F_TERRAIN = 128, F_UV_ANIM = 256, F_CARDS = 512;
static const uint F_WATER_QUADS = 1024;

// An instance's highlight, tint palette row and whether it is inside an interior.
struct InstRec { float hl; uint tint; uint inside; uint pad; };

// Instance masks.
static const uint M_SOLID = 1, M_BLEND = 2, M_WATER = 4, M_GRASS = 8;

cbuffer Words : register(b0) { uint4 k0, k1, k2, k3, k4, k5, k6, k7; };

cbuffer Rt : register(b2) {
    // Camera-relative position to clip, now and last frame, neither jittered.
    row_major float4x4 relVP;
    row_major float4x4 prevVP;
    uint2 size;
    float2 jitter;
    uint2 outSize;
    float mipBias;
    uint frame;
    uint samples, bounces, lightTries, rtFlags;
    // The sun's angular radius, then strengths: sky, bounced light, lamps.
    float sunRadius, skyK, giK, lampK;
    float emissiveK, roughCut, reflectK, clampMax;
    float ambientK, giRange, nearZ, farZ;
    float lampRadius, cone, histLen, shadowRange;
    uint3 waterTex; uint blades;
    uint uColour, uDepth, uMotion, uNormal;
    uint uAlbedo, uSpecAlbedo, uSpecHit, uDiffuse;
    uint uSpecular, uOverlay;
    // Where in `lightData` what moves by itself is, and how many.
    uint moversAt, movers;
};
static const uint R_COMPOSED = 1, R_SKY = 2, R_REFLECT = 4, R_GRASS_SHADOWS = 8;
static const uint R_TRANSPARENT_REFLECT = 16, R_NOISE_STILL = 32;

Texture2D heapTex[] : register(t0, space1);
ByteAddressBuffer heapBuf[] : register(t0, space3);
RWTexture2D<float4> heapUav[] : register(u0, space1);
ByteAddressBuffer lightData : register(t0, space2);
StructuredBuffer<InstRec> insts : register(t1, space2);
StructuredBuffer<Mat> mats : register(t2, space2);
RaytracingAccelerationStructure scene : register(t3, space2);
SamplerState smp : register(s0);
SamplerState clampLin : register(s1);
// Wrapping and trilinear, for textures read at a mip the ray cone picks.
SamplerState tri : register(s2);

// Where a point was the frame before, both from the camera as it is now: what stands still
// stayed, and what moves by itself carried along the points inside its box.
float3 placeBefore(float3 p) {
    for (uint i = 0; i < movers; i++) {
        uint o = moversAt + i * 96;
        float4 q = float4(p, 1);
        float3 b = float3(dot(asfloat(lightData.Load4(o)), q), dot(asfloat(lightData.Load4(o + 16)), q),
            dot(asfloat(lightData.Load4(o + 32)), q));
        if (all(abs(b) <= 1))
            return float3(dot(asfloat(lightData.Load4(o + 48)), q), dot(asfloat(lightData.Load4(o + 64)), q),
                dot(asfloat(lightData.Load4(o + 80)), q));
    }
    return p;
}

static const float PI = 3.14159265;
static const uint NO_TEX = 0xFFFFFFFF;

float lum(float3 c) { return dot(c, float3(0.299, 0.587, 0.114)); }

// Random numbers: a PCG stream a pixel and frame.
uint pcg(inout uint s) {
    s = s * 747796405u + 2891336453u;
    uint w = ((s >> ((s >> 28) + 4)) ^ s) * 277803737u;
    return (w >> 22) ^ w;
}
float rnd(inout uint s) { return (pcg(s) >> 8) * (1.0 / 16777216.0); }
float2 rnd2(inout uint s) { float a = rnd(s); return float2(a, rnd(s)); }

float4 snorm4(uint x) {
    int4 v = int4(x << 24, x << 16, x << 8, x) >> 24;
    return max(v / 127.0, -1.0);
}
float4 unorm4(uint x) { return float4(x & 255, (x >> 8) & 255, (x >> 16) & 255, x >> 24) / 255.0; }
float2 halves(uint x) { return float2(f16tof32(x), f16tof32(x >> 16)); }

struct Hit {
    float t;
    uint inst, mat, prim;
    float2 bc;
    float3x4 o2w;
};

uint3 indices(Mat m, uint prim) {
    ByteAddressBuffer b = heapBuf[NonUniformResourceIndex(m.vb)];
    uint o = m.ib + prim * 6;
    uint2 w = b.Load2(o & ~3u);
    return (o & 2) ? uint3(w.x >> 16, w.y & 0xFFFF, w.y >> 16)
                   : uint3(w.x & 0xFFFF, w.x >> 16, w.y & 0xFFFF);
}

float2 animated(Mat m, float2 uv) {
    if (!(m.flags & F_UV_ANIM)) return uv;
    return float2(dot(asfloat(m.terL.xyz), float3(uv, 1)), dot(asfloat(m.terN.xyz), float3(uv, 1)));
}

// Whether a tested triangle is there at a candidate hit: the rasterizer's alpha test, at a
// mip the distance picks.
bool alphaPasses(Mat m, uint prim, float2 bc, float t) {
    if (!(m.flags & F_TESTED)) return true;
    uint3 ix = indices(m, prim) * 40 + m.vbOff;
    ByteAddressBuffer b = heapBuf[NonUniformResourceIndex(m.vb)];
    float2 a0 = asfloat(b.Load2(ix.x + 20)), a1 = asfloat(b.Load2(ix.y + 20));
    float2 a2 = asfloat(b.Load2(ix.z + 20));
    float2 uv = animated(m, a0 + (a1 - a0) * bc.x + (a2 - a0) * bc.y);
    Texture2D tx = heapTex[NonUniformResourceIndex(m.tex)];
    uint w, h;
    tx.GetDimensions(w, h);
    float lod = max(log2(max(t * cone * w, 1.0)) - 1.0, 0.0);
    float a = tx.SampleLevel(tri, uv, lod).a;
    if (m.extra.z & 1) {
        float2 b0 = halves(b.Load(ix.x + 36)), b1 = halves(b.Load(ix.y + 36));
        float2 b2 = halves(b.Load(ix.z + 36));
        float a2nd = heapTex[NonUniformResourceIndex(m.extra.x)]
            .SampleLevel(tri, b0 + (b1 - b0) * bc.x + (b2 - b0) * bc.y, lod).a;
        a = a2nd * a2nd + (1 - a2nd) * a;
    }
    return a >= 0.33;
}

// The nearest solid surface along a ray.
bool trace(float3 o, float3 d, float tmax, uint mask, out Hit h) {
    RayDesc r;
    r.Origin = o; r.Direction = d; r.TMin = 0; r.TMax = tmax;
    RayQuery<RAY_FLAG_NONE> q;
    q.TraceRayInline(scene, RAY_FLAG_NONE, mask, r);
    while (q.Proceed()) {
        if (q.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE
            && alphaPasses(mats[q.CandidateInstanceID() + q.CandidateGeometryIndex()],
                q.CandidatePrimitiveIndex(), q.CandidateTriangleBarycentrics(),
                q.CandidateTriangleRayT()))
            q.CommitNonOpaqueTriangleHit();
    }
    h = (Hit)0;
    if (q.CommittedStatus() != COMMITTED_TRIANGLE_HIT) return false;
    h.t = q.CommittedRayT();
    h.inst = q.CommittedInstanceIndex();
    h.mat = q.CommittedInstanceID() + q.CommittedGeometryIndex();
    h.prim = q.CommittedPrimitiveIndex();
    h.bc = q.CommittedTriangleBarycentrics();
    h.o2w = q.CommittedObjectToWorld3x4();
    return true;
}

// Whether nothing of a kind stands in a ray's way.
bool unhindered(float3 o, float3 d, float tmax, uint mask) {
    RayDesc r;
    r.Origin = o; r.Direction = d; r.TMin = 0; r.TMax = tmax;
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> q;
    q.TraceRayInline(scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, mask, r);
    while (q.Proceed()) {
        if (q.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE
            && alphaPasses(mats[q.CandidateInstanceID() + q.CandidateGeometryIndex()],
                q.CandidatePrimitiveIndex(), q.CandidateTriangleBarycentrics(),
                q.CandidateTriangleRayT()))
            q.CommitNonOpaqueTriangleHit();
    }
    return q.CommittedStatus() == COMMITTED_NOTHING;
}
// Whether nothing solid stands between a point and a light.
bool visible(float3 o, float3 d, float tmax) {
    return unhindered(o, d, tmax, (rtFlags & R_GRASS_SHADOWS) ? (M_SOLID | M_GRASS) : M_SOLID);
}

// A ray origin clear of the surface it leaves, however far from the camera (Wächter and
// Binder's integer offset).
float3 leave(float3 p, float3 ng) {
    int3 oi = int3(256.0 * ng);
    float3 pi = asfloat(asint(p) + select(p < 0, -oi, oi));
    float3 q = select(abs(p) < (1.0 / 32.0), p + ng * (1.0 / 65536.0), pi);
    // And a hair more, for vertices snapped by the meshes' own transforms.
    return q + ng * 0.0015;
}

// How textures are read at a hit: by the pixel's footprint for what the camera sees, by the
// ray cone's width after that.
struct Foot {
    bool grad;
    float2 dx, dy, dx1, dy1;
    float lod;
};
float4 tap(uint k, float2 uv, Foot f, bool second) {
    Texture2D tx = heapTex[NonUniformResourceIndex(k)];
    if (f.grad) return tx.SampleGrad(smp, uv, second ? f.dx1 : f.dx, second ? f.dy1 : f.dy);
    uint w, h;
    tx.GetDimensions(w, h);
    return tx.SampleLevel(tri, uv, f.lod + 0.5 * log2(max((float)w * h, 1.0)));
}
float4 layer(uint k, float2 uv, Foot f, float4 missing) {
    return k == NO_TEX ? missing : tap(k, uv, f, false);
}

struct Surf {
    // Position from the camera, the triangle's normal towards the ray, the shading normal.
    float3 p, ng, n;
    float3 albedo;
    float alpha;
    float3 emissive;
    float f0, rough;
    // Vertex colours' red and green: how much sky and lamp light the map says reaches here.
    float2 ao;
    uint flags, decal;
    bool inside;
    float hl;
    // The first vertex colour's red, for water; and its flow or coordinates.
    float4 c;
    float2 uv;
    float maskAlpha;
};

Surf surface(Hit h, float3 o, float3 d, bool primary, float width) {
    Mat m = mats[h.mat];
    ByteAddressBuffer b = heapBuf[NonUniformResourceIndex(m.vb)];
    // Water keeps its own maps there.
    uint4 extra = (m.flags & F_WATER) ? 0 : m.extra;
    Surf s = (Surf)0;
    s.p = o + d * h.t;
    s.flags = m.flags;
    s.alpha = 1;
    s.rough = 1;
    s.ao = 1;
    InstRec ir = (InstRec)0;
    if (!(m.flags & (F_GRASS | F_WATER_QUADS))) ir = insts[h.inst];
    s.hl = ir.hl;
    s.inside = ir.inside != 0;
    float2 bc = h.bc;
    if (m.flags & F_WATER_QUADS) {
        uint at = h.prim * 48;
        float a0 = unorm4(b.Load(at + 12)).r, a1 = unorm4(b.Load(at + 28)).r;
        float a2 = unorm4(b.Load(at + 44)).r;
        s.ng = float3(0, 0, d.z > 0 ? -1 : 1);
        s.n = float3(0, 0, 1);
        s.c = a0 + (a1 - a0) * bc.x + (a2 - a0) * bc.y;
        return s;
    }
    uint3 ix = indices(m, h.prim) * 40 + m.vbOff;
    uint4 v0 = b.Load4(ix.x), v1 = b.Load4(ix.y), v2 = b.Load4(ix.z);
    uint4 u0 = b.Load4(ix.x + 16), u1 = b.Load4(ix.y + 16), u2 = b.Load4(ix.z + 16);
    uint2 w0 = b.Load2(ix.x + 32), w1 = b.Load2(ix.y + 32), w2 = b.Load2(ix.z + 32);
    float3x3 rot = (float3x3)h.o2w;
    float3 p0 = asfloat(v0.xyz);
    float3 e1 = mul(rot, asfloat(v1.xyz) - p0), e2 = mul(rot, asfloat(v2.xyz) - p0);
    float2 t0 = asfloat(u0.yz), t1 = asfloat(u1.yz) - t0, t2 = asfloat(u2.yz) - t0;
    float2 r0 = halves(w0.y), r1 = halves(w1.y) - r0, r2 = halves(w2.y) - r0;
    if (m.flags & F_UV_ANIM) {
        float2x2 a = float2x2(asfloat(m.terL.xy), asfloat(m.terN.xy));
        t0 = animated(m, t0); t1 = mul(a, t1); t2 = mul(a, t2);
    }
    float2 uv = t0 + t1 * bc.x + t2 * bc.y, uv1 = r0 + r1 * bc.x + r2 * bc.y;
    float4 c = unorm4(u0.x) * (1 - bc.x - bc.y) + unorm4(u1.x) * bc.x + unorm4(u2.x) * bc.y;
    float4 c1 = unorm4(w0.x) * (1 - bc.x - bc.y) + unorm4(w1.x) * bc.x + unorm4(w2.x) * bc.y;
    float3 nl = snorm4(v0.w).xyz * (1 - bc.x - bc.y) + snorm4(v1.w).xyz * bc.x + snorm4(v2.w).xyz * bc.y;
    float4 tl = snorm4(u0.w) * (1 - bc.x - bc.y) + snorm4(u1.w) * bc.x + snorm4(u2.w) * bc.y;
    float3 cr = cross(e1, e2);
    float3 n = safeNorm(mul(rot, nl), float3(0, 0, 1));
    float3 tg = safeNorm(mul(rot, tl.xyz), float3(1, 0, 0));
    if (m.flags & F_CARDS) {
        // Tree cards face the camera from wherever they are seen.
        n = -normalize(s.p);
        tg = safeNorm(cross(-n, float3(0, 0, 1)), float3(1, 0, 0));
        e1 = tg * r1.x + float3(0, 0, r1.y);
        e2 = tg * r2.x + float3(0, 0, r2.y);
        cr = cross(e1, e2);
    }
    float area2 = length(cr);
    float3 ng = area2 > 1e-12 ? cr / area2 : n;
    // The vertex normals say which side is the front.
    bool grass = (m.flags & F_GRASS) != 0;
    if (dot(ng, n) < 0) ng = -ng;
    bool front = dot(ng, d) < 0;
    s.ng = front ? ng : -ng;
    if (!front && !grass) n = -n;

    Foot f = (Foot)0;
    if (primary && !(m.flags & F_CARDS) && area2 > 1e-12) {
        // Where the neighbouring pixels' rays meet the triangle's plane, in its coordinates.
        f.grad = true;
        float pn = dot(s.p, cr), i2 = 1.0 / (area2 * area2);
        float bias = exp2(mipBias);
        float3 dv = d / dot(d, rayFwd.xyz);
        [unroll] for (int k = 0; k < 2; k++) {
            float3 dd = dv + (k == 0 ? rayRight.xyz * (2.0 / size.x) : rayUp.xyz * (2.0 / size.y));
            float dn = dot(dd, cr);
            float3 dp = abs(dn) > 1e-12 ? dd * (pn / dn) - s.p : 0;
            // At a grazing angle the plane runs away: held to a footprint's length.
            float l = length(dp), most = h.t * cone * 64.0;
            if (l > most) dp *= most / l;
            float ga = dot(cross(dp, e2), cr) * i2 * bias, gb = dot(cross(e1, dp), cr) * i2 * bias;
            float2 g = t1 * ga + t2 * gb, g1 = r1 * ga + r2 * gb;
            if (k == 0) { f.dx = g; f.dx1 = g1; } else { f.dy = g; f.dy1 = g1; }
        }
    } else {
        float ua = abs(t1.x * t2.y - t1.y * t2.x);
        f.lod = 0.5 * log2(max(ua, 1e-12) / max(area2, 1e-12))
            + log2(max(width, 1e-6) / max(abs(dot(ng, d)), 0.15)) + (primary ? mipBias : 0);
    }

    float4 a;
    float2 nv = 0.5;
    bool terrain = (m.flags & F_TERRAIN) != 0;
    if (terrain) {
        float4 grey = float4(0.5, 0.5, 0.5, 1);
        float4 mk = m.terM.x != NO_TEX ? tap(m.terM.x, uv1, f, true) : c1;
        float4 v = c1;
        if (m.terM.y == 2) v = lerp(mk, v, c.a);
        else if (m.terM.y == 3) v = mk;
        a = lerp(lerp(layer(m.terL.x, uv, f, grey), layer(m.terL.y, uv, f, grey), v.b),
                 lerp(layer(m.terL.z, uv, f, grey), layer(m.terL.w, uv, f, grey), v.b), v.g);
        if (m.terM.z != 0)
            nv = lerp(lerp(layer(m.terN.x, uv, f, grey).xy, layer(m.terN.y, uv, f, grey).xy, v.b),
                      lerp(layer(m.terN.z, uv, f, grey).xy, layer(m.terN.w, uv, f, grey).xy, v.b), v.g);
    } else {
        a = tap(m.tex, uv, f, false);
        if (extra.z & 1) {
            float4 c2 = tap(extra.x, uv1, f, true);
            a = c2.a * c2 + (1 - c2.a) * a;
        }
    }
    s.decal = extra.w;
    if (m.flags & F_BLEND) {
        if (extra.w == 2) {
            float4 q = m.detail * a;
            a = float4(0, 0, 0, saturate(q.r + q.g + q.b + q.a));
        }
        a.a *= c.a;
    }
    float3 diff = saturate(a.rgb);
    if (grass) {
        uint4 g = heapBuf[NonUniformResourceIndex(m.grass)].Load4((h.inst - m.grassFirst) * 16);
        uint aoB = g.w & 255;
        float ao = (aoB == 0 ? 1.0 : aoB / 255.0)
            * lerp(0.45, 1.0, saturate((p0.z + (asfloat(v1.z) - p0.z) * bc.x + (asfloat(v2.z) - p0.z) * bc.y) * 2.5));
        diff *= float3(g.z & 255, (g.z >> 8) & 255, (g.z >> 16) & 255) / 255.0 * ao;
        float3 up = safeNorm(float3(h.o2w[0][2], h.o2w[1][2], h.o2w[2][2]), float3(0, 0, 1));
        n = normalize(lerp(dot(n, up) < 0 ? -n : n, up, 0.65));
    } else if (m.tintMode != 0) {
        Texture2D pal = heapTex[NonUniformResourceIndex(m.tintPal)];
        uint pw, ph;
        pal.GetDimensions(pw, ph);
        float tu = m.tintMode == 2 ? c1.b : c.b;
        diff *= pal.Load(int3(min(uint(tu * pw), pw - 1), min(ir.tint, ph - 1), 0)).rgb;
    }
    float4 sv = (m.flags & F_SPEC) ? tap(m.spc, uv, f, false) : 0.1;
    if ((m.flags & F_NORMAL) || (terrain && m.terM.z != 0)) {
        if (!terrain) {
            float4 bt = tap(m.nrm, uv, f, false);
            nv = bt.xy;
            s.maskAlpha = bt.a;
        }
        if (!terrain && (extra.z & 2)) {
            float2 du = uv * m.detail.zw;
            nv += (tap(extra.y, du, f, false).xy - 0.5 + tap(extra.y, du * 3.17, f, false).xy - 0.5)
                * m.detail.y * sv.w;
        }
        float2 nxy = nv * 2 - 1;
        float2 bxy = nxy * max(m.bump, 0.001);
        float3 t = front ? tg : -tg;
        float3 bi = cross(t, n) * tl.w;
        n = safeNorm(t * bxy.x + bi * bxy.y + n * sqrt(abs(1 - dot(nxy, nxy))), n);
    }
    // Bent back over the horizon, so a strong normal map never turns a surface black.
    float back = dot(n, d);
    if (back > -0.02) n = normalize(n - d * (back + 0.02));
    s.n = n;
    s.albedo = diff;
    s.alpha = a.a;
    // The game's specular: the map's red (squared) times the material's intensity is how much
    // is reflected, its green (squared) how tight. A Phong exponent of up to 1500 as the
    // microfacet roughness that spreads as wide.
    sv.xy *= sv.xy;
    float amount = saturate(sv.x * m.specI) * (grass ? 0.1 : 1.0);
    float gloss = (m.flags & F_SPEC) ? sv.y : 0.01;
    s.rough = clamp(pow(2.0 / (2.0 + 1500.0 * gloss), 0.25), 0.05, 1.0);
    s.f0 = (0.02 + 0.14 * amount) * reflectK;
    s.emissive = (m.flags & F_EMISSIVE) ? diff : 0;
    s.ao = c.rg;
    s.c = c;
    s.uv = uv;
    return s;
}

// What the weather makes of a surface, `pix` a pixel's width on it. A ray up the way the rain
// falls says whether any reaches it; what only a bounced ray sees is taken to lie open.
void weather(inout Surf s, float pix, bool primary) {
    if (storm.z + storm.w <= 0 || s.inside || (s.flags & (F_WATER | F_EMISSIVE))) return;
    float3 wp = s.p + cam.xyz;
    // The normal's side that faces up, for the thin things seen from below.
    Weathered w = weathered(wp, s.ng, s.n, 1.0);
    if (max(w.film, max(w.puddle, w.snow)) <= 0) return;
    if (primary && !unhindered(leave(s.p, s.ng), -rainDir.xyz, 200.0, M_SOLID)) return;
    bool soft = (s.flags & (F_GRASS | F_CARDS)) != 0;
    if (soft) { w.puddle = 0; w.film *= 0.5; w.snow *= 0.6; }
    s.albedo = weatheredColour(s.albedo, w);
    if (soft) return;
    s.n = weatheredNormal(s.n, s.ng, w, wp, pix);
    s.rough = lerp(lerp(s.rough, min(s.rough, 0.22), w.film), 0.05, w.puddle);
    s.f0 = lerp(s.f0, max(s.f0, 0.025 * reflectK), max(w.film, w.puddle));
    s.rough = lerp(s.rough, 0.9, w.snow);
    s.f0 = lerp(s.f0, 0.02 * reflectK, w.snow);
}
