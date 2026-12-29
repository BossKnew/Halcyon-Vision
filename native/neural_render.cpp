#include "neural_render.h"
#include "flow.h"
#include "library.h"
#include "kNrPrepare.h"
#include "kNrPrepareColor.h"
#include "kNrComposite.h"
#include "kFlowOverlay.h"
#include <string_view>
#ifdef HALCYON_WITH_NVAPI
#include <nvapi.h>
#endif

namespace {
constexpr UINT color_uav = Gpu::enhanced_view + Gpu::slot_count * 2;
constexpr UINT motion_uav = color_uav + 1, model_srv = motion_uav + 1, null_motion = model_srv + 2;
constexpr auto fp16 = DXGI_FORMAT_R16G16B16A16_FLOAT;
constexpr auto uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
constexpr auto read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
constexpr UINT official = 1, compatible = 2;

struct AdapterOptions {
    UINT editions = 0;
    bool prefer_vfg = false;
};
constexpr AdapterOptions adapter_options(UINT vendor, std::wstring_view name) {
    if (vendor != 0x10de) return {};
    if (name.find(L"GeForce RTX 50") != name.npos) return {official | compatible, true};
    if (name.find(L"GeForce RTX 40") != name.npos || name.find(L"GeForce RTX 30") != name.npos)
        return {compatible, true};
    if (name.find(L"GeForce RTX 20") != name.npos) return {compatible, false};
    return {};
}
static_assert(adapter_options(0x10de, L"NVIDIA GeForce RTX 5090").editions == (official | compatible));
static_assert(adapter_options(0x10de, L"NVIDIA GeForce RTX 5090").prefer_vfg);
static_assert(adapter_options(0x10de, L"NVIDIA GeForce RTX 4080 Laptop GPU").prefer_vfg);
static_assert(adapter_options(0x10de, L"NVIDIA GeForce RTX 3080 Ti").prefer_vfg);
static_assert(adapter_options(0x10de, L"NVIDIA GeForce RTX 2060").editions == compatible);
static_assert(!adapter_options(0x10de, L"NVIDIA GeForce RTX 2060").prefer_vfg);
static_assert(!adapter_options(0x1002, L"AMD Radeon RX 9070 XT").prefer_vfg);

#ifdef HALCYON_WITH_NVAPI
// Match the D3D12 adapter by OS identity. Product names are only a fallback
// for drivers which cannot report the device's compute resources.
constexpr AdapterOptions architecture_options(UINT arch, UINT rt, UINT tensor) {
    if (!rt || !tensor || arch < NV_GPU_ARCHITECTURE_TU100) return {};
    if (arch == NV_GPU_ARCHITECTURE_TU100) return {compatible, false};
    if (arch == NV_GPU_ARCHITECTURE_GA100 || arch == NV_GPU_ARCHITECTURE_AD100) return {compatible, true};
    if (arch == NV_GPU_ARCHITECTURE_GB200) return {official | compatible, true};
    // VFG still requires a matching CUDA device, libraries and model load.
    // Keep NR closed on architectures outside the bundled models' support.
    return {0, arch > NV_GPU_ARCHITECTURE_GB200};
}
static_assert(!architecture_options(NV_GPU_ARCHITECTURE_TU100, 0, 0).editions);
static_assert(!architecture_options(NV_GPU_ARCHITECTURE_GA100, 0, 32).prefer_vfg);
static_assert(architecture_options(NV_GPU_ARCHITECTURE_AD100, 1, 1).prefer_vfg);
static_assert(architecture_options(NV_GPU_ARCHITECTURE_GB200, 1, 1).editions == (official | compatible));

bool query_architecture(LUID luid, AdapterOptions& result) {
    static const auto initialized = NvAPI_Initialize();
    if (initialized != NVAPI_OK) return false;
    NvLogicalGpuHandle devices[NVAPI_MAX_LOGICAL_GPUS]{};
    NvU32 count = 0;
    if (NvAPI_EnumLogicalGPUs(devices, &count) != NVAPI_OK) return false;
    for (NvU32 i = 0; i < count; ++i) {
        LUID id{};
        NV_LOGICAL_GPU_DATA info{};
        info.version = NV_LOGICAL_GPU_DATA_VER;
        info.pOSAdapterId = &id;
        if (NvAPI_GPU_GetLogicalGpuInfo(devices[i], &info) != NVAPI_OK ||
            info.physicalGpuCount != 1 || memcmp(&id, &luid, sizeof(id))) continue;
        NV_GPU_ARCH_INFO arch{};
        arch.version = NV_GPU_ARCH_INFO_VER;
        NV_GPU_INFO caps{};
        caps.version = NV_GPU_INFO_VER;
        if (NvAPI_GPU_GetArchInfo(info.physicalGpuHandles[0], &arch) != NVAPI_OK ||
            NvAPI_GPU_GetGPUInfo(info.physicalGpuHandles[0], &caps) != NVAPI_OK) return false;
        result = architecture_options(arch.architecture, caps.rayTracingCores, caps.tensorCores);
        return true;
    }
    return false;
}
#endif

AdapterOptions adapter_options(IDXGIAdapter1* adapter) {
    DXGI_ADAPTER_DESC1 desc{};
    if (!adapter || FAILED(adapter->GetDesc1(&desc)) || desc.VendorId != 0x10de) return {};
#ifdef HALCYON_WITH_NVAPI
    AdapterOptions measured{};
    if (query_architecture(desc.AdapterLuid, measured)) return measured;
#endif
    return adapter_options(desc.VendorId, desc.Description);
}

std::string ngx_failure(const char* operation, int code) {
    char message[96];
    snprintf(message, sizeof(message), "DLSS 5 NR %s (NGX 0x%08X)", operation, unsigned(code));
    return message;
}
}

