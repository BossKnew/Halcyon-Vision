#include "gpu.h"
#include "kMemcGuide.h"
#include "kMemcShrink.h"
#include "kMemcCoarse.h"
#include "kMemcMatch.h"
#include "kMemcResolve.h"
#include "kMemcPolish.h"
#include "kMemcStabilize.h"
#include "kMemcWarp.h"

namespace {
const auto readable = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
constexpr auto writable = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
constexpr UINT guide0 = Gpu::memc_view, half0 = guide0 + 4, quarter0 = half0 + 4;
constexpr UINT wide = quarter0 + 4, middle = wide + 2;
constexpr UINT detail = middle + 2, vectors = detail + 2;
static_assert(vectors + 2 <= Gpu::hud_view);

struct Memc {
    Gpu& gpu;
    UINT width, height;
    Texture guide[2], reduced[2], tiny[2], coarse, medium, fine, motion;
    UINT last = 0;
    ComPtr<ID3D12RootSignature> root;
    ComPtr<ID3D12PipelineState> synth, reduce, shrink, broad, search, resolve, polish, stabilize;
    ComPtr<ID3D12QueryHeap> times;
    ComPtr<ID3D12Resource> readback;
    const uint64_t* ticks = nullptr;
    uint64_t fence = 0;
    FenceEvent ready;

