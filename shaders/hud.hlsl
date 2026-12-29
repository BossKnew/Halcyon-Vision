// Screen-space evidence is advanced only on accepted source pictures. Neither
// generated pictures nor re-presented stills can vote for their own artifacts.
Texture2D<float4> before : register(t0);
Texture2D<float4> after : register(t1);
Texture2D<float4> oldState : register(t2);
Texture2D<float4> newState : register(t3);
RWTexture2D<float4> outputImage : register(u0);
RWTexture2D<float4> stateOut : register(u1);

cbuffer Options : register(b0) {
    uint2 extent;
    uint modes; // 1 fixed HUD, 2 central reticle, 4 subtitles, 8 changing panels, 16 texture stability
    uint history;
    float phase;
    uint isPQ;
};

int2 bound(int2 p) { return clamp(p, 0, int2(extent) - 1); }
float peak(float3 x) { return max(max(x.r, x.g), x.b); }
float difference(float3 a, float3 b) { return peak(abs(a - b)); }
float motionAt(int2 p) {
    p = bound(p);
    return difference(before[p].rgb, after[p].rgb);
}

// A moving glyph can overlap itself. A change between the glyph colour
// and the panel underneath is not evidence of independent background motion.
float backgroundMotion(int2 q, float3 a, float3 b, float limit) {
    q = bound(q);
    float3 left = before[q].rgb, right = after[q].rgb;
    float da = difference(left,a), db = difference(right,b);
    if (min(da,db) < max(limit, 0.32 * max(da,db))) return 0;
    return difference(left,right);
}

// Allow the colours behind a fixed mark to move, but a neighbouring
// sample must not switch between the stroke and its contrasting surround.
bool crossedEdge(int2 q, float3 a, float3 b, float limit) {
    q = bound(q);
    float da = difference(before[q].rgb,a), db = difference(after[q].rgb,b);
    return max(da,db) > limit && min(da,db) < 0.38 * max(da,db);
}

bool contourMoved(int2 p, int r, float3 a, float3 b, float limit) {
    int2 d = int2(r,0);
    return crossedEdge(p+d,a,b,limit) || crossedEdge(p-d,a,b,limit) ||
           crossedEdge(p+d.yx,a,b,limit) || crossedEdge(p-d.yx,a,b,limit);
}

// An extremum in any colour channel also picks up coloured strokes with
// little luma contrast. Require the same polarity on both sides of the line.
float3 ridge(float3 center, float3 a, float3 b) {
    float3 lo = min(a,b), hi = max(a,b);
    return max(0, center - hi) - max(0, lo - center);
}

float stroke(int2 p, int2 axis, float3 a, float3 b) {
    int2 l = bound(p - axis), r = bound(p + axis);
    float3 ra = ridge(a, before[l].rgb, before[r].rgb);
    float3 rb = ridge(b, after[l].rgb, after[r].rgb);
    return peak(max(0, min(ra,rb)) + max(0, min(-ra,-rb)));
}