extern "C" void hal_gpu_nr_reference(Gpu* gpu, UINT reference) {
    if (gpu->nr) return;
    gpu->nr_reference = reference != 0;
    gpu->test_texture_bytes = 0;
}

extern "C" uint64_t hal_gpu_test_texture_bytes(Gpu* gpu) {
    return gpu->test_texture_bytes;
}

extern "C" UINT hal_adapter_options(uint64_t luid, UINT* prefer_vfg) {
    ComPtr<IDXGIFactory6> factory;
    ComPtr<ID3D12Device> device;
    if (FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory)))) return 0;
    const auto options = adapter_options(Gpu::select_adapter(factory.Get(), device, luid).Get());
    *prefer_vfg = options.prefer_vfg;
    return options.editions;
}

struct NeuralRenderer::State {
    Gpu& gpu;
    Library bridge;
    using Create = void* (*)(const wchar_t*, const wchar_t*, ID3D12Device*, ID3D12GraphicsCommandList*,
        void*, UINT, UINT, UINT, UINT, const NrModelParams*);
    using Evaluate = int (*)(ID3D12GraphicsCommandList*, void*, void*, ID3D12Resource*, ID3D12Resource*,
        ID3D12Resource*, ID3D12Resource*, UINT, UINT, UINT, UINT, int);
    Create create = nullptr;
    Evaluate evaluate = nullptr;
    void (*release)(void*) = nullptr;
    void (*close)(ID3D12Device*, void*) = nullptr;
    void* params = nullptr;
    void* feature = nullptr;
    bool first_frame = true;
    UINT width = 0, height = 0, backend = 0, scale = 0;
    std::filesystem::path runtime_dir, cache_dir, model_dll;
    std::string failure;
    Texture color, depth, motion, zero_motion, output;
    ComPtr<ID3D12RootSignature> root;
    ComPtr<ID3D12PipelineState> prepare, prepare_color, composite;

    explicit State(Gpu& gpu) : gpu(gpu) {}
    ~State() {
        if (feature) release(feature);
        if (params) close(gpu.device.Get(), params);
    }

