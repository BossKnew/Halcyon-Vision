#include "flow.h"
#include "dis_flow.h"
#include "library.h"

#include <nvOpticalFlowD3D12.h>
#include <chrono>
#include <cmath>
#include <cstring>
#include <stdexcept>
#include <vector>
#include "kGuideColor.h"
#include "kGuidePq.h"
#include "kMotionPq.h"
#include "kMotionColor.h"
#include "kExpandFlow.h"

struct AmdFlow;
extern "C" AmdFlow* hal_amd_flow_create(Gpu*, UINT, UINT);
extern "C" void hal_amd_flow_destroy(AmdFlow*);
extern "C" void hal_amd_flow_dispatch(AmdFlow*, ID3D12GraphicsCommandList*, ID3D12Resource*, ID3D12Resource*, bool);

namespace {
using Clock = std::chrono::steady_clock;
constexpr DXGI_FORMAT rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
constexpr DXGI_FORMAT nvof_input = DXGI_FORMAT_B8G8R8A8_UNORM;
constexpr DXGI_FORMAT grid_format = DXGI_FORMAT_R16G16_SINT;
constexpr unsigned guide_uavs = 24;

void nvof(NV_OF_STATUS result, const char* operation) {
    if (result != NV_OF_SUCCESS)
        throw std::runtime_error(std::string(operation) + " (NVOFA " + std::to_string(result) + ")");
}
}

struct OpticalFlow {
    Gpu& gpu;
    const UINT width, height;
    const FlowProvider provider;
    const FlowPreset preset;
    const UINT grid, columns, rows;
    static constexpr UINT raw_view = 26, motion_view = 27, guide_view = 32;
    Texture guides[2], raw, motion, cost;
    UINT current_guide = 0;
    ComPtr<ID3D12RootSignature> root;
    ComPtr<ID3D12PipelineState> downsample, expand;
    ComPtr<ID3D12PipelineState> downsample_bgra;
    Library driver;
    NV_OF_D3D12_API_FUNCTION_LIST functions{};
    NvOFHandle hardware = nullptr;
    NvOFGPUBufferHandle registration[4]{};
    ComPtr<ID3D12Fence> hardware_fence;
    ComPtr<ID3D12Fence> registration_fence;
    FenceEvent ready;
    uint64_t registered = 0;
    uint64_t signal = 0;
    uint64_t consumed = 0;
    uint64_t latest = UINT64_MAX;
    uint64_t reference_id = UINT64_MAX;
    bool expanded = false;
    AmdFlow* amd = nullptr;
    std::unique_ptr<DisFlow> dis;

    OpticalFlow(Gpu& gpu, FlowProvider mode, FlowPreset quality, UINT width, UINT height)
        : gpu(gpu), width(width), height(height), provider(mode), preset(quality), grid(mode == FlowProvider::Nvofa ? 4 : 8),
          columns((width + grid - 1) / grid), rows((height + grid - 1) / grid) {}

    ~OpticalFlow() {
        wait_registration();
        if (hardware_fence && signal && hardware_fence->GetCompletedValue() < signal) {
            Event done{CreateEventW(nullptr, FALSE, FALSE, nullptr)};
            if (done.handle && SUCCEEDED(hardware_fence->SetEventOnCompletion(signal, done.handle)))
                WaitForSingleObject(done.handle, 2000);
        }
        if (hardware) {
            for (auto index : {3, 2, 1, 0}) {
                auto buffer = registration[index];
                if (!buffer) continue;
                NV_OF_UNREGISTER_RESOURCE_PARAMS_D3D12 params{buffer};
                functions.nvOFUnregisterResourceD3D12(&params);
            }
            cost.resource.Reset();
            raw.resource.Reset();
            guides[1].resource.Reset();
            guides[0].resource.Reset();
            functions.nvOFDestroy(hardware);
        }
        hal_amd_flow_destroy(amd);
    }

