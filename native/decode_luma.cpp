#include "gpu.h"
#include "kDecodeLuma.h"
#include <cstring>

// Optional scene detection runs on the file decoder thread, one picture
// ahead of playout. Only a sparse 8-bit grid crosses to the CPU (14,400
// bytes for UHD). The playback renderer never waits for this readback.
namespace {
struct LumaSampler {
    ComPtr<ID3D12Device> device;
    ComPtr<ID3D12CommandQueue> queue;
    ComPtr<ID3D12CommandAllocator> allocator;
    ComPtr<ID3D12GraphicsCommandList> list;
    ComPtr<ID3D12Fence> fence;
    ComPtr<ID3D12DescriptorHeap> view;
    ComPtr<ID3D12RootSignature> root;
    ComPtr<ID3D12PipelineState> pipeline;
    ComPtr<ID3D12Resource> samples, readback;
    UINT64 completed = 0;

    explicit LumaSampler(ID3D12Resource* plane) {
        check(plane->GetDevice(IID_PPV_ARGS(&device)), "Get luma sampler device");
        D3D12_COMMAND_QUEUE_DESC q{D3D12_COMMAND_LIST_TYPE_COMPUTE};
        check(device->CreateCommandQueue(&q, IID_PPV_ARGS(&queue)), "Create luma queue");
        check(device->CreateCommandAllocator(q.Type, IID_PPV_ARGS(&allocator)), "Create luma allocator");
        check(device->CreateCommandList(0, q.Type, allocator.Get(), nullptr, IID_PPV_ARGS(&list)), "Create luma list");
        check(list->Close(), "Close luma list");
        check(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)), "Create luma fence");
        D3D12_DESCRIPTOR_HEAP_DESC heap{D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 1, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE};
        check(device->CreateDescriptorHeap(&heap, IID_PPV_ARGS(&view)), "Create luma view");
        D3D12_DESCRIPTOR_RANGE srv{D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 0, 0, 0};
        D3D12_ROOT_PARAMETER p[3]{};
        p[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        p[0].DescriptorTable = {1, &srv};
        p[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV;
        p[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        p[2].Constants = {0, 0, 3};
        D3D12_ROOT_SIGNATURE_DESC layout{3, p};
        ComPtr<ID3DBlob> blob;
        check(D3D12SerializeRootSignature(&layout, D3D_ROOT_SIGNATURE_VERSION_1, &blob, nullptr), "Serialize luma signature");
        check(device->CreateRootSignature(0, blob->GetBufferPointer(), blob->GetBufferSize(), IID_PPV_ARGS(&root)), "Create luma signature");
        D3D12_COMPUTE_PIPELINE_STATE_DESC desc{};
        desc.pRootSignature = root.Get();
        desc.CS = {kDecodeLuma, sizeof(kDecodeLuma)};
        check(device->CreateComputePipelineState(&desc, IID_PPV_ARGS(&pipeline)), "Create luma pipeline");
    }
    void sample(const DecodedPlanes& plane, UINT columns, UINT count, uint8_t* output) {
        const UINT bytes = (count + 3) & ~3u;
        if (!samples || samples->GetDesc().Width < bytes) {
            D3D12_HEAP_PROPERTIES h{D3D12_HEAP_TYPE_DEFAULT, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_MEMORY_POOL_UNKNOWN, 1, 1};
            D3D12_RESOURCE_DESC d{D3D12_RESOURCE_DIMENSION_BUFFER, 0, bytes, 1, 1, 1, DXGI_FORMAT_UNKNOWN, {1, 0},
                D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS};
            check(device->CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_COMMON, nullptr,
                IID_PPV_ARGS(samples.ReleaseAndGetAddressOf())), "Create luma samples");
            h.Type = D3D12_HEAP_TYPE_READBACK;
            d.Flags = D3D12_RESOURCE_FLAG_NONE;
            check(device->CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_COPY_DEST, nullptr,
                IID_PPV_ARGS(readback.ReleaseAndGetAddressOf())), "Create luma readback");
        }
        const bool p010 = plane.texture->GetDesc().Format == DXGI_FORMAT_P010;
        D3D12_SHADER_RESOURCE_VIEW_DESC y{};
        y.Format = p010 ? DXGI_FORMAT_R16_UINT : DXGI_FORMAT_R8_UINT;
        y.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
        y.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        y.Texture2D.MipLevels = 1;
        device->CreateShaderResourceView(plane.texture, &y, view->GetCPUDescriptorHandleForHeapStart());
        check(allocator->Reset(), "Reset luma allocator");
        check(list->Reset(allocator.Get(), pipeline.Get()), "Reset luma list");
        list->SetComputeRootSignature(root.Get());
        ID3D12DescriptorHeap* heaps[] = {view.Get()};
        list->SetDescriptorHeaps(1, heaps);
        list->SetComputeRootDescriptorTable(0, view->GetGPUDescriptorHandleForHeapStart());
        list->SetComputeRootUnorderedAccessView(1, samples->GetGPUVirtualAddress());
        const UINT params[]{columns, count, p010 ? 8u : 0u};
        list->SetComputeRoot32BitConstants(2, 3, params, 0);
        list->Dispatch((count + 255) / 256, 1, 1);
        D3D12_RESOURCE_BARRIER barrier{};
        barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        barrier.Transition = {samples.Get(), 0, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE};
        list->ResourceBarrier(1, &barrier);
        list->CopyBufferRegion(readback.Get(), 0, samples.Get(), 0, bytes);
        check(list->Close(), "Record luma grid");
        check(queue->Wait(plane.fence, plane.ready), "Wait for luma plane");
        ID3D12CommandList* commands[]{list.Get()};
        queue->ExecuteCommandLists(1, commands);
        check(queue->Signal(fence.Get(), ++completed), "Signal luma grid");
        check(fence->SetEventOnCompletion(completed, nullptr), "Finish luma grid");
        void* mapped = nullptr;
        D3D12_RANGE range{0, count};
        check(readback->Map(0, &range, &mapped), "Map luma samples");
        std::memcpy(output, mapped, count);
        D3D12_RANGE written{0, 0};
        readback->Unmap(0, &written);
    }
};
}

extern "C" int hal_sample_luma(LumaSampler** sampler, const DecodedPlanes* plane, UINT columns, UINT count, uint8_t* output) {
    return command([&] {
        if (!*sampler) *sampler = new LumaSampler(plane->texture);
        (*sampler)->sample(*plane, columns, count, output);
    });
}
extern "C" void hal_free_luma(LumaSampler* sampler) { delete sampler; }
