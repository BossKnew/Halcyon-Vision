#include "hdr.hlsli"
#include "p010.hlsli"

// Profile 5 base-layer samples are full-range IPT-PQ. The frame's validated
// RPU curves, offsets and matrices follow the tightly packed P010 planes.
ByteAddressBuffer src : register(t0);
RWTexture2D<float4> color : register(u0);
cbuffer Format : register(b0) {
    uint width : packoffset(c0.x);
    uint height : packoffset(c0.y);
    uint chromaLocation : packoffset(c1.w);
    uint fromDecoder : packoffset(c2.x);
};

float3 transform(uint address, float3 v) {
    return float3(dot(asfloat(src.Load3(address)), v),
                  dot(asfloat(src.Load3(address + 12)), v),
                  dot(asfloat(src.Load3(address + 24)), v));
}

float reshape(uint curve, float value, float3 signal) {
    float3 info = asfloat(src.Load3(curve));
    uint piece = curve + 16;
    [loop] for (uint i = 1; i < (uint)info.z; ++i) {
        if (value < asfloat(src.Load(piece + 96))) break;
        piece += 96;
    }
    uint order = (uint)asfloat(src.Load(piece + 4));
    float result = asfloat(src.Load(piece + 8));
    if (!order) {
        float2 coeff = asfloat(src.Load2(piece + 12));
        result += value * (coeff.x + value * coeff.y);
    } else {
        // Mixed-order regression uses powers of all seven component products.
        float4 products = float4(signal.x * signal.y, signal.x * signal.z,
                                 signal.y * signal.z, signal.x * signal.y * signal.z);
        float3 a = signal;
        float4 b = products;
        [loop] for (uint j = 0; j < order; ++j) {
            uint weights = piece + 12 + 28 * j;
            result += dot(a, asfloat(src.Load3(weights))) + dot(b, asfloat(src.Load4(weights + 12)));
            a *= signal;
            b *= products;
        }
    }
    return clamp(result, info.x, info.y);
}

float3 sourceColor(uint2 id) {
    float3 ipt;
    [branch] if (fromDecoder) {
        ipt = float3(decodedY[id] >> 6, decodedChroma(id, uint2(width, height), chromaLocation));
    } else {
        uint x = id.x & ~1u;
        uint pair = src.Load((width * id.y + x) * 2);
        ipt = float3((pair >> (6 + (id.x & 1u) * 16)) & 1023u,
                     p010Chroma(src, id, uint2(width, height), chromaLocation));
    }
    ipt /= 1023.0;
    uint base = fromDecoder ? 0 : width * height * 3;
    float3 mapped;
    [unroll] for (uint c = 0; c < 3; ++c)
        mapped[c] = reshape(base + 84 + c * 784, ipt[c], ipt);
    float3 pq = transform(base + 12, mapped - asfloat(src.Load3(base)));
    float3 lms = transform(base + 48, pqDecode(pq));
    // Inverse Hunt-Pointer-Estevez transform for BT.2020 without crosstalk.
    const float3x3 toRgb = {
         3.06439677, -2.16596123,  0.10155741,
        -0.65613131,  1.78556941, -0.12943951,
         0.01736063, -0.04724453,  1.02988947
    };
    return pqEncode(mul(toRgb, lms));
}

[numthreads(16, 8, 1)]
void ConvertDovi(uint3 id : SV_DispatchThreadID) {
    if (id.x < width && id.y < height) color[id.xy] = float4(sourceColor(id.xy), 1);
}

static const uint transfer = 1; // The mapped Profile 5 source is BT.2020 PQ.
#include "white_balance.hlsli"
