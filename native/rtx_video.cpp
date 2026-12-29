#include "gpu.h"
#include "rtx_video.h"
#include "spatial_filter.h"
#include "vfx_super_res.h"
#include <nvsdk_ngx_helpers_truehdr.h>
#include <nvsdk_ngx_helpers_vsr.h>
#include <algorithm>
#include <chrono>
#include <filesystem>
#include <future>
#include <stdexcept>

namespace {
constexpr UINT vsr_descriptor = 120;
constexpr UINT hdr_descriptor = 121;
constexpr UINT timestamps_per_command = 6;
constexpr auto sdr_format = DXGI_FORMAT_R8G8B8A8_UNORM;
constexpr auto hdr_format = DXGI_FORMAT_R10G10B10A2_UNORM;

std::string failure(const char* operation, NVSDK_NGX_Result result) {
    char message[160];
    snprintf(message, sizeof(message), "%s (NGX 0x%08x)", operation, unsigned(result));
    return message;
}

void ngx_check(NVSDK_NGX_Result result, const char* operation) {
    if (NVSDK_NGX_FAILED(result)) throw std::runtime_error(failure(operation, result));
}

struct Models {
    ComPtr<ID3D12Device> device;
    NVSDK_NGX_Parameter* parameters = nullptr;
    NVSDK_NGX_Handle* vsr = nullptr;
    NVSDK_NGX_Handle* hdr = nullptr;
    std::string vsr_error, hdr_error;
    bool initialized = false;

    explicit Models(ComPtr<ID3D12Device> device) : device(std::move(device)) {}
    ~Models() {
        if (vsr) NVSDK_NGX_D3D12_ReleaseFeature(vsr);
        if (hdr) NVSDK_NGX_D3D12_ReleaseFeature(hdr);
        if (parameters) NVSDK_NGX_D3D12_DestroyParameters(parameters);
        if (initialized) NVSDK_NGX_D3D12_Shutdown1(device.Get());
    }

    void capabilities(const std::filesystem::path& runtime, const std::filesystem::path& cache) {
        const wchar_t* paths[]{runtime.c_str()};
        NVSDK_NGX_FeatureCommonInfo info{};
        info.PathListInfo = {paths, 1};
        ngx_check(NVSDK_NGX_D3D12_Init(0, cache.c_str(), device.Get(), &info), "Initialize RTX Video");
        initialized = true;
        ngx_check(NVSDK_NGX_D3D12_GetCapabilityParameters(&parameters), "Read RTX Video capabilities");
    }

    bool vsr_available() const {
        int available = 0;
        return NVSDK_NGX_SUCCEED(parameters->Get(NVSDK_NGX_Parameter_VSR_Available, &available)) && available;
    }

    bool hdr_available() const {
        int available = 0;
        return NVSDK_NGX_SUCCEED(parameters->Get(NVSDK_NGX_Parameter_TrueHDR_Available, &available)) && available;
    }

    void create(ID3D12CommandQueue* queue, const std::filesystem::path& runtime, const std::filesystem::path& cache) {
        capabilities(runtime, cache);
        ComPtr<ID3D12CommandAllocator> allocator;
        ComPtr<ID3D12GraphicsCommandList> list;
        ComPtr<ID3D12Fence> fence;
        Event complete;
        check(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&allocator)), "Create RTX Video allocator");
        check(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator.Get(), nullptr, IID_PPV_ARGS(&list)), "Create RTX Video command list");
        check(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)), "Create RTX Video fence");
        complete.reset(CreateEventW(nullptr, FALSE, FALSE, nullptr));
        if (!complete.handle) check(HRESULT_FROM_WIN32(GetLastError()), "Create RTX Video event");

        NVSDK_NGX_Feature_Create_Params create{};
        if (vsr_available() && std::filesystem::is_regular_file(runtime / L"nvngx_vsr.dll")) {
            const auto code = NGX_D3D12_CREATE_VSR_EXT(list.Get(), 1, 1, &vsr, parameters, &create);
            if (NVSDK_NGX_FAILED(code)) vsr_error = failure("Create RTX VSR", code);
        } else {
            vsr_error = "RTX VSR is unavailable on this adapter or its SDK runtime is missing.";
        }
        if (hdr_available() && std::filesystem::is_regular_file(runtime / L"nvngx_truehdr.dll")) {
            const auto code = NGX_D3D12_CREATE_TRUEHDR_EXT(list.Get(), 1, 1, &hdr, parameters, &create);
            if (NVSDK_NGX_FAILED(code)) hdr_error = failure("Create RTX HDR", code);
        } else {
            hdr_error = "RTX HDR is unavailable on this adapter or its SDK runtime is missing.";
        }
        check(list->Close(), "Close RTX Video initialization");
        ID3D12CommandList* commands[]{list.Get()};
        queue->ExecuteCommandLists(1, commands);
        check(queue->Signal(fence.Get(), 1), "Signal RTX Video initialization");
        check(fence->SetEventOnCompletion(1, complete.handle), "Wait for RTX Video initialization");
        WaitForSingleObject(complete.handle, INFINITE);
        check(device->GetDeviceRemovedReason(), "Initialize RTX Video features");
    }
};

