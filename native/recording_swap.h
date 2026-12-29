#pragma once
#include "gpu.h"
#include <stdexcept>
#include "record_tap.h"

// Tap the XeSS presentation queue before scan-out. Use independent command
// allocators because the SDK can present from its own thread.
class RecordingSwap final : public IDXGISwapChain4 {
    std::atomic<ULONG> refs{1};
    ComPtr<IDXGISwapChain4> inner;
    ComPtr<ID3D12CommandQueue> queue;
    ComPtr<ID3D12Fence> fence;
    struct Picture {
        ComPtr<ID3D12CommandAllocator> allocator;
        ComPtr<ID3D12GraphicsCommandList> list;
    };
    std::array<Picture, 4> fifo;
    const UINT capacity;
    Gpu& gpu;
    Texture snapshot;
    std::shared_ptr<RecordTap> tap;
    std::atomic<UINT> presented{0};
    Event event;

    void copy(Picture& frame) {
        ComPtr<ID3D12Resource> source;
        check(inner->GetBuffer(GetCurrentBackBufferIndex(), IID_PPV_ARGS(&source)), "Get XeSS recording frame");
        check(frame.allocator->Reset(), "Reset XeSS recording allocator");
        auto list = frame.list.Get();
        check(list->Reset(frame.allocator.Get(), nullptr), "Reset XeSS recording list");
        D3D12_RESOURCE_BARRIER barrier{};
        barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        barrier.Transition = {source.Get(), 0, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE};
        list->ResourceBarrier(1, &barrier);
        list->CopyResource(snapshot.resource.Get(),source.Get());
        std::swap(barrier.Transition.StateBefore,barrier.Transition.StateAfter);
        list->ResourceBarrier(1,&barrier);
        barrier.Transition={snapshot.resource.Get(),0,D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE};
        list->ResourceBarrier(1,&barrier);
        ID3D12DescriptorHeap* heaps[]{gpu.view_heap.Get()};
        list->SetDescriptorHeaps(1,heaps);
        tap->submit(list,gpu.gpu(Gpu::hud_proxy+1),source->GetDesc().Format==DXGI_FORMAT_R10G10B10A2_UNORM?1000:0,
                    fence.Get(),UINT64(presented)+1);
        std::swap(barrier.Transition.StateBefore,barrier.Transition.StateAfter);
        list->ResourceBarrier(1,&barrier);
        check(list->Close(), "Finish XeSS recording copy");
        ID3D12CommandList* commands[]{list};
        queue->ExecuteCommandLists(1, commands);
        check(queue->Signal(fence.Get(), UINT64(presented) + 1), "Signal XeSS recording copy");
    }

public:
    RecordingSwap(Gpu& gpu, const DXGI_SWAP_CHAIN_DESC1& desc, UINT factor, IUnknown* device, ComPtr<IDXGISwapChain1> swap)
        : capacity(factor), gpu(gpu), tap(gpu.recording) {
        if (!gpu.window || !tap || !desc.Width || !desc.Height || !desc.BufferCount)
            throw std::invalid_argument("Invalid XeSS recording format");
        snapshot=gpu.texture(desc.Width,desc.Height,desc.Format,D3D12_RESOURCE_FLAG_NONE,D3D12_RESOURCE_STATE_COPY_DEST);
        gpu.srv(snapshot.resource.Get(),desc.Format,Gpu::hud_proxy+1);
        check(device->QueryInterface(IID_PPV_ARGS(&queue)), "Get XeSS output queue");
        check(swap.As(&inner), "Get XeSS recording chain");
        check(gpu.device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)), "Create XeSS recording fence");
        event.reset(CreateEventW(nullptr, FALSE, FALSE, nullptr));
        if (!event.handle) throw std::runtime_error("Create XeSS recording event");
        for (UINT i = 0; i < factor; ++i) {
            auto& frame = fifo.at(i);
            check(gpu.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&frame.allocator)),
                "Create XeSS recording allocator");
            check(gpu.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, frame.allocator.Get(), nullptr,
                IID_PPV_ARGS(&frame.list)), "Create XeSS recording list");
            check(frame.list->Close(), "Initialize XeSS recording list");
        }
    }

    ~RecordingSwap() {
        if (presented && fence->GetCompletedValue()<presented &&
            SUCCEEDED(fence->SetEventOnCompletion(presented,event.handle))) WaitForSingleObject(event.handle,3000);
    }
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** result) override {
        if (!result) return E_POINTER;
        *result = nullptr;
        if (iid != __uuidof(IUnknown) && iid != __uuidof(IDXGIObject) && iid != __uuidof(IDXGIDeviceSubObject)
            && iid != __uuidof(IDXGISwapChain) && iid != __uuidof(IDXGISwapChain1) && iid != __uuidof(IDXGISwapChain2)
            && iid != __uuidof(IDXGISwapChain3) && iid != __uuidof(IDXGISwapChain4)) return E_NOINTERFACE;
        *result = static_cast<IDXGISwapChain4*>(this);
        AddRef();
        return S_OK;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
    ULONG STDMETHODCALLTYPE Release() override { ULONG n = --refs; if (!n) delete this; return n; }
    UINT STDMETHODCALLTYPE GetCurrentBackBufferIndex() override { return inner->GetCurrentBackBufferIndex(); }
    HRESULT STDMETHODCALLTYPE GetLastPresentCount(UINT* count) override { return inner->GetLastPresentCount(count); }
    HRESULT STDMETHODCALLTYPE Present(UINT interval, UINT flags) override {
        if (!(flags & DXGI_PRESENT_TEST) && !tap->failed && tap->available() &&
            (presented<capacity || fence->GetCompletedValue()>UINT64(presented)-capacity)) {
            try {copy(fifo[presented%capacity]);++presented;} catch (...) {tap->failed=true;}
        }
        return inner->Present(interval,flags);
    }
    HRESULT STDMETHODCALLTYPE Present1(UINT interval, UINT flags, const DXGI_PRESENT_PARAMETERS*) override { return Present(interval, flags); }

    // Forward the ordinary DXGI resource, format and device queries.
#define FORWARD(name, args, call) HRESULT STDMETHODCALLTYPE name args override { return inner->name call; }
    FORWARD(SetPrivateData, (REFGUID a, UINT b, const void* c), (a,b,c))
    FORWARD(SetPrivateDataInterface, (REFGUID a, const IUnknown* b), (a,b))
    FORWARD(GetPrivateData, (REFGUID a, UINT* b, void* c), (a,b,c))
    FORWARD(GetParent, (REFIID a, void** b), (a,b))
    FORWARD(GetDevice, (REFIID a, void** b), (a,b))
    FORWARD(GetBuffer, (UINT a, REFIID b, void** c), (a,b,c))
    FORWARD(SetFullscreenState, (BOOL a, IDXGIOutput* b), (a,b))
    FORWARD(GetFullscreenState, (BOOL* a, IDXGIOutput** b), (a,b))
    FORWARD(GetDesc, (DXGI_SWAP_CHAIN_DESC* a), (a))
    FORWARD(ResizeBuffers, (UINT a, UINT b, UINT c, DXGI_FORMAT d, UINT e), (a,b,c,d,e))
    FORWARD(ResizeTarget, (const DXGI_MODE_DESC* a), (a))
    FORWARD(GetContainingOutput, (IDXGIOutput** a), (a))
    FORWARD(GetFrameStatistics, (DXGI_FRAME_STATISTICS* a), (a))
    FORWARD(GetDesc1, (DXGI_SWAP_CHAIN_DESC1* a), (a))
    FORWARD(GetFullscreenDesc, (DXGI_SWAP_CHAIN_FULLSCREEN_DESC* a), (a))
    FORWARD(GetHwnd, (HWND* a), (a))
    FORWARD(GetCoreWindow, (REFIID a, void** b), (a,b))
    BOOL STDMETHODCALLTYPE IsTemporaryMonoSupported() override { return inner->IsTemporaryMonoSupported(); }
    FORWARD(GetRestrictToOutput, (IDXGIOutput** a), (a))
    FORWARD(SetBackgroundColor, (const DXGI_RGBA* a), (a))
    FORWARD(GetBackgroundColor, (DXGI_RGBA* a), (a))
    FORWARD(SetRotation, (DXGI_MODE_ROTATION a), (a))
    FORWARD(GetRotation, (DXGI_MODE_ROTATION* a), (a))
    FORWARD(SetSourceSize, (UINT a, UINT b), (a,b))
    FORWARD(GetSourceSize, (UINT* a, UINT* b), (a,b))
    FORWARD(SetMaximumFrameLatency, (UINT a), (a))
    FORWARD(GetMaximumFrameLatency, (UINT* a), (a))
    HANDLE STDMETHODCALLTYPE GetFrameLatencyWaitableObject() override { return inner->GetFrameLatencyWaitableObject(); }
    FORWARD(SetMatrixTransform, (const DXGI_MATRIX_3X2_F* a), (a))
    FORWARD(GetMatrixTransform, (DXGI_MATRIX_3X2_F* a), (a))
    FORWARD(CheckColorSpaceSupport, (DXGI_COLOR_SPACE_TYPE a, UINT* b), (a,b))
    FORWARD(SetColorSpace1, (DXGI_COLOR_SPACE_TYPE a), (a))
    FORWARD(ResizeBuffers1, (UINT a, UINT b, UINT c, DXGI_FORMAT d, UINT e, const UINT* f, IUnknown* const* g), (a,b,c,d,e,f,g))
    FORWARD(SetHDRMetaData, (DXGI_HDR_METADATA_TYPE a, UINT b, void* c), (a,b,c))
#undef FORWARD
};

