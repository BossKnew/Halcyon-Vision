#pragma once

#include "vfx_interop.h"
#include <array>
#include <vector>

namespace halcyon::vfx {
// Halcyon Boost 1.1. High's first image encoder has independent batch lanes.
// On (A,B) -> (B,C), encode C in lane zero, join it to the saved encoding of
// B, then run every cross-image attention, motion and synthesis operation.
// Only called after the parent has verified the release and full DAG signature.
class SpatialFeatureCache {
    using ParamInfo = CUresult (CUDAAPI*)(CUfunction, size_t, size_t*, size_t*);
    ParamInfo info;
    decltype(&cuGraphKernelNodeGetParams) inspect;
    decltype(&cuGraphKernelNodeSetParams) update;
    decltype(&cuGraphAddMemcpyNode) copy;
    decltype(&cuGraphRemoveDependencies) unlink;
    decltype(&cuGraphAddDependencies) link;
    decltype(&cuMemAlloc) alloc;
    decltype(&cuMemFree) free_device;
    CUdeviceptr history{};
    size_t bytes{};

    struct Layout {
        CUdeviceptr first, second, packed_input, out_first, out_second, packed_output;
        unsigned width, height, channels, pitch;
    };
    struct Convolution {
        CUdeviceptr bindings[6];
        unsigned batch;
        std::array<unsigned char, 60> other;
    };
    static_assert(sizeof(Layout) == 64 && sizeof(Convolution) == 112);

    CUDA_KERNEL_NODE_PARAMS kernel(CUgraphNode node) const {
        CUDA_KERNEL_NODE_PARAMS k{};
        cuda_check(inspect(node, &k), "Inspect Boost image encoder");
        return k;
    }
    template<class T>
    T argument(const CUDA_KERNEL_NODE_PARAMS& k) const {
        size_t offset = 0, size = 0;
        cuda_check(info(k.func, 0, &offset, &size), "Inspect Boost encoder arguments");
        if (offset || size != sizeof(T) || !k.kernelParams || !k.kernelParams[0])
            throw std::runtime_error("Unrecognized Boost encoder arguments");
        T value;
        std::memcpy(&value, k.kernelParams[0], sizeof(value));
        return value;
    }
    template<class T>
    void set(CUgraphNode node, CUDA_KERNEL_NODE_PARAMS k, T& value) const {
        void* args[]{&value};
        k.kernelParams = args;
        cuda_check(update(node, &k), "Bind Boost image encoder");
    }

    void encode_next(const std::vector<CUgraphNode>& nodes) const {
        auto pack = kernel(nodes[5]);
        auto images = argument<Layout>(pack);
        if (pack.gridDimZ != 2 || !images.first || !images.second)
            throw std::runtime_error("Unrecognized Boost image batch");
        images.first = images.second;
        pack.gridDimZ = 1;
        set(nodes[5], pack, images);
        for (auto i : {6, 7, 15, 22}) {
            auto lane = kernel(nodes[i]);
            if (lane.gridDimZ != 2) throw std::runtime_error("Unrecognized Boost encoder grid");
            lane.gridDimZ = 1;
            cuda_check(update(nodes[i], &lane), "Schedule one encoder lane");
        }
        // The linear repack writes NHWC in batch-major order. Its second
        // image is dead on this path. Check the full launch size before trimming.
        auto repack = kernel(nodes[8]);
        const auto layout = argument<Layout>(repack);
        const uint64_t elements = uint64_t(layout.width) * layout.height * layout.channels;
        if (!elements || layout.channels != 32 || !repack.blockDimX ||
            repack.gridDimY != 1 || repack.gridDimZ != 1 ||
            repack.blockDimY != 1 || repack.blockDimZ != 1 ||
            repack.gridDimX != (2 * elements + repack.blockDimX - 1) / repack.blockDimX)
            throw std::runtime_error("Unrecognized Boost repack grid");
        repack.gridDimX = static_cast<unsigned>((elements + repack.blockDimX - 1) / repack.blockDimX);
        cuda_check(update(nodes[8], &repack), "Pack one encoder lane");
        for (auto i : {9, 11, 13, 16, 18, 20}) {
            auto prepare = kernel(nodes[i]);
            auto descriptor = argument<Convolution>(prepare);
            auto compute = kernel(nodes[i + 1]);
            if (descriptor.batch != 2 || compute.gridDimY != 1 || compute.gridDimZ != 1)
                throw std::runtime_error("Unrecognized Boost convolution batch");
            descriptor.batch = 1;
            set(nodes[i], prepare, descriptor);
            compute.gridDimX = (compute.gridDimX + 1) / 2;
            cuda_check(update(nodes[i + 1], &compute), "Schedule one convolution lane");
        }
    }

public:
    explicit SpatialFeatureCache(const Library& d)
        : info(d.symbol<ParamInfo>("cuFuncGetParamInfo")),
          inspect(d.symbol<decltype(inspect)>("cuGraphKernelNodeGetParams")),
          update(d.symbol<decltype(update)>("cuGraphKernelNodeSetParams")),
          copy(d.symbol<decltype(copy)>("cuGraphAddMemcpyNode")),
          unlink(d.symbol<decltype(unlink)>("cuGraphRemoveDependencies")),
          link(d.symbol<decltype(link)>("cuGraphAddDependencies")),
          alloc(d.symbol<decltype(alloc)>("cuMemAlloc_v2")),
          free_device(d.symbol<decltype(free_device)>("cuMemFree_v2")) {}
    ~SpatialFeatureCache() { if (history) free_device(history); }

    void schedule(CUgraph graph, CUcontext context, const std::vector<CUgraphNode>& nodes, bool adjacent) {
        const auto join = nodes.at(24);
        const auto consumer = nodes.at(25);
        auto pack = kernel(join);
        auto images = argument<Layout>(pack);
        if (!images.first || !images.second || images.channels != 224 ||
            images.width == 0 || images.width > 2048 || images.height == 0 || images.height > 2048)
            throw std::runtime_error("Unrecognized Boost spatial feature shape");
        const size_t size = size_t(images.width) * images.height * images.channels * sizeof(uint16_t);
        if (!history) {
            cuda_check(alloc(&history, size), "Allocate Boost spatial history");
            bytes = size;
        }
        if (size != bytes) throw std::runtime_error("Boost spatial history shape changed");
        CUdeviceptr next = images.second;
        if (adjacent) {
            encode_next(nodes);
            next = images.first;
            images.first = history;
            images.second = next;
            set(join, pack, images);
        }
        // Overwrite history only after the join read it, on the same stream.
        CUDA_MEMCPY3D save{};
        save.srcMemoryType = save.dstMemoryType = CU_MEMORYTYPE_DEVICE;
        save.srcDevice = next;
        save.dstDevice = history;
        save.WidthInBytes = size;
        save.Height = save.Depth = 1;
        CUgraphNode saved{};
        cuda_check(copy(&saved, graph, &join, 1, &save, context), "Record Boost spatial history");
        cuda_check(unlink(graph, &join, &consumer, 1), "Order Boost image join");
        cuda_check(link(graph, &saved, &consumer, 1), "Order Boost history update");
    }
};
}
