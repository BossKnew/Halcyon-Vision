// Slots 0..65 belong to legacy analysis and shared gains. 66..69 hold
// confirmed and pending tints, diagnostics and a spatial anchor.
// 80..303 are seven float4 values per region.
// Starting at 320 are two 128x64 grids, toggled only on successful uploads.
static const uint gridStart = 320;
static const uint fineStart = gridStart + 2 * 128 * 64; // 64x32 fine-scale Gray Edge samples
static const uint regionStride = 7;
static const uint regionStart = 80;
static const uint stateIndex = 66;
static const uint pendingIndex = 67;
static const uint diagnosticsIndex = 68;
static const uint anchorIndex = 69;
uint gridAddress(int2 p, uint parity) {
    p = clamp(p, int2(0, 0), int2(127, 63));
    return gridStart + parity * 8192 + p.y * 128 + p.x;
}

float4 gridSample(int2 p, uint past) {
    return balanceStats[gridAddress(p, gridParity ^ past)];
}

// Log-chromaticity is invariant to an overall change of exposure.
float2 chromaticity(float3 rgb) {
    float3 v = max(rgb, 1e-5);
    return log2(v.rb / v.g);
}

int2 displacement(uint candidate) {
    return int2(candidate % 7, candidate / 7) - 3;
}

// Search a small window independently in each region. Normalized correlation
// tolerates a global exposure shift. Reject flat tiles, even for zero motion.
float alignmentCost(int2 origin, int2 shift) {
    float2 sum = 0, square = 0;
    float product = 0;
    [loop] for (int i = 0; i < 16; ++i) {
        int2 p = origin + int2(i % 4, i / 4) * 4 + 2;
        float2 v = float2(gridSample(p, 0).w, gridSample(p + shift, 1).w);
        sum += v;
        square += v * v;
        product += v.x * v.y;
    }
    float2 variance = max(0, square - sum * sum / 16.0);
    if (min(variance.x, variance.y) < 0.12) return 2;
    float correlation = (product - sum.x * sum.y / 16.0) * rsqrt(variance.x * variance.y);
    return 1.0 - correlation + 0.001 * dot(shift, shift);
}

groupshared float costs[64];
groupshared uint bestShift;
groupshared float4 regional[13][64];

