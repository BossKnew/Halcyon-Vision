#include "gpu.h"

#ifdef HALCYON_WITH_NVAPI
#include <nvapi.h>
#include <chrono>

namespace {
NvAPI_Status initialize_reflex() {
    // Hold one driver reference through video SDK teardown.
    static const auto initialized = NvAPI_Initialize();
    return initialized;
}

NvAPI_Status set_sleep_mode(IUnknown* device, bool enable, bool boost = false) {
    NV_SET_SLEEP_MODE_PARAMS params{};
    params.version = NV_SET_SLEEP_MODE_PARAMS_VER;
    params.bLowLatencyMode = enable;
    params.bLowLatencyBoost = boost;
    return NvAPI_D3D_SetSleepMode(device, &params);
}
}
#endif

bool ReflexSession::supported([[maybe_unused]] IUnknown* device) {
#ifdef HALCYON_WITH_NVAPI
    NV_GET_SLEEP_STATUS_PARAMS status{};
    status.version = NV_GET_SLEEP_STATUS_PARAMS_VER;
    return initialize_reflex() == NVAPI_OK && NvAPI_D3D_GetSleepStatus(device, &status) == NVAPI_OK;
#else
    return false;
#endif
}

int32_t ReflexSession::disable([[maybe_unused]] IUnknown* device) {
#ifdef HALCYON_WITH_NVAPI
    if (driver_on) {
        const auto status = set_sleep_mode(device, false);
        if (status != NVAPI_OK) return status;
        driver_on = false;
    }
#endif
    return 0;
}

void ReflexSession::fallback(IUnknown* device, ReflexState state, int32_t status) {
    const int32_t disable_status = disable(device);
    details.state = disable_status == 0 ? state : ReflexState::Error;
    details.status = disable_status == 0 ? status : disable_status;
    details.driver_enabled = -1;
    details.driver_sleep = -1;
}

void ReflexSession::configure(IUnknown* device, [[maybe_unused]] bool nvidia, bool native_present, ReflexMode mode) {
    details = {};
    last_poll_present = 0;
    slow_sleeps = 0;
    if (!native_present) {
        fallback(device, ReflexState::Provider, 0);
        return;
    }
    if (mode == ReflexMode::Bypass) {
        fallback(device, ReflexState::Bypassed, 0);
        return;
    }
#ifdef HALCYON_WITH_NVAPI
    if (nvidia) {
        const auto initialized = initialize_reflex();
        const bool enable = mode == ReflexMode::On || mode == ReflexMode::Boost;
        const auto status = initialized == NVAPI_OK ? set_sleep_mode(device, enable, mode == ReflexMode::Boost) : initialized;
        if (status == NVAPI_OK) {
            driver_on = enable;
            details.state = enable ? ReflexState::On : ReflexState::Off;
            poll(device);
        } else {
            fallback(device, ReflexState::Unavailable, status);
        }
        return;
    }
#endif
    fallback(device, ReflexState::Unavailable, 0);
}

void ReflexSession::shutdown(IUnknown* device) {
    disable(device);
}

uint64_t ReflexSession::begin([[maybe_unused]] IUnknown* device, [[maybe_unused]] uint32_t budget_us,
                              [[maybe_unused]] uint64_t& slept_us) {
#ifdef HALCYON_WITH_NVAPI
    if (!running()) return 0;
    const auto start = std::chrono::steady_clock::now();
    const auto status = NvAPI_D3D_Sleep(device);
    slept_us = std::chrono::duration_cast<std::chrono::microseconds>(std::chrono::steady_clock::now() - start).count();
    ++details.sleeps;
    if (status != NVAPI_OK) {
        fallback(device, ReflexState::Error, status);
        return 0;
    }
    if (slept_us > budget_us) ++slow_sleeps;
    else if (slow_sleeps) --slow_sleeps;
    if (slow_sleeps >= 6) {
        fallback(device, ReflexState::Stalled, 0);
        return 0;
    }
    const uint64_t frame = ++next_frame;
    return mark(device, frame, ReflexMarker::SampleStart) ? frame : 0;
#else
    return 0;
#endif
}

