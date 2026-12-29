#include "hdr.hlsli"
#include "guide.hlsli"

Texture2D<float4> sourceColor : register(t0);
Texture2D<int2> sparseFlow : register(t0);
Texture2D<float4> guides[2] : register(t1);
Texture2D<uint> matchCost : register(t3);
SamplerState linearClamp : register(s0);
RWTexture2D<float4> outputColor : register(u0);
RWTexture2D<float2> outputMotion : register(u0);

cbuffer Flow : register(b0) {
    uint width, height, grid, gridWidth, gridHeight;
    float scale;
    uint currentGuide, filterLevel;
}

float4 averageColor(uint2 pixel) {
    float2 size = float2(width, height);
    return sampleGuide(sourceColor, linearClamp, (pixel + 0.5) / size, size);
}

[numthreads(16, 8, 1)]
void GuideColor(uint3 id : SV_DispatchThreadID) {
    if (id.x < width && id.y < height) outputColor[id.xy] = averageColor(id.xy);
}

[numthreads(16, 8, 1)]
void GuidePq(uint3 id : SV_DispatchThreadID) {
    if (id.x < width && id.y < height) outputColor[id.xy] = pqFlowGuide(averageColor(id.xy).rgb);
}

struct FlowBlock {
    float2 motion;
    float3 color;
    float confidence;
};

float colorDistance(float3 a, float3 b) {
    return dot(abs(a - b), float3(0.25, 0.5, 0.25));
}

FlowBlock measureBlock(uint2 cell, uint blockCount) {
    FlowBlock block;
    block.motion = float2(sparseFlow[cell]) * scale;
    block.color = 0.0;
    block.confidence = 1.0;
    // A constant tile needs no color or cost samples. If the active lanes
    // span multiple waves, a wave alone cannot establish that the tile is flat.
    bool wholeTile = WaveActiveCountBits(true) == blockCount;
    bool sameMotion = all(WaveActiveAllEqual(block.motion));
    [branch] if (filterLevel == 0 || (wholeTile && sameMotion)) return block;

    float error = 0.0;
    float2 size = float2(width, height);
    float2 origin = float2(cell * grid);
    float2 extent = min(float2(grid, grid), size - origin);
    // Motion is current -> previous, in guide pixels. Sample four quadrants,
    // including only the actual extent of a partial block at the image edge.
    [unroll] for (uint i = 0; i < 4; ++i) {
        float2 p = origin + (float2(i & 1, i >> 1) * 0.5 + 0.25) * extent;
        p = clamp(p, origin + 0.5, origin + extent - 0.5);
        float2 reference = p + block.motion;
        float3 now = guides[currentGuide].SampleLevel(linearClamp, p / size, 0).rgb;
        float3 before = guides[currentGuide ^ 1].SampleLevel(linearClamp, reference / size, 0).rgb;
        block.color += now * 0.25;
        // A clamped texel outside the previous frame is not a reliable match.
        bool inside = all(reference >= 0.5) && all(reference <= size - 0.5);
        error += (inside ? colorDistance(now, before) : 0.25) * 0.25;
    }
    // Soft penalties on normalized color error and NVOFA's optional 8-bit
    // matching cost. A null cost view leaves both providers a photometric test.
    float2 penalty = float2(error * 12.0, float(matchCost[cell]) / 32.0);
    block.confidence = rcp(1.0 + dot(penalty, penalty));
    return block;
}

float blockWeight(FlowBlock block, float3 pixel) {
    float difference = 10.0 * colorDistance(block.color, pixel);
    return block.confidence / (1.0 + difference * difference);
}

// One block of padding on each side of a 16x8 group. The finest grid is 4x4.
groupshared FlowBlock tile[6 * 4];

[numthreads(16, 8, 1)]
void ExpandFlow(uint3 id : SV_DispatchThreadID, uint3 group : SV_GroupID,
                uint3 local : SV_GroupThreadID, uint index : SV_GroupIndex) {
    uint2 span = uint2(16, 8) / grid;
    uint stride = span.x + 2;
    uint blockCount = stride * (span.y + 2);
    if (index < blockCount) {
        int2 cell = int2(group.xy * span) + int2(index % stride, index / stride) - 1;
        tile[index] = measureBlock(uint2(clamp(cell, 0, int2(gridWidth, gridHeight) - 1)), blockCount);
    }
    GroupMemoryBarrierWithGroupSync();
    if (id.x >= width || id.y >= height) return;

    float2 at = (float2(local.xy) + 0.5) / grid + 0.5;
    uint base = uint(at.y) * stride + uint(at.x);
    FlowBlock a = tile[base], b = tile[base + 1];
    FlowBlock c = tile[base + stride], d = tile[base + stride + 1];
    float2 f = frac(at);
    [branch] if (filterLevel == 0) {
        outputMotion[id.xy] = lerp(lerp(a.motion, b.motion, f.x), lerp(c.motion, d.motion, f.x), f.y);
        return;
    }
    if (all(a.motion == b.motion) && all(a.motion == c.motion) && all(a.motion == d.motion)) {
        outputMotion[id.xy] = a.motion;
        return;
    }
    float3 pixel = guides[currentGuide][id.xy].rgb;
    // FidelityFX has a fixed 8x8 search grid. High also tests each candidate
    // against the reprojected previous pixel to resolve thin moving details.
    [branch] if (filterLevel == 2) {
        uint2 center = local.xy / grid + 1;
        float2 sum = 0;
        float weight = 0;
        [unroll] for (int y = -1; y <= 1; ++y) {
            [unroll] for (int x = -1; x <= 1; ++x) {
                int2 cell = int2(center) + int2(x, y);
                FlowBlock candidate = tile[cell.y * stride + cell.x];
                float2 offset = at - float2(cell);
                float2 uv = (id.xy + 0.5 + candidate.motion) / float2(width, height);
                float3 old = guides[currentGuide ^ 1].SampleLevel(linearClamp, uv, 0).rgb;
                float error = 16.0 * colorDistance(old, pixel);
                float w = blockWeight(candidate, pixel) * exp2(-2.0 * dot(offset, offset)) / (1.0 + error * error);
                weight += w;
                sum += w * candidate.motion;
            }
        }
        outputMotion[id.xy] = sum / max(weight, 1e-15);
        return;
    }
    float4 spatial = float4(1.0 - f.x, f.x, 1.0 - f.x, f.x) * float4(1.0 - f.yy, f.yy);
    float4 w = spatial * float4(blockWeight(a, pixel), blockWeight(b, pixel),
                                blockWeight(c, pixel), blockWeight(d, pixel));
    // Positive weights preserve constant translations, even with exposure changes.
    outputMotion[id.xy] = (a.motion * w.x + b.motion * w.y + c.motion * w.z + d.motion * w.w)
                        / dot(w, 1.0);
}
