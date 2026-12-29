// Chroma locations follow AVChromaLocation. Untagged progressive video
// defaults to MPEG-2 (left, vertically centered). Clamp before reading so
// the last row can never read into the P5 reshaping data.
float2 unpackUV(uint uv) {
    return float2((uv >> 6) & 1023u, uv >> 22);
}

// The two plane views use integer formats, preserving all 10 bits.
Texture2D<uint> decodedY : register(t2);
Texture2D<uint2> decodedUV : register(t3);

float2 chromaGrid(uint2 id, uint2 size, uint location) {
    float2 offset = float2(location == 2 || location == 4 || location == 6 ? 0.5 : 0.0,
                           location == 3 || location == 4 ? 0.0 : (location == 5 || location == 6 ? 1.0 : 0.5));
    uint2 limit = size / 2 - 1;
    return clamp((float2(id) - offset) * 0.5, 0.0, float2(limit));
}

float2 decodedChroma(uint2 id, uint2 size, uint location) {
    float2 q = chromaGrid(id, size, location);
    uint2 a = uint2(q), b = min(a + 1, size / 2 - 1);
    float2 f = frac(q);
    float2 t = lerp(float2(decodedUV[a] >> 6), float2(decodedUV[uint2(b.x, a.y)] >> 6), f.x);
    float2 u = lerp(float2(decodedUV[uint2(a.x, b.y)] >> 6), float2(decodedUV[b] >> 6), f.x);
    return lerp(t, u, f.y);
}

float2 p010Chroma(ByteAddressBuffer planes, uint2 id, uint2 size, uint location) {
    uint2 limit = size / 2 - 1;
    float2 q = chromaGrid(id, size, location);
    uint2 a = uint2(q);
    uint2 b = min(a + 1, limit);
    float2 f = frac(q);
    uint top = (size.y + a.y) * size.x * 2;
    uint bottom = (size.y + b.y) * size.x * 2;
    float2 t = lerp(unpackUV(planes.Load(top + a.x * 4)), unpackUV(planes.Load(top + b.x * 4)), f.x);
    float2 u = lerp(unpackUV(planes.Load(bottom + a.x * 4)), unpackUV(planes.Load(bottom + b.x * 4)), f.x);
    return lerp(t, u, f.y);
}
