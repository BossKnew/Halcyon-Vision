#pragma once
#include "gpu.h"
#include "nr_params.h"
#include <filesystem>

class NeuralRenderer {
    struct State;
    std::unique_ptr<State> state;
public:
    explicit NeuralRenderer(Gpu& gpu);
    ~NeuralRenderer();
    bool matches(const std::filesystem::path& runtime, const std::filesystem::path& cache, UINT percent, UINT edition) const;
    void initialize(const std::filesystem::path& runtime, const std::filesystem::path& cache, UINT percent, UINT edition);
    void set_model(const NrModelParams& model);
    void prepare_slot(UINT slot);
    bool record(UINT slot, bool reset, bool use_vectors);
    const std::string& error() const;
    UINT backend() const;
};
