// The local-file decoder DLL. Only POD data crosses the Rust / MinGW boundary.
#include "dovi.h"
#define NOMINMAX
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <libavutil/hwcontext_d3d12va.h>
extern "C" {
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/cpu.h>
#include <libavutil/hwcontext.h>
#include <libavutil/dovi_meta.h>
#include <libavutil/hdr_dynamic_metadata.h>
#include <libavutil/mastering_display_metadata.h>
#include <libavutil/pixdesc.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>
}
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>

namespace {
constexpr AVRational ticks{1, 10'000'000};
thread_local std::string last_error;
void check(int code, const char* action) {
    if (code >= 0) return;
    char detail[AV_ERROR_MAX_STRING_SIZE]{};
    av_strerror(code, detail, sizeof(detail));
    throw std::runtime_error(std::string(action) + ": " + detail);
}
template<class F> int guarded(F action) noexcept {
    try { return action(); }
    catch (const std::exception& e) { last_error = e.what(); }
    catch (...) { last_error = "FFmpeg decoder failed"; }
    return -1;
}
struct SampleInfo {
    int64_t time;
    const uint8_t* data;
    uint32_t bytes, width, height, period, full_range, rate, discontinuity, transfer;
    uint32_t p010, matrix, primaries, metadata, max_cll, mastering_peak, scene_peak, chroma_location;
    const DoviMapping* dovi;
};
using VideoBuffer = uint8_t* (*)(void* owner, size_t capacity);
// A surface and its completion fence remain borrowed until hal_ff_free.
// Keep this extension separate from the stable CPU-only SampleInfo ABI.
struct Picture {
    ID3D12Resource* texture = nullptr;
    ID3D12Fence* fence = nullptr;
    uint64_t ready = 0;
    uint32_t skipped = 0, resets = 0, fallback = 0;
};
struct BadPicture : std::runtime_error { using std::runtime_error::runtime_error; };
struct DecodeFailure : std::runtime_error { using std::runtime_error::runtime_error; };

struct Sample {
    Picture picture;
    AVFrame* retained = nullptr;
    ~Sample() { av_frame_free(&retained); }
    SampleInfo info{};
    std::vector<uint8_t> pixels;
    std::vector<float> pcm;
    std::unique_ptr<DoviMapping> mapping;
};

// Each selected stream has an independent demux cursor. Audio preroll and
// sparse interleaving cannot build up a queue of decoded video frames.
struct Track {
    AVFormatContext* input = nullptr;
    AVCodecContext* codec = nullptr;
    AVPacket* packet = nullptr;
    AVFrame* frame = nullptr;
    AVStream* stream = nullptr;
    bool draining = false;
    const AVCodec* software = nullptr;
    bool hardware = false;
    unsigned key_search = 0;
    int64_t origin = 0, seek_target = 0, next_pts = 0;
    ~Track() {
        av_frame_free(&frame);
        av_packet_free(&packet);
        avcodec_free_context(&codec);
        avformat_close_input(&input);
    }
    static int cpu_threads(const AVCodecContext* c) {
        const int64_t area = int64_t(c->width) * c->height;
        const int ceiling = area >= 3840 * 1600 ? 8 : area >= 1280 * 720 ? 4 : 2;
        return std::clamp(av_cpu_count() / 2, 1, ceiling);
    }
    bool open(const char* file, AVMediaType type) {
        // Only the supplied local file and embedded data may be opened by a demuxer.
        AVDictionary* options = nullptr;
        av_dict_set(&options, "protocol_whitelist", "file,data,crypto", 0);
        int ret = avformat_open_input(&input, file, nullptr, &options);
        av_dict_free(&options);
        check(ret, "Open media file");
        check(avformat_find_stream_info(input, nullptr), "Read stream information");
        packet = av_packet_alloc();
        frame = av_frame_alloc();
        if (!packet || !frame) throw std::bad_alloc();
        if (input->start_time != AV_NOPTS_VALUE) origin = av_rescale_q(input->start_time, AV_TIME_BASE_Q, ticks);
        return select_stream(type, -1);
    }
    bool select_stream(AVMediaType type, int wanted) {
        const AVCodec* decoder = nullptr;
        int index = av_find_best_stream(input, type, wanted, -1, &decoder, 0);
        if (wanted < 0 && type == AVMEDIA_TYPE_AUDIO && (index == AVERROR_STREAM_NOT_FOUND || index == AVERROR_DECODER_NOT_FOUND))
            return false;
        check(index, "Select media stream");
        auto selected = input->streams[index];
        if (selected->codecpar->codec_id == AV_CODEC_ID_AV1)
            if (auto dav1d = avcodec_find_decoder_by_name("libdav1d")) decoder = dav1d;
        // Keep the old track usable if opening the requested decoder fails.
        auto release = [](AVCodecContext* c) { avcodec_free_context(&c); };
        std::unique_ptr<AVCodecContext, decltype(release)> next(avcodec_alloc_context3(decoder), release);
        if (!next) throw std::bad_alloc();
        check(avcodec_parameters_to_context(next.get(), selected->codecpar), "Configure decoder");
        next->pkt_timebase = selected->time_base;
        if (type == AVMEDIA_TYPE_VIDEO) {
            // Limit the decoded-picture queue on high-core-count machines. Keep
            // short clips / small frames cheap to seek. Audio stays single-threaded.
            next->thread_count = cpu_threads(next.get());
        }
        check(avcodec_open2(next.get(), decoder, nullptr), "Start decoder");
        av_packet_unref(packet);
        av_frame_unref(frame);
        avcodec_free_context(&codec);
        codec = next.release();
        software = decoder;
        stream = selected;
        draining = false;
        for (unsigned i = 0; i < input->nb_streams; ++i)
            input->streams[i]->discard = int(i) == index ? AVDISCARD_DEFAULT : AVDISCARD_ALL;
        return true;
    }
    static AVPixelFormat choose_d3d12(AVCodecContext* ctx, const AVPixelFormat* formats) {
        if (ctx->sw_pix_fmt == AV_PIX_FMT_YUV420P || ctx->sw_pix_fmt == AV_PIX_FMT_YUVJ420P ||
            ctx->sw_pix_fmt == AV_PIX_FMT_YUV420P10LE || ctx->sw_pix_fmt == AV_PIX_FMT_NONE) {
            for (auto f = formats; *f != AV_PIX_FMT_NONE; ++f)
                if (*f == AV_PIX_FMT_D3D12) return *f;
        }
        // An unsupported profile must use the normal threaded software path.
        return AV_PIX_FMT_NONE;
    }
    void configure_video(ID3D12Device* device) {
        const AVCodec* decoder = software;
        if (device && stream->codecpar->codec_id == AV_CODEC_ID_AV1)
            decoder = avcodec_find_decoder_by_name("av1");
        if (!decoder) throw DecodeFailure("Missing native decoder");
        auto release = [](AVCodecContext* c) { avcodec_free_context(&c); };
        std::unique_ptr<AVCodecContext, decltype(release)> next(avcodec_alloc_context3(decoder), release);
        if (!next) throw std::bad_alloc();
        check(avcodec_parameters_to_context(next.get(), stream->codecpar), "Restore decoder");
        next->pkt_timebase = stream->time_base;
        if (device) {
            next->hw_device_ctx = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D12VA);
            if (!next->hw_device_ctx) throw DecodeFailure("Cannot allocate D3D12VA context");
            auto hw = reinterpret_cast<AVHWDeviceContext*>(next->hw_device_ctx->data);
            auto api = static_cast<AVD3D12VADeviceContext*>(hw->hwctx);
            device->AddRef();
            api->device = device;
            // A displayed frame may still be read as a codec reference. These
            // are concurrent readers. Retention prevents any decoder rewrite.
            api->resource_flags = D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS;
            hw->free = [](AVHWDeviceContext* ctx) {
                static_cast<AVD3D12VADeviceContext*>(ctx->hwctx)->device->Release();
            };
            check(av_hwdevice_ctx_init(next->hw_device_ctx), "Initialize D3D12VA");
            next->thread_count = 1;
            next->get_format = choose_d3d12;
        } else {
            next->thread_count = cpu_threads(next.get());
        }
        check(avcodec_open2(next.get(), decoder, nullptr), "Start replacement decoder");
        av_frame_unref(frame);
        avcodec_free_context(&codec);
        codec = next.release();
        hardware = device != nullptr;
        draining = false;
        key_search = 0;
    }
    void seek(int64_t time) {
        const int64_t target = av_rescale_q(time + origin, ticks, AV_TIME_BASE_Q);
        check(avformat_seek_file(input, -1, INT64_MIN, target, target, AVSEEK_FLAG_BACKWARD), "Seek media file");
        avcodec_flush_buffers(codec);
        av_packet_unref(packet);
        av_frame_unref(frame);
        draining = false;
        key_search = 0;
        seek_target = next_pts = time;
    }
    void check_picture(int ret, const char* action) {
        if (ret < 0 && (hardware || ret == AVERROR_INVALIDDATA) && codec->codec_type == AVMEDIA_TYPE_VIDEO) {
            if (hardware) throw DecodeFailure(action);
            throw BadPicture(action);
        }
        check(ret, action);
    }
    bool decode() {
        av_frame_unref(frame);
        for (;;) {
            int ret = avcodec_receive_frame(codec, frame);
            if (ret == 0) return true;
            if (ret == AVERROR_EOF) return false;
            if (ret != AVERROR(EAGAIN)) check_picture(ret, "Decode frame");
            if (draining) return false;
            do {
                av_packet_unref(packet);
                ret = av_read_frame(input, packet);
            } while (ret >= 0 && packet->stream_index != stream->index);
            if (ret == AVERROR_EOF) {
                draining = true;
                check(avcodec_send_packet(codec, nullptr), "Drain decoder");
            } else {
                if (ret == AVERROR_INVALIDDATA) check_picture(ret, "Damaged media packet");
                check(ret, "Read media packet");
                if (key_search && !(packet->flags & AV_PKT_FLAG_KEY)) {
                    if (!--key_search) throw std::runtime_error("No recovery keyframe in 240 video packets");
                    continue;
                }
                key_search = 0;
                check_picture(avcodec_send_packet(codec, packet), "Send packet to decoder");
            }
        }
    }
    int64_t timestamp(int64_t duration) {
        const int64_t pts = frame->best_effort_timestamp;
        const int64_t time = pts == AV_NOPTS_VALUE ? next_pts : av_rescale_q(pts, stream->time_base, ticks) - origin;
        next_pts = time + duration;
        return time;
    }
};

