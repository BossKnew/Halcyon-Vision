// Standard and Sharp native 2x graphs. CI, CO and MIXED are compile-time
// shapes. All trained parameters are supplied in a runtime constant buffer.
cbuffer Size : register(b0) { int2 size; };
cbuffer Kernel : register(b1) { float4 params[1024]; };
StructuredBuffer<float> luma : register(t0);
#if MIXED
#define Feature half4
#else
#define Feature float4
#endif
StructuredBuffer<Feature> source : register(t1);

uint address(int2 p) {
    p = clamp(p, 0, size - 1);
    return p.x + p.y * size.x;
}

#if CO > 1
RWStructuredBuffer<Feature> result : register(u0);
#define GROUPS (CO / 4)

// Interleave outgoing channels in groups of four. Each spatial tap uses
// FP32 accumulators even when feature maps are stored at half precision.
[numthreads(16, 8, 1)]
void CS(uint3 id : SV_DispatchThreadID) {
    int2 p = int2(id.xy);
    if (any(p >= size)) return;
    float4 sum[GROUPS];
    [unroll] for (int g = 0; g < GROUPS; ++g) sum[g] = params[g];
    [unroll] for (int tap = 0; tap < 9; ++tap) {
        uint idx = address(p + int2(tap % 3, tap / 3) - 1);
#if CI == 1
        float a = luma[idx];
        [unroll] for (int g = 0; g < GROUPS; ++g)
            sum[g] = mad(a, params[(1 + tap) * GROUPS + g], sum[g]);
#else
        [unroll] for (int k = 0; k < CI / 4; ++k) {
            float4 a = (float4)source[idx + k * size.x * size.y];
            [unroll] for (int j = 0; j < 4; ++j) {
                int base = (1 + tap * CI + k * 4 + j) * GROUPS;
                [unroll] for (int g = 0; g < GROUPS; ++g)
                    sum[g] = mad(a[j], params[base + g], sum[g]);
            }
        }
#endif
    }
    [unroll] for (int g = 0; g < GROUPS; ++g)
        result[p.x + size.x * (p.y + g * size.y)] = (Feature)max(sum[g], sum[g] * 0.1);
}
#else
RWStructuredBuffer<float> result : register(u0);

// Fixed 2x reconstruction baseline from NGU-ce. Do not clamp overshoot
// before adding the residual and reassembling the final RGB pixel.
float4 phase(int parity) {
    return parity ? float4(-.084375, .871875, .240625, -.028125)
                  : float4(-.028125, .240625, .871875, -.084375);
}

float baseline(int2 pixel) {
    int2 start = pixel / 2 - 2 + (pixel & 1);
    float4 a = phase(pixel.x & 1), b = phase(pixel.y & 1);
    float v = 0;
    [unroll] for (int j = 0; j < 4; ++j) {
        float row = 0;
        [unroll] for (int i = 0; i < 4; ++i)
            row += a[i] * luma[address(start + int2(i, j))];
        v += b[j] * row;
    }
    return v;
}

[numthreads(16, 8, 1)]
void CS(uint3 id : SV_DispatchThreadID) {
    int2 p = int2(id.xy);
    if (any(p > size)) return;
    float4 sum = params[0];
    [unroll] for (int k = 0; k < CI / 4; ++k) {
        float4 a[4];
        [unroll] for (int t = 0; t < 4; ++t)
            a[t] = (float4)source[address(p - int2(t % 2, t / 2)) + k * size.x * size.y];
        [unroll] for (int j = 0; j < 4; ++j)
            [unroll] for (int t = 0; t < 4; ++t)
                sum = mad(a[t][j], params[1 + (k * 4 + j) * 4 + t], sum);
    }
    // Each invocation emits four phases of the stride-2 transposed convolution.
    [unroll] for (int lane = 0; lane < 4; ++lane) {
        int2 q = 2 * p - 1 + int2(lane % 2, lane / 2);
        if (all(q >= 0) && all(q < 2 * size))
            result[q.x + q.y * 2 * size.x] = baseline(q) + sum[lane];
    }
}
#endif
