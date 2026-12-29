#pragma once

// Packed immediately after the P010 planes in the GPU upload buffer. The
// cross-language copy is owned by the frame so seek and replay stay stateless.
struct DoviMapping {
    float offset[3], nonlinear[9], linear[9];
    struct Curve {
        float low, high, pieces, reserved;
        struct Piece {
            float pivot, order, constant, weights[21];
        } piece[8];
    } curves[3];
};
static_assert(sizeof(DoviMapping) == 609 * sizeof(float));
