#include "guide.hlsli"

// Three-level bidirectional block matching. Resolve the two endpoint
// fields at the requested time, then refine and warp the original SDR or
// HDR surfaces. All distances are in current-level pixels until Polish.
Texture2D<float4> previous : register(t0);
Texture2D<float4> current : register(t1);
Texture2D<float4> motion : register(t2);
SamplerState linearClamp : register(s0);
RWTexture2D<float4> colorOut : register(u0);
RWTexture2D<float> lumaOut : register(u0);

cbuffer Config : register(b0) {
    uint2 size;
    uint2 guideSize;
    float fraction;
    uint hdr;
};

float luma(float3 rgb) {
    return dot(rgb, hdr ? float3(0.2627, 0.6780, 0.0593) : float3(0.25, 0.5, 0.25));
}

[numthreads(16, 8, 1)]
void Guide(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    float3 rgb = sampleGuide(previous, linearClamp, (id.xy + 0.5) / size, size).rgb;
    lumaOut[id.xy] = luma(rgb);
}

// Low-pass before decimation. Odd borders replicate the last texel.
[numthreads(16, 8, 1)]
void Shrink(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    lumaOut[id.xy] = previous.SampleLevel(linearClamp, (id.xy * 2 + 1.0) / guideSize, 0).r;
}

struct Patch {
    float y[16];
};

float2 offsetOf(uint i) {
    return float2(i & 3, i >> 2) * 2.0 - 3.0;
}

Patch patchAt(Texture2D<float4> image, float2 center, float2 inv) {
    Patch block;
    [unroll] for (uint i = 0; i < 16; ++i) block.y[i] = image.SampleLevel(linearClamp, (center + offsetOf(i)) * inv, 0).r;
    return block;
}

float difference(Patch a, Texture2D<float4> image, float2 center, float2 inv) {
    float sad = 0;
    [unroll] for (uint i = 0; i < 16; ++i)
        sad += abs(a.y[i] - image.SampleLevel(linearClamp, (center + offsetOf(i)) * inv, 0).r);
    return sad * (1.0 / 16.0);
}

struct MatchInfo {
    float2 v;
    float error;
};

void offer(inout MatchInfo best, float2 v, float e) {
    best.v = e < best.error ? v : best.v;
    best.error = min(e, best.error);
}

float2 coarseVector(Texture2D<float4> a, Texture2D<float4> b, float2 center, float2 inv) {
    Patch src = patchAt(a, center, inv);
    MatchInfo best = {float2(0, 0), difference(src, b, center, inv)};
    if (best.error < 0.001) return 0;
    // Search distant positions on the low-pass level before the local
    // refinement. Bound the length bias so a rapid pan can still win.
    [loop] for (int j = -6; j <= 6; ++j) {
        [loop] for (int i = -10; i <= 10; ++i) {
            float2 d = float2(i, j) * 2;
            float error = difference(src, b, center + d, inv);
            offer(best, d, error + 0.001 + 0.00015 * length(d));
        }
    }
    [unroll] for (int level = 0; level < 2; ++level) {
        float2 seed = best.v;
        [loop] for (int k = 0; k < 9; ++k) {
            if (k == 4) continue;
            float2 d = seed + (float2(k % 3, k / 3) - 1) * (level == 0 ? 1.0 : 0.5);
            offer(best, d, difference(src, b, center + d, inv) + 0.001 + 0.00015 * length(d));
        }
    }
    return best.v;
}

// Each pair of components lives at its own endpoint. Both use the A->B
// sign convention in pixels of the level being searched.
[numthreads(8, 8, 1)]
void Coarse(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    float2 dims = guideSize;
    float2 center = min(id.xy * 8 + 4.0, max(0.5, dims - 4));
    float2 f = coarseVector(previous, current, center, 1.0 / dims);
    float2 b = -coarseVector(current, previous, center, 1.0 / dims);
    colorOut[id.xy] = float4(f, b);
}

