<div align="center">

<img src="docs/icon.png" alt="Halcyon-Vision icon" width="120" height="120">

# Halcyon Vision

**Play local videos and record live video from an HDMI capture card, PS4, or PS5 on Windows.**

[![Version – v1.0.0](https://img.shields.io/badge/version-v1.0.0-4146c4?style=for-the-badge&labelColor=313f53)](https://github.com/BossKnew/Halcyon-Vision/releases/tag/v1.0.0)
[![Platform – Windows 10 or 11 (x64)](https://img.shields.io/badge/platform-Windows%2010%20or%2011%20%28x64%29-814dbc?style=for-the-badge&labelColor=313f53)](#requirements)
[![License – MIT](https://img.shields.io/badge/license-MIT-ff51a6?style=for-the-badge&labelColor=313f53)](LICENSE)

**[English](README.md)** | [Español](docs/readme/README_es.md) | [日本語](docs/readme/README_ja.md) | [简体中文](docs/readme/README_zh-Hans.md) | [繁體中文](docs/readme/README_zh-Hant.md)

</div>

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/halcyon-poster.jpg">
    <source type="image/avif" srcset="docs/media/halcyon-compare-6s.avif">
    <img src="docs/media/halcyon-compare-6s.webp" width="736" alt="Day and night gameplay. The left side shows the original 30 FPS capture. The right side shows Halcyon Vision at 60 FPS with neural rendering.">
  </picture>
</p>

> [!NOTE]
> **SPECIAL THANKS**
>
> - **Testing and feedback** — Eason Zhong
> - **Video processing** — Likely7 ([Veyra-NRVideo](https://github.com/Likely7/Veyra-NRVideo)), Daniil Sokolyuk ([video2dlssnr](https://github.com/DaniilSokolyuk/video2dlssnr/tree/v1.4.1)), gdd00 / LumeCraft Labs ([NGU-ce](https://github.com/LumeCraft-Labs/NGU-ce))
> - **Rendering and frame generation** — ShortFuse and RankFTW (DLSS NR), Xchen991 ([RTX30-Broadcast-FrameGen](https://github.com/Xchen991/RTX30-Broadcast-FrameGen))
> - **Codecs and optical flow** — FFmpeg, VideoLAN, OpenCV, [DIS and DeepFlow researchers](THIRD_PARTY_NOTICES.md#special-thanks)

## ✨ Highlights

- Switch between a **local video**, an **HDMI capture card**, and **PlayStation Stream** at any time.
- Smooth out motion with **Halcyon MEMC** at 2× or **NVIDIA VFG** and **Intel XeSS-FG** at up to 4× on supported hardware.
- Protect crosshairs and subtitles during frame generation. Use the **HUD** controls to reduce ghosting and flicker in fine details.
- **Auto White Balance** can soften strong yellow or blue tints from stylized game filters for more natural colors and more comfortable viewing.
- Play HDR video. Upscale SDR sources with **RTX Video Super Resolution**, **AMD FSR 1**, or **NVIDIA Image Scaling**.
- On supported RTX GPUs, use **NR → Enable Neural Rendering** to adjust detail and tone. Turn on **Flow → Show Optical Flow** to see how objects move between frames.
- Record live video with game audio and the in-game HUD. Halcyon’s controls and performance counters stay out of the recording.

<a name="requirements"></a>

## 💻 System requirements

- Windows 10 or 11 (x64) and a GPU that supports Direct3D 12 and Shader Model 6.2.
- To capture HDMI, connect a capture card. To stream from a console, turn on your PS4 or PS5, enable Remote Play, and connect it to the same network as your PC.

## 🖥️ GPU compatibility

| Feature | NVIDIA | AMD | Intel |
| :--- | :---: | :---: | :---: |
| Halcyon MEMC | ✅ | ✅ | ✅ |
| NVIDIA VFG | RTX 30+ | ❌ | ❌ |
| Intel XeSS-FG | ✅ | ✅ | ✅ |
| DLSS NR Neural Rendering | RTX 20+ | ❌ | ❌ |
| RTX Video Super Resolution / RTX HDR | RTX 20+ | ❌ | ❌ |
| FSR 1 / NIS / NGU | ✅ | ✅ | ✅ |
| Auto White Balance / HUD Protection | ✅ | ✅ | ✅ |
| NVOFA Optical Flow | GTX 16+ | ❌ | ❌ |
| FidelityFX / DIS Optical Flow | ✅ | ✅ | ✅ |
| NVIDIA Reflex | GTX 900+ | ❌ | ❌ |
| Hardware Codecs | NVENC | VCN | QSV |

> Available features and frame generation multipliers depend on the selected GPU, driver, and installed runtime libraries. The display’s refresh rate limits how many frames you can see.

## 📦 Getting started

1. If you have the portable Windows ZIP, extract it to a folder you can write to. Keep the executable, DLLs, and `runtime` folder together. For a source checkout, follow [Build from source](#build).
2. Run `Halcyon-Vision.exe`. Choose a source in the preview. To switch later, use the menu next to the Halcyon name.
3. Press **F11** for fullscreen or **Esc** to leave it. Move the mouse to bring the controls back.

| Source | How to start |
| --- | --- |
| **Open Video** | Choose a file. Switch tracks under **Input → Audio Track** or use the **×1.0** button to change playback speed. |
| **Capture Card** | Choose the device and audio input under **Input**. Leave the video settings on **Automatic** for the first run, then click **Start Capture**. |
| **PS Streaming** | Select PS4 or PS5, enter the console’s private IPv4 address, and pair it. Choose a controller and click **Start Streaming**. |

<details>
<summary>Pair a PlayStation on your local network</summary>

Use **Import Pairing** to open a chiaki-ng settings export, or enter your numeric or Base64 **Account ID** and the eight-digit code from **Link Device** on PS5 or **Add Device** on PS4. Click **Pair**.

Halcyon saves one pairing for the current Windows user. It connects directly over your LAN without signing in to PSN. Keep the settings export private.

</details>

## 🎮 Frame generation

Frame generation and duplicate removal are off by default. If a game runs at **30 FPS** but the capture card sends **60 Hz**, choose **Frames → Duplicate Frames → 60→30**. Then enable **2×** frame generation to target 60 FPS. For a 40 FPS game at 120 Hz, choose **120→40**. Local files follow their own timestamps.

To switch GPUs, open **Settings → Hardware → Compute GPU**. The change takes effect the next time you open a file, start capture, or connect to a console.

## 🎥 Recording

Choose the output folder and format under **Settings → Recording**. Once the capture or console stream is visible, click **Start Recording** in the lower-left corner. Click the timer to stop.

| Format | Video codecs |
| --- | --- |
| MP4, MKV | H.264, HEVC, VP9 |
| MOV | H.264, HEVC |
| WebM | VP9 |

HDR footage is converted to BT.709 SDR for recording. If a session ends unexpectedly, select the original output folder and click **Repair Unfinished Recordings**. Halcyon saves readable fragments to a new file and keeps the original.

## 🌐 Languages

Use the language menu next to **Settings** to switch between German, English, Spanish (Latin America), French, Italian, Japanese, Korean, Portuguese (Brazil), Simplified Chinese, and Traditional Chinese.

## 💾 Settings and files

Back up your recordings and settings before updating. These folders are next to the executable.

| Folder | Contents |
| --- | --- |
| `data/` | Player, capture, and recording settings, the encoder cache, and the Windows-protected console pairing |
| `recordings/` | Default location for saved recordings |
| `weights/` | Optional madVR NGU weights you import separately |

<a name="build"></a>

## 🛠️ Build from source

Install PowerShell 7.2 or later, Rust for x64 MSVC, the Visual Studio C++ build tools, the Windows SDK, and MSYS2 UCRT64. Follow the [build guide](docs/build.md) to set up the external SDKs, Intel headers, and FFmpeg source. Run these commands from the repository root.

```powershell
pwsh -File .\build.ps1 -Action Build
.\target\release\halcyon-vision.exe
```

<details>
<summary>Tests and portable builds</summary>

Run `pwsh -File .\build.ps1 -Action Test` for the default test suite. With all runtime files and notices in place, `pwsh -File .\build.ps1 -Action Package` creates a Windows x64 ZIP and verifies its contents in `dist/`.

</details>

## ⚖️ License

The [MIT License](LICENSE) covers Halcyon-Vision’s original player code, shaders, and build scripts. The icons, third-party SDKs, runtime libraries, and model weights are outside that grant.

The separate PlayStation helper uses chiaki-ng under AGPL-3.0-only with the OpenSSL exception. See [Third-party notices](THIRD_PARTY_NOTICES.md) for the helper, its patches, and other dependencies.