std::unique_ptr<Models> load(ComPtr<ID3D12Device> device, ComPtr<ID3D12CommandQueue> queue,
                             const std::filesystem::path& runtime, const std::filesystem::path& cache) {
    std::filesystem::create_directories(cache);
    auto models = std::make_unique<Models>(std::move(device));
    models->create(queue.Get(), runtime, cache);
    return models;
}
}

// Query the same high-performance adapter as playback, without creating the
// video models or requiring an active capture or HDR output.
extern "C" uint32_t hal_gpu_rtx_support(uint64_t luid, const wchar_t* runtime, const wchar_t* cache) {
    ComPtr<IDXGIFactory6> factory;
    if (FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory)))) return 0;
    ComPtr<ID3D12Device> device;
    auto adapter = Gpu::select_adapter(factory.Get(), device, luid);
    DXGI_ADAPTER_DESC1 desc{};
    if (!adapter || FAILED(adapter->GetDesc1(&desc)) || desc.VendorId != 0x10de) return 0;
    // Some VSR runtimes do not implement GetFeatureRequirements. Use the
    // same NGX capability bit as model creation before the worker starts.
    Models probe(std::move(device));
    if (command([&] { probe.capabilities(runtime, cache); }) != 1) return 0;
    return (probe.vsr_available() ? video_vsr : 0) | (probe.hdr_available() ? video_hdr : 0);
}

struct RtxVideo::State {
    struct Timing { uint32_t mask = 0; uint64_t fence = 0; UINT nis_sample = 0; };
    Gpu& gpu;
    VideoControls controls{};
    std::future<std::unique_ptr<Models>> loading;
    std::unique_ptr<Models> models;
    bool attempted = false;
    std::string vsr_error, hdr_error, spatial_error;
    std::filesystem::path vfx_directory;
    std::unique_ptr<VfxSuperRes> high_bitrate;
    std::string high_bitrate_error;
    Texture vsr, hdr;
    SpatialFilter spatial;
    ComPtr<ID3D12QueryHeap> queries;
    ComPtr<ID3D12Resource> readback;
    const uint64_t* ticks = nullptr;
    std::array<Timing, Gpu::allocator_count> timing;

    explicit State(Gpu& gpu) : gpu(gpu), spatial(gpu) {}

