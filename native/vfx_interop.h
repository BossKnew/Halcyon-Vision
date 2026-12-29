#pragma once

#include "library.h"
#include <cuda.h>
#include <cstring>

namespace halcyon::vfx {
constexpr DXGI_FORMAT rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
constexpr int nv_rgba = 6, nv_u8 = 1;
// NvCVImage pixel and component enums for interleaved packed 10-bit RGB.
constexpr int nv_rgb10a2 = 13, nv_p32 = 11;
constexpr unsigned nv_interleaved = 0, nv_cpu = 0, nv_cuda = 1;

#define CUDA_FUNCTIONS(X) \
    X(cuInit, "cuInit") \
    X(cuDeviceGetCount, "cuDeviceGetCount") \
    X(cuDeviceGet, "cuDeviceGet") \
    X(cuDeviceGetLuid, "cuDeviceGetLuid") \
    X(cuDeviceGetAttribute, "cuDeviceGetAttribute") \
    X(cuDevicePrimaryCtxRetain, "cuDevicePrimaryCtxRetain") \
    X(cuDevicePrimaryCtxRelease, "cuDevicePrimaryCtxRelease_v2") \
    X(cuCtxPushCurrent, "cuCtxPushCurrent_v2") \
    X(cuCtxPopCurrent, "cuCtxPopCurrent_v2") \
    X(cuStreamCreate, "cuStreamCreate") \
    X(cuStreamDestroy, "cuStreamDestroy_v2") \
    X(cuStreamSynchronize, "cuStreamSynchronize") \
    X(cuImportExternalMemory, "cuImportExternalMemory") \
    X(cuExternalMemoryGetMappedBuffer, "cuExternalMemoryGetMappedBuffer") \
    X(cuDestroyExternalMemory, "cuDestroyExternalMemory") \
    X(cuImportExternalSemaphore, "cuImportExternalSemaphore") \
    X(cuDestroyExternalSemaphore, "cuDestroyExternalSemaphore") \
    X(cuWaitExternalSemaphoresAsync, "cuWaitExternalSemaphoresAsync") \
    X(cuSignalExternalSemaphoresAsync, "cuSignalExternalSemaphoresAsync") \
    X(cuMemFree, "cuMemFree_v2")

struct Cuda {
    Library driver;
#define DECLARE(fn, export_name) decltype(&::fn) fn##_ = nullptr;
    CUDA_FUNCTIONS(DECLARE)
#undef DECLARE
    Cuda() {
        driver.load(L"nvcuda.dll", LOAD_LIBRARY_SEARCH_SYSTEM32);
#define RESOLVE(fn, export_name) fn##_ = driver.symbol<decltype(fn##_)>(export_name);
        CUDA_FUNCTIONS(RESOLVE)
#undef RESOLVE
    }
};
#undef CUDA_FUNCTIONS

inline void cuda_check(CUresult result, const char* operation) {
    if (result != CUDA_SUCCESS)
        throw std::runtime_error(std::string(operation) + " (CUDA " + std::to_string(result) + ")");
}

inline CUdevice cuda_device(Cuda& cuda, LUID adapter) {
    cuda_check(cuda.cuInit_(0), "Initialize CUDA");
    int count = 0;
    cuda_check(cuda.cuDeviceGetCount_(&count), "Find CUDA devices");
    for (int index = 0; index < count; ++index) {
        CUdevice candidate = 0;
        char luid[8]{};
        unsigned nodes = 0;
        if (cuda.cuDeviceGet_(&candidate, index) == CUDA_SUCCESS &&
            cuda.cuDeviceGetLuid_(luid, &nodes, candidate) == CUDA_SUCCESS &&
            memcmp(luid, &adapter, sizeof(luid)) == 0) return candidate;
    }
    throw std::runtime_error("CUDA and D3D12 adapters do not match.");
}

struct CurrentContext {
    Cuda& driver;
    CurrentContext(Cuda& cuda, CUcontext context) : driver(cuda) {
        cuda_check(driver.cuCtxPushCurrent_(context), "Select CUDA context");
    }
    ~CurrentContext() {
        CUcontext prior = nullptr;
        driver.cuCtxPopCurrent_(&prior);
    }
};

struct SharedBuffer {
    Texture texture;
    CUexternalMemory memory = nullptr;
    CUdeviceptr pointer = 0;
    void* image = nullptr;
};

// Shared CUDA/D3D12 device and image bindings for NVIDIA Video Effects.
struct Session {
    Gpu& gpu;
    Cuda cuda;
    Library runtime, image_api, effects, core, module;
    CUdevice device = 0;
    CUcontext context = nullptr;
    CUstream stream = nullptr;
    int (*create)(const char*, void**) = nullptr;
    void (*destroy)(void*) = nullptr;
    int (*set_int)(void*, const char*, unsigned) = nullptr;
    int (*set_float)(void*, const char*, float) = nullptr;
    int (*set_image)(void*, const char*, void*) = nullptr;
    int (*set_stream)(void*, const char*, CUstream) = nullptr;
    int (*load)(void*) = nullptr;
    int (*run)(void*, int) = nullptr;
    int (*image_create)(unsigned, unsigned, int, int, unsigned, unsigned, unsigned, void**) = nullptr;
    void (*image_deallocate)(void*) = nullptr;
    void (*image_destroy)(void*) = nullptr;
    int (*image_init)(void*, unsigned, unsigned, int, void*, int, int, unsigned, unsigned) = nullptr;
    const char* (*error_string)(int) = nullptr;

