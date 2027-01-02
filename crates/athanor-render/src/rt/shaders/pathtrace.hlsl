// The path tracer: what each pixel sees, traced, with the sun, the lamps and light bounced off
// the map around it.
#include "light.hlsl"

// Water, as `world_pass.rs` draws it, read without a pixel shader's derivatives.
float2 ripples(float2 wp, float2 flow, float3 rp, uint b1, uint b2, float width) {
    float4 fp = waterFlowParams();
    float2 f = flow * rp.x;
    float4 o = -f.xyxy * fp.xxyy + wp.xyxy;
    float m = min(length(f), 1.0);
    float2 ua = o.xy * rp.y * 2.3, ub = (o.zw * rp.y + 0.5) * 2.3;
    Texture2D x = heapTex[NonUniformResourceIndex(b1)], y = heapTex[NonUniformResourceIndex(b2)];
    uint w, h;
    x.GetDimensions(w, h);
    float lod = max(log2(max(width * rp.y * 2.3 * w, 1e-6)), 0.0);
    float4 a = float4(x.SampleLevel(tri, ua, lod).xy, x.SampleLevel(tri, ub, lod).xy);
    float4 b = float4(y.SampleLevel(tri, ua, lod).xy, y.SampleLevel(tri, ub, lod).xy);
    float4 r = ((b - 0.5) * m + a + 0.5) * 2.0 - 2.0;
    r *= fp.zzww;
    return (r.xy + r.zw) * rp.z;
}

// A layer the camera sees through: glass, water, foam, smoke stains hanging in the air.
struct Layer { float t; uint inst, mat, prim; float2 bc; float3x4 o2w; };

float envBrdf(float f0, float rough, float nv) {
    float4 r = rough * float4(-1, -0.0275, -0.572, 0.022) + float4(1, 0.0425, 1.04, -0.04);
    float a = min(r.x * r.x, exp2(-9.28 * nv)) * r.x + r.y;
    float2 ab = float2(-1.04, 1.04) * a + r.zw;
    return max(f0 * ab.x + ab.y, 0.0);
}

// A visible half vector of the GGX lobe (Dupuy and Benyoub's spherical caps).
float3 visibleHalf(float3 ve, float a, float2 u) {
    float3 vh = normalize(float3(a * ve.xy, ve.z));
    float ph = 2 * PI * u.x;
    float z = mad(1 - u.y, 1 + vh.z, -vh.z);
    float st = sqrt(saturate(1 - z * z));
    float3 h = float3(st * cos(ph), st * sin(ph), z) + vh;
    return normalize(float3(a * h.xy, max(h.z, 1e-6)));
}

float2 pixelOf(float4 c) { return (c.xy / c.w * float2(0.5, -0.5) + 0.5) * size; }

// How the haze takes a surface's colour: what is left of it, and what it adds.
void haze(float3 p, out float3 added, out float left) {
    float3 wp = p + cam.xyz;
    added = atmosphere(0, wp);
    left = saturate(atmosphere(1, wp).g - added.g);
}