uint32_t nits(double luminance) {
    return luminance >= 1 && luminance <= 10000 ? uint32_t(std::lround(luminance)) : 0;
}
template<class T> const T* side(const AVFrame* frame, const AVCodecParameters* stream,
                                AVFrameSideDataType frame_type, AVPacketSideDataType packet_type) {
    if (auto f = av_frame_get_side_data(frame, frame_type); f && f->size >= sizeof(T))
        return reinterpret_cast<const T*>(f->data);
    auto p = av_packet_side_data_get(stream->coded_side_data, stream->nb_coded_side_data, packet_type);
    return p && p->size >= sizeof(T) ? reinterpret_cast<const T*>(p->data) : nullptr;
}
void copy_mapping(const AVDOVIMetadata* metadata, DoviMapping& out) {
    const auto& header = *av_dovi_get_header(metadata);
    const auto& color = *av_dovi_get_color(metadata);
    const auto& mapping = *av_dovi_get_mapping(metadata);
    auto invalid = [] { throw BadPicture("Invalid Dolby Vision Profile 5 mapping"); };
    if (header.bl_bit_depth != 10 || header.coef_log2_denom > 32 || !header.disable_residual_flag) invalid();
    const double scale = std::ldexp(1.0, -int(header.coef_log2_denom));
    auto coefficient = [&](AVRational rational, double max_abs) {
        const double v = av_q2d(rational);
        if (!std::isfinite(v) || std::abs(v) > max_abs) invalid();
        return float(v);
    };
    for (int i = 0; i < 9; ++i) {
        out.nonlinear[i] = coefficient(color.ycc_to_rgb_matrix[i], 16);
        out.linear[i] = coefficient(color.rgb_to_lms_matrix[i], 16);
    }
    for (int c = 0; c < 3; ++c) {
        out.offset[c] = coefficient(color.ycc_to_rgb_offset[c], 2);
        const auto& src = mapping.curves[c];
        auto& dst = out.curves[c];
        const int count = int(src.num_pivots) - 1;
        if (count < 1 || count > 8 || src.pivots[count] > 1023) invalid();
        dst.low = src.pivots[0] / 1023.f;
        dst.high = src.pivots[count] / 1023.f;
        dst.pieces = float(count);
        for (int i = 0; i < count; ++i) {
            if (src.pivots[i] >= src.pivots[i+1]) invalid();
            auto& p = dst.piece[i];
            p.pivot = src.pivots[i] / 1023.f;
            if (src.mapping_idc[i] == AV_DOVI_MAPPING_POLYNOMIAL) {
                if (src.poly_order[i] < 1 || src.poly_order[i] > 2) invalid();
                p.constant = float(scale * src.poly_coef[i][0]);
                p.weights[0] = float(scale * src.poly_coef[i][1]);
                if (src.poly_order[i] == 2) p.weights[1] = float(scale * src.poly_coef[i][2]);
            } else if (src.mapping_idc[i] == AV_DOVI_MAPPING_MMR) {
                const int order = src.mmr_order[i];
                if (order < 1 || order > 3) invalid();
                p.order = float(order);
                p.constant = float(scale * src.mmr_constant[i]);
                for (int j = 0; j < order; ++j)
                    for (int k = 0; k < 7; ++k) p.weights[7*j+k] = float(scale * src.mmr_coef[i][j][k]);
            } else invalid();
        }
    }
}
void color_info(Sample& sample, const AVFrame* f, const AVCodecParameters* par) {
    auto& info = sample.info;
    auto trc = f->color_trc == AVCOL_TRC_UNSPECIFIED ? par->color_trc : f->color_trc;
    auto matrix = f->colorspace == AVCOL_SPC_UNSPECIFIED ? par->color_space : f->colorspace;
    auto primaries = f->color_primaries == AVCOL_PRI_UNSPECIFIED ? par->color_primaries : f->color_primaries;
    info.transfer = trc == AVCOL_TRC_SMPTE2084 ? 15 : trc == AVCOL_TRC_ARIB_STD_B67 ? 16 : 0;
    // The GPU color constants use the DXVA matrix and primaries enumerations.
    info.matrix = matrix == AVCOL_SPC_BT2020_NCL || matrix == AVCOL_SPC_BT2020_CL ? 4 :
                  matrix == AVCOL_SPC_BT709 ? 1 : matrix == AVCOL_SPC_BT470BG || matrix == AVCOL_SPC_SMPTE170M ? 2 : 0;
    const auto chroma = f->chroma_location == AVCHROMA_LOC_UNSPECIFIED ? par->chroma_location : f->chroma_location;
    info.chroma_location = chroma > AVCHROMA_LOC_UNSPECIFIED && chroma < AVCHROMA_LOC_NB ? uint32_t(chroma) : 0;
    info.primaries = primaries == AVCOL_PRI_BT2020 ? 9 : primaries == AVCOL_PRI_BT709 ? 2 : 0;
    if (auto hdr = side<AVMasteringDisplayMetadata>(f, par, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA, AV_PKT_DATA_MASTERING_DISPLAY_METADATA))
        if (hdr->has_luminance) info.mastering_peak = nits(av_q2d(hdr->max_luminance));
    if (auto cll = side<AVContentLightMetadata>(f, par, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL, AV_PKT_DATA_CONTENT_LIGHT_LEVEL))
        info.max_cll = nits(cll->MaxCLL);
    if (auto plus = side<AVDynamicHDRPlus>(f, par, AV_FRAME_DATA_DYNAMIC_HDR_PLUS, AV_PKT_DATA_DYNAMIC_HDR10_PLUS)) {
        if (plus->num_windows >= 1 && plus->num_windows <= 3) {
            info.metadata |= 1;
            // Use a conservative envelope for the single global roll-off. Ignore
            // malformed channels and fall back to the brightest reported percentile
            // only when that window has no usable MaxSCL.
            for (unsigned i = 0; i < plus->num_windows; ++i) {
                const auto& w = plus->params[i];
                uint32_t peak = 0;
                for (const auto value : w.maxscl)
                    if (value.den > 0) peak = std::max(peak, nits(10000. * av_q2d(value)));
                if (!peak && w.num_distribution_maxrgb_percentiles <= 15) {
                    for (unsigned j = 0; j < w.num_distribution_maxrgb_percentiles; ++j) {
                        const auto& p = w.distribution_maxrgb[j];
                        if (p.percentage <= 100 && p.percentile.den > 0)
                            peak = std::max(peak, nits(10000. * av_q2d(p.percentile)));
                    }
                }
                info.scene_peak = std::max(info.scene_peak, peak);
            }
        }
    }
    const auto config = av_packet_side_data_get(par->coded_side_data, par->nb_coded_side_data, AV_PKT_DATA_DOVI_CONF);
    const bool profile5 = config && config->size >= sizeof(AVDOVIDecoderConfigurationRecord)
        && reinterpret_cast<const AVDOVIDecoderConfigurationRecord*>(config->data)->dv_profile == 5;
    const auto dv = av_frame_get_side_data(f, AV_FRAME_DATA_DOVI_METADATA);
    if (config || dv || av_frame_get_side_data(f, AV_FRAME_DATA_DOVI_RPU_BUFFER)) info.metadata |= 2;
    if (dv && dv->size >= sizeof(AVDOVIMetadata)) {
        const auto meta = reinterpret_cast<const AVDOVIMetadata*>(dv->data);
        auto valid = [dv](size_t offset, size_t bytes, size_t alignment) {
            return offset >= sizeof(AVDOVIMetadata) && offset <= dv->size &&
                   bytes <= dv->size - offset && offset % alignment == 0;
        };
        if (!valid(meta->header_offset, sizeof(AVDOVIRpuDataHeader), alignof(AVDOVIRpuDataHeader)) ||
            !valid(meta->mapping_offset, sizeof(AVDOVIDataMapping), alignof(AVDOVIDataMapping)) ||
            !valid(meta->color_offset, sizeof(AVDOVIColorMetadata), alignof(AVDOVIColorMetadata))) {
            if (profile5) throw BadPicture("Invalid Dolby Vision metadata layout");
            return;
        }
        const auto header = av_dovi_get_header(meta);
        if (profile5 || (header->vdr_rpu_profile == 0 && header->bl_video_full_range_flag)) {
            info.metadata |= 4;
            info.transfer = 15;
            info.full_range = 1;
            sample.mapping = std::make_unique<DoviMapping>();
            copy_mapping(meta, *sample.mapping);
            info.dovi = sample.mapping.get();
            const double p = std::pow(av_dovi_get_color(meta)->source_max_pq / 4095., 32. / 2523.);
            if (p > 3424. / 4096. && p <= 1.)
                info.mastering_peak = nits(10000. * std::pow((p - 3424. / 4096.) / (2413. / 128. - 2392. / 128. * p), 16384. / 2610.));
        }
    } else if (profile5) throw BadPicture("Missing Dolby Vision Profile 5 mapping");
    if (info.transfer && !info.primaries) info.primaries = 9;
    if (info.transfer && !info.matrix) info.matrix = 4;
}
struct Decoder {
    Track video;
    std::unique_ptr<Track> audio;
    SwsContext* scaler = nullptr;
    SwrContext* mixer = nullptr;
    AVChannelLayout audio_layout{};
    int sample_rate = 0, sample_format = -1;
    int64_t period = 0, duration = 0;
    bool estimated_rate = false;
    bool audio_reset = true;
    uint32_t skipped = 0, resets = 0, fallback = 0;
    int64_t resume = 0, replay_floor = 0;
    bool profile5_seen = false;
    bool enable_video(ID3D12Device* device) {
        const auto par = video.stream->codecpar;
        if (!device || (par->codec_id != AV_CODEC_ID_H264 && par->codec_id != AV_CODEC_ID_HEVC &&
                        par->codec_id != AV_CODEC_ID_AV1)) return false;
        try { video.configure_video(device); }
        catch (const std::runtime_error&) { fallback = 1; return false; }
        return true;
    }
    ~Decoder() {
        sws_freeContext(scaler);
        swr_free(&mixer);
        av_channel_layout_uninit(&audio_layout);
    }
    void open(const char* path) {
        video.open(path, AVMEDIA_TYPE_VIDEO);
        auto fps = av_guess_frame_rate(video.input, video.stream, nullptr);
        if (fps.num > 0 && fps.den > 0) period = av_rescale_q(1, av_inv_q(fps), ticks);
        estimated_rate = period <= 0 || period > ticks.den;
        if (estimated_rate) period = ticks.den / 30;
        if (video.input->duration > 0)
            duration = av_rescale_q(video.input->duration, AV_TIME_BASE_Q, ticks);
        else if (video.stream->duration > 0)
            duration = av_rescale_q(video.stream->duration, video.stream->time_base, ticks);
        if (duration <= 0) throw std::runtime_error("File has no usable duration");
        if (av_find_best_stream(video.input, AVMEDIA_TYPE_AUDIO, -1, -1, nullptr, 0) >= 0) {
            audio = std::make_unique<Track>();
            if (!audio->open(path, AVMEDIA_TYPE_AUDIO)) audio.reset();
        }
    }
    void seek(int64_t pos) {
        video.seek(pos);
        resume = replay_floor = 0;
        if (audio) audio->seek(pos);
        swr_free(&mixer);
        audio_reset = true;
    }
    bool read_video(Sample& sample, VideoBuffer allocate = nullptr, void* owner = nullptr) {
        bool discontinuity = false;
        unsigned bad = 0;
        for (;;) {
            sample.info = {};
            sample.mapping.reset();
            try {
                if (!next_video(sample, allocate, owner)) return false;
                sample.picture.skipped = skipped;
                sample.picture.resets = resets;
                // Picture ABI flags: software recovery (bit 0), estimated rate (bit 1).
                sample.picture.fallback = fallback | (estimated_rate ? 2u : 0u);
                sample.info.discontinuity = discontinuity;
                resume = sample.info.time > 0 && sample.info.time < INT64_MAX ? sample.info.time + 1 : 1;
                replay_floor = 0;
                return true;
            } catch (const DecodeFailure&) {
                if (!video.hardware) throw;
                // Only rewind the video demuxer. Audio has its own cursor and
                // can continue using the original playback clock.
                video.configure_video(nullptr);
                const auto target = std::max(resume, video.seek_target);
                video.seek(target);
                replay_floor = resume;
                fallback = 1;
                discontinuity = true;
            } catch (const BadPicture&) {
                if (++bad > 8) throw;
                ++skipped;
                discontinuity = true;
                if (bad == 3) {
                    if (video.hardware) fallback = 1;
                    video.configure_video(nullptr);
                    video.key_search = 240;
                    ++resets;
                }
            }
        }
    }
    bool next_video(Sample& sample, VideoBuffer allocate, void* owner) {
        while (video.decode()) {
            AVFrame* f = video.frame;
            const int64_t span = f->duration > 0 ? av_rescale_q(f->duration, video.stream->time_base, ticks) : period;
            const int64_t time = video.timestamp(span);
            if (time + span <= video.seek_target || (replay_floor && time < replay_floor)) continue;
            if ((f->flags & AV_FRAME_FLAG_CORRUPT) || f->decode_error_flags)
                throw BadPicture("Corrupt decoded video picture");
            if (f->width < 1 || f->height < 1 || f->width > 16384 || f->height > 16384)
                throw std::runtime_error("Unsupported video dimensions");
            const bool gpu = f->format == AV_PIX_FMT_D3D12;
            if (video.hardware && (!gpu || !f->hw_frames_ctx || !f->data[0]))
                throw DecodeFailure("Decoder did not provide a D3D12 surface");
            const auto source = gpu ? reinterpret_cast<const AVHWFramesContext*>(f->hw_frames_ctx->data)->sw_format
                                    : AVPixelFormat(f->format);
            const auto desc = av_pix_fmt_desc_get(source);
            if (!desc) throw std::runtime_error("Unknown video pixel format");
            auto& info = sample.info;
            info.time = time;
            info.width = (f->width + 1) & ~1;
            info.height = (f->height + 1) & ~1;
            info.period = uint32_t(period);
            info.p010 = desc->comp[0].depth > 8;
            const auto range = f->color_range == AVCOL_RANGE_UNSPECIFIED ? video.stream->codecpar->color_range : f->color_range;
            info.full_range = range == AVCOL_RANGE_JPEG || (desc->flags & AV_PIX_FMT_FLAG_RGB);
            color_info(sample, f, video.stream->codecpar);
            // Untagged elementary streams may identify Profile 5 only via
            // the RPU. Never send a missing mapping into the HDR10 matrix.
            if (info.dovi) profile5_seen = true;
            // HEVC may attach the last parsed DOVI metadata even when the
            // current access unit had no valid RPU. Its raw buffer is per-frame.
            const auto rpu = av_frame_get_side_data(f, AV_FRAME_DATA_DOVI_RPU_BUFFER);
            if (profile5_seen && (!info.dovi || !info.p010 ||
                (video.stream->codecpar->codec_id == AV_CODEC_ID_HEVC && (!rpu || !rpu->size))))
                throw BadPicture("Missing or invalid Dolby Vision Profile 5 picture");
            if (gpu) {
                auto frame = reinterpret_cast<AVD3D12VAFrame*>(f->data[0]);
                if (!frame->texture || !frame->sync_ctx.fence || frame->subresource_index ||
                    (source != AV_PIX_FMT_NV12 && source != AV_PIX_FMT_P010LE) ||
                    f->crop_left || f->crop_top || f->width % 2 || f->height % 2)
                    throw DecodeFailure("Unsupported D3D12 picture layout");
                const auto d = frame->texture->GetDesc();
                if (d.Width < info.width || d.Height < info.height || d.DepthOrArraySize != 1 ||
                    !(d.Flags & D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS) ||
                    (d.Flags & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE) ||
                    d.Format != (info.p010 ? DXGI_FORMAT_P010 : DXGI_FORMAT_NV12))
                    throw DecodeFailure("Unsupported D3D12 texture");
                sample.retained = av_frame_clone(f);
                if (!sample.retained) throw std::bad_alloc();
                sample.picture.texture = frame->texture;
                sample.picture.fence = frame->sync_ctx.fence;
                sample.picture.ready = frame->sync_ctx.fence_value;
                return true;
            }
            const int stride = int(info.width) * (info.p010 ? 2 : 1);
            const size_t luma = size_t(stride) * info.height;
            const size_t capacity = luma + luma / 2 + AV_INPUT_BUFFER_PADDING_SIZE;
            if (!allocate) sample.pixels.resize(capacity);
            auto pixels = allocate ? allocate(owner, capacity) : sample.pixels.data();
            if (!pixels) throw std::bad_alloc();
            uint8_t* dest[4] = {pixels, pixels + luma};
            int strides[4] = {stride, stride};
            scaler = sws_getCachedContext(scaler, f->width, f->height, source, int(info.width), int(info.height),
                info.p010 ? AV_PIX_FMT_P010LE : AV_PIX_FMT_NV12, SWS_BILINEAR, nullptr, nullptr, nullptr);
            if (!scaler) throw std::runtime_error("Could not convert video format");
            const int space = info.matrix == 4 ? SWS_CS_BT2020 : info.matrix == 2 ? SWS_CS_ITU601 : SWS_CS_ITU709;
            const int* coefficients = sws_getCoefficients(space);
            check(sws_setColorspaceDetails(scaler, coefficients, info.full_range, coefficients, info.full_range,
                                           0, 1 << 16, 1 << 16), "Set video range and matrix");
            int rows = sws_scale(scaler, f->data, f->linesize, 0, f->height, dest, strides);
            if (rows != int(info.height)) throw BadPicture("Incomplete decoded video frame");
            info.bytes = uint32_t(luma + luma / 2);
            info.data = pixels;
            return true;
        }
        return false;
    }
    bool read_audio(Sample& sample) {
        while (audio && audio->decode()) {
            AVFrame* f = audio->frame;
            if (f->sample_rate <= 0 || f->sample_rate > 384000 || f->nb_samples <= 0) continue;
            const int64_t span = av_rescale_q(f->nb_samples, AVRational{1, f->sample_rate}, ticks);
            const int64_t time = audio->timestamp(span);
            if (time + span <= audio->seek_target) continue;
            if (!mixer || sample_rate != f->sample_rate || sample_format != f->format ||
                av_channel_layout_compare(&audio_layout, &f->ch_layout)) {
                swr_free(&mixer);
                av_channel_layout_uninit(&audio_layout);
                check(av_channel_layout_copy(&audio_layout, &f->ch_layout), "Read audio channel layout");
                AVChannelLayout stereo = AV_CHANNEL_LAYOUT_STEREO;
                sample_format = f->format;
                sample_rate = f->sample_rate;
                check(swr_alloc_set_opts2(&mixer, &stereo, AV_SAMPLE_FMT_FLT, sample_rate,
                    &audio_layout, AVSampleFormat(sample_format), sample_rate, 0, nullptr), "Configure audio mixer");
                check(swr_init(mixer), "Start audio mixer");
                audio_reset = true;
            }
            const int capacity = swr_get_out_samples(mixer, f->nb_samples);
            check(capacity, "Size audio buffer");
            sample.pcm.resize(size_t(capacity) * 2);
            uint8_t* dst = reinterpret_cast<uint8_t*>(sample.pcm.data());
            const int count = swr_convert(mixer, &dst, capacity, f->extended_data, f->nb_samples);
            check(count, "Convert audio samples");
            if (!count) continue;
            sample.info.time = time;
            sample.info.rate = sample_rate;
            sample.info.bytes = uint32_t(count) * 2 * sizeof(float);
            sample.info.data = dst;
            sample.info.discontinuity = audio_reset;
            audio_reset = false;
            return true;
        }
        return false;
    }
};
} // namespace

