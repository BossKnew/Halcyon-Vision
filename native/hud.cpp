#include "gpu.h"
#include "kHudDetect.h"
#include "kHudRails.h"
#include "kHudChanges.h"
#include "kHudStabilize.h"
#include "kHudSeparate.h"
#include "kHudProxyMask.h"
#include "kHudRestore.h"
#include "kHudBackdrop.h"
#include "kHudForeground.h"

namespace {
const auto readState = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
constexpr auto writeState = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
// Keep in step with Hud::flags. Dynamic detection can work without static lock.
constexpr UINT marks = 7, dynamicHud = 8, antiFlicker = 16;

void initialize(Gpu& gpu) {
    D3D12_DESCRIPTOR_RANGE views[6]{};
    D3D12_ROOT_PARAMETER params[7]{};
    for (UINT i = 0; i < 6; ++i) {
        views[i] = {i < 4 ? D3D12_DESCRIPTOR_RANGE_TYPE_SRV : D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                    1, i < 4 ? i : i - 4, 0, 0};
        params[i].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[i].DescriptorTable = {1, &views[i]};
    }
    params[6].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    params[6].Constants = {0, 0, 6};
    gpu.hud_root = gpu.signature({7, params, 0, nullptr, D3D12_ROOT_SIGNATURE_FLAG_NONE});
}

// Pipeline creation can take several frame intervals on a cold driver cache.
// It needs no source textures, swap chain or input dimensions.
void preparePipelines(Gpu& gpu, UINT modes, bool proxy) {
    if (!modes || (modes & ~(marks | dynamicHud | antiFlicker)))
        throw GpuError{E_INVALIDARG, "Invalid HUD modes"};
    if (!gpu.hud_root) initialize(gpu);
    auto prepare = [&](auto& pipeline, const auto& code) {
        if (!pipeline) pipeline = gpu.compute(gpu.hud_root.Get(), {code, sizeof(code)});
    };
    if (modes & marks) prepare(gpu.hud_detect, kHudDetect);
    if (modes & dynamicHud) {
        prepare(gpu.hud_rails, kHudRails);
        prepare(gpu.hud_changes, kHudChanges);
    }
    if (proxy) {
        prepare(gpu.hud_proxy_mask, kHudProxyMask);
    } else {
        if (modes & (marks | dynamicHud)) {
            prepare(gpu.hud_separate, kHudSeparate);
            prepare(gpu.hud_restore, kHudRestore);
        }
        if (modes & antiFlicker) prepare(gpu.hud_stabilize, kHudStabilize);
    }
}

void dispatch(Gpu& gpu, ID3D12PipelineState* pipeline, UINT modes, bool history, float phase,
              std::array<UINT, 6> views, UINT scale = 1) {
    auto* cmd = gpu.list.Get();
    cmd->SetComputeRootSignature(gpu.hud_root.Get());
    cmd->SetPipelineState(pipeline);
    for (UINT i = 0; i < views.size(); ++i) {
        if (views[i] != UINT_MAX) cmd->SetComputeRootDescriptorTable(i, gpu.gpu(views[i]));
    }
    struct Options { UINT width, height, modes, history; float phase; UINT pq; };
    const Options options{gpu.width, gpu.height, modes, UINT(history), phase, UINT(gpu.transfer != 0)};
    cmd->SetComputeRoot32BitConstants(6, 6, &options, 0);
    const UINT dx = 16 * scale, dy = 8 * scale;
    cmd->Dispatch((gpu.width + dx - 1) / dx, (gpu.height + dy - 1) / dy, 1);
}
}

