#include "dis_flow.h"
#include <algorithm>
#include <stdexcept>
#include "kDisPrepare.h"
#include "kDisReduce.h"
#include "kDisSearch.h"
#include "kDisDensify.h"
#include "kDisRefine.h"
#include "kDisResize.h"

namespace {
// OpenCV DISOpticalFlow::create presets. The external guide scale is independent
// of the finest pyramid level at which the algorithm estimates motion.
struct Parameters { UINT finest, stride, iterations, refinement; };
constexpr Parameters presets[] = {
    {2, 4, 12, 0}, // Ultrafast
    {2, 4, 16, 5}, // Fast
    {1, 3, 25, 5}, // Medium
};
}

DisFlow::DisFlow(Gpu& gpu, UINT width, UINT height, FlowPreset preset)
    : gpu(gpu), width(width), height(height) {
    const auto params = presets[UINT(preset)];
    stride = params.stride;
    iterations = params.iterations;
    refinement = params.refinement;
    D3D12_DESCRIPTOR_RANGE ranges[]{{D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 0, 0, 0},
                                    {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 1, 0, 0},
                                    {D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 0, 0, 0}};
    D3D12_ROOT_PARAMETER args[4]{};
    for (UINT i = 0; i < 3; ++i) {
        args[i].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        args[i].DescriptorTable = {1, &ranges[i]};
    }
    args[3].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    args[3].Constants = {0, 0, sizeof(Constants) / sizeof(UINT)};
    const auto sampler = linear_clamp_sampler();
    root = gpu.signature({4, args, 1, &sampler, D3D12_ROOT_SIGNATURE_FLAG_NONE});
    prepare = gpu.compute(root.Get(), {kDisPrepare, sizeof(kDisPrepare)});
    reduce = gpu.compute(root.Get(), {kDisReduce, sizeof(kDisReduce)});
    search = gpu.compute(root.Get(), {kDisSearch, sizeof(kDisSearch)});
    densify = gpu.compute(root.Get(), {kDisDensify, sizeof(kDisDensify)});
    if (refinement) refine = gpu.compute(root.Get(), {kDisRefine, sizeof(kDisRefine)});
    resize = gpu.compute(root.Get(), {kDisResize, sizeof(kDisResize)});

    // Views 120..127 are reserved for the display filters. Each level owns
    // its views throughout the session, including while a command is in flight.
    UINT next = 38;
    auto allocate = [&](Image& image, UINT w, UINT h) {
        if (next + 2 > 120) throw std::runtime_error("DIS pyramid exceeds descriptor budget");
        constexpr auto format = DXGI_FORMAT_R16G16_FLOAT;
        image.texture = gpu.texture(w, h, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        image.srv = next;
        gpu.srv(image.texture.resource.Get(), format, next++);
        gpu.uav(image.texture.resource.Get(), format, next++);
    };
    UINT divisor = 1u << params.finest;
    while (divisor > 1 && std::min(width, height) < 8 * divisor) divisor /= 2;
    UINT w = flow_extent(width, divisor), h = flow_extent(height, divisor);
    for (auto& image : patches) allocate(image, flow_extent(w, stride), flow_extent(h, stride));
    for (;;) {
        auto& level = levels.emplace_back();
        level.width = w;
        level.height = h;
        allocate(level.pair, w, h);
        allocate(level.dense[0], w, h);
        if (refinement) allocate(level.dense[1], w, h);
        // Stop near 32 pixels on the long axis, keeping at least one 8x8 patch.
        if (std::max(w, h) <= 45 || std::min(w, h) < 16) break;
        w = flow_extent(w, 2);
        h = flow_extent(h, 2);
    }
}

void DisFlow::dispatch(ID3D12PipelineState* pipeline, const Constants& constants, UINT input, UINT other,
                       Texture& output, UINT uav, UINT groups_x, UINT groups_y) {
    gpu.transition(output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    gpu.list->SetPipelineState(pipeline);
    gpu.list->SetComputeRootDescriptorTable(0, gpu.gpu(input));
    gpu.list->SetComputeRootDescriptorTable(1, gpu.gpu(other));
    gpu.list->SetComputeRootDescriptorTable(2, gpu.gpu(uav));
    gpu.list->SetComputeRoot32BitConstants(3, sizeof(Constants) / sizeof(UINT), &constants, 0);
    gpu.list->Dispatch(groups_x, groups_y, 1);
    gpu.transition(output, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
}

void DisFlow::record(UINT current, UINT previous, Texture& output, UINT output_uav) {
    gpu.list->SetComputeRootSignature(root.Get());
    UINT input = current;
    for (auto& level : levels) {
        const UINT w = level.width, h = level.height;
        dispatch(&level == &levels.front() ? prepare.Get() : reduce.Get(),
                 {w, h}, input, previous, level.pair.texture, level.pair.srv + 1, flow_extent(w, 8), flow_extent(h, 8));
        input = level.pair.srv;
    }

    UINT seed = previous, seed_w = 0, seed_h = 0;
    for (auto it = levels.rbegin(); it != levels.rend(); ++it) {
        auto& level = *it;
        const UINT w = level.width, h = level.height, pair = level.pair.srv;
        Constants c{w, h, stride, iterations / 2, seed_w ? float(w) / seed_w : 0, seed_h ? float(h) / seed_h : 0,
                    seed_w ? 1u : 0u};
        const UINT nx = flow_extent(w, stride), ny = flow_extent(h, stride);
        dispatch(search.Get(), c, pair, seed, patches[0].texture, patches[0].srv + 1, nx, ny);
        // Read only the completed first pass when propagating neighboring
        // estimates. Overlapping patches never race each other on the GPU.
        c.search_pass = 2;
        c.iterations = iterations - c.iterations;
        dispatch(search.Get(), c, pair, patches[0].srv, patches[1].texture, patches[1].srv + 1, nx, ny);
        const UINT gx = flow_extent(w, 8), gy = flow_extent(h, 8);
        dispatch(densify.Get(), c, pair, patches[1].srv, level.dense[0].texture, level.dense[0].srv + 1, gx, gy);
        for (UINT i = 0; i < refinement; ++i) {
            auto& dst = level.dense[(i + 1) & 1];
            dispatch(refine.Get(), c, pair, level.dense[i & 1].srv, dst.texture, dst.srv + 1, gx, gy);
        }
        seed = level.dense[refinement & 1].srv;
        seed_w = w;
        seed_h = h;
    }
    dispatch(resize.Get(), {width, height, 0, 0, float(width) / seed_w, float(height) / seed_h},
             seed, previous, output, output_uav, flow_extent(width, 8), flow_extent(height, 8));
}
