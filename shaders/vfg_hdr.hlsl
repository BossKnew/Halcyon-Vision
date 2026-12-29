// Both Halcyon's HDR texture and VFG use full-range BT.2020 PQ. Only
// change storage here. Timing, scene mapping and display conversion happen
// separately. NVVideoEffects accepts interleaved RGB10A2 in a P32 word.
cbuffer Layout : register(b0) {
    uint width, height, pitch;
};

Texture2D<float4> original : register(t0);
RWByteAddressBuffer packedInput : register(u0);

[numthreads(16, 8, 1)]
void PackPq(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) return;
    uint3 rgb = (uint3)round(saturate(original[id.xy].rgb) * 1023.0);
    packedInput.Store(id.y * pitch + 4 * id.x, rgb.r | (rgb.g << 10) | (rgb.b << 20) | 0xc0000000u);
}

ByteAddressBuffer packedOutput : register(t0);
RWTexture2D<float4> generated : register(u0);

[numthreads(16, 8, 1)]
void UnpackPq(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) return;
    uint value = packedOutput.Load(id.y * pitch + 4 * id.x);
    uint3 rgb = uint3(value, value >> 10, value >> 20) & 1023u;
    generated[id.xy] = float4(rgb / 1023.0, 1.0);
}
