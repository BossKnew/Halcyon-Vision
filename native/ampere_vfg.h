#pragma once

#include <windows.h>
#include <cuda.h>
#include <filesystem>
#include <memory>

bool is_vfg_reference_runtime(const std::filesystem::path& path);

class AmpereVfg {
public:
    AmpereVfg(HMODULE module, HMODULE cuda, const std::filesystem::path& path, CUdevice device);
    ~AmpereVfg();
    AmpereVfg(const AmpereVfg&) = delete;
    AmpereVfg& operator=(const AmpereVfg&) = delete;
    std::string diagnostic() const;

private:
    struct Imports;
    std::unique_ptr<Imports> imports;
};
