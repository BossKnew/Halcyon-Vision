// Dense Inverse Search, Kroeger et al., ECCV 2016. GPU implementation of
// inverse-compositional patch matching, densification and variational refinement.
// The pair texture stores (current, previous) luma in the 0..255 range.
#include "guide.hlsli"

Texture2D<float4> currentColor : register(t0);
Texture2D<float4> previousColor : register(t1);
Texture2D<float2> pairImage : register(t0);
Texture2D<float2> vectors : register(t1);
RWTexture2D<float2> result : register(u0);
SamplerState bilinear : register(s0);

cbuffer Level : register(b0) {
    uint2 size;
    uint stride, iterations;
    float2 ratio;
    uint searchPass;
}

[numthreads(8, 8, 1)]
void Prepare(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    float2 uv = (id.xy + 0.5) / size;
    float3 weights = 255.0 * float3(0.2126, 0.7152, 0.0722);
    result[id.xy] = float2(dot(sampleGuide(currentColor, bilinear, uv, size).rgb, weights),
                           dot(sampleGuide(previousColor, bilinear, uv, size).rgb, weights));
}

[numthreads(8, 8, 1)]
void Reduce(uint3 id : SV_DispatchThreadID) {
    if (all(id.xy < size)) result[id.xy] = pairImage.SampleLevel(bilinear, (id.xy + 0.5) / size, 0);
}

float2 at(float2 p) { return pairImage.SampleLevel(bilinear, (p + 0.5) / size, 0); }

// Sobel derivative of the template, evaluated with four bilinear footprints.
float2 gradient(float2 p) {
    float a = at(p - 0.5).x, b = at(p + float2(0.5, -0.5)).x;
    float c = at(p + float2(-0.5, 0.5)).x, d = at(p + 0.5).x;
    return 0.5 * float2(b + d - a - c, c + d - a - b);
}

float3 tensor(float2 g) { return float3(g.x * g.x, g.x * g.y, g.y * g.y); }

float2 solve(float3 h, float2 b) {
    return float2(h.z * b.x - h.y * b.y, h.x * b.y - h.y * b.x) / max(1e-6, h.x * h.z - h.y * h.y);
}

// Each group covers a complete 8x8 patch, two samples per lane. A group fits
// a single 32/64-lane wave. Smaller waves use a synchronized reduction.
groupshared float4 partial[32];
float4 patchSum(float4 x, uint lane) {
    if (WaveGetLaneCount() >= 32) return WaveActiveSum(x);
    partial[lane] = x;
    GroupMemoryBarrierWithGroupSync();
    [unroll] for (uint n = 16; n > 0; n >>= 1) {
        if (lane < n) partial[lane] += partial[lane + n];
        GroupMemoryBarrierWithGroupSync();
    }
    float4 value = partial[0];
    GroupMemoryBarrierWithGroupSync();
    return value;
}

float2 residual(float2 p, float2 u, float2 reference) {
    return float2(at(p + u).y, at(p + float2(0, 4) + u).y) - reference;
}

float score(float2 p, float2 u, float2 reference, uint lane) {
    float2 r = residual(p, u, reference);
    float2 s = patchSum(float4(r.x + r.y, dot(r, r), 0, 0), lane).xy;
    return max(0.0, s.y - s.x * s.x / 64.0);
}

