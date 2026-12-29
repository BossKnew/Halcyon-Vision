# Building Halcyon-Vision on Windows

Use an x64 Windows 11 development machine. All commands below start in the repository root. The SDKs, media libraries, model weights, and compiled helpers stay outside version control.

## Toolchain

- PowerShell 7.2 or later and a current stable Rust toolchain for `x86_64-pc-windows-msvc` with Rust 2024 support.
- Visual Studio C++ build tools with C++20, the x64 MSVC libraries, and a Windows SDK containing `rc.exe` and `dxc.exe`. Set `HALCYON_DXC` to select a specific DXC executable.
- For file playback and packaging, install MSYS2 and run the following command in a UCRT64 shell.

```bash
pacman -S --needed make mingw-w64-ucrt-x86_64-{gcc,nasm,pkgconf,dav1d,zlib}
```

The script checks `.toolchain/` in the repository and `Halcyon-Toolchain/` in the SDK directory for a local Rust toolchain and MSYS2 installation. It also supports Cargo on `PATH` and MSYS2 in `C:\msys64`. Set `HALCYON_FFMPEG_BASH` to the full path of another MSYS2 `usr\bin\bash.exe`. For offline builds, cache the crates in `Cargo.lock` first and set `$env:CARGO_NET_OFFLINE = 'true'`.

## Required source files

Extract the dependencies into this layout. The folder names include version numbers. Obtain each SDK under its own terms. [Third-party notices](../THIRD_PARTY_NOTICES.md) lists the upstream projects.

```text
sdk/
  AMD FSR SDK/FidelityFX-SDK-2.4.0/Kits/FidelityFX/
  FidelityFX FSR v1.0.2/FidelityFX-FSR-1.0.2/ffx-fsr/
  NVIDIA Image Scaling/NVIDIAImageScaling-1.0.3/NIS/
  NVIDIA Optical Flow SDK/Optical_Flow_SDK_5.0.7/
  RTX Video SDK/RTX_Video_SDK_v1.1.0/
  video2dlssnr/video2dlssnr-1.4.1/forwarder/
  FFmpeg/FFmpeg-n9.1/
vendor/
  intel/
    xefg_swapchain.h
    xefg_swapchain_d3d12.h
    xell.h
    xell_d3d12.h
```

Copy the four headers from the [Intel XeSS SDK 3.0.2](https://github.com/intel/xess/tree/v3.0.2) into the same directory. Keep the Optical Flow SDK sample headers, including `NvOFFRUC/NvOFFRUCSample/cudart_header/cuda.h`. These headers are compile-time dependencies even on a computer with another GPU.

For NVIDIA Reflex, add `NVIDIA NVAPI SDK/R590/` under the SDK root or point `HALCYON_NVAPI_SDK` at a folder containing `nvapi.h` and `amd64/nvapi64.lib`. Without NVAPI the player uses the DXGI path.

## Build and test

```powershell
pwsh -File .\build.ps1 -Action Test
pwsh -File .\build.ps1 -Action Build
.\target\release\halcyon-vision.exe
```

- **Test** runs the default Cargo suite in release mode. It compiles the player’s Rust, C++, and HLSL code. It skips the FFmpeg build and the optional hardware and media tests.
- **Build** compiles the player and FFmpeg 9.1, then copies available runtimes next to the executable. Check the warnings for features that need extra files. Use a clean output directory when changing runtime sets.
- **Package** requires the complete runtime set, builds in a separate staging folder, and verifies the ZIP and its file manifest. It writes the ZIP and its SHA-256 checksum to `dist/`.

To keep dependencies elsewhere, pass `-SdkRoot` and `-VendorRoot` to any action. For example, if the SDK folders are one level above the repository and the four Intel headers are in `..\vendor\intel\`, run the following command.

```powershell
pwsh -File .\build.ps1 -Action Build -SdkRoot .. -VendorRoot ..\vendor
```

Direct Cargo commands read the same roots from `HALCYON_SDK_ROOT` and `HALCYON_VENDOR_ROOT`. The default directories are `sdk/` and `vendor/`.

## Optional runtimes and portable packages

The following paths are relative to the SDK root. Keep the original directory structure and license files. The recording executable and the two neural rendering libraries must match the hashes in `build.ps1`.

| Feature | Files or directory |
| --- | --- |
| Recording | `video2dlssnr/video2dlssnr_release/out/ffmpeg.exe` |
| NVIDIA VFG | `CapturePlay/CapturePlay-0.1.0-win64-portable/runtime/nvidia-vfx/` |
| Official neural rendering | `rhi-repo/nvngx_dlssnr.dll` |
| Community neural rendering, Intel XeSS-FG, High-Bitrate VSR, and license notices | `Veyra-NRVideo/Veyra-2.2.5-NVIDIA-win64-portable/app/` (2.2.4 is also recognized) |
| RTX Video | `RTX Video SDK/RTX_Video_SDK_v1.1.0/bin/Windows/x64/rel/` |
| Additional package notice | `VFX-SDK-Samples/VFX-SDK-Samples-1.3.0.1/LICENSE` |

The package also needs the Visual C++ x64 redistributable files from Visual Studio and the Remote Play helper below. Review the redistribution terms of all SDKs, libraries, and models before sharing a binary package. A passing checksum verifies the file contents only.

```powershell
pwsh -File .\build.ps1 -Action Package
```

### Remote Play

The optional helper runs in a separate process. For a source build, install Git and CMake 3.21 or later. Place chiaki-ng 1.10.1 in `chiaki-ng/chiaki-ng-1.10.1/` under the SDK root. The build expects the following dependency cache alongside `chiaki-ng/`.

```text
Veyra-Build/
  build/chiaki/lib/protobuf/       takion.pb.c and takion.pb.h
  deps/
    chiaki/lib/protobuf/           matching takion.proto
    chiaki-patched/third-party/    gf-complete, jerasure, and nanopb
    installed/x64-veyra/           static SDL3, Opus, OpenSSL, and their notices
    downloads/                    matching dependency source archives for packaging
```

`scripts/remote.ps1` prepares the patched sources and packages the matching source archive. See `native/remote/BUILD.md` for dependency versions and instructions for an extracted source archive.

If the dependency cache is absent, the script can use an existing, verified `remote-0.9.13/` bundle under the vendor root. Keep its original `manifest.json`, `licenses/remote/`, and `runtime/remote/` together. The bundle includes its own helper and matching source. Changes under `native/remote/` require a source build.

## Checking playback

After **Build**, run this short simulation to try 30 FPS content carried over a 60 Hz signal without a capture card. It requires a compatible GPU and display.

```powershell
.\target\release\halcyon-vision.exe --simulate --540p --content 30 --dedup 60to30 --backend memc --seconds 12 --report preview.json
```

The report is saved next to the executable. Use `--trace frames.csv` for per-frame timing. The simulator also accepts `--backend preview`, `--backend vfg`, and `--backend xess` with the corresponding runtimes.

For optional madVR NGU processing, import a compatible `Halcyon-NGU-weights-v1.zip` from the player. To prepare a local archive from existing parameters, run `python scripts/pack_ngu.py --help` for the input layout. The player build does not require Python or the weights.
