#include "gpu.h"
#include "rtx_video.h"
#include "spatial_filter.h"
#include "neural_render.h"
#ifdef HALCYON_WITH_NVAPI
#include <nvapi.h>
#endif

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <exception>
#include <chrono>
#include <mutex>
#include <thread>
#include <vector>
#include <initguid.h>
#include <d3d12video.h>
#include "kConvert.h"
#include "kConvertDovi.h"
#include "kSampleBalance.h"
#include "kSampleDoviBalance.h"
#include "kFinishBalance.h"
#include "kAnalyzeSmart.h"
#include "kFinishSmart.h"
#include "kConvertBalanced.h"
#include "kConvertDoviBalanced.h"
#include "kVertex.h"
#include "kPixel.h"
#include "kSdrInHdr.h"
#include "kHdrToSdr.h"
#include "kSceneToHdr.h"
#include "record_tap.h"

using RecordingHandle = std::shared_ptr<RecordTap>;
extern "C" void* hal_record_start(Gpu* g,UINT w,UINT h) {
    RecordingHandle* out=nullptr;
    command([&]{
        auto r=std::make_shared<RecordTap>(*g,w,h);
        out=new RecordingHandle(r);
        g->recording=std::move(r);
    });
    return out;
}
extern "C" void hal_record_stop(Gpu* g) {
    if(g->recording) command([&]{g->drain();g->recording.reset();});
}
extern "C" int64_t hal_record_read(RecordingHandle* h,uint8_t* pixels,size_t len) {
    return (*h)->read(pixels,len);
}
extern "C" void hal_record_free(RecordingHandle* h) {delete h;}

thread_local std::string gpu_error;
constexpr DXGI_FORMAT color_format = DXGI_FORMAT_R8G8B8A8_UNORM;
constexpr DXGI_FORMAT hdr_format = DXGI_FORMAT_R10G10B10A2_UNORM;

class ScanoutMonitor {
public:
    explicit ScanoutMonitor(IDXGISwapChain4* swap, bool proxy) {
        stop_.reset(CreateEventW(nullptr, TRUE, FALSE, nullptr));
        ready_.reset(CreateEventW(nullptr, FALSE, FALSE, nullptr));
        resume_.reset(CreateEventW(nullptr, FALSE, FALSE, nullptr));
        if (stop_.handle && ready_.handle) worker_ = std::thread([this, swap, proxy] { run(swap, proxy); });
    }

    ~ScanoutMonitor() {
        if (!worker_.joinable()) return;
        SetEvent(stop_.handle);
        worker_.join();
    }

    HANDLE ready() const { return worker_.joinable() ? ready_.handle : nullptr; }

    void submitted(UINT id) {
        pending_id_.store(id, std::memory_order_relaxed);
        // A zero timestamp means the sampler has parked. Only that transition
        // needs a kernel wake, including a submission just before the wait.
        if (resume_.handle && !last_submit_.exchange(GetTickCount64())) SetEvent(resume_.handle);
    }

    void reset() {
        std::lock_guard lock(mutex_);
        ++revision_;
        composition_ = -1;
        count_ = 0;
        max_gap_ = 0;
        disjoint_ = true;
        if (ready_.handle) SetEvent(ready_.handle);
    }

    void take(ScanoutBatch& batch) {
        const std::unique_lock lock(mutex_, std::try_to_lock);
        if (!lock) return;
        const auto first = (next_ + samples_.size() - count_) % samples_.size();
        for (size_t i = 0; i < count_; ++i) batch.samples[i] = samples_[(first + i) % samples_.size()];
        batch.count = uint32_t(std::exchange(count_, 0));
        batch.max_gap_qpc = std::exchange(max_gap_, 0);
        batch.overrun = std::exchange(overrun_, 0);
        batch.disjoint = std::exchange(disjoint_, false);
        batch.composition = composition_;
        if (ready_.handle) ResetEvent(ready_.handle);
    }

private:
    void run(IDXGISwapChain4* swap, bool proxy) {
        ComPtr<IDXGISwapChainMedia> media;
        swap->QueryInterface(IID_PPV_ARGS(&media));
        ULONGLONG next_mode = 0;
        bool use_media = false;
        unsigned unavailable = 0;
        LARGE_INTEGER frequency{};
        QueryPerformanceFrequency(&frequency);
        double refresh_us = 1000000. / 60., oversleep_us = 0.;
        uint64_t expected_wake = 0;
        Event timer;
        timer.reset(CreateWaitableTimerExW(nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                                          TIMER_MODIFY_STATE | SYNCHRONIZE));
        const HANDLE wait[]{stop_.handle, timer.handle};
        ScanoutSample last{};
        uint64_t last_poll = 0, gap = 0;
        uint32_t revision = revision_.load();
        bool disjoint = false;
        while (WaitForSingleObject(stop_.handle, 0) == WAIT_TIMEOUT) {
            // Keep sampling the tail of the queue, then sleep during a pause
            // or signal loss. Never include the intentional idle time as jitter.
            auto last_submit = last_submit_.load();
            if (resume_.handle && GetTickCount64() - last_submit >= 500) {
                if (!last_submit_.compare_exchange_strong(last_submit, 0)) continue;
                const HANDLE idle[]{stop_.handle, resume_.handle};
                if (WaitForMultipleObjects(2, idle, FALSE, INFINITE) != WAIT_OBJECT_0 + 1) return;
                last_poll = 0;
                continue;
            }
            if (const auto current = revision_.load(); current != revision) {
                revision = current;
                last = {};
                last_poll = gap = next_mode = expected_wake = 0;
                refresh_us = 1000000. / 60.;
                oversleep_us = 0.;
            }
            DXGI_FRAME_STATISTICS stats{};
            HRESULT result = !use_media || unavailable >= 8 ? swap->GetFrameStatistics(&stats) : E_FAIL;
            if (use_media && result == S_OK && stats.SyncQPCTime.QuadPart > 0) { reset(); use_media = false; }
            // Also sample normal HWND swapchains. A telemetry query must never
            // change the source of scanout receipts or block the render thread.
            const bool fallback = proxy && (use_media || (unavailable >= 8 && (result != S_OK || !stats.SyncQPCTime.QuadPart)));
            if (media && (fallback || GetTickCount64() >= next_mode)) {
                DXGI_FRAME_STATISTICS_MEDIA sample{};
                const auto hr = media->GetFrameStatisticsMedia(&sample);
                if (GetTickCount64() >= next_mode) {
                    next_mode = GetTickCount64() + 250;
                    std::lock_guard lock(mutex_);
                    if (revision_.load() == revision)
                        composition_ = hr == S_OK && sample.SyncQPCTime.QuadPart > 0 ? int(sample.CompositionMode) : -1;
                }
                if (fallback && hr == S_OK && sample.SyncQPCTime.QuadPart > 0) {
                    if (!use_media) { reset(); use_media = true; }
                    stats.PresentCount = sample.PresentCount;
                    stats.PresentRefreshCount = sample.PresentRefreshCount;
                    stats.SyncRefreshCount = sample.SyncRefreshCount;
                    stats.SyncQPCTime = sample.SyncQPCTime;
                    result = S_OK;
                } else if (use_media) { result = hr; }
            }
            unavailable = result == S_OK && stats.SyncQPCTime.QuadPart > 0 ? 0 : std::min(unavailable + 1, 9u);
            if (result == DXGI_ERROR_FRAME_STATISTICS_DISJOINT) {
                // Subsequent valid samples form a new observation sequence.
                if (!disjoint) reset();
                disjoint = true;
            } else if (result == S_OK && stats.SyncQPCTime.QuadPart > 0) {
                disjoint = false;
                LARGE_INTEGER observed{};
                QueryPerformanceCounter(&observed);
                const auto now = uint64_t(observed.QuadPart);
                const UINT elapsed = stats.SyncRefreshCount - last.sync_refresh;
                if (last.sync_qpc && elapsed && elapsed <= 8 && uint64_t(stats.SyncQPCTime.QuadPart) > last.sync_qpc) {
                    const double us = (uint64_t(stats.SyncQPCTime.QuadPart) - last.sync_qpc) * 1e6 /
                                      (frequency.QuadPart * double(elapsed));
                    if (us >= 1000. && us <= 50000.) refresh_us += (us - refresh_us) * .25;
                }
                if (expected_wake) {
                    const double late = now > expected_wake ? (now - expected_wake) * 1e6 / frequency.QuadPart : 0.;
                    oversleep_us += (std::min(late, refresh_us / 6) - oversleep_us) * .125;
                }
                if (last_poll) gap = std::max(gap, now - last_poll);
                last_poll = now;
                if (last.sync_refresh != stats.SyncRefreshCount || last.present_id != stats.PresentCount
                    || last.present_refresh != stats.PresentRefreshCount || !last.sync_qpc) {
                    last = {uint64_t(stats.SyncQPCTime.QuadPart), now, stats.PresentCount,
                            stats.PresentRefreshCount, stats.SyncRefreshCount};
                    std::lock_guard lock(mutex_);
                    if (revision_.load() == revision) {
                        samples_[next_] = last;
                        next_ = (next_ + 1) % samples_.size();
                        if (count_ == samples_.size()) ++overrun_;
                        else ++count_;
                        max_gap_ = std::max(max_gap_, std::exchange(gap, 0));
                        SetEvent(ready_.handle);
                    }
                }
            }
            LARGE_INTEGER due{};
            // The waitable swap chain controls admission. Poll only to observe
            // scanout, leaving several opportunities per pending refresh.
            const auto pending = pending_id_.load(std::memory_order_relaxed);
            const double fraction = pending && pending != last.present_id ? .18 : .35;
            const auto base = std::clamp(refresh_us * fraction - oversleep_us, 550., 4000.);
            const auto us = std::min(32000., base * (1u << std::min(unavailable / 3, 3u)));
            const DWORD poll_ms = (DWORD(us) + 999) / 1000;
            due.QuadPart = -LONGLONG(us * 10.);
            LARGE_INTEGER begin{};
            QueryPerformanceCounter(&begin);
            expected_wake = begin.QuadPart + uint64_t(us * frequency.QuadPart / 1e6);
            if (timer.handle && SetWaitableTimer(timer.handle, &due, 0, nullptr, nullptr, FALSE)) {
                if (WaitForMultipleObjects(2, wait, FALSE, poll_ms + 6) == WAIT_OBJECT_0) return;
            } else if (WaitForSingleObject(stop_.handle, poll_ms) == WAIT_OBJECT_0) return;
        }
    }

    Event stop_, ready_, resume_;
    std::atomic_uint64_t last_submit_{GetTickCount64()};
    std::atomic_uint32_t pending_id_{0};
    std::thread worker_;
    std::mutex mutex_;
    std::atomic_uint32_t revision_{0};
    std::array<ScanoutSample, 64> samples_{};
    size_t next_ = 0, count_ = 0;
    uint64_t max_gap_ = 0;
    uint32_t overrun_ = 0;
    int32_t composition_ = -1;
    bool disjoint_ = false;
};