[numthreads(16, 8, 1)]
void Detect(uint2 id : SV_DispatchThreadID) {
    if (any(id >= extent)) return;
    int2 p = id;
    float2 pos = (float2(id) + 0.5) / float2(extent);
    float2 offset = abs(float2(id) + 0.5 - 0.5 * extent);
    bool center = (modes & 2) && all(offset < max(12.0, extent.y * 0.085));
    bool text = (modes & 4) && pos.y > 0.65 && pos.y < 0.975 && abs(pos.x - 0.5) < 0.39;
    if (!(modes & 1) && !center && !text) {
        outputImage[p] = 0;
        return;
    }
    float3 a = before[p].rgb;
    float3 b = after[p].rgb;
    float delta = difference(a,b);
    float score = history ? oldState[p].x : 0;
    float limit = isPQ ? 0.052 : 0.105;
    if (delta > limit) {
        outputImage[p] = 0;
        return;
    }
    int reach = clamp(int(round(extent.y / 360.0)), 2, 8);
    float detail = max(stroke(p,int2(reach,0),a,b),stroke(p,int2(0,reach),a,b));
    // A single matching sample is common on a panning cable or window.
    // Check the surrounding contour too. A narrow upright without an
    // outline may only have stable neighbours along its own axis.
    if (text) {
        float scale = isPQ ? 0.52 : 1;
        int r = reach + max(1, reach / 2);
        float upright = stroke(p,int2(r,0),a,b);
        detail = max(detail, max(upright,stroke(p,int2(0,r),a,b)));
        text = detail > 0.24 * scale && delta < 0.046 * scale;
        [branch] if (text) {
            float x = max(motionAt(p+int2(1,0)),motionAt(p-int2(1,0)));
            float y = max(motionAt(p+int2(0,1)),motionAt(p-int2(0,1)));
            text = max(x,y) < 0.065 * scale ||
                (upright > 0.32 * scale && y < 0.035 * scale &&
                 max(motionAt(p+int2(0,2)),motionAt(p-int2(0,2))) < 0.035 * scale);
        }
        if (!text && !(modes & 1)) { outputImage[p] = 0; return; }
    }
    // Test moving surroundings farther out than the stroke itself. A static
    // scene cannot build confidence and a missing stroke immediately unlocks.
    if (detail < limit && (modes & 1) && delta < limit * 0.2) {
        // Wider status bars have a single persistent boundary instead of a ridge.
        int2 dx = int2(reach,0), dy = dx.yx;
        float3 edgeX = after[bound(p + dx)].rgb - after[bound(p - dx)].rgb;
        float3 edgeY = after[bound(p + dy)].rgb - after[bound(p - dy)].rgb;
        float edge = max(peak(abs(edgeX)), peak(abs(edgeY)));
        if (edge > 2 * limit) {
            detail = edge;
            center = text = false;
        }
    }
    if (detail < limit) {
        outputImage[p] = 0;
        return;
    }
    int2 v = int2(3 * reach, reach);
    int2 w = int2(-v.y,v.x);
    float4 motion;
    [branch] if (text) {
        motion = float4(motionAt(p+v),motionAt(p-v),motionAt(p+w),motionAt(p-w));
    } else {
        if (delta > 0.38 * limit) { outputImage[p] = 0; return; }
        motion = float4(backgroundMotion(p+v,a,b,limit),backgroundMotion(p-v,a,b,limit),
                        backgroundMotion(p+w,a,b,limit),backgroundMotion(p-w,a,b,limit));
    }
    float support = (dot(motion,1.0.xxxx) - max(max(motion.x,motion.y), max(motion.z,motion.w))) / 3;
    float noise = isPQ ? 0.012 : 0.023;
    bool anchored = support > noise + 1.6 * delta;
    [branch] if (!text && (anchored || score > 0)) {
        // A lone moving edge can affect two nearby taps. Require a wider
        // spread, and invalidate history as soon as the contour moves.
        anchored = anchored && dot(step(noise.xxxx,motion),1.0.xxxx) >= 3;
        if (contourMoved(p,1,a,b,limit) || (reach >= 4 && contourMoved(p,reach/2,a,b,limit))) {
            outputImage[p] = 0;
            return;
        }
    }
    // Taps inside dense text often land on other stationary letters. Sample
    // the background above and below the line before rejecting a stroke.
    if (text && !anchored) {
        int2 d = int2(4, 7) * reach;
        float upper = max(motionAt(p-d),motionAt(p+int2(d.x,-d.y)));
        float lower = max(motionAt(p+d),motionAt(p+int2(-d.x,d.y)));
        anchored = upper + lower > (isPQ ? 0.052 : 0.10) + 3 * delta;
    }
    if (anchored) {
        // Localized modes can respond in one or two pairs. Generic marks
        // require longer observation so a stationary scene edge is less likely.
        float rise = center ? 0.82 : text ? 0.42 : 0.23;
        score = saturate(score + rise);
    } else if (delta > (text ? 0.025 : 0.006) || (!text && score < 0.72)) {
        score = max(0, score - 0.35);
    }
    outputImage[p] = score.xxxx;
}