    bool supports_cost() const {
        if (!functions.nvOFGetSurfaceFormatCountD3D12 || !functions.nvOFGetSurfaceFormatD3D12) return false;
        uint32_t count = 0;
        if (functions.nvOFGetSurfaceFormatCountD3D12(hardware, NV_OF_BUFFER_USAGE_COST, NV_OF_MODE_OPTICALFLOW, &count)
                != NV_OF_SUCCESS || !count) return false;
        std::vector<DXGI_FORMAT> formats(count);
        if (functions.nvOFGetSurfaceFormatD3D12(hardware, NV_OF_BUFFER_USAGE_COST, NV_OF_MODE_OPTICALFLOW, formats.data())
                != NV_OF_SUCCESS) return false;
        for (auto format : formats) if (format == DXGI_FORMAT_R8_UINT) return true;
        return false;
    }

    void ensure_motion() {
        if (motion.resource) return;
        motion = gpu.texture(width, height, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        gpu.uav(motion.resource.Get(), DXGI_FORMAT_R16G16_FLOAT, motion_view);
    }

    void initialize_textures_and_pipelines() {
        const auto uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        for (UINT index = 0; index < 2; ++index) {
            if (provider == FlowProvider::Nvofa) {
                guides[index] = gpu.texture(width, height, nvof_input, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
                gpu.device->CreateRenderTargetView(guides[index].resource.Get(), nullptr, gpu.rtv(UINT(gpu.back_buffers.size()) + index));
            } else {
                guides[index] = gpu.texture(width, height, rgba, uav);
                gpu.uav(guides[index].resource.Get(), rgba, guide_uavs + index);
            }
            gpu.srv(guides[index].resource.Get(), provider == FlowProvider::Nvofa ? nvof_input : rgba, guide_view + index);
        }
        if (provider != FlowProvider::Dis) {
            raw = gpu.texture(columns, rows, grid_format, uav);
            gpu.srv(raw.resource.Get(), grid_format, raw_view);
        }
        // NR resolves the grid straight into the source slot. Keep a private
        // surface only for DIS or for readers that request a standalone field.
        if (provider == FlowProvider::Dis || !gpu.nr || gpu.nr_reference) ensure_motion();

        D3D12_DESCRIPTOR_RANGE ranges[]{{D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 0, 0, 0},
                                      {D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 0, 0, 0},
                                      {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 3, 1, 0, 0}};
        D3D12_ROOT_PARAMETER params[4]{};
        params[0].ParameterType = params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[0].DescriptorTable = {1, &ranges[0]};
        params[1].DescriptorTable = {1, &ranges[1]};
        params[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        params[2].Constants = {0, 0, 8};
        params[3].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[3].DescriptorTable = {1, &ranges[2]};
        const auto linear = linear_clamp_sampler();
        root = gpu.signature({4, params, 1, &linear, D3D12_ROOT_SIGNATURE_FLAG_NONE});
        if (provider != FlowProvider::Nvofa)
            downsample = gpu.transfer ? gpu.compute(root.Get(), {kGuidePq, sizeof(kGuidePq)})
                                      : gpu.compute(root.Get(), {kGuideColor, sizeof(kGuideColor)});
        if (provider != FlowProvider::Dis) expand = gpu.compute(root.Get(), {kExpandFlow, sizeof(kExpandFlow)});
    }

    // False requests one fresh session without the optional cost output.
    bool initialize(bool allow_cost) {
        initialize_textures_and_pipelines();
        if (provider == FlowProvider::Nvofa) {
            downsample_bgra = gpu.transfer ? gpu.blit_pipeline(nvof_input, {kMotionPq, sizeof(kMotionPq)})
                                           : gpu.blit_pipeline(nvof_input, {kMotionColor, sizeof(kMotionColor)});
            driver.load(L"nvofapi64.dll", LOAD_LIBRARY_SEARCH_SYSTEM32);
            auto create = driver.symbol<decltype(&NvOFAPICreateInstanceD3D12)>("NvOFAPICreateInstanceD3D12");
            nvof(create(NV_OF_API_VERSION, &functions), "Load NVOFA D3D12 API");
            nvof(functions.nvCreateOpticalFlowD3D12(gpu.device.Get(), &hardware), "Create NVOFA context");
            NV_OF_INIT_PARAMS options{};
            options.width = width;
            options.height = height;
            options.outGridSize = NV_OF_OUTPUT_VECTOR_GRID_SIZE_4;
            options.mode = NV_OF_MODE_OPTICALFLOW;
            constexpr NV_OF_PERF_LEVEL levels[]{NV_OF_PERF_LEVEL_FAST, NV_OF_PERF_LEVEL_MEDIUM, NV_OF_PERF_LEVEL_SLOW};
            options.perfLevel = levels[static_cast<UINT>(preset)];
            options.predDirection = NV_OF_PRED_DIRECTION_FORWARD;
            options.inputBufferFormat = NV_OF_BUFFER_FORMAT_ABGR8;
            options.enableOutputCost = allow_cost && supports_cost() ? NV_OF_TRUE : NV_OF_FALSE;
            const auto status = functions.nvOFInit(hardware, &options);
            if (options.enableOutputCost && status != NV_OF_SUCCESS) return false;
            nvof(status, "Initialize NVOFA");
            check(gpu.device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&hardware_fence)), "Create NVOFA fence");
            check(gpu.device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&registration_fence)), "Create NVOFA registration fence");
            nvof(register_resource(guides[0], 0), "Register NVOFA input");
            nvof(register_resource(guides[1], 1), "Register NVOFA input");
            nvof(register_resource(raw, 2), "Register NVOFA output");
            if (options.enableOutputCost) {
                cost = gpu.texture(columns, rows, DXGI_FORMAT_R8_UINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
                if (register_resource(cost, 3) != NV_OF_SUCCESS) return false;
            }
            if (!wait_registration())
                throw GpuError{DXGI_ERROR_DEVICE_HUNG, "NVOFA texture registration timeout"};
        } else if (provider == FlowProvider::Dis) {
            dis = std::make_unique<DisFlow>(gpu, width, height, preset);
        } else {
            amd = hal_amd_flow_create(&gpu, width, height);
        }
        // A typed null SRV reads zero. Without hardware cost we still measure the
        // match between the current guide and the reprojected previous guide.
        gpu.srv(cost.resource.Get(), DXGI_FORMAT_R8_UINT, guide_view + 2);
        return true;
    }

