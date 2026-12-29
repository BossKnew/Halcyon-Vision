#pragma once
#include "dovi.h"

#include <windows.h>
#include <d3d12.h>
#include <dxgi1_6.h>
#include <wrl/client.h>
#include <array>
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <exception>
#include <memory>
#include <optional>
#include <string>
#include <utility>
#include "reflex.h"

using Microsoft::WRL::ComPtr;

bool vfg_device_available(LUID adapter) noexcept;
bool xess_device_available(ID3D12Device* device, const wchar_t* directory) noexcept;

struct DecodedPlanes {
    ID3D12Resource* texture;
    ID3D12Fence* fence;
    uint64_t ready;
};

struct GpuError {
    HRESULT code;
    const char* operation;
};

inline void check(HRESULT result, const char* operation) {
    if (FAILED(result)) throw GpuError{result, operation};
}

// Motion guides use only mip zero. Image filters and presentation opt in
// to the full mip chain and can restrict visibility to the pixel shader.
inline D3D12_STATIC_SAMPLER_DESC linear_clamp_sampler(
    float max_lod = 0.0f, D3D12_SHADER_VISIBILITY visibility = D3D12_SHADER_VISIBILITY_ALL) noexcept {
    D3D12_STATIC_SAMPLER_DESC sampler{};
    sampler.Filter = D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT;
    sampler.AddressU = sampler.AddressV = sampler.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
    sampler.MaxAnisotropy = 1;
    sampler.ComparisonFunc = D3D12_COMPARISON_FUNC_ALWAYS;
    sampler.MaxLOD = max_lod;
    sampler.ShaderVisibility = visibility;
    return sampler;
}

extern thread_local std::string gpu_error;

template<class Operation>
int command(Operation operation) {
    try {
        operation();
        return 1;
    } catch (const GpuError& error) {
        if (error.code == DXGI_ERROR_WAS_STILL_DRAWING) return 0;
        char message[160];
        snprintf(message, sizeof(message), "%s (0x%08lx)", error.operation, static_cast<unsigned long>(error.code));
        gpu_error = message;
        return -1;
    } catch (const std::exception& error) {
        gpu_error = error.what();
        return -1;
    }
}

struct Event {
    HANDLE handle = nullptr;
    ~Event() { if (handle) CloseHandle(handle); }
    void reset(HANDLE value = nullptr) {
        if (handle) CloseHandle(handle);
        handle = value;
    }
};

// Owned by a single rendering provider and bound to one increasing fence.
// A source or timer wake must not register the same completion a second time.
struct FenceEvent {
    Event event;
    uint64_t armed = 0;

    HANDLE pending(ID3D12Fence* fence, uint64_t value) {
        if (!value || fence->GetCompletedValue() >= value) return nullptr;
        if (!event.handle) event.reset(CreateEventW(nullptr, FALSE, FALSE, nullptr));
        if (event.handle && armed != value) {
            if (FAILED(fence->SetEventOnCompletion(value, event.handle))) return nullptr;
            armed = value;
        }
        return event.handle;
    }
};

struct Texture {
    ComPtr<ID3D12Resource> resource;
    D3D12_RESOURCE_STATES state = D3D12_RESOURCE_STATE_COMMON;
};

struct OverlayLayers {
    Texture hudless, ui, background;
    D3D12_CPU_DESCRIPTOR_HANDLE ui_target{}, background_target{};
    ComPtr<ID3D12PipelineState> foreground_ps, background_ps;
};

struct Slot {
    Texture color;
    Texture enhanced, vectors;
    Texture hud_state, hud_base;
    bool has_hud = false, has_base = false, stabilize = false;
    bool has_nr = false, has_vectors = false;
    bool processed_source = false;
    uint64_t source_reference = 0;
    bool source_reset = false;
    bool source_nr_flow = false;
    uint64_t effects_fence = 0;
    UINT effects_measured = 0;
    ComPtr<ID3D12Resource> upload;
    Texture local_input;
    uint8_t* mapped = nullptr;
    UINT64 upload_capacity = 0;
    bool direct_upload = false;
    double direct_write_ms = -1.0;
    uint64_t fence = 0;
    uint64_t upload_fence = 0;
    bool upload_on_display = false;
    bool measured_balance = false, measured_smart = false;
    uint64_t upload_sequence = 0;
    double upload_cpu_ms = 0;
    bool reserved = false;
    UINT source_peak = 1000;
    bool scene_light = false;
};

enum class PresentSync : uint32_t { Vsync, Vrr = 2 };
// Shared with settings::Upscaler through VideoControls.
enum class Upscaler : uint32_t { Off, Vsr, Fsr1, Nis, Ngu };

