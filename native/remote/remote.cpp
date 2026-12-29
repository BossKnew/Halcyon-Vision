// SPDX-License-Identifier: LicenseRef-AGPL-3.0-only-OpenSSL
// Halcyon Remote Play. One request per process over inherited anonymous pipes.
// No command-line credentials, inherited console, network listener or log file.
#include "loss.h"
#include <chiaki/session.h>
#include <chiaki/opusdecoder.h>
#include <SDL3/SDL.h>
#include <windows.h>
#include <atomic>
#include <iostream>
#include <mutex>
#include <sstream>
#include <string>
#include <fcntl.h>
#include <io.h>

namespace {
ChiakiLog quiet{};
std::atomic<int> result{0};
std::atomic<int> rumble{-1};
std::atomic<bool> blocked{false};
std::atomic<bool> pin_requested{false};
std::mutex output;
std::atomic<bool> stereo{false};
bool hevc = false, timed_video = false, report_loss = false;
std::atomic<unsigned> recovery_flags{0};
std::atomic<uint32_t> latest_loss{UINT32_MAX};
std::atomic<int64_t> last_video{0};
int64_t video_tick = 0;
LossFeedback feedback;

// Versioned prefix for the local pipe only. Both processes share the QPC
// epoch. The timestamp is taken before waiting on the audio writer.
struct VideoTiming {
    uint8_t version, recovered;
    uint16_t reserved;
    uint32_t lost;
    uint64_t received_qpc;
};
static_assert(sizeof(VideoTiming) == 16);
std::string passcode;
ChiakiSession session{};

bool packet(char kind, const void *bytes, size_t length, const VideoTiming *timing = nullptr) {
    if (!length || length > 8*1024*1024) return false;
    std::lock_guard guard(output);
    uint32_t size = static_cast<uint32_t>(length + (timing ? sizeof(*timing) : 0));
    if (fputc(kind,stdout) == EOF || fwrite(&size,4,1,stdout) != 1 ||
        (timing && fwrite(timing,sizeof(*timing),1,stdout) != 1) ||
        fwrite(bytes,1,length,stdout) != length || fflush(stdout)) {
        result = 1;
        return false;
    }
    return true;
}

void registered(ChiakiRegistEvent *event, void*) {
    auto *host = event->registered_host;
    if (event->type != CHIAKI_REGIST_EVENT_TYPE_FINISHED_SUCCESS || !host) return;
    fwrite(host->rp_regist_key,1,16,stdout);
    fwrite(host->rp_key,1,16,stdout);
    result = 1;
}

void on_event(ChiakiEvent *event, void*) {
    switch (event->type) {
        case CHIAKI_EVENT_LOGIN_PIN_REQUEST:
            // chiaki delivers this callback while holding its state mutex.
            // Its PIN setter acquires that mutex, so run it on the input thread.
            if (passcode.size() == 4 && !event->login_pin_request.pin_incorrect)
                pin_requested = true;
            else result = 5;
            break;
        case CHIAKI_EVENT_QUIT:
            if (!result) result = chiaki_quit_reason_is_error(event->quit.reason) ? 4 : 1;
            break;
        case CHIAKI_EVENT_RUMBLE:
            rumble = event->rumble.left * 256 + event->rumble.right;
            break;
        default: break;
    }
}

void controller(SDL_Gamepad *pad, int deadzone) {
    ChiakiControllerState state;
    chiaki_controller_state_set_idle(&state);
    if (pad) {
        // In ChiakiControllerButton bit order.
        constexpr SDL_GamepadButton buttons[] = {
            SDL_GAMEPAD_BUTTON_SOUTH, SDL_GAMEPAD_BUTTON_EAST, SDL_GAMEPAD_BUTTON_WEST, SDL_GAMEPAD_BUTTON_NORTH,
            SDL_GAMEPAD_BUTTON_DPAD_LEFT, SDL_GAMEPAD_BUTTON_DPAD_RIGHT, SDL_GAMEPAD_BUTTON_DPAD_UP, SDL_GAMEPAD_BUTTON_DPAD_DOWN,
            SDL_GAMEPAD_BUTTON_LEFT_SHOULDER, SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER,
            SDL_GAMEPAD_BUTTON_LEFT_STICK, SDL_GAMEPAD_BUTTON_RIGHT_STICK, SDL_GAMEPAD_BUTTON_START, SDL_GAMEPAD_BUTTON_BACK,
            SDL_GAMEPAD_BUTTON_TOUCHPAD, SDL_GAMEPAD_BUTTON_GUIDE
        };
        for (int n=0; n<16; ++n) if (SDL_GetGamepadButton(pad,buttons[n])) state.buttons |= 1u << n;
        auto axis = [=](SDL_GamepadAxis a) -> int16_t {
            int v = SDL_GetGamepadAxis(pad,a);
            return abs(v) <= deadzone ? 0 : v;
        };
        state.left_x = axis(SDL_GAMEPAD_AXIS_LEFTX);
        state.left_y = axis(SDL_GAMEPAD_AXIS_LEFTY);
        state.right_x = axis(SDL_GAMEPAD_AXIS_RIGHTX);
        state.right_y = axis(SDL_GAMEPAD_AXIS_RIGHTY);
        state.l2_state = SDL_GetGamepadAxis(pad,SDL_GAMEPAD_AXIS_LEFT_TRIGGER) >> 7;
        state.r2_state = SDL_GetGamepadAxis(pad,SDL_GAMEPAD_AXIS_RIGHT_TRIGGER) >> 7;
        int power = rumble.exchange(-1);
        if (power >= 0) SDL_RumbleGamepad(pad,(power >> 8)*257,(power & 255)*257,180);
    }
    chiaki_session_set_controller_state(&session,&state);
}

int stream(std::istringstream& input, const std::string& host, bool ps5) {
    int quality, fps, kbps, pad_mode, codec;
    if (!(input >> quality >> fps >> kbps >> codec >> pad_mode >> passcode) ||
        quality < 1 || quality > 4 || (fps != 30 && fps != 60) || kbps < 0 || kbps > 80000 ||
        codec < 0 || codec > int(ps5) || pad_mode < 0 || pad_mode > 3 || (passcode != "-" && (passcode.size() != 4 ||
        passcode.find_first_not_of("0123456789") != std::string::npos))) return 4;
    std::string extension;
    timed_video = (input >> extension) && extension == "timing-v1";
    report_loss = timed_video && (input >> extension) && extension == "loss-v1";
    LARGE_INTEGER hz{};
    QueryPerformanceFrequency(&hz);
    video_tick = hz.QuadPart / fps;
    ChiakiConnectInfo info{};
    info.ps5 = ps5;
    info.host = host.c_str();
    if (!std::cin.read(info.regist_key,16) || !std::cin.read(reinterpret_cast<char*>(info.morning),16)) return 4;
    chiaki_connect_video_profile_preset(&info.video_profile,static_cast<ChiakiVideoResolutionPreset>(quality),
        static_cast<ChiakiVideoFPSPreset>(fps));
    if (kbps) info.video_profile.bitrate = kbps;
    hevc = ps5 && codec == 1;
    if (hevc) info.video_profile.codec = CHIAKI_CODEC_H265;
    info.packet_loss_max = 0.05;
    info.video_profile_auto_downgrade = true;
    info.enable_idr_on_fec_failure = true;
    if (chiaki_session_init(&session,&info,&quiet) != CHIAKI_ERR_SUCCESS) return 4;
    ChiakiOpusDecoder opus{};
    chiaki_opus_decoder_init(&opus,&quiet);
    chiaki_opus_decoder_set_cb(&opus,
        [](uint32_t ch,uint32_t rate,void*) { stereo = ch == 2 && rate == 48000; },
        [](int16_t* pcm,size_t frames,void*) { if (stereo && !blocked) packet('A',pcm,frames*4); },nullptr);
    ChiakiAudioSink sink{};
    chiaki_opus_decoder_get_sink(&opus,&sink);
    chiaki_session_set_audio_sink(&session,&sink);
    ChiakiCtrlDisplaySink display{nullptr,[](void*,bool off) {
        blocked = off;
        if (off) packet('B',"1",1);
    }};
    chiaki_session_ctrl_set_display_sink(&session,&display);
    chiaki_session_set_event_cb(&session,on_event,nullptr);
    chiaki_session_set_video_sample_cb(&session,[](uint8_t* data,size_t size,int32_t lost,bool recovered,void*) {
        if (blocked) return true;
        if (!timed_video) return packet(hevc ? 'H' : 'V',data,size);
        LARGE_INTEGER now{};
        QueryPerformanceCounter(&now);
        if (report_loss) {
            const auto previous = last_video.exchange(now.QuadPart);
            const bool gap = previous && now.QuadPart - previous > video_tick * 3 / 2;
            recovery_flags.fetch_or((lost > 0 || gap ? 1u : 0u) | (recovered ? 2u : 0u));
            // Never hold chiaki's congestion lock on stdout or a blocked player.
            const auto sample = latest_loss.exchange(UINT32_MAX);
            if (sample != UINT32_MAX && !packet('L', &sample, sizeof(sample))) return false;
        }
        const VideoTiming timing{1, uint8_t(recovered), 0, lost > 0 ? uint32_t(lost) : 0u, uint64_t(now.QuadPart)};
        return packet(hevc ? 'h' : 'v',data,size,&timing);
    },nullptr);
    if (chiaki_session_start(&session) != CHIAKI_ERR_SUCCESS) {
        chiaki_session_fini(&session);
        chiaki_opus_decoder_fini(&opus);
        return 4;
    }
    SDL_SetHint(SDL_HINT_JOYSTICK_ALLOW_BACKGROUND_EVENTS,"1");
    bool gamepads = pad_mode && SDL_Init(SDL_INIT_GAMEPAD);
    SDL_Gamepad *pad = nullptr;
    ULONGLONG next = 0;
    DWORD available;
    while (!result && PeekNamedPipe(GetStdHandle(STD_INPUT_HANDLE),nullptr,0,nullptr,&available,nullptr) && !available) {
        if (pin_requested.exchange(false) && chiaki_session_set_login_pin(
                &session,reinterpret_cast<const uint8_t*>(passcode.data()),4) != CHIAKI_ERR_SUCCESS)
            result = 5;
        if (gamepads) {
            SDL_Event event;
            while (SDL_PollEvent(&event)) {}
            if (pad && !SDL_GamepadConnected(pad)) {
                SDL_CloseGamepad(pad);
                pad = nullptr;
                controller(nullptr,0);
            }
            if (!pad && GetTickCount64() >= next) {
                next = GetTickCount64() + 1000;
                int count = 0;
                SDL_JoystickID *ids = SDL_GetGamepads(&count);
                int index = pad_mode == 3 ? 1 : 0;
                if (count > index) pad = SDL_OpenGamepad(ids[index]);
                SDL_free(ids);
            }
            if (pad) controller(pad,pad_mode == 2 ? 3932 : 0);
        }
        Sleep(gamepads ? 4 : 30);
    }
    if (pad) SDL_CloseGamepad(pad);
    if (gamepads) SDL_Quit();
    chiaki_session_stop(&session);
    chiaki_session_join(&session);
    chiaki_session_fini(&session);
    chiaki_opus_decoder_fini(&opus);
    return result > 1 ? result.load() : 0;
}
}