bool ReflexSession::mark([[maybe_unused]] IUnknown* device, [[maybe_unused]] uint64_t frame,
                         [[maybe_unused]] ReflexMarker marker) {
#ifdef HALCYON_WITH_NVAPI
    if (!frame || !running()) return false;
    NV_LATENCY_MARKER_PARAMS params{};
    params.version = NV_LATENCY_MARKER_PARAMS_VER;
    params.frameID = frame;
    switch (marker) {
    case ReflexMarker::SampleStart: params.markerType = SIMULATION_START; break;
    case ReflexMarker::SampleEnd: params.markerType = SIMULATION_END; break;
    case ReflexMarker::SubmitStart: params.markerType = RENDERSUBMIT_START; break;
    case ReflexMarker::SubmitEnd: params.markerType = RENDERSUBMIT_END; break;
    case ReflexMarker::PresentStart: params.markerType = PRESENT_START; break;
    case ReflexMarker::PresentEnd: params.markerType = PRESENT_END; break;
    }
    const auto status = NvAPI_D3D_SetLatencyMarker(device, &params);
    if (status == NVAPI_OK) return true;
    fallback(device, ReflexState::Error, status);
#endif
    return false;
}

void ReflexSession::end_present(IUnknown* device, uint64_t frame, bool queued) {
    if (mark(device, frame, ReflexMarker::PresentEnd) && queued) ++details.presents;
}

ReflexDetails ReflexSession::poll([[maybe_unused]] IUnknown* device) {
#ifdef HALCYON_WITH_NVAPI
    if (running()) {
        NV_GET_SLEEP_STATUS_PARAMS status{};
        status.version = NV_GET_SLEEP_STATUS_PARAMS_VER;
        details.driver_enabled = -1;
        details.driver_sleep = -1;
        if (NvAPI_D3D_GetSleepStatus(device, &status) == NVAPI_OK) {
            details.driver_enabled = status.bLowLatencyMode;
            details.driver_sleep = status.bUseGameSleep;
        }
        if (details.presents >= 90 && details.presents != last_poll_present) {
            NV_LATENCY_RESULT_PARAMS latency{};
            latency.version = NV_LATENCY_RESULT_PARAMS_VER;
            if (NvAPI_D3D_GetLatency(device, &latency) == NVAPI_OK) {
                const auto& frame = latency.frameReport[63];
                if (frame.frameID && frame.gpuRenderEndTime) {
                    details.reported_frame = frame.frameID;
                    details.os_queue_us = frame.osRenderQueueStartTime && frame.osRenderQueueEndTime >= frame.osRenderQueueStartTime
                        ? frame.osRenderQueueEndTime - frame.osRenderQueueStartTime : 0;
                    details.gpu_render_us = frame.gpuActiveRenderTimeUs;
                }
            }
            last_poll_present = details.presents;
        }
    }
#endif
    return details;
}

extern "C" void hal_gpu_reflex_configure(Gpu* gpu, ReflexMode mode, uint32_t native_present) {
    DXGI_ADAPTER_DESC1 adapter{};
    gpu->reflex.configure(gpu->device.Get(), SUCCEEDED(gpu->adapter->GetDesc1(&adapter)) && adapter.VendorId == 0x10DE,
                          native_present != 0, mode);
}

extern "C" uint64_t hal_gpu_reflex_begin(Gpu* gpu, uint32_t budget_us, uint64_t* slept_us) {
    return gpu->reflex.begin(gpu->device.Get(), budget_us, *slept_us);
}

extern "C" void hal_gpu_reflex_mark(Gpu* gpu, uint64_t frame, ReflexMarker marker) {
    gpu->reflex.mark(gpu->device.Get(), frame, marker);
}

extern "C" void hal_gpu_reflex_report(Gpu* gpu, ReflexDetails* report) {
    *report = gpu->reflex.poll(gpu->device.Get());
}
