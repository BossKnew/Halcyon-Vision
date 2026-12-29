// The two real pictures and the generated picture are already in the same
// encoding. Compare distributions, never copy an unwarped source pixel into
// moving scenery. Work in perceptual codes, with smaller bounds for PQ.
Texture2D<float4> sourceA : register(t0);
Texture2D<float4> sourceB : register(t1);
Texture2D<float4> generated : register(t2);
RWTexture2D<float4> result : register(u0);

cbuffer Options : register(b0) {
    uint2 extent;
    uint modes;
    uint history;
    float phase;
    uint isPQ;
};

// A two-pixel apron lets adjacent groups compute identical sliding windows
// at their boundary. The three luminance channels share the same weights.
groupshared float4 samples[12][20];
groupshared float4 rows[12][16];
groupshared float3 squares[12][16];

float luma(float3 rgb) {
    return dot(rgb, isPQ ? float3(0.2627,0.6780,0.0593) : float3(0.2126,0.7152,0.0722));
}

// Only recover contrast for repeated high-frequency detail. An isolated
// moving outline can have very high variance in both real pictures but
// should keep its interpolated shape and luminance.
float2 repetition(float2 a,float2 b,float2 c,float2 d,float2 e) {
    float2 left  = max(0,abs(a-b)-abs(a-c));
    float2 right = max(0,abs(e-d)-abs(e-c));
    float2 middle = max(0,abs(b-c)-abs(b-d));
    return max(min(left,right),min(middle,max(left,right)));
}

[numthreads(16,8,1)]
void Stabilize(uint2 id : SV_DispatchThreadID, uint2 local : SV_GroupThreadID, uint lane : SV_GroupIndex) {
    const float kernel[5] = {0.0625, 0.25, 0.375, 0.25, 0.0625};
    int2 origin = int2(id - local) - 2;
    float4 pixel = generated[min(id, extent - 1)];
    for (uint i = lane; i < 240; i += 128) {
        int2 pos = int2(i % 20, i / 20);
        int2 p = clamp(origin + pos, 0, int2(extent) - 1);
        float a = luma(sourceA[p].rgb), b = luma(sourceB[p].rgb);
        samples[pos.y][pos.x] = float4(a, b, luma(generated[p].rgb), abs(a-b));
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint y = local.y; y < 12; y += 8) {
        float4 sum = 0;
        float3 sq = 0;
        [unroll] for (uint x = 0; x < 5; ++x) {
            float4 s = samples[y][local.x + x];
            sum += kernel[x] * s;
            sq += kernel[x] * (s.xyz * s.xyz);
        }
        rows[y][local.x] = sum;
        squares[y][local.x] = sq;
    }
    GroupMemoryBarrierWithGroupSync();
    if (any(id >= extent)) return;

    float4 mean = 0;
    float3 second = 0;
    [unroll] for (uint j = 0; j < 5; ++j) {
        mean += kernel[j] * rows[local.y + j][local.x];
        second += kernel[j] * squares[local.y + j][local.x];
    }
    float3 deviation = sqrt(max(0.0, second - mean.xyz * mean.xyz));
    float scale = isPQ ? 0.48 : 1.0;
    float textureLevel = min(deviation.x, deviation.y);
    // A moving silhouette, uniform fade or reveal is not a patch of texture.
    // Suppress the filter when the sources disagree at the larger scale.
    float activity = smoothstep(0.012 * scale, 0.065 * scale, mean.w);
    float textureGate = smoothstep(0.014 * scale, 0.055 * scale, textureLevel);
    float tolerance = 0.020 * scale + 0.65 * textureLevel;
    float agreement = 1.0 - smoothstep(tolerance, 2.0 * tolerance, abs(mean.x - mean.y));
    float target = lerp(mean.x, mean.y, phase);
    float error = target - mean.z;
    float trust = 1.0 - smoothstep(0.055 * scale, 0.14 * scale, abs(error));
    float weight = activity * textureGate * agreement * trust * (4.0 * phase * (1.0 - phase));
    if (weight > 0) {
        uint x=local.x+2, y=local.y+2;
        float2 row = repetition(samples[y][x-2].xy,samples[y][x-1].xy,samples[y][x].xy,
                                samples[y][x+1].xy,samples[y][x+2].xy);
        float2 col = repetition(samples[y-2][x].xy,samples[y-1][x].xy,samples[y][x].xy,
                                samples[y+1][x].xy,samples[y+2][x].xy);
        weight *= smoothstep(0.015*scale,0.07*scale,max(min(row.x,row.y),min(col.x,col.y)));
    }
    if (weight <= 0) {
        result[id] = pixel;
        return;
    }

    // Recover contrast only from detail that survived synthesis. Limit both
    // gain and offset, including on near-flat, clipped or saturated output.
    float desired = lerp(deviation.x, deviation.y, phase);
    float gain = clamp((desired - deviation.z) / max(deviation.z, 0.025 * scale), -0.20, 0.45);
    float detail = luma(pixel.rgb) - mean.z;
    float contrast = clamp(detail * gain, -0.035 * scale, 0.035 * scale);
    // A blurred alternating pattern can keep its code mean yet lose light.
    // Estimate that loss from variance after the contrast correction. A
    // limited local slope avoids reconstructing high-contrast HDR highlights.
    float restored = deviation.z * (1.0 + 0.8 * gain);
    float lost = max(0.0, lerp(deviation.x * deviation.x, deviation.y * deviation.y, phase) - restored * restored);
    float lift = min(0.024 * scale, lost * (isPQ ? 3.0 : 0.55 / max(target, 0.18)));
    float offset = clamp(error + lift, -0.028 * scale, 0.028 * scale);
    float correction = weight * (0.85 * offset + 0.8 * contrast);
    float lo = min(pixel.r, min(pixel.g, pixel.b));
    float hi = max(pixel.r, max(pixel.g, pixel.b));
    result[id] = float4(pixel.rgb + clamp(correction, -lo, 1.0 - hi), pixel.a);
}
