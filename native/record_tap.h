#pragma once
#include "gpu.h"
#include "kPackRecording.h"

// Single producer (renderer or physical XeSS Present), single CPU consumer.
// A busy ring skips this submission instead of waiting on a fence in Present.
struct RecordTap {
    struct Entry {
        ComPtr<ID3D12Resource> readback;
        ComPtr<ID3D12Fence> fence;
        UINT64 serial;
        int64_t stamp;
    };
    std::array<Entry,6> frames{};
    std::atomic_uint64_t head{0}, tail{0};
    std::atomic_bool failed{false};
    UINT width,height,stride;
    UINT64 bytes;
    ComPtr<ID3D12RootSignature> root;
    ComPtr<ID3D12PipelineState> pipeline;
    ComPtr<ID3D12Resource> packed;
    RecordTap(Gpu& g,UINT w,UINT h):
        width(w),height(h),stride((w+3)&~3u),bytes(UINT64(stride)*height*3/2) {
        D3D12_DESCRIPTOR_RANGE range{D3D12_DESCRIPTOR_RANGE_TYPE_SRV,1,0,0,0};
        D3D12_ROOT_PARAMETER params[3]{};
        params[0].ParameterType=D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[0].DescriptorTable={1,&range};
        params[1].ParameterType=D3D12_ROOT_PARAMETER_TYPE_UAV;
        params[1].Descriptor={0,0};
        params[2].ParameterType=D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        params[2].Constants={0,0,4};
        const auto sampler=linear_clamp_sampler();
        root=g.signature({3,params,1,&sampler,D3D12_ROOT_SIGNATURE_FLAG_NONE});
        pipeline=g.compute(root.Get(),{kPackRecording,sizeof(kPackRecording)});
        packed=g.buffer(bytes,D3D12_HEAP_TYPE_DEFAULT,D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_HEAP_FLAG_NONE,D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        for(auto& f:frames) f.readback=g.buffer(bytes,D3D12_HEAP_TYPE_READBACK,D3D12_RESOURCE_STATE_COPY_DEST);
    }
    // The session already resolved Original to the monitor (or input) size.
    // Apply enhancement directly at the encoded extent. Only a later aspect
    // change needs fitting. Ignore the even rounding required by NV12.
    std::pair<UINT,UINT> target(const Gpu& g) const {
        const auto fit = g.fitted_video_size(width, height);
        if (fit.first + 2 >= width && fit.second + 2 >= height) return {width,height};
        return fit;
    }
    bool available() const {return head.load()-tail.load()<frames.size();}
    void submit(ID3D12GraphicsCommandList* list,D3D12_GPU_DESCRIPTOR_HANDLE input,UINT peak,
                ID3D12Fence* fence,UINT64 serial) {
        if (!available()) return;
        const auto n=head.load();
        auto& f=frames[n%frames.size()];
        list->SetComputeRootSignature(root.Get());
        list->SetPipelineState(pipeline.Get());
        list->SetComputeRootDescriptorTable(0,input);
        list->SetComputeRootUnorderedAccessView(1,packed->GetGPUVirtualAddress());
        UINT info[]{width,height,stride,peak};
        list->SetComputeRoot32BitConstants(2,4,info,0);
        list->Dispatch((width+31)/32,(height+15)/16,1);
        D3D12_RESOURCE_BARRIER b{};
        b.Type=D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        b.Transition={packed.Get(),0,D3D12_RESOURCE_STATE_UNORDERED_ACCESS,D3D12_RESOURCE_STATE_COPY_SOURCE};
        list->ResourceBarrier(1,&b);
        list->CopyBufferRegion(f.readback.Get(),0,packed.Get(),0,bytes);
        std::swap(b.Transition.StateBefore,b.Transition.StateAfter);
        list->ResourceBarrier(1,&b);
        LARGE_INTEGER qpc{}; QueryPerformanceCounter(&qpc);
        f.stamp=qpc.QuadPart;
        f.fence=fence;
        f.serial=serial;
        head.store(n+1);
    }
    int64_t read(uint8_t* dst, size_t len) {
        if(failed || len!=size_t(width)*height*3/2) return -1;
        const auto n=tail.load();
        if (n==head.load()) return 0;
        auto& f=frames[n%frames.size()];
        const auto completed=f.fence->GetCompletedValue();
        if (completed==UINT64_MAX) return -1;
        if (completed<f.serial) return 0;
        void* src=nullptr; D3D12_RANGE range{0,size_t(bytes)};
        if(FAILED(f.readback->Map(0,&range,&src))) return -1;
        if (stride==width) memcpy(dst,src,len);
        else for(UINT y=0;y<height*3/2;++y)
            memcpy(dst+size_t(y)*width,static_cast<uint8_t*>(src)+size_t(y)*stride,width);
        D3D12_RANGE none{};
        f.readback->Unmap(0,&none);
        auto stamp=f.stamp;
        tail.store(n+1);
        return stamp;
    }
};
