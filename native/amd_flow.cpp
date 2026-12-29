#include "gpu.h"
#include <backend/dx12/ffx_dx12.h>
#include <framegeneration/fsr3/include/ffx_opticalflow.h>
#include <framegeneration/fsr3/internal/ffx_opticalflow_shaderblobs.h>
#include <vector>
#include <stdexcept>
#include "ffx_flow_shaders.h"

FfxErrorCode opticalflowGetPermutationBlobByIndex(FfxOpticalflowPass pass, uint32_t, FfxShaderBlob* output) {
    static constexpr auto shaders = std::array{
        ffx_flow_0, ffx_flow_1, ffx_flow_2, ffx_flow_3, ffx_flow_4, ffx_flow_5, ffx_flow_6,
    };
    *output = shaders.at(static_cast<size_t>(pass))();
    return FFX_OK;
}

namespace {
void checked(FfxErrorCode code, const char* operation) {
    if (code != FFX_OK) throw std::runtime_error(std::string(operation) + " (FidelityFX " + std::to_string(code) + ")");
}

struct AmdFlow {
    std::vector<uint8_t> scratch;
    FfxOpticalflowContext context{};
    bool initialized = false;
    Texture scene;

    ~AmdFlow() {
        if (initialized) ffxOpticalflowContextDestroy(&context);
    }
};
}

extern "C" AmdFlow* hal_amd_flow_create(Gpu* gpu, UINT width, UINT height) {
    auto effect = std::make_unique<AmdFlow>();
    const auto bytes = ffxGetScratchMemorySizeDX12(1);
    effect->scratch.resize(bytes);
    FfxOpticalflowContextDescription description{};
    checked(ffxGetInterfaceDX12(&description.backendInterface, ffxGetDeviceDX12(gpu->device.Get()),
        effect->scratch.data(), bytes, 1), "Create FidelityFX backend");
    description.resolution = {width, height};
    checked(ffxOpticalflowContextCreate(&effect->context, &description), "Create FidelityFX optical flow");
    effect->initialized = true;
    effect->scene = gpu->texture(3, 1, DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    return effect.release();
}

extern "C" void hal_amd_flow_destroy(AmdFlow* flow) { delete flow; }

extern "C" void hal_amd_flow_dispatch(AmdFlow* flow, ID3D12GraphicsCommandList* list,
                                      ID3D12Resource* color, ID3D12Resource* output, bool reset) {
    FfxOpticalflowDispatchDescription description{};
    description.commandList = ffxGetCommandListDX12(list);
    description.color = ffxGetResourceDX12(color, ffxGetResourceDescriptionDX12(color), L"Halcyon optical flow guide");
    description.opticalFlowVector = ffxGetResourceDX12(output, ffxGetResourceDescriptionDX12(output), L"Halcyon block flow", FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    description.opticalFlowSCD = ffxGetResourceDX12(flow->scene.resource.Get(), ffxGetResourceDescriptionDX12(flow->scene.resource.Get()),
        L"Halcyon scene flag", FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    description.reset = reset;
    description.backbufferTransferFunction = FFX_API_BACKBUFFER_TRANSFER_FUNCTION_SRGB;
    description.minMaxLuminance = {0.0f, 100.0f};
    checked(ffxOpticalflowContextDispatch(&flow->context, &description), "Dispatch FidelityFX optical flow");
}
