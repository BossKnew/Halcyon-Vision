// The video2dlssnr MIT bridge owns a single NR module. Its public ABI accepts
// D3D12 resources directly. Add device teardown for a player that can reopen
// files and capture sessions repeatedly within the same process.
#include <nvngx_fwd.cpp>
#include <atomic>
#include <map>
#include <new>
#include <string>
#include <variant>

namespace {
std::atomic_flag in_use = ATOMIC_FLAG_INIT;
// Keep NR parameters private to this feature. Allocating them via the global
// RTX Video NGX session would couple the lifetimes of NR, VSR and TrueHDR.
class Parameters final : public NVSDK_NGX_Parameter {
    using Value = std::variant<unsigned long long, double, void*>;
    std::map<std::string, Value, std::less<>> values;

    template<class T> NVSDK_NGX_Result number(const char* key, T* out) const {
        auto entry = values.find(key);
        if (entry == values.end() || !out) return NVSDK_NGX_Result_FAIL_InvalidParameter;
        if (auto p = std::get_if<double>(&entry->second)) *out = static_cast<T>(*p);
        else if (auto p = std::get_if<unsigned long long>(&entry->second)) *out = static_cast<T>(*p);
        else return NVSDK_NGX_Result_FAIL_InvalidParameter;
        return NVSDK_NGX_Result_Success;
    }
    template<class T> NVSDK_NGX_Result pointer(const char* key, T** out) const {
        auto entry = values.find(key);
        if (entry == values.end() || !out) return NVSDK_NGX_Result_FAIL_InvalidParameter;
        auto p = std::get_if<void*>(&entry->second);
        if (!p) return NVSDK_NGX_Result_FAIL_InvalidParameter;
        *out = static_cast<T*>(*p);
        return NVSDK_NGX_Result_Success;
    }
public:
    void Set(const char* k, unsigned long long v) override { values[k] = v; }
    void Set(const char* k, float v) override { values[k] = double(v); }
    void Set(const char* k, double v) override { values[k] = v; }
    void Set(const char* k, unsigned v) override { values[k] = double(v); }
    void Set(const char* k, int v) override { values[k] = double(v); }
    void Set(const char* k, ID3D11Resource* v) override { values[k] = static_cast<void*>(v); }
    void Set(const char* k, ID3D12Resource* v) override { values[k] = static_cast<void*>(v); }
    void Set(const char* k, void* v) override { values[k] = v; }
    NVSDK_NGX_Result Get(const char* k, unsigned long long* v) const override { return number(k, v); }
    NVSDK_NGX_Result Get(const char* k, float* v) const override { return number(k, v); }
    NVSDK_NGX_Result Get(const char* k, double* v) const override { return number(k, v); }
    NVSDK_NGX_Result Get(const char* k, unsigned* v) const override { return number(k, v); }
    NVSDK_NGX_Result Get(const char* k, int* v) const override { return number(k, v); }
    NVSDK_NGX_Result Get(const char* k, ID3D11Resource** v) const override { return pointer(k, v); }
    NVSDK_NGX_Result Get(const char* k, ID3D12Resource** v) const override { return pointer(k, v); }
    NVSDK_NGX_Result Get(const char* k, void** v) const override { return pointer(k, v); }
    void Reset() override { values.clear(); }
};
}

extern "C" __declspec(dllexport) NVSDK_NGX_Parameter* fwd_parameters() {
    if (in_use.test_and_set()) return nullptr;
    auto* params = new (std::nothrow) Parameters;
    if (!params) in_use.clear();
    return params;
}
extern "C" __declspec(dllexport) void fwd_close(ID3D12Device* device, NVSDK_NGX_Parameter* params) {
    if (g.module) {
        using Shutdown = int (__cdecl*)(ID3D12Device*);
        auto shutdown = reinterpret_cast<Shutdown>(GetProcAddress(g.module, "NVSDK_NGX_D3D12_Shutdown1"));
        if (shutdown && g.initialised) shutdown(device);
        FreeLibrary(g.module);
        g = {};
    }
    delete static_cast<Parameters*>(params);
    in_use.clear();
}