// Dynamic meters need a different test from stationary strokes. Summarize
// each 4x4 cell once. A rail is a straight, stable, high-contrast run. Keep
// its exact row/column in the low two bits and its shade in the upper six.
// No detector history is needed to catch the first change of a counter.
float brightness(float3 rgb) { return dot(rgb, float3(0.25, 0.625, 0.125)); }

uint bestRail(float4 lines[4], float4 changes, float scale) {
    uint result = 0;
    float best = 0.075 * scale;
    float cellMean = dot(lines[0] + lines[1] + lines[2] + lines[3], 0.0625.xxxx);
    [unroll] for (int i = 0; i < 4; ++i) {
        float4 values = lines[i];
        float lo = min(min(values.x, values.y), min(values.z, values.w));
        float hi = max(max(values.x, values.y), max(values.z, values.w));
        // The neighbour of a moving stroke can itself be stationary. Remove
        // the part of the contrast that could have come from just one frame.
        int l = max(i-1,0), r = min(i+1,3);
        float d0 = dot(abs(lines[l] - values), 0.25.xxxx) - 0.5 * changes[l];
        float d1 = dot(abs(lines[r] - values), 0.25.xxxx) - 0.5 * changes[r];
        float contrast = max(d0, d1) - (hi-lo) - changes[i];
        // Prefer the narrow line over adjacent flat fill on either side.
        float score = contrast * (1.0 + 0.25 * abs(0.5 * (hi+lo) - cellMean));
        if (changes[i] < 0.045 * scale && hi-lo < 0.06 * scale && score > best) {
            result = 4 * (1 + uint(round((hi + lo) * 30))) + i;
            best = score;
        }
    }
    return result;
}

[numthreads(16,8,1)]
void FindRails(uint2 id : SV_DispatchThreadID) {
    if (any(id * 4 >= extent)) return;
    float4 rows[4], columns[4];
    float4 rowChange = 0, colChange = 0;
    float scale = isPQ ? 0.52 : 1.0;
    float changed = 0;
    [unroll] for (int y = 0; y < 4; ++y) {
        [unroll] for (int x = 0; x < 4; ++x) {
            int2 p = bound(int2(id * 4) + int2(x,y));
            float3 a = before[p].rgb, b = after[p].rgb;
            float d = difference(a,b);
            rows[y][x] = columns[x][y] = brightness((a+b) * 0.5);
            rowChange[y] = max(rowChange[y], d);
            colChange[x] = max(colChange[x], d);
            changed += d > 0.075 * scale ? 1 : 0;
        }
    }
    uint h = bestRail(rows, rowChange, scale), v = bestRail(columns, colChange, scale);
    outputImage[id] = float4(h / 255.0, v / 255.0, changed / 16.0, 0);
}

// oldState here is the compact rail map. Out-of-bounds loads intentionally
// return zero, so a screen edge cannot serve as the missing side of a box.
int railAt(int2 cell, int2 axis) {
    float2 code = oldState[cell].xy;
    return int(round((axis.y ? code.x : code.y) * 255));
}
bool sameRun(int a, int b) {
    return b != 0 && (a & 3) == (b & 3) && abs(a - b) <= 16;
}
int continuousRail(int2 cell, int2 axis) {
    int r = railAt(cell, axis);
    if (!r) return 0;
    int2 side = axis.yx;
    return sameRun(r, railAt(cell-side, axis)) && sameRun(r, railAt(cell+side, axis)) ? r : 0;
}

// Return one bit per covered row or column. Reject isolated lines, narrow
// repeating stripes and rails too far apart to describe a small HUD element.
uint spanMask(int2 cell, int2 axis) {
    int reach = clamp(int(extent.y / 56), 8, 28);
    int center = continuousRail(cell, axis);
    int low = 0, high = 0, start = 0, end = 0;
    [loop] for (int i = 1; i <= reach; ++i) {
        if (!low) {
            low = continuousRail(cell - i*axis, axis);
            start = (low & 3) - 4*i;
        }
        if (!high) {
            high = continuousRail(cell + i*axis, axis);
            end = (high & 3) + 4*i;
        }
        if ((low && high) || (center && (low || high))) break;
    }
    if (center) {
        if (!low) { low = center; start = center & 3; }
        else if (!high) { high = center; end = center & 3; }
    }
    if (!low || !high || end-start < 5 || end-start > 4*reach || abs((low>>2)-(high>>2)) > 8) return 0;
    return ((1u << min(4,end)) - 1u) & (15u << max(0,start+1));
}