    // A video has no geometric depth and history resets use zero motion.
    // As in Microsoft's D3D12ReservedResources sample, reserve the virtual
    // surface separately from storage. Tier 2 guarantees zero-valued reads
    // from unbacked tiles. These textures are never bound for writes.
    Texture zero_field(DXGI_FORMAT format, bool tiled) {
        if (tiled) {
            D3D12_RESOURCE_DESC desc{D3D12_RESOURCE_DIMENSION_TEXTURE2D, 0, width, height, 1, 1,
                format, {1, 0}, D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE, D3D12_RESOURCE_FLAG_NONE};
            Texture result;
            if (SUCCEEDED(gpu.device->CreateReservedResource(&desc, read, nullptr, IID_PPV_ARGS(&result.resource)))) {
                result.state = read;
                return result;
            }
        }
        if (!gpu.nr_reference && backend == compatible) gpu.note(Gpu::FullZeroField);
        return gpu.texture(width, height, format, D3D12_RESOURCE_FLAG_NONE, read);
    }

    void allocate_motion() {
        if (motion.resource) return;
        motion = gpu.texture(width, height, DXGI_FORMAT_R16G16_FLOAT, uav);
        gpu.uav(motion.resource.Get(), DXGI_FORMAT_R16G16_FLOAT, motion_uav);
    }

    void pipelines() {
        // Individual source slots are not contiguous with the model's stable
        // descriptors. Only the two model SRVs form a contiguous table.
        D3D12_DESCRIPTOR_RANGE ranges[]{
            {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 0}, {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 1},
            {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 2, 2}, {D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 0},
            {D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 1},
        };
        D3D12_ROOT_PARAMETER bindings[6]{};
        for (UINT i = 0; i < 5; ++i) {
            bindings[i].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
            bindings[i].DescriptorTable = {1, &ranges[i]};
        }
        bindings[5].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        bindings[5].Constants = {0, 0, 4};
        const auto sampler = linear_clamp_sampler();
        root = gpu.signature({6, bindings, 1, &sampler});
        prepare = gpu.compute(root.Get(), {kNrPrepare, sizeof(kNrPrepare)});
        prepare_color = gpu.compute(root.Get(), {kNrPrepareColor, sizeof(kNrPrepareColor)});
        composite = gpu.compute(root.Get(), {kNrComposite, sizeof(kNrComposite)});
    }

    void dispatch(UINT index, bool pack, bool resample_motion = false) {
        auto* list = gpu.list.Get();
        const UINT w = pack ? width : gpu.width, h = pack ? height : gpu.height;
        const UINT constants[]{w, h, gpu.transfer, UINT(resample_motion)};
        ID3D12DescriptorHeap* heaps[]{gpu.view_heap.Get()};
        list->SetDescriptorHeaps(1, heaps);
        list->SetComputeRootSignature(root.Get());
        list->SetPipelineState(pack ? (resample_motion ? prepare.Get() : prepare_color.Get()) : composite.Get());
        list->SetComputeRootDescriptorTable(0, gpu.gpu(index * 2));
        list->SetComputeRootDescriptorTable(1, gpu.gpu(resample_motion ? Gpu::vector_view + index : null_motion));
        list->SetComputeRootDescriptorTable(2, gpu.gpu(model_srv));
        list->SetComputeRootDescriptorTable(3, gpu.gpu(pack ? color_uav : Gpu::enhanced_view + index * 2 + 1));
        if (resample_motion) list->SetComputeRootDescriptorTable(4, gpu.gpu(motion_uav));
        list->SetComputeRoot32BitConstants(5, 4, constants, 0);
        list->Dispatch((w + 15) / 16, (h + 7) / 8, 1);
    }
};

NeuralRenderer::NeuralRenderer(Gpu& gpu) : state(std::make_unique<State>(gpu)) {}
NeuralRenderer::~NeuralRenderer() = default;
const std::string& NeuralRenderer::error() const { return state->failure; }
UINT NeuralRenderer::backend() const { return state->backend; }