[numthreads(8, 8, 1)]
void AnalyzeSmart(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID, uint lane : SV_GroupIndex) {
    int2 origin = group.xy * 16;
    int2 p = origin + int2(local.xy) * 2;
    float4 v = gridSample(p, 0);
    float4 right = gridSample(p + int2(1, 0), 0);
    float4 down = gridSample(p + int2(0, 1), 0);
    float3 rgb = v.rgb;
    float y = exp2(v.w);
    float2 c = chromaticity(rgb);
    float weight = sampleWeight(rgb);
    float broad = weight * (1 - smoothstep(0.85, 1.65, length(c)));
    float localWeight = min(weight, min(sampleWeight(right.rgb), sampleWeight(down.rgb)));
    float3 dx = right.rgb - rgb, dy = down.rgb - rgb;
    float3 gradient = sqrt(dx * dx + dy * dy);
    float edge = localWeight * smoothstep(0.002, 0.015, maximum(gradient));
    // Grayness Index approximation: prefer an achromatic spatial gradient
    // with measurable contrast, not simply the pixels nearest RGB gray.
    float2 dcx = chromaticity(right.rgb) - c, dcy = chromaticity(down.rgb) - c;
    float2 dyLog = float2(right.w, down.w) - v.w;
    float energy = dot(dyLog, dyLog);
    float index = (dot(dcx, dcx) + dot(dcy, dcy)) / max(energy, 0.0025);
    float gray = localWeight * smoothstep(0.001, 0.020, energy) / (1.0 + 10.0 * index);
    gray *= 1.0 - smoothstep(0.82, 1.35, length(c));
    float3 cube = rgb * rgb * rgb;
    regional[0][lane] = broad * float4(rgb, 1);
    regional[1][lane] = weight * float4(cube * cube, 1);
    regional[2][lane] = edge * float4(gradient, 1);
    regional[3][lane] = gray * float4(c, dot(c, c), 1);
    regional[4][lane] = float4(broad * y, broad * y * y, broad, 0);
    float4 fine = 0;
    if (balanceMode == 5) fine = balanceStats[fineStart + (p.y / 2) * 64 + (p.x / 2)];
    regional[6][lane] = fine;

    float4 change = 0;
    if (trackPrevious != 0) {
        if (lane < 49) costs[lane] = alignmentCost(origin, displacement(lane));
        GroupMemoryBarrierWithGroupSync();
        if (lane == 0) {
            uint best = 24;
            [loop] for (uint j = 0; j < 49; ++j) if (costs[j] < costs[best]) best = j;
            bestShift = best;
        }
        GroupMemoryBarrierWithGroupSync();
        int2 q = p + displacement(bestShift);
        float4 old = gridSample(q, 1);
        float2 delta = c - chromaticity(old.rgb);
        // Colored materials carry reliable differences even when they are
        // poor white references. Require all channels above noise in both
        // frames, reject clipping and retain motion / disocclusion tests.
        float lo = min(minimum(v.rgb), minimum(old.rgb));
        float hi = max(maximum(v.rgb), maximum(old.rgb));
        float pairWeight = smoothstep(0.003, 0.015, lo)
            * (1 - smoothstep(transfer ? 1.5 : 0.91, transfer ? 3.0 : 0.99, hi));
        float valid = pairWeight * (1 - smoothstep(0.04, 0.18, costs[bestShift]))
            * (1 - smoothstep(0.32, 0.85, abs(v.w - old.w)));
        if (any(q < 0) || any(q >= int2(128, 64)) || length(delta) > 1.6) valid = 0;
        change = valid * float4(delta, dot(delta, delta), 1);
    }
    regional[5][lane] = change;
    GroupMemoryBarrierWithGroupSync();
    [unroll] for (uint step = 32; step != 0; step >>= 1) {
        if (lane < step) {
            [unroll] for (uint k = 0; k < regionStride; ++k) regional[k][lane] += regional[k][lane + step];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (lane < regionStride) balanceStats[regionStart + (group.y * 8 + group.x) * regionStride + lane] = regional[lane][0];
}

// A vote's weight depends on usable area, local contrast, and agreement
// between estimators. Cap the influence of any one bright region.
float agreement(float2 a, float2 b) {
    float2 d = a - b;
    return rcp(1.0 + 9.0 * dot(d, d));
}

float3 regionVote(uint base) {
    float4 world = balanceStats[base], bright = balanceStats[base + 1];
    float4 edges = balanceStats[base + 2], gray = balanceStats[base + 3];
    float4 stats = balanceStats[base + 4];
    float mean = stats.x / max(stats.z, 1e-5);
    float contrast = sqrt(max(0, stats.y / max(stats.z, 1e-5) - mean * mean)) / max(mean, 1e-5);
    float support = smoothstep(3, 26, stats.z) * smoothstep(0.035, 0.22, contrast);
    float2 gi = gray.xy / max(gray.w, 1e-5);
    float noise = max(0, gray.z / max(gray.w, 1e-5) - dot(gi, gi));
    float reliability = smoothstep(0.6, 9, gray.w) / (1 + 5 * noise);

    float2 gw = chromaticity(world.rgb);
    float2 sg = chromaticity(bright.rgb / max(bright.w, 1e-5)) / 6;
    float2 ge = chromaticity(edges.rgb);
    float edgeSupport = smoothstep(2, 20, edges.w);
    float2 anchor = lerp((gw + sg + ge * edgeSupport) / (2 + edgeSupport), gi, reliability);
    float a = 0.75 * agreement(gw, anchor);
    float b = agreement(sg, anchor) * smoothstep(0.025, 0.15, mean);
    float d = edgeSupport * agreement(ge, anchor);
    float g = 2.5 * reliability;
    float2 estimate = (a * gw + b * sg + d * ge + g * gi) / max(a + b + d + g, 1e-5);
    float confidence = support * smoothstep(0.4, 2.6, a + b + d + g);
    return float3(estimate, confidence * (1 - smoothstep(0.88, 1.40, length(estimate))));
}

// Large edges span several objects. The fine estimate is independent of the
// 128x64 grid, and is checked against both alternating sets of regions.
float greenEdgeBlend(float2 highlights, float2 coarse, float4 even, float4 oddStats,
                     float4 greenAreas, float contrast, out float2 estimate) {
    float2 fine = chromaticity(even.rgb + oddStats.rgb);
    float2 detail = lerp(fine, coarse, 0.25);
    float spread = length(chromaticity(even.rgb) - chromaticity(oddStats.rgb));
    float votes = dot(greenAreas, 1.0);
    float coverage = dot(saturate(greenAreas), 1.0);
    float direction = smoothstep(0.035, 0.17, -max(detail.x, detail.y))
        * (1 - smoothstep(0.05, 0.33, highlights.x)) * smoothstep(0.06, 0.28, -highlights.y);
    float reliable = smoothstep(1.3, 5.5, votes) * smoothstep(1.0, 2.55, coverage)
        * smoothstep(12, 64, min(even.w, oddStats.w)) * smoothstep(0.04, 0.19, contrast)
        * (1 - 0.7 * smoothstep(0.14, 0.60, spread))
        * (1 - smoothstep(0.25, 0.65, length(fine - coarse)));

    // Foliage over a yellow cast can have much stronger edges than the
    // pavement. Reconcile each channel with its own highlight measurement.
    float conflict = smoothstep(0.035, 0.22, length(detail - highlights) + length(fine - coarse));
    estimate = lerp(detail, highlights, 0.4 * conflict);
    float blend = 0.93 * direction * reliable;

    // A reliable blue deficit on its own says nothing about missing red.
    float2 a = chromaticity(even.rgb), b = chromaticity(oddStats.rgb);
    float blueEdge = smoothstep(0.12, 0.34, -max(coarse.y, max(a.y, b.y)));
    float greenLight = smoothstep(0.05, 0.15, -max(highlights.x, highlights.y));
    float partial = 0.85 * greenLight * blueEdge * smoothstep(8, 48, min(even.w, oddStats.w))
        * (1 - smoothstep(0.18, 0.55, abs(a.y - b.y))) * smoothstep(0.05, 0.2, contrast)
        * (1 - smoothstep(0.25, 0.55, detail.x)) * (1 - smoothstep(150, 380, even.w + oddStats.w));
    if (partial > blend) {
        estimate = lerp(estimate, float2(highlights.x, detail.y), 1 - blend / partial);
        blend = partial;
    }
    return blend;
}

// 0 = uncertain or other tint, 1 = yellow, 2 = green, 3 = neutral.
uint tintState(float2 c) {
    if (length(c) < 0.09) return 3;
    if (max(c.x, c.y) < -0.08 && c.x < c.y * 0.32) return 2;
    if (c.y < -0.10 && c.x > c.y * 0.32 && c.x < -c.y * 0.85) return 1;
    return 0;
}

// Protect surfaces that would be pushed past neutral by the edge estimate.
// Both checkerboard partitions must contribute. Bound the spatial estimate
// and confirmed transitions before they can seed the next frame's history.
float2 protectNeutrals(float2 cast, float4 refs) {
    float support = smoothstep(0.75, 3.0, min(refs.z, refs.w - refs.z));
    float2 floorTint = min(0, refs.xy / max(refs.w, 1e-5)) - float2(0.04, 0.08);
    return lerp(cast, max(cast, floorTint), support);
}

// Textured foliage and nearly white highlights can both hide the blue
// deficit on a large, dim surface. Give consistent low-chroma regions an
// independent vote, including regions with little internal contrast.
float yellowSupport(float4 refs, float4 moments, float contrast, out float2 surface) {
    float weight = max(refs.w, 1e-5);
    surface = refs.xy / weight;
    float2 variance = max(0, moments.xy / weight - surface * surface);
    float support = smoothstep(1.0, 4.0, min(refs.z, refs.w - refs.z))
        * smoothstep(0.008, 0.045, contrast)
        * (1 - smoothstep(0.12, 0.32, abs(surface.x)))
        * (1 - smoothstep(0.012, 0.075, variance.y))
        * (1 - smoothstep(0.010, 0.045, variance.x));
    // A few yellow objects among otherwise gray surfaces are not a cast.
    return support * smoothstep(0.48, 0.86, moments.z / weight);
}

float2 trackTint(float2 spatialCast, float2 delta, bool aligned, float4 refs) {
    float2 target = protectNeutrals(spatialCast, refs);
    float4 pending = 0;
    float hold = 0;
    float2 anchor = target;
    if (trackPrevious != 0) {
        float4 last = balanceStats[stateIndex];
        float4 trial = balanceStats[pendingIndex];
        float shift = length(delta);
        if (last.w > 0) anchor = balanceStats[anchorIndex].xy;
        if (!aligned && last.w > 0) {
            hold = max(0, last.w - 2.0 * adaptation);
            target = lerp(target, last.xy, hold);
        } else if (aligned && shift < 0.06) {
            // Confirm a change on the following aligned frame, never on a flash.
            if (trial.w > 0) {
                anchor = target;
                target = protectNeutrals(trial.xy, refs);
                hold = 1;
            } else if (last.w > 0) {
                // Keep a confirmed transition while the registered scene is
                // stable. A weaker static guess must not undo the correction.
                // Gradual changes may be too small per frame. Compare
                // against the scene at confirmation to avoid a permanent lock.
                float drift = smoothstep(0.08, 0.26, length(target - anchor));
                hold = max(0, last.w - 2 * adaptation * drift);
                target = lerp(target, last.xy, hold);
            }
        } else if (aligned && shift >= 0.10) {
            float2 next = last.xy + delta;
            // Undoing a filter also exposes the error in the first estimate.
            // Suppress a small residual when both temporal cancellation and
            // the independent current frame indicate a return to neutral.
            uint spatial = tintState(target);
            if ((last.z == 1 || last.z == 2) && (spatial == 0 || spatial == 3)
                && length(target) < 0.25 && length(next) < 0.48 * shift) next = 0;
            uint kind = tintState(next);
            if ((kind == 1 || kind == 2 || last.z == 1 || last.z == 2) && length(next) < 1.25) {
                pending = float4(next, kind, 1);
                target = last.xy;
                // An immediate reversal cancels a pending transition.
                if (trial.w > 0 && length(trial.xy + delta - last.xy) < 0.07) pending = 0;
            }
        }
    }
    balanceStats[stateIndex] = float4(target, tintState(target), hold);
    balanceStats[pendingIndex] = pending;
    balanceStats[anchorIndex] = float4(anchor, 0, 0);
    return target;
}

[numthreads(32, 1, 1)]
void FinishSmart(uint lane : SV_GroupIndex) {
    uint base = regionStart + lane * regionStride;
    float3 vote = regionVote(base);
    float4 change = balanceStats[base + 5];
    float2 delta = change.xy / max(change.w, 1e-5);
    float residual = max(0, change.z / max(change.w, 1e-5) - dot(delta, delta));
    float support = smoothstep(8, 32, change.w) * (1 - smoothstep(0.004, 0.035, residual));
    uint quadrant = (lane % 8 >= 4 ? 1 : 0) + (lane >= 16 ? 2 : 0);
    float4 areas = float4(quadrant == 0, quadrant == 1, quadrant == 2, quadrant == 3);
    regional[0][lane] = vote.z * float4(vote.xy, dot(vote.xy, vote.xy), 1);
    regional[1][lane] = support * float4(delta, dot(delta, delta), 1);
    regional[2][lane] = vote.z * areas;
    regional[3][lane] = support * areas;
    // Global estimators complement the regional vote in dark/sparse scenes.
    // Separate bright samples into a checkerboard for independent validation.
    bool odd = ((lane + lane / 8) & 1) != 0;
    regional[4][lane] = odd ? 0 : balanceStats[base + 1];
    regional[5][lane] = odd ? balanceStats[base + 1] : 0;
    regional[6][lane] = balanceStats[base + 2];
    regional[7][lane] = balanceStats[base + 4];
    float4 fineEdgeSum = balanceStats[base + 6];
    regional[8][lane] = odd ? 0 : fineEdgeSum;
    regional[9][lane] = odd ? fineEdgeSum : 0;
    float2 fineTint = chromaticity(fineEdgeSum.rgb);
    regional[10][lane] = areas * smoothstep(1, 8, fineEdgeSum.w)
        * smoothstep(0.01, 0.18, -max(fineTint.x, fineTint.y));
    // A broad surface with similar R and G is evidence
    // against a large red gain, even if it has little texture. A yellow
    // filter can still depress B. The sum already fades near black via
    // sampleWeight. Count each region at most once.
    float4 surface = balanceStats[base];
    float2 tint = chromaticity(surface.rgb);
    float reference = smoothstep(4, 22, surface.w)
        * (1 - smoothstep(0.14, 0.42, abs(tint.x)))
        * (1 - smoothstep(0.95, 1.35, abs(tint.y)));
    regional[11][lane] = reference * float4(tint, odd ? 1 : 0, 1);
    regional[12][lane] = reference * float4(tint * tint, smoothstep(0.018, 0.085, -tint.y), 0);
    GroupMemoryBarrierWithGroupSync();
    [unroll] for (uint step = 16; step != 0; step >>= 1) {
        if (lane < step) {
            [unroll] for (uint k = 0; k < 13; ++k) regional[k][lane] += regional[k][lane + step];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (lane != 0) return;
    float4 votes = regional[0][0], changes = regional[1][0];
    float2 estimate = votes.xy / max(votes.w, 1e-5);
    float spread = max(0, votes.z / max(votes.w, 1e-5) - dot(estimate, estimate));
    float coverage = dot(saturate(regional[2][0]), 1.0);
    float confidence = smoothstep(2, 12, votes.w) * smoothstep(1.5, 3.5, coverage);
    confidence /= (1.0 + 4.0 * spread);
    float2 cast = estimate * confidence;
    float edgeBlend = 0;
    float yellowWeight = 0;
    if (balanceMode == 5) {
        float4 even = regional[4][0], oddStats = regional[5][0];
        float4 bright = even + oddStats;
        float4 stats = regional[7][0];
        float mean = stats.x / max(stats.z, 1e-5);
        float contrast = sqrt(max(0, stats.y / max(stats.z, 1e-5) - mean * mean)) / max(mean, 1e-5);
        float2 sg = chromaticity(max(bright.rgb, 1e-12) * 1e6) / 6;
        float2 ge = chromaticity(regional[6][0].rgb);
        float2 check = (chromaticity(even.rgb * 1e6) - chromaticity(oddStats.rgb * 1e6)) / 6;
        float valid = smoothstep(8, 64, min(even.w, oddStats.w)) * smoothstep(0.04, 0.19, contrast)
            * smoothstep(4, 32, regional[6][0].w) * (1 - smoothstep(0.9, 1.45, length(sg)));
        float consistency = 1 - smoothstep(0.16, 0.74, length(check));
        float2 candidate = lerp(sg, ge, 0.48 * agreement(sg, ge));
        candidate = lerp(candidate, estimate, 0.55 * confidence * agreement(candidate, estimate));
        // A blue deficit shared by highlights and edges is useful even when
        // different objects disagree on warmth. Avoid cancelling a red subject.
        float blue = smoothstep(0.12, 0.44, -candidate.y);
        float green = smoothstep(0.05, 0.32, -candidate.x);
        float yellow = blue * (1 - green);
        float2 correction = candidate;
        // For a green cast, a near-neutral red highlight is often a warm
        // material. Retain the regional red deficit when the edges agree.
        float greenSupport = smoothstep(0.06, 0.34, -ge.x) * smoothstep(0.08, 0.36, -candidate.y);
        correction.x = lerp(correction.x, min(correction.x, ge.x), greenSupport * 0.34);
        correction.x *= 1 - 0.68 * yellow * smoothstep(0.11, 0.35, candidate.x);
        float edgeAgreement = agreement(sg, ge);
        float directional = max(blue, green * smoothstep(0.06, 0.25, -ge.y));
        float trust = valid * lerp(0.66, 1.0, max(consistency, edgeAgreement)) * lerp(0.42, 1.0, directional);
        float mix = saturate(trust * 1.6 + 0.2);
        estimate = lerp(estimate, correction, mix);
        confidence = max(confidence, trust);
        confidence *= lerp(0.48, 1.0, max(directional, smoothstep(0.76, 0.98, confidence)));
        float2 edgeEstimate;
        edgeBlend = greenEdgeBlend(sg, ge, regional[8][0], regional[9][0], regional[10][0], contrast, edgeEstimate);
        estimate = lerp(estimate, edgeEstimate, edgeBlend);
        confidence = max(confidence, edgeBlend);

        // A warm scene can leave few near-neutral samples. Require blue
        // deficits in both highlight sets and in the edges before a limited
        // fallback. Do not infer a red correction from a red-dominated image.
        float blueCheck = -max(chromaticity(even.rgb * 1e6).y, chromaticity(oddStats.rgb * 1e6).y) / 6;
        float warm = smoothstep(0.45, 0.80, blueCheck) * smoothstep(0.12, 0.38, -ge.y)
            * smoothstep(0.05, 0.20, sg.x) * (1 - smoothstep(0.55, 0.90, sg.x))
            * smoothstep(2, 12, min(even.w, oddStats.w)) * consistency
            * smoothstep(0.08, 0.26, contrast) * (1 - smoothstep(0.05, 0.40, confidence));
        estimate = lerp(estimate, float2(0, max(sg.y, -0.85)), warm);
        confidence = max(confidence, 0.65 * warm);
        float2 motion = changes.xy / max(changes.w, 1e-5);
        float scatter = max(0, changes.z / max(changes.w, 1e-5) - dot(motion, motion));
        bool aligned = changes.w >= 8 && dot(saturate(regional[3][0]), 1.0) >= 2.8 && scatter < 0.005;
        float2 surfaceCast;
        yellowWeight = yellowSupport(regional[11][0], regional[12][0], contrast, surfaceCast);
        float2 spatialCast = lerp(estimate * confidence, surfaceCast, yellowWeight);
        confidence = max(confidence, yellowWeight);
        cast = trackTint(spatialCast, motion, aligned, regional[11][0]);
        // State, confidence, additional green edge blend and matched area.
        float state = balanceStats[pendingIndex].w > 0 ? 4.0 :
            (confidence < 0.15 && balanceStats[stateIndex].w == 0 ? 0.0 : tintState(cast));
        balanceStats[diagnosticsIndex] = float4(state, confidence, edgeBlend, changes.w);
    }
    // Keep the small cool preference out of the illuminant history, so it
    // cannot accumulate over time or survive a return to neutral. A green
    // correction still needs its measured ratio of red to blue.
    float warmth = max(yellowWeight * smoothstep(0.025, 0.135, -cast.y), smoothstep(0.14, 0.35, -cast.y))
        * (1 - smoothstep(0.12, 0.32, abs(cast.x)));
    cast.y -= 0.045 * warmth;
    float3 illuminant = exp2(float3(cast.x, 0, cast.y));
    float3 logGain = log2(dot(illuminant, transfer ? Luma2020 : luma709) / illuminant);
    float distance = maximum(abs(logGain));
    float response = lerp(smoothstep(0.035, 0.12, distance), smoothstep(0.01, 0.055, distance), warmth);
    logGain *= response * min(1, lerp(0.75, 1.15, warmth) / max(distance, 1e-6));
    storeBalance(logGain);
}
