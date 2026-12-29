// Query the swap-chain adapter via NVAPI or WDDM engine running-time counters.
// The UI samples these independently of frame submission and rendering.
#include <windows.h>
#include <winternl.h>
#include <d3dkmthk.h>
#include <dxgi1_6.h>
#include <wrl/client.h>
#include <chrono>
#include <algorithm>
#include <array>
#include <cstring>
#include <cstdint>
#include <pdh.h>
#include <pdhmsg.h>
#ifdef HALCYON_WITH_NVAPI
#include <nvapi.h>
#endif

namespace {
using Query = decltype(&D3DKMTQueryStatistics);
const auto query = reinterpret_cast<Query>(GetProcAddress(GetModuleHandleW(L"gdi32.dll"), "D3DKMTQueryStatistics"));

struct Processor {
    PDH_HQUERY handle = nullptr;
    PDH_HCOUNTER counter = nullptr;
    std::chrono::steady_clock::time_point last{};
    ~Processor() { if (handle) PdhCloseQuery(handle); }
    float sample() {
        if (!handle && PdhOpenQueryW(nullptr, 0, &handle) == ERROR_SUCCESS)
            PdhAddEnglishCounterW(handle, L"\\Processor Information(_Total)\\% Processor Time", 0, &counter);
        if (!counter || PdhCollectQueryData(handle) != ERROR_SUCCESS) return -1;
        auto now = std::chrono::steady_clock::now();
        bool fresh = now - last < std::chrono::seconds(3);
        last = now;
        PDH_FMT_COUNTERVALUE value{};
        if (!fresh || PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, nullptr, &value) != ERROR_SUCCESS ||
            (value.CStatus != PDH_CSTATUS_VALID_DATA && value.CStatus != PDH_CSTATUS_NEW_DATA)) return -1;
        return float(std::clamp(value.doubleValue, 0., 100.));
    }
};

struct Usage {
    LUID luid{};
    uint64_t requested = 0, capacity = 0;
    std::array<int64_t, 128> previous{};
    std::chrono::steady_clock::time_point last{};
    float percent = -1;
    ULONG nodes = 0;
#ifdef HALCYON_WITH_NVAPI
    bool tried_nvapi = false;
    NvPhysicalGpuHandle nvidia = nullptr;
    void find_nvidia() {
        tried_nvapi = true;
        static const auto initialized = NvAPI_Initialize();
        if (initialized != NVAPI_OK) return;
        NvLogicalGpuHandle devices[NVAPI_MAX_LOGICAL_GPUS]{};
        NvU32 count = 0;
        if (NvAPI_EnumLogicalGPUs(devices, &count) != NVAPI_OK) return;
        for (NvU32 i = 0; i < count; ++i) {
            LUID id{};
            NV_LOGICAL_GPU_DATA info{};
            info.version = NV_LOGICAL_GPU_DATA_VER;
            info.pOSAdapterId = &id;
            if (NvAPI_GPU_GetLogicalGpuInfo(devices[i], &info) == NVAPI_OK && info.physicalGpuCount &&
                !memcmp(&id, &luid, sizeof(id))) {
                nvidia = info.physicalGpuHandles[0];
                break;
            }
        }
    }
#endif