float2 refine(Texture2D<float4> a, Texture2D<float4> b, float2 center, float2 seed, float2 other, float2 nx,
              float2 ny) {
    float2 inv = 1.0 / guideSize;
    Patch src = patchAt(a, center, inv);
    float still = difference(src, b, center, inv);
    if (still < 0.001) return 0;
    MatchInfo best = {float2(0, 0), still + min(0.003, length(seed) * 0.0005)};
    offer(best, seed, difference(src, b, center + seed, inv));
    offer(best, other, difference(src, b, center + other, inv) + 0.001);
    offer(best, nx, difference(src, b, center + nx, inv) + 0.001);
    offer(best, ny, difference(src, b, center + ny, inv) + 0.001);
    [unroll] for (int level = 0; level < 2; level++) {
        float2 start = best.v;
        [loop] for (int i = 0; i < 9; ++i) {
            if (i == 4) continue;
            float2 d = start + (float2(i % 3, i / 3) - 1.0) * (level == 0 ? 1.0 : 0.5);
            float e = difference(src, b, center + d, inv);
            offer(best, d, e + min(0.006, 0.0015 * length(d - seed)) + 0.0005);
        }
    }
    return best.v;
}

[numthreads(8, 8, 1)]
void Match(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    float2 center = min(id.xy * 8 + 4.0, max(0.5, float2(guideSize) - 4));
    // Each parent covers four children. Include two neighboring parent
    // candidates so motion boundaries can move at the finer level.
    int2 limit = (guideSize + 15) / 16 - 1;
    int2 p = id.xy / 2;
    int2 side = int2(id.xy & 1) * 2 - 1;
    float4 seed = motion[p] * 2;
    float4 x = motion[clamp(p + int2(side.x, 0), 0, limit)] * 2;
    float4 y = motion[clamp(p + int2(0, side.y), 0, limit)] * 2;
    float2 f = refine(previous, current, center, seed.xy, seed.zw, x.xy, y.xy);
    float2 b = -refine(current, previous, center, -seed.zw, -seed.xy, -x.zw, -y.zw);
    colorOut[id.xy] = float4(f, b);
}

float4 flowAt(float2 q) {
    return motion.SampleLevel(linearClamp, q / (size * 8.0), 0);
}

float symmetricError(float2 center, float2 d) {
    float2 inv = 1.0 / guideSize;
    float sad = 0;
    [unroll] for (uint i = 0; i < 16; ++i) {
        float2 p = center + offsetOf(i);
        float a = previous.SampleLevel(linearClamp, (p - d * fraction) * inv, 0).r;
        float b = current.SampleLevel(linearClamp, (p + d * (1.0 - fraction)) * inv, 0).r;
        sad += abs(a - b);
    }
    return sad * (1.0 / 16.0);
}

[numthreads(8, 8, 1)]
void Resolve(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    float2 center = id.xy * 8 + 4.0;
    float4 seed = motion[id.xy];
    float2 f = flowAt(center - seed.xy * fraction).xy;
    float2 b = flowAt(center + seed.zw * (1.0 - fraction)).zw;
    float2 mid = (f + b) * 0.5;
    float still = symmetricError(center, 0);
    MatchInfo best = {float2(0, 0), still};
    if (still > 0.001) {
        offer(best, mid, symmetricError(center, mid));
        offer(best, f, symmetricError(center, f) + 0.0008);
        offer(best, b, symmetricError(center, b) + 0.0008);
        offer(best, seed.xy, symmetricError(center, seed.xy) + 0.001);
        offer(best, seed.zw, symmetricError(center, seed.zw) + 0.001);
        float2 seed2 = best.v;
        [loop] for (int i = 0; i < 9; i++) {
            if (i == 4) continue;
            float2 d = seed2 + (float2(i % 3, i / 3) - 1) * 0.25;
            offer(best, d, symmetricError(center, d) + 0.0005);
        }
    }
    // Reproject to both source frames. When the two tracks diverge, avoid
    // pulling both layers into the same new pixel.
    float2 d = best.v;
    float ef = length(flowAt(center - d * fraction).xy - d);
    float eb = length(flowAt(center + d * (1.0 - fraction)).zw - d);
    float inconsistent = smoothstep(0.5, 3.0, max(ef, eb));
    float favorB = saturate(0.5 + (ef - eb) * 0.4);
    float mixB = lerp(fraction, favorB, inconsistent);
    colorOut[id.xy] = float4(d, mixB, inconsistent);
}

