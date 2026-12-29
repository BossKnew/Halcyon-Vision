# Third-party notices

The [MIT License](LICENSE) covers the original Halcyon-Vision player code, shaders, and build scripts. Icons in `icon/` and `docs/icon.png`, third-party logos, and trademarks are excluded. Third-party code, SDKs, runtime libraries, and models retain their own terms.

The source repository contains the integration code and selected license texts. References to bundled executables, `runtime/`, and additional license files below describe a complete portable build. See the [build guide](docs/build.md) for the external inputs.

## Special thanks

- Daniil Sokolyuk — [video2dlssnr](https://github.com/DaniilSokolyuk/video2dlssnr/tree/v1.4.1)
- Eason Zhong — Testing and feedback
- gdd00 / LumeCraft Labs — [NGU-ce](https://github.com/LumeCraft-Labs/NGU-ce)
- Likely7 — [Veyra-NRVideo](https://github.com/Likely7/Veyra-NRVideo)
- OpenCV · FFmpeg · VideoLAN — Optical flow presets, decoding, and recording
- Philippe Weinzaepfel, Jérôme Revaud, Zaid Harchaoui, and Cordelia Schmid — DeepFlow
- ShortFuse and RankFTW — DLSS NR runtime builds ([openNR](https://github.com/clshortfuse/openNR) and [RHI](https://github.com/RankFTW/rhi-repo/releases/tag/dlssnr-310.9.16))
- Till Kroeger, Radu Timofte, Dengxin Dai, and Luc Van Gool — [Dense Inverse Search (DIS)](https://github.com/tikroeger/OF_DIS)
- Xchen991 — [RTX30-Broadcast-FrameGen](https://github.com/Xchen991/RTX30-Broadcast-FrameGen)

## PlayStation LAN streaming

The helper under `native/remote/` is licensed separately. Its chiaki-ng integration uses [AGPL-3.0-only with the OpenSSL exception](licenses/remote/AGPL-3.0-only-OpenSSL.txt). The MSVC compatibility patch includes work from Veyra 2.2.5, copyright © 2026 Likely7 and Veyra contributors. See the [Veyra license](licenses/remote/Veyra-GPL-3.0.txt) and [additional permissions](licenses/remote/Veyra-NOTICE.txt).

Halcyon-Vision ships a separate `runtime/remote/halcyon-remote.exe` built from [chiaki-ng 1.10.1](https://github.com/chiaki-ng/chiaki-ng/tree/v1.10.1), copyright the Chiaki and chiaki-ng contributors, under GNU AGPL version 3 only with the OpenSSL additional permission. Halcyon supplies a direct LAN adapter, local controller and audio handling, and MSVC compatibility changes derived from Veyra 2.2.5. The archive `runtime/remote/source.zip` contains the helper's corresponding source, build instructions and dependency sources. The upstream Qt application and public Internet connection paths are excluded.

The helper uses [SDL 3.4.14](https://github.com/libsdl-org/SDL) (zlib), [Opus 1.6.1](https://github.com/xiph/opus) (BSD), [OpenSSL 3.6.4](https://github.com/openssl/openssl) (Apache-2.0), [nanopb 0.4.9.1](https://github.com/nanopb/nanopb) (zlib), [Jerasure](https://github.com/streetpea/jerasure) and [GF-Complete](https://github.com/streetpea/gf-complete) (BSD). Their copyright and license texts are under `licenses/remote`. Halcyon's FFmpeg decoder also handles the H.264 and HEVC streams. PlayStation, PS4 and PS5 are trademarks of Sony Interactive Entertainment. This is an independent implementation.

## Video processing and runtimes

- Halcyon Boost 1.2 uses Halcyon's CUDA graph scheduler and spatial feature cache.
- The [video2dlssnr notice](licenses/video2dlssnr.txt) and [RTX30-Broadcast-FrameGen notice](licenses/RTX30-Broadcast-FrameGen.txt) accompany the source integration. The portable build also includes license files for the Rust crates selected by `Cargo.lock`, including [windows-rs](https://github.com/microsoft/windows-rs).

- Halcyon runs NVIDIA Video Frame Generation through the NVIDIA Video Effects SDK. Rust manages the original effect and the two input images. Halcyon's optional CUDA Graph scheduler reuses frame-pair features from the NVIDIA effect. Each phase uses the original NVIDIA motion and synthesis operations. NVIDIA provides the compiled models and runtime. Their notices are included under `licenses/nvidia-vfx`. [NVIDIA VFG documentation](https://docs.nvidia.com/maxine/vfx/latest/Filters/VideoFrameGeneration.html)

- DLSS 5 neural rendering. Halcyon builds the MIT-licensed D3D12 forwarder from Daniil Sokolyuk's video2dlssnr 1.4.1 and extends its device lifetime handling. Its MIT notice is included under `runtime/dlss-nr`. [video2dlssnr source](https://github.com/DaniilSokolyuk/video2dlssnr/tree/v1.4.1)
- The GeForce RTX 50 slot contains the NVIDIA-signed NR runtime 310.9.16.0, SHA-256 `2BC19BC09A7B89DD44F73E2AC0108FCC586E2154BDD0830F242F4F040E28789F`, from the supplied RHI release. The RTX 20–40 slot contains ShortFuse's community FP16 build of the same NVIDIA runtime, SHA-256 `CDFA6C1EC784867182164C7836F324F087B5C9F374D0C9FE46F54999FEABF3ED`, supplied in the Veyra portable runtime. See [openNR](https://github.com/clshortfuse/openNR) for the compatible build. NVIDIA retains rights to the model and runtime. The bridge's MIT license covers its source. The package includes the DLSS SDK license text supplied with the reference distribution. [RHI runtime release](https://github.com/RankFTW/rhi-repo/releases/tag/dlssnr-310.9.16) · [Veyra provenance](https://github.com/Likely7/Veyra-NRVideo/blob/main/THIRD_PARTY_NOTICES.md)

- Live recording runs the separate, unmodified [FFmpeg](https://ffmpeg.org/) executable N-126386-gc27482a18d-20260901 supplied with the video2dlssnr tools. See [the corresponding FFmpeg revision](https://github.com/FFmpeg/FFmpeg/tree/c27482a18d), `runtime/recording/ffmpeg.exe -buildconf` for its configuration, and the LGPLv3 and GPLv3 texts under `runtime/recording`. The bundled executable includes support for zimg, OpenH264, Kvazaar, libvpx, libaom, libopus and the FFmpeg NVENC, QSV and AMF interfaces.

- [FFmpeg](https://ffmpeg.org/) 9.1. The local-file decoder and live recording muxer dynamically link libavformat, libavcodec, libavutil, libswscale and libswresample built from the supplied `FFmpeg/FFmpeg-n9.1` source. The LGPL build configuration is in `scripts/build-ffmpeg.sh`. The runtime includes the FFmpeg LGPL 2.1 license, [dav1d](https://code.videolan.org/videolan/dav1d) for AV1 and [zlib](https://zlib.net/) with their licenses. The UCRT64 libgcc and winpthreads libraries are accompanied by the GCC license, Runtime Library Exception and winpthreads license.

- NVIDIA Video Effects SDK and CUDA runtime. Halcyon uses the supplied VFG runtime and the VideoSuperRes feature and model DLLs for High-Bitrate VSR. The package includes the accompanying NVIDIA notices in `licenses/nvidia-vfx`. [NVIDIA Video Effects SDK](https://docs.nvidia.com/maxine/vfx/latest/index.html)
- NVIDIA Optical Flow SDK 5.0.7. The application uses the D3D12 API exposed by the installed NVIDIA graphics driver. [NVIDIA Optical Flow SDK](https://docs.nvidia.com/video-technologies/optical-flow-sdk/index.html)
- NVIDIA NVAPI SDK R590, copyright 2024 NVIDIA Corporation & Affiliates, MIT. Builds with Reflex link the x64 SDK library and include its license. The installed NVIDIA driver provides the runtime. [NVIDIA NVAPI SDK](https://github.com/NVIDIA/nvapi/tree/832a3673d66a0fdf6d6e522468821d5cbd925f23)
- NVIDIA RTX™ Video SDK 1.1.0. Halcyon uses the D3D12 SDK for RTX Video Super Resolution and RTX Video HDR. The package includes the release feature DLLs and `NVIDIA_RTX_Video_SDK_License.pdf` under `licenses`. Copyright NVIDIA Corporation. [NVIDIA RTX Video SDK](https://developer.nvidia.com/rtx-video-sdk)
- RTX30-Broadcast-FrameGen 1.0.0 by @Xchen991, copyright 2026, MIT. The SM86 GPU target adaptation is restricted to the identified VFG runtime in Halcyon's process. The original MIT license is included in the package. [RTX30-Broadcast-FrameGen](https://github.com/Xchen991/RTX30-Broadcast-FrameGen)
- Intel XeSS SDK 3.0.2. The package includes XeSS-FG and XeLL runtimes with the Intel license. [Intel XeSS](https://github.com/intel/xess/tree/v3.0.2) Halcyon independently implements multi-frame selection using the [XeSS-FG guide](https://github.com/intel/xess/blob/main/doc/xess_fg_developer_guide_english.md) and the public non-Intel provider compatibility findings in [Coldwood1026's OptiScalerDp4aUnlock notes](https://github.com/Coldwood1026/OptiScalerDp4aUnlock/blob/master/README-MFG-Unlock.md). Veyra 2.2.5 served as a performance reference.

- The NR zero-field implementation follows the resource allocation approach in Microsoft's [D3D12 reserved resources sample](https://github.com/microsoft/DirectX-Graphics-Samples/tree/master/Samples/Desktop/D3D12ReservedResources) and [Tier 2 guarantees](https://learn.microsoft.com/en-us/windows/win32/api/d3d12/ne-d3d12-d3d12_tiled_resources_tier).
- AMD FidelityFX SDK 2.4.0. The seven optical flow shaders and standalone D3D12 optical flow host are built into Halcyon. The build disables optional AMD AGS and PIX tracing for this host. [AMD FidelityFX Optical Flow](https://gpuopen.com/manuals/fidelityfx_sdk/techniques/optical-flow/)
- DIS. Halcyon implements the algorithm in D3D12 compute shaders. Algorithm references include Till Kroeger, Radu Timofte, Dengxin Dai and Luc Van Gool, *Fast Optical Flow using Dense Inverse Search* (ECCV 2016), the supplied [OF_DIS reference implementation](https://github.com/tikroeger/OF_DIS), and Philippe Weinzaepfel, Jérôme Revaud, Zaid Harchaoui and Cordelia Schmid, *DeepFlow* (ICCV 2013) for variational refinement. Preset parameters follow [OpenCV DISOpticalFlow](https://github.com/opencv/opencv/blob/4.x/modules/video/src/dis_flow.cpp#L1465-L1491). The build does not compile or redistribute the upstream Linux executable, Eigen or OpenCV.
- AMD FidelityFX Super Resolution 1.0.2, copyright 2021 Advanced Micro Devices, Inc., MIT. Halcyon builds in EASU and RCAS from the adjacent SDK. [AMD FidelityFX FSR 1](https://github.com/GPUOpen-Effects/FidelityFX-FSR/releases/tag/v1.0.2)
- NVIDIA Image Scaling 1.0.3, copyright 2022 NVIDIA Corporation & Affiliates, MIT. Halcyon builds in NVScaler and NVSharpen from the adjacent SDK. [NVIDIA Image Scaling](https://github.com/NVIDIAGameWorks/NVIDIAImageScaling/releases/tag/v1.0.3)
- Microsoft Visual C++ x64 runtime. The package includes the required app-local redistributable DLLs from the installed Visual Studio tools.
- [NGU-ce / vs-NGU](https://github.com/LumeCraft-Labs/NGU-ce) 0.1.4, credited to gdd00 in the project metadata. Halcyon uses a separate D3D12 implementation of the Standard and Sharp 2× graphs, with model shape and validation metadata derived from its published indexes. The upstream project declares the MIT license for its code. madVR and the trained parameters belong to their respective owners. No madVR binary, model parameters or authorization to redistribute them is included.
