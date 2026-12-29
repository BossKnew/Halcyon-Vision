// Separable Catmull-Rom reconstruction. Coordinates refer to texel centres.
// Collapse the positive inner pair into one linear fetch per axis.
float4 cubicWeights(float t) {
    float t2 = t * t, t3 = t2 * t;
    return float4(-0.5 * t + t2 - 0.5 * t3, 1.0 - 2.5 * t2 + 1.5 * t3,
                  0.5 * t + 2.0 * t2 - 1.5 * t3, -0.5 * t2 + 0.5 * t3);
}

float4 bicubic(Texture2D<float4> tex, SamplerState edge, float2 uv, float2 size) {
    float2 pixel = uv * size - 0.5;
    float2 base = floor(pixel);
    float2 f = pixel - base;
    float4 wx = cubicWeights(f.x), wy = cubicWeights(f.y);
    float3 cx = float3(wx.x, wx.y + wx.z, wx.w);
    float3 cy = float3(wy.x, wy.y + wy.z, wy.w);
    float3 x = (base.x + float3(-0.5, 0.5 + wx.z / cx.y, 2.5)) / size.x;
    float3 y = (base.y + float3(-0.5, 0.5 + wy.z / cy.y, 2.5)) / size.y;
    float4 value = 0;
    [unroll] for (int j = 0; j < 3; ++j) {
        float4 row = 0;
        [unroll] for (int i = 0; i < 3; ++i)
            row += cx[i] * tex.SampleLevel(edge, float2(x[i], y[j]), 0);
        value += cy[j] * row;
    }
    return value;
}