    void prepare(Texture& texture, UINT w, UINT h, DXGI_FORMAT format, UINT descriptor) {
        if (texture.resource) {
            const auto desc = texture.resource->GetDesc();
            if (desc.Width == w && desc.Height == h) return;
            gpu.drain();
        }
        texture = gpu.texture(w, h, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        gpu.srv(texture.resource.Get(), format, descriptor);
    }

    void timestamp_resources() {
        if (queries) return;
        D3D12_QUERY_HEAP_DESC desc{D3D12_QUERY_HEAP_TYPE_TIMESTAMP, UINT(timing.size()) * timestamps_per_command, 0};
        ComPtr<ID3D12QueryHeap> heap;
        check(gpu.device->CreateQueryHeap(&desc, IID_PPV_ARGS(&heap)), "Create video enhancement timestamps");
        auto buffer = gpu.buffer(UINT64(desc.Count) * sizeof(uint64_t), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        void* mapped = nullptr;
        check(buffer->Map(0, nullptr, &mapped), "Map video enhancement timestamps");
        queries = std::move(heap);
        readback = std::move(buffer);
        ticks = static_cast<const uint64_t*>(mapped);
    }

    void stamp(UINT index) { gpu.list->EndQuery(queries.Get(), D3D12_QUERY_TYPE_TIMESTAMP, index); }
    void resolve(UINT index) {
        gpu.list->ResolveQueryData(queries.Get(), D3D12_QUERY_TYPE_TIMESTAMP, index, 2, readback.Get(), UINT64(index) * sizeof(uint64_t));
    }

    Texture& color(UINT slot) { return gpu.image(slot); }

    void prepare_high_bitrate(UINT iw, UINT ih, UINT w, UINT h) {
        if (!high_bitrate || !high_bitrate->matches(iw, ih, w, h)) {
            high_bitrate.reset();
            auto model = std::make_unique<VfxSuperRes>(gpu);
            model->initialize(vfx_directory, iw, ih, w, h);
            high_bitrate = std::move(model);
        }
        high_bitrate->set_quality(controls.vsr_quality);
    }

    bool evaluate_vsr(Texture& source, UINT width, UINT height, UINT w, UINT h) {
        gpu.transition(source, D3D12_RESOURCE_STATE_COMMON);
        gpu.transition(vsr, D3D12_RESOURCE_STATE_COMMON);
        NVSDK_NGX_D3D12_VSR_Eval_Params params{};
        params.pInput = source.resource.Get();
        params.pOutput = vsr.resource.Get();
        params.InputSubrectSize = {width, height};
        params.OutputSubrectSize = {w, h};
        params.QualityLevel = static_cast<NVSDK_NGX_VSR_QualityLevel>(controls.vsr_quality);
        const auto code = NGX_D3D12_EVALUATE_VSR_EXT(gpu.list.Get(), models->vsr, models->parameters, &params);
        if (NVSDK_NGX_FAILED(code)) {
            vsr_error = failure("Evaluate RTX VSR", code);
            return false;
        }
        return true;
    }

    bool evaluate_hdr(Texture& source, UINT w, UINT h) {
        gpu.transition(source, D3D12_RESOURCE_STATE_COMMON);
        gpu.transition(hdr, D3D12_RESOURCE_STATE_COMMON);
        NVSDK_NGX_D3D12_TRUEHDR_Eval_Params params{};
        params.pInput = source.resource.Get();
        params.pOutput = hdr.resource.Get();
        params.InputSubrectBR = params.OutputSubrectBR = {w, h};
        // A zero request follows DXGI on the actual output, including window moves.
        params.MaxLuminance = controls.peak ? controls.peak : std::clamp(gpu.display_peak, 400u, 2000u);
        params.MiddleGray = controls.middle_gray;
        params.Contrast = controls.contrast;
        params.Saturation = controls.saturation;
        const auto code = NGX_D3D12_EVALUATE_TRUEHDR_EXT(gpu.list.Get(), models->hdr, models->parameters, &params);
        if (NVSDK_NGX_FAILED(code)) {
            hdr_error = failure("Evaluate RTX HDR", code);
            return false;
        }
        return true;
    }
};

RtxVideo::RtxVideo(Gpu& gpu) : state(std::make_unique<State>(gpu)) {}
RtxVideo::~RtxVideo() = default;

void RtxVideo::configure(VideoControls controls, const wchar_t* runtime, const wchar_t* cache,
                         const uint8_t* weights, size_t bytes) {
    auto& s = *state;
    const bool high = controls.upscaler == Upscaler::Vsr && controls.vsr_model == VsrModel::HighBitrate;
    if (controls.upscaler != s.controls.upscaler || controls.vsr_model != s.controls.vsr_model ||
        controls.vsr_quality != s.controls.vsr_quality) {
        if (!high || !s.high_bitrate_error.empty()) s.high_bitrate.reset();
        s.high_bitrate_error.clear();
        if (s.models) s.vsr_error = s.models->vsr_error;
    }
    if (high) s.vfx_directory = std::filesystem::path(runtime).parent_path() / L"nvidia-vfg";
    if (s.models) {
        if (controls.hdr != s.controls.hdr || controls.peak != s.controls.peak || controls.middle_gray != s.controls.middle_gray
            || controls.contrast != s.controls.contrast || controls.saturation != s.controls.saturation)
            s.hdr_error = s.models->hdr_error;
    }
    if (controls.upscaler != s.controls.upscaler) s.spatial_error.clear();
    if (controls.upscaler == Upscaler::Ngu || s.controls.upscaler == Upscaler::Ngu) {
        s.spatial_error.clear();
        if (command([&] { s.spatial.ngu.configure(controls, weights, bytes); }) < 0)
            s.spatial_error = gpu_error;
    }
    s.controls = controls;
    const bool uses_ngx = controls.hdr || (controls.upscaler == Upscaler::Vsr && !high);
    if (s.attempted || !uses_ngx) return;
    s.attempted = true;
    DXGI_ADAPTER_DESC1 adapter{};
    s.gpu.adapter->GetDesc1(&adapter);
    if (adapter.VendorId != 0x10de) {
        s.vsr_error = s.hdr_error = "RTX Video requires an NVIDIA RTX adapter.";
        return;
    }
    s.loading = std::async(std::launch::async, load, s.gpu.device, s.gpu.queue,
        std::filesystem::path(runtime), std::filesystem::path(cache));
}

uint32_t RtxVideo::ready() {
    auto& s = *state;
    if (s.loading.valid() && s.loading.wait_for(std::chrono::seconds(0)) == std::future_status::ready) {
        try {
            s.models = s.loading.get();
            s.vsr_error = s.models->vsr_error;
            s.hdr_error = s.models->hdr_error;
        } catch (const GpuError& error) {
            s.vsr_error = s.hdr_error = std::string(error.operation) + " (" + std::to_string(error.code) + ")";
        } catch (const std::exception& error) {
            s.vsr_error = s.hdr_error = error.what();
        }
    }
    return active();
}

uint32_t RtxVideo::active() const {
    const auto& s = *state;
    const bool vsr = s.controls.upscaler == Upscaler::Vsr && (s.controls.vsr_model == VsrModel::HighBitrate
        ? s.high_bitrate_error.empty() : (s.models && s.models->vsr && s.vsr_error.empty()));
    const bool hdr = s.models && s.controls.hdr && s.models->hdr && s.hdr_error.empty();
    const bool spatial = (s.controls.upscaler == Upscaler::Fsr1 || s.controls.upscaler == Upscaler::Nis ||
                          s.controls.upscaler == Upscaler::Ngu)
        && s.spatial_error.empty();
    return (vsr ? video_vsr : 0) | (hdr ? video_hdr : 0) | (spatial ? video_spatial : 0);
}

uint32_t RtxVideo::effects_for_sizing() const {
    // Reserve the VSR extent while NGX is loading so activation can reuse the swap chain.
    const bool vsr_loading = state->controls.upscaler == Upscaler::Vsr && state->loading.valid();
    return active() | (vsr_loading ? video_vsr : 0);
}

const char* RtxVideo::error(uint32_t effect) const {
    if (effect == video_spatial) return state->spatial_error.c_str();
    if (effect == video_vsr && state->controls.vsr_model == VsrModel::HighBitrate) return state->high_bitrate_error.c_str();
    return (effect == video_vsr ? state->vsr_error : state->hdr_error).c_str();
}

VideoImage RtxVideo::record(uint32_t slot, std::pair<uint32_t, uint32_t> target, bool use_hdr, VideoPath path) {
    auto& s = *state;
    auto& gpu = s.gpu;
    const auto effects = active();
    const bool high = s.controls.vsr_model == VsrModel::HighBitrate;
    auto& vsr_error = high ? s.high_bitrate_error : s.vsr_error;
    const bool hdr = (effects & video_hdr) != 0 && use_hdr;
    const bool scale_up = target.first >= gpu.width && target.second >= gpu.height &&
        (target.first > gpu.width || target.second > gpu.height);
    const bool recording = bool(gpu.recording);
    // Standard RTX VSR has no native-size enhancement pass. High-Bitrate
    // VSR can use a reduced 1:1 input when the installed model supports it.
    const bool vsr = (effects & video_vsr) && (!recording || scale_up || high);
    const bool reduce_first = recording && (effects & video_vsr) &&
        (target.first < gpu.width || target.second < gpu.height);
    const bool spatial = (effects & video_spatial) &&
        (s.controls.upscaler != Upscaler::Ngu || scale_up || recording);
    if ((effects & video_spatial) && !spatial) gpu.note(Gpu::NoNguScale);
    VideoImage image{gpu.image_view(slot), 0};
    if (!vsr && !hdr && !spatial && !reduce_first) return image;

    Texture* source = &s.color(slot);
    if (reduce_first) {
        if (command([&] { s.spatial.reduce(slot, target.first, target.second, false); }) != 1) return image;
        source = &s.spatial.result();
        image.descriptor = SpatialFilter::output_view;
    }
    auto& input = *source;
    if (command([&] { s.timestamp_resources(); }) < 0) {
        if (vsr) vsr_error = gpu_error;
        if (hdr) s.hdr_error = gpu_error;
        if (spatial) s.spatial_error = gpu_error;
        return image;
    }
    const auto index = UINT(gpu.active - gpu.allocators.data());
    const UINT stamp = index * timestamps_per_command;
    if (vsr) {
        // VSR accepts fractional enlargement. Reduce a smaller destination
        // with the presenter's bicubic pass after native-size enhancement.
        const UINT iw = reduce_first ? target.first : gpu.width;
        const UINT ih = reduce_first ? target.second : gpu.height;
        const UINT w = std::max(iw, target.first), h = std::max(ih, target.second);
        const auto prepared = command([&] {
            s.prepare(s.vsr, w, h, sdr_format, vsr_descriptor);
            if (high) s.prepare_high_bitrate(iw, ih, w, h);
        });
        if (prepared == 1) {
            s.stamp(stamp);
            bool applied;
            if (high) {
                s.high_bitrate->copy_input(input);
                // The input copy, CUDA release/acquire, output copy and timer
                // use the same direct queue, including separate-queue presents.
                const bool on_display_queue = path == VideoPath::DisplayQueue;
                auto* queue = on_display_queue ? gpu.display_queue.Get() : gpu.queue.Get();
                gpu.end(on_display_queue ? std::optional<uint64_t>(gpu.submitted) : std::nullopt);
                gpu.begin_source();
                applied = command([&] {
                    s.high_bitrate->run(queue);
                    s.high_bitrate->copy_output(s.vsr);
                }) == 1;
                if (!applied) vsr_error = gpu_error;
            } else {
                applied = s.evaluate_vsr(input, iw, ih, w, h);
            }
            if (applied) {
                image = {vsr_descriptor, video_vsr};
                source = &s.vsr;
            }
            s.stamp(stamp + 1);
            s.resolve(stamp);
        } else if (prepared < 0) {
            vsr_error = gpu_error;
        }
    }
    ID3D12DescriptorHeap* heaps[]{gpu.view_heap.Get()};
    if (spatial) {
        const auto [w, h] = target;
        gpu.list->SetDescriptorHeaps(1, heaps);
        s.stamp(stamp + 4);
        bool upscaled = false;
        const auto processed = command([&] {
            upscaled = s.spatial.record(s.controls.upscaler, slot, w, h, s.controls.sharpness);
        });
        if (processed == 1) {
            image = {SpatialFilter::output_view, video_spatial | (upscaled ? video_spatial_upscale : 0)};
            source = &s.spatial.result();
        } else if (processed < 0) {
            s.spatial_error = gpu_error;
        }
        s.stamp(stamp + 5);
        s.resolve(stamp + 4);
    }
    if (hdr) {
        const auto desc = source->resource->GetDesc();
        const auto prepared = command([&] { s.prepare(s.hdr, UINT(desc.Width), desc.Height, hdr_format, hdr_descriptor); });
        if (prepared == 1) {
            s.stamp(stamp + 2);
            if (s.evaluate_hdr(*source, UINT(desc.Width), desc.Height)) {
                image = {hdr_descriptor, image.effects | video_hdr};
                source = &s.hdr;
            }
            s.stamp(stamp + 3);
            s.resolve(stamp + 2);
        } else if (prepared < 0) {
            s.hdr_error = gpu_error;
        }
    }
    s.timing[index] = {image.effects, gpu.submitted + 1,
        (image.effects & video_spatial) && s.controls.upscaler == Upscaler::Nis ? s.spatial.nis_sample() : 0u};
    // A split CUDA submission can finish on a different command allocator.
    // Reserve the original timestamp range through the final resolve.
    if (gpu.active != &gpu.allocators[index]) gpu.allocators[index].fence = gpu.submitted + 1;
    gpu.transition(*source, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    gpu.list->SetDescriptorHeaps(1, heaps);
    return image;
}

UINT RtxVideo::collect(VideoSample* samples) {
    auto& s = *state;
    const auto completed = s.gpu.fence->GetCompletedValue();
    const auto scale = 1000.0 / s.gpu.timestamp_frequency;
    UINT count = 0;
    for (UINT i = 0; i < s.timing.size(); ++i) {
        auto& sample = s.timing[i];
        if (!sample.mask || sample.fence > completed) continue;
        const auto* tick = s.ticks + i * timestamps_per_command;
        if (sample.nis_sample && tick[5] > tick[4])
            s.spatial.observe_nis(sample.nis_sample, double(tick[5] - tick[4]) * scale);
        samples[count++] = {
            (sample.mask & video_vsr) ? double(tick[1] - tick[0]) * scale : -1,
            (sample.mask & video_hdr) ? double(tick[3] - tick[2]) * scale : -1,
            (sample.mask & video_spatial) ? double(tick[5] - tick[4]) * scale : -1,
        };
        sample = {};
    }
    return count;
}

Texture& RtxVideo::result(uint32_t effects) {
    if (effects & video_hdr) return state->hdr;
    if (effects & video_spatial) return state->spatial.result();
    return state->vsr;
}