[numthreads(8, 8, 1)]
void main(uint2 px : SV_DispatchThreadID) {
    if (any(px >= size)) return;
    uint rng = (px.x * 1973u + px.y * 9277u) ^ (frame * 26699u + 1u);
    rng = pcg(rng) ^ (px.y << 16 | px.x);
    pcg(rng);
    // The image is shifted by the jitter, so the ray goes that much the other way.
    float2 at = float2(px) + 0.5 - jitter;
    float2 nd = at / size * float2(2, -2) + float2(-1, 1);
    float3 view = rayFwd.xyz + rayRight.xyz * nd.x + rayUp.xyz * nd.y;
    float3 d = normalize(view);
    float t0 = nearZ * length(view);
    float3 o = d * t0;

    Hit h;
    bool found = trace(o, d, farZ * 4, M_SOLID | M_GRASS, h);
    float far = found ? h.t : farZ * 4;

    // Decals, glass and water up to the surface and a hair past it: decals lie on it, or a
    // little inside.
    static const uint LAYERS = 6;
    Layer layers[LAYERS];
    uint count = 0;
    {
        RayDesc r;
        r.Origin = o; r.Direction = d; r.TMin = 0;
        r.TMax = found ? far + 0.02 + far * 2e-4 : far;
        RayQuery<RAY_FLAG_FORCE_NON_OPAQUE> q;
        q.TraceRayInline(scene, RAY_FLAG_FORCE_NON_OPAQUE, M_BLEND | M_WATER, r);
        while (q.Proceed()) {
            if (q.CandidateType() != CANDIDATE_NON_OPAQUE_TRIANGLE) continue;
            Layer l;
            l.t = q.CandidateTriangleRayT();
            l.inst = q.CandidateInstanceIndex();
            l.mat = q.CandidateInstanceID() + q.CandidateGeometryIndex();
            l.prim = q.CandidatePrimitiveIndex();
            l.bc = q.CandidateTriangleBarycentrics();
            l.o2w = q.CandidateObjectToWorld3x4();
            // Kept farthest first; at one distance, in the map's order, as they are drawn over
            // each other. The nearest are dropped last: with too many, the farthest go.
            float tie = 1e-3 + l.t * 2e-5;
            uint k = 0;
            for (uint c = 0; c < count; c++) {
                bool under = layers[c].t > l.t + tie
                    || (abs(layers[c].t - l.t) <= tie && (layers[c].inst < l.inst
                        || (layers[c].inst == l.inst && layers[c].mat <= l.mat)));
                if (under) k = c + 1;
            }
            if (count == LAYERS) {
                if (k == 0) continue;
                for (uint c1 = 1; c1 < k; c1++) layers[c1 - 1] = layers[c1];
                layers[k - 1] = l;
            } else {
                for (uint c2 = count; c2 > k; c2--) layers[c2] = layers[c2 - 1];
                layers[k] = l;
                count++;
            }
        }
    }

    Surf s = (Surf)0;
    float width = t0 * cone;
    if (found) {
        s = surface(h, o, d, true, width + h.t * cone);
    } else {
        s.p = d * farZ;
        s.n = -d; s.ng = -d;
    }

    // The layers from the back: those lying on the surface change what it is made of; the rest
    // gather over it, `through` what still shows of what is behind them.
    float3 over = 0;
    float through = 1;
    bool fronted = false;
    Surf front = (Surf)0;
    float frontCover = 0;
    float3 baseOver = 0;
    float baseLeft = 1;
    if (found) haze(s.p, baseOver, baseLeft);
    for (uint i = 0; i < count; i++) {
        Layer l = layers[i];
        Hit lh;
        lh.t = l.t; lh.inst = l.inst; lh.mat = l.mat; lh.prim = l.prim; lh.bc = l.bc; lh.o2w = l.o2w;
        Surf c = surface(lh, o, d, true, width + l.t * cone);
        bool water = (c.flags & F_WATER) != 0;
        // Along the surface's normal, not the ray: at a grazing angle a decal a millimetre up
        // is far away along the ray.
        float gap = found ? abs(dot(s.p - c.p, s.ng)) : 1e9;
        if (found && !water && gap < 0.03 + l.t * 1e-4) {
            float a = saturate(c.alpha);
            if (c.decal == 5) {
                // Normal and specular only.
                float k = (c.flags & F_NORMAL) ? saturate(c.maskAlpha) * saturate(c.c.a) : a;
                if (c.flags & F_NORMAL) s.n = normalize(lerp(s.n, c.n, k));
                if (c.flags & F_SPEC) { s.f0 = lerp(s.f0, c.f0, k); s.rough = lerp(s.rough, c.rough, k); }
                continue;
            }
            s.albedo = lerp(s.albedo, c.albedo, a);
            s.emissive = lerp(s.emissive, 0, a) + c.emissive * a;
            if (c.decal != 2) {
                s.f0 = lerp(s.f0, c.f0, a);
                s.rough = lerp(s.rough, c.rough, a);
                if (c.flags & F_NORMAL) s.n = normalize(lerp(s.n, c.n, a));
            }
            continue;
        }
        if (c.decal == 5) continue;
        // Lit as the rasterizer lights blended surfaces, with a traced shadow and reflection.
        float3 body;
        float a, fres = 0;
        if (water) {
            Mat m = mats[l.mat];
            float w = (width + l.t * cone) / max(abs(dot(d, c.ng)), 0.1);
            float mode = m.detail.w;
            if (mode == 0) {
                float2 flow = float2(0.02, 0.03);
                if (!(c.flags & F_WATER_QUADS) && m.extra.w != NO_TEX)
                    flow = heapTex[NonUniformResourceIndex(m.extra.w)].SampleLevel(tri, c.uv, 0).xy * 2 - 1;
                float3 wp = c.p + cam.xyz;
                if (waterTex.x != NO_TEX && waterTex.y != NO_TEX) {
                    float2 sl = ripples(wp.xy, flow, m.detail.xyz, waterTex.x, waterTex.y, w)
                        * c.c.r * saturate(1.0 - l.t / 3000.0);
                    if (storm.x > 0 && unhindered(leave(c.p, c.ng), -rainDir.xyz, 200.0, M_SOLID))
                        sl += rainRings(wp.xy, w);
                    c.n = normalize(float3(sl + c.n.xy, max(c.n.z, 0.05)));
                }
                float3 fogc = float3(0.1, 0.18, 0.25);
                if (waterTex.z != NO_TEX) {
                    float2 tc = saturate((wp.xy + 4000.0) / float2(8500.0, 12000.0));
                    fogc = heapTex[waterTex.z].SampleLevel(clampLin, float2(tc.x, 1 - tc.y), 0).rgb;
                }
                c.albedo = fogc;
                a = (c.flags & F_WATER_QUADS) ? waterCover(l.t) : 0.9;
                if (dot(c.n, d) > 0) c.n = reflect(c.n, d);
                fres = 0.02 + 0.98 * schlick(saturate(-dot(d, c.n)));
                c.rough = 0.05;
                c.f0 = 0.02;
            } else {
                float2 uv = c.uv;
                if (mode == 1) uv.x += opts.y * 0.1 * m.detail.x;
                float4 fm = heapTex[NonUniformResourceIndex(m.tex)].SampleLevel(tri, uv, 0);
                c.albedo = fm.rgb;
                a = saturate(fm.a * (mode == 1 ? c.c.g : fm.r * c.c.r));
            }
        } else {
            a = saturate(c.alpha);
            // Glass, by the material's own shine.
            if (c.rough < roughCut)
                fres = (c.f0 + (1 - c.f0) * schlick(saturate(-dot(d, c.n)))) * saturate(1.2 - c.rough);
        }
        float3 dl, sl;
        direct(c, -d, true, rng, dl, sl);
        body = c.albedo * (dl + gameAmbient(c)) + c.emissive;
        float3 seen = 0;
        // The nearest one mirrors the map; those behind it, the sky's glow alone.
        if (fres > 0.01 && (rtFlags & R_TRANSPARENT_REFLECT)) {
            float3 rd = reflect(d, c.n);
            if (dot(rd, c.ng) < 0.01) rd = normalize(rd + c.ng * (0.02 - dot(rd, c.ng)));
            if (i + 1 == count) {
                float ft;
                seen = held(path(leave(c.p, c.ng), rd, width + l.t * cone, 1, farZ, rng, ft));
            } else if (rtFlags & R_SKY) seen = skyColour(rd) * skyK;
        } else fres = 0;
        float3 hz; float hl;
        haze(c.p, hz, hl);
        float3 col = lerp(body, seen, fres) + sl * (water ? 1 : a);
        float cover = 1 - (1 - a) * (1 - fres);
        // Colour already gathered shows through it.
        over = over * (1 - cover) + (col * hl + hz) * (water || fres > 0 ? cover : a);
        through *= 1 - cover;
        front = c; fronted = true; frontCover = cover;
    }
    if (found) weather(s, width + h.t * cone, true);

    float depth = 0;
    float3 diffuse = 0, specular = 0, albedo = 0, specAlb = 0;
    float specHit = 0, diffHit = 0;
    float3 gn = s.n;
    float grough = 1;
    if (!found) {
        float3 sky = (rtFlags & R_SKY) ? skyPicture(d) : 0;
        over += sky * through;
        through = 0;
        // The denoiser's guides for sky, as its guide asks for them.
        albedo = 0.5;
    } else {
        over += baseOver * through + s.emissive * (baseLeft * through);
        through *= baseLeft;
        albedo = s.albedo;
        grough = s.rough;
        float nv = saturate(-dot(d, s.n));
        float env = envBrdf(s.f0, s.rough, nv);
        specAlb = env;
        bool shine = (rtFlags & R_REFLECT) && s.rough <= roughCut && s.f0 > 0.001;
        // More of the samples to whichever lobe reflects more.
        float pSpec = shine ? clamp(env / max(env + lum(s.albedo), 1e-3), 0.15, 0.85) : 0;
        float3 ambient = gameAmbient(s);
        [loop] for (uint n = 0; n < samples; n++) {
            float3 dl, sl;
            direct(s, -d, true, rng, dl, sl);
            diffuse += held(dl);
            specular += held(sl);
            if (bounces == 0) { diffuse += ambient * ambientK; continue; }
            float w0 = width + h.t * cone;
            float ft;
            if (shine && rnd(rng) < pSpec) {
                float3 t, b;
                basis(s.n, t, b);
                float3 ve = float3(dot(-d, t), dot(-d, b), max(dot(-d, s.n), 1e-3));
                float al = max(s.rough * s.rough, 0.0015);
                float3 hv = visibleHalf(ve, al, rnd2(rng));
                float3 li = reflect(-ve, hv);
                if (li.z <= 0) continue;
                float3 rd = normalize(t * li.x + b * li.y + s.n * li.z);
                if (dot(rd, s.ng) <= 0) continue;
                float f = s.f0 + (1 - s.f0) * schlick(dot(ve, hv));
                float g = smithG1(li.z, al * al);
                float3 li3 = path(leave(s.p, s.ng), rd, w0 + al * 0.02, bounces, farZ, rng, ft);
                specular += held(li3) * (f * g / pSpec);
                specHit += ft;
            } else {
                float3 rd = cosineDir(s.n, rnd2(rng));
                float3 side = s.ng;
                if (dot(rd, s.ng) <= 0) {
                    if (s.flags & (F_GRASS | F_CARDS)) side = -s.ng;
                    else rd = reflect(rd, s.ng);
                }
                float3 li = path(leave(s.p, side), rd, w0 + 0.05, bounces, giRange, rng, ft);
                diffuse += held(li) * (giK / (1 - pSpec));
                diffHit += ft;
            }
        }
        float inv = 1.0 / samples;
        diffuse *= inv; specular *= inv; specHit *= inv; diffHit *= inv;
    }

    // Highlights of the selection and the hover.
    float mark = found ? s.hl : 0;
    if (mark != 0) {
        float3 mc = mark < 0 ? float3(0.2, 0.75, 1.0) : float3(1.0, 0.55, 0.1);
        over = lerp(over, mc, abs(mark) * through);
        through *= 1 - abs(mark);
    }

    // What the pixel is, for the denoiser and the upscaler: the front layer where it hides
    // most of what is behind it.
    float3 p = s.p;
    bool sky = !found;
    if (fronted && frontCover > 0.5) {
        p = front.p; gn = front.n; grough = front.rough;
        albedo = front.albedo; specAlb = envBrdf(front.f0, front.rough, saturate(-dot(d, front.n)));
        sky = false;
    }
    float4 c0 = mul(relVP, float4(p, sky ? 0 : 1)), c1 = mul(prevVP, sky ? float4(p, 0) : float4(placeBefore(p), 1));
    depth = sky ? 0 : c0.z / c0.w;
    float2 motion = c1.w > 0 ? pixelOf(c1) - pixelOf(c0) : 0;

    heapUav[uDepth][px] = depth;
    heapUav[uMotion][px] = float4(motion, 0, 0);
    heapUav[uNormal][px] = float4(gn, grough);
    if (rtFlags & R_COMPOSED) {
        heapUav[uAlbedo][px] = float4(albedo, 1);
        heapUav[uSpecAlbedo][px] = float4(specAlb, 1);
        heapUav[uColour][px] = float4(sanitize((diffuse * s.albedo + specular) * through + over), 1);
        // Only Ray Reconstruction asks how far the reflected things are.
        if (uSpecHit != NO_TEX) heapUav[uSpecHit][px] = specHit;
    } else {
        heapUav[uDiffuse][px] = float4(sanitize(diffuse), diffHit);
        // Kept without the surface's own reflectance, which the denoiser would smear; `cs_compose`
        // puts it back.
        float env = max(envBrdf(s.f0, s.rough, saturate(-dot(d, s.n))), 0.01);
        heapUav[uAlbedo][px] = float4(s.albedo, 1);
        heapUav[uSpecAlbedo][px] = float4(env.xxx, 1);
        heapUav[uSpecular][px] = float4(sanitize(specular / env), specHit);
        heapUav[uOverlay][px] = float4(sanitize(over), through);
    }
}