    NV_OF_STATUS register_resource(Texture& texture, UINT index) {
        NV_OF_REGISTER_RESOURCE_PARAMS_D3D12 params{};
        params.resource = texture.resource.Get();
        params.hOFGpuBuffer = &registration[index];
        params.inputFencePoint = {registration_fence.Get(), registered};
        params.outputFencePoint = {registration_fence.Get(), registered + 1};
        const auto status = functions.nvOFRegisterResourceD3D12(hardware, &params);
        if (status == NV_OF_SUCCESS) ++registered;
        return status;
    }

    bool wait_registration() noexcept {
        if (!registered || registration_fence->GetCompletedValue() >= registered) return true;
        Event done{CreateEventW(nullptr, FALSE, FALSE, nullptr)};
        return done.handle && SUCCEEDED(registration_fence->SetEventOnCompletion(registered, done.handle))
            && WaitForSingleObject(done.handle, 2000) == WAIT_OBJECT_0;
    }

    void dispatch(ID3D12PipelineState* pipeline, UINT source, UINT dest, float scale) {
        struct Constants { UINT width, height, grid, columns, rows; float scale; UINT current, filter; };
        const UINT filter = provider == FlowProvider::FidelityFx ? UINT(preset) : 1;
        const Constants constants{width, height, grid, columns, rows, scale, current_guide, filter};
        gpu.list->SetComputeRootSignature(root.Get());
        gpu.list->SetPipelineState(pipeline);
        gpu.list->SetComputeRootDescriptorTable(0, gpu.gpu(source));
        gpu.list->SetComputeRootDescriptorTable(1, gpu.gpu(dest));
        gpu.list->SetComputeRoot32BitConstants(2, 8, &constants, 0);
        if (pipeline == expand.Get()) gpu.list->SetComputeRootDescriptorTable(3, gpu.gpu(guide_view));
        gpu.list->Dispatch((width + 15) / 16, (height + 7) / 8, 1);
    }

