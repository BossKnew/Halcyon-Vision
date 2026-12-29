// SM86 VFG compatibility follows the GPU target adaptation in
// RTX30-Broadcast-FrameGen 1.0.0 (Copyright (c) 2026, MIT).
// The original MIT notice ships in licenses/RTX30-Broadcast-FrameGen.txt.
#include "ampere_vfg.h"

#include "runtime_hash.h"
#include <array>
#include <atomic>
#include <cstring>
#include <stdexcept>
#include <vector>

namespace {
constexpr std::array<unsigned char, 32> vfg_sha256{
    0x27, 0x0c, 0xf4, 0xff, 0xf9, 0x32, 0x99, 0x08, 0xf9, 0x77, 0x0d, 0x30, 0x6c, 0xb5, 0x1b, 0x91,
    0x0e, 0xe0, 0x43, 0x23, 0xaf, 0x55, 0x20, 0xcd, 0x02, 0xa9, 0x8a, 0x2e, 0x22, 0xab, 0xa7, 0x95,
};

bool supported_module(const std::filesystem::path& path) {
    return runtime_matches(path, 207321712, vfg_sha256);
}

struct Device {
    CUdevice device = 0;
    decltype(&cuDeviceGetAttribute) attribute = nullptr;
    decltype(&cuModuleLoadData) load_kernel = nullptr;
    decltype(&cuCtxGetDevice) context_device = nullptr;
};

// The renderer owns one VFG session. These functions are bound exclusively to
// the pinned VFG module while the session owns its CUDA context.
Device selected;
std::atomic<unsigned> architecture_queries = 0, kernel_loads = 0, retargeted = 0;
std::atomic<int> kernel_status = CUDA_SUCCESS;
std::atomic<uint32_t> kernel_header = 0;
std::atomic<uint64_t> kernel_payload = 0, kernel_region = 0;
std::atomic<int> kernel_context = CUDA_SUCCESS;

template<class T>
T read(const unsigned char* data) {
    T value{};
    memcpy(&value, data, sizeof(value));
    return value;
}

template<class T>
void write(unsigned char* data, T value) {
    memcpy(data, &value, sizeof(value));
}

CUresult CUDAAPI vfg_attribute(int* value, CUdevice_attribute attribute, CUdevice device) {
    const auto result = selected.attribute(value, attribute, device);
    if (result == CUDA_SUCCESS && device == selected.device && attribute == CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MINOR && *value == 6) {
        *value = 9;
        ++architecture_queries;
    }
    return result;
}

CUresult CUDAAPI vfg_kernel(CUmodule* module, const void* image) {
    CUdevice device = 0;
    ++kernel_loads;
    const auto original = [&] {
        const auto result = selected.load_kernel(module, image);
        kernel_status = result;
        return result;
    };
    kernel_context = selected.context_device(&device);
    if (!image || kernel_context != CUDA_SUCCESS || device != selected.device)
        return original();

    const auto* bytes = static_cast<const unsigned char*>(image);
    MEMORY_BASIC_INFORMATION region{};
    if (!VirtualQuery(bytes, &region, sizeof(region)) || region.State != MEM_COMMIT
        || (region.Protect & (PAGE_NOACCESS | PAGE_GUARD))) return original();
    const size_t available = region.RegionSize - (bytes - static_cast<const unsigned char*>(region.BaseAddress));
    kernel_region = available;
    if (available < 16) return original();
    kernel_header = read<uint32_t>(bytes);
    if (kernel_header != 0xba55ed50) return original();
    const auto payload = read<uint64_t>(bytes + 8);
    kernel_payload = payload;
    if (payload > 32ULL * 1024 * 1024 - 16) return original();

    try {
        std::vector<unsigned char> copy(16 + payload);
        SIZE_T copied = 0;
        // Read a private copy across adjacent readable mappings.
        if (!ReadProcessMemory(GetCurrentProcess(), bytes, copy.data(), copy.size(), &copied) || copied != copy.size())
            return original();
        for (size_t offset = 16; offset + 64 <= copy.size(); ++offset) {
            auto* entry = copy.data() + offset;
            if (read<uint16_t>(entry) == 2 && read<uint16_t>(entry + 4) == 64
                && read<uint32_t>(entry + 28) == 89) {
                write<uint32_t>(entry + 28, 86);
            }
            if (read<uint32_t>(entry) == 0x464c457f && entry[4] == 2
                && read<uint16_t>(entry + 18) == 190 && (read<uint32_t>(entry + 48) & 0xff) == 89) {
                write<uint32_t>(entry + 48, 0x00560556);
            }
        }
        ++retargeted;
        const auto result = selected.load_kernel(module, copy.data());
        if (result != CUDA_SUCCESS) kernel_status = result;
        return result;
    } catch (const std::bad_alloc&) {
        return CUDA_ERROR_OUT_OF_MEMORY;
    }
}

bool replace(ULONG_PTR* slot, ULONG_PTR value) noexcept {
    DWORD prior = 0;
    if (!VirtualProtect(slot, sizeof(*slot), PAGE_READWRITE, &prior)) return false;
    *slot = value;
    DWORD unused = 0;
    VirtualProtect(slot, sizeof(*slot), prior, &unused);
    return true;
}
}