    Memc(Gpu& device, UINT w, UINT h) : gpu(device), width(w), height(h) {
        D3D12_DESCRIPTOR_RANGE ranges[4]{};
        D3D12_ROOT_PARAMETER params[5]{};
        for (UINT i = 0; i < 4; ++i) {
            ranges[i] = {i == 3 ? D3D12_DESCRIPTOR_RANGE_TYPE_UAV : D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                         1, i == 3 ? 0u : i, 0, 0};
            params[i].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
            params[i].DescriptorTable = {1, &ranges[i]};
        }
        params[4].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        params[4].Constants = {0, 0, 6};
        const auto linear = linear_clamp_sampler();
        root = gpu.signature({5, params, 1, &linear, D3D12_ROOT_SIGNATURE_FLAG_NONE});
        reduce = gpu.compute(root.Get(), {kMemcGuide, sizeof(kMemcGuide)});
        shrink = gpu.compute(root.Get(), {kMemcShrink, sizeof(kMemcShrink)});
        broad = gpu.compute(root.Get(), {kMemcCoarse, sizeof(kMemcCoarse)});
        resolve = gpu.compute(root.Get(), {kMemcResolve, sizeof(kMemcResolve)});
        polish = gpu.compute(root.Get(), {kMemcPolish, sizeof(kMemcPolish)});
        stabilize = gpu.compute(root.Get(), {kMemcStabilize, sizeof(kMemcStabilize)});
        search = gpu.compute(root.Get(), {kMemcMatch, sizeof(kMemcMatch)});
        synth = gpu.compute(root.Get(), {kMemcWarp, sizeof(kMemcWarp)});
        for (UINT i = 0; i < 2; ++i) {
            guide[i] = field(w, h, DXGI_FORMAT_R8_UNORM, guide0 + 2 * i);
            reduced[i] = field((w + 1) / 2, (h + 1) / 2, DXGI_FORMAT_R8_UNORM, half0 + 2 * i);
            tiny[i] = field((w + 3) / 4, (h + 3) / 4, DXGI_FORMAT_R8_UNORM, quarter0 + 2 * i);
        }
        constexpr auto flowFormat = DXGI_FORMAT_R16G16B16A16_FLOAT;
        coarse = field((w + 31) / 32, (h + 31) / 32, flowFormat, wide);
        medium = field((w + 15) / 16, (h + 15) / 16, flowFormat, middle);
        fine = field((w + 7) / 8, (h + 7) / 8, flowFormat, detail);
        motion = field((w + 7) / 8, (h + 7) / 8, flowFormat, vectors);
        D3D12_QUERY_HEAP_DESC desc{D3D12_QUERY_HEAP_TYPE_TIMESTAMP, 2, 0};
        check(gpu.device->CreateQueryHeap(&desc, IID_PPV_ARGS(&times)), "Create MEMC timestamps");
        readback = gpu.buffer(2 * sizeof(uint64_t), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        void* data = nullptr;
        check(readback->Map(0, nullptr, &data), "Map MEMC timestamps");
        ticks = static_cast<const uint64_t*>(data);
        gpu.memc_active = true;
    }

    ~Memc() {
        gpu.memc_active = false;
        // A skipped or cancelled pair may still own the private descriptors.
        if (gpu.fence->GetCompletedValue() < fence) {
            try { gpu.drain(); } catch (...) {}
        }
    }

    Texture field(UINT w, UINT h, DXGI_FORMAT format, UINT view) {
        auto tex = gpu.texture(w, h, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        gpu.srv(tex.resource.Get(), format, view);
        gpu.uav(tex.resource.Get(), format, view + 1);
        return tex;
    }

    void dispatch(ID3D12PipelineState* pipeline, UINT a, UINT b, UINT input, UINT dst, Texture& target,
                  UINT w, UINT h, float fraction = 0.5f, UINT divisor = 1) {
        gpu.transition(target, writable);
        auto* cmd = gpu.list.Get();
        cmd->SetPipelineState(pipeline);
        cmd->SetComputeRootDescriptorTable(0, gpu.gpu(a));
        cmd->SetComputeRootDescriptorTable(1, gpu.gpu(b));
        cmd->SetComputeRootDescriptorTable(2, gpu.gpu(input));
        cmd->SetComputeRootDescriptorTable(3, gpu.gpu(dst + 1));
        struct Config { UINT w, h, gw, gh; float t; UINT hdr; };
        const Config args{w, h, (width + divisor - 1) / divisor, (height + divisor - 1) / divisor,
                          fraction, UINT(gpu.transfer != 0)};
        cmd->SetComputeRoot32BitConstants(4, 6, &args, 0);
        const UINT group = pipeline == reduce.Get() || pipeline == shrink.Get() || pipeline == synth.Get() ? 16 : 8;
        cmd->Dispatch((w + group - 1) / group, (h + 7) / 8, 1);
        gpu.transition(target, readable);
    }

    UINT submit(UINT previous, UINT current, bool reuse, float fraction) {
        const UINT output = gpu.reserve();
        try {
            gpu.begin();
            gpu.list->EndQuery(times.Get(), D3D12_QUERY_TYPE_TIMESTAMP, 0);
            gpu.list->SetComputeRootSignature(root.Get());
            gpu.transition(gpu.generation_input(previous), readable);
            gpu.transition(gpu.generation_input(current), readable);
            const UINT a = gpu.generation_view(previous), b = gpu.generation_view(current);
            {
                // Consecutive pairs share one endpoint. Keep its entire
                // pyramid and rebuild only the levels that changed.
                const UINT next = last ^ 1u;
                const UINT before = guide0 + 2 * last, after = guide0 + 2 * next;
                auto prepare = [&](UINT source, UINT index, UINT view) {
                    dispatch(reduce.Get(), source, source, source, view, guide[index], width, height);
                    const UINT half = half0 + 2 * index;
                    dispatch(shrink.Get(), view, view, view, half, reduced[index], (width + 1) / 2, (height + 1) / 2);
                    dispatch(shrink.Get(), half, half, half, quarter0 + 2 * index, tiny[index], (width + 3) / 4,
                             (height + 3) / 4, fraction, 2);
                };
                if (!reuse) prepare(a, last, before);
                prepare(b, next, after);
                dispatch(broad.Get(), quarter0 + 2 * last, quarter0 + 2 * next, before, wide, coarse,
                         (width + 31) / 32, (height + 31) / 32, fraction, 4);
                dispatch(search.Get(), half0 + 2 * last, half0 + 2 * next, wide, middle, medium,
                         (width + 15) / 16, (height + 15) / 16, fraction, 2);
                const UINT cols = (width + 7) / 8, rows = (height + 7) / 8;
                dispatch(search.Get(), before, after, middle, detail, fine, cols, rows);
                dispatch(resolve.Get(), before, after, detail, vectors, motion, cols, rows, fraction);
                // Ping-pong the two finest fields after Resolve consumes
                // both endpoint tracks. No per-frame allocations or readbacks.
                dispatch(polish.Get(), a, b, vectors, detail, fine, cols, rows, fraction);
                dispatch(stabilize.Get(), a, b, detail, vectors, motion, cols, rows, fraction);
                last = next;
            }
            auto& slot = gpu.slots[output];
            slot.source_peak = gpu.slots[current].source_peak;
            slot.scene_light = gpu.slots[current].scene_light;
            dispatch(synth.Get(), a, b, vectors, gpu.generated_view(current, output), gpu.generated_target(current, output),
                     gpu.width, gpu.height, fraction);
            gpu.restore_hud(previous, current, output, fraction);
            gpu.list->EndQuery(times.Get(), D3D12_QUERY_TYPE_TIMESTAMP, 1);
            gpu.list->ResolveQueryData(times.Get(), D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, readback.Get(), 0);
            fence = gpu.end();
            // Rust can release both sources immediately on a cut or seek.
            slot.fence = gpu.slots[previous].fence = gpu.slots[current].fence = fence;
            return output;
        } catch (...) {
            gpu.release(output);
            throw;
        }
    }
};
}

extern "C" Memc* hal_memc_create(Gpu* gpu, UINT width, UINT height) {
    Memc* result = nullptr;
    command([&] { result = new Memc(*gpu, width, height); });
    return result;
}

extern "C" void hal_memc_destroy(Memc* m) { delete m; }

extern "C" int hal_memc_submit(Memc* m, UINT previous, UINT current, UINT reuse, float fraction, UINT* slot) {
    return command([&] { *slot = m->submit(previous, current, reuse != 0, fraction); });
}

extern "C" HANDLE hal_memc_event(Memc* m) {
    return m->ready.pending(m->gpu.fence.Get(), m->fence);
}

extern "C" int hal_memc_complete(Memc* m, double* ms) {
    if (m->gpu.fence->GetCompletedValue() < m->fence) return 0;
    *ms = double(m->ticks[1] - m->ticks[0]) * 1000.0 / double(m->gpu.timestamp_frequency);
    return 1;
}
