#pragma once

#include "gpu.h"
#include <filesystem>
#include <stdexcept>

struct Library {
    HMODULE handle = nullptr;
    Library() = default;
    Library(const Library&) = delete;
    Library& operator=(const Library&) = delete;
    ~Library() { if (handle) FreeLibrary(handle); }

    void load(const std::filesystem::path& path, DWORD flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR |
              LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) {
        handle = LoadLibraryExW(path.c_str(), nullptr, flags);
        if (!handle) {
            throw std::runtime_error("Could not load " + path.filename().string() + " (" + std::to_string(GetLastError()) + ")");
        }
    }

    template<class Fn>
    Fn symbol(const char* name) const {
        auto address = GetProcAddress(handle, name);
        if (!address) throw std::runtime_error(std::string("Missing SDK entry point ") + name);
        return reinterpret_cast<Fn>(address);
    }
};
