#include "vfx_super_res.h"

using namespace halcyon::vfx;

namespace {
D3D12_PLACED_SUBRESOURCE_FOOTPRINT footprint(UINT w, UINT h) {
    const UINT pitch = (4 * w + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1) & ~(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
    return {0, {rgba, w, h, 1, pitch}};
}

D3D12_TEXTURE_COPY_LOCATION buffer_location(const SharedBuffer& buffer, D3D12_PLACED_SUBRESOURCE_FOOTPRINT layout) {
    D3D12_TEXTURE_COPY_LOCATION loc{buffer.texture.resource.Get(), D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT};
    loc.PlacedFootprint = layout;
    return loc;
}
}

void VfxSuperRes::initialize(const std::filesystem::path& directory, UINT w, UINT h, UINT out_w, UINT out_h) {
    if (!std::filesystem::is_regular_file(directory / L"nvngx_vsr.dll"))
        throw std::runtime_error("Missing NVIDIA Video Effects High-Bitrate VSR model");
    // VideoSuperRes also uses the legacy default stream. A blocking stream
    // orders that work between our input and output fences.
    initialize_runtime(directory, L"nvVFXVideoSuperRes.dll", CU_STREAM_DEFAULT);
    CurrentContext current(cuda, context);
    src = footprint(w, h);
    dst = footprint(out_w, out_h);
    import_buffer(input, w, h, src.Footprint.RowPitch, false);
    import_buffer(output, out_w, out_h, dst.Footprint.RowPitch, false);
    import_fence(producer, in_semaphore);
    import_fence(completion, out_semaphore);
    checked(create("VideoSuperRes", &effect), "Create High-Bitrate VSR");
    checked(set_stream(effect, "CudaStream", stream), "Bind VSR stream");
    checked(set_image(effect, "SrcImage0", input.image), "Bind VSR input");
    checked(set_image(effect, "DstImage0", output.image), "Bind VSR output");
}

bool VfxSuperRes::matches(UINT w, UINT h, UINT out_w, UINT out_h) const {
    return src.Footprint.Width == w && src.Footprint.Height == h &&
        dst.Footprint.Width == out_w && dst.Footprint.Height == out_h;
}

void VfxSuperRes::set_quality(UINT tier) {
    if (quality == tier) return;
    if (tier < 1 || tier > 4) throw std::runtime_error("Invalid High-Bitrate VSR quality");
    CurrentContext current(cuda, context);
    if (serial) cuda_check(cuda.cuStreamSynchronize_(stream), "Finish previous VSR tier");
    // NVIDIA Video Effects SDK, Video Super Resolution: HighBitrate_Low..Ultra = 16..19.
    checked(set_int(effect, "QualityLevel", 16 + (tier - 1)), "Set High-Bitrate VSR quality");
    checked(load(effect), "Load High-Bitrate VSR model");
    quality = tier;
}

void VfxSuperRes::copy_input(Texture& texture) {
    gpu.transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE);
    gpu.transition(input.texture, D3D12_RESOURCE_STATE_COPY_DEST);
    const auto shared = buffer_location(input, src);
    D3D12_TEXTURE_COPY_LOCATION image{texture.resource.Get(), D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX};
    gpu.list->CopyTextureRegion(&shared, 0, 0, 0, &image, nullptr);
    gpu.transition(input.texture, D3D12_RESOURCE_STATE_COMMON);
}

void VfxSuperRes::run(ID3D12CommandQueue* queue) {
    CurrentContext current(cuda, context);
    check(queue->Signal(producer.Get(), ++serial), "Release VSR input");
    CUDA_EXTERNAL_SEMAPHORE_WAIT_PARAMS wait{};
    wait.params.fence.value = serial;
    cuda_check(cuda.cuWaitExternalSemaphoresAsync_(&in_semaphore, &wait, 1, stream), "Wait for VSR input");
    try {
        checked(Session::run(effect, 1), "Run High-Bitrate VSR");
        CUDA_EXTERNAL_SEMAPHORE_SIGNAL_PARAMS signal{};
        signal.params.fence.value = serial;
        cuda_check(cuda.cuSignalExternalSemaphoresAsync_(&out_semaphore, &signal, 1, stream), "Signal VSR output");
        check(queue->Wait(completion.Get(), serial), "Wait for VSR output");
    } catch (...) {
        cuda.cuStreamSynchronize_(stream);
        throw;
    }
}

void VfxSuperRes::copy_output(Texture& texture) {
    gpu.transition(output.texture, D3D12_RESOURCE_STATE_COPY_SOURCE);
    gpu.transition(texture, D3D12_RESOURCE_STATE_COPY_DEST);
    const auto shared = buffer_location(output, dst);
    D3D12_TEXTURE_COPY_LOCATION image{texture.resource.Get(), D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX};
    gpu.list->CopyTextureRegion(&image, 0, 0, 0, &shared, nullptr);
    gpu.transition(output.texture, D3D12_RESOURCE_STATE_COMMON);
}

VfxSuperRes::~VfxSuperRes() {
    if (!context) return;
    try {
        CurrentContext current(cuda, context);
        if (stream) cuda.cuStreamSynchronize_(stream);
        if (serial) {
            try { gpu.drain(); } catch (...) {}
        }
        if (effect) destroy(effect);
        release_buffer(output);
        release_buffer(input);
        if (out_semaphore) cuda.cuDestroyExternalSemaphore_(out_semaphore);
        if (in_semaphore) cuda.cuDestroyExternalSemaphore_(in_semaphore);
    } catch (...) {}
}
