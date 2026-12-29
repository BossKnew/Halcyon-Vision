// sourceColor() returns full-range display RGB, including any Dolby Vision mapping.
// Manual modes sample 64 x 32, Adaptive samples 128 x 64. The buffer holds tile sums
// and the previous frame's gains. Only original frames advance this history.
cbuffer BalanceOptions : register(b1) {
    uint balanceMode; // 2 = Shades of Gray, 3 = first-order Gray Edge, 5 = Adaptive
    float adaptation;
    uint gridParity; // Adaptive history
    float balanceStrength;
    uint trackPrevious; // Only consecutive Adaptive originals share a motion grid.
};
RWStructuredBuffer<float4> balanceStats : register(u1);
StructuredBuffer<float4> balanceGains : register(t1);
static const uint tileCount = 32;
static const uint historyIndex = 2 * tileCount;
static const uint gainIndex = historyIndex + 1;
static const float3 luma709 = float3(0.2126, 0.7152, 0.0722);

float maximum(float3 v) { return max(v.r, max(v.g, v.b)); }
float minimum(float3 v) { return min(v.r, min(v.g, v.b)); }

float3 sampleLight(uint2 p) {
    float3 rgb = sourceColor(p);
    return transfer ? pqDecode(rgb) / 203.0 : pow(rgb, 2.2);
}

float sampleWeight(float3 light) {
    float high = maximum(light);
    float saturation = (high - minimum(light)) / max(high, 1e-6);
    // Fade near black, clipped channels, HDR speculars and saturated objects.
    float usable = smoothstep(0.008, 0.035, high)
        * (1.0 - smoothstep(transfer ? 1.5 : 0.92, transfer ? 3.0 : 0.995, high));
    return usable * (1.0 - smoothstep(0.60, 0.85, saturation));
}

// Use the same spatial scale, coordinates and clipping tests for the
// standalone Gray Edge estimator and the fine-scale Smart candidate.
float4 fineEdge(uint2 p, uint2 size, float3 light) {
    uint stride = max(1u, min(width, height) / 320);
    float3 right = sampleLight(min(p + uint2(stride, 0), size - 1));
    float3 down = sampleLight(min(p + uint2(0, stride), size - 1));
    float3 dx = right - light, dy = down - light;
    float3 gradient = sqrt(dx * dx + dy * dy);
    float weight = min(sampleWeight(light), min(sampleWeight(right), sampleWeight(down)))
        * smoothstep(0.002, 0.008, maximum(gradient));
    return float4(gradient, weight);
}

// All estimators use the same log gains. Keep the displayed correction
// across algorithm changes, independently of Adaptive's motion history.
void storeBalance(float3 logGain) {
    float protection = balanceMode == 5 ? 1.0 : 0.0;
    if (adaptation < 1) {
        float4 previous = balanceStats[historyIndex];
        float3 delta = logGain - previous.rgb;
        // Limit large R/G and B/G changes together so a newly confirmed
        // tint or an estimator switch cannot turn into a one-frame jump.
        float excursion = max(abs(delta.r - delta.g), abs(delta.b - delta.g));
        float step = adaptation * min(1.0, 0.60 / max(excursion, 1e-6));
        logGain = lerp(previous.rgb, logGain, step);
        float mix = lerp(previous.w, protection, step);
        if (abs(mix - protection) > 0.002) protection = mix;
    }
    balanceStats[historyIndex] = float4(logGain, protection);
    float green = smoothstep(0.04, 0.16, min(logGain.r, logGain.b) - logGain.g);
    balanceStats[gainIndex] = float4(exp2(logGain * (transfer ? 1.0 : 1.0 / 2.2)), green);
}

#include "smart_balance.hlsli"

groupshared float4 sums[64];
groupshared float2 moments[64];

void reduceGroup(uint lane, float4 sum, float2 moment) {
    sums[lane] = sum;
    moments[lane] = moment;
    GroupMemoryBarrierWithGroupSync();
    [unroll] for (uint step = 32; step != 0; step >>= 1) {
        if (lane < step) {
            sums[lane] += sums[lane + step];
            moments[lane] += moments[lane + step];
        }
        GroupMemoryBarrierWithGroupSync();
    }
}

[numthreads(8, 8, 1)]
void SampleBalance(uint3 id : SV_DispatchThreadID, uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    // Leave out the outer margin where captions, borders and HUDs often sit.
    uint2 size = uint2(width, height);
    float2 uv = 0.04 + 0.92 * (id.xy + 0.5) / (balanceMode == 5 ? float2(128, 64) : float2(64, 32));
    uint2 p = min(uint2(uv * size), size - 1);
    float3 light = sampleLight(p);
    if (balanceMode == 5) {
        float y = dot(light, transfer ? Luma2020 : luma709);
        balanceStats[gridAddress(id.xy, gridParity)] = float4(light, log2(max(y, 1e-5)));
        if (all(id.xy < uint2(64, 32))) {
            uint2 center = min(uint2((0.04 + 0.92 * (id.xy + 0.5) / float2(64, 32)) * size), size - 1);
            float4 fine = fineEdge(center, size, sampleLight(center));
            balanceStats[fineStart + id.y * 64 + id.x] = float4(fine.rgb * fine.w, fine.w);
        }
        return;
    }
    float weight = sampleWeight(light);
    float3 statistic;
    if (balanceMode == 2) {
        float3 cube = light * light * light;
        statistic = cube * cube; // Minkowski p = 6
    } else {
        float4 fine = fineEdge(p, size, light);
        statistic = fine.rgb;
        weight = fine.w;
    }
    float y = dot(light, transfer ? Luma2020 : luma709);
    reduceGroup(lane, weight * float4(statistic, 1.0), weight * float2(y, y * y));
    if (lane == 0) {
        uint tile = group.y * 8 + group.x;
        balanceStats[tile] = sums[0];
        balanceStats[tileCount + tile] = float4(moments[0], 0, 0);
    }
}

