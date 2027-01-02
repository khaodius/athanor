// Direct light at a surface, and paths of bounced light.
#include "scene.hlsl"

// The lamps reaching a part of the map, from grids nested around the camera, the finest that
// holds the point: where their numbers begin, and how many there are. `lamps.rs` lays them out.
uint2 lampsNear(float3 wp) {
    static const int3 GRID = int3(32, 32, 16);
    uint levels = lightData.Load(4);
    float size = 8.0;
    for (uint k = 0; k < levels; k++) {
        int3 c = int3(floor(wp / size)) - int3(floor(cam.xyz / size)) + GRID / 2;
        if (all(c >= 0) && all(c < GRID))
            return lightData.Load2(16 + (((k * GRID.z + c.z) * GRID.y + c.y) * GRID.x + c.x) * 8);
        size *= 2;
    }
    return 0;
}

Light lamp(uint k) {
    uint o = lightData.Load(0) + k * 80;
    uint4 a = lightData.Load4(o), b = lightData.Load4(o + 16), c = lightData.Load4(o + 32);
    uint4 d = lightData.Load4(o + 48);
    Light l;
    l.pos = asfloat(a.xyz) - cam.xyz; l.falloff = asfloat(a.w);
    l.col = asfloat(b.xyz); l.falloffExp = asfloat(b.w);
    l.dir = asfloat(c.xyz); l.kind = c.w;
    l.coneInner = asfloat(d.x); l.coneOuter = asfloat(d.y);
    l.extent = asfloat(d.z); l.flags = d.w;
    l.plane = asfloat(lightData.Load4(o + 64));
    return l;
}

// What a lamp sends to a point unshadowed, by the game's falloff: its colour times its
// attenuation, and the way to it. The rasterizer's `oneLight` without the surface.
float3 lampAt(Light l, float3 p, bool inside, out float3 ld, out float dist) {
    ld = 0; dist = 0;
    if ((l.flags & 1) && !inside) return 0;
    if ((l.flags & 2) && inside) return 0;
    float3 sr = l.pos - p;
    if ((l.flags & 8) && dot(sr, l.plane.xyz) - l.plane.w > 0) return 0;
    if (l.kind == 4) {
        float3 e = l.dir * (l.extent * 0.5);
        float t = saturate(dot(-sr + e, 2 * e) / max(dot(2 * e, 2 * e), 1e-4));
        sr = (l.pos - e + 2 * e * t) - p;
    }
    dist = length(sr);
    if (dist >= l.falloff || dist <= 1e-4) return 0;
    ld = sr / dist;
    float q = dist / l.falloff;
    float amt = saturate((1 - q) / (1 + q * q * l.falloffExp));
    if (l.kind == 2) {
        float ang = acos(clamp(-dot(ld, l.dir), -1, 1));
        if (ang > l.coneOuter) return 0;
        amt *= saturate(1 - (ang - l.coneInner) / max(l.coneOuter - l.coneInner, 1e-4));
    }
    return l.col * (amt * lampK);
}

void basis(float3 n, out float3 t, out float3 b) {
    float s = n.z >= 0 ? 1 : -1;
    float a = -1 / (s + n.z), c = n.x * n.y * a;
    t = float3(1 + s * n.x * n.x * a, s * c, -s * n.x);
    b = float3(c, s + n.y * n.y * a, -n.y);
}
float3 cosineDir(float3 n, float2 u) {
    float3 t, b;
    basis(n, t, b);
    float r = sqrt(u.x), ph = 2 * PI * u.y;
    return normalize(t * (r * cos(ph)) + b * (r * sin(ph)) + n * sqrt(max(1 - u.x, 0)));
}
// A direction within `r` radians of `d`, evenly over the disc.
float3 withinCone(float3 d, float r, float2 u) {
    float3 t, b;
    basis(d, t, b);
    float q = sqrt(u.x) * r, ph = 2 * PI * u.y;
    return normalize(d + t * (q * cos(ph)) + b * (q * sin(ph)));
}

float schlick(float c) { float k = saturate(1 - c); float k2 = k * k; return k2 * k2 * k; }
float smithG1(float c, float a2) { return 2 * c / max(c + sqrt(a2 + (1 - a2) * c * c), 1e-6); }

// A light's highlight. Light is carried without a division by pi, as the game does, so the
// microfacet lobe is multiplied by it.
float highlight(float3 n, float3 v, float3 l, float f0, float rough, float widen) {
    float nl = saturate(dot(n, l)), nv = max(dot(n, v), 1e-3);
    if (nl <= 0) return 0;
    float3 h = normalize(v + l);
    float a = max(rough * rough + widen * 0.5, 0.003), a2 = a * a;
    float nh = saturate(dot(n, h));
    float den = nh * nh * (a2 - 1) + 1;
    float D = a2 / max(PI * den * den, 1e-9);
    float V = 0.25 * smithG1(nl, a2) * smithG1(nv, a2) / (nl * nv);
    float F = f0 + (1 - f0) * schlick(dot(v, h));
    return min(D * V * F * nl * PI, 64.0);
}