bool is_vfg_reference_runtime(const std::filesystem::path& path) { return supported_module(path); }

struct AmpereVfg::Imports {
    ULONG_PTR* attribute = nullptr;
    ULONG_PTR* kernel = nullptr;
    ULONG_PTR original_attribute = 0;
    ULONG_PTR original_kernel = 0;

    ~Imports() {
        if (original_attribute) replace(attribute, original_attribute);
        if (original_kernel) replace(kernel, original_kernel);
    }
};

AmpereVfg::AmpereVfg(HMODULE module, HMODULE driver, const std::filesystem::path& path, CUdevice device)
    : imports(std::make_unique<Imports>()) {
    if (!supported_module(path)) throw std::runtime_error("The NVIDIA VFG runtime does not match the RTX 30 compatibility version.");
    const auto base = reinterpret_cast<unsigned char*>(module);
    const auto dos = reinterpret_cast<const IMAGE_DOS_HEADER*>(base);
    const auto nt = reinterpret_cast<const IMAGE_NT_HEADERS64*>(base + dos->e_lfanew);
    const auto directory = nt->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT];
    auto* library = reinterpret_cast<const IMAGE_IMPORT_DESCRIPTOR*>(base + directory.VirtualAddress);
    for (size_t index = 0; index < directory.Size / sizeof(*library) && library[index].Name; ++index) {
        const auto name = reinterpret_cast<const char*>(base + library[index].Name);
        if (_stricmp(name, "nvcuda.dll") != 0 || !library[index].OriginalFirstThunk) continue;
        auto source = reinterpret_cast<const IMAGE_THUNK_DATA64*>(base + library[index].OriginalFirstThunk);
        auto target = reinterpret_cast<IMAGE_THUNK_DATA64*>(base + library[index].FirstThunk);
        for (; source->u1.AddressOfData; ++source, ++target) {
            if (IMAGE_SNAP_BY_ORDINAL64(source->u1.Ordinal)) continue;
            const auto symbol = reinterpret_cast<const IMAGE_IMPORT_BY_NAME*>(base + source->u1.AddressOfData);
            if (strcmp(symbol->Name, "cuDeviceGetAttribute") == 0)
                imports->attribute = &target->u1.Function;
            if (strcmp(symbol->Name, "cuModuleLoadData") == 0)
                imports->kernel = &target->u1.Function;
        }
        break;
    }
    selected = {
        device,
        reinterpret_cast<decltype(selected.attribute)>(GetProcAddress(driver, "cuDeviceGetAttribute")),
        reinterpret_cast<decltype(selected.load_kernel)>(GetProcAddress(driver, "cuModuleLoadData")),
        reinterpret_cast<decltype(selected.context_device)>(GetProcAddress(driver, "cuCtxGetDevice")),
    };
    architecture_queries = kernel_loads = retargeted = 0;
    kernel_header = kernel_payload = kernel_region = 0;
    kernel_context = CUDA_SUCCESS;
    kernel_status = CUDA_SUCCESS;
    if (!imports->attribute || !imports->kernel || !selected.attribute || !selected.load_kernel || !selected.context_device
        || *imports->attribute != reinterpret_cast<ULONG_PTR>(selected.attribute)
        || *imports->kernel != reinterpret_cast<ULONG_PTR>(selected.load_kernel))
        throw std::runtime_error("The RTX 30 compatibility imports could not be verified.");
    if (!replace(imports->attribute, reinterpret_cast<ULONG_PTR>(vfg_attribute)))
        throw std::runtime_error("Could not configure the RTX 30 VFG device target.");
    imports->original_attribute = reinterpret_cast<ULONG_PTR>(selected.attribute);
    if (!replace(imports->kernel, reinterpret_cast<ULONG_PTR>(vfg_kernel)))
        throw std::runtime_error("Could not configure the RTX 30 VFG kernel target.");
    imports->original_kernel = reinterpret_cast<ULONG_PTR>(selected.load_kernel);
}

AmpereVfg::~AmpereVfg() = default;

std::string AmpereVfg::diagnostic() const {
    return "SM86 VFG target queries " + std::to_string(architecture_queries.load())
        + ", kernel loads " + std::to_string(kernel_loads.load())
        + ", retargeted " + std::to_string(retargeted.load())
        + ", CUDA status " + std::to_string(kernel_status.load())
        + ", kernel context " + std::to_string(kernel_context.load())
        + ", header " + std::to_string(kernel_header.load())
        + ", payload " + std::to_string(kernel_payload.load())
        + ", mapped " + std::to_string(kernel_region.load());
}
