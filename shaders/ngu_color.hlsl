#include "bicubic.hlsli"

cbuffer Size : register(b0) {
    int2 inputSize;
    int2 outputSize;
};

Texture2D<float4> color : register(t2);
SamplerState linearClamp : register(s0);
RWStructuredBuffer<float> luma : register(u0);
StructuredBuffer<float> enhanced : register(t1);
RWTexture2D<float4> outputColor : register(u1);

float y709(float3 rgb) { return dot(rgb, float3(0.2126, 0.7152, 0.0722)); }

[numthreads(16, 8, 1)]
void Extract(uint3 id : SV_DispatchThreadID) {
    int2 p = int2(id.xy);
    if (any(p >= inputSize)) return;
    luma[p.x + p.y * inputSize.x] = y709(color.Load(int3(p, 0)).rgb);
}

float sampleY(float2 uv, int2 dst) {
    int2 size = 2 * inputSize;
    if (all(outputSize == size)) return enhanced[dst.x + dst.y * size.x];
    float2 pixel = uv * float2(size) - 0.5;
    int2 base = int2(floor(pixel)) - 1;
    float4 wx = cubicWeights(frac(pixel.x)), wy = cubicWeights(frac(pixel.y));
    float value = 0.0;
    [unroll] for (int j = 0; j < 4; ++j) {
        float row = 0.0;
        [unroll] for (int i = 0; i < 4; ++i) {
            int2 p = clamp(base + int2(i, j), 0, size - 1);
            row += wx[i] * enhanced[p.x + p.y * size.x];
        }
        value += wy[j] * row;
    }
    return value;
}

[numthreads(16, 8, 1)]
void Combine(uint3 id : SV_DispatchThreadID) {
    int2 p = int2(id.xy);
    if (any(p >= outputSize)) return;
    float2 uv = (float2(p) + 0.5) / float2(outputSize);
    // The last NGU pass can have a larger input than the original color.
    // Resample chroma once, at the same centre as the final bicubic luma.
    uint2 sourceSize;
    color.GetDimensions(sourceSize.x, sourceSize.y);
    float3 rgb = bicubic(color, linearClamp, uv, float2(sourceSize)).rgb;
    outputColor[p] = float4(saturate(rgb + (sampleY(uv, p) - y709(rgb))), 1.0);
}