// In smooth regions neighboring blocks should agree, but motion borders
// should never be averaged into a third, imaginary velocity.
float2 consensus(int2 block, float2 d) {
    float2 avg = d;
    float norm = 1;
    [unroll] for (int i = 0; i < 9; ++i) {
        if (i == 4) continue;
        int2 q = clamp(block + int2(i % 3, i / 3) - 1, 0, int2(size) - 1);
        float4 other = motion[q];
        float2 diff = other.xy - d;
        float weight = (1 - 0.7 * other.w) / (1 + dot(diff, diff) * 2.0);
        avg += other.xy * weight;
        norm += weight;
    }
    return avg / norm;
}

// Use sparse samples in the source image to disambiguate motion below one
// guide pixel. Pin the first endpoint to pixel centers to avoid blur bias.
float2 detailOffset(uint i, float2 scale) {
    // Stratify taps so fine patterns do not line up with the guide lattice.
    float2 jitter = float2((i * 7) % 16, (i * 11) % 16) / 16.0 - 0.5;
    return round(offsetOf(i) * scale + jitter * 8.0 * saturate(scale / 4.0));
}

float sourceCost(Patch a, float2 p, float2 scale, float2 inv, float2 d) {
    float error = 0;
    [unroll] for (uint i = 0; i < 16; ++i) {
        float2 offset = detailOffset(i, scale);
        float y = luma(current.SampleLevel(linearClamp, (p + offset + d) * inv, 0).rgb);
        error += min(abs(a.y[i] - y), 0.2);
    }
    return error / 16;
}

[numthreads(8, 8, 1)]
void Polish(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    uint w, h;
    previous.GetDimensions(w, h);
    float2 dims = float2(w, h);
    float2 scale = dims / guideSize;
    float2 inv = 1.0 / dims;
    float4 field = motion[id.xy];
    float2 d = consensus(id.xy, field.xy) * scale;
    // If this block and its neighbors have no directional evidence,
    // keep zero motion. A single pixel shift can otherwise look perfect
    // on alternating fine lines and erase all contrast at half time.
    if (!any(field.xy) && !any(d)) {
        colorOut[id.xy] = float4(0, 0, fraction, 0);
        return;
    }
    float2 center = (id.xy * 8 + 4.0) * scale;
    float2 p = floor(center - d * fraction) + 0.5;
    Patch src;
    [unroll] for (uint i = 0; i < 16; ++i) {
        float2 offset = detailOffset(i, scale);
        src.y[i] = luma(previous.SampleLevel(linearClamp, (p + offset) * inv, 0).rgb);
    }
    float still = sourceCost(src, p, scale, inv, 0);
    if (still < 0.0001 && !any(field.xy)) {
        colorOut[id.xy] = float4(0, 0, fraction, 0);
        return;
    }
    MatchInfo best = {d, sourceCost(src, p, scale, inv, d)};
    // Two-pixel cross, then a one-pixel square. Keep the subpixel
    // predictor when none of the integer positions improve its cost.
    const float2 crossDirs[4] = {float2(2, 0), float2(-2, 0), float2(0, 2), float2(0, -2)};
    float2 rounded = round(d);
    [unroll] for (int j = 0; j < 4; ++j) {
        float2 wide = rounded + crossDirs[j];
        offer(best, wide, sourceCost(src, p, scale, inv, wide) + 0.00045 * length(wide - d));
    }
    rounded = round(best.v);
    [loop] for (int i = 0; i < 9; ++i) {
        float2 v = rounded + float2(i % 3, i / 3) - 1;
        offer(best, v, sourceCost(src, p, scale, inv, v) + 0.00045 * length(v - d));
    }
    if (still + 0.0015 < best.error * 0.9) best.v = 0;
    colorOut[id.xy] = float4(best.v * inv, field.zw);
}

