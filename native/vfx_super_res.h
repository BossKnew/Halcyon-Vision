#pragma once

#include "vfx_interop.h"

// Video Effects exposes the High-Bitrate models through CUDA VideoSuperRes.
// Both copies and both sides of the CUDA handoff stay on the rendering GPU.
class VfxSuperRes : private halcyon::vfx::Session {
public:
    explicit VfxSuperRes(Gpu& gpu) : Session(gpu) {}
    ~VfxSuperRes();
    void initialize(const std::filesystem::path& directory, UINT w, UINT h, UINT out_w, UINT out_h);
    bool matches(UINT w, UINT h, UINT out_w, UINT out_h) const;
    void set_quality(UINT tier);
    void copy_input(Texture& texture);
    void run(ID3D12CommandQueue* queue);
    void copy_output(Texture& texture);

private:
    halcyon::vfx::SharedBuffer input, output;
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT src{}, dst{};
    ComPtr<ID3D12Fence> producer, completion;
    CUexternalSemaphore in_semaphore = nullptr, out_semaphore = nullptr;
    void* effect = nullptr;
    uint64_t serial = 0;
    UINT quality = 0;
};