[numthreads(8, 4, 1)]
void Search(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID, uint lane : SV_GroupIndex) {
    int2 center = int2(group.xy * stride);
    float2 p = float2(center + int2(local.xy) - 4);
    float2 reference = float2(at(p).x, at(p + float2(0, 4)).x);
    float2 g0 = gradient(p), g1 = gradient(p + float2(0, 4));
    float2 mean = patchSum(float4(g0 + g1, 0, 0), lane).xy / 64.0;
    g0 -= mean;
    g1 -= mean;
    float3 h = patchSum(float4(tensor(g0) + tensor(g1), 0), lane).xyz + float3(0.1, 0, 0.1);

    float2 initial = 0;
    if (searchPass == 1) {
        initial = vectors.SampleLevel(bilinear, (center + 0.5) / size, 0) * ratio;
    } else if (searchPass == 2) {
        initial = vectors[group.xy];
        // Spatial propagation from the completed first pass, without an
        // ordering dependency between adjacent workgroups.
        float best = score(p, initial, reference, lane);
        int2 last = int2((size - 1) / stride);
        const int2 offsets[4] = {int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1)};
        [unroll] for (int i = 0; i < 4; ++i) {
            float2 candidate = vectors[clamp(int2(group.xy) + offsets[i], 0, last)];
            float error = score(p, candidate, reference, lane);
            if (error < best) { initial = candidate; best = error; }
        }
    } else {
        // Seed large motion at the coarsest level. Prefer zero for flat areas.
        float best = score(p, 0, reference, lane);
        [loop] for (int i = 0; i < 9; ++i) {
            float2 candidate = float2(i % 3 - 1, i / 3 - 1);
            float error = score(p, candidate, reference, lane);
            if (error < best) { initial = candidate; best = error; }
        }
    }

    // Mean-normalized inverse compositional Gauss-Newton. The template
    // derivatives and 2x2 structure tensor stay constant during the search.
    float2 u = initial, bestFlow = initial;
    float bestError = 1e30;
    [loop] for (uint step = 0; step < iterations; ++step) {
        float2 r = residual(p, u, reference);
        float4 stats = patchSum(float4(g0 * r.x + g1 * r.y, r.x + r.y, dot(r, r)), lane);
        float error = max(0.0, stats.w - stats.z * stats.z / 64.0);
        if (error >= bestError) break;
        bestError = error;
        bestFlow = u;
        float2 delta = solve(h, stats.xy);
        u -= delta;
        if (dot(delta, delta) < 1e-5 || dot(u - initial, u - initial) > 16.0) break;
    }
    if (lane == 0) result[group.xy] = bestFlow;
}

[numthreads(8, 8, 1)]
void Densify(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    // Gather every overlapping 8x8 patch instead of atomically scattering
    // into neighboring pixels. The patch bounds are [center-4, center+3].
    int2 first = (max(int2(id.xy) - 3, 0) + int(stride) - 1) / int(stride);
    int2 last = int2(min(id.xy + 4, size - 1) / stride);
    float current = pairImage[id.xy].x;
    float2 sum = 0;
    float weight = 0;
    [loop] for (int y = first.y; y <= last.y; ++y) {
        [loop] for (int x = first.x; x <= last.x; ++x) {
            float2 u = vectors[int2(x, y)];
            float w = rcp(max(1.0, abs(current - at(id.xy + u).y)));
            sum += w * u;
            weight += w;
        }
    }
    result[id.xy] = sum / max(weight, 1e-6);
}

void dataTerm(inout float3 a, inout float2 b, float2 derivative, float error, float factor) {
    float norm = dot(derivative, derivative) + 0.01;
    float w = factor * rsqrt(norm * (error * error + 0.0001 * norm));
    a += w * tensor(derivative);
    b -= w * error * derivative;
}

// One parallel fixed-point update of the robust brightness, gradient and TV
// energy. Ping-ponging the fields avoids in-place reads of neighboring writes.
[numthreads(8, 8, 1)]
void Refine(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    int2 p = int2(id.xy);
    float2 u = vectors[p];
    float2 q = p + u;
    float a = at(q).y;
    float l = at(q - float2(1, 0)).y, r = at(q + float2(1, 0)).y;
    float t = at(q - float2(0, 1)).y, b = at(q + float2(0, 1)).y;
    float2 g = 0.5 * float2(r - l, b - t);
    float xy = 0.25 * (at(q + 1).y + at(q - 1).y - at(q + float2(1, -1)).y - at(q + float2(-1, 1)).y);
    // Use the same stencil on both frames so an identical pair has zero energy.
    float2 dg = g - 0.5 * float2(at(p + int2(1, 0)).x - at(p - int2(1, 0)).x,
                                at(p + int2(0, 1)).x - at(p - int2(0, 1)).x);
    float3 lhs = 0;
    float2 rhs = 0;
    dataTerm(lhs, rhs, g, a - pairImage[p].x, 5.0);
    dataTerm(lhs, rhs, float2(r + l - 2 * a, xy), dg.x, 10.0);
    dataTerm(lhs, rhs, float2(xy, t + b - 2 * a), dg.y, 10.0);
    const int2 offsets[4] = {int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1)};
    [unroll] for (int i = 0; i < 4; ++i) {
        float2 delta = vectors[clamp(p + offsets[i], 0, int2(size) - 1)] - u;
        float w = 20.0 * rsqrt(dot(delta, delta) + 0.0001);
        lhs.xz += w;
        rhs += w * delta;
    }
    result[p] = u + clamp(solve(lhs, rhs), -0.5, 0.5);
}

[numthreads(8, 8, 1)]
void Resize(uint3 id : SV_DispatchThreadID) {
    if (all(id.xy < size)) result[id.xy] = pairImage.SampleLevel(bilinear, (id.xy + 0.5) / size, 0) * ratio;
}
