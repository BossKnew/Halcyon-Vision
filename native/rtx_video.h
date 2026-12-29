#pragma once

#include <cstdint>
#include <cstddef>
#include <memory>
#include <utility>

struct Gpu;
struct Texture;
enum class Upscaler : uint32_t;
enum class VsrModel : uint32_t { Standard, HighBitrate };

struct VideoControls {
    uint32_t vsr_quality;
    VsrModel vsr_model;
    uint32_t hdr;
    uint32_t peak;
    uint32_t middle_gray;
    uint32_t contrast;
    uint32_t saturation;
    Upscaler upscaler;
    uint32_t ngu_mode, ngu_quality, ngu_precision;
    uint32_t sharpness;
};

struct VideoSample {
    double vsr_ms;
    double hdr_ms;
    double spatial_ms;
};

struct VideoImage {
    uint32_t descriptor;
    uint32_t effects;
};

enum class VideoPath { Playback, DisplayQueue };

inline constexpr uint32_t video_vsr = 1;
inline constexpr uint32_t video_hdr = 2;
inline constexpr uint32_t video_spatial = 4;
inline constexpr uint32_t video_spatial_upscale = 8;

class RtxVideo {
public:
    explicit RtxVideo(Gpu& gpu);
    ~RtxVideo();
    void configure(VideoControls controls, const wchar_t* runtime, const wchar_t* cache, const uint8_t* weights, size_t bytes);
    uint32_t ready();
    uint32_t active() const;
    uint32_t effects_for_sizing() const;
    const char* error(uint32_t effect) const;
    VideoImage record(uint32_t slot, std::pair<uint32_t, uint32_t> target, bool use_hdr,
                      VideoPath path = VideoPath::Playback);
    uint32_t collect(VideoSample* samples);
    Texture& result(uint32_t effects);
private:
    struct State;
    std::unique_ptr<State> state;
};
