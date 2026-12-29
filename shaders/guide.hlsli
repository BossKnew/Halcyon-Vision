// A native or half-size guide fits one bilinear footprint. At quarter size,
// average four such footprints, including the full extent of odd-sized inputs.
float4 sampleGuide(Texture2D<float4> source, SamplerState filtering, float2 uv, float2 size) {
    uint w, h;
    source.GetDimensions(w, h);
    if (w <= 2 * size.x && h <= 2 * size.y) return source.SampleLevel(filtering, uv, 0);
    float2 d = 0.25 / size;
    return 0.25 * (source.SampleLevel(filtering, uv - d, 0) +
                   source.SampleLevel(filtering, uv + d, 0) +
                   source.SampleLevel(filtering, uv + float2(d.x, -d.y), 0) +
                   source.SampleLevel(filtering, uv + float2(-d.x, d.y), 0));
}
