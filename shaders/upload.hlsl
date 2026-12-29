#include "hdr.hlsli"
#include "p010.hlsli"

ByteAddressBuffer inputBytes : register(t0);
RWTexture2D<float4> color : register(u0);

cbuffer Format : register(b0) {
    uint width;
    uint height;
    uint pixelFormat;
    uint fullRange;
    uint transfer; // 0 = SDR, 1 = PQ, 2 = HLG
    uint matrixId;
    uint primaries;
    uint chromaLocation;
    uint fromDecoder;
};

float readByte(uint address) {
    return (inputBytes.Load(address & ~3u) >> (8 * (address & 3))) & 255;
}

float3 sourceColor(uint2 pixel) {
    float y, cb, cr;
    if (pixelFormat >= 3 && pixelFormat <= 5) {
        uint index = pixel.y * width + pixel.x;
        uint packed;
        if (pixelFormat == 3) {
            uint address = index * 3;
            uint start = address & ~3u;
            uint shift = (address & 3u) * 8;
            packed = inputBytes.Load(start) >> shift;
            if (shift > 8) packed |= inputBytes.Load(start + 4) << (32 - shift);
        } else {
            packed = inputBytes.Load(index * 4);
        }
        return float3((packed >> 16) & 255, (packed >> 8) & 255, packed & 255) / 255;
    }
    bool p010 = pixelFormat == 6;
    [branch] if (fromDecoder) {
        y = decodedY[pixel] >> (p010 ? 6 : 0);
        float2 chroma = p010 ? decodedChroma(pixel, uint2(width, height), chromaLocation)
                            : float2(decodedUV[pixel / 2]);
        cb = chroma.x;
        cr = chroma.y;
    } else if (p010) {
        // P010 uses the high 10 bits of each little-endian 16-bit word.
        uint index = pixel.y * width + (pixel.x & ~1u);
        uint pair = inputBytes.Load(index * 2);
        y = (pair >> (6 + (pixel.x & 1u) * 16)) & 1023u;
        float2 chroma = p010Chroma(inputBytes, pixel, uint2(width, height), chromaLocation);
        cb = chroma.x;
        cr = chroma.y;
    } else if (pixelFormat == 7) {
        // Y210 packs Y0 U Y1 V into two DWORDs. Chroma is shared horizontally only.
        uint address = (pixel.y * width + (pixel.x & ~1u)) * 4;
        uint2 pair = inputBytes.Load2(address);
        y = (pair[pixel.x & 1u] >> 6) & 1023u;
        float2 uv = float2(pair >> 22);
        // Reconstruct the horizontal sample at its signalled location.
        bool centered = chromaLocation == 2;
        bool odd = (pixel.x & 1u) != 0;
        if ((odd && pixel.x + 1 < width) || (centered && !odd && pixel.x > 0)) {
            uint neighbor = odd ? address + 8 : address - 8;
            uv = lerp(uv, float2(inputBytes.Load2(neighbor) >> 22), centered ? 0.25 : 0.5);
        }
        cb = uv.x;
        cr = uv.y;
    } else if (pixelFormat != 0) {
        uint address = (pixel.y * width + (pixel.x & ~1u)) * 2;
        uint packed = inputBytes.Load(address);
        uint yOffset = pixelFormat == 2 ? 1 : 0;
        y = (packed >> (8 * (yOffset + (pixel.x & 1) * 2))) & 255;
        cb = (packed >> (8 * (1 - yOffset))) & 255;
        cr = (packed >> (8 * (3 - yOffset))) & 255;
    } else {
        uint address = width * height + (pixel.y / 2) * width + (pixel.x & ~1u);
        uint chroma = inputBytes.Load(address & ~3u) >> (8 * (address & 3u));
        y = readByte(pixel.y * width + pixel.x);
        cb = chroma & 255;
        cr = (chroma >> 8) & 255;
    }
    bool tenBit = p010 || pixelFormat == 7;
    float factor = tenBit ? 4.0 : 1.0;
    float span = tenBit ? 1023.0 : 255.0;
    y = fullRange ? y / span : (y - 16.0 * factor) / (219.0 * factor);
    float chromaRange = fullRange ? span : 224.0 * factor;
    cb = (cb - 128.0 * factor) / chromaRange;
    cr = (cr - 128.0 * factor) / chromaRange;
    // DXVA matrix 4/5 is BT.2020 NCL. Untagged HDR uses BT.2020.
    bool wide = matrixId == 4 || matrixId == 5 || (matrixId == 0 && (transfer != 0 || primaries == 9));
    float3 rgb = saturate(wide
        ? float3(y + 1.4746 * cr, y - 0.164553 * cb - 0.571353 * cr, y + 1.8814 * cb)
        : matrixId == 2 ? float3(y + 1.402 * cr, y - 0.344136 * cb - 0.714136 * cr, y + 1.772 * cb)
        : float3(y + 1.5748 * cr, y - 0.187324 * cb - 0.468124 * cr, y + 1.8556 * cb));
    if (transfer != 0) {
        // Avoid an unnecessary PQ round trip on the common HDR10 path.
        if (transfer == 2 || primaries == 2) {
            float3 nits = transfer == 2 ? hlgDecode(rgb) : pqDecode(rgb);
            if (primaries == 2) nits = mul(To2020, nits);
            rgb = pqEncode(nits);
        }
    } else if (primaries == 9) {
        float3 light = pow(rgb, 2.2);
        rgb = pow(fitGamut(mul(To709, light), dot(light, Luma2020)), 1.0 / 2.2);
    }
    return rgb;
}

[numthreads(16, 8, 1)]
void Convert(uint3 id : SV_DispatchThreadID) {
    if (id.x < width && id.y < height) color[id.xy] = float4(sourceColor(id.xy), 1);
}

#include "white_balance.hlsli"