bool NeuralRenderer::matches(const std::filesystem::path& runtime, const std::filesystem::path& cache, UINT percent, UINT edition) const {
    return state->backend == edition && state->scale == percent && state->runtime_dir == runtime && state->cache_dir == cache;
}

void NeuralRenderer::initialize(const std::filesystem::path& runtime, const std::filesystem::path& cache, UINT percent, UINT edition) {
    auto& s = *state;
    auto& gpu = s.gpu;
    const UINT supported = adapter_options(gpu.adapter.Get()).editions;
    if (!supported) throw std::runtime_error("The selected GPU does not support the bundled DLSS 5 NR models");
    if ((edition != official && edition != compatible) || !(supported & edition))
        throw std::runtime_error("The requested DLSS 5 NR runtime is unavailable on this GPU");
    s.backend = edition;
    s.scale = percent;
    s.runtime_dir = runtime;
    s.cache_dir = cache;
    s.model_dll = runtime / (edition == official ? L"official" : L"community") / L"nvngx_dlssnr.dll";
    if (!std::filesystem::is_regular_file(s.model_dll))
        throw std::runtime_error("Bundled NR model missing: " + s.model_dll.parent_path().filename().string());
    std::filesystem::create_directories(cache);
    s.bridge.load(runtime / L"nvngx.dll_halcyon_nr.dll");
    s.create = s.bridge.symbol<State::Create>("fwd_create");
    s.evaluate = s.bridge.symbol<State::Evaluate>("fwd_evaluate");
    s.release = s.bridge.symbol<decltype(s.release)>("fwd_release");
    s.close = s.bridge.symbol<decltype(s.close)>("fwd_close");
    s.params = s.bridge.symbol<void* (*)()>("fwd_parameters")();
    if (!s.params) throw std::runtime_error("DLSS 5 NR runtime is busy or out of memory");
    s.width = std::max(1u, (gpu.width * percent + 50) / 100);
    s.height = std::max(1u, (gpu.height * percent + 50) / 100);
    s.pipelines();
    s.color = gpu.texture(s.width, s.height, fp16, uav);
    s.output = gpu.texture(s.width, s.height, fp16, uav);
    D3D12_FEATURE_DATA_D3D12_OPTIONS options{};
    const bool tiled = !gpu.nr_reference && edition == compatible &&
        SUCCEEDED(gpu.device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, &options, sizeof(options))) &&
        options.TiledResourcesTier >= D3D12_TILED_RESOURCES_TIER_2;
    s.depth = s.zero_field(DXGI_FORMAT_R32_FLOAT, tiled);
    s.zero_motion = s.zero_field(DXGI_FORMAT_R16G16_FLOAT, tiled);
    if (gpu.nr_reference) s.allocate_motion();
    gpu.uav(s.color.resource.Get(), fp16, color_uav);
    gpu.srv(s.color.resource.Get(), fp16, model_srv);
    gpu.srv(s.output.resource.Get(), fp16, model_srv + 1);
    gpu.srv(nullptr, DXGI_FORMAT_R16G16_FLOAT, null_motion);
}

void NeuralRenderer::set_model(const NrModelParams& model) {
    auto& s = *state;
    auto& gpu = s.gpu;
    // The runtime latches these values at CreateFeature. The caller has drained
    // pending submissions. Retain the device session, descriptors and textures.
    if (s.feature) {
        s.release(s.feature);
        s.feature = nullptr;
    }
    s.failure.clear();
    gpu.begin_source();
    s.feature = s.create(s.model_dll.c_str(), s.cache_dir.c_str(), gpu.device.Get(), gpu.list.Get(), s.params,
        s.width, s.height, s.width, s.height, &model);
    gpu.end();
    gpu.drain();
    if (!s.feature) {
        int init = *s.bridge.symbol<const int*>("fwd_last_init");
        int made = *s.bridge.symbol<const int*>("fwd_last_create");
        throw std::runtime_error(ngx_failure(init == 1 ? "CreateFeature" : "Init", init == 1 ? made : init));
    }
    s.first_frame = true;
}

