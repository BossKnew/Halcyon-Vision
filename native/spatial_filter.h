#pragma once

#include "gpu.h"
#include "ngu_filter.h"

class SpatialFilter {
public:
    static constexpr UINT output_view = 122;

    explicit SpatialFilter(Gpu& gpu) : ngu(gpu), gpu(gpu) {}
    NguFilter ngu;
    bool record(Upscaler mode, UINT slot, UINT width, UINT height, UINT sharpness);
    void reduce(UINT slot, UINT w, UINT h, bool for_ngu);
    Texture& result() { return output; }
    UINT nis_sample() const { return sample; }
    void observe_nis(UINT token, double millis);

private:
    Gpu& gpu;
    ComPtr<ID3D12RootSignature> root;
    ComPtr<ID3D12PipelineState> bicubic, easu, rcas;
    struct Variant {
        ComPtr<ID3D12PipelineState> regular, compact;
    } scale, sharpen;
    std::array<UINT, 4> extent{};
    UINT epoch = 0, draws = 0, sample = 0;
    std::array<std::array<double, 9>, 2> costs{};
    std::array<UINT, 2> count{};
    int chosen = -1;
    ID3D12PipelineState* select_nis(bool upscale, UINT w, UINT h);
    Texture output, intermediate;
    std::array<Texture, 2> coefficients;
    ComPtr<ID3D12Resource> coefficient_upload;

    void initialize_root();
    void upload_coefficients();
    void prepare(Texture& texture, UINT w, UINT h, DXGI_FORMAT format, UINT srv);
    void dispatch(ID3D12PipelineState* pipeline, Texture& input, UINT srv, Texture& destination, UINT uav,
                  const void* constants, UINT count, UINT w, UINT h, UINT block_w, UINT block_h);
};