struct ScanoutSample {
    uint64_t sync_qpc = 0;
    uint64_t observed_qpc = 0;
    uint32_t present_id = 0;
    uint32_t present_refresh = 0;
    uint32_t sync_refresh = 0;
};

struct ScanoutBatch {
    std::array<ScanoutSample, 64> samples;
    uint64_t max_gap_qpc = 0;
    uint32_t count = 0;
    uint32_t overrun = 0;
    uint32_t disjoint = 0;
    int32_t composition = -2; // -2 no update, -1 unavailable, otherwise DXGI_FRAME_PRESENTATION_MODE
};

struct PreparedPresent {
    uint64_t fence = 0;
    uint32_t buffer = 0;
};

struct Presentation {
    uint64_t submit_qpc = 0;
    uint32_t submitted_id = 0;
    uint32_t generated = 0;
    uint32_t queued = 0;
    uint32_t video_effects = 0;
    PresentSync sync = PresentSync::Vsync;
    uint32_t interval = 0;
    uint32_t flags = 0;
    uint64_t present_ticks = 0;
};

struct UploadTiming {
    uint64_t sequence = 0;
    uint64_t completed_qpc = 0;
    double millis = 0;
    double direct_write_ms = -1.0;
    double cpu_ms = 0;
    double balance_analysis_ms = -1.0;
    float tint[4]{};
};

struct RecordTap;
class RtxVideo;
class ScanoutMonitor;
class NeuralRenderer;
struct OpticalFlow;
void destroy_flow(OpticalFlow*);

struct FlowUsage {
    uint64_t searches = 0, nr_inputs = 0, xess_inputs = 0, xess_cached_inputs = 0;
    uint64_t overlay_draws = 0, contexts = 0, reference_primes = 0;
};

struct Gpu {
    // Shared with the CUDA worker. Keep transient native failures visible
    // until this device is retired, even after a successful reconfiguration.
    enum Fallback : UINT {
        SharedQueue = 1, NoCost = 2, FullZeroField = 4, NguFloat = 8, NoSpatialReuse = 16,
        NoNguScale = 32, NisResize = 128, UploadHeap = 256
    };
    std::atomic<UINT> fallbacks{0};
    void note(Fallback reason) {
        if (!(fallbacks.load(std::memory_order_relaxed) & reason))
            fallbacks.fetch_or(reason, std::memory_order_relaxed);
    }

    // Size descriptor, readback and ABI buffers for the upper bound.
    // Allocate textures only when used. The flow guide UAVs start at 24.
    static constexpr UINT base_slots = 8, slot_count = 10;
    static_assert(slot_count * 2 <= 24);
    UINT slot_limit = base_slots, peak_slots = 0, peak_allocators = 0;
    uint64_t slot_stalls = 0, allocator_stalls = 0, source_waits = 0, available_bytes = 0;
    ULONGLONG last_pressure = 0, next_growth = 0;
    bool expand_slots();
    static constexpr UINT frame_descriptors = slot_count * 2;
    static constexpr UINT swap_flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
    static constexpr UINT base_allocators = 12, allocator_count = 16;
    UINT allocator_limit = base_allocators;