// XeSS creates its physical chain on an SDK-owned queue, even when given an
// existing swap chain. Use the factory parameter so the copy runs on that queue.
class RecordingFactory final : public IDXGIFactory6 {
    std::atomic<ULONG> refs{1};
    Gpu& gpu;
    UINT capacity;
public:
    ComPtr<RecordingSwap> sink;
    RecordingFactory(Gpu& gpu, UINT capacity) : gpu(gpu), capacity(capacity) {}
    HWND hwnd() const { return gpu.window; }
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** result) override {
        if (!result) return E_POINTER;
        *result = nullptr;
        if (iid != __uuidof(IUnknown) && iid != __uuidof(IDXGIObject) && iid != __uuidof(IDXGIFactory)
            && iid != __uuidof(IDXGIFactory1) && iid != __uuidof(IDXGIFactory2) && iid != __uuidof(IDXGIFactory3)
            && iid != __uuidof(IDXGIFactory4) && iid != __uuidof(IDXGIFactory5) && iid != __uuidof(IDXGIFactory6)) return E_NOINTERFACE;
        *result = static_cast<IDXGIFactory6*>(this);
        AddRef();
        return S_OK;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
    ULONG STDMETHODCALLTYPE Release() override { ULONG n = --refs; if (!n) delete this; return n; }
    HRESULT STDMETHODCALLTYPE CreateSwapChainForHwnd(IUnknown* device, HWND w, const DXGI_SWAP_CHAIN_DESC1* desc,
        const DXGI_SWAP_CHAIN_FULLSCREEN_DESC* full, IDXGIOutput* monitor, IDXGISwapChain1** result) override {
        if (!result || !desc || w != hwnd()) return E_INVALIDARG;
        *result = nullptr;
        try {
            ComPtr<IDXGISwapChain1> swap;
            check(gpu.factory->CreateSwapChainForHwnd(device, w, desc, full, monitor, &swap), "Create XeSS recording chain");
            sink.Attach(new RecordingSwap(gpu, *desc, capacity, device, swap));
            return sink.CopyTo(result);
        } catch (const GpuError& e) { return e.code; }
          catch (...) { return E_FAIL; }
    }
#define FORWARD(name, args, call) HRESULT STDMETHODCALLTYPE name args override { return gpu.factory->name call; }
    FORWARD(SetPrivateData, (REFGUID a, UINT b, const void* c), (a,b,c))
    FORWARD(SetPrivateDataInterface, (REFGUID a, const IUnknown* b), (a,b))
    FORWARD(GetPrivateData, (REFGUID a, UINT* b, void* c), (a,b,c))
    FORWARD(GetParent, (REFIID a, void** b), (a,b))
    FORWARD(EnumAdapters, (UINT a, IDXGIAdapter** b), (a,b))
    FORWARD(MakeWindowAssociation, (HWND a, UINT b), (a,b))
    FORWARD(GetWindowAssociation, (HWND* a), (a))
    FORWARD(CreateSwapChain, (IUnknown* a, DXGI_SWAP_CHAIN_DESC* b, IDXGISwapChain** c), (a,b,c))
    FORWARD(CreateSoftwareAdapter, (HMODULE a, IDXGIAdapter** b), (a,b))
    FORWARD(EnumAdapters1, (UINT a, IDXGIAdapter1** b), (a,b))
    BOOL STDMETHODCALLTYPE IsCurrent() override { return gpu.factory->IsCurrent(); }
    BOOL STDMETHODCALLTYPE IsWindowedStereoEnabled() override { return gpu.factory->IsWindowedStereoEnabled(); }
    FORWARD(CreateSwapChainForCoreWindow, (IUnknown* a, IUnknown* b, const DXGI_SWAP_CHAIN_DESC1* c, IDXGIOutput* d, IDXGISwapChain1** e), (a,b,c,d,e))
    FORWARD(GetSharedResourceAdapterLuid, (HANDLE a, LUID* b), (a,b))
    FORWARD(RegisterStereoStatusWindow, (HWND a, UINT b, DWORD* c), (a,b,c))
    FORWARD(RegisterStereoStatusEvent, (HANDLE a, DWORD* b), (a,b))
    void STDMETHODCALLTYPE UnregisterStereoStatus(DWORD a) override { gpu.factory->UnregisterStereoStatus(a); }
    FORWARD(RegisterOcclusionStatusWindow, (HWND a, UINT b, DWORD* c), (a,b,c))
    FORWARD(RegisterOcclusionStatusEvent, (HANDLE a, DWORD* b), (a,b))
    void STDMETHODCALLTYPE UnregisterOcclusionStatus(DWORD a) override { gpu.factory->UnregisterOcclusionStatus(a); }
    FORWARD(CreateSwapChainForComposition, (IUnknown* a, const DXGI_SWAP_CHAIN_DESC1* b, IDXGIOutput* c, IDXGISwapChain1** d), (a,b,c,d))
    UINT STDMETHODCALLTYPE GetCreationFlags() override { return gpu.factory->GetCreationFlags(); }
    FORWARD(EnumAdapterByLuid, (LUID a, REFIID b, void** c), (a,b,c))
    FORWARD(EnumWarpAdapter, (REFIID a, void** b), (a,b))
    FORWARD(CheckFeatureSupport, (DXGI_FEATURE a, void* b, UINT c), (a,b,c))
    FORWARD(EnumAdapterByGpuPreference, (UINT a, DXGI_GPU_PREFERENCE b, REFIID c, void** d), (a,b,c,d))
#undef FORWARD
};