namespace {
uint64_t adapterId(LUID id) {
    return uint64_t(uint32_t(id.HighPart)) << 32 | id.LowPart;
}

// Rust AdapterInfo in gpu.rs. The path never leaves this function. The hash
// identifies a PnP instance across boots, the LUID only identifies this session.
struct AdapterInfo {
    uint64_t key, luid, dedicated;
    UINT vendor, uma;
    wchar_t name[128];
};

uint64_t adapterKey(const DXGI_ADAPTER_DESC1& desc) {
    DISPLAYCONFIG_ADAPTER_NAME name{};
    name.header = {DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME, sizeof(name), desc.AdapterLuid, 0};
    uint64_t key = 14695981039346656037ull;
    auto mix = [&](UINT v) { key = (key ^ v) * 1099511628211ull; };
    mix(desc.VendorId);
    mix(desc.DeviceId);
    mix(desc.SubSysId);
    mix(desc.Revision);
    if (DisplayConfigGetDeviceInfo(&name.header) == ERROR_SUCCESS) {
        for (auto c : name.adapterDevicePath) {
            if (!c) break;
            mix(c);
        }
    }
    return key ? key : 1;
}
}

extern "C" UINT hal_gpu_adapters(AdapterInfo* out, UINT capacity) {
    ComPtr<IDXGIFactory6> factory;
    if (FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory)))) return 0;
    UINT count = 0;
    for (UINT i = 0; count < capacity; ++i) {
        ComPtr<IDXGIAdapter1> adapter;
        if (FAILED(factory->EnumAdapterByGpuPreference(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IID_PPV_ARGS(&adapter)))) break;
        DXGI_ADAPTER_DESC1 desc{};
        ComPtr<ID3D12Device> device;
        if (FAILED(adapter->GetDesc1(&desc)) || (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) ||
            FAILED(D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_12_0, IID_PPV_ARGS(&device)))) continue;
        D3D12_FEATURE_DATA_ARCHITECTURE arch{};
        bool uma = SUCCEEDED(device->CheckFeatureSupport(D3D12_FEATURE_ARCHITECTURE, &arch, sizeof(arch))) && arch.UMA;
        auto& entry = out[count++];
        entry = {adapterKey(desc), adapterId(desc.AdapterLuid), desc.DedicatedVideoMemory, desc.VendorId, UINT(uma), {}};
        wcsncpy_s(entry.name, desc.Description, _TRUNCATE);
    }
    return count;
}

// The compute menu is sorted by performance, while FFmpeg's D3D11VA device
// argument uses EnumAdapters1 order. Match the session LUID before probing.
extern "C" UINT hal_gpu_codec_info(uint64_t luid, UINT* vendor, UINT* index) {
    ComPtr<IDXGIFactory1> factory;
    if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return 0;
    for (UINT i = 0; ; ++i) {
        ComPtr<IDXGIAdapter1> adapter;
        if (FAILED(factory->EnumAdapters1(i, &adapter))) return 0;
        DXGI_ADAPTER_DESC1 desc{};
        if (FAILED(adapter->GetDesc1(&desc)) || adapterId(desc.AdapterLuid) != luid) continue;
        *vendor = desc.VendorId;
        *index = i;
        ComPtr<ID3D12Device> device;
        ComPtr<ID3D12VideoDevice> video;
        if (FAILED(D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_12_0, IID_PPV_ARGS(&device))) ||
            FAILED(device.As(&video))) return 0;
        const GUID profiles[]{D3D12_VIDEO_DECODE_PROFILE_H264, D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN,
                              D3D12_VIDEO_DECODE_PROFILE_VP9, D3D12_VIDEO_DECODE_PROFILE_AV1_PROFILE0};
        UINT mask = 0;
        for (UINT p = 0; p < std::size(profiles); ++p) {
            D3D12_FEATURE_DATA_VIDEO_DECODE_SUPPORT support{};
            support.Configuration.DecodeProfile = profiles[p];
            support.Width = 1280;
            support.Height = 720;
            support.DecodeFormat = DXGI_FORMAT_NV12;
            support.FrameRate = {30, 1};
            if (SUCCEEDED(video->CheckFeatureSupport(D3D12_FEATURE_VIDEO_DECODE_SUPPORT, &support, sizeof(support))) &&
                (support.SupportFlags & D3D12_VIDEO_DECODE_SUPPORT_FLAG_SUPPORTED)) mask |= 1u << p;
        }
        return mask;
    }
}

ComPtr<IDXGIAdapter1> Gpu::select_adapter(IDXGIFactory6* factory, ComPtr<ID3D12Device>& device, uint64_t requested) {
    ComPtr<IDXGIAdapter1> adapter;
    for (UINT index = 0; factory->EnumAdapterByGpuPreference(index, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IID_PPV_ARGS(&adapter)) == S_OK; ++index) {
        DXGI_ADAPTER_DESC1 description{};
        if (SUCCEEDED(adapter->GetDesc1(&description)) && !(description.Flags & DXGI_ADAPTER_FLAG_SOFTWARE)
            && (!requested || requested == adapterId(description.AdapterLuid))
            && SUCCEEDED(D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_12_0, IID_PPV_ARGS(&device)))) return adapter;
        adapter.Reset();
    }
    return {};
}

// Probe only the device selected for this session, before it owns a swap chain.
extern "C" void hal_gpu_features(uint64_t luid, const wchar_t* intel, UINT* vfg, UINT* xess, UINT* reflex, UINT* memc) {
    ComPtr<IDXGIFactory6> factory;
    ComPtr<ID3D12Device> device;
    if (!luid || FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory)))) return;
    auto adapter = Gpu::select_adapter(factory.Get(), device, luid);
    DXGI_ADAPTER_DESC1 desc{};
    if (!adapter || FAILED(adapter->GetDesc1(&desc))) return;
    if (desc.VendorId == 0x10de) {
        *vfg = vfg_device_available(desc.AdapterLuid);
        *reflex = ReflexSession::supported(device.Get());
    }
    *xess = xess_device_available(device.Get(), intel);
    D3D12_FEATURE_DATA_SHADER_MODEL sm{D3D_SHADER_MODEL_6_2};
    *memc = SUCCEEDED(device->CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, &sm, sizeof(sm)))
        && sm.HighestShaderModel >= D3D_SHADER_MODEL_6_2;
}

Gpu::Gpu(HWND target, uint64_t requested) : window(target) {
    check(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory)), "CreateDXGIFactory2");
    BOOL supported = FALSE;
    tearing = SUCCEEDED(factory->CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, &supported, sizeof(supported))) && supported;
    adapter = select_adapter(factory.Get(), device, requested);
    if (!device) throw GpuError{DXGI_ERROR_UNSUPPORTED, "No D3D12 hardware adapter"};
    D3D12_COMMAND_QUEUE_DESC queue_desc{};
    queue_desc.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
    check(device->CreateCommandQueue(&queue_desc, IID_PPV_ARGS(&queue)), "CreateCommandQueue");
    check(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)), "CreateFence");
    completion.reset(CreateEventW(nullptr, FALSE, FALSE, nullptr));
    if (!completion.handle) throw GpuError{HRESULT_FROM_WIN32(GetLastError()), "CreateEventW"};
    for (UINT i = 0; i < allocator_limit; ++i)
        check(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&allocators[i].handle)), "CreateCommandAllocator");
    check(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocators[0].handle.Get(), nullptr, IID_PPV_ARGS(&list)), "CreateCommandList");
    check(list->Close(), "Close initial command list");
    D3D12_DESCRIPTOR_HEAP_DESC view_desc{D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, hud_proxy + 2, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, 0};
    check(device->CreateDescriptorHeap(&view_desc, IID_PPV_ARGS(&view_heap)), "Create shader descriptor heap");
    view_stride = device->GetDescriptorHandleIncrementSize(view_desc.Type);
    // Back buffers, both NVOFA guides and the two XeSS composition targets.
    D3D12_DESCRIPTOR_HEAP_DESC rtv_desc{D3D12_DESCRIPTOR_HEAP_TYPE_RTV, UINT(back_buffers.size()) + 4, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, 0};
    check(device->CreateDescriptorHeap(&rtv_desc, IID_PPV_ARGS(&rtv_heap)), "Create RTV heap");
    rtv_stride = device->GetDescriptorHandleIncrementSize(rtv_desc.Type);
    D3D12_QUERY_HEAP_DESC timestamp_desc{D3D12_QUERY_HEAP_TYPE_TIMESTAMP, tint_offset / sizeof(uint64_t), 0};
    check(device->CreateQueryHeap(&timestamp_desc, IID_PPV_ARGS(&upload_timestamps)), "Create GPU timestamps");
    check(queue->GetTimestampFrequency(&timestamp_frequency), "Read GPU timestamp frequency");
    timestamp_readback = buffer(tint_offset + slot_count * 16, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
    void* timestamps = nullptr;
    check(timestamp_readback->Map(0, nullptr, &timestamps), "Map GPU timestamps");
    timestamp_data = static_cast<const uint64_t*>(timestamps);
    D3D12_FEATURE_DATA_D3D12_OPTIONS16 upload_support{};
    gpu_upload = SUCCEEDED(device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, &upload_support, sizeof(upload_support)))
        && upload_support.GPUUploadHeapSupported;
    pipelines();
    if (window) {
        RECT rect{};
        GetClientRect(window, &rect);
        make_swap(std::max(1L, rect.right), std::max(1L, rect.bottom));
    }
}

Gpu::~Gpu() {
    stop_scanout();
    try { drain(); } catch (...) {}
    nr.reset();
    flow.reset();
    reflex.shutdown(device.Get());
}

void Gpu::begin_source() {
    // A source frame already has a texture and may have submitted its NVOFA
    // search. Finish recording that frame even when the allocator ring is full.
    const auto first = std::min_element(allocators.begin(), allocators.begin() + allocator_limit,
        [](const Allocator& a, const Allocator& b) { return a.fence < b.fence; });
    if (first->fence > fence->GetCompletedValue() && allocator_limit == allocator_count) {
        ++source_waits;
        check(fence->SetEventOnCompletion(first->fence, completion.handle), "Wait for source allocator");
        if (WaitForSingleObject(completion.handle, 2500) != WAIT_OBJECT_0)
            throw GpuError{DXGI_ERROR_DEVICE_HUNG, "Source allocator timeout"};
    }
    begin();
}

void Gpu::begin() {
    auto completed = fence->GetCompletedValue();
    for (UINT i = 0; i < allocator_count; ++i) {
        auto& entry = allocators[i];
        if (i == allocator_limit) {
            // A command allocator adds no frame to the presentation queue.
            ++allocator_stalls;
            check(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&entry.handle)), "Grow command allocator pool");
            ++allocator_limit;
        }
        if (entry.fence > completed) continue;
        peak_allocators = std::max(peak_allocators, i + 1);
        check(entry.handle->Reset(), "Reset command allocator");
        check(list->Reset(entry.handle.Get(), nullptr), "Reset command list");
        active = &entry;
        ID3D12DescriptorHeap* heaps[]{view_heap.Get()};
        list->SetDescriptorHeaps(1, heaps);
        return;
    }
    ++allocator_stalls;
    throw GpuError{DXGI_ERROR_WAS_STILL_DRAWING, "GPU command ring is full"};
}

