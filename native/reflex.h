#pragma once

#include <cstdint>

struct IUnknown;

enum class ReflexMode : uint32_t { Off, On, Bypass, Boost };
enum class ReflexState : uint32_t { Bypassed, Provider, Unavailable, Off, On, Error, Stalled };
enum class ReflexMarker : uint32_t { SampleStart, SampleEnd, SubmitStart, SubmitEnd, PresentStart, PresentEnd };

struct ReflexDetails {
    uint64_t sleeps = 0;
    uint64_t presents = 0;
    uint64_t reported_frame = 0;
    uint64_t os_queue_us = 0;
    uint64_t gpu_render_us = 0;
    ReflexState state = ReflexState::Bypassed;
    int32_t driver_enabled = -1;
    int32_t driver_sleep = -1;
    int32_t status = 0;
};

class ReflexSession {
public:
    static bool supported(IUnknown* device);
    void configure(IUnknown* device, bool nvidia, bool native_present, ReflexMode mode);
    void shutdown(IUnknown* device);
    uint64_t begin(IUnknown* device, uint32_t budget_us, uint64_t& slept_us);
    bool mark(IUnknown* device, uint64_t frame, ReflexMarker marker);
    void end_present(IUnknown* device, uint64_t frame, bool queued);
    ReflexDetails poll(IUnknown* device);

private:
    bool running() const { return details.state == ReflexState::On || details.state == ReflexState::Off; }
    void fallback(IUnknown* device, ReflexState state, int32_t status);
    int32_t disable(IUnknown* device);

    ReflexDetails details;
    uint64_t next_frame = 0;
    uint64_t last_poll_present = 0;
    unsigned slow_sleeps = 0;
    bool driver_on = false;
};