    HWND window;
    ComPtr<IDXGIFactory6> factory;
    ComPtr<IDXGIAdapter1> adapter;
    ComPtr<ID3D12Device> device;
    ComPtr<ID3D12CommandQueue> queue, display_queue;
    ComPtr<ID3D12Fence> fence, display_fence;
    ReflexSession reflex;
    Event completion;
    uint64_t submitted = 0, display_serial = 0;
    struct Allocator {
        ComPtr<ID3D12CommandAllocator> handle;
        uint64_t fence = 0;
    };
    std::array<Allocator, allocator_count> allocators;
    Allocator* active = nullptr;
    ComPtr<ID3D12GraphicsCommandList> list;
    ComPtr<ID3D12DescriptorHeap> view_heap, rtv_heap;
    UINT view_stride = 0, rtv_stride = 0;
    ComPtr<ID3D12RootSignature> convert_root, draw_root;
    ComPtr<ID3D12PipelineState> convert_pipeline, dovi_pipeline, draw_pipeline;
    std::array<ComPtr<ID3D12PipelineState>, 2> balance_sample, balance_convert;
    ComPtr<ID3D12PipelineState> balance_finish, smart_analysis, smart_finish;
    Texture balance_stats;
    UINT last_balance_mode = 0, balance_parity = 0;
    float last_adaptive_strength = 1.0f;
    ComPtr<ID3D12PipelineState> hdr_pipeline, sdr_in_hdr_pipeline;
    ComPtr<ID3D12PipelineState> hdr_to_sdr_pipeline, scene_to_hdr_pipeline;
    UINT transfer = 0, display_peak = 0;
    ComPtr<ID3D12QueryHeap> upload_timestamps;
    ComPtr<ID3D12Resource> timestamp_readback;
    std::shared_ptr<RecordTap> recording;
    const uint64_t* timestamp_data = nullptr;
    uint64_t timestamp_frequency = 0;
    uint64_t gpu_clock_anchor = 0, cpu_clock_anchor = 0, clock_observed_qpc = 0;
    LARGE_INTEGER cpu_clock_frequency{};
    bool gpu_upload = false;
    UINT nis_threads = 0;
    std::array<Slot, slot_count> slots;
    UINT width = 0, height = 0, view_width = 0, view_height = 0;
    UINT client_width = 0, client_height = 0;
    bool hdr_output = false;
    bool tearing = false;
    bool proxy = false;
    uint32_t video_effects = 0;
    std::unique_ptr<RtxVideo> video;
    std::unique_ptr<OpticalFlow, decltype(&destroy_flow)> flow{nullptr, destroy_flow};
    std::unique_ptr<NeuralRenderer> nr;
    // GPU tests compare cumulative committed texture allocations for identical input sequences.
    uint64_t test_texture_bytes = UINT64_MAX;
    bool nr_reference = false; // For GPU equivalence tests, set before creating any NR resources.
    bool show_vectors = false;
    FlowUsage flow_usage;
    ComPtr<ID3D12PipelineState> overlay_sdr, overlay_hdr;
    static constexpr UINT vector_view = 128, enhanced_view = vector_view + slot_count;
    static constexpr UINT vector_uav = 176;
    static_assert(enhanced_view + 2 * slot_count + 5 <= vector_uav);
    static constexpr UINT plane_view = vector_uav + slot_count;
    static constexpr UINT null_planes = plane_view + 2 * slot_count;
    static constexpr UINT memc_view = null_planes + 2; // two luma pyramids and four motion fields (SRV/UAV pairs)
    static constexpr UINT hud_view = memc_view + 20; // state and clean image SRV/UAV pairs for each source
    static constexpr UINT hud_scratch = hud_view + 4 * slot_count;
    static constexpr UINT rail_view = hud_scratch + 2, change_view = rail_view + 2;
    static constexpr UINT synthesis_view = change_view + 2, hud_proxy = synthesis_view + 2;
    ComPtr<ID3D12RootSignature> hud_root;
    ComPtr<ID3D12PipelineState> hud_detect, hud_separate, hud_proxy_mask, hud_restore;
    ComPtr<ID3D12PipelineState> hud_rails, hud_changes, hud_stabilize;
    Texture hud_evidence, rail_map, change_map, synthesis;
    uint64_t hud_retire_after = 0;
    void reclaim_hud();
    Texture& generation_input(UINT i) { return slots[i].has_base ? slots[i].hud_base : image(i); }
    UINT generation_view(UINT i) const { return slots[i].has_base ? hud_view + 4 * i + 2 : image_view(i); }
    // The processing queue serializes synthesis and filtering within one list.
    // A single scratch surface serves all subframes without a full image copy.
    Texture& generated_target(UINT current, UINT output) { return slots[current].stabilize ? synthesis : slots[output].color; }
    UINT generated_view(UINT current, UINT output) const { return slots[current].stabilize ? synthesis_view : output * 2; }
    void prepare_hud(UINT previous, UINT current, UINT modes);
    bool restore_hud(UINT previous, UINT current, UINT output, float phase);
    void prepare_hud_layers(OverlayLayers& layers);
    static constexpr UINT effects_queries = slot_count * 2;
    static constexpr UINT balance_queries = effects_queries + slot_count * 4;
    static constexpr UINT preview_queries = balance_queries + slot_count * 2;
    static constexpr UINT tint_offset = (preview_queries + 3) * sizeof(uint64_t);
    Texture& image(UINT i) { return slots[i].has_nr ? slots[i].enhanced : slots[i].color; }
    UINT image_view(UINT i) const { return slots[i].has_nr ? enhanced_view + i * 2 : i * 2; }

    ComPtr<IDXGISwapChain4> swap;
    ComPtr<IDXGIFactory1> display_factory;
    ComPtr<IDXGIOutput6> display_output;
    HMONITOR display_monitor = nullptr;
    Event latency;
    Event back_ready;
    uint64_t back_ready_fence = 0;
    HANDLE present_blocker = nullptr;
    PresentSync present_sync = PresentSync::Vsync;
    bool memc_active = false, buffered_present = false;
    bool occluded = false;
    std::unique_ptr<ScanoutMonitor> scanout_monitor;
    std::array<ComPtr<ID3D12Resource>, 3> back_buffers;
    std::array<uint64_t, 3> back_fences{};
    std::array<uint32_t, 3> preview_ids{};
    uint64_t preview_gpu = 0, preview_cpu = 0, preview_frequency = 0;
    bool can_present = true;
    uint64_t excess_present_credits = 0;
    uint64_t capacity_probe_at = 0;

