#include "bicubic.hlsli"
#include "hdr.hlsli"
#include "guide.hlsli"

Texture2D<float4> video : register(t0);
SamplerState linearClamp : register(s0);

struct Varyings {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};

Varyings Vertex(uint index : SV_VertexID) {
    Varyings result;
    result.uv = float2((index << 1) & 2, index & 2);
    result.position = float4(result.uv.x * 2 - 1, 1 - result.uv.y * 2, 0, 1);
    return result;
}

float3 sampleVideo(float2 uv) {
    uint w, h;
    video.GetDimensions(w, h);
    float2 size = float2(w, h);
    // Avoid filtering a second time on pixel-aligned enhancement targets.
    float2 at = uv * size;
    float2 scale = float2(ddx(at.x), ddy(at.y));
    if (all(abs(scale - 1.0) < 0.001) && all(abs(frac(at) - 0.5) < 0.001))
        return video.Load(int3(int2(at), 0)).rgb;
    return saturate(bicubic(video, linearClamp, uv, size).rgb);
}

float4 Pixel(Varyings input) : SV_Target {
    return float4(sampleVideo(input.uv), 1);
}

float4 MotionColor(Varyings input) : SV_Target {
    float2 size = rcp(float2(ddx(input.uv.x), ddy(input.uv.y)));
    return sampleGuide(video, linearClamp, input.uv, round(size));
}

float4 MotionPq(Varyings input) : SV_Target {
    return pqFlowGuide(MotionColor(input).rgb);
}

float4 SdrInHdr(Varyings input) : SV_Target {
    float3 linear709 = pow(saturate(sampleVideo(input.uv)), 2.2);
    return float4(pqEncode(80.0 * mul(To2020, linear709)), 1);
}

cbuffer ContentLight : register(b0) {
    uint sourcePeak;
    uint targetPeak;
};

// Vectors point from the current frame into the previous one, in guide pixels.
float4 FlowOverlay(Varyings input) : SV_Target {
    uint gw, gh;
    video.GetDimensions(gw, gh);
    float2 size = rcp(float2(ddx(input.uv.x), ddy(input.uv.y)));
    float2 p = input.uv * size;
    float2 centre = (floor(p / 28.0) + 0.5) * 28.0;
    float2 motion = -video.SampleLevel(linearClamp, centre / size, 0).xy * size / float2(gw, gh);
    float speed = length(motion);
    float2 dir = motion / max(speed, 0.001);
    float2 delta = p - centre;
    float along = dot(delta, dir);
    float across = abs(dot(delta, float2(-dir.y, dir.x)));
    float tip = min(12.0, 3.0 + speed);
    bool shaft = along >= 0.0 && along <= tip && across <= 0.9;
    bool head = along >= tip - 3.0 && along <= tip && abs(across - (tip - along)) < 1.0;
    if (speed < 0.45 ? dot(delta,delta) > 1.0 : !(shaft || head)) discard;
    float3 rgb = speed < 0.45 ? 0.42.xxx : float3(0.12, 0.95, 0.35);
    return float4(sourcePeak ? pqEncode(150.0 * mul(To2020, rgb)) : rgb, 1);
}

// XeSS owns its generated pictures. Supply separate opaque UI and clean
// background tags from the already tone-mapped frame, in output coordinates.
Texture2D<float4> hudMap : register(t1);
float4 hudSample(float2 uv, out float2 size) {
    uint w, h;
    hudMap.GetDimensions(w,h);
    size = float2(w,h);
    return hudMap.Load(int3(min(int2(uv * size), int2(size) - 1), 0));
}

float4 HudForeground(Varyings input) : SV_Target {
    float2 size;
    if (hudSample(input.uv, size).y < 0.5) discard;
    return float4(video.Load(int3(int2(input.position.xy), 0)).rgb, 1);
}

float4 HudBackdrop(Varyings input) : SV_Target {
    float2 size;
    float4 mask = hudSample(input.uv, size);
    float2 fit = rcp(float2(ddx(input.uv.x), ddy(input.uv.y)));
    int2 p = int2(input.position.xy);
    if (mask.y == 0) return video.Load(int3(p, 0));
    int2 shift = int2(round((round(mask.zw * 255.0) - 16.0) * fit / size));
    int2 origin = int2(round(input.position.xy - fit * input.uv));
    int2 end = origin + int2(round(fit)) - 1;
    if (mask.y < 0.5) {
        // The fractional tag is present only for moving, high-frequency
        // content. Leave the actual back buffer and opaque HUD untouched.
        int2 d = max(1, int2(round(fit / size)));
        float3 center = video.Load(int3(p, 0)).rgb;
        float3 sum = video.Load(int3(clamp(p + int2(d.x,0), origin, end), 0)).rgb
                   + video.Load(int3(clamp(p - int2(d.x,0), origin, end), 0)).rgb
                   + video.Load(int3(clamp(p + int2(0,d.y), origin, end), 0)).rgb
                   + video.Load(int3(clamp(p - int2(0,d.y), origin, end), 0)).rgb;
        return float4(lerp(center, sum * 0.25, mask.y), 1);
    }
    float3 a = video.Load(int3(clamp(p - shift, origin, end), 0)).rgb;
    float3 b = video.Load(int3(clamp(p + shift, origin, end), 0)).rgb;
    return float4((a + b) * 0.5, 1);
}

float4 HdrToSdr(Varyings input) : SV_Target {
    float3 light = pqDecode(sampleVideo(input.uv));
    float y = dot(light, Luma2020);
    // Extended Reinhard with a source-dependent white point. Perform gamut
    // compression in linear light before encoding the SDR back buffer.
    float white = max(2.03, sourcePeak * 0.01);
    float gain = (1.0 + y * 0.01 / (white * white)) / (100.0 + y);
    float3 mapped = fitGamut(mul(To709, light) * gain, saturate(y * gain));
    return float4(pow(mapped, 1.0 / 2.2), 1);
}

float4 SceneToHdr(Varyings input) : SV_Target {
    // For HDR10+ with scene statistics, preserve midtones and roll highlights
    // above the knee towards the reported peak of the current HDR monitor.
    float3 pq = sampleVideo(input.uv);
    float3 nits = pqDecode(pq);
    float peak = max(max(nits.r, nits.g), nits.b);
    float knee = targetPeak * 0.70;
    float span = max(1.0, sourcePeak - knee);
    float headroom = max(1.0, targetPeak - knee);
    float t = saturate((peak - knee) / span);
    float mapped = knee + t * span / (1.0 + t * (span / headroom - 1.0));
    return float4(peak > knee ? pqEncode(nits * (mapped / max(peak, 1e-6))) : pq, 1.0);
}
