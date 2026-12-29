// SPDX-License-Identifier: LicenseRef-AGPL-3.0-only-OpenSSL
#pragma once
#include <algorithm>
#include <cstdint>

// One update per chiaki measurement window. Do not react to isolated packet
// loss or a fully recovered burst. The cap is on feedback to the console.
struct LossFeedback {
    unsigned high = 0, extra = 0;
    constexpr uint64_t update(uint64_t total, uint64_t lost, double base, bool impaired, bool recovered) {
        const double measured = total ? double(lost) / total : 0.;
        if (measured > base && total >= 32 && (impaired || !recovered)) {
            high = std::min(3u, high + 1);
            if (high == 3) extra = std::min(10u, extra + 1);
        } else {
            high = 0;
            extra = extra > 2 ? extra - 2 : 0;
        }
        return std::min(lost, uint64_t(total * (base + extra * .01)));
    }
};

static_assert([] {
    LossFeedback f;
    if (f.update(1000, 200, .05, true, false) != 50) return false;
    for (int i = 0; i < 10; ++i)
        if (f.update(1000, 180, .05, false, true) != 50) return false;
    for (int i = 0; i < 20; ++i) f.update(1000, 220, .05, true, true);
    if (f.update(1000, 220, .05, true, false) != 150) return false;
    for (int i = 0; i < 5; ++i)
        if (f.update(1000, 12, .05, false, false) != 12) return false;
    return f.extra == 0 && f.update(0, 0, .05, false, false) == 0;
}());
