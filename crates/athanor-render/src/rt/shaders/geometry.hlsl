// Geometry made for the ray tracer on the GPU: grass blades as instances, and tree cards
// turned to the camera.
#include "scene.hlsl"

RWByteAddressBuffer made : register(u0, space2);

// A batch's blades as instance descriptions, placed as `vs_grass` places them.
// k0: the instances' view, first blade, blades, where the first description goes. k1: the
// material, the mask, the mesh structure's address. k2: the batch's corner from the camera, its
// reach. k3: its size, its own reach. k4: the scale range.
[numthreads(64, 1, 1)]
void cs_grass(uint id : SV_DispatchThreadID) {
    if (id >= k0.z) return;
    float4 a = asfloat(k2), b = asfloat(k3), sr = asfloat(k4);
    uint4 g = heapBuf[k0.x].Load4((k0.y + id) * 16);
    float3 q = float3(g.x & 0xFFFF, g.x >> 16, g.y & 0xFFFF) / 65535.0;
    float3 bp = a.xyz + b.xyz * q;
    float2 nxy = float2((g.y >> 16) & 255, g.y >> 24) * (2.0 / 255.0) - 1.0;
    float3 up = normalize(float3(nxy, sqrt(saturate(1.0 - dot(nxy, nxy)))));
    float s = lerp(sr.x, sr.y, (g.z >> 24) / 255.0) + sr.z * sr.y;
    float d = length(bp);
    s = max(s, 0.0) * saturate((a.w - d) / max(a.w * 0.2, 1.0));
    float keep = saturate(b.w * b.w / max(d * d, 1e-4));
    if (keep < 1.0) {
        uint h = (g.x * 0x9E3779B1u) ^ (g.y * 0x85EBCA77u);
        h ^= h >> 15;
        h *= 0x2C1B3C6Du;
        h ^= h >> 12;
        s = (h & 0xFFFF) / 65535.0 < keep ? s * min(rsqrt(max(keep, 1e-3)), 2.5) : 0.0;
    }
    float sn, cs;
    sincos(((g.w >> 8) & 7) * 0.78539816, sn, cs);
    float3 ax = float3(-up.y, up.x, 0);
    float k = 1.0 / (1.0 + up.z);
    float3 e[3] = { float3(cs, sn, 0), float3(-sn, cs, 0), float3(0, 0, 1) };
    [unroll] for (int i = 0; i < 3; i++)
        e[i] = (e[i] * up.z + cross(ax, e[i]) + ax * dot(ax, e[i]) * k) * s;
    uint o = (k0.w + id) * 64;
    made.Store4(o, asuint(float4(e[0].x, e[1].x, e[2].x, bp.x)));
    made.Store4(o + 16, asuint(float4(e[0].y, e[1].y, e[2].y, bp.y)));
    made.Store4(o + 32, asuint(float4(e[0].z, e[1].z, e[2].z, bp.z)));
    bool gone = s < 1e-4;
    made.Store4(o + 48, uint4(k1.x | k1.y << 24, 0, gone ? 0 : k1.z, gone ? 0 : k1.w));
}

// A mesh's positions with its tree cards spread to face the camera, turned as the entity is but
// left at its origin. k0: the vertices' view, vertices, where they start. k1 to k3: the
// entity's rows, from the camera.
[numthreads(64, 1, 1)]
void cs_cards(uint id : SV_DispatchThreadID) {
    if (id >= k0.y) return;
    uint o = k0.z + id * 40;
    ByteAddressBuffer b = heapBuf[k0.x];
    float3 p = asfloat(b.Load3(o));
    float2 c = halves(b.Load(o + 36));
    float4 r0 = asfloat(k1), r1 = asfloat(k2), r2 = asfloat(k3);
    float3 w = float3(dot(r0.xyz, p), dot(r1.xyz, p), dot(r2.xyz, p));
    float3 dir = w + float3(r0.w, r1.w, r2.w);
    float3 side = safeNorm(cross(dir, float3(0, 0, 1)), float3(1, 0, 0));
    w += side * c.x + float3(0, 0, c.y);
    made.Store3(id * 12, asuint(w));
}
