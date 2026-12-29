#include "vfg_graph.h"
#include "ampere_vfg.h"
#include "kPackPq.h"
#include "kUnpackPq.h"

#include <string_view>

namespace {
using namespace halcyon::vfx;

// Function pointers stay valid while the interop object owns the SDK libraries.
// The Rust submission thread owns the effect and keeps this CUDA context current.
struct EffectApi {
    decltype(Session::create) create;
    decltype(Session::destroy) destroy;
    decltype(Session::set_int) set_int;
    decltype(Session::set_float) set_float;
    decltype(Session::set_image) set_image;
    decltype(Session::set_stream) set_stream;
    decltype(Session::load) load;
    decltype(Session::error_string) error_string;
    CUstream stream;
    void* images[3];
};

struct Vfg : Session {
    std::unique_ptr<AmpereVfg> ampere;
    ComPtr<ID3D12Fence> input_fence, output_fence;
    FenceEvent ready;
    CUexternalSemaphore input = nullptr, output = nullptr;
    bool used_queue = false, warmed_up = false;
    UINT width, height, quality, pitch;
    std::unique_ptr<VfgPairGraph> graph;
    std::string cache_error;
    const bool pq;
    ComPtr<ID3D12RootSignature> pack_root;
    ComPtr<ID3D12PipelineState> pack, unpack;
    UINT source_peak = 1000;
    bool scene_light = false;
    std::array<SharedBuffer, 5> buffers;
    UINT bound_output = 0;
    std::array<CUevent, 3> begin_event{}, end_event{};
    decltype(&::cuEventRecord) record_event = nullptr;
    decltype(&::cuEventElapsedTime) elapsed_time = nullptr;
    decltype(&::cuEventDestroy) destroy_event = nullptr;

    Vfg(Gpu& gpu, UINT width, UINT height, UINT quality, bool hdr)
        : Session(gpu), width(width), height(height), quality(quality),
          pitch((width * 4 + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1) & ~(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1)), pq(hdr) {}

    ~Vfg() {
        if (!context) return;
        try {
            CurrentContext current(cuda, context);
            if (stream) cuda.cuStreamSynchronize_(stream);
            if (used_queue) {
                try { gpu.drain(); } catch (...) {}
            }
            for (auto event : begin_event) if (event) destroy_event(event);
            for (auto event : end_event) if (event) destroy_event(event);
            graph.reset();
            ampere.reset();
            for (auto& buffer : buffers) release_buffer(buffer);
            if (input) cuda.cuDestroyExternalSemaphore_(input);
            if (output) cuda.cuDestroyExternalSemaphore_(output);
        } catch (...) {}
    }

