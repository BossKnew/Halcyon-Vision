#pragma once
#include "runtime_hash.h"
#include <atomic>
#include <cstring>
#include <stdexcept>

// Non-Intel DP4a provider compatibility for Halcyon's own XeFG context.
// The four 1.3.1.78 instruction locations are documented in Coldwood1026's
// OptiScalerDp4aUnlock README-MFG-Unlock.md. The built-in default is already
// three interpolations. Keep that ceiling and select phases via the public API.
class XessMulti {
    inline static std::atomic_flag occupied = ATOMIC_FLAG_INIT;
    struct Change {
        DWORD offset;
        unsigned size;
        unsigned char before[10], after[10];
    };
    static constexpr Change changes[] = {
        // Preserve the resolver's relative branch destination.
        {0x20da4f, 6, {0x0f,0x85,0xcc,0,0,0}, {0x90,0xe9,0xcc,0,0,0}},
        // Select the multi-frame network and allow 1..3 generated outputs.
        {0x1a5de4, 2, {0x74,9}, {0xeb,6}},
        {0x1a45c2, 10, {0xc7,0x87,0x6c,1,0,0,1,0,0,0}, {0xc7,0x87,0x6c,1,0,0,3,0,0,0}},
        {0x20973b, 5, {0xb8,1,0,0,0}, {0xb8,3,0,0,0}},
    };
    unsigned char* image = nullptr;
    size_t installed = 0;
    DWORD protections[std::size(changes)]{};

    bool replace(size_t i, bool restore) noexcept {
        const auto& c = changes[i];
        auto* p = image + c.offset;
        DWORD mode{};
        if (!VirtualProtect(p, c.size, PAGE_READWRITE, &mode)) return false;
        if (!restore) {
            protections[i] = mode;
            installed = i + 1;
        }
        const auto* bytes = restore ? c.before : c.after;
        std::memcpy(p, bytes, c.size);
        const bool protected_again = VirtualProtect(p, c.size, protections[i], &mode) != FALSE;
        return protected_again && FlushInstructionCache(GetCurrentProcess(), p, c.size)
            && std::memcmp(p, bytes, c.size) == 0;
    }

    bool restore_all() noexcept {
        bool ok = true;
        while (installed) if (!replace(--installed, true)) ok = false;
        return ok;
    }

public:
    XessMulti() {
        if (occupied.test_and_set()) throw std::runtime_error("Another XeSS-FG session is active");
    }
    XessMulti(const XessMulti&) = delete;
    XessMulti& operator=(const XessMulti&) = delete;
    ~XessMulti() { restore_all(); occupied.clear(); }

    // Called only before the first SDK entry point. Never change files, infer
    // offsets from patterns or apply to an alternate provider with the same name.
    void enable(HMODULE module, const std::filesystem::path& path) {
        constexpr std::array<unsigned char, 32> sha{
            0xec,0x5e,0x0c,0x65,0xe0,0x75,0x57,0x0c,0x6e,0xde,0x72,0x61,0x8b,0xb6,0x66,0xd0,
            0xbe,0x0c,0x2e,0x10,0xb2,0xea,0x97,0x62,0xc0,0xfe,0x8c,0xb8,0xe3,0x75,0xab,0x27,
        };
        wchar_t file[32768];
        const DWORD n = GetModuleFileNameW(module, file, DWORD(std::size(file)));
        std::error_code ec;
        if (!n || n == std::size(file) || !std::filesystem::equivalent(file, path, ec) || ec ||
            !runtime_matches(path, 22957432, sha)) return;
        image = reinterpret_cast<unsigned char*>(module);
        for (auto& c : changes) {
            auto* p = image + c.offset;
            MEMORY_BASIC_INFORMATION page{};
            if (!VirtualQuery(p, &page, sizeof(page)) || page.AllocationBase != module ||
                page.Type != MEM_IMAGE || page.State != MEM_COMMIT || page.Protect != PAGE_EXECUTE_READ ||
                p + c.size > static_cast<unsigned char*>(page.BaseAddress) + page.RegionSize ||
                std::memcmp(p, c.before, c.size) != 0) return;
        }
        for (size_t i = 0; i < std::size(changes); ++i) {
            if (!replace(i, false)) {
                if (!restore_all()) throw std::runtime_error("Could not restore XeSS-FG provider");
                return;
            }
        }
    }
};