// Only the current source's descriptors can be populated here. reserve() has
// already checked the previous user's fence. The scratch UAV is queue-ordered.
void Gpu::prepare_hud(UINT previous, UINT current, UINT modes) {
    hud_retire_after = 0;
    preparePipelines(*this, modes, proxy);
    auto ensure = [&](Texture& dst, DXGI_FORMAT format, UINT view, UINT scale = 1) {
        if (dst.resource && dst.resource->GetDesc().Format == format) return;
        dst = texture((width + scale - 1) / scale, (height + scale - 1) / scale, format,
                      D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        srv(dst.resource.Get(), format, view);
        uav(dst.resource.Get(), format, view + 1);
    };
    const UINT view = hud_view + current * 4;
    auto& slot = slots[current];
    slot.stabilize = !proxy && (modes & antiFlicker);
    if (slot.stabilize) {
        ensure(synthesis, slot.color.resource->GetDesc().Format, synthesis_view);
        // A texture-only request needs no masks, history, or extra source submission.
        if (!(modes & (marks | dynamicHud))) return;
    }
    if (modes & dynamicHud) {
        ensure(rail_map, DXGI_FORMAT_R8G8B8A8_UNORM, rail_view, 4);
        ensure(change_map, DXGI_FORMAT_R8G8_UNORM, change_view, 4);
    }
    if (modes & marks) ensure(hud_evidence, DXGI_FORMAT_R8_UNORM, hud_scratch);
    ensure(slot.hud_state, proxy ? DXGI_FORMAT_R8G8B8A8_UNORM : DXGI_FORMAT_R8G8_UNORM, view);
    if (!proxy) ensure(slot.hud_base, slot.color.resource->GetDesc().Format, view + 2);

    const bool history = slots[previous].has_hud;
    const UINT a = image_view(previous), b = image_view(current);
    const UINT prior = history ? hud_view + previous * 4 : a;
    begin_source();
    transition(image(previous), readState);
    transition(image(current), readState);
    if (modes & dynamicHud) {
        transition(rail_map, writeState);
        dispatch(*this, hud_rails.Get(), modes, false, 0, {a, b, UINT_MAX, UINT_MAX, rail_view + 1, UINT_MAX}, 4);
        transition(rail_map, readState);
        transition(change_map, writeState);
        dispatch(*this, hud_changes.Get(), modes, false, 0, {UINT_MAX, UINT_MAX, rail_view, UINT_MAX, change_view + 1, UINT_MAX}, 4);
        transition(change_map, readState);
    }
    if (modes & marks) {
        transition(hud_evidence, writeState);
        dispatch(*this, hud_detect.Get(), modes, history, 0, {a, b, prior, UINT_MAX, hud_scratch + 1, UINT_MAX});
        transition(hud_evidence, readState);
    }
    transition(slot.hud_state, writeState);
    if (!proxy) transition(slot.hud_base, writeState);
    dispatch(*this, proxy ? hud_proxy_mask.Get() : hud_separate.Get(), modes, history, 0,
             {a, b, (modes & marks) ? hud_scratch : b, (modes & dynamicHud) ? change_view : b,
              proxy ? UINT_MAX : view + 3, view + 1});
    transition(slot.hud_state, readState);
    if (!proxy) transition(slot.hud_base, readState);
    slots[previous].fence = slot.fence = end();
    slot.has_hud = true;
    slot.has_base = !proxy;
}

// Recorded in the generator's existing command list, before display effects.
// No readback, extra present or CPU wait. Real output textures stay untouched.
bool Gpu::restore_hud(UINT previous, UINT current, UINT output, float phase) {
    auto& dst = slots[output].color;
    if (slots[current].stabilize) {
        transition(generation_input(previous), readState);
        transition(generation_input(current), readState);
        transition(synthesis, readState);
        transition(dst, writeState);
        dispatch(*this, hud_stabilize.Get(), 0, false, phase,
                 {generation_view(previous), generation_view(current), synthesis_view, UINT_MAX, output * 2 + 1, UINT_MAX});
        if (!slots[current].has_base) {
            transition(dst, readState);
            return true;
        }
        uav_barrier(dst.resource.Get());
    }
    if (!slots[current].has_base) return false;
    const bool history = slots[previous].has_hud;
    const UINT a = image_view(previous), b = image_view(current);
    transition(image(previous), readState);
    transition(image(current), readState);
    transition(dst, writeState);
    dispatch(*this, hud_restore.Get(), 0, history, phase,
             {a, b, history ? hud_view + previous * 4 : a, hud_view + current * 4, output * 2 + 1, UINT_MAX});
    transition(dst, readState);
    return true;
}

void Gpu::prepare_hud_layers(OverlayLayers& layers) {
    if (layers.background.resource) return;
    const auto desc = layers.hudless.resource->GetDesc();
    layers.foreground_ps = blit_pipeline(desc.Format, {kHudForeground, sizeof(kHudForeground)});
    layers.background_ps = blit_pipeline(desc.Format, {kHudBackdrop, sizeof(kHudBackdrop)});
    layers.background = texture(UINT(desc.Width), desc.Height, desc.Format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
    layers.background_target = rtv(UINT(back_buffers.size()) + 3);
    device->CreateRenderTargetView(layers.background.resource.Get(), nullptr, layers.background_target);
    srv(layers.hudless.resource.Get(), desc.Format, hud_proxy);
}

void Gpu::reclaim_hud() {
    hud_retire_after = 0;
    hud_evidence = {};
    rail_map = {};
    change_map = {};
    synthesis = {};
    for (auto& slot : slots) {
        slot.hud_state = {};
        slot.hud_base = {};
    }
}

// The engine has dropped old pairs. No new work can reference the masks.
// Let the last submitted commands finish without stalling the playback thread.
extern "C" void hal_gpu_retire_hud(Gpu* gpu) {
    for (auto& slot : gpu->slots) slot.has_hud = slot.has_base = slot.stabilize = false;
    gpu->hud_retire_after = gpu->submitted;
    if (gpu->fence->GetCompletedValue() >= gpu->hud_retire_after) gpu->reclaim_hud();
}

extern "C" int hal_gpu_prepare_hud(Gpu* gpu, UINT modes, UINT proxy) {
    return command([&] { preparePipelines(*gpu, modes, proxy != 0); });
}

extern "C" int hal_gpu_hud(Gpu* gpu, UINT previous, UINT current, UINT modes) {
    return command([&] {
        if (previous >= Gpu::slot_count || current >= Gpu::slot_count || previous == current)
            throw GpuError{E_INVALIDARG, "Invalid HUD input"};
        gpu->prepare_hud(previous, current, modes);
    });
}