    void initialize(const std::filesystem::path& directory, bool time_inference) {
        if (pq) {
            D3D12_DESCRIPTOR_RANGE read{D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 0, 0, 0};
            D3D12_ROOT_PARAMETER params[3]{};
            params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
            params[0].DescriptorTable = {1, &read};
            params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV;
            params[1].Descriptor = {0, 0};
            params[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
            params[2].Constants = {0, 0, 3};
            pack_root = gpu.signature({3, params, 0, nullptr, D3D12_ROOT_SIGNATURE_FLAG_NONE});
            pack = gpu.compute(pack_root.Get(), {kPackPq, sizeof(kPackPq)});
            unpack = gpu.compute(gpu.convert_root.Get(), {kUnpackPq, sizeof(kUnpackPq)});
        }
        initialize_runtime(directory, L"nvVFXVideoFrameGeneration.dll", CU_STREAM_NON_BLOCKING);
        CurrentContext current(cuda, context);
        int major = 0, minor = 0;
        cuda_check(cuda.cuDeviceGetAttribute_(&major, CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MAJOR, device), "Read CUDA architecture");
        cuda_check(cuda.cuDeviceGetAttribute_(&minor, CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MINOR, device), "Read CUDA architecture revision");
        DXGI_ADAPTER_DESC1 adapter_description{};
        check(gpu.adapter->GetDesc1(&adapter_description), "Read NVIDIA adapter properties");
        if (major == 8 && minor == 6 && std::wstring_view(adapter_description.Description).find(L"RTX 30") != std::wstring_view::npos) {
            ampere = std::make_unique<AmpereVfg>(module.handle, cuda.driver.handle, directory / L"nvVFXVideoFrameGeneration.dll", device);
        }

        if (quality != 0 && !ampere && !is_vfg_reference_runtime(directory / L"nvVFXVideoFrameGeneration.dll"))
            cache_error = "Unverified NVIDIA model runtime";
        import_fence(input_fence, input);
        import_fence(output_fence, output);
        for (UINT i = 0; i < 3; ++i) import_buffer(buffers[i], width, height, pitch, pq);

        if (!time_inference) return;
        const auto create_event = cuda.driver.symbol<decltype(&::cuEventCreate)>("cuEventCreate");
        record_event = cuda.driver.symbol<decltype(record_event)>("cuEventRecord");
        elapsed_time = cuda.driver.symbol<decltype(elapsed_time)>("cuEventElapsedTime");
        destroy_event = cuda.driver.symbol<decltype(destroy_event)>("cuEventDestroy_v2");
        for (UINT i = 0; i < begin_event.size(); ++i) {
            cuda_check(create_event(&begin_event[i], CU_EVENT_DEFAULT), "Create VFG start timer");
            cuda_check(create_event(&end_event[i], CU_EVENT_DEFAULT), "Create VFG end timer");
        }
    }

    D3D12_TEXTURE_COPY_LOCATION footprint(SharedBuffer& buffer) const {
        D3D12_TEXTURE_COPY_LOCATION result{};
        result.pResource = buffer.texture.resource.Get();
        result.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        result.PlacedFootprint.Footprint = {rgba, width, height, 1, pitch};
        return result;
    }

    void bind_output(void* effect, UINT index) {
        if (bound_output == index) return;
        auto& target = buffers[2 + index];
        if (!target.image) import_buffer(target, width, height, pitch, pq);
        checked(set_image(effect, "DstImage0", target.image), "Select VFG output buffer");
        bound_output = index;
    }

    void dispatch_conversion() {
        const UINT dims[]{width, height, pitch};
        gpu.list->SetComputeRoot32BitConstants(2, 3, dims, 0);
        gpu.list->Dispatch((width + 15) / 16, (height + 7) / 8, 1);
    }

    void copy_input(UINT slot, SharedBuffer& buffer) {
        auto& src = gpu.generation_input(slot);
        if (pq) {
            // Pack the original directly into CUDA's pitched shared buffer.
            gpu.transition(src, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
            gpu.transition(buffer.texture, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            gpu.list->SetComputeRootSignature(pack_root.Get());
            gpu.list->SetPipelineState(pack.Get());
            gpu.list->SetComputeRootDescriptorTable(0, gpu.gpu(gpu.generation_view(slot)));
            gpu.list->SetComputeRootUnorderedAccessView(1, buffer.texture.resource->GetGPUVirtualAddress());
            dispatch_conversion();
            gpu.transition(buffer.texture, D3D12_RESOURCE_STATE_COMMON);
            return;
        }
        gpu.transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE);
        gpu.transition(buffer.texture, D3D12_RESOURCE_STATE_COPY_DEST);
        D3D12_TEXTURE_COPY_LOCATION location{};
        location.pResource = src.resource.Get();
        location.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        auto destination = footprint(buffer);
        gpu.list->CopyTextureRegion(&destination, 0, 0, 0, &location, nullptr);
        gpu.transition(buffer.texture, D3D12_RESOURCE_STATE_COMMON);
        gpu.transition(src, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    }

    void prepare(UINT previous, UINT next, UINT previous_buffer, UINT copies, uint64_t ticket) {
        if (pq != (gpu.transfer != 0) || width != gpu.width || height != gpu.height)
            throw std::runtime_error("VFG input format changed");
        source_peak = gpu.slots[previous].source_peak;
        scene_light = gpu.slots[previous].scene_light;
        if (copies) {
            gpu.begin();
            if (copies & 1) copy_input(previous, buffers[previous_buffer]);
            if (copies & 2) copy_input(next, buffers[1 - previous_buffer]);
            const auto copied = gpu.end();
            if (copies & 1) gpu.slots[previous].fence = copied;
            if (copies & 2) gpu.slots[next].fence = copied;
        }
        used_queue = true;
        // Also orders the preceding copy out of the single SDK destination.
        check(gpu.queue->Signal(input_fence.Get(), ticket), "Release VFG images to CUDA");
    }

    UINT collect(UINT output_index, UINT previous, UINT next, float phase, float* gpu_ms) {
        if (gpu_ms && end_event[output_index]) {
            CurrentContext current(cuda, context);
            cuda_check(elapsed_time(gpu_ms, begin_event[output_index], end_event[output_index]), "Read VFG stream time");
        }
        const UINT slot = gpu.reserve();
        try { gpu.begin(); } catch (...) { gpu.release(slot); throw; }
        auto& destination = gpu.generated_target(next, slot);
        auto& source = buffers[2 + output_index];
        gpu.slots[slot].source_peak = source_peak;
        gpu.slots[slot].scene_light = scene_light;
        if (pq) {
            gpu.transition(destination, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            gpu.transition(source.texture, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            gpu.list->SetComputeRootSignature(gpu.convert_root.Get());
            gpu.list->SetPipelineState(unpack.Get());
            gpu.list->SetComputeRootShaderResourceView(0, source.texture.resource->GetGPUVirtualAddress());
            gpu.list->SetComputeRootDescriptorTable(1, gpu.gpu(gpu.generated_view(next, slot) + 1));
            dispatch_conversion();
        } else {
            gpu.transition(destination, D3D12_RESOURCE_STATE_COPY_DEST);
            gpu.transition(source.texture, D3D12_RESOURCE_STATE_COPY_SOURCE);
            D3D12_TEXTURE_COPY_LOCATION dst{};
            dst.pResource = destination.resource.Get();
            dst.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
            const auto src = footprint(source);
            gpu.list->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
        }
        gpu.transition(source.texture, D3D12_RESOURCE_STATE_COMMON);
        gpu.transition(destination, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
        const bool restored = gpu.restore_hud(previous, next, slot, phase);
        const auto complete = gpu.end();
        if (restored) gpu.slots[previous].fence = gpu.slots[next].fence = complete;
        gpu.slots[slot].fence = complete;
        return slot;
    }
};
}

bool vfg_device_available(LUID adapter) noexcept {
    try {
        halcyon::vfx::Cuda cuda;
        halcyon::vfx::cuda_device(cuda, adapter);
        return true;
    } catch (...) { return false; }
}

extern "C" Vfg* hal_vfg_create(Gpu* device, const wchar_t* path, UINT width, UINT height, UINT quality, UINT hdr, UINT time_inference) {
    Vfg* result = nullptr;
    command([&] {
        auto session = std::make_unique<Vfg>(*device, width, height, quality, hdr != 0);
        session->initialize(path, time_inference != 0);
        result = session.release();
    });
    return result;
}

extern "C" void hal_vfg_destroy(Vfg* session) { delete session; }

extern "C" int hal_vfg_enter(Vfg* session, EffectApi* api) {
    return command([&] {
        cuda_check(session->cuda.cuCtxPushCurrent_(session->context), "Select CUDA context on VFG worker");
        *api = {session->create, session->destroy, session->set_int, session->set_float, session->set_image,
            session->set_stream, session->load, session->error_string, session->stream,
            {session->buffers[0].image, session->buffers[1].image, session->buffers[2].image}};
    });
}
extern "C" void hal_vfg_leave(Vfg* session) {
    CUcontext popped = nullptr;
    session->cuda.cuCtxPopCurrent_(&popped);
}
extern "C" void hal_vfg_sync(Vfg* session) {
    session->cuda.cuStreamSynchronize_(session->stream);
    session->graph.reset();  // Release executables before their SDK effect.
}
extern "C" int hal_vfg_run_effect(Vfg* session, void* effect, UINT previous, UINT multiplier, UINT index, UINT grid, UINT reuse, UINT continues, UINT output_index, UINT* reused) {
    return command([&] {
        *reused = 0;
        if (multiplier && session->warmed_up && session->cache_error.empty()) {
            try {
                if (!session->graph) session->graph = std::make_unique<VfgPairGraph>(session->cuda.driver);
                // The captured output addresses are stable for the lifetime of the effect.
                const bool adjacent = session->graph->run(*session, effect, session->quality, previous, multiplier, index, grid, reuse != 0, continues != 0,
                    [&] { session->bind_output(effect, output_index); });
                *reused = adjacent ? 2 : reuse;
                return;
            } catch (const std::exception& error) {
                session->cache_error = error.what();
            }
        }
        if (session->graph) session->graph->invalidate();
        session->bind_output(effect, output_index);
        session->checked(session->run(effect, 1), "Run NVIDIA VFG");
        session->warmed_up = true;
    });
}
extern "C" const char* hal_vfg_cache_error(Vfg* session) { return session->cache_error.c_str(); }
extern "C" const char* hal_vfg_adapter_detail(Vfg* session) {
    gpu_error = session->ampere ? session->ampere->diagnostic() : "";
    return gpu_error.c_str();
}
extern "C" int hal_vfg_prepare(Vfg* session, UINT previous, UINT next, UINT previous_buffer, UINT copies, uint64_t ticket) {
    return command([&] { session->prepare(previous, next, previous_buffer, copies, ticket); });
}
extern "C" int hal_vfg_begin_run(Vfg* session, uint64_t input_ticket, UINT output_index) {
    return command([&] {
        if (output_index >= session->begin_event.size()) throw std::runtime_error("Invalid VFG output index");
        if (input_ticket) {
            CUDA_EXTERNAL_SEMAPHORE_WAIT_PARAMS wait{};
            wait.params.fence.value = input_ticket;
            cuda_check(session->cuda.cuWaitExternalSemaphoresAsync_(&session->input, &wait, 1, session->stream), "Wait for VFG inputs");
        }
        if (auto event = session->begin_event[output_index])
            cuda_check(session->record_event(event, session->stream), "Start VFG timer");
    });
}
extern "C" int hal_vfg_end_run(Vfg* session, uint64_t ticket, UINT output_index) {
    return command([&] {
        if (auto event = session->end_event[output_index])
            cuda_check(session->record_event(event, session->stream), "Stop VFG timer");
        CUDA_EXTERNAL_SEMAPHORE_SIGNAL_PARAMS signal{};
        signal.params.fence.value = ticket;
        cuda_check(session->cuda.cuSignalExternalSemaphoresAsync_(&session->output, &signal, 1, session->stream), "Release VFG output");
    });
}
extern "C" void hal_vfg_fail(Vfg* session, uint64_t ticket) { session->output_fence->Signal(ticket); }
extern "C" int hal_vfg_done(Vfg* session, uint64_t ticket) { return session->output_fence->GetCompletedValue() >= ticket; }
extern "C" HANDLE hal_vfg_ready_event(Vfg* session, uint64_t ticket) { return session->ready.pending(session->output_fence.Get(), ticket); }
extern "C" int hal_vfg_collect(Vfg* session, UINT output_index, UINT previous, UINT next, float phase, UINT* slot, float* gpu_ms) {
    return command([&] { *slot = session->collect(output_index, previous, next, phase, gpu_ms); });
}
