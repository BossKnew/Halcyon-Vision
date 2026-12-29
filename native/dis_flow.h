#pragma once

#include "flow.h"
#include <vector>

// Persistent D3D12 working set for Dense Inverse Search. All vectors are
// current -> previous, in pixels of the level that owns the texture.
class DisFlow {
public:
    DisFlow(Gpu& gpu, UINT width, UINT height, FlowPreset preset);
    void record(UINT current, UINT previous, Texture& output, UINT output_uav);

private:
    struct Image {
        Texture texture;
        UINT srv = 0; // UAV follows the SRV in the shared heap.
    };
    struct Level {
        UINT width, height;
        Image pair, dense[2];
    };
    struct Constants {
        UINT width, height, stride, iterations;
        float ratio_x, ratio_y;
        UINT search_pass;
    };
    Gpu& gpu;
    UINT width, height, stride, iterations, refinement;
    std::vector<Level> levels;
    Image patches[2];
    ComPtr<ID3D12RootSignature> root;
    ComPtr<ID3D12PipelineState> prepare, reduce, search, densify, refine, resize;

    void dispatch(ID3D12PipelineState* pipeline, const Constants& constants, UINT input, UINT other,
                  Texture& output, UINT uav, UINT groups_x, UINT groups_y);
};