[numthreads(16,8,1)]
void FindChanges(uint2 id : SV_DispatchThreadID) {
    if (any(id * 4 >= extent)) return;
    int2 c = id;
    float nearby = max(max(oldState[c + int2(1,0)].z, oldState[c - int2(1,0)].z),
                       max(oldState[c + int2(0,1)].z, oldState[c - int2(0,1)].z));
    if (oldState[c].z == 0 && nearby < 0.10) {
        outputImage[c] = 0;
        return;
    }
    uint h = spanMask(c, int2(0,1));
    uint v = h == 15 ? 0 : spanMask(c, int2(1,0));
    outputImage[c] = float4(h / 255.0, v / 255.0, 0, 0);
}

// During separation oldState is static confidence and newState is the
// changing-panel bit map. Dynamic pixels never vote for a stationary lock.
float evidence(int2 p) { return (modes & 7) ? oldState[bound(p)].x : 0; }

bool panelPixel(int2 p) {
    if (!(modes & 8)) return false;
    uint2 bits = uint2(round(newState[p / 4].xy * 255.0));
    return ((bits.x >> (p.y & 3)) | (bits.y >> (p.x & 3))) & 1;
}

bool covered(int2 p, int radius) {
    if (!(modes & 7)) return false;
    bool fixedMark = (modes & 3) && !((modes & 4) && p.y > extent.y * 0.64);
    // At UHD, sparse dilation creates a checkerboard around single votes.
    // Use adjacent samples to require a connected piece of the mark. Keep
    // isolated dot sights exactly at the centre and the subtitle fringe.
    int r = fixedMark ? 1 : radius;
    float hits = step(0.72,evidence(p));
    [unroll] for (int i = -1; i <= 1; i += 2) {
        int2 d = int2(i*r,0);
        float4 neighbors = float4(evidence(p+d),evidence(p+d.yx),
                                  evidence(p+d+int2(0,r)),evidence(p+d-int2(0,r)));
        hits += dot(step(0.72.xxxx,neighbors),1.0.xxxx);
    }
    bool dotSight = (modes & 2) && all(abs(float2(p) + 0.5 - 0.5 * extent) <= 2.0);
    return hits >= (fixedMark && !dotSight ? 3 : 1);
}

// A text line spans multiple columns and rows. For distant columns look
// farther above/below the candidate, so a thin horizontal rail is not a line
// of text. This runs only on pixels already covered by a candidate stroke.
bool inTextRun(int2 p, int r) {
    float votes = 0;
    float distant = 0;
    bool pair = false;
    [unroll] for (int signX = -1; signX <= 1; signX += 2) {
        [unroll] for (int i=2; i<=12; i+=2) {
            int2 q = p + int2(signX * i * r,0);
            int2 dy = int2(0,i <= 6 ? r : 3*r);
            float high = evidence(q+dy), low = evidence(q-dy);
            votes += step(0.72,max(evidence(q),max(high,low)));
            if (i > 6) distant = max(distant,max(high,low));
            // A pair of narrow vertical strokes can be the entire caption.
            pair = pair || (min(evidence(q),min(high,low)) >= 0.72);
        }
    }
    return (votes >= 2 && distant >= 0.72) ||
        (pair && min(evidence(p+int2(0,r)),evidence(p-int2(0,r))) >= 0.72);
}

// Choose the smoothest unmasked pair across the stroke. The selected offset
// is also useful at the final, possibly scaled, XeSS composition resolution.
float3 backdrop(int2 p, int radius, out int2 axis) {
    float best = 100;
    float3 fill = after[p].rgb;
    axis = 0;
    const int2 dirs[4] = {int2(1,0),int2(0,1),int2(1,1),int2(1,-1)};
    [unroll] for (int i = 0; i < 4; ++i) {
        int2 d = dirs[i] * (radius * 4 + 1);
        int2 l = bound(p - d), r = bound(p + d);
        float3 a = after[l].rgb, b = after[r].rgb;
        float cost = difference(a,b) + 2 * max(evidence(l),evidence(r));
        cost += (i >= 2 ? 0.025 : 0) + (all(l == p) || all(r == p) ? 1.0 : 0);
        if (cost < best) {
            best = cost;
            axis = d;
            fill = (a + b) * 0.5;
        }
    }
    return fill;
}