#define EXPORT extern "C" __declspec(dllexport)
EXPORT const char* hal_ff_error() { return last_error.c_str(); }
#include "record_mux.h"
// Borrowed strings are copied by the caller before decoding resumes.
struct AudioInfo {
    const char *codec, *language, *title;
    uint32_t rate, channels, selected;
};
EXPORT int hal_ff_next_audio(const Decoder* d, uint32_t start, AudioInfo* info) {
    if (!d->audio) return -1;
    const auto input = d->audio->input;
    for (unsigned i = start; i < input->nb_streams; ++i) {
        const auto stream = input->streams[i];
        const auto par = stream->codecpar;
        if (par->codec_type != AVMEDIA_TYPE_AUDIO || par->sample_rate <= 0 || par->ch_layout.nb_channels <= 0 ||
            !avcodec_find_decoder(par->codec_id)) continue;
        const auto desc = avcodec_descriptor_get(par->codec_id);
        if (desc && (desc->props & AV_CODEC_PROP_ENHANCEMENT)) continue;
        auto tag = [&](const char* key) -> const char* {
            auto entry = av_dict_get(stream->metadata, key, nullptr, 0);
            return entry ? entry->value : nullptr;
        };
        *info = {avcodec_get_name(par->codec_id), tag("language"), tag("title"),
            uint32_t(par->sample_rate), uint32_t(par->ch_layout.nb_channels), uint32_t(stream == d->audio->stream)};
        return stream->index;
    }
    return -1;
}
EXPORT int hal_ff_select_audio(Decoder* d, int stream) {
    return guarded([&] {
        if (!d->audio || stream < 0) throw std::runtime_error("Invalid audio track");
        d->audio->select_stream(AVMEDIA_TYPE_AUDIO, stream);
        swr_free(&d->mixer);
        d->audio_reset = true;
        return 0;
    });
}
EXPORT int hal_ff_open(const char* path, Decoder** decoder, int64_t* duration) {
    return guarded([&] {
        auto d = std::make_unique<Decoder>();
        d->open(path);
        *duration = d->duration;
        *decoder = d.release();
        return (*decoder)->audio ? 1 : 0;
    });
}
EXPORT int hal_ff_enable_d3d12(Decoder* d, ID3D12Device* device) {
    return guarded([&] { return d->enable_video(device) ? 1 : 0; });
}
EXPORT void hal_ff_picture(const Sample* s, Picture* out) { *out = s->picture; }
EXPORT int hal_ff_seek(Decoder* d, int64_t time) {
    return guarded([&] { d->seek(time); return 0; });
}
EXPORT int hal_ff_read(Decoder* d, int audio, Sample** handle, SampleInfo* info) {
    return guarded([&] {
        auto sample = std::make_unique<Sample>();
        if (!(audio ? d->read_audio(*sample) : d->read_video(*sample))) return 0;
        *info = sample->info;
        *handle = sample.release();
        return 1;
    });
}
// The caller owns the pixel storage. The sample still owns the per-frame
// Dolby mapping. Neither allocator ever releases the other runtime's memory.
EXPORT int hal_ff_read_video(Decoder* d, VideoBuffer allocate, void* owner, Sample** handle, SampleInfo* info) {
    return guarded([&] {
        auto sample = std::make_unique<Sample>();
        if (!d->read_video(*sample, allocate, owner)) return 0;
        *info = sample->info;
        *handle = sample.release();
        return 1;
    });
}
EXPORT void hal_ff_free(Sample* sample) { delete sample; }
EXPORT void hal_ff_close(Decoder* decoder) { delete decoder; }

