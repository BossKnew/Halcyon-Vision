#include "ngu_filter.h"
#include "ngu_catalog.h"
#include "rtx_video.h"
#include "kNguExtract.h"
#include "kNguCombine.h"
#include <DirectXPackedVector.h>
#include <bcrypt.h>
#include <algorithm>
#include <cstring>
#include <stdexcept>

namespace {
struct NguShader {
    UINT ci, co;
    bool mixed;
    D3D12_SHADER_BYTECODE code;
};
#include "ngu_shaders.h"

constexpr UINT layer_bytes = 16384;
constexpr auto read_state = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
constexpr auto write_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

float scalar(const uint8_t* p, UINT index, bool half) {
    if (half) {
        uint16_t bits;
        memcpy(&bits, p + index * sizeof(bits), sizeof(bits));
        return DirectX::PackedVector::XMConvertHalfToFloat(bits);
    }
    float value;
    memcpy(&value, p + index * sizeof(value), sizeof(value));
    return value;
}

void pack_layer(float* out, const ngu_catalog::Stage& stage, const uint8_t* archive, bool half) {
    const auto* weight = archive + (half ? stage.weights16 : stage.weights32);
    const auto* bias = archive + (half ? stage.bias16 : stage.bias32);
    // Binary16 biases were normalized during conversion, raw FP32 biases were not.
    const auto offset = [&](UINT i) { return scalar(bias, i, half) / (half ? 1.0f : 255.0f); };
    if (stage.co > 1) {
        for (UINT o = 0; o < stage.co; ++o) *out++ = offset(o);
        for (UINT tap = 0; tap < 9; ++tap)
            for (UINT i = 0; i < stage.ci; ++i)
                for (UINT o = 0; o < stage.co; ++o)
                    *out++ = scalar(weight, (o * stage.ci + i) * 9 + tap, half);
    } else {
        for (UINT lane = 0; lane < 4; ++lane) *out++ = offset(0);
        for (UINT i = 0; i < stage.ci; ++i)
            for (UINT y = 0; y < 2; ++y)
                for (UINT x = 0; x < 2; ++x)
                    for (UINT lane = 0; lane < 4; ++lane)
                        *out++ = scalar(weight, i * 16 + (lane / 2 + 2 * y) * 4 + lane % 2 + 2 * x, half);
    }
}
}

// Verify the entire immutable snapshot before interpreting any fixed offset.
// Never extract user-provided archive names, trust a manifest or execute code.
extern "C" int hal_ngu_validate(const uint8_t* archive, size_t bytes) {
    if (!archive || bytes != ngu_catalog::bytes) return 0;
    uint8_t digest[32];
    const auto status = BCryptHash(BCRYPT_SHA256_ALG_HANDLE, nullptr, 0,
        const_cast<PUCHAR>(archive), ULONG(bytes), digest, sizeof(digest));
    return BCRYPT_SUCCESS(status) && !memcmp(digest, ngu_catalog::digest, sizeof(digest));
}

void NguFilter::init() {
    if (root) return;
    D3D12_ROOT_PARAMETER params[7]{};
    params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    params[0].Constants = {0, 0, 4};
    params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
    params[1].Descriptor = {1, 0};
    params[2].ParameterType = params[3].ParameterType = D3D12_ROOT_PARAMETER_TYPE_SRV;
    params[2].Descriptor = {0, 0};
    params[3].Descriptor = {1, 0};
    params[4].ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV;
    params[4].Descriptor = {0, 0};
    const D3D12_DESCRIPTOR_RANGE ranges[]{
        {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 2, 0, 0},
        {D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 1, 0, 0},
    };
    for (UINT i = 0; i < 2; ++i) {
        params[i + 5].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[i + 5].DescriptorTable = {1, &ranges[i]};
    }
    const auto sampler = linear_clamp_sampler(D3D12_FLOAT32_MAX);
    auto sig = gpu.signature({7, params, 1, &sampler, D3D12_ROOT_SIGNATURE_FLAG_NONE});
    extract = gpu.compute(sig.Get(), {kNguExtract, sizeof(kNguExtract)});
    combine = gpu.compute(sig.Get(), {kNguCombine, sizeof(kNguCombine)});
    root = std::move(sig);
}

ID3D12PipelineState* NguFilter::pipeline(UINT ci, UINT co, bool half) {
    static_assert(std::size(ngu_shaders) == std::tuple_size_v<decltype(cache)>);
    for (size_t i = 0; i < cache.size(); ++i) {
        const auto& shader = ngu_shaders[i];
        if (shader.ci == ci && shader.co == co && shader.mixed == half) {
            if (!cache[i]) cache[i] = gpu.compute(root.Get(), shader.code);
            return cache[i].Get();
        }
    }
    throw std::runtime_error("Unsupported NGU layer shape");
}

