#pragma once

#include "halcyon_boost.h"
#include <array>
#include <string_view>
#include <vector>

namespace halcyon::vfx {
// The SDK uses persistent GPU buffers for an effect's lifetime. Capture a run
// after its normal warm-up, then retain just the work needed for this phase.
// With a changed input pair replay the complete captured SDK computation.
class VfgPairGraph {
    using GetName = CUresult (CUDAAPI*)(const char**, CUfunction);
    decltype(&cuStreamBeginCapture) begin;
    decltype(&cuStreamEndCapture) end;
    decltype(&cuGraphDestroy) destroy;
    decltype(&cuGraphGetRootNodes) roots;
    decltype(&cuGraphGetNodes) nodes;
    decltype(&cuGraphNodeGetDependentNodes) children;
    decltype(&cuGraphNodeGetType) type;
    decltype(&cuGraphKernelNodeGetParams) params;
    GetName name;
    decltype(&cuGraphInstantiate) instantiate;
    decltype(&cuGraphDestroyNode) remove;
    decltype(&cuGraphExecDestroy) release;
    decltype(&cuGraphLaunch) launch;
    // Image rotation is independent of multiplier and phase. Captures embed
    // the two image bindings and the selected fraction in their parameters.
    enum Phase { Full, Temporal, Adjacent };
    // Groups four and five use 3/8, 5/8 and 1/2, 3/4 respectively. Never replay a
    // graph captured for the ordinary 1/3 and 2/3 positions on that grid.
    CUgraphExec phases[2][5][3][3]{};
    std::unique_ptr<SpatialFeatureCache> spatial;
    bool spatial_enabled = true;
    bool history_valid = false;

    struct Captured {
        CUgraph graph{};
        decltype(&cuGraphDestroy) destroy;
        ~Captured() { if (graph) destroy(graph); }
    };