    explicit Gpu(HWND window, uint64_t requested);
    static ComPtr<IDXGIAdapter1> select_adapter(IDXGIFactory6* factory, ComPtr<ID3D12Device>& device, uint64_t requested);
    ~Gpu();
    void begin();
    void begin_source();
    uint64_t end(std::optional<uint64_t> display_after = std::nullopt);
    void drain();
    void pipelines();
    void format(UINT width, UINT height, UINT signal);
    UINT reserve();
    void release(UINT slot);
    void transition(Texture& texture, D3D12_RESOURCE_STATES state);
    void uav_barrier(ID3D12Resource* resource);
    void prepare_balance(bool dovi, bool smart);
    void upload(UINT slot, const uint8_t* data, UINT size, UINT pixel_format, UINT full, UINT matrix, UINT primaries, UINT chroma_location,
                const DoviMapping* dovi, bool stage, UINT balance_mode, float adaptation, float strength, bool locked,
                const DecodedPlanes* planes, PreparedPresent* preview, bool trace_preview);
    UINT upload_times(UploadTiming* times, bool calibrate);
    void resize(UINT width, UINT height);
    void resize_swap(UINT width, UINT height, DXGI_FORMAT format);
    void bind_swap();
    void make_swap(UINT width, UINT height);
    void set_color_space(bool hdr);
    void set_hdr(bool hdr);
    bool display_hdr();
    std::pair<UINT, UINT> fitted_video_size(UINT w, UINT h) const;
    std::pair<UINT, UINT> proxy_size() const;
    void configure_present(PresentSync sync);
    void drain_present_credits();
    bool begin_present();
    bool present_queue_empty() const;
    bool ready_to_present(uint64_t fence_value);
    bool calibrate_preview();
    void stamp_preview(UINT index, bool trace_preview);
    PreparedPresent draw_for_present(UINT slot, UINT guide, bool trace_preview);
    UINT draw(UINT slot, UINT guide, OverlayLayers* layers = nullptr);
    void draw_overlay(UINT guide, bool hdr, D3D12_CPU_DESCRIPTOR_HANDLE target, D3D12_VIEWPORT viewport,
                      D3D12_RECT bounds, D3D12_CPU_DESCRIPTOR_HANDLE ui_target = {});
    void blit(UINT descriptor, D3D12_CPU_DESCRIPTOR_HANDLE target, D3D12_VIEWPORT viewport,
              D3D12_RECT bounds, ID3D12PipelineState* pipeline, UINT source_peak = 0, UINT target_peak = 0, UINT mask = UINT_MAX);
    ID3D12PipelineState* native_pipeline(UINT slot, bool hdr, UINT peak);
    Presentation present(uint64_t reflex_frame = 0, UINT sync_interval = 1);
    void start_scanout();
    void stop_scanout();
    double refresh() const;
    D3D12_CPU_DESCRIPTOR_HANDLE cpu(UINT index) const;
    D3D12_GPU_DESCRIPTOR_HANDLE gpu(UINT index) const;
    D3D12_CPU_DESCRIPTOR_HANDLE rtv(UINT index) const;
    ComPtr<ID3D12Resource> buffer(UINT64 size, D3D12_HEAP_TYPE heap, D3D12_RESOURCE_STATES state,
                                  D3D12_HEAP_FLAGS flags = D3D12_HEAP_FLAG_NONE,
                                  D3D12_RESOURCE_FLAGS resource_flags = D3D12_RESOURCE_FLAG_NONE);
    Texture texture(UINT w, UINT h, DXGI_FORMAT format, D3D12_RESOURCE_FLAGS flags,
                     D3D12_RESOURCE_STATES state = D3D12_RESOURCE_STATE_COMMON);
    ComPtr<ID3D12RootSignature> signature(const D3D12_ROOT_SIGNATURE_DESC& desc);
    ComPtr<ID3D12PipelineState> compute(ID3D12RootSignature* signature, D3D12_SHADER_BYTECODE bytecode);
    ComPtr<ID3D12PipelineState> blit_pipeline(DXGI_FORMAT format, D3D12_SHADER_BYTECODE shader = {});
    void srv(ID3D12Resource* resource, DXGI_FORMAT format, UINT index);
    void uav(ID3D12Resource* resource, DXGI_FORMAT format, UINT index);
};