extern "C" uint64_t halcyon_report_loss(uint64_t total, uint64_t lost, double cap) {
    if (!report_loss) return std::min(lost, uint64_t(total * cap));
    const auto flags = recovery_flags.exchange(0);
    const auto reported = feedback.update(total, lost, cap, flags & 1, flags & 2);
    if (total) {
        const auto points = [total](uint64_t n) { return uint32_t(n * 10000 / total); };
        latest_loss.store(points(lost) | (points(reported) << 16));
    }
    return reported;
}

int main() try {
    _setmode(_fileno(stdin),_O_BINARY);
    _setmode(_fileno(stdout),_O_BINARY);
    std::string line, action, host;
    if (!std::getline(std::cin,line) || line.size() > 4096) return 2;
    std::istringstream input(line);
    input >> action;
    int model;
    if (!(input >> model >> host) || (model != 4 && model != 5)) return 4;
    IN_ADDR address{};
    if (InetPtonA(AF_INET,host.c_str(),&address) != 1) return 4;
    const auto& ip = address.S_un.S_un_b;
    if (ip.s_b1 != 10 && !(ip.s_b1 == 172 && ip.s_b2 >= 16 && ip.s_b2 < 32) &&
        !(ip.s_b1 == 192 && ip.s_b2 == 168)) return 4;
    if (chiaki_lib_init() != CHIAKI_ERR_SUCCESS) return 4;
    chiaki_log_init(&quiet,0,nullptr,nullptr);
    if (action == "stream") return stream(input,host,model == 5);
    if (action != "pair") return 3;
    uint64_t account;
    ChiakiRegistInfo info{};
    if (!(input >> account >> info.pin) || !account || info.pin >= 100000000) return 3;
    info.host = host.c_str();
    info.target = model == 5 ? CHIAKI_TARGET_PS5_1 : CHIAKI_TARGET_PS4_10;
    memcpy(info.psn_account_id,&account,8); // little endian
    ChiakiRegist registration{};
    if (chiaki_regist_start(&registration,&quiet,&info,registered,nullptr) != CHIAKI_ERR_SUCCESS) return 3;
    chiaki_regist_fini(&registration);
    return result ? 0 : 3;
} catch (...) { return 2; }