    CUgraphExec record(Session& session, void* effect, unsigned quality, Phase mode) {
        Captured captured{nullptr, destroy};
        cuda_check(begin(session.stream, CU_STREAM_CAPTURE_MODE_THREAD_LOCAL), "Begin VFG graph capture");
        const int ran = session.run(effect, 1);
        // End even an invalidated capture before trying the ordinary SDK run.
        cuda_check(end(session.stream, &captured.graph), "End VFG graph capture");
        session.checked(ran, "Capture NVIDIA VFG");

        size_t count = 0, number = 0;
        cuda_check(nodes(captured.graph, nullptr, &count), "Count VFG operations");
        cuda_check(roots(captured.graph, nullptr, &number), "Find VFG graph entry");
        if (number != 1 || count > 512) throw std::runtime_error("Unrecognized NVIDIA VFG graph topology");
        CUgraphNode node{};
        cuda_check(roots(captured.graph, &node, &number), "Read VFG graph entry");
        std::vector<CUgraphNode> prefix;
        uint64_t signature = 14695981039346656037ull;
        const auto boundary = quality == 2 ? "dim32_native_block0_concat_nhwc_padded" :
            quality == 1 ? "model_medium_conv_proj2" : "model_small_attn2";
        bool in_prefix = true;
        size_t visited = 0;
        while (node && visited++ < count) {
            CUgraphNodeType kind{};
            cuda_check(type(node, &kind), "Inspect VFG graph operation");
            const char* label = "copy";
            if (kind == CU_GRAPH_NODE_TYPE_KERNEL) {
                CUDA_KERNEL_NODE_PARAMS kernel{};
                cuda_check(params(node, &kernel), "Inspect VFG dispatch");
                cuda_check(name(&label, kernel.func), "Identify VFG dispatch");
            } else if (kind != CU_GRAPH_NODE_TYPE_MEMCPY) {
                throw std::runtime_error("Unsupported operation in VFG graph");
            }
            // Hash operation names in dependency order, independently of
            // addresses and phase. Unknown schedules use ordinary inference.
            const std::string_view stage(label);
            for (unsigned char c : stage) signature = (signature ^ c) * 1099511628211ull;
            signature *= 1099511628211ull;
            if (stage == boundary)
                in_prefix = false;
            if (in_prefix) prefix.push_back(node);
            size_t next = 0;
            cuda_check(children(node, nullptr, &next), "Inspect VFG graph ordering");
            if (next > 1) throw std::runtime_error("Branched VFG graph requires native inference");
            if (next == 0) break;
            CUgraphNode child{};
            cuda_check(children(node, &child, &next), "Follow VFG graph dependency");
            node = child;
        }
        // Low keeps the projection output live but overwrites its input in
        // the temporal head. Medium instead needs the projection re-run.
        const bool known = quality == 2
            ? signature == 0x4bae5916a170cef1ull && prefix.size() == 132
            : (quality == 1 && signature == 0x36a4643e940e1360ull && prefix.size() == 17) ||
              (quality == 0 && signature == 0x371031d54c0d0732ull && prefix.size() == 18);
        if (!known || visited != count)
            throw std::runtime_error("Unverified VFG feature layout " + std::to_string(signature));

        // These are leading nodes in a verified linear graph. Removing them
        // leaves the temporal head as the only work in this executable.
        if (spatial_enabled && quality == 2 && mode != Temporal) {
            if (!spatial) spatial = std::make_unique<SpatialFeatureCache>(session.cuda.driver);
            spatial->schedule(captured.graph, session.context, prefix, mode == Adjacent);
        }
        if (mode == Temporal) for (auto operation : prefix)
            cuda_check(remove(operation), "Prune cached VFG operations");
        CUgraphExec executable{};
        cuda_check(instantiate(&executable, captured.graph, nullptr, nullptr, 0), "Compile VFG phase");
        return executable;
    }

public:
    explicit VfgPairGraph(const Library& driver)
        : begin(driver.symbol<decltype(begin)>("cuStreamBeginCapture_v2")),
          end(driver.symbol<decltype(end)>("cuStreamEndCapture")),
          destroy(driver.symbol<decltype(destroy)>("cuGraphDestroy")),
          roots(driver.symbol<decltype(roots)>("cuGraphGetRootNodes")),
          nodes(driver.symbol<decltype(nodes)>("cuGraphGetNodes")),
          children(driver.symbol<decltype(children)>("cuGraphNodeGetDependentNodes")),
          type(driver.symbol<decltype(type)>("cuGraphNodeGetType")),
          params(driver.symbol<decltype(params)>("cuGraphKernelNodeGetParams")),
          name(driver.symbol<GetName>("cuFuncGetName")),
          instantiate(driver.symbol<decltype(instantiate)>("cuGraphInstantiate_v2")),
          remove(driver.symbol<decltype(remove)>("cuGraphDestroyNode")),
          release(driver.symbol<decltype(release)>("cuGraphExecDestroy")),
          launch(driver.symbol<decltype(launch)>("cuGraphLaunch")) {}

    ~VfgPairGraph() {
        for (auto& rotation : phases)
            for (auto& multiplier : rotation)
                for (auto& phase : multiplier)
                    for (auto executable : phase) if (executable) release(executable);
    }
    void invalidate() { history_valid = false; }
    template<class BindOutput>
    bool run(Session& session, void* effect, unsigned quality, unsigned previous, unsigned multiplier, unsigned index,
             unsigned grid, bool reuse, bool continues, BindOutput bind_output) {
        if (previous > 1 || multiplier < 2 || multiplier > 4 || index == 0 || index >= multiplier || (grid && (multiplier != 3 || (grid != 4 && grid != 8))))
            throw std::runtime_error("Invalid VFG phase");
        auto mode = reuse ? Temporal : (quality == 2 && continues && history_valid ? Adjacent : Full);
        auto compile = [&](Phase selected) {
            auto& phase = phases[previous][grid == 4 ? 4 : grid == 8 ? 3 : multiplier - 2][index - 1][selected];
            if (!phase) {
                bind_output();
                phase = record(session, effect, quality, selected);
            }
            return phase;
        };
        CUgraphExec executable{};
        try { executable = compile(mode); }
        catch (const std::exception&) {
            if (!spatial_enabled || quality != 2 || mode == Temporal) throw;
            // An unsupported single-image layout can still use the verified
            // 0.6.1 pair graph. Existing executables retain their history storage.
            spatial_enabled = false;
            session.gpu.note(Gpu::NoSpatialReuse);
            history_valid = false;
            mode = Full;
            executable = compile(mode);
        }
        cuda_check(launch(executable, session.stream), "Submit cached VFG phase");
        if (mode != Temporal) history_valid = spatial_enabled && quality == 2;
        return mode == Adjacent;
    }
};
}