// XeSS owns its subframes. Tag only moving fine patterns in the background
// layer for a mild low-pass at display resolution. No additional frame store.
float proxyActivity(int2 p) {
    float2 mean = 0;
    float motion = 0;
    const int2 taps[4] = {int2(-1,0),int2(1,0),int2(0,1),int2(0,-1)};
    [unroll] for (int i = 0; i < 4; ++i) {
        int2 q = bound(p + taps[i]);
        float2 l = float2(brightness(before[q].rgb),brightness(after[q].rgb));
        mean += 0.25 * l;
        motion += 0.25 * abs(l.x-l.y);
    }
    float2 c = float2(brightness(before[p].rgb),brightness(after[p].rgb));
    float2 detail = abs(c-mean);
    float scale = isPQ ? 0.52 : 1.0;
    float agree = 1.0 - smoothstep(0.04*scale, 0.13*scale, abs(c.x+mean.x-c.y-mean.y)*0.5);
    float activity = agree * smoothstep(0.025*scale, 0.12*scale, min(detail.x,detail.y))
        * smoothstep(0.025*scale, 0.12*scale, motion);
    if (activity <= 0) return 0;
    float2 repeating = 0;
    [unroll] for (int j=0; j<4; ++j) {
        int2 q = bound(p+taps[j]), u = bound(p+2*taps[j]);
        float2 nearL = float2(brightness(before[q].rgb),brightness(after[q].rgb));
        float2 farL = float2(brightness(before[u].rgb),brightness(after[u].rgb));
        repeating=max(repeating,abs(c-nearL)-abs(c-farL));
    }
    return 0.22 * activity * smoothstep(0.018*scale,0.08*scale,min(repeating.x,repeating.y));
}

void splitImage(int2 p, bool makeCopy) {
    if (any(p >= int2(extent))) return;
    int radius = clamp(int(round(extent.y / 1000.0)), 1, 3);
    bool panel = panelPixel(p);
    bool selected = panel || covered(p, radius);
    [branch] if (selected && !panel && (modes & 4) && !(modes & 1)) {
        float2 pos = (float2(p)+0.5)/extent;
        if (pos.y > 0.64) selected = inTextRun(p,clamp(int(round(extent.y / 360.0)),2,8));
    }
    int2 axis = 0;
    float3 value = after[p].rgb;
    [branch] if (selected) value = backdrop(p, radius, axis);
    float tag = panel ? 0.75 : selected ? 1.0 : 0.0;
    if (!makeCopy && !selected && (modes & 16)) tag = proxyActivity(p);
    stateOut[p] = float4(evidence(p), tag, (float2(axis) + 16.0) / 255.0);
    if (makeCopy) outputImage[p] = float4(value, 1);
}

[numthreads(16, 8, 1)]
void Separate(uint2 id : SV_DispatchThreadID) { splitImage(id, true); }

[numthreads(16, 8, 1)]
void ProxyMask(uint2 id : SV_DispatchThreadID) { splitImage(id, false); }

[numthreads(16, 8, 1)]
void Restore(uint2 id : SV_DispatchThreadID) {
    if (any(id >= extent)) return;
    bool was = history && oldState[id].y > 0.5;
    bool now = newState[id].y > 0.5;
    if (!was && !now) return;
    float3 a = before[id].rgb, b = after[id].rgb;
    // A changed digit or subtitle comes from one real picture. Never
    // cross-fade different glyphs. Stable translucent marks can vary slightly.
    bool steady = was && now && oldState[id].y > 0.9 && newState[id].y > 0.9;
    float mix = steady && difference(a,b) < 0.055 ? phase : step(0.5, phase);
    outputImage[id] = float4(lerp(a,b,mix), 1);
}