// The sun (or moon) and one lamp, each with a shadow ray. The lamp is picked by how much it
// would light the surface, out of a few tried at random from those reaching this part of the map.
void direct(Surf s, float3 v, bool glossy, inout uint rng, out float3 diff, out float3 spec) {
    diff = 0; spec = 0;
    bool thin = (s.flags & (F_GRASS | F_CARDS)) != 0;
    float3 l = sunRadius > 0 ? withinCone(lightDir.xyz, sunRadius, rnd2(rng)) : lightDir.xyz;
    float nl = saturate(dot(s.n, l));
    if (nl > 0 && lightDir.z > -0.02 && lum(lightCol.rgb) > 0) {
        float3 side = dot(s.ng, l) >= 0 ? s.ng : -s.ng;
        // A surface facing away under a normal that faces the light: only thin things let it by.
        if (thin || (s.flags & F_TESTED) || dot(s.ng, l) > -0.15) {
            if (visible(leave(s.p, side), l, shadowRange)) {
                diff += lightCol.rgb * nl;
                if (glossy) spec += lightCol.rgb * highlight(s.n, v, l, s.f0, s.rough, sunRadius);
            }
        }
    }
    // A lightning flash, from where it strikes; the clouds it lights are part of the sky.
    if (stormFlash.x > 0) {
        float bl = saturate(dot(s.n, boltDir.xyz));
        float3 side = dot(s.ng, boltDir.xyz) >= 0 ? s.ng : -s.ng;
        if (bl > 0 && visible(leave(s.p, side), boltDir.xyz, shadowRange)) {
            diff += stormFlash.rgb * bl;
            if (glossy) spec += stormFlash.rgb * highlight(s.n, v, boltDir.xyz, s.f0, s.rough, 0.02);
        }
    }
    if (opts.z < 0.5) return;
    float3 wp = s.p + cam.xyz;
    uint2 near = lampsNear(wp);
    uint n = near.y;
    if (n == 0) return;
    uint tries = min(lightTries, n);
    // Every lamp in turn when there are few, from a random start; otherwise random picks.
    uint start = min(uint(rnd(rng) * n), n - 1);
    float total = 0, picked = 0;
    float3 pLight = 0, pDir = 0;
    float pDist = 0, pRadius = 0;
    for (uint i = 0; i < tries; i++) {
        uint k = tries == n ? (start + i) % n : min(uint(rnd(rng) * n), n - 1);
        Light lp = lamp(lightData.Load(near.x + k * 4));
        float3 ld; float dist;
        float3 c = lampAt(lp, s.p, s.inside, ld, dist);
        float want = lum(c) * (saturate(dot(s.n, ld)) + 0.02);
        if (dot(s.n, ld) <= 0) want = 0;
        total += want;
        if (want > 0 && rnd(rng) * total <= want) {
            picked = want; pLight = c; pDir = ld; pDist = dist;
            pRadius = lampRadius;
        }
    }
    if (picked <= 0) return;
    float weight = total / picked * ((float)n / tries);
    float3 ld = pRadius > 0 ? withinCone(pDir, min(pRadius / pDist, 0.5), rnd2(rng)) : pDir;
    float3 side = dot(s.ng, ld) >= 0 ? s.ng : -s.ng;
    // Stopped short of the lamp, whose own fitting stands around it.
    float reach = pDist - max(lampRadius, 0.15) - 0.05;
    if (reach > 0 && !visible(leave(s.p, side), ld, reach)) return;
    diff += pLight * (saturate(dot(s.n, pDir)) * weight);
    if (glossy) spec += pLight * (highlight(s.n, v, pDir, s.f0, s.rough, pRadius / pDist) * weight);
}

// The game's own ambient light on a surface, which stands in for the light of all the bounces
// after the last one traced.
float3 gameAmbient(Surf s) {
    float3 c = s.inside ? lightAmb.rgb * saturate(s.ao.x) : lightAmb.rgb;
    c += ambientLight(1.0, s.n.z, natUp, natDown, s.ao.x);
    c += s.inside ? ambientLight(1.0, s.n.z, intUp, intDown, saturate(s.ao.y))
                  : ambientLight(1.0, s.n.z, artUp, artDown, saturate(s.ao.y));
    return c + stormFlash.rgb * (0.4 * s.ao.x);
}

float3 held(float3 c) {
    c = sanitize(c);
    float m = max(c.r, max(c.g, c.b));
    return m > clampMax ? c * (clampMax / m) : c;
}

// The light coming back along a ray, over as many bounces as asked, and how far its first
// hit was.
float3 path(float3 o, float3 d, float width, uint most, float tmax, inout uint rng, out float first) {
    float3 thr = 1, got = 0;
    first = tmax;
    for (uint b = 0; b < most; b++) {
        Hit h;
        if (!trace(o, d, b == 0 ? tmax : giRange, M_SOLID, h)) {
            if (rtFlags & R_SKY) got += thr * skyColour(d) * skyK;
            break;
        }
        if (b == 0) first = h.t;
        width += h.t * cone;
        Surf s = surface(h, o, d, false, width);
        weather(s, width, false);
        got += thr * s.emissive * emissiveK;
        float3 dl, sl;
        direct(s, -d, false, rng, dl, sl);
        got += thr * s.albedo * dl;
        if (b + 1 == most) {
            got += thr * s.albedo * gameAmbient(s) * ambientK;
            break;
        }
        thr *= s.albedo;
        if (b >= 1) {
            float keep = clamp(max(thr.r, max(thr.g, thr.b)), 0.05, 1.0);
            if (rnd(rng) > keep) break;
            thr /= keep;
        }
        o = leave(s.p, s.ng);
        d = cosineDir(s.n, rnd2(rng));
        if (dot(d, s.ng) <= 0) d = reflect(d, s.ng);
        // A diffuse bounce spreads: what it sees is read far coarser.
        width = max(width, 0.05) + h.t * 0.05;
    }
    return got;
}