    void down(UINT slot, UINT destination) {
        auto& output = guides[destination];
        auto& input = gpu.slots[slot].color;
        gpu.transition(input, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        if (provider == FlowProvider::Nvofa) {
            gpu.transition(output, D3D12_RESOURCE_STATE_RENDER_TARGET);
            gpu.blit(slot * 2, gpu.rtv(UINT(gpu.back_buffers.size()) + destination), {0, 0, float(width), float(height), 0, 1},
                     {0, 0, LONG(width), LONG(height)}, downsample_bgra.Get());
            gpu.transition(output, D3D12_RESOURCE_STATE_COMMON);
            return;
        }
        gpu.transition(output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        dispatch(downsample.Get(), slot * 2, guide_uavs + destination, 1);
        gpu.transition(output, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    }

    ID3D12Fence* completion() const { return provider == FlowProvider::Nvofa ? hardware_fence.Get() : gpu.fence.Get(); }
    bool finished() const { return completion()->GetCompletedValue() >= signal; }
};

OpticalFlow* create_flow(Gpu& gpu, FlowProvider provider, FlowPreset preset, UINT width, UINT height) {
    auto flow = std::make_unique<OpticalFlow>(gpu, provider, preset, width, height);
    if (!flow->initialize(true)) {
        // Some drivers advertise the format but reject it for a given mode.
        flow.reset();
        flow = std::make_unique<OpticalFlow>(gpu, provider, preset, width, height);
        flow->initialize(false);
    }
    if (provider == FlowProvider::Nvofa && !flow->cost.resource) gpu.note(Gpu::NoCost);
    return flow.release();
}

void destroy_flow(OpticalFlow* flow) { delete flow; }

bool matches_flow(const OpticalFlow& flow, FlowProvider provider, FlowPreset preset, UINT width, UINT height) {
    return flow.provider == provider && flow.preset == preset && flow.width == width && flow.height == height;
}

extern "C" UINT hal_gpu_flow_usage(Gpu* gpu, FlowUsage* out) {
    *out = gpu->flow_usage;
    return gpu->flow ? 1u : 0u;
}

bool kickoff_flow(OpticalFlow& flow, UINT previous, UINT current, uint64_t previous_id, uint64_t current_id, bool shared) {
    auto& gpu = flow.gpu;
    const bool same_pair = flow.latest == current_id && flow.reference_id == previous_id;
    // Standalone XeSS has one reusable dense field. Admission can retry
    // while the previous pair is busy. Shared consumers own per-slot copies.
    if (!shared && same_pair) return true;
    if (!shared && (!flow.finished() || flow.consumed > gpu.fence->GetCompletedValue())) return false;
    const bool rebase = flow.latest != previous_id;
    // Keep descriptors and NVOFA registrations immutable. Rotate only after the
    // previous hardware write and the graphics read of both guides are complete.
    const UINT reference = flow.current_guide, input_guide = reference ^ 1u;
    if (shared) gpu.begin_source();
    else gpu.begin();
    gpu.list->EndQuery(gpu.upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, Gpu::effects_queries + current * 4);
    if (same_pair) { gpu.end(); return true; }
    flow.latest = UINT64_MAX;
    flow.down(current, input_guide);
    if (rebase) flow.down(previous, reference);
    if (flow.provider == FlowProvider::Nvofa) {
        gpu.transition(flow.guides[reference], D3D12_RESOURCE_STATE_COMMON);
        gpu.transition(flow.raw, D3D12_RESOURCE_STATE_COMMON);
        if (flow.cost.resource) gpu.transition(flow.cost, D3D12_RESOURCE_STATE_COMMON);
    } else if (flow.dis) {
        flow.dis->record(flow.guide_view + input_guide, flow.guide_view + reference, flow.motion, flow.motion_view);
    } else {
        gpu.transition(flow.raw, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        if (rebase) {
            hal_amd_flow_dispatch(flow.amd, gpu.list.Get(), flow.guides[reference].resource.Get(), flow.raw.resource.Get(), true);
            ++gpu.flow_usage.reference_primes;
        }
        hal_amd_flow_dispatch(flow.amd, gpu.list.Get(), flow.guides[input_guide].resource.Get(), flow.raw.resource.Get(), false);
    }
    const auto converted = gpu.end();
    gpu.slots[current].fence = converted;
    if (rebase) gpu.slots[previous].fence = converted;
    if (flow.provider == FlowProvider::Nvofa) {
        NV_OF_FENCE_POINT input{gpu.fence.Get(), converted};
        NV_OF_FENCE_POINT output{flow.hardware_fence.Get(), flow.signal + 1};
        NV_OF_EXECUTE_INPUT_PARAMS_D3D12 request{};
        request.inputFrame = flow.registration[input_guide];
        request.referenceFrame = flow.registration[reference];
        request.disableTemporalHints = rebase ? NV_OF_TRUE : NV_OF_FALSE;
        request.numFencePoints = 1;
        request.fencePoint = &input;
        NV_OF_EXECUTE_OUTPUT_PARAMS_D3D12 result{};
        result.outputBuffer = flow.registration[2];
        result.outputCostBuffer = flow.registration[3];
        result.fencePoint = &output;
        nvof(flow.functions.nvOFExecuteD3D12(flow.hardware, &request, &result), "Dispatch NVOFA optical flow");
        ++flow.signal;
        // Both direct XeSS input and cached vectors are expanded on the direct
        // queue. Order that read on the GPU, without a CPU fence round trip.
        check(gpu.queue->Wait(flow.hardware_fence.Get(), flow.signal), "Wait for optical flow vectors");
    } else {
        flow.signal = converted;
    }
    flow.current_guide = input_guide;
    flow.latest = current_id;
    flow.reference_id = previous_id;
    ++gpu.flow_usage.searches;
    flow.expanded = false;
    return true;
}

static void expand_into(OpticalFlow& flow, Texture& target, UINT view) {
    auto& gpu = flow.gpu;
    gpu.transition(flow.raw, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    for (auto& guide : flow.guides) gpu.transition(guide, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    if (flow.cost.resource) gpu.transition(flow.cost, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    gpu.transition(target, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    flow.dispatch(flow.expand.Get(), flow.raw_view, view, flow.provider == FlowProvider::Nvofa ? 1.0f / 32.0f : 1.0f);
}

Texture& expand_flow(OpticalFlow& flow) {
    auto& gpu = flow.gpu;
    flow.consumed = gpu.submitted + 1;
    if (!flow.dis && !flow.expanded) {
        flow.ensure_motion();
        expand_into(flow, flow.motion, flow.motion_view);
    }
    gpu.transition(flow.motion, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    flow.expanded = true;
    return flow.motion;
}

extern "C" int hal_gpu_flow(Gpu* gpu, UINT previous, UINT current, uint64_t previous_id, uint64_t current_id) {
    if (!gpu->flow) return 0;
    bool launched = false;
    const int result = command([&] { launched = kickoff_flow(*gpu->flow, previous, current, previous_id, current_id); });
    return result == 1 && !launched ? 0 : result;
}

extern "C" void hal_gpu_reset_flow_history(Gpu* gpu) {
    if (gpu->flow) gpu->flow->latest = UINT64_MAX;
}

extern "C" HANDLE hal_gpu_flow_event(Gpu* gpu) {
    return gpu->flow ? gpu->flow->ready.pending(gpu->fence.Get(), gpu->flow->consumed) : nullptr;
}

void prepare_vector_slot(OpticalFlow& flow, UINT slot) {
    auto& gpu = flow.gpu;
    auto& vectors = gpu.slots[slot].vectors;
    if (vectors.resource) {
        const auto desc = vectors.resource->GetDesc();
        if (desc.Width == flow.width && desc.Height == flow.height) return;
    }
    vectors = gpu.texture(flow.width, flow.height, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    gpu.uav(vectors.resource.Get(), DXGI_FORMAT_R16G16_FLOAT, Gpu::vector_uav + slot);
    gpu.srv(vectors.resource.Get(), DXGI_FORMAT_R16G16_FLOAT, Gpu::vector_view + slot);
}

void store_vectors(OpticalFlow& flow, UINT slot) {
    auto& gpu = flow.gpu;
    auto& dest = gpu.slots[slot].vectors;
    if (gpu.nr && !gpu.nr_reference && !flow.dis && !flow.expanded) {
        // The grid and its two guides are still live on this queue. Resolve
        // directly into this original's immutable SRV for NR, XeFG and HUD.
        flow.consumed = gpu.submitted + 1;
        expand_into(flow, dest, Gpu::vector_uav + slot);
        // flow.motion is still unexpanded if a non-cached reader needs it.
    } else {
        auto& source = expand_flow(flow);
        gpu.transition(source, D3D12_RESOURCE_STATE_COPY_SOURCE);
        gpu.transition(dest, D3D12_RESOURCE_STATE_COPY_DEST);
        gpu.list->CopyResource(dest.resource.Get(), source.resource.Get());
    }
    gpu.transition(dest, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    gpu.slots[slot].has_vectors = true;
}

namespace {
using Motion = std::array<float, 2>;

std::vector<Motion> read_flow_row(OpticalFlow& flow, UINT y) {
    auto& gpu = flow.gpu;
    const UINT pitch = (flow.width * 4 + 255) & ~255u;
    auto readback = gpu.buffer(pitch, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
    gpu.begin();
    auto& vector = expand_flow(flow);
    gpu.transition(vector, D3D12_RESOURCE_STATE_COPY_SOURCE);
    const D3D12_BOX region{0, y, 0, flow.width, y + 1, 1};
    D3D12_TEXTURE_COPY_LOCATION src{};
    src.pResource = vector.resource.Get();
    src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    D3D12_TEXTURE_COPY_LOCATION dst{};
    dst.pResource = readback.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    dst.PlacedFootprint.Footprint = {DXGI_FORMAT_R16G16_FLOAT, flow.width, 1, 1, pitch};
    gpu.list->CopyTextureRegion(&dst, 0, 0, 0, &src, &region);
    gpu.end();
    gpu.drain();
    std::vector<Motion> row(flow.width);
    uint16_t* bits = nullptr;
    const D3D12_RANGE used{0, flow.width * 4u}, unchanged{};
    check(readback->Map(0, &used, reinterpret_cast<void**>(&bits)), "Read optical flow probe");
    for (auto& motion : row) {
        for (float& component : motion) {
            const uint16_t value = *bits++;
            const int exponent = (value >> 10) & 31;
            const int mantissa = value & 1023;
            const float magnitude = std::ldexp(float(mantissa + (exponent ? 1024 : 0)), exponent ? exponent - 25 : -24);
            component = value & 0x8000 ? -magnitude : magnitude;
        }
    }
    readback->Unmap(0, &unchanged);
    return row;
}
}

struct FlowProbe {
    Motion forward, reverse;
    UINT hardware_cost;
};

extern "C" int hal_flow_probe(Gpu* gpu, FlowProvider provider, FlowPreset preset, UINT divisor, UINT previous, UINT current, FlowProbe* result) {
    return command([&] {
        std::unique_ptr<OpticalFlow, decltype(&destroy_flow)> flow(
            create_flow(*gpu, provider, preset, flow_extent(gpu->width, divisor), flow_extent(gpu->height, divisor)), destroy_flow);
        result->hardware_cost = flow->cost.resource ? 1 : 0;
        const auto submit = [&](UINT before, UINT after, uint64_t id) {
            if (!kickoff_flow(*flow, before, after, id - 1, id))
                throw GpuError{E_FAIL, "Optical flow did not dispatch"};
            const auto deadline = Clock::now() + std::chrono::seconds(2);
            while (!flow->finished()) {
                if (Clock::now() >= deadline) throw GpuError{DXGI_ERROR_DEVICE_HUNG, "Optical flow probe timeout"};
                Sleep(1);
            }
        };
        // FidelityFX marks the first six inputs after a reset as scene changes.
        const uint64_t warmup = provider == FlowProvider::FidelityFx ? 7 : provider == FlowProvider::Dis ? 1 : 0;
        for (uint64_t id = 1; id <= warmup; ++id) submit(previous, previous, id);
        if (provider == FlowProvider::Dis) {
            for (const auto& vector : read_flow_row(*flow, flow->height / 2))
                for (float component : vector)
                    if (!(std::abs(component) < 0.01f))
                        throw GpuError{E_FAIL, "DIS produced motion on identical frames"};
        }
        submit(previous, current, warmup + 1);
        result->forward = read_flow_row(*flow, flow->height / 2)[flow->width / 2];
        const auto original_fence = gpu->slots[current].fence;
        submit(current, previous, warmup + 2);
        if (gpu->slots[current].fence != original_fence)
            throw GpuError{E_FAIL, "Continuous motion re-read the previous source"};
        result->reverse = read_flow_row(*flow, flow->height / 2)[flow->width / 2];
        // Missing reference ID: both sources must be read again, even if their
        // slots have been seen before. The provider may now be in warm-up.
        submit(current, previous, warmup + 4);
        if (gpu->slots[current].fence != gpu->slots[previous].fence)
            throw GpuError{E_FAIL, "Optical flow kept a stale reference after a gap"};
        gpu->drain();
    });
}

// Exercise the real expansion shader with deterministic block vectors, independently
// of either vendor's motion search. Both dimensions end in a partial block.
extern "C" int hal_flow_filter_probe(Gpu* gpu, FlowProvider provider, FlowPreset preset, float* values) {
    return command([&] {
        const UINT grid = provider == FlowProvider::Nvofa ? 4 : 8;
        OpticalFlow flow(*gpu, provider, preset, grid * 10 + 3, grid * 2 + 3);
        flow.initialize_textures_and_pipelines();
        flow.current_guide = provider == FlowProvider::Nvofa ? 0 : 1;
        if (provider == FlowProvider::Nvofa) flow.cost = gpu->texture(flow.columns, flow.rows, DXGI_FORMAT_R8_UINT, D3D12_RESOURCE_FLAG_NONE);
        gpu->srv(flow.cost.resource.Get(), DXGI_FORMAT_R8_UINT, flow.guide_view + 2);

        std::vector<ComPtr<ID3D12Resource>> uploads;
        gpu->begin();
        const auto fill = [&](Texture& texture, auto pixel) {
            const auto desc = texture.resource->GetDesc();
            D3D12_TEXTURE_COPY_LOCATION src{}, dst{};
            src.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
            UINT64 bytes = 0;
            gpu->device->GetCopyableFootprints(&desc, 0, 1, 0, &src.PlacedFootprint, nullptr, nullptr, &bytes);
            auto& buffer = uploads.emplace_back(gpu->buffer(bytes, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ));
            uint8_t* data = nullptr;
            const D3D12_RANGE empty{};
            check(buffer->Map(0, &empty, reinterpret_cast<void**>(&data)), "Write motion filter test pattern");
            for (UINT y = 0; y < desc.Height; ++y)
                for (UINT x = 0; x < desc.Width; ++x) pixel(data + y * src.PlacedFootprint.Footprint.RowPitch, x);
            buffer->Unmap(0, nullptr);
            src.pResource = buffer.Get();
            dst.pResource = texture.resource.Get();
            dst.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
            gpu->transition(texture, D3D12_RESOURCE_STATE_COPY_DEST);
            gpu->list->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
        };
        fill(flow.guides[flow.current_guide], [&](uint8_t* row, UINT x) {
            memset(row + x * 4, x / grid == 1 ? 255 : 0, 4);
        });
        fill(flow.guides[flow.current_guide ^ 1], [&](uint8_t* row, UINT x) {
            memset(row + x * 4, x / grid == 2 || x / grid == 5 ? 255 : 0, 4);
        });
        fill(flow.raw, [&](uint8_t* row, UINT x) {
            const int step = int(grid) * (provider == FlowProvider::Nvofa ? 32 : 1);
            auto vector = reinterpret_cast<int16_t*>(row) + x * 2;
            vector[0] = int16_t(x >= 9 ? -step : (x == 1 || x == 4 || x == 7) ? step : 0);
            vector[1] = 0;
        });
        if (flow.cost.resource) fill(flow.cost, [](uint8_t* row, UINT x) { row[x] = x == 7 ? 255 : 0; });
        gpu->end();
        const auto row = read_flow_row(flow, flow.height - 1);
        values[0] = row[grid - 1][0];
        values[1] = row[grid][0];
        values[2] = row[4 * grid][0];
        values[3] = row[7 * grid][0];
        values[4] = row.back()[0];
    });
}
