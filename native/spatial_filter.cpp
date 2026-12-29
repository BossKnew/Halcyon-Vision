#include "spatial_filter.h"
#include "kFsrEasu.h"
#include "kFsrRcas.h"
#include "kNisScale.h"
#include "kNisSharpen.h"
#include "kNisScale128.h"
#include "kNisSharpen128.h"
#include <algorithm>
#include "kSpatialBicubic.h"
#include <NIS_Config.h>
#include <cstddef>
#include <cstring>

#define A_CPU 1
#include <ffx_a.h>
#include <ffx_fsr1.h>
#undef A_CPU

namespace {
constexpr UINT intermediate_view = 124;
constexpr UINT coefficients_view = 126;
constexpr auto color_format = DXGI_FORMAT_R8G8B8A8_UNORM;
constexpr auto intermediate_format = DXGI_FORMAT_R16G16B16A16_FLOAT;
constexpr auto coefficient_format = DXGI_FORMAT_R32G32B32A32_FLOAT;
constexpr UINT nis_constant_count = (offsetof(NISConfig, reserved1) + sizeof(float)) / sizeof(UINT);
static_assert(nis_constant_count == 28);

struct SpatialConstants {
    uint32_t filter[4][4]{};
    UINT input_width, input_height, output_width, output_height;
};
static_assert(sizeof(SpatialConstants) == 20 * sizeof(UINT));

constexpr NISGPUArchitecture nis_architecture = NISGPUArchitecture::AMD_Generic;
constexpr UINT nis_scale_height = NISOptimizer(true, nis_architecture).GetOptimalBlockHeight();
constexpr UINT nis_sharpen_height = NISOptimizer(false, nis_architecture).GetOptimalBlockHeight();
constexpr UINT nis_block_width = NISOptimizer(true, nis_architecture).GetOptimalBlockWidth();
static_assert(nis_block_width == 32 && nis_scale_height == 24 && nis_sharpen_height == 32);

UINT groups(UINT extent, UINT block) { return (extent + block - 1) / block; }
}

void SpatialFilter::initialize_root() {
    if (root) return;
    const D3D12_DESCRIPTOR_RANGE ranges[]{
        {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 0, 0, 0},
        {D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 0, 0, 0},
        {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 2, 1, 0, 0},
    };
    D3D12_ROOT_PARAMETER parameters[4]{};
    for (UINT i = 0; i < 3; ++i) {
        parameters[i].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        parameters[i].DescriptorTable = {1, &ranges[i]};
    }
    parameters[3].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    parameters[3].Constants = {0, 0, nis_constant_count};
    const auto sampler = linear_clamp_sampler(D3D12_FLOAT32_MAX);
    root = gpu.signature({4, parameters, 1, &sampler, D3D12_ROOT_SIGNATURE_FLAG_NONE});
}

