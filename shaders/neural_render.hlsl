#include "hdr.hlsli"
#include "guide.hlsli"

Texture2D<float4> original : register(t0);
Texture2D<float2> flow : register(t1);
Texture2D<float4> modelInput : register(t2);
Texture2D<float4> modelOutput : register(t3);
RWTexture2D<float4> target : register(u0);
RWTexture2D<float2> modelMotion : register(u1);
SamplerState linearClamp : register(s0);
cbuffer Frame : register(b0) { uint w, h, hdr, hasFlow; };

// A bounded SDR proxy gives the model a regular color image even for PQ and
// HLG sources. The original BT.2020 highlights stay in the full-size texture.
float3 proxy(float3 pq) {
    float3 nits = max(mul(To709, pqDecode(pq)), 0);
    return pow(nits / (nits + 203.0), 1.0 / 2.2);
}

void writeColor(uint2 pixel, float2 uv) {
    float3 rgb = sampleGuide(original, linearClamp, uv, float2(w, h)).rgb;
    target[pixel] = float4(hdr ? proxy(rgb) : rgb, 1);
}

[numthreads(16, 8, 1)]
void PrepareColor(uint3 id : SV_DispatchThreadID) {
    if (id.x >= w || id.y >= h) return;
    writeColor(id.xy, (id.xy + 0.5) / float2(w, h));
}

[numthreads(16, 8, 1)]
void Prepare(uint3 id : SV_DispatchThreadID) {
    if (id.x >= w || id.y >= h) return;
    float2 size = float2(w, h), uv = (id.xy + 0.5) / size;
    writeColor(id.xy, uv);
    float2 mv = 0;
    if (hasFlow) {
        uint gw, gh;
        flow.GetDimensions(gw, gh);
        mv = flow.SampleLevel(linearClamp, uv, 0) * size / float2(gw, gh);
    }
    modelMotion[id.xy] = mv;
}

[numthreads(16, 8, 1)]
void Composite(uint3 id : SV_DispatchThreadID) {
    if (id.x >= w || id.y >= h) return;
    float2 uv = (id.xy + 0.5) / float2(w, h);
    float3 source = original.Load(int3(id.xy, 0)).rgb;
    float3 before = modelInput.SampleLevel(linearClamp, uv, 0).rgb;
    float3 after = modelOutput.SampleLevel(linearClamp, uv, 0).rgb;
    float3 result = saturate(source + after - before);
    if (hdr) {
        // Apply the model's linear-light change at SDR white. Preserve absolute
        // brightness and wide-gamut color when the model returns its input.
        float3 diff = pow(saturate(after), 2.2) - pow(saturate(before), 2.2);
        result = pqEncode(max(0, pqDecode(source) + 203.0 * mul(To2020, diff)));
    }
    target[id.xy] = float4(result, 1);
}
