#pragma once

#include "gpu.h"

struct OpticalFlow;

// Numeric values shared with settings::FlowProvider and settings::FlowPreset.
enum class FlowProvider : UINT { Zero, Nvofa, FidelityFx, Dis };
enum class FlowPreset : UINT { Low, Medium, High };

inline UINT flow_extent(UINT source, UINT divisor) { return (source + divisor - 1) / divisor; }

OpticalFlow* create_flow(Gpu& gpu, FlowProvider provider, FlowPreset preset, UINT width, UINT height);
void destroy_flow(OpticalFlow* flow);
bool matches_flow(const OpticalFlow& flow, FlowProvider provider, FlowPreset preset, UINT width, UINT height);
bool kickoff_flow(OpticalFlow& flow, UINT previous, UINT current, uint64_t previous_id, uint64_t current_id, bool shared = false);
Texture& expand_flow(OpticalFlow& flow);
void prepare_vector_slot(OpticalFlow& flow, UINT slot);
void store_vectors(OpticalFlow& flow, UINT slot);
