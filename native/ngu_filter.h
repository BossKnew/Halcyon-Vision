#pragma once

#include "gpu.h"
#include <vector>

struct VideoControls;

// A single command queue owns these two reusable feature buffers. No per-frame
// CPU/GPU transfers or cross-API synchronization are needed.
class NguFilter {
public:
    explicit NguFilter(Gpu& gpu) : gpu(gpu) {}
    void configure(const VideoControls& controls, const uint8_t* archive, size_t bytes);
    void record(Texture& source, UINT srv, UINT w, UINT h, Texture& destination, UINT uav);

private:
    Gpu& gpu;
    ComPtr<ID3D12RootSignature> root;
    ComPtr<ID3D12PipelineState> extract, combine;
    std::array<ComPtr<ID3D12PipelineState>, 20> cache;
    std::vector<ID3D12PipelineState*> layers;
    Texture constants, luma, features[2], doubled;
    ComPtr<ID3D12Resource> upload;
    UINT model = UINT_MAX, channels = 0;
    bool mixed = false;

    void init();
    void reserve(Texture& buffer, UINT64 bytes);
    ID3D12PipelineState* pipeline(UINT ci, UINT co, bool half);
};