    explicit Session(Gpu& gpu) : gpu(gpu) {}
    ~Session() {
        if (!context) return;
        try {
            CurrentContext current(cuda, context);
            if (stream) cuda.cuStreamDestroy_(stream);
        } catch (...) {}
        cuda.cuDevicePrimaryCtxRelease_(device);
    }

    void checked(int status, const char* operation) {
        if (status != 0) {
            auto text = error_string(status);
            throw std::runtime_error(std::string(operation) + " (NvCV " + std::to_string(status) + "): " + (text ? text : "Unknown"));
        }
    }

    void initialize_runtime(const std::filesystem::path& directory, const wchar_t* feature, unsigned stream_flags) {
        runtime.load(directory / L"cudart64_12.dll");
        image_api.load(directory / L"NVCVImage.dll");
        effects.load(directory / L"nvngxruntime.dll");
        core.load(directory / L"NVVideoEffects.dll");
        module.load(directory / feature);
        create = core.symbol<decltype(create)>("NvVFX_CreateEffect");
        destroy = core.symbol<decltype(destroy)>("NvVFX_DestroyEffect");
        set_int = core.symbol<decltype(set_int)>("NvVFX_SetU32");
        set_float = core.symbol<decltype(set_float)>("NvVFX_SetF32");
        set_image = core.symbol<decltype(set_image)>("NvVFX_SetImage");
        set_stream = core.symbol<decltype(set_stream)>("NvVFX_SetCudaStream");
        load = core.symbol<decltype(load)>("NvVFX_Load");
        run = core.symbol<decltype(run)>("NvVFX_Run");
        image_create = image_api.symbol<decltype(image_create)>("NvCVImage_Create");
        image_deallocate = image_api.symbol<decltype(image_deallocate)>("NvCVImage_Dealloc");
        image_destroy = image_api.symbol<decltype(image_destroy)>("NvCVImage_Destroy");
        image_init = image_api.symbol<decltype(image_init)>("NvCVImage_Init");
        error_string = image_api.symbol<decltype(error_string)>("NvCV_GetErrorStringFromCode");

        device = cuda_device(cuda, gpu.device->GetAdapterLuid());
        cuda_check(cuda.cuDevicePrimaryCtxRetain_(&context, device), "Retain CUDA context");
        CurrentContext current(cuda, context);
        cuda_check(cuda.cuStreamCreate_(&stream, stream_flags), "Create CUDA stream");
    }

    void import_fence(ComPtr<ID3D12Fence>& fence, CUexternalSemaphore& semaphore) {
        check(gpu.device->CreateFence(0, D3D12_FENCE_FLAG_SHARED, IID_PPV_ARGS(&fence)), "Create D3D12/CUDA fence");
        Event share;
        check(gpu.device->CreateSharedHandle(fence.Get(), nullptr, GENERIC_ALL, nullptr, &share.handle), "Share D3D12 fence");
        CUDA_EXTERNAL_SEMAPHORE_HANDLE_DESC desc{};
        desc.type = CU_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE;
        desc.handle.win32.handle = share.handle;
        cuda_check(cuda.cuImportExternalSemaphore_(&semaphore, &desc), "Import D3D12 fence into CUDA");
    }

    void import_buffer(SharedBuffer& buffer, UINT width, UINT height, UINT pitch, bool pq) {
        const UINT64 size = UINT64(pitch) * height;
        buffer.texture.resource = gpu.buffer(size, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON, D3D12_HEAP_FLAG_SHARED,
            pq ? D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS : D3D12_RESOURCE_FLAG_NONE);
        Event share;
        check(gpu.device->CreateSharedHandle(buffer.texture.resource.Get(), nullptr, GENERIC_ALL, nullptr, &share.handle), "Share video effect buffer");
        const auto resource = buffer.texture.resource->GetDesc();
        CUDA_EXTERNAL_MEMORY_HANDLE_DESC desc{};
        desc.type = CU_EXTERNAL_MEMORY_HANDLE_TYPE_D3D12_RESOURCE;
        desc.handle.win32.handle = share.handle;
        desc.size = gpu.device->GetResourceAllocationInfo(0, 1, &resource).SizeInBytes;
        desc.flags = CUDA_EXTERNAL_MEMORY_DEDICATED;
        cuda_check(cuda.cuImportExternalMemory_(&buffer.memory, &desc), "Import video effect buffer into CUDA");
        CUDA_EXTERNAL_MEMORY_BUFFER_DESC view{};
        view.size = size;
        cuda_check(cuda.cuExternalMemoryGetMappedBuffer_(&buffer.pointer, buffer.memory, &view), "Map CUDA video effect buffer");
        const int pixel = pq ? nv_rgb10a2 : nv_rgba;
        const int component = pq ? nv_p32 : nv_u8;
        checked(image_create(1, 1, pixel, component, nv_interleaved, nv_cpu, 1, &buffer.image), "Create NvCVImage");
        image_deallocate(buffer.image);
        checked(image_init(buffer.image, width, height, int(pitch), reinterpret_cast<void*>(buffer.pointer), pixel, component, nv_interleaved, nv_cuda), "Map NvCVImage");
    }

    void release_buffer(SharedBuffer& buffer) {
        if (buffer.image) image_destroy(buffer.image);
        if (buffer.pointer) cuda.cuMemFree_(buffer.pointer);
        if (buffer.memory) cuda.cuDestroyExternalMemory_(buffer.memory);
        buffer = {};
    }
};
}
