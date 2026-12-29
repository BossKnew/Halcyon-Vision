#include "flow.h"
#include "recording_swap.h"
#include "library.h"
#include "xess_multi.h"
#include "xefg_swapchain_d3d12.h"
#include "xell_d3d12.h"
#include <stdexcept>
#include <algorithm>

namespace {
void xe(int result, const char* operation) {
    if (result < 0) throw std::runtime_error(std::string(operation) + " (Intel " + std::to_string(result) + ")");
}

#define XESS_API(X) \
    X(xefgSwapChainD3D12CreateContext) X(xefgSwapChainD3D12BuildPipelines) \
    X(xefgSwapChainGetPipelineBuildStatus) X(xefgSwapChainSetLatencyReduction) \
    X(xefgSwapChainD3D12InitFromSwapChainDesc) X(xefgSwapChainD3D12GetSwapChainPtr) \
    X(xefgSwapChainD3D12TagFrameResource) X(xefgSwapChainTagFrameConstants) \
    X(xefgSwapChainSetPresentId) X(xefgSwapChainSetEnabled) X(xefgSwapChainSetUiCompositionState) \
    X(xefgSwapChainGetLastPresentStatus) X(xefgSwapChainDestroy)
#define XELL_API(X) X(xellD3D12CreateContext) X(xellSetSleepMode) X(xellAddMarkerData) X(xellSleep) X(xellDestroyContext)

// Context creation checks the SDK, driver and D3D12 device. The capability
// check stops here, before building pipelines or replacing a swap chain.
struct XessContext {
    Library xell, xess;
    XessMulti multi; // Restored after SDK teardown, before unloading the provider.
    decltype(&xefgSwapChainSetNumInterpolatedFrames) set_count = nullptr;
    UINT ceiling = 2, factor = 2;
    xell_context_handle_t latency = nullptr;
    xefg_swapchain_handle_t swapchain = nullptr;
#define DECLARE(fn) decltype(&::fn) fn##_ = nullptr;
    XESS_API(DECLARE)
    XELL_API(DECLARE)
#undef DECLARE

    ~XessContext() { release(); }
    void release() {
        if (swapchain) xefgSwapChainDestroy_(std::exchange(swapchain, nullptr));
        if (latency) xellDestroyContext_(std::exchange(latency, nullptr));
    }

    void create(ID3D12Device* device, const std::filesystem::path& path, UINT requested, IDXGIAdapter1* gpu = nullptr) {
        xell.load(path / L"libxell.dll");
        xess.load(path / L"libxess_fg.dll");
#define XEFG(fn) fn##_ = xess.symbol<decltype(fn##_)>(#fn);
#define XELL(fn) fn##_ = xell.symbol<decltype(fn##_)>(#fn);
        XESS_API(XEFG)
        XELL_API(XELL)
#undef XEFG
#undef XELL
        auto properties = reinterpret_cast<decltype(&xefgSwapChainGetProperties)>(
            GetProcAddress(xess.handle, "xefgSwapChainGetProperties"));
        set_count = reinterpret_cast<decltype(set_count)>(
            GetProcAddress(xess.handle, "xefgSwapChainSetNumInterpolatedFrames"));
        const bool multiple = requested > 2 && properties && set_count;
        DXGI_ADAPTER_DESC1 adapter{};
        if (multiple && gpu && SUCCEEDED(gpu->GetDesc1(&adapter)) && adapter.VendorId != 0x8086)
            multi.enable(xess.handle, path / L"libxess_fg.dll");
        xe(xellD3D12CreateContext_(device, &latency), "Create XeLL context");
        xell_sleep_params_t sleep{};
        sleep.bLowLatencyMode = 1;
        xe(xellSetSleepMode_(latency, &sleep), "Enable XeLL");
        xe(xefgSwapChainD3D12CreateContext_(device, &swapchain), "Create Intel XeSS-FG context");
        xefg_swapchain_properties_t caps{};
        if (multiple && properties(swapchain, &caps) == XEFG_SWAPCHAIN_RESULT_SUCCESS)
            ceiling = 1 + std::clamp(caps.maxSupportedInterpolations, 1u, 3u);
        xe(xefgSwapChainSetLatencyReduction_(swapchain, latency), "Connect Intel XeSS-FG to XeLL");
    }
};

struct Xess : XessContext {
    Gpu& gpu;
    ComPtr<RecordingFactory> output;
    UINT width, height;
    Texture zero_motion, depth;
    OverlayLayers overlay;
    bool composing_ui = false;
    UINT guide_width = 0, guide_height = 0;
    bool replaced_swap = false;
    bool active = false;
    bool enabled = true;
    bool first_frame = true;