void NguFilter::configure(const VideoControls& c, const uint8_t* archive, size_t bytes) {
    if (c.upscaler != Upscaler::Ngu) {
        if (model != UINT_MAX) {
            gpu.drain();
            constants = luma = doubled = features[0] = features[1] = {};
            upload.Reset();
            model = UINT_MAX;
        }
        return;
    }
    if (!hal_ngu_validate(archive, bytes)) throw std::runtime_error("Missing or invalid NGU weights ZIP");
    if (c.ngu_mode > 1 || c.ngu_quality < 1 || c.ngu_quality > 4 || c.ngu_precision > 2)
        throw std::runtime_error("Invalid NGU configuration");
    const UINT index = c.ngu_mode * 4 + c.ngu_quality - 1;
    D3D12_FEATURE_DATA_D3D12_OPTIONS4 options{};
    D3D12_FEATURE_DATA_SHADER_MODEL sm{D3D_SHADER_MODEL_6_2};
    bool half = c.ngu_precision != 2 &&
        SUCCEEDED(gpu.device->CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, &sm, sizeof(sm))) &&
        sm.HighestShaderModel >= D3D_SHADER_MODEL_6_2 &&
        SUCCEEDED(gpu.device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS4, &options, sizeof(options))) &&
        options.Native16BitShaderOpsSupported;
    if (c.ngu_precision == 1 && !half) throw std::runtime_error("NGU FP16 is unavailable on this adapter");
    if (c.ngu_precision == 0 && !half) gpu.note(Gpu::NguFloat);
    if (index == model && half == mixed) return;

    init();
    const auto& spec = ngu_catalog::models[index];
    std::vector<ID3D12PipelineState*> passes;
    auto prepare = [&] {
        passes.clear();
        for (UINT i = 0; i < spec.count; ++i) {
            const auto& s = ngu_catalog::stages[spec.first + i];
            passes.push_back(pipeline(s.ci, s.co, half));
        }
    };
    try { prepare(); } catch (const GpuError&) {
        if (!half || c.ngu_precision != 0) throw;
        half = false;
        prepare();
        gpu.note(Gpu::NguFloat);
    }
    const auto size = spec.count * layer_bytes;
    std::vector<float> packed(size / sizeof(float));
    UINT max_channels = 0;
    for (UINT i = 0; i < spec.count; ++i) {
        const auto& s = ngu_catalog::stages[spec.first + i];
        max_channels = std::max(max_channels, s.co);
        pack_layer(packed.data() + i * layer_bytes / sizeof(float), s, archive, half);
    }
    auto staging = gpu.buffer(size, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
    auto cb = gpu.buffer(size, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COPY_DEST);
    const D3D12_RANGE no_read{};
    void* mapped = nullptr;
    check(staging->Map(0, &no_read, &mapped), "Map NGU parameters");
    memcpy(mapped, packed.data(), size);
    staging->Unmap(0, nullptr);
    if (constants.resource) gpu.drain();
    constants = {std::move(cb), D3D12_RESOURCE_STATE_COPY_DEST};
    upload = std::move(staging);
    layers = std::move(passes);
    channels = max_channels;
    model = index;
    mixed = half;
}

void NguFilter::reserve(Texture& buffer, UINT64 bytes) {
    if (buffer.resource) {
        if (buffer.resource->GetDesc().Width == bytes) return;
        gpu.drain();
        buffer = {};
    }
    buffer.resource = gpu.buffer(bytes, D3D12_HEAP_TYPE_DEFAULT, read_state,
                                 D3D12_HEAP_FLAG_NONE, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    buffer.state = read_state;
}

void NguFilter::record(Texture& source, UINT srv, UINT w, UINT h, Texture& destination, UINT uav) {
    if (model == UINT_MAX) throw std::runtime_error("NGU weights are unavailable");
    const auto desc = source.resource->GetDesc();
    const UINT iw = UINT(desc.Width), ih = desc.Height;
    const UINT64 pixels = UINT64(iw) * ih;
    reserve(luma, pixels * sizeof(float));
    reserve(doubled, pixels * 4 * sizeof(float));
    for (auto& feature : features) reserve(feature, pixels * channels * (mixed ? 2 : 4));

    auto& list = gpu.list;
    if (constants.state == D3D12_RESOURCE_STATE_COPY_DEST) {
        list->CopyResource(constants.resource.Get(), upload.Get());
        gpu.transition(constants, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER);
    }
    const UINT size[]{iw, ih, w, h};
    gpu.transition(source, read_state);
    list->SetComputeRootSignature(root.Get());
    list->SetComputeRoot32BitConstants(0, 4, size, 0);
    list->SetComputeRootDescriptorTable(5, gpu.gpu(srv));
    auto dispatch = [&](ID3D12PipelineState* pass, Texture& output, UINT width, UINT height) {
        gpu.transition(output, write_state);
        list->SetComputeRootUnorderedAccessView(4, output.resource->GetGPUVirtualAddress());
        list->SetPipelineState(pass);
        list->Dispatch((width + 15) / 16, (height + 7) / 8, 1);
        gpu.transition(output, read_state);
    };
    dispatch(extract.Get(), luma, iw, ih);
    list->SetComputeRootShaderResourceView(2, luma.resource->GetGPUVirtualAddress());
    for (size_t i = 0; i < layers.size(); ++i) {
        const bool head = i + 1 == layers.size();
        list->SetComputeRootConstantBufferView(1, constants.resource->GetGPUVirtualAddress() + i * layer_bytes);
        if (i) list->SetComputeRootShaderResourceView(3, features[(i - 1) % 2].resource->GetGPUVirtualAddress());
        dispatch(layers[i], head ? doubled : features[i % 2], iw + head, ih + head);
    }
    gpu.transition(destination, write_state);
    list->SetComputeRootShaderResourceView(3, doubled.resource->GetGPUVirtualAddress());
    list->SetComputeRootDescriptorTable(6, gpu.gpu(uav));
    list->SetPipelineState(combine.Get());
    list->Dispatch((w + 15) / 16, (h + 7) / 8, 1);
}