void NeuralRenderer::prepare_slot(UINT index) {
    auto& gpu = state->gpu;
    auto& slot = gpu.slots[index];
    if (slot.enhanced.resource) return;
    const auto format = slot.color.resource->GetDesc().Format;
    slot.enhanced = gpu.texture(gpu.width, gpu.height, format, uav);
    gpu.srv(slot.enhanced.resource.Get(), format, Gpu::enhanced_view + index * 2);
    gpu.uav(slot.enhanced.resource.Get(), format, Gpu::enhanced_view + index * 2 + 1);
}

bool NeuralRenderer::record(UINT index, bool reset, bool use_vectors) {
    auto& s = *state;
    auto& gpu = s.gpu;
    auto& slot = gpu.slots[index];
    reset = reset || s.first_frame;
    use_vectors = use_vectors && !reset;
    gpu.transition(slot.color, read);
    gpu.transition(s.color, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    const auto grid = use_vectors ? slot.vectors.resource->GetDesc() : D3D12_RESOURCE_DESC{};
    const bool direct = grid.Width == s.width && grid.Height == s.height;
    const bool resample = use_vectors && !direct;
    // At matching flow and inference scales the original vectors are
    // already in model pixels. Allocate a conversion target only on demand.
    if (resample) s.allocate_motion();
    auto& vectors = !use_vectors ? s.zero_motion : direct ? slot.vectors : s.motion;
    if (resample) gpu.transition(s.motion, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    s.dispatch(index, true, resample);
    gpu.transition(s.color, read);
    gpu.transition(vectors, read);
    gpu.transition(s.output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    const int result = s.evaluate(gpu.list.Get(), s.feature, s.params, s.color.resource.Get(), s.depth.resource.Get(),
        vectors.resource.Get(), s.output.resource.Get(), s.width, s.height, s.width, s.height, reset);
    if (direct) gpu.transition(vectors, read | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    if (result != 1) {
        s.failure = ngx_failure("EvaluateFeature", result);
        return false;
    }
    s.first_frame = false;
    if (vectors.resource.Get() != s.zero_motion.resource.Get()) ++gpu.flow_usage.nr_inputs;
    gpu.transition(s.output, read);
    gpu.transition(slot.enhanced, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    s.dispatch(index, false);
    gpu.transition(slot.enhanced, read | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    slot.has_nr = true;
    return true;
}

extern "C" int hal_gpu_set_nr(Gpu* gpu, UINT percent, UINT edition, const NrModelParams* model,
                              const wchar_t* runtime, const wchar_t* cache, UINT* backend) {
    return command([&] {
        *backend = 0;
        if (gpu->nr) gpu->drain();
        auto nr = std::move(gpu->nr);
        for (auto& slot : gpu->slots) {
            slot.processed_source = slot.has_nr = false;
            if (!percent) slot.enhanced = {};
        }
        if (!percent) return;
        if (!nr || !nr->matches(runtime, cache, percent, edition)) {
            nr.reset();
            nr = std::make_unique<NeuralRenderer>(*gpu);
            nr->initialize(runtime, cache, percent, edition);
        }
        nr->set_model(*model);
        *backend = nr->backend();
        gpu->nr = std::move(nr);
    });
}

extern "C" int hal_gpu_set_flow(Gpu* gpu, FlowProvider provider, FlowPreset preset, UINT divisor, UINT overlay) {
    return command([&] {
        const UINT w = flow_extent(gpu->width, divisor), h = flow_extent(gpu->height, divisor);
        const bool retain = gpu->flow && matches_flow(*gpu->flow, provider, preset, w, h);
        if (!retain) {
            if (gpu->flow) { gpu->drain(); gpu->flow.reset(); }
            gpu->show_vectors = false;
            for (auto& slot : gpu->slots) {
                slot.processed_source = slot.has_vectors = false;
                if (provider == FlowProvider::Zero) slot.vectors = {};
            }
            if (provider == FlowProvider::Zero) return;
            gpu->flow.reset(create_flow(*gpu, provider, preset, w, h));
            ++gpu->flow_usage.contexts;
        } else if (gpu->show_vectors != (overlay != 0)) {
            for (auto& slot : gpu->slots) slot.processed_source = false;
        }
        if (overlay && !gpu->overlay_sdr) {
            gpu->overlay_hdr = gpu->blit_pipeline(DXGI_FORMAT_R10G10B10A2_UNORM, {kFlowOverlay, sizeof(kFlowOverlay)});
            gpu->overlay_sdr = gpu->blit_pipeline(DXGI_FORMAT_R8G8B8A8_UNORM, {kFlowOverlay, sizeof(kFlowOverlay)});
        }
        gpu->show_vectors = overlay != 0;
    });
}

extern "C" int hal_gpu_process_source(Gpu* gpu, UINT previous, UINT current, uint64_t previous_id, uint64_t current_id,
                                      UINT nr_flow, UINT* applied, UINT* flow_stage) {
    return command([&] {
        *applied = 0;
        *flow_stage = 0;
        auto& slot = gpu->slots[current];
        const bool reset = previous >= Gpu::slot_count;
        const bool same = slot.source_reset == reset && slot.source_reference == previous_id;
        if (slot.processed_source && same && slot.source_nr_flow == bool(nr_flow)) {
            *applied = UINT(slot.has_vectors) | (UINT(slot.has_nr) << 1);
            return;
        }
        slot.has_nr = false;
        slot.has_vectors = slot.has_vectors && same;
        const bool infer = gpu->nr && gpu->nr->error().empty();
        const bool motion = gpu->flow && ((infer && nr_flow) || gpu->show_vectors) && !reset;
        const bool search = motion && !slot.has_vectors;
        *applied = UINT(slot.has_vectors);
        if (!infer && !search) return;
        if (infer) gpu->nr->prepare_slot(current);
        if (search) {
            *flow_stage = 1;
            prepare_vector_slot(*gpu->flow, current);
            kickoff_flow(*gpu->flow, previous, current, previous_id, current_id, true);
        }
        gpu->begin_source();
        const UINT first = Gpu::effects_queries + current * 4;
        auto stamp = [&](UINT i) { gpu->list->EndQuery(gpu->upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, i); };
        if (search) {
            store_vectors(*gpu->flow, current);
            stamp(first + 1);
            *applied |= 1;
        }
        if (infer) {
            *flow_stage = 0;
            stamp(first + 2);
            if (gpu->nr->record(current, reset, nr_flow && slot.has_vectors)) *applied |= 2;
            stamp(first + 3);
        }
        const UINT start = search ? first : first + 2;
        gpu->list->ResolveQueryData(gpu->upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, start, search && infer ? 4 : 2,
            gpu->timestamp_readback.Get(), UINT64(start) * sizeof(uint64_t));
        slot.effects_fence = slot.fence = gpu->end();
        slot.effects_measured = UINT(search) | (*applied & 2);
        if (infer && !slot.has_nr) throw std::runtime_error(gpu->nr->error());
        slot.processed_source = true;
        slot.source_reference = previous_id;
        slot.source_reset = reset;
        slot.source_nr_flow = nr_flow != 0;
    });
}

extern "C" UINT hal_gpu_source_times(Gpu* gpu, double (*samples)[2]) {
    const auto completed = gpu->fence->GetCompletedValue();
    const double ms = 1000.0 / gpu->timestamp_frequency;
    UINT count = 0;
    for (UINT i = 0; i < Gpu::slot_count; ++i) {
        auto& slot = gpu->slots[i];
        if (!slot.effects_measured || slot.effects_fence > completed) continue;
        const auto* ticks = gpu->timestamp_data + Gpu::effects_queries + i * 4;
        samples[count][0] = (slot.effects_measured & 1) ? (ticks[1] - ticks[0]) * ms : -1;
        samples[count++][1] = (slot.effects_measured & 2) ? (ticks[3] - ticks[2]) * ms : -1;
        slot.effects_measured = 0;
    }
    return count;
}
