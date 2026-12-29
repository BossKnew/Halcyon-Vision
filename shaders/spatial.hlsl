#include "bicubic.hlsli"

cbuffer Pass : register(b0) {
    uint4 filterConstants[4];
    uint2 inputSize;
    uint2 outputSize;
};

Texture2D<float4> inputColor : register(t0);
RWTexture2D<float4> outputColor : register(u0);
SamplerState linearClamp : register(s0);

#define A_GPU 1
#define A_HLSL 1
#include "ffx_a.h"

float4 FsrEasuRF(float2 uv) { return inputColor.GatherRed(linearClamp, uv); }
float4 FsrEasuGF(float2 uv) { return inputColor.GatherGreen(linearClamp, uv); }
float4 FsrEasuBF(float2 uv) { return inputColor.GatherBlue(linearClamp, uv); }

float4 FsrRcasLoadF(int2 pixel) {
    return inputColor.Load(int3(clamp(pixel, int2(0, 0), int2(inputSize) - 1), 0));
}

void FsrRcasInputF(inout float r, inout float g, inout float b) {}

#define FSR_EASU_F 1
#define FSR_RCAS_F 1
#include "ffx_fsr1.h"

[numthreads(8, 8, 1)]
void Easu(uint3 thread : SV_DispatchThreadID) {
    if (any(thread.xy >= outputSize)) return;
    float3 color;
    FsrEasuF(color, thread.xy, filterConstants[0], filterConstants[1], filterConstants[2], filterConstants[3]);
    outputColor[thread.xy] = float4(color, 1);
}

[numthreads(8, 8, 1)]
void Rcas(uint3 thread : SV_DispatchThreadID) {
    if (any(thread.xy >= outputSize)) return;
    float3 color;
    FsrRcasF(color.r, color.g, color.b, thread.xy, filterConstants[0]);
    outputColor[thread.xy] = float4(color, 1);
}

[numthreads(8, 8, 1)]
void Bicubic(uint3 thread : SV_DispatchThreadID) {
    if (any(thread.xy >= outputSize)) return;
    float2 uv = (float2(thread.xy) + 0.5) / float2(outputSize);
    outputColor[thread.xy] = bicubic(inputColor, linearClamp, uv, float2(inputSize));
}