// Prefer the local consensus when several nearly identical candidates
// have the same photometric cost on fine or repeating texture.
[numthreads(8, 8, 1)]
void Stabilize(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    float4 field = motion[id.xy];
    float2 center = field.xy * guideSize;
    float2 samples[9];
    [unroll] for (int i = 0; i < 9; ++i) {
        int2 q = clamp(int2(id.xy) + int2(i % 3, i / 3) - 1, 0, int2(size) - 1);
        samples[i] = motion[q].xy * guideSize;
    }
    // A partial sort yields the component-wise median at index four.
    [unroll] for (int j = 0; j < 5; ++j) {
        [unroll] for (int k = j + 1; k < 9; ++k) {
            float2 a = samples[j], b = samples[k];
            samples[j] = min(a, b);
            samples[k] = max(a, b);
        }
    }
    float2 med = samples[4];
    float2 delta = med - center;
    float w = (1 - smoothstep(0.5, 2.0, dot(delta, delta)));
    colorOut[id.xy] = float4(lerp(center, med, w) / guideSize, field.zw);
}

[numthreads(16, 8, 1)]
void Warp(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    float2 uv = (id.xy + 0.5) / size;
    float2 grid = uv * guideSize * 0.125;
    int2 fieldSize = (guideSize + 7) / 8;
    float2 gridUV = grid / fieldSize;
    float4 flow = motion.SampleLevel(linearClamp, gridUV, 0);
    float4 nearFlow = motion[uint2(grid)];
    float2 gap = (nearFlow.xy - flow.xy) * guideSize;
    float edge = smoothstep(0.05, 0.6, dot(gap, gap));
    flow = lerp(flow, nearFlow, edge);
    float4 a = previous.SampleLevel(linearClamp, uv - fraction * flow.xy, 0);
    float4 b = current.SampleLevel(linearClamp, uv + (1.0 - fraction) * flow.xy, 0);
    float4 result = lerp(a, b, flow.z);
    float4 origA = previous.Load(int3(id.xy, 0));
    float4 origB = current.Load(int3(id.xy, 0));
    float err = luma(abs(a.rgb - b.rgb));
    float stationary = luma(abs(origA.rgb - origB.rgb));
    // At a motion boundary, test the adjacent block as a separate
    // hypothesis. A blended vector can point into neither moving layer.
    [branch] if (edge > 0.05) {
        float2 local = frac(grid) - 0.5;
        int2 axis = abs(local.x) > abs(local.y) ? int2(sign(local.x), 0) : int2(0, sign(local.y));
        int2 cell = int2(grid);
        float4 neighbor = motion[clamp(cell + axis, 0, fieldSize - 1)];
        float4 a2 = previous.SampleLevel(linearClamp, uv - fraction * neighbor.xy, 0);
        float4 b2 = current.SampleLevel(linearClamp, uv + (1.0 - fraction) * neighbor.xy, 0);
        float err2 = luma(abs(a2.rgb - b2.rgb));
        float weight = saturate((err - err2 - 0.01) * 18.0) * edge;
        result = lerp(result, lerp(a2, b2, neighbor.z), weight);
        err = lerp(err, err2, weight);
    }
    // Preserve fixed edges if the unwarped pair is a much closer match.
    float fallback = saturate(24 * (err - stationary - 0.012)) * saturate(flow.w + edge + .35);
    colorOut[id.xy] = lerp(result, lerp(origA, origB, fraction), fallback);
}