[numthreads(64, 1, 1)]
void FinishBalance(uint lane : SV_GroupIndex) {
    float4 partial = 0;
    float2 moment = 0;
    if (lane < tileCount) {
        partial = balanceStats[lane];
        moment = balanceStats[tileCount + lane].xy;
    }
    reduceGroup(lane, partial, moment);
    if (lane != 0) return;
    float weight = max(sums[0].w, 1e-6);
    float3 illuminant = sums[0].rgb / weight;
    if (balanceMode == 2) illuminant = pow(illuminant, 1.0 / 6.0);
    float3 logGain = 0;
    if (minimum(illuminant) > 1e-6) {
        float gray = dot(illuminant, transfer ? Luma2020 : luma709);
        logGain = log2(gray / illuminant);
        float distance = maximum(abs(logGain));
        float2 mean = moments[0] / weight;
        float variation = sqrt(max(0.0, mean.y - mean.x * mean.x)) / max(mean.x, 1e-6);
        float confidence = smoothstep(12.0, 96.0, weight) * smoothstep(0.04, 0.18, variation);
        logGain *= confidence * smoothstep(0.025, 0.10, distance) * min(1.0, 0.75 / max(distance, 1e-6));
    }
    storeBalance(logGain);
}

float3 manualBalance(float3 rgb, float3 gain) {
    if (transfer) {
        float3 nits = pqDecode(rgb) * gain;
        return pqEncode(nits / max(1.0, maximum(nits) / 10000.0));
    }
    rgb *= gain;
    return rgb / max(1.0, maximum(rgb));
}

[numthreads(16, 8, 1)]
void ConvertBalanced(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) return;
    float3 rgb = sourceColor(id.xy);
    float3 gain = balanceGains[gainIndex].rgb;
    if (any(gain != 1.0)) {
        float protection = balanceGains[historyIndex].w;
        float3 original = rgb;
        if (protection > 0 && balanceStrength > 0) {
            // Preserve very saturated colors, deep shadows and speculars.
            float3 light = transfer ? pqDecode(rgb) / 203.0 : pow(rgb, 2.2);
            // The selection mask excludes many colorful *objects* from the
            // estimator. Only its extremes should be protected at application.
            float high = maximum(light);
            float low = minimum(light);
            float sat = (high - low) / max(high, 1e-6);
            float green = balanceGains[gainIndex].w;
            // Cyan and yellow can have one nearly empty channel but a
            // well-exposed pair. Permit partial correction of this pair under
            // a green cast. Single-channel HUD colors still get zero weight.
            float middle = light.r + light.g + light.b - high - low;
            float pair = smoothstep(0.10, 0.34, min(middle, light.g) / max(high, 1e-6))
                * (1 - smoothstep(0.68, 0.93, high));
            float colorMask = max(1 - smoothstep(0.87, 0.999, sat), 0.95 * green * pair);
            float mask = smoothstep(0.001, 0.012, high)
                * (1 - smoothstep(transfer ? 1.5 : 0.95, transfer ? 3.0 : 1.0, high))
                * colorMask * balanceStrength;
            if (mask > 0) {
                float3 linearGain = transfer ? gain : pow(gain, 2.2);
                float3 corrected = light * linearGain;
                // Mixed light can leave a weak yellow veil on grays after
                // the global correction. Only lift a small residual on
                // nearly neutral surfaces. Leave distinct yellow objects alone.
                float blueLift = smoothstep(0.08, 0.28, linearGain.b - linearGain.g) * (1 - green);
                float gray = max(1e-6, (corrected.r + corrected.g) * 0.5);
                float chroma = maximum(corrected) - minimum(corrected);
                float neutral = 1 - smoothstep(0.06 * gray, 0.18 * gray, chroma);
                corrected.b += blueLift * neutral * max(0, gray * 1.015 - corrected.b);
                float3 luma = transfer ? Luma2020 : luma709;
                corrected *= dot(light, luma) / max(dot(corrected, luma), 1e-6);
                corrected = lerp(light, corrected, mask);
                corrected /= max(1.0, maximum(corrected) / (transfer ? 10000.0 / 203.0 : 1.0));
                rgb = transfer ? pqEncode(corrected * 203.0) : pow(corrected, 1.0 / 2.2);
            }
        }
        // Fade Adaptive's luminance and saturation protection along with
        // the gains. A settled manual mode keeps its simple SDR multiply.
        if (protection < 1) {
            rgb = lerp(manualBalance(original, gain), rgb, protection);
        }
    }
    color[id.xy] = float4(rgb, 1);
}
