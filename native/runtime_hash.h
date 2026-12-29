#pragma once
#include <windows.h>
#include <bcrypt.h>
#include <array>
#include <filesystem>
#include <fstream>

inline bool runtime_matches(const std::filesystem::path& path, uintmax_t size,
                            const std::array<unsigned char, 32>& expected) {
    std::error_code ec;
    if (std::filesystem::file_size(path, ec) != size || ec) return false;
    struct Sha {
        BCRYPT_ALG_HANDLE algorithm = nullptr;
        BCRYPT_HASH_HANDLE hash = nullptr;
        ~Sha() {
            if (hash) BCryptDestroyHash(hash);
            if (algorithm) BCryptCloseAlgorithmProvider(algorithm, 0);
        }
    } sha;
    if (BCryptOpenAlgorithmProvider(&sha.algorithm, BCRYPT_SHA256_ALGORITHM, nullptr, 0) < 0
        || BCryptCreateHash(sha.algorithm, &sha.hash, nullptr, 0, nullptr, 0, 0) < 0) return false;
    std::ifstream file(path, std::ios::binary);
    std::array<unsigned char, 128 * 1024> data{};
    while (file.read(reinterpret_cast<char*>(data.data()), data.size()) || file.gcount()) {
        if (BCryptHashData(sha.hash, data.data(), static_cast<ULONG>(file.gcount()), 0) < 0) return false;
    }
    std::array<unsigned char, 32> hash{};
    return file.eof() && BCryptFinishHash(sha.hash, hash.data(), hash.size(), 0) >= 0 && hash == expected;
}
