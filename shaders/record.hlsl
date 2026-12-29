// One thread packs 4x2 RGB pixels into two Y words and one interleaved UV word.
// The destination is a linear NV12 buffer, independent of swap-chain scaling.
#include "bicubic.hlsli"
#include "hdr.hlsli"
Texture2D<float4> inputImage : register(t0);
RWByteAddressBuffer result : register(u0);
SamplerState edge : register(s0);
cbuffer Output : register(b0) { uint width, height, stride, peak; }

float hable(float x) {
    return (x * (0.15 * x + 0.05) + 0.004) / (x * (0.15 * x + 0.50) + 0.06) - 0.02 / 0.30;
}
float3 sdr(float3 encoded) {
    if (!peak) return saturate(encoded);
    float3 light = max(mul(To709, pqDecode(encoded)) * 0.01, 0.0);
    float l = max(1e-6,max(light.r,max(light.g,light.b)));
    float3 v = saturate(light * hable(l) / (l * hable(max(1.0, peak * .01))));
    return lerp(4.5 * v, 1.099 * pow(v, .45) - .099, step(.018, v));
}
float3 fetch(int2 p, float2 size, float2 fit) {
    float2 uv = (p + .5 - float2(width,height)*.5) / fit + .5;
    if (any(uv<0) || any(uv>=1)) return 0;
    if (all(size == float2(width,height))) return sdr(inputImage.Load(int3(p,0)).rgb);
    if (!peak) return saturate(bicubic(inputImage,edge,uv,size).rgb);
    // Apply nonlinear tone mapping before filtering the RGB values.
    float2 pos = uv * size - .5;
    int2 base = int2(floor(pos));
    float4 wx = cubicWeights(frac(pos.x)), wy = cubicWeights(frac(pos.y));
    float3 value = 0;
    [unroll] for (int j=0;j<4;++j) [unroll] for (int i=0;i<4;++i) {
        int2 at = clamp(base+int2(i-1,j-1),0,int2(size)-1);
        value += wx[i]*wy[j]*sdr(inputImage.Load(int3(at,0)).rgb);
    }
    return saturate(value);
}
[numthreads(8,8,1)]
void Pack(uint3 thread : SV_DispatchThreadID) {
    uint2 at = thread.xy*uint2(4,2);
    if (at.x>=width || at.y>=height) return;
    uint w,h; inputImage.GetDimensions(w,h);
    float2 size=float2(w,h), fit=size*min(float(width)/w,float(height)/h);
    if (all(abs(fit-float2(width,height))<2.1)) fit=float2(width,height);
    uint y0=0,y1=0,uv=0;
    [unroll] for(int c=0;c<2;++c) {
        float3 avg=0;
        [unroll] for(int x=0;x<2;++x) {
            int2 p = int2(at)+int2(2*c+x,0);
            float3 a=fetch(p,size,fit), b=fetch(p+int2(0,1),size,fit);
            float3 y=float3(.2126,.7152,.0722)*219.;
            y0 |= uint(round(dot(a,y)+16))<<(8*(2*c+x));
            y1 |= uint(round(dot(b,y)+16))<<(8*(2*c+x));
            avg+=(a+b)*.25;
        }
        float lum=dot(avg,float3(.2126,.7152,.0722));
        uint u=uint(round((avg.b-lum)*112./.9278+128));
        uint v=uint(round((avg.r-lum)*112./.7874+128));
        uv|=(u|(v<<8))<<(c*16);
    }
    result.Store(at.y*stride+at.x,y0);
    result.Store((at.y+1)*stride+at.x,y1);
    result.Store((height+at.y/2)*stride+at.x,uv);
}
