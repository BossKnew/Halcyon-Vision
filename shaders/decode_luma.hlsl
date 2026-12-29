// Match video::compare on the *visible* image, ignoring codec padding.
Texture2D<uint> plane : register(t0);
RWByteAddressBuffer outputBytes : register(u0);
cbuffer Grid : register(b0) { uint columns, count, shift; }

[numthreads(64, 1, 1)]
void SampleLuma(uint3 tid : SV_DispatchThreadID) {
    uint first = tid.x * 4;
    if (first >= count) return;
    uint packed = 0;
    [unroll] for (uint j = 0; j < 4; ++j) {
        uint i = first + j;
        if (i < count) {
            uint2 pos = 8 + 24 * uint2(i % columns, i / columns);
            packed |= (plane.Load(int3(pos, 0)) >> shift) << (8 * j);
        }
    }
    outputBytes.Store(first, packed);
}