    Xess(Gpu& gpu, UINT width, UINT height) : gpu(gpu), width(width), height(height) {}

    ~Xess() {
        try { gpu.drain(); } catch (...) {}
        if (replaced_swap) {
            gpu.stop_scanout();
            for (auto& buffer : gpu.back_buffers) buffer.Reset();
            gpu.latency.reset();
            gpu.swap.Reset();
        }
        release();
        gpu.proxy = false;
        if (gpu.window) output.Reset();
        if (replaced_swap && !output) {
            try {
                RECT rect{};
                GetClientRect(gpu.window, &rect);
                gpu.make_swap(std::max(1L, rect.right), std::max(1L, rect.bottom));
            } catch (...) {}
        }
    }

    void initialize(const std::filesystem::path& path, UINT requested) {
        create(gpu.device.Get(), path, requested, gpu.adapter.Get());
        xe(xefgSwapChainD3D12BuildPipelines_(swapchain, nullptr, false, 0), "Build Intel XeSS-FG pipelines");
    }

    void guidance(UINT w, UINT h) {
        constexpr auto uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        auto zero_texture = gpu.texture(w, h, DXGI_FORMAT_R16G16_FLOAT, uav, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        auto depth_texture = gpu.texture(w, h, DXGI_FORMAT_R32_FLOAT, uav, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        // The CPU descriptor must come from a nonshader-visible heap for clear.
        D3D12_DESCRIPTOR_HEAP_DESC heap_desc{D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 2, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, 0};
        if (!clear_heap) check(gpu.device->CreateDescriptorHeap(&heap_desc, IID_PPV_ARGS(&clear_heap)), "Create guidance clear heap");
        zero_motion = std::move(zero_texture);
        depth = std::move(depth_texture);
        guide_width = w;
        guide_height = h;
        gpu.uav(zero_motion.resource.Get(), DXGI_FORMAT_R16G16_FLOAT, 30);
        gpu.uav(depth.resource.Get(), DXGI_FORMAT_R32_FLOAT, 31);
        auto cpu = clear_heap->GetCPUDescriptorHandleForHeapStart();
        D3D12_UNORDERED_ACCESS_VIEW_DESC view{};
        view.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
        view.Format = DXGI_FORMAT_R16G16_FLOAT;
        gpu.device->CreateUnorderedAccessView(zero_motion.resource.Get(), nullptr, &view, cpu);
        view.Format = DXGI_FORMAT_R32_FLOAT;
        gpu.device->CreateUnorderedAccessView(depth.resource.Get(), nullptr, &view, {cpu.ptr + gpu.view_stride});
        gpu.begin();
        const float zero[]{0, 0, 0, 0}, plane[]{0.5f, 0.5f, 0.5f, 0.5f};
        gpu.list->ClearUnorderedAccessViewFloat(gpu.gpu(30), cpu, zero_motion.resource.Get(), zero, 0, nullptr);
        cpu.ptr += gpu.view_stride;
        gpu.list->ClearUnorderedAccessViewFloat(gpu.gpu(31), cpu, depth.resource.Get(), plane, 0, nullptr);
        gpu.transition(zero_motion, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        gpu.transition(depth, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        gpu.end();
    }

    void set_motion(FlowProvider provider, FlowPreset preset, UINT divisor) {
        if (provider > FlowProvider::Dis || preset > FlowPreset::High || (divisor != 1 && divisor != 2 && divisor != 4))
            throw std::invalid_argument("Invalid optical flow settings");
        // No descriptor may be rewritten while the previous search or present is
        // still reading it. The flow destructor also retires the NVOFA fence.
        if (guide_width) gpu.drain();
        first_frame = true;
        if (provider == FlowProvider::Zero) divisor = 2;
        const UINT w = flow_extent(width, divisor), h = flow_extent(height, divisor);
        if (w != guide_width || h != guide_height) guidance(w, h);
        if (provider != FlowProvider::Zero && !gpu.flow) throw std::runtime_error("Shared optical flow unavailable");
    }

    ComPtr<ID3D12DescriptorHeap> clear_heap;

    void attach() {
        if (active) return;
        if (!guide_width || !guide_height) throw std::runtime_error("Intel XeSS-FG guidance unavailable");
        const auto result = xefgSwapChainGetPipelineBuildStatus_(swapchain);
        if (result == XEFG_SWAPCHAIN_RESULT_ERROR_OPERATION_IN_PROGRESS)
            throw GpuError{DXGI_ERROR_WAS_STILL_DRAWING, "Intel XeSS-FG pipelines are building"};
        xe(result, "Build Intel XeSS-FG pipelines");

        gpu.drain();
        DXGI_SWAP_CHAIN_DESC1 description{};
        if (!gpu.swap) throw std::runtime_error("Missing swap chain");
        check(gpu.swap->GetDesc1(&description), "Read native swap chain description");
        // Both the back buffer and hudless input use the display encoding.
        if (gpu.hdr_output && description.Format != DXGI_FORMAT_R10G10B10A2_UNORM)
            throw GpuError{DXGI_ERROR_UNSUPPORTED, "Intel XeSS-FG requires an HDR10 swap chain"};
        const auto [output_width, output_height] = gpu.proxy_size();
        if (gpu.recording && gpu.window) output.Attach(new RecordingFactory(gpu, 4));
        description.Width = output_width;
        description.Height = output_height;
        description.Flags &= ~DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        gpu.stop_scanout();
        for (auto& buffer : gpu.back_buffers) buffer.Reset();
        gpu.latency.reset();
        gpu.swap.Reset();
        replaced_swap = true;
        xefg_swapchain_d3d12_init_params_t parameters{};
        parameters.maxInterpolatedFrames = ceiling - 1;
        factor = ceiling;
        // Frames without vectors have no UI resources. AUTO also accepts the
        // hudless color and transparent UI pair when the overlay is visible.
        parameters.uiMode = XEFG_SWAPCHAIN_UI_MODE_AUTO;
        parameters.creationNodeMask = parameters.visibleNodeMask = 1;
        xe(xefgSwapChainD3D12InitFromSwapChainDesc_(swapchain, output ? output->hwnd() : gpu.window, &description, nullptr,
            gpu.queue.Get(), output ? static_cast<IDXGIFactory2*>(output.Get()) : gpu.factory.Get(), &parameters),
            "Initialize Intel XeSS-FG proxy swap chain");
        if (output && !output->sink) throw std::runtime_error("XeSS did not initialize the recording chain");
        xe(xefgSwapChainD3D12GetSwapChainPtr_(swapchain, IID_PPV_ARGS(&gpu.swap)), "Get Intel XeSS-FG proxy swap chain");
        xe(xefgSwapChainSetUiCompositionState_(swapchain, XEFG_SWAPCHAIN_UI_COMPOSITION_STATE_DISABLED), "Start Intel XeSS-FG without UI");
        xe(xefgSwapChainSetEnabled_(swapchain, 1), "Enable Intel XeSS-FG");
        gpu.view_width = output_width;
        gpu.view_height = output_height;
        gpu.bind_swap();
        if (gpu.hdr_output) gpu.set_color_space(true);
        gpu.proxy = true;
        if (gpu.window) gpu.start_scanout();
        active = true;
    }

    void tag(Texture& texture, xefg_swapchain_resource_type_t type, UINT frame) {
        xefg_swapchain_d3d12_resource_data_t resource{};
        resource.type = type;
        resource.validity = XEFG_SWAPCHAIN_RV_UNTIL_NEXT_PRESENT;
        const auto desc = texture.resource->GetDesc();
        resource.resourceSize = {UINT(desc.Width), desc.Height};
        resource.pResource = texture.resource.Get();
        resource.incomingState = texture.state;
        xe(xefgSwapChainD3D12TagFrameResource_(swapchain, gpu.list.Get(), frame, &resource), "Tag Intel XeSS-FG frame resource");
    }

    void configure_overlay(bool compose) {
        if (compose == composing_ui) return;
        if (compose && !overlay.ui.resource) {
            const auto desc = gpu.back_buffers.front()->GetDesc();
            overlay.hudless = gpu.texture(UINT(desc.Width), desc.Height, desc.Format, D3D12_RESOURCE_FLAG_NONE);
            overlay.ui = gpu.texture(UINT(desc.Width), desc.Height, desc.Format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
            overlay.ui_target = gpu.rtv(UINT(gpu.back_buffers.size()) + 2);
            gpu.device->CreateRenderTargetView(overlay.ui.resource.Get(), nullptr, overlay.ui_target);
        }
        xe(xefgSwapChainSetUiCompositionState_(swapchain, compose ? XEFG_SWAPCHAIN_UI_COMPOSITION_STATE_ENABLED
            : XEFG_SWAPCHAIN_UI_COMPOSITION_STATE_DISABLED), "Set Intel XeSS-FG UI composition");
        composing_ui = compose;
    }

    void begin_frame(UINT frame) {
        if (gpu.window) xe(xellSleep_(latency, frame), "Wait for XeLL frame");
        xe(xellAddMarkerData_(latency, frame, XELL_SIMULATION_START), "Start XeLL simulation");
    }

    void prepare_frame(UINT frame) {
        xe(xellAddMarkerData_(latency, frame, XELL_SIMULATION_END), "End XeLL simulation");
        xe(xellAddMarkerData_(latency, frame, XELL_RENDERSUBMIT_START), "Start XeLL submission");
    }

    Presentation present(UINT slot, bool reset, UINT motion, UINT requested, UINT frame) {
        const bool generate = requested > 1;
        if (requested > ceiling) throw std::invalid_argument("Unsupported Intel XeSS-FG multiplier");
        const UINT desired = requested;
        // Keep the graph and overlay resources across 3x/4x switches. Intel
        // may compile on a count change, so never set it on a steady frame.
        if (generate && desired != factor) {
            xe(set_count(swapchain, desired - 1), "Set Intel XeSS-FG interpolation count");
            factor = desired;
            reset = true;
        }
        if (generate != enabled) {
            xe(xefgSwapChainSetEnabled_(swapchain, generate), "Change Intel XeSS-FG state");
            enabled = generate;
            reset = true;
        }
        const bool protect = generate && gpu.slots[slot].has_hud;
        const bool compose = protect || (generate && gpu.show_vectors && gpu.slots[slot].has_vectors);
        reset = reset || compose != composing_ui;
        configure_overlay(compose);
        if (protect) gpu.prepare_hud_layers(overlay);
        gpu.begin();
        Texture& vectors = motion == 2 ? gpu.slots[slot].vectors : motion == 1 ? expand_flow(*gpu.flow) : zero_motion;
        if (motion == 1) {
            const UINT first = Gpu::effects_queries + slot * 4;
            gpu.list->EndQuery(gpu.upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, first + 1);
            gpu.list->ResolveQueryData(gpu.upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, first, 2,
                gpu.timestamp_readback.Get(), UINT64(first) * sizeof(uint64_t));
        }
        const auto back = gpu.draw(slot, slot, compose ? &overlay : nullptr);
        if (compose) {
            tag(protect ? overlay.background : overlay.hudless, XEFG_SWAPCHAIN_RES_HUDLESS_COLOR, frame);
            tag(overlay.ui, XEFG_SWAPCHAIN_RES_UI, frame);
        }
        tag(vectors, XEFG_SWAPCHAIN_RES_MOTION_VECTOR, frame);
        if (vectors.resource.Get() != zero_motion.resource.Get()) ++gpu.flow_usage.xess_inputs;
        if (vectors.resource.Get() == gpu.slots[slot].vectors.resource.Get()) ++gpu.flow_usage.xess_cached_inputs;
        tag(depth, XEFG_SWAPCHAIN_RES_DEPTH, frame);
        xefg_swapchain_frame_constant_data_t constants{};
        for (UINT index = 0; index < 16; index += 5) {
            constants.viewMatrix[index] = 1;
            constants.projectionMatrix[index] = 1;
        }
        // Flow providers report displacements in pixels of the selected guide.
        constants.motionVectorScaleX = float(gpu.view_width) / guide_width;
        constants.motionVectorScaleY = float(gpu.view_height) / guide_height;
        constants.resetHistory = reset || first_frame;
        xe(xefgSwapChainTagFrameConstants_(swapchain, frame, &constants), "Tag Intel XeSS-FG constants");
        gpu.back_fences[back] = gpu.slots[slot].fence = gpu.end();
        if (motion == 1) {
            // NR using zero motion may already have timed its own inference
            // in the other half of this slot's four timestamps.
            auto& source = gpu.slots[slot];
            source.effects_fence = source.fence;
            source.effects_measured = 1 | (source.has_nr ? source.effects_measured & 2 : 0);
        }
        xe(xellAddMarkerData_(latency, frame, XELL_RENDERSUBMIT_END), "End XeLL submission");
        xe(xefgSwapChainSetPresentId_(swapchain, frame), "Set Intel XeSS-FG present ID");
        xe(xellAddMarkerData_(latency, frame, XELL_PRESENT_START), "Start XeLL present");
        auto result = gpu.present();
        xe(xellAddMarkerData_(latency, frame, XELL_PRESENT_END), "End XeLL present");
        xefg_swapchain_present_status_t last{};
        if (xefgSwapChainGetLastPresentStatus_(swapchain, &last) == XEFG_SWAPCHAIN_RESULT_SUCCESS
            && result.queued && last.framesPresented) {
            result.queued = last.framesPresented;
            if (last.frameGenResult == XEFG_SWAPCHAIN_RESULT_SUCCESS)
                result.generated = last.framesPresented - 1;
        }
        if (result.queued) first_frame = false;
        return result;
    }
};
#undef XESS_API
#undef XELL_API
}

bool xess_device_available(ID3D12Device* device, const wchar_t* directory) noexcept {
    try {
        XessContext probe;
        probe.create(device, directory, 2);
        return true;
    } catch (...) { return false; }
}

extern "C" Xess* hal_xess_create(Gpu* device, const wchar_t* path, UINT width, UINT height, UINT requested, UINT* maximum) {
    Xess* result = nullptr;
    command([&] {
        auto session = std::make_unique<Xess>(*device, width, height);
        session->initialize(path, requested);
        *maximum = session->ceiling;
        result = session.release();
    });
    return result;
}

extern "C" void hal_xess_destroy(Xess* session) { delete session; }
extern "C" int hal_xess_set_motion(Xess* session, FlowProvider provider, FlowPreset preset, UINT divisor) {
    return command([&] { session->set_motion(provider, preset, divisor); });
}
extern "C" int hal_xess_attach(Xess* session) { return command([&] { session->attach(); }); }
// Used only by the optical flow pixel test. Failed interpolations appear black.
extern "C" int hal_xess_probe_interpolated_frames(Xess* session, UINT enabled) {
    return command([&] {
        using DebugFeature = xefg_swapchain_result_t (*)(xefg_swapchain_handle_t, int, uint32_t, void*);
        const auto enable = session->xess.symbol<DebugFeature>("xefgSwapChainEnableDebugFeature");
        constexpr int show_only_interpolation = 0, present_failed_interpolation = 2;
        xe(enable(session->swapchain, show_only_interpolation, enabled, nullptr), "Show only interpolated frames");
        xe(enable(session->swapchain, present_failed_interpolation, enabled, nullptr), "Mark failed interpolation");
    });
}

extern "C" int hal_xess_probe_last_result(Xess* session) {
    xefg_swapchain_present_status_t last{};
    const auto result = session->xefgSwapChainGetLastPresentStatus_(session->swapchain, &last);
    return result == XEFG_SWAPCHAIN_RESULT_SUCCESS ? last.frameGenResult : result;
}

extern "C" int hal_xess_begin(Xess* session, UINT frame) {
    return command([&] { session->begin_frame(frame); });
}

extern "C" int hal_xess_prepare(Xess* session, UINT frame) {
    return command([&] { session->prepare_frame(frame); });
}

extern "C" void hal_xess_abandon(Xess* session, UINT frame) {
    session->xellAddMarkerData_(session->latency, frame, XELL_RENDERSUBMIT_END);
}

extern "C" int hal_xess_present(Xess* session, UINT slot, UINT reset, UINT motion, PresentSync sync, UINT factor, UINT frame, Presentation* result) {
    bool attempted = false;
    const int status = command([&] {
        session->gpu.configure_present(sync);
        if (!session->gpu.begin_present()) return;
        attempted = true;
        *result = session->present(slot, reset != 0, motion, factor, frame);
    });
    return status == 1 && !attempted ? 0 : status;
}