// Chiaki delivers Annex B parameter sets and then one compressed picture
// per callback. Slice threads keep the decoder from buffering future frames.
struct LiveDecoder {
    AVCodecContext* ctx = nullptr;
    AVFrame* frame = av_frame_alloc();
    AVPacket* packet = av_packet_alloc();
    SwsContext* scaler = nullptr;
    ~LiveDecoder() {
        avcodec_free_context(&ctx);
        av_frame_free(&frame);
        av_packet_free(&packet);
        sws_freeContext(scaler);
    }
};
EXPORT int hal_live_open_threads(int hevc, int threads, LiveDecoder** result) {
    return guarded([&] {
        auto d = std::make_unique<LiveDecoder>();
        auto codec = avcodec_find_decoder(hevc ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264);
        if (!codec || !(d->ctx = avcodec_alloc_context3(codec)) || !d->frame || !d->packet)
            throw std::runtime_error("Live decoder unavailable");
        d->ctx->max_pixels = 4096 * 2304;
        // Slice workers share the machine with rendering, audio and input.
        // Keep the existing ceiling while respecting the process CPU budget.
        d->ctx->thread_count = std::clamp(threads, 1, std::clamp(av_cpu_count() / 2, 1, 4));
        d->ctx->thread_type = FF_THREAD_SLICE;
        d->ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
        d->ctx->flags2 |= AV_CODEC_FLAG2_CHUNKS;
        check(avcodec_open2(d->ctx,codec,nullptr),"Open live decoder");
        const int active = d->ctx->thread_count;
        *result = d.release();
        return active;
    });
}
EXPORT int hal_live_open(int hevc, LiveDecoder** result) {
    const int rc = hal_live_open_threads(hevc, 4, result);
    return rc < 0 ? rc : 0;
}
EXPORT int hal_live_decode(LiveDecoder* d, const uint8_t* src, int len, VideoBuffer allocate, void* owner, SampleInfo* info) {
    return guarded([&] {
        av_packet_unref(d->packet);
        check(av_new_packet(d->packet,len),"Allocate compressed picture");
        memcpy(d->packet->data,src,len);
        int rc = avcodec_send_packet(d->ctx,d->packet);
        if (rc == AVERROR_INVALIDDATA) return 0; // recover at the next keyframe
        check(rc,"Send live picture");
        AVFrame* f = d->frame;
        rc = avcodec_receive_frame(d->ctx,f);
        if (rc == AVERROR(EAGAIN) || rc == AVERROR_INVALIDDATA) return 0;
        check(rc,"Receive live picture");
        const int w = f->width, h = f->height;
        if (w <= 0 || h <= 0 || w > 1920 || h > 1080 || (w | h) & 1)
            throw std::runtime_error("Unsupported Remote Play resolution");
        d->scaler = sws_getCachedContext(d->scaler,w,h,AVPixelFormat(f->format),w,h,AV_PIX_FMT_NV12,
            SWS_POINT,nullptr,nullptr,nullptr);
        if (!d->scaler) throw std::runtime_error("Live NV12 conversion unavailable");
        const auto size = w*h*3/2;
        auto* pixels = allocate(owner,size+AV_INPUT_BUFFER_PADDING_SIZE);
        if (!pixels) throw std::bad_alloc();
        uint8_t* dst[] = {pixels,pixels+w*h,nullptr,nullptr};
        int pitches[] = {w,w,0,0};
        if (sws_scale(d->scaler,f->data,f->linesize,0,h,dst,pitches) != h)
            throw std::runtime_error("Incomplete Remote Play picture");
        info->width = w; info->height = h; info->bytes = size;
        info->full_range = f->color_range == AVCOL_RANGE_JPEG;
        return 1;
    });
}
EXPORT void hal_live_close(LiveDecoder* d) { delete d; }