uint64_t Gpu::end(std::optional<uint64_t> display_after) {
    check(list->Close(), "Close command list");
    ID3D12CommandList* command_lists[]{list.Get()};
    if (display_after && display_queue && !proxy) {
        // The back buffer belongs to the display queue. Wait for this image's
        // producer, so a later frame's NR dispatch cannot hold up its flip.
        if (*display_after) check(display_queue->Wait(fence.Get(), *display_after), "Wait for display source");
        display_queue->ExecuteCommandLists(1, command_lists);
        check(display_queue->Signal(display_fence.Get(), ++display_serial), "Signal display consumer");
        // Future graph writes and allocator reuse must follow the blit. Only
        // the processing queue advances its timeline, in submission order.
        check(queue->Wait(display_fence.Get(), display_serial), "Protect displayed texture");
    } else {
        queue->ExecuteCommandLists(1, command_lists);
    }
    active->fence = ++submitted;
    check(queue->Signal(fence.Get(), submitted), "Signal graphics fence");
    active = nullptr;
    return submitted;
}

void Gpu::drain() {
    if (display_queue && swap && !proxy) {
        check(display_queue->Signal(display_fence.Get(), ++display_serial), "Drain queued flips");
        check(queue->Wait(display_fence.Get(), display_serial), "Order processing after display drain");
    }
    // XeSS submits work during Present, after the fence from end(). Retire
    // those reads too before changing providers or releasing tagged textures.
    if (swap && (display_queue || proxy))
        check(queue->Signal(fence.Get(), ++submitted), "Signal completed drain");
    if (submitted && fence->GetCompletedValue() < submitted) {
        check(fence->SetEventOnCompletion(submitted, completion.handle), "Wait for graphics fence");
        if (WaitForSingleObject(completion.handle, 2500) != WAIT_OBJECT_0)
            throw GpuError{DXGI_ERROR_DEVICE_HUNG, "Graphics queue timeout"};
    }
}

D3D12_CPU_DESCRIPTOR_HANDLE Gpu::cpu(UINT index) const {
    return {view_heap->GetCPUDescriptorHandleForHeapStart().ptr + SIZE_T(index) * view_stride};
}

D3D12_GPU_DESCRIPTOR_HANDLE Gpu::gpu(UINT index) const {
    return {view_heap->GetGPUDescriptorHandleForHeapStart().ptr + UINT64(index) * view_stride};
}

D3D12_CPU_DESCRIPTOR_HANDLE Gpu::rtv(UINT index) const {
    return {rtv_heap->GetCPUDescriptorHandleForHeapStart().ptr + SIZE_T(index) * rtv_stride};
}

ComPtr<ID3D12Resource> Gpu::buffer(UINT64 size, D3D12_HEAP_TYPE type, D3D12_RESOURCE_STATES state, D3D12_HEAP_FLAGS flags,
                                      D3D12_RESOURCE_FLAGS resource_flags) {
    D3D12_HEAP_PROPERTIES heap{type, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_MEMORY_POOL_UNKNOWN, 1, 1};
    D3D12_RESOURCE_DESC desc{D3D12_RESOURCE_DIMENSION_BUFFER, 0, size, 1, 1, 1, DXGI_FORMAT_UNKNOWN, {1, 0}, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, resource_flags};
    ComPtr<ID3D12Resource> result;
    check(device->CreateCommittedResource(&heap, flags, &desc, state, nullptr, IID_PPV_ARGS(&result)), "Create GPU buffer");
    return result;
}

Texture Gpu::texture(UINT w, UINT h, DXGI_FORMAT format, D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES state) {
    D3D12_HEAP_PROPERTIES heap{D3D12_HEAP_TYPE_DEFAULT, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_MEMORY_POOL_UNKNOWN, 1, 1};
    D3D12_RESOURCE_DESC desc{D3D12_RESOURCE_DIMENSION_TEXTURE2D, 0, w, h, 1, 1, format, {1, 0}, D3D12_TEXTURE_LAYOUT_UNKNOWN, flags};
    Texture result;
    check(device->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, nullptr, IID_PPV_ARGS(&result.resource)), "Create GPU texture");
    if (test_texture_bytes != UINT64_MAX)
        test_texture_bytes += device->GetResourceAllocationInfo(0, 1, &desc).SizeInBytes;
    result.state = state;
    return result;
}

void Gpu::srv(ID3D12Resource* resource, DXGI_FORMAT format, UINT index) {
    D3D12_SHADER_RESOURCE_VIEW_DESC desc{};
    desc.Format = format;
    desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
    desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    desc.Texture2D.MipLevels = 1;
    device->CreateShaderResourceView(resource, &desc, cpu(index));
}

void Gpu::uav(ID3D12Resource* resource, DXGI_FORMAT format, UINT index) {
    D3D12_UNORDERED_ACCESS_VIEW_DESC desc{};
    desc.Format = format;
    desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
    device->CreateUnorderedAccessView(resource, nullptr, &desc, cpu(index));
}

ComPtr<ID3D12RootSignature> Gpu::signature(const D3D12_ROOT_SIGNATURE_DESC& desc) {
    ComPtr<ID3DBlob> blob;
    check(D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &blob, nullptr), "Serialize root signature");
    ComPtr<ID3D12RootSignature> root;
    check(device->CreateRootSignature(0, blob->GetBufferPointer(), blob->GetBufferSize(), IID_PPV_ARGS(&root)), "Create root signature");
    return root;
}

ComPtr<ID3D12PipelineState> Gpu::compute(ID3D12RootSignature* root, D3D12_SHADER_BYTECODE code) {
    D3D12_COMPUTE_PIPELINE_STATE_DESC desc{};
    desc.pRootSignature = root;
    desc.CS = code;
    ComPtr<ID3D12PipelineState> pipeline;
    check(device->CreateComputePipelineState(&desc, IID_PPV_ARGS(&pipeline)), "Create compute pipeline");
    return pipeline;
}