    float sample(uint64_t adapter) {
        using namespace std::chrono;
        if (adapter != requested) {
            *this = {};
            requested = adapter;
        }
        auto now = steady_clock::now();
        if (now - last < 500ms) return percent;
        const auto elapsed = duration<double>(now - last).count();
        last = now;
        if (!luid.LowPart && !luid.HighPart) {
            Microsoft::WRL::ComPtr<IDXGIFactory6> factory;
            Microsoft::WRL::ComPtr<IDXGIAdapter1> gpu;
            DXGI_ADAPTER_DESC1 desc{};
            if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return percent = -1;
            LUID id{};
            memcpy(&id, &requested, sizeof(id));
            HRESULT hr = requested ? factory->EnumAdapterByLuid(id, IID_PPV_ARGS(&gpu)) :
                factory->EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IID_PPV_ARGS(&gpu));
            if (FAILED(hr) || FAILED(gpu->GetDesc1(&desc))) return percent = -1;
            luid = desc.AdapterLuid;
            capacity = desc.DedicatedVideoMemory;
        }
#ifdef HALCYON_WITH_NVAPI
        if (!tried_nvapi) find_nvidia();
        if (nvidia) {
            NV_GPU_DYNAMIC_PSTATES_INFO_EX info{};
            info.version = NV_GPU_DYNAMIC_PSTATES_INFO_EX_VER;
            if (NvAPI_GPU_GetDynamicPstatesInfoEx(nvidia,&info) == NVAPI_OK && info.utilization[0].bIsPresent)
                return percent = float(std::min<NvU32>(100, info.utilization[0].percentage));
        }
#endif
        if (!query) return percent = -1;
        D3DKMT_QUERYSTATISTICS q{};
        q.AdapterLuid = luid;
        if (!nodes) {
            q.Type = D3DKMT_QUERYSTATISTICS_ADAPTER;
            if (query(&q) < 0) return percent = -1;
            nodes = std::min(ULONG(previous.size()), q.QueryResult.AdapterInformation.NodeCount);
            previous.fill(-1);
        }
        q.Type = D3DKMT_QUERYSTATISTICS_NODE;
        double busiest = -1;
        for (ULONG i = 0; i < nodes; ++i) {
            q.QueryNode.NodeId = i;
            if (query(&q) < 0) { previous[i] = -1; continue; }
            auto ticks = q.QueryResult.NodeInformation.GlobalInformation.RunningTime.QuadPart;
            if (elapsed < 3.0 && previous[i] >= 0 && ticks >= previous[i])
                busiest = std::max(busiest, (ticks - previous[i]) / (elapsed * 100000.0));
            previous[i] = ticks;
        }
        return percent = float(std::min(100.0, busiest));
    }

    void memory(uint64_t& used, uint64_t& total) const {
#ifdef HALCYON_WITH_NVAPI
        if (nvidia) {
            NV_GPU_MEMORY_INFO_EX info{};
            info.version = NV_GPU_MEMORY_INFO_EX_VER;
            if (NvAPI_GPU_GetMemoryInfoEx(nvidia, &info) == NVAPI_OK && info.dedicatedVideoMemory &&
                info.curAvailableDedicatedVideoMemory <= info.dedicatedVideoMemory) {
                total = info.dedicatedVideoMemory;
                used = total - info.curAvailableDedicatedVideoMemory;
                return;
            }
        }
#endif
        if (!query || !capacity) return;
        D3DKMT_QUERYSTATISTICS q{};
        q.AdapterLuid = luid;
        q.Type = D3DKMT_QUERYSTATISTICS_ADAPTER;
        if (query(&q) < 0) return;
        const ULONG segments = q.QueryResult.AdapterInformation.NbSegments;
        q.Type = D3DKMT_QUERYSTATISTICS_SEGMENT;
        uint64_t resident = 0;
        bool dedicated = false;
        for (ULONG i = 0; i < segments; ++i) {
            q.QuerySegment.SegmentId = i;
            if (query(&q) < 0) return;
            auto& segment = q.QueryResult.SegmentInformation;
            if (!segment.Aperture) { dedicated = true; resident += segment.BytesResident; }
        }
        if (dedicated && resident <= capacity) { used = resident; total = capacity; }
    }
};
}
struct HardwareSample { float cpu, gpu; uint64_t vram_used, vram_total, ram_used, ram_total; };
extern "C" void hal_hardware_sample(uint64_t adapter, unsigned detailed, HardwareSample* out) {
    static thread_local Usage usage;
    static thread_local Processor cpu;
    *out = {-1.f, usage.sample(adapter), 0, 0, 0, 0};
    if (detailed) {
        out->cpu = cpu.sample();
        usage.memory(out->vram_used, out->vram_total);
        MEMORYSTATUSEX physical{};
        physical.dwLength = sizeof(physical);
        if (GlobalMemoryStatusEx(&physical)) {
            out->ram_total = physical.ullTotalPhys;
            out->ram_used = physical.ullTotalPhys - physical.ullAvailPhys;
        }
    }
}