void SpatialFilter::prepare(Texture& texture, UINT w, UINT h, DXGI_FORMAT format, UINT srv) {
    if (texture.resource) {
        const auto desc = texture.resource->GetDesc();
        if (desc.Width == w && desc.Height == h) return;
        gpu.drain();
    }
    texture = gpu.texture(w, h, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    gpu.srv(texture.resource.Get(), format, srv);
    gpu.uav(texture.resource.Get(), format, srv + 1);
}

void SpatialFilter::upload_coefficients() {
    if (coefficient_upload) return;
    constexpr UINT texels = kFilterSize / 4;
    constexpr UINT table_height = kPhaseCount;
    constexpr UINT pitch = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
    constexpr UINT table_bytes = pitch * table_height;
    const float (*tables[])[kFilterSize] = {coef_scale, coef_usm};
    std::array<Texture, 2> textures;
    for (auto& texture : textures) {
        texture = gpu.texture(texels, table_height, coefficient_format, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    }
    auto upload = gpu.buffer(table_bytes * textures.size(), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
    const D3D12_RANGE no_read{0, 0};
    void* mapped = nullptr;
    check(upload->Map(0, &no_read, &mapped), "Map NVIDIA Image Scaling coefficients");
    auto* bytes = static_cast<uint8_t*>(mapped);
    for (UINT i = 0; i < textures.size(); ++i) {
        for (UINT row = 0; row < table_height; ++row) {
            memcpy(bytes + i * table_bytes + row * pitch, tables[i][row], sizeof(tables[i][row]));
        }
    }
    upload->Unmap(0, nullptr);
    for (UINT i = 0; i < textures.size(); ++i) {
        auto& texture = textures[i];
        D3D12_TEXTURE_COPY_LOCATION source{};
        source.pResource = upload.Get();
        source.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        source.PlacedFootprint = {UINT64(i) * table_bytes, {coefficient_format, texels, table_height, 1, pitch}};
        D3D12_TEXTURE_COPY_LOCATION destination{};
        destination.pResource = texture.resource.Get();
        destination.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        gpu.list->CopyTextureRegion(&destination, 0, 0, 0, &source, nullptr);
        gpu.transition(texture, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        gpu.srv(texture.resource.Get(), coefficient_format, coefficients_view + i);
    }
    coefficients = std::move(textures);
    // Retain the small upload buffer for the asynchronous copy.
    coefficient_upload = std::move(upload);
}

// Both kernels cover the same tile. Compare completed production dispatches
// only. Stale timings from another output size cannot vote in a new epoch.
ID3D12PipelineState* SpatialFilter::select_nis(bool upscale, UINT w, UINT h) {
    auto& p = upscale ? scale : sharpen;
    if (!p.regular) {
        p.regular = upscale ? gpu.compute(root.Get(), {kNisScale, sizeof(kNisScale)})
                            : gpu.compute(root.Get(), {kNisSharpen, sizeof(kNisSharpen)});
        try {
            p.compact = upscale ? gpu.compute(root.Get(), {kNisScale128, sizeof(kNisScale128)})
                              : gpu.compute(root.Get(), {kNisSharpen128, sizeof(kNisSharpen128)});
        } catch (const GpuError&) { p.compact.Reset(); }
    }
    const std::array<UINT, 4> key{gpu.width, gpu.height, w, h};
    if (extent != key) {
        extent = key;
        ++epoch;
        draws = 0;
        count = {};
        chosen = p.compact ? -1 : 0;
    }
    // Two warm-up passes, then ABBA to reduce bias from GPU clock changes.
    const UINT draw = draws++;
    const UINT variant = chosen >= 0 ? UINT(chosen) : draw < 2 ? draw : ((draw - 2 + 1) / 2) % 2;
    sample = draw >= 2 && chosen < 0 ? ((epoch << 2) | (variant + 1)) : 0;
    gpu.nis_threads = variant ? 128 : 256;
    return variant ? p.compact.Get() : p.regular.Get();
}

void SpatialFilter::observe_nis(UINT token, double millis) {
    if (!token || token >> 2 != epoch || chosen >= 0 || !(millis > 0.)) return;
    const UINT v = (token & 3) - 1;
    if (v > 1 || count[v] == costs[v].size()) return;
    costs[v][count[v]++] = millis;
    if (count[0] < 9 || count[1] < 9) return;
    for (auto& c : costs) std::sort(c.begin(), c.end());
    chosen = costs[1][4] < .95 * costs[0][4] && costs[1][7] <= costs[0][7] ? 1 : 0;
}

void SpatialFilter::dispatch(ID3D12PipelineState* pipeline, Texture& input, UINT srv, Texture& destination, UINT uav,
                             const void* constants, UINT count, UINT w, UINT h, UINT block_w, UINT block_h) {
    gpu.transition(input, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    gpu.transition(destination, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    gpu.list->SetPipelineState(pipeline);
    gpu.list->SetComputeRootDescriptorTable(0, gpu.gpu(srv));
    gpu.list->SetComputeRootDescriptorTable(1, gpu.gpu(uav));
    gpu.list->SetComputeRoot32BitConstants(3, count, constants, 0);
    gpu.list->Dispatch(groups(w, block_w), groups(h, block_h), 1);
}

// Recording uses the same bicubic shader as the reduction before RCAS
// and NVSharpen. NGU reads a float intermediate. VFX needs an RGBA8 input.
void SpatialFilter::reduce(UINT slot, UINT w, UINT h, bool for_ngu) {
    initialize_root();
    if (!bicubic) bicubic = gpu.compute(root.Get(), {kSpatialBicubic, sizeof(kSpatialBicubic)});
    auto& target = for_ngu ? intermediate : output;
    const UINT view = for_ngu ? intermediate_view : output_view;
    prepare(target, w, h, for_ngu ? intermediate_format : color_format, view);
    ID3D12DescriptorHeap* heaps[]{gpu.view_heap.Get()};
    gpu.list->SetDescriptorHeaps(1, heaps);
    gpu.list->SetComputeRootSignature(root.Get());
    SpatialConstants constants{{}, gpu.width, gpu.height, w, h};
    dispatch(bicubic.Get(), gpu.image(slot), gpu.image_view(slot), target, view + 1,
             &constants, sizeof(constants) / sizeof(UINT), w, h, 8, 8);
}

bool SpatialFilter::record(Upscaler mode, UINT slot, UINT w, UINT h, UINT sharpness) {
    // NIS takes a 0..1 gain. FSR 1 takes the DX12 sample's 0..2 stops
    // of attenuation and converts them to linear gain inside FsrRcasCon.
    const float parameter = mode == Upscaler::Fsr1 ? float(std::min(sharpness, 20u)) / 10.0f
                                                   : float(std::min(sharpness, 100u)) / 100.0f;
    const UINT input_w = gpu.width, input_h = gpu.height;
    const bool upscale = w >= input_w && h >= input_h && (w > input_w || h > input_h);
    if (mode == Upscaler::Ngu) {
        prepare(output, w, h, color_format, output_view);
        const bool reduce_first = gpu.recording && (w < input_w || h < input_h);
        if (reduce_first) reduce(slot, w, h, true);
        ngu.record(reduce_first ? intermediate : gpu.image(slot),
                   reduce_first ? intermediate_view : gpu.image_view(slot),
                   w, h, output, output_view + 1);
        return upscale || !gpu.recording;
    }
    const bool fsr = mode == Upscaler::Fsr1;
    const bool use_easu = fsr && upscale;
    UINT filtered_w = w, filtered_h = h;
    if (!fsr && upscale) {
        // NVScaler accepts ratios up to 2x; pre-scale only the excess.
        filtered_w = std::max(input_w, groups(w, 2));
        filtered_h = std::max(input_h, groups(h, 2));
    }
    const bool use_intermediate = filtered_w != input_w || filtered_h != input_h;
    if (!fsr && use_intermediate) gpu.note(Gpu::NisResize);

    initialize_root();
    if (fsr) {
        if (!rcas) rcas = gpu.compute(root.Get(), {kFsrRcas, sizeof(kFsrRcas)});
        if (use_easu && !easu) easu = gpu.compute(root.Get(), {kFsrEasu, sizeof(kFsrEasu)});
    }
    auto* nis_pipeline = fsr ? nullptr : select_nis(upscale, w, h);
    if (use_intermediate) {
        if (!use_easu && !bicubic) bicubic = gpu.compute(root.Get(), {kSpatialBicubic, sizeof(kSpatialBicubic)});
        prepare(intermediate, filtered_w, filtered_h, intermediate_format, intermediate_view);
    }
    prepare(output, w, h, color_format, output_view);

    NISConfig nis{};
    if (!fsr) {
        const auto configured = upscale
            ? NVScalerUpdateConfig(nis, parameter, 0, 0, filtered_w, filtered_h, filtered_w, filtered_h, 0, 0, w, h, w, h)
            : NVSharpenUpdateConfig(nis, parameter, 0, 0, w, h, w, h, 0, 0);
        if (!configured) throw GpuError{E_INVALIDARG, "Configure NVIDIA Image Scaling"};
        if (upscale) upload_coefficients();
    }
    gpu.list->SetComputeRootSignature(root.Get());
    auto& source = gpu.image(slot);
    if (use_intermediate) {
        SpatialConstants constants{{}, input_w, input_h, filtered_w, filtered_h};
        if (use_easu) {
            auto& c = constants.filter;
            FsrEasuCon(c[0], c[1], c[2], c[3], float(input_w), float(input_h), float(input_w), float(input_h), float(w), float(h));
        }
        dispatch(use_easu ? easu.Get() : bicubic.Get(), source, gpu.image_view(slot), intermediate, intermediate_view + 1,
                 &constants, sizeof(constants) / sizeof(UINT), filtered_w, filtered_h, 8, 8);
    }
    auto& input = use_intermediate ? intermediate : source;
    const UINT srv = use_intermediate ? intermediate_view : gpu.image_view(slot);
    if (fsr) {
        SpatialConstants constants{{}, filtered_w, filtered_h, w, h};
        FsrRcasCon(constants.filter[0], parameter);
        dispatch(rcas.Get(), input, srv, output, output_view + 1, &constants, sizeof(constants) / sizeof(UINT), w, h, 8, 8);
    } else {
        if (upscale) gpu.list->SetComputeRootDescriptorTable(2, gpu.gpu(coefficients_view));
        dispatch(nis_pipeline, input, srv, output, output_view + 1,
                 &nis, nis_constant_count, w, h, nis_block_width, upscale ? nis_scale_height : nis_sharpen_height);
    }
    return upscale;
}