void Gpu::pipelines() {
    D3D12_DESCRIPTOR_RANGE write{D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 0, 0, 0};
    D3D12_DESCRIPTOR_RANGE planes{D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 2, 2, 0, 0};
    D3D12_ROOT_PARAMETER parameters[7]{};
    parameters[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_SRV;
    parameters[0].Descriptor = {0, 0};
    parameters[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    parameters[1].DescriptorTable = {1, &write};
    parameters[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    parameters[2].Constants = {0, 0, 9};
    parameters[3].ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV;
    parameters[3].Descriptor = {1, 0};
    parameters[4].ParameterType = D3D12_ROOT_PARAMETER_TYPE_SRV;
    parameters[4].Descriptor = {1, 0};
    parameters[5].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    parameters[5].Constants = {1, 0, 5};
    parameters[6].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    parameters[6].DescriptorTable = {1, &planes};
    for (UINT p = 0; p < 2; ++p) {
        D3D12_SHADER_RESOURCE_VIEW_DESC desc{};
        desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
        desc.Texture2D.MipLevels = 1;
        desc.Format = p ? DXGI_FORMAT_R8G8_UINT : DXGI_FORMAT_R8_UINT;
        device->CreateShaderResourceView(nullptr, &desc, cpu(null_planes + p));
    }
    convert_root = signature({UINT(std::size(parameters)), parameters, 0, nullptr, D3D12_ROOT_SIGNATURE_FLAG_NONE});
    convert_pipeline = compute(convert_root.Get(), {kConvert, sizeof(kConvert)});

    D3D12_DESCRIPTOR_RANGE read{D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 0, 0, 0};
    D3D12_ROOT_PARAMETER source{};
    source.ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    source.DescriptorTable = {1, &read};
    source.ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
    const auto sampler = linear_clamp_sampler(D3D12_FLOAT32_MAX, D3D12_SHADER_VISIBILITY_PIXEL);
    D3D12_DESCRIPTOR_RANGE mask{D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 1, 0, 0};
    D3D12_ROOT_PARAMETER draw_params[3]{source, {}, source};
    draw_params[2].DescriptorTable = {1, &mask};
    draw_params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    draw_params[1].Constants = {0, 0, 2};
    draw_params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
    draw_root = signature({3, draw_params, 1, &sampler, D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT});
    draw_pipeline = blit_pipeline(color_format);
}

ComPtr<ID3D12PipelineState> Gpu::blit_pipeline(DXGI_FORMAT format, D3D12_SHADER_BYTECODE shader) {
    D3D12_GRAPHICS_PIPELINE_STATE_DESC desc{};
    desc.pRootSignature = draw_root.Get();
    desc.VS = {kVertex, sizeof(kVertex)};
    desc.PS = shader.pShaderBytecode ? shader : D3D12_SHADER_BYTECODE{kPixel, sizeof(kPixel)};
    auto& target = desc.BlendState.RenderTarget[0];
    target.SrcBlend = target.SrcBlendAlpha = D3D12_BLEND_ONE;
    target.DestBlend = target.DestBlendAlpha = D3D12_BLEND_ZERO;
    target.BlendOp = target.BlendOpAlpha = D3D12_BLEND_OP_ADD;
    target.LogicOp = D3D12_LOGIC_OP_NOOP;
    target.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;
    desc.SampleMask = UINT_MAX;
    desc.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
    desc.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
    desc.RasterizerState.DepthClipEnable = TRUE;
    desc.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
    desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    desc.NumRenderTargets = 1;
    desc.RTVFormats[0] = format;
    desc.SampleDesc.Count = 1;
    ComPtr<ID3D12PipelineState> pipeline;
    check(device->CreateGraphicsPipelineState(&desc, IID_PPV_ARGS(&pipeline)), "Create video blit pipeline");
    return pipeline;
}

void Gpu::format(UINT w, UINT h, UINT signal) {
    if (width == w && height == h && transfer == signal) return;
    drain();
    nr.reset();
    flow.reset();
    if (signal) {
        if (!hdr_to_sdr_pipeline) hdr_to_sdr_pipeline = blit_pipeline(color_format, {kHdrToSdr, sizeof(kHdrToSdr)});
        if (!scene_to_hdr_pipeline) scene_to_hdr_pipeline = blit_pipeline(hdr_format, {kSceneToHdr, sizeof(kSceneToHdr)});
    }
    transfer = signal;
    last_balance_mode = 0;
    reclaim_hud();
    width = w;
    height = h;
    for (auto& slot : slots) slot = {};
    slot_limit = base_slots;
    next_growth = last_pressure = 0;
}

bool Gpu::expand_slots() {
    const auto now = GetTickCount64();
    const auto previous = std::exchange(last_pressure, now);
    if (!previous || now - previous > 1000 || now < next_growth || slot_limit == slot_count) return false;
    next_growth = now + 1000;
    ComPtr<IDXGIAdapter3> budget;
    DXGI_QUERY_VIDEO_MEMORY_INFO info{};
    if (FAILED(adapter.As(&budget)) || FAILED(budget->QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &info))) return false;
    available_bytes = info.Budget - std::min(info.Budget, info.CurrentUsage);
    // Room for a full source, upload, working color, enhancement and motion,
    // plus a reserve for model allocations outside this pool.
    const bool split_hud = hud_evidence.resource || rail_map.resource || (proxy && hud_proxy_mask);
    const auto worst_case = uint64_t(width) * height * (split_hud ? 42 : 32);
    if (available_bytes <= worst_case + info.Budget / 8) return false;
    ++slot_limit;
    return true;
}

UINT Gpu::reserve() {
    const auto available = fence->GetCompletedValue();
    if (hud_retire_after && available >= hud_retire_after) reclaim_hud();
    for (UINT index = 0; index < slot_count; ++index) {
        if (index == slot_limit) {
            ++slot_stalls;
            if (!expand_slots()) break;
        }
        auto& slot = slots[index];
        if (slot.reserved || slot.fence > available) continue;
        if (!slot.color.resource) {
            const auto working = transfer ? DXGI_FORMAT_R16G16B16A16_FLOAT : color_format;
            slot.color = texture(width, height, working, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            srv(slot.color.resource.Get(), working, index * 2);
            uav(slot.color.resource.Get(), working, index * 2 + 1);
        }
        peak_slots = std::max(peak_slots, index + 1);
        slot.reserved = true;
        slot.processed_source = slot.has_nr = slot.has_vectors = false;
        slot.has_hud = slot.has_base = slot.stabilize = false;
        return index;
    }
    if (slot_limit == slot_count) ++slot_stalls;
    throw GpuError{DXGI_ERROR_WAS_STILL_DRAWING, "Video textures are in use"};
}

void Gpu::release(UINT slot) {
    slots[slot].reserved = false;
}

void Gpu::transition(Texture& texture, D3D12_RESOURCE_STATES state) {
    if (texture.state == state) return;
    D3D12_RESOURCE_BARRIER barrier{};
    barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    barrier.Transition = {texture.resource.Get(), D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, texture.state, state};
    list->ResourceBarrier(1, &barrier);
    texture.state = state;
}

void Gpu::uav_barrier(ID3D12Resource* resource) {
    D3D12_RESOURCE_BARRIER barrier{};
    barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    barrier.UAV.pResource = resource;
    list->ResourceBarrier(1, &barrier);
}

void Gpu::prepare_balance(bool dovi, bool smart) {
    if (!balance_stats.resource) {
        // See smart_balance.hlsli: tile statistics, temporal state, two sample grids and fine edges.
        balance_stats.resource = buffer((320 + 2 * 128 * 64 + 64 * 32) * 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON,
                                        D3D12_HEAP_FLAG_NONE, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    }
    if (smart) {
        if (!smart_analysis) smart_analysis = compute(convert_root.Get(), {kAnalyzeSmart, sizeof(kAnalyzeSmart)});
        if (!smart_finish) smart_finish = compute(convert_root.Get(), {kFinishSmart, sizeof(kFinishSmart)});
    } else if (!balance_finish) balance_finish = compute(convert_root.Get(), {kFinishBalance, sizeof(kFinishBalance)});
    if (!balance_sample[dovi]) {
        const D3D12_SHADER_BYTECODE sample = dovi ? D3D12_SHADER_BYTECODE{kSampleDoviBalance, sizeof(kSampleDoviBalance)}
                                                 : D3D12_SHADER_BYTECODE{kSampleBalance, sizeof(kSampleBalance)};
        balance_sample[dovi] = compute(convert_root.Get(), sample);
    }
    if (!balance_convert[dovi]) {
        const D3D12_SHADER_BYTECODE convert = dovi ? D3D12_SHADER_BYTECODE{kConvertDoviBalanced, sizeof(kConvertDoviBalanced)}
                                                  : D3D12_SHADER_BYTECODE{kConvertBalanced, sizeof(kConvertBalanced)};
        balance_convert[dovi] = compute(convert_root.Get(), convert);
    }
}

void Gpu::upload(UINT index, const uint8_t* data, UINT size, UINT pixel_format, UINT full, UINT matrix, UINT primaries, UINT chroma_location,
                 const DoviMapping* dovi, bool stage, UINT balance_mode, float adaptation, float strength, bool locked,
                 const DecodedPlanes* planes, PreparedPresent* preview, bool trace_preview) {
    if (planes) {
        if (!planes->texture || !planes->fence || (pixel_format != 0 && pixel_format != 6) || size != 0)
            throw GpuError{E_INVALIDARG, "Invalid decoded planes"};
        const auto desc = planes->texture->GetDesc();
        if (desc.Width < width || desc.Height < height || desc.Format != (pixel_format == 6 ? DXGI_FORMAT_P010 : DXGI_FORMAT_NV12))
            throw GpuError{E_INVALIDARG, "Mismatched decoder texture"};
        // FFmpeg returns an individual simultaneous-access texture in COMMON.
        // After the video queue signals, D3D12 promotes these read-only views
        // and decays them at the end of the command batch.
        check(queue->Wait(planes->fence, planes->ready), "Wait for D3D12 video decode");
        for (UINT p = 0; p < 2; ++p) {
            D3D12_SHADER_RESOURCE_VIEW_DESC srv{};
            srv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            srv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            srv.Texture2D.MipLevels = 1;
            srv.Texture2D.PlaneSlice = p;
            srv.Format = pixel_format == 6 ? (p ? DXGI_FORMAT_R16G16_UINT : DXGI_FORMAT_R16_UINT)
                                          : (p ? DXGI_FORMAT_R8G8_UINT : DXGI_FORMAT_R8_UINT);
            device->CreateShaderResourceView(planes->texture, &srv, cpu(plane_view + 2 * index + p));
        }
    }
    if (dovi && (pixel_format != 6 || transfer != 1 || (!planes && size != width * height * 3)))
        throw GpuError{E_INVALIDARG, "Invalid Dolby Vision base layer"};
    const bool smart = balance_mode == 5;
    const bool frozen = balance_mode == 5 && locked && last_balance_mode == balance_mode;
    if (balance_mode) prepare_balance(dovi != nullptr, smart);
    else if (dovi && !dovi_pipeline)
        dovi_pipeline = compute(convert_root.Get(), {kConvertDovi, sizeof(kConvertDovi)});
    // With native planes t0 contains only optional Dolby mapping constants.
    const UINT64 bytes = UINT64(size) + (dovi ? sizeof(DoviMapping) : planes ? 4 : 0);
    const auto start = std::chrono::steady_clock::now();
    auto& slot = slots[index];
    const bool direct = planes || (gpu_upload && !stage);
    if (!planes && !gpu_upload) note(UploadHeap);
    // reserve() has already checked the fence for this slot. Migrate only
    // the next reusable buffer, without draining the queue on a mode change.
    if (!slot.upload || slot.upload_capacity < bytes || direct != slot.direct_upload) {
        const UINT64 capacity = (bytes + 3) & ~UINT64(3);
        auto upload = buffer(capacity, (direct && gpu_upload) ? D3D12_HEAP_TYPE_GPU_UPLOAD : D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        Texture local_input;
        if (!direct) {
            local_input.resource = buffer(capacity, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
        }
        D3D12_RANGE read{0, 0};
        uint8_t* mapped = nullptr;
        check(upload->Map(0, &read, reinterpret_cast<void**>(&mapped)), "Map video upload buffer");
        slot.upload = std::move(upload);
        slot.local_input = std::move(local_input);
        slot.mapped = mapped;
        slot.upload_capacity = capacity;
        slot.direct_upload = direct;
    }
    begin();
    const auto copy_start = std::chrono::steady_clock::now();
    if (size) memcpy(slot.mapped, data, size);
    if (dovi) memcpy(slot.mapped + size, dovi, sizeof(DoviMapping));
    // -1 denotes a staged upload, -2 a decoded texture with no CPU planes.
    slot.direct_write_ms = planes ? -2.0 : direct ? std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - copy_start).count() : -1.0;
    list->EndQuery(upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, index * 2);
    if (slot.local_input.resource) {
        transition(slot.local_input, D3D12_RESOURCE_STATE_COPY_DEST);
        list->CopyBufferRegion(slot.local_input.resource.Get(), 0, slot.upload.Get(), 0, bytes);
        transition(slot.local_input, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    }
    transition(slot.color, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    list->SetComputeRootSignature(convert_root.Get());
    const auto input = slot.local_input.resource ? slot.local_input.resource.Get() : slot.upload.Get();
    list->SetComputeRootShaderResourceView(0, input->GetGPUVirtualAddress());
    list->SetComputeRootDescriptorTable(1, gpu(index * 2 + 1));
    list->SetComputeRootDescriptorTable(6, gpu(planes ? plane_view + 2 * index : null_planes));
    const UINT format[]{width, height, pixel_format, full, transfer, matrix, primaries, chroma_location, planes ? 1u : 0u};
    list->SetComputeRoot32BitConstants(2, UINT(std::size(format)), format, 0);
    if (balance_mode) {
        list->EndQuery(upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, balance_queries + index * 2);
        // The last displayed gains are shared, but registration and tint
        // confirmation require consecutive Adaptive frames.
        const struct { UINT mode; float adaptation; UINT parity; float strength; UINT track_previous; } options{
            balance_mode, last_balance_mode ? adaptation : 1.0f, balance_parity,
            smart ? strength : last_adaptive_strength, smart && last_balance_mode == balance_mode && adaptation < 1.0f};
        const auto address = balance_stats.resource->GetGPUVirtualAddress();
        transition(balance_stats, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        list->SetComputeRootUnorderedAccessView(3, address);
        list->SetComputeRoot32BitConstants(5, sizeof(options) / sizeof(UINT), &options, 0);
        if (!frozen) {
            list->SetPipelineState(balance_sample[dovi != nullptr].Get());
            list->Dispatch(smart ? 16 : 8, smart ? 8 : 4, 1);
            uav_barrier(balance_stats.resource.Get());
            if (smart) {
                list->SetPipelineState(smart_analysis.Get());
                list->Dispatch(8, 4, 1);
                uav_barrier(balance_stats.resource.Get());
            }
            list->SetPipelineState(smart ? smart_finish.Get() : balance_finish.Get());
            list->Dispatch(1, 1, 1);
        }
        if (balance_mode == 5) {
            // Read this single float4 along with the completed timestamp slot.
            transition(balance_stats, D3D12_RESOURCE_STATE_COPY_SOURCE);
            list->CopyBufferRegion(timestamp_readback.Get(), tint_offset + index * 16, balance_stats.resource.Get(), 68 * 16, 16);
        }
        transition(balance_stats, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        list->EndQuery(upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, balance_queries + index * 2 + 1);
        list->SetComputeRootShaderResourceView(4, address);
        list->SetPipelineState(balance_convert[dovi != nullptr].Get());
    } else {
        list->SetPipelineState(dovi ? dovi_pipeline.Get() : convert_pipeline.Get());
    }
    list->Dispatch((width + 15) / 16, (height + 7) / 8, 1);
    transition(slot.color, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    list->EndQuery(upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, index * 2 + 1);
    list->ResolveQueryData(upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, index * 2, 2,
                           timestamp_readback.Get(), index * 2 * sizeof(uint64_t));
    slot.measured_balance = balance_mode != 0;
    slot.measured_smart = balance_mode == 5;
    if (slot.measured_balance) {
        const UINT first = balance_queries + index * 2;
        list->ResolveQueryData(upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, first, 2,
                               timestamp_readback.Get(), first * sizeof(uint64_t));
    }
    // Only an independent, plain SDR frame can use the display queue from
    // start to finish. Never queue behind a previous producer to get this
    // fast path. A busy swap chain still receives an immediate upload.
    slot.upload_on_display = false;
    if (preview && !planes && !balance_mode && !transfer && !hdr_output && !recording &&
        !proxy && !memc_active && !buffered_present && !show_vectors && !(video && video->active()) &&
        present_sync == PresentSync::Vsync && swap && display_queue && preview_frequency &&
        fence->GetCompletedValue() >= submitted && begin_present()) {
        const UINT back = draw(index, index);
        stamp_preview(back, trace_preview);
        // The conversion and draw share one command list. end(0) keeps the
        // display-to-processing fence for allocator, back buffer and slot reuse.
        slot.fence = slot.upload_fence = back_fences[back] = end(0);
        slot.upload_on_display = true;
        *preview = {slot.fence, back};
    } else {
        slot.fence = slot.upload_fence = end();
    }
    if (smart && !frozen) balance_parity ^= 1;
    if (smart) last_adaptive_strength = strength;
    last_balance_mode = balance_mode;
    slot.upload_cpu_ms = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - start).count();
}

UINT Gpu::upload_times(UploadTiming* times, bool calibrate) {
    UINT count = 0;
    const auto completed = fence->GetCompletedValue();
    if (calibrate && !cpu_clock_frequency.QuadPart) QueryPerformanceFrequency(&cpu_clock_frequency);
    if (calibrate && cpu_clock_frequency.QuadPart > 0) {
        LARGE_INTEGER now{};
        QueryPerformanceCounter(&now);
        const auto at = uint64_t(now.QuadPart);
        if (!clock_observed_qpc || at - clock_observed_qpc > uint64_t(cpu_clock_frequency.QuadPart) / 2) {
            clock_observed_qpc = at;
            if (FAILED(queue->GetClockCalibration(&gpu_clock_anchor, &cpu_clock_anchor))) cpu_clock_anchor = 0;
        }
    }
    for (UINT index = 0; index < slots.size(); ++index) {
        auto& slot = slots[index];
        if (!slot.upload_fence || slot.upload_fence > completed) continue;
        const auto end = timestamp_data[index * 2 + 1];
        const auto gpu_ticks = end - timestamp_data[index * 2];
        const auto frequency = slot.upload_on_display ? preview_frequency : timestamp_frequency;
        const bool timed = calibrate && (slot.upload_on_display ? calibrate_preview() : cpu_clock_anchor != 0);
        const auto cpu = slot.upload_on_display ? preview_cpu : cpu_clock_anchor;
        const auto gpu = slot.upload_on_display ? preview_gpu : gpu_clock_anchor;
        const double end_qpc = timed ? double(cpu) + (double(end) - double(gpu)) *
            double(cpu_clock_frequency.QuadPart) / double(frequency) : 0.0;
        const auto* balance = timestamp_data + balance_queries + index * 2;
        const double ms_per_tick = 1000.0 / double(frequency);
        times[count++] = {slot.upload_sequence, end_qpc > 0 ? uint64_t(end_qpc) : 0,
                          slot.upload_cpu_ms + double(gpu_ticks) * ms_per_tick, slot.direct_write_ms, slot.upload_cpu_ms,
                          slot.measured_balance ? double(balance[1] - balance[0]) * ms_per_tick : -1.0};
        if (slot.measured_smart) {
            memcpy(times[count - 1].tint, reinterpret_cast<const uint8_t*>(timestamp_data) + tint_offset + index * 16, 16);
        }
        slot.upload_fence = 0;
    }
    return count;
}

void Gpu::make_swap(UINT w, UINT h) {
    stop_scanout();
    buffered_present = false;
    occluded = false;
    DXGI_SWAP_CHAIN_DESC1 desc{};
    desc.Width = w;
    desc.Height = h;
    desc.Format = hdr_output ? hdr_format : color_format;
    desc.SampleDesc.Count = 1;
    desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.BufferCount = UINT(back_buffers.size());
    desc.Scaling = DXGI_SCALING_STRETCH;
    desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
    desc.Flags = swap_flags | (tearing ? DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING : 0);
    ComPtr<IDXGISwapChain1> native;
    if (!display_queue) {
        D3D12_COMMAND_QUEUE_DESC display{};
        display.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
        if (SUCCEEDED(device->CreateCommandQueue(&display, IID_PPV_ARGS(&display_queue))) &&
            FAILED(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&display_fence))))
            display_queue.Reset();
        // Keep upload timestamps in their queue's clock domain. If a
        // dedicated queue has no timestamp support, use separate submission.
        preview_frequency = timestamp_frequency;
        if (display_queue && FAILED(display_queue->GetTimestampFrequency(&preview_frequency)))
            preview_frequency = 0;
    }
    if (!display_queue) note(SharedQueue);
    check(factory->CreateSwapChainForHwnd(display_queue ? display_queue.Get() : queue.Get(), window, &desc, nullptr, nullptr, &native), "Create flip swap chain");
    check(native.As(&swap), "Get IDXGISwapChain4");
    factory->MakeWindowAssociation(window, DXGI_MWA_NO_ALT_ENTER);
    check(swap->SetMaximumFrameLatency(1), "Set maximum frame latency");
    latency.reset(swap->GetFrameLatencyWaitableObject());
    client_width = view_width = w;
    client_height = view_height = h;
    bind_swap();
    if (hdr_output && display_hdr()) set_color_space(true);
    start_scanout();
}

void Gpu::bind_swap() {
    for (UINT index = 0; index < back_buffers.size(); ++index) {
        check(swap->GetBuffer(index, IID_PPV_ARGS(&back_buffers[index])), "Get swap buffer");
        device->CreateRenderTargetView(back_buffers[index].Get(), nullptr, rtv(index));
    }
    back_fences.fill(0);
    preview_ids.fill(0);
    preview_cpu = 0;
    present_blocker = nullptr;
    if (!buffered_present) drain_present_credits();
    can_present = !latency.handle || !buffered_present;
}

void Gpu::resize(UINT w, UINT h) {
    if (w == 0 || h == 0) return;
    client_width = w;
    client_height = h;
    if (proxy || (w == view_width && h == view_height)) return;
    resize_swap(w, h, hdr_output ? hdr_format : color_format);
    if (hdr_output && display_hdr()) set_color_space(true);
}

void Gpu::resize_swap(UINT w, UINT h, DXGI_FORMAT format) {
    drain();
    DXGI_SWAP_CHAIN_DESC1 desc{};
    check(swap->GetDesc1(&desc), "Read swap chain description");
    stop_scanout();
    for (auto& back : back_buffers) back.Reset();
    const auto result = swap->ResizeBuffers(desc.BufferCount, w, h, format, desc.Flags);
    if (SUCCEEDED(result)) {
        view_width = w;
        view_height = h;
    }
    bind_swap();
    start_scanout();
    if (scanout_monitor) scanout_monitor->reset();
    check(result, "Resize swap chain");
}

void Gpu::set_color_space(bool hdr) {
    const auto space = hdr ? DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 : DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
    if (hdr) {
        UINT support = 0;
        check(swap->CheckColorSpaceSupport(space, &support), "Check HDR10 presentation");
        if (!(support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT))
            throw GpuError{DXGI_ERROR_UNSUPPORTED, "HDR10 presentation is unavailable"};
    }
    check(swap->SetColorSpace1(space), "Set swap chain color space");
}

void Gpu::set_hdr(bool hdr) {
    if (hdr_output == hdr) return;
    if (hdr && !hdr_pipeline) {
        auto pipeline = blit_pipeline(hdr_format);
        sdr_in_hdr_pipeline = blit_pipeline(hdr_format, {kSdrInHdr, sizeof(kSdrInHdr)});
        hdr_pipeline = std::move(pipeline);
    }
    resize_swap(view_width, view_height, hdr ? hdr_format : color_format);
    try {
        set_color_space(hdr);
    } catch (...) {
        resize_swap(view_width, view_height, hdr_output ? hdr_format : color_format);
        set_color_space(hdr_output);
        throw;
    }
    hdr_output = hdr;
}

bool Gpu::display_hdr() {
    if (!window) return false;
    if (!display_factory || !display_factory->IsCurrent()) {
        display_factory.Reset();
        display_output.Reset();
        display_monitor = nullptr;
        if (FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&display_factory)))) return false;
    }
    const auto monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
    if (monitor != display_monitor) {
        display_monitor = monitor;
        display_output.Reset();
        ComPtr<IDXGIAdapter1> adapter;
        for (UINT i = 0; !display_output && display_factory->EnumAdapters1(i, &adapter) == S_OK; ++i) {
            ComPtr<IDXGIOutput> output;
            for (UINT j = 0; adapter->EnumOutputs(j, &output) == S_OK; ++j) {
                DXGI_OUTPUT_DESC current{};
                if (SUCCEEDED(output->GetDesc(&current)) && current.Monitor == monitor) {
                    output.As(&display_output);
                    break;
                }
                output.Reset();
            }
            adapter.Reset();
        }
    }
    DXGI_OUTPUT_DESC1 desc{};
    if (!display_output || FAILED(display_output->GetDesc1(&desc)) ||
        desc.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) return false;
    display_peak = desc.MaxLuminance >= 100 && desc.MaxLuminance <= 10000 ? UINT(desc.MaxLuminance + .5f) : 0;
    return true;
}

std::pair<UINT, UINT> Gpu::fitted_video_size(UINT w, UINT h) const {
    const auto scale = std::min(double(w) / width, double(h) / height);
    return {std::max(1u, UINT(std::round(width * scale))), std::max(1u, UINT(std::round(height * scale)))};
}

std::pair<UINT, UINT> Gpu::proxy_size() const {
    const auto effects = video ? video->effects_for_sizing() : 0;
    if (!(effects & (video_vsr | video_spatial))) return {width, height};
    if (recording) return recording->target(*this);

    // DXGI scales the same back buffers to the preview HWND in both window modes.
    // Size the enhancement and interpolation resources to the display so a fullscreen
    // toggle does not force XeSS to drain and reallocate them.
    MONITORINFO info{};
    info.cbSize = sizeof(info);
    const auto monitor = MonitorFromWindow(GetAncestor(window, GA_ROOT), MONITOR_DEFAULTTONEAREST);
    if (!GetMonitorInfoW(monitor, &info)) return {width, height};
    const auto w = UINT(info.rcMonitor.right - info.rcMonitor.left);
    const auto h = UINT(info.rcMonitor.bottom - info.rcMonitor.top);
    const auto fit = fitted_video_size(w, h);
    if (effects & video_vsr) return {std::max(width, fit.first), std::max(height, fit.second)};
    return fit;
}

void Gpu::drain_present_credits() {
    if (!latency.handle || proxy) return;
    for (unsigned i = 0; i < 4096 && WaitForSingleObject(latency.handle, 0) == WAIT_OBJECT_0; ++i) {
        ++excess_present_credits;
    }
}

void Gpu::configure_present(PresentSync sync) {
    if (sync == PresentSync::Vrr && !tearing) sync = PresentSync::Vsync;
    // Keep two ordered flips available to MEMC. A 4K cross-adapter copy
    // can otherwise block the next pre-blit for a whole output interval.
    const bool buffered = memc_active && sync == PresentSync::Vsync;
    if (sync == present_sync && buffered == buffered_present) return;
    if (latency.handle && buffered != buffered_present) {
        check(swap->SetMaximumFrameLatency(buffered ? 2 : 1), "Set display queue depth");
        if (!buffered) drain_present_credits();
        can_present = !buffered;
    }
    buffered_present = buffered;
    const bool sampling_changed = sync != present_sync;
    present_sync = sync;
    if (sampling_changed) {
        // Keep the clock sampler alive on VRR. Flip IDs cannot establish
        // display receipts with ALLOW_TEARING, but the raw clock can be valid.
        if (scanout_monitor) scanout_monitor->reset();
        else start_scanout();
    }
}

bool Gpu::ready_to_present(uint64_t fence_value) {
    if (fence_value <= fence->GetCompletedValue()) return true;
    if (!back_ready.handle) back_ready.reset(CreateEventW(nullptr, FALSE, FALSE, nullptr));
    if (back_ready.handle && back_ready_fence != fence_value &&
        SUCCEEDED(fence->SetEventOnCompletion(fence_value, back_ready.handle))) {
        back_ready_fence = fence_value;
    }
    if (back_ready_fence == fence_value) present_blocker = back_ready.handle;
    return false;
}

bool Gpu::present_queue_empty() const {
    if (!swap || proxy || occluded) return false;
    UINT submitted{};
    DXGI_FRAME_STATISTICS shown{};
    return swap->GetLastPresentCount(&submitted) == S_OK && submitted &&
        swap->GetFrameStatistics(&shown) == S_OK && shown.SyncQPCTime.QuadPart > 0 && shown.PresentCount == submitted;
}

bool Gpu::begin_present() {
    present_blocker = nullptr;
    if (!ready_to_present(back_fences[swap->GetCurrentBackBufferIndex()])) return false;
    if (latency.handle && !can_present) {
        can_present = WaitForSingleObject(latency.handle, 0) == WAIT_OBJECT_0;
        if (!can_present) {
            const auto now = GetTickCount64();
            if (now >= capacity_probe_at) {
                capacity_probe_at = now + 16;
                // A mode transition can lose the waitable notification. Recover
                // one permit only after DXGI confirms the latest flip retired.
                can_present = present_queue_empty();
            }
            if (!can_present) present_blocker = latency.handle;
        }
    }
    // Swap-chain creation, resize and a period of unpaced output can leave
    // several signalled credits. Only the MEMC queue needs a second credit.
    if (can_present && !buffered_present) drain_present_credits();
    return can_present;
}

PreparedPresent Gpu::draw_for_present(UINT slot, UINT guide, bool trace_preview) {
    const bool overlay = show_vectors && slots[guide].has_vectors;
    const bool effects = !transfer && video && video->active();
    // Video effects reuse shared scratch resources. A plain blit only samples
    // the selected frame, plus its guide texture when the overlay is visible.
    const auto ready = effects ? submitted : std::max(slots[slot].fence, overlay ? slots[guide].fence : uint64_t{});
    begin();
    const auto index = draw(slot, guide);
    stamp_preview(index, trace_preview);
    const auto prepared = end(ready);
    back_fences[index] = slots[slot].fence = prepared;
    if (overlay) slots[guide].fence = prepared;
    return {prepared, index};
}

void Gpu::stamp_preview(UINT index, bool trace_preview) {
    preview_ids[index] = 0;
    if (trace_preview) {
        const UINT query = preview_queries + index;
        list->EndQuery(upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, query);
        list->ResolveQueryData(upload_timestamps.Get(), D3D12_QUERY_TYPE_TIMESTAMP, query, 1,
                               timestamp_readback.Get(), query * sizeof(uint64_t));
    }
}

ID3D12PipelineState* Gpu::native_pipeline(UINT slot, bool hdr, UINT peak) {
    if (!hdr) return hdr_to_sdr_pipeline.Get();
    if (slots[slot].scene_light && peak && slots[slot].source_peak > peak) return scene_to_hdr_pipeline.Get();
    return hdr_pipeline.Get();
}

UINT Gpu::draw(UINT slot, UINT guide, OverlayLayers* layers) {
    VideoImage image{image_view(slot), 0};
    if (!transfer && video && video->active()) {
        const auto w = proxy ? view_width : client_width;
        const auto h = proxy ? view_height : client_height;
        const auto path = !proxy && display_queue ? VideoPath::DisplayQueue : VideoPath::Playback;
        const auto fit=recording ? recording->target(*this) : fitted_video_size(w,h);
        image = video->record(slot, fit, hdr_output, path);
    }
    video_effects = image.effects;
    const UINT index = swap->GetCurrentBackBufferIndex();
    Texture buffer_texture{back_buffers[index], D3D12_RESOURCE_STATE_PRESENT};
    transition(buffer_texture, D3D12_RESOURCE_STATE_RENDER_TARGET);
    transition(this->image(slot), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    if (recording && !proxy) {
        const UINT peak=transfer || (image.effects & video_hdr) ? (slots[slot].source_peak ? slots[slot].source_peak : 1000) : 0;
        recording->submit(list.Get(),gpu(image.descriptor),peak,fence.Get(),submitted+1);
    }
    auto destination = rtv(index);
    const float scale = std::min(float(view_width) / width, float(view_height) / height);
    const float w = width * scale, h = height * scale;
    D3D12_VIEWPORT viewport{(view_width - w) / 2, (view_height - h) / 2, w, h, 0, 1};
    if (image.effects & video_spatial) {
        const auto [fit_w, fit_h] = fitted_video_size(view_width, view_height);
        viewport = {float((view_width - fit_w) / 2), float((view_height - fit_h) / 2), float(fit_w), float(fit_h), 0, 1};
    }
    // The opaque video triangle covers the viewport. Only letterbox or pillarbox
    // bars need a background when the viewport is smaller than the back buffer.
    if (viewport.Width < float(view_width) || viewport.Height < float(view_height)) {
        const float black[]{0, 0, 0, 1};
        list->ClearRenderTargetView(destination, black, 0, nullptr);
    }
    D3D12_RECT bounds{0, 0, LONG(view_width), LONG(view_height)};
    const auto pipeline = transfer ? native_pipeline(slot, hdr_output, display_peak) : hdr_output
        ? ((image.effects & video_hdr) ? hdr_pipeline.Get() : sdr_in_hdr_pipeline.Get()) : draw_pipeline.Get();
    blit(image.descriptor, destination, viewport, bounds, pipeline, slots[slot].source_peak, display_peak);
    if (layers) {
        transition(buffer_texture, D3D12_RESOURCE_STATE_COPY_SOURCE);
        transition(layers->hudless, D3D12_RESOURCE_STATE_COPY_DEST);
        list->CopyResource(layers->hudless.resource.Get(), buffer_texture.resource.Get());
        transition(layers->hudless, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        transition(buffer_texture, D3D12_RESOURCE_STATE_RENDER_TARGET);
        transition(layers->ui, D3D12_RESOURCE_STATE_RENDER_TARGET);
        const float transparent[4]{};
        list->ClearRenderTargetView(layers->ui_target, transparent, 0, nullptr);
        if (slots[slot].has_hud) {
            // Separate the final colour, including scaling and SDR/HDR mapping,
            // so the two XeSS layers reconstruct exactly what the user sees.
            const UINT mask = hud_view + 4 * slot;
            transition(layers->hudless, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
            transition(layers->background, D3D12_RESOURCE_STATE_RENDER_TARGET);
            const float black[]{0, 0, 0, 1};
            list->ClearRenderTargetView(layers->background_target, black, 0, nullptr);
            blit(hud_proxy, layers->background_target, viewport, bounds, layers->background_ps.Get(), 0, 0, mask);
            blit(hud_proxy, layers->ui_target, viewport, bounds, layers->foreground_ps.Get(), 0, 0, mask);
            transition(layers->background, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        }
    }
    if (!proxy || !recording) draw_overlay(guide, hdr_output, destination, viewport, bounds, layers ? layers->ui_target : D3D12_CPU_DESCRIPTOR_HANDLE{});
    if (layers) transition(layers->ui, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transition(buffer_texture, D3D12_RESOURCE_STATE_PRESENT);
    return index;
}

void Gpu::draw_overlay(UINT guide, bool hdr, D3D12_CPU_DESCRIPTOR_HANDLE target, D3D12_VIEWPORT viewport,
                       D3D12_RECT bounds, D3D12_CPU_DESCRIPTOR_HANDLE ui_target) {
    if (!show_vectors || !slots[guide].has_vectors) return;
    auto* pipeline = hdr ? overlay_hdr.Get() : overlay_sdr.Get();
    blit(vector_view + guide, target, viewport, bounds, pipeline, hdr ? 1 : 0);
    if (ui_target.ptr) blit(vector_view + guide, ui_target, viewport, bounds, pipeline, hdr ? 1 : 0);
    ++flow_usage.overlay_draws;
}

void Gpu::blit(UINT descriptor, D3D12_CPU_DESCRIPTOR_HANDLE target, D3D12_VIEWPORT viewport,
               D3D12_RECT bounds, ID3D12PipelineState* pipeline, UINT source_peak, UINT target_peak, UINT mask) {
    list->OMSetRenderTargets(1, &target, FALSE, nullptr);
    list->RSSetViewports(1, &viewport);
    list->RSSetScissorRects(1, &bounds);
    list->SetGraphicsRootSignature(draw_root.Get());
    list->SetPipelineState(pipeline);
    list->SetGraphicsRootDescriptorTable(0, gpu(descriptor));
    if (mask != UINT_MAX) list->SetGraphicsRootDescriptorTable(2, gpu(mask));
    const UINT light[]{source_peak, target_peak};
    list->SetGraphicsRoot32BitConstants(1, 2, light, 0);
    list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    list->DrawInstanced(3, 1, 0, 0);
}

Presentation Gpu::present(uint64_t reflex_frame, UINT sync_interval) {
    can_present = !latency.handle;
    capacity_probe_at = GetTickCount64() + 16;
    Presentation record{};
    record.sync = present_sync;
    if (reflex_frame) {
        reflex.mark(device.Get(), reflex_frame, ReflexMarker::SubmitEnd);
        reflex.mark(device.Get(), reflex_frame, ReflexMarker::PresentStart);
    }
    LARGE_INTEGER submit{};
    QueryPerformanceCounter(&submit);
    record.submit_qpc = submit.QuadPart;
    record.interval = present_sync == PresentSync::Vsync ? sync_interval : 0;
    record.flags = present_sync == PresentSync::Vrr ? DXGI_PRESENT_ALLOW_TEARING : 0;
    const auto result = swap->Present(record.interval, record.flags);
    LARGE_INTEGER returned{};
    QueryPerformanceCounter(&returned);
    record.present_ticks = uint64_t(returned.QuadPart - submit.QuadPart);
    if (reflex_frame) reflex.end_present(device.Get(), reflex_frame, result == S_OK);
    check(result, "Present");
    const bool now_occluded = result == DXGI_STATUS_OCCLUDED;
    if (now_occluded != occluded && scanout_monitor) scanout_monitor->reset();
    occluded = now_occluded;
    record.queued = result == S_OK ? 1 : 0;
    record.video_effects = video_effects;
    if (record.queued && !record.flags) {
        // XeSS reports native output IDs including generated frames. An SDK
        // Present does not identify the original frame's individual output ID.
        if (!proxy) swap->GetLastPresentCount(&record.submitted_id);
    }
    if (record.queued && scanout_monitor) scanout_monitor->submitted(record.submitted_id);
    return record;
}

void Gpu::start_scanout() {
    if (!swap || scanout_monitor) return;
    try { scanout_monitor = std::make_unique<ScanoutMonitor>(swap.Get(), proxy); }
    catch (const std::exception&) { /* Presentation remains available. */ }
}

void Gpu::stop_scanout() { scanout_monitor.reset(); }

double Gpu::refresh() const {
    ComPtr<IDXGIOutput> output;
    DXGI_OUTPUT_DESC desc{};
    // The monitor may be driven by a different adapter than the compute GPU.
    // GetContainingOutput can fail in that case even when flip receipts work.
    MONITORINFOEXW monitor{};
    monitor.cbSize = sizeof(monitor);
    const auto target = window ? MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) : nullptr;
    const auto device_name = target && GetMonitorInfoW(target, &monitor) ? monitor.szDevice :
        swap && SUCCEEDED(swap->GetContainingOutput(&output)) && SUCCEEDED(output->GetDesc(&desc)) ? desc.DeviceName : nullptr;
    if (device_name && *device_name) {
        UINT32 path_count{}, mode_count{};
        if (GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &path_count, &mode_count) == ERROR_SUCCESS && path_count) {
            std::vector<DISPLAYCONFIG_PATH_INFO> paths(path_count);
            std::vector<DISPLAYCONFIG_MODE_INFO> modes(mode_count);
            if (QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &path_count, paths.data(), &mode_count, modes.data(), nullptr) == ERROR_SUCCESS) {
                for (UINT32 i = 0; i < path_count; ++i) {
                    const auto& path = paths[i];
                    DISPLAYCONFIG_SOURCE_DEVICE_NAME name{};
                    name.header = {DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, sizeof(name), path.sourceInfo.adapterId, path.sourceInfo.id};
                    const auto rate = path.targetInfo.refreshRate;
                    if (rate.Numerator && rate.Denominator && DisplayConfigGetDeviceInfo(&name.header) == ERROR_SUCCESS &&
                        _wcsicmp(name.viewGdiDeviceName, device_name) == 0) {
                        return double(rate.Numerator) / rate.Denominator;
                    }
                }
            }
        }
        DEVMODEW mode{};
        mode.dmSize = sizeof(mode);
        if (EnumDisplaySettingsW(device_name, ENUM_CURRENT_SETTINGS, &mode) && mode.dmDisplayFrequency > 1)
            return mode.dmDisplayFrequency;
    }
    return 0.0;
}

extern "C" const char* hal_gpu_error() { return gpu_error.c_str(); }

extern "C" Gpu* hal_gpu_create(HWND window, uint64_t requested) {
    Gpu* result = nullptr;
    command([&] { result = new Gpu(window, requested); });
    return result;
}

extern "C" void hal_gpu_destroy(Gpu* device) { delete device; }

extern "C" int hal_gpu_format(Gpu* device, UINT width, UINT height, UINT transfer) {
    return command([&] { device->format(width, height, transfer); });
}

extern "C" int hal_gpu_prepare_capture_balance(Gpu* device, UINT mode) {
    return command([&] { device->prepare_balance(false, mode == 5); });
}

extern "C" int hal_gpu_resize(Gpu* device, UINT width, UINT height) {
    return command([&] { device->resize(width, height); });
}

extern "C" void hal_gpu_source_light(Gpu* device, UINT slot, UINT peak, UINT scene_light) {
    device->slots[slot].source_peak = peak;
    device->slots[slot].scene_light = scene_light != 0;
}

extern "C" ID3D12Device* hal_gpu_decode_device(Gpu* gpu) {
    gpu->device->AddRef();
    return gpu->device.Get();
}
extern "C" void hal_gpu_release_device(ID3D12Device* d) { d->Release(); }

extern "C" int hal_gpu_upload(Gpu* device, const uint8_t* data, UINT size, UINT pixel_format, UINT full,
        UINT matrix, UINT primaries, UINT chroma_location, UINT peak, UINT scene_light, const DoviMapping* dovi, uint64_t sequence, UINT stage,
        UINT balance_mode, float adaptation, float strength, UINT locked, const DecodedPlanes* planes,
        PreparedPresent* preview, UINT trace_preview, UINT* slot) {
    return command([&] {
        const UINT index = device->reserve();
        try {
            hal_gpu_source_light(device, index, peak, scene_light);
            device->upload(index, data, size, pixel_format, full, matrix, primaries, chroma_location, dovi, stage != 0,
                           balance_mode, adaptation, strength, locked != 0, planes, preview, trace_preview != 0);
            device->slots[index].upload_sequence = sequence;
        } catch (...) {
            device->release(index);
            throw;
        }
        *slot = index;
    });
}

extern "C" void hal_gpu_release(Gpu* device, UINT slot) { device->release(slot); }

extern "C" double hal_gpu_refresh(Gpu* device) { return device->refresh(); }
#ifdef HALCYON_WITH_NVAPI
// NVAPI NvApiDriverSettings.h, VRR_MODE_ID. Read the effective global
// profile on the display probe thread. No DRS writes or render-thread I/O.
static UINT global_vrr_mode() {
    constexpr NvU32 modeId = 0x1194F158;
    NvDRSSessionHandle session{};
    if (NvAPI_DRS_CreateSession(&session) != NVAPI_OK) return 0;
    NvDRSProfileHandle profile{};
    NVDRS_SETTING value{};
    value.version = NVDRS_SETTING_VER;
    UINT mode = 0;
    if (NvAPI_DRS_LoadSettings(session) == NVAPI_OK &&
        (NvAPI_DRS_GetCurrentGlobalProfile(session, &profile) == NVAPI_OK ||
         NvAPI_DRS_GetBaseProfile(session, &profile) == NVAPI_OK) &&
        NvAPI_DRS_GetSetting(session, profile, modeId, &value) == NVAPI_OK &&
        value.settingType == NVDRS_DWORD_TYPE && value.u32CurrentValue <= 2) {
        // Reserve zero for "unknown". 1 = off, 2 = fullscreen, 3 = both.
        mode = (value.u32CurrentValue + 1u) << 6;
    }
    NvAPI_DRS_DestroySession(session);
    return mode;
}
#endif

// Query the output that contains the player. Support and live state can
// be available independently. A failed query alone proves neither.
extern "C" UINT hal_gpu_vrr(HMONITOR monitor) {
#ifdef HALCYON_WITH_NVAPI
    if (!monitor) return 0;
    static const auto initialized = NvAPI_Initialize();
    if (initialized != NVAPI_OK) return 0;
    MONITORINFOEXA info{};
    info.cbSize = sizeof(info);
    if (!GetMonitorInfoA(monitor, &info)) return 0;
    NvU32 id{};
    if (NvAPI_DISP_GetDisplayIdByDisplayName(info.szDevice, &id) != NVAPI_OK) return 0;
    NV_GET_VRR_INFO state{};
    state.version = NV_GET_VRR_INFO_VER;
    UINT flags = 0;
    if (NvAPI_Disp_GetVRRInfo(id, &state) == NVAPI_OK)
        flags = 8u | state.bIsVRRPossible | (state.bIsVRRRequested << 1) | (state.bIsVRREnabled << 2);
    NV_MONITOR_CAPABILITIES caps{};
    caps.version = NV_MONITOR_CAPABILITIES_VER;
    caps.size = sizeof(caps);
    caps.infoType = NV_MONITOR_CAPS_TYPE_GENERIC;
    if (NvAPI_DISP_GetMonitorCapabilities(id, &caps) == NVAPI_OK && caps.bIsValidInfo)
        flags |= 8u | 16u | (caps.data.caps.supportVRR << 5);
    if (!flags) return 0;
    static thread_local ULONGLONG nextQuery = 0;
    static thread_local UINT mode = 0;
    if (GetTickCount64() >= nextQuery) {
        mode = global_vrr_mode();
        nextQuery = GetTickCount64() + 3000;
    }
    return flags | mode;
#else
    (void)monitor;
    return 0;
#endif
}

extern "C" UINT hal_gpu_fallbacks(Gpu* device) { return device->fallbacks.load(std::memory_order_relaxed); }
extern "C" UINT hal_gpu_tearing(Gpu* device) { return device->tearing; }
extern "C" UINT hal_gpu_pool(Gpu* gpu, UINT slots, UINT allocators, uint64_t* values) {
    if (slots != Gpu::slot_count || allocators != Gpu::allocator_count) return 0;
    values[0] = gpu->slot_limit;
    values[1] = gpu->allocator_limit;
    values[2] = gpu->peak_slots;
    values[3] = gpu->peak_allocators;
    values[4] = gpu->slot_stalls;
    values[5] = gpu->allocator_stalls;
    values[6] = gpu->source_waits;
    values[7] = gpu->available_bytes;
    return 1u | (gpu->gpu_upload ? 2u : 0u) | (gpu->nis_threads << 8);
}
extern "C" UINT hal_gpu_upload_times(Gpu* device, UploadTiming* times, UINT calibrate) { return device->upload_times(times, calibrate != 0); }

extern "C" int hal_gpu_video_configure(Gpu* gpu, const VideoControls* controls, const wchar_t* runtime, const wchar_t* cache,
                                      const uint8_t* weights, size_t bytes) {
    return command([&] {
        if (!gpu->video && (controls->hdr || controls->upscaler != Upscaler::Off))
            gpu->video = std::make_unique<RtxVideo>(*gpu);
        if (gpu->video) gpu->video->configure(*controls, runtime, cache, weights, bytes);
    });
}

extern "C" UINT hal_gpu_video_ready(Gpu* gpu) { return gpu->video ? gpu->video->ready() : 0; }
extern "C" const char* hal_gpu_video_error(Gpu* gpu, UINT effect) { return gpu->video ? gpu->video->error(effect) : ""; }
extern "C" UINT hal_gpu_video_times(Gpu* gpu, VideoSample* times) { return gpu->video ? gpu->video->collect(times) : 0; }
extern "C" UINT hal_gpu_display_hdr(Gpu* gpu) { return gpu->display_hdr(); }
extern "C" UINT hal_gpu_display_peak(Gpu* gpu) { return gpu->display_peak; }
extern "C" UINT hal_gpu_output_hdr(Gpu* gpu) { return gpu->hdr_output; }
extern "C" void hal_gpu_output_size(Gpu* gpu, UINT* size) {
    size[0] = gpu->view_width;
    size[1] = gpu->view_height;
}
extern "C" int hal_gpu_set_hdr(Gpu* gpu, UINT enabled) { return command([&] { gpu->set_hdr(enabled != 0); }); }
extern "C" UINT hal_gpu_proxy_size_changed(Gpu* gpu) {
    return gpu->proxy && gpu->proxy_size() != std::pair{gpu->view_width, gpu->view_height};
}

extern "C" void hal_gpu_scanout(Gpu* gpu, ScanoutBatch* batch) {
    if (gpu->scanout_monitor) gpu->scanout_monitor->take(*batch);
}
extern "C" HANDLE hal_gpu_scanout_event(Gpu* gpu) {
    return gpu->scanout_monitor ? gpu->scanout_monitor->ready() : nullptr;
}
extern "C" void hal_gpu_scanout_reset(Gpu* gpu) {
    if (gpu->scanout_monitor) gpu->scanout_monitor->reset();
}
extern "C" HMONITOR hal_gpu_monitor(Gpu* gpu) {
    return MonitorFromWindow(gpu->window, MONITOR_DEFAULTTONEAREST);
}
extern "C" HANDLE hal_gpu_present_blocker(Gpu* gpu) { return gpu->present_blocker; }
extern "C" uint64_t hal_gpu_excess_present_credits(Gpu* gpu) { return gpu->excess_present_credits; }
extern "C" void hal_gpu_present_ready(Gpu* gpu, HANDLE handle) {
    if (handle && handle == gpu->latency.handle) gpu->can_present = true;
}

bool Gpu::calibrate_preview() {
    if (cpu_clock_frequency.QuadPart <= 0 || proxy || !preview_frequency) return false;
    LARGE_INTEGER now{};
    QueryPerformanceCounter(&now);
    if (preview_cpu && uint64_t(now.QuadPart) <= preview_cpu + uint64_t(cpu_clock_frequency.QuadPart) / 2)
        return true;
    auto* display = display_queue ? display_queue.Get() : queue.Get();
    if (FAILED(display->GetClockCalibration(&preview_gpu, &preview_cpu))) {
        preview_cpu = 0;
        return false;
    }
    return true;
}

// The final blit may execute on a different queue from upload. Calibrate
// against that queue and consume only completed back buffers without waiting.
extern "C" UINT hal_gpu_preview_times(Gpu* gpu, uint64_t (*times)[2]) {
    const auto frequency = gpu->cpu_clock_frequency.QuadPart;
    if (frequency <= 0 || gpu->proxy) return 0;
    const auto completed = gpu->fence->GetCompletedValue();
    UINT count = 0;
    for (UINT i = 0; i < gpu->preview_ids.size(); ++i) {
        const auto id = gpu->preview_ids[i];
        if (!id || gpu->back_fences[i] > completed) continue;
        gpu->preview_ids[i] = 0;
        if (!gpu->calibrate_preview()) continue;
        const auto ticks = gpu->timestamp_data[Gpu::preview_queries + i];
        const double qpc = double(gpu->preview_cpu) + (double(ticks) - double(gpu->preview_gpu)) *
                           double(frequency) / double(gpu->preview_frequency);
        if (qpc > 0) {
            times[count][0] = id;
            times[count++][1] = uint64_t(qpc);
        }
    }
    return count;
}

extern "C" int hal_gpu_prepare_present(Gpu* device, UINT slot, UINT guide, PresentSync sync, UINT trace_preview, PreparedPresent* prepared) {
    return command([&] {
        device->configure_present(sync);
        if (device->begin_present()) *prepared = device->draw_for_present(slot, guide, trace_preview != 0);
    });
}

extern "C" int hal_gpu_present(Gpu* device, UINT slot, UINT guide, PresentSync sync, UINT sync_interval, const PreparedPresent* prepared, uint64_t reflex_frame,
                               uint32_t* reflex_ended, UINT trace_preview, Presentation* result) {
    bool attempted = false;
    const int status = command([&] {
        device->configure_present(sync);
        const auto buffer = device->swap->GetCurrentBackBufferIndex();
        // The pre-blit holds its DXGI permit. DXGI orders the flip after the draw
        // on this DIRECT queue. A resize or an intervening draw requires a redraw.
        if (!prepared || prepared->buffer != buffer || prepared->fence != device->back_fences[buffer]) {
            if (!device->begin_present()) return;
            device->draw_for_present(slot, guide, trace_preview != 0);
        }
        attempted = true;
        *reflex_ended = reflex_frame != 0;
        *result = device->present(reflex_frame, sync_interval);
        if (trace_preview && result->queued) device->preview_ids[buffer] = result->submitted_id;
    });
    return status == 1 && !attempted ? 0 : status;
}

namespace {
    void read_pixels(Gpu* gpu, UINT slot, Texture& texture, UINT y, UINT rows, UINT bytes_per_pixel, uint8_t* output_bytes,
                     ComPtr<ID3D12Resource>* reuse = nullptr) {
        const auto desc = texture.resource->GetDesc();
        const auto width = UINT(desc.Width);
        const UINT row_bytes = width * bytes_per_pixel;
        const UINT stride = (row_bytes + 255) & ~255u;
        const UINT64 bytes = UINT64(stride) * rows;
        ComPtr<ID3D12Resource> scratch;
        auto& readback = reuse ? *reuse : scratch;
        if (!readback || readback->GetDesc().Width < bytes)
            readback = gpu->buffer(bytes, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        const auto state = texture.state;
        gpu->transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE);
        D3D12_TEXTURE_COPY_LOCATION output{};
        output.pResource = readback.Get();
        output.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        output.PlacedFootprint.Footprint = {desc.Format, width, rows, 1, stride};
        D3D12_TEXTURE_COPY_LOCATION input{};
        input.pResource = texture.resource.Get();
        input.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        const D3D12_BOX region{0, y, 0, width, y + rows, 1};
        gpu->list->CopyTextureRegion(&output, 0, 0, 0, &input, &region);
        gpu->transition(texture, state);
        gpu->slots[slot].fence = gpu->end();
        gpu->drain();
        D3D12_RANGE range{0, size_t(rows - 1) * stride + row_bytes};
        void* pixels = nullptr;
        check(readback->Map(0, &range, &pixels), "Read diagnostic video pixels");
        for (UINT line = 0; line < rows; ++line)
            memcpy(output_bytes + size_t(line) * row_bytes, static_cast<const uint8_t*>(pixels) + size_t(line) * stride, row_bytes);
        D3D12_RANGE unchanged{};
        readback->Unmap(0, &unchanged);
    }

    void read_row(Gpu* gpu, UINT slot, Texture& texture, UINT y, uint8_t* row) {
        if (texture.resource->GetDesc().Format == DXGI_FORMAT_R16G16B16A16_FLOAT)
            throw GpuError{E_INVALIDARG, "Read rendered output for HDR"};
        read_pixels(gpu, slot, texture, y, 1, 4, row);
    }
}

// Diagnostic raw-surface readback for SDK output equivalence (RGBA8 or FP16 PQ).
extern "C" int hal_gpu_read_surface(Gpu* gpu, UINT slot, UINT generation, uint8_t* output, size_t length) {
    return command([&] {
        auto& texture = generation ? gpu->generation_input(slot) : gpu->image(slot);
        const auto desc = texture.resource->GetDesc();
        const UINT bytes = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT ? 8 : 4;
        if (length != desc.Width * desc.Height * bytes) throw GpuError{E_INVALIDARG, "Diagnostic image dimensions"};
        gpu->begin();
        read_pixels(gpu, slot, texture, 0, desc.Height, bytes, output);
    });
}

extern "C" int hal_gpu_read_row(Gpu* gpu, UINT slot, UINT y, uint8_t* row) {
    return command([&] {
        gpu->begin();
        read_row(gpu, slot, gpu->image(slot), y, row);
    });
}

extern "C" int hal_gpu_probe_overlay(Gpu* gpu, UINT slot, UINT y, uint8_t* row) {
    return command([&] {
        auto target = gpu->texture(gpu->width, gpu->height, color_format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_STATE_RENDER_TARGET);
        const auto rtv = gpu->rtv(0);
        gpu->device->CreateRenderTargetView(target.resource.Get(), nullptr, rtv);
        gpu->begin();
        D3D12_VIEWPORT view{0, 0, float(gpu->width), float(gpu->height), 0, 1};
        D3D12_RECT bounds{0, 0, LONG(gpu->width), LONG(gpu->height)};
        gpu->transition(gpu->image(slot), D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
        gpu->blit(gpu->image_view(slot), rtv, view, bounds, gpu->draw_pipeline.Get());
        gpu->draw_overlay(slot, false, rtv, view, bounds);
        read_row(gpu, slot, target, y, row);
    });
}

extern "C" uint64_t hal_gpu_adapter_id(Gpu* gpu) {
    const auto luid = gpu->device->GetAdapterLuid();
    return (uint64_t(uint32_t(luid.HighPart)) << 32) | luid.LowPart;
}

extern "C" int hal_gpu_probe_video(Gpu* gpu, UINT slot, UINT width, UINT height, UINT hdr, UINT* effects, uint8_t* row) {
    return command([&] {
        gpu->begin();
        *effects = gpu->video->record(slot, {width, height}, hdr != 0).effects;
        auto& output = *effects ? gpu->video->result(*effects) : gpu->image(slot);
        read_row(gpu, slot, output, output.resource->GetDesc().Height / 2, row);
    });
}

// Read the actual final render target for deterministic tests without changing
// the desktop's HDR mode. Uses the same shaders as a live swap chain.
extern "C" int hal_gpu_probe_hdr(Gpu* gpu, UINT slot, UINT hdr, UINT peak, uint8_t* row, UINT width) {
    return command([&] {
        if (!gpu->transfer || width != gpu->width || slot >= Gpu::slot_count || gpu->window) throw GpuError{E_INVALIDARG, "No HDR input"};
        if (!gpu->hdr_pipeline) {
            gpu->sdr_in_hdr_pipeline = gpu->blit_pipeline(hdr_format, {kSdrInHdr, sizeof(kSdrInHdr)});
            gpu->hdr_pipeline = gpu->blit_pipeline(hdr_format);
        }
        auto output = gpu->texture(gpu->width, gpu->height, hdr ? hdr_format : color_format,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET);
        const auto target = gpu->rtv(0);
        gpu->device->CreateRenderTargetView(output.resource.Get(), nullptr, target);
        gpu->begin();
        gpu->transition(gpu->image(slot), D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
        gpu->blit(gpu->image_view(slot), target, {0,0,float(gpu->width),float(gpu->height),0,1},
            {0,0,LONG(gpu->width),LONG(gpu->height)}, gpu->native_pipeline(slot, hdr != 0, peak),
            gpu->slots[slot].source_peak, peak);
        read_row(gpu, slot, output, 0, row);
    });
}
