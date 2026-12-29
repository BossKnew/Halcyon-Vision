// ITU-R BT.2100. All linear values are absolute cd/m². The shared HDR
// working texture stores full-range R'G'B' PQ with BT.2020 primaries.
static const float3 Luma2020 = float3(0.2627, 0.6780, 0.0593);
static const float3x3 To709 = {
     1.660491, -0.587641, -0.072850,
    -0.124550,  1.132900, -0.008349,
    -0.018151, -0.100579,  1.118730
};
static const float3x3 To2020 = {
    0.627404, 0.329283, 0.043313,
    0.069097, 0.919540, 0.011362,
    0.016391, 0.088013, 0.895595
};

float3 pqDecode(float3 code) {
    float3 p = pow(saturate(code), 32.0 / 2523.0);
    return 10000.0 * pow(max(p - 3424.0/4096.0, 0.0) / (2413.0/128.0 - 2392.0/128.0 * p), 16384.0/2610.0);
}

float3 pqEncode(float3 nits) {
    float3 p = pow(saturate(nits * .0001), 2610.0/16384.0);
    return pow((3424.0/4096.0 + 2413.0/128.0 * p) / (1.0 + 2392.0/128.0 * p), 2523.0/32.0);
}

// Invert the HLG OETF then apply the luminance-dependent reference OOTF.
// A 1000-nit reference display uses system gamma 1.2 (75% HLG ≈ 203 nits).
float3 hlgDecode(float3 v) {
    float3 low = v * v / 3.0;
    float3 high = (exp((v - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
    float3 scene = lerp(low, high, step(0.5, v));
    return 1000.0 * scene * pow(max(dot(scene, Luma2020), 0.0), 0.2);
}

// Motion-only input for 8-bit optical flow providers. Use a fixed curve on
// perceptual codes so display or HDR10+ peak changes cannot create motion.
// This auxiliary image never feeds the display or VFG.
float4 pqFlowGuide(float3 pq) {
    float y = saturate(dot(pq, Luma2020));
    float value = 1.5 * y / (1.0 + 0.5 * y);
    return float4(value.xxx, 1);
}

// Fit to the target gamut by reducing chroma towards neutral luminance.
float3 fitGamut(float3 rgb, float luma) {
    float3 d = rgb - luma;
    float above = max(max(d.r, d.g), d.b);
    float below = -min(min(d.r, d.g), d.b);
    float scale = min((1.0 - luma) / max(above, 1e-6), luma / max(below, 1e-6));
    return saturate(luma + d * saturate(scale));
}
