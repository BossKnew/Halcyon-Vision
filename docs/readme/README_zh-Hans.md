<div align="center">

<img src="../icon.png" alt="Halcyon-Vision 图标" width="120" height="120">

# Halcyon Vision

**在 Windows 上播放本地视频，预览和录制 HDMI 采集画面或 PS4、PS5 串流。**

[![版本 – v1.0.0](https://img.shields.io/badge/version-v1.0.0-4146c4?style=for-the-badge&labelColor=313f53)](https://github.com/BossKnew/Halcyon-Vision/releases/tag/v1.0.0)
[![平台 – Windows 10 或 11（x64）](https://img.shields.io/badge/platform-Windows%2010%20or%2011%20%28x64%29-814dbc?style=for-the-badge&labelColor=313f53)](#requirements)
[![许可证 – MIT](https://img.shields.io/badge/license-MIT-ff51a6?style=for-the-badge&labelColor=313f53)](../../LICENSE)

[English](../../README.md) | [Español](README_es.md) | [日本語](README_ja.md) | **[简体中文](README_zh-Hans.md)** | [繁體中文](README_zh-Hant.md)

</div>

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="../media/halcyon-poster.jpg">
    <source type="image/avif" srcset="../media/halcyon-compare-6s.avif">
    <img src="../media/halcyon-compare-6s.webp" width="736" alt="日夜游戏实录对比。左侧为 30 FPS 原始画面，右侧为开启神经渲染的 Halcyon Vision 60 FPS 画面。">
  </picture>
</p>

> [!NOTE]
> **特别鸣谢**
>
> - **测试与反馈** — Eason Zhong
> - **视频处理** — Likely7（[Veyra-NRVideo](https://github.com/Likely7/Veyra-NRVideo)）、Daniil Sokolyuk（[video2dlssnr](https://github.com/DaniilSokolyuk/video2dlssnr/tree/v1.4.1)）、gdd00 / LumeCraft Labs（[NGU-ce](https://github.com/LumeCraft-Labs/NGU-ce)）
> - **神经渲染与补帧** — ShortFuse 和 RankFTW（DLSS NR）、Xchen991（[RTX30-Broadcast-FrameGen](https://github.com/Xchen991/RTX30-Broadcast-FrameGen)）
> - **编解码与光流** — FFmpeg、VideoLAN、OpenCV 以及 [DIS 和 DeepFlow 的研究团队](../../THIRD_PARTY_NOTICES.md#special-thanks)

## ✨ 主要功能

- 可在 **本地视频**、**HDMI 采集卡** 和 **PlayStation 串流** 三种输入源之间自由切换。
- 使用 **Halcyon MEMC** 进行 2 倍补帧。硬件支持时，还可用 **NVIDIA VFG** 或 **Intel XeSS-FG** 进行最高 4 倍补帧。
- 在 **HUD** 面板中开启准心保护和字幕防拖影，减少补帧时的重影和细节闪烁。
- 当游戏的风格化滤镜让画面偏黄或偏蓝时，开启**自动白平衡**可减轻偏色，让画面看起来更自然、更舒适。
- 播放 HDR 视频。对于 SDR 片源，可以使用 **RTX 视频超分辨率**、**AMD FSR 1** 或 **NVIDIA 图像缩放（NIS）** 提升分辨率。
- 在支持的 RTX 显卡上，通过「神经渲染 → 启用神经渲染」调整画面细节和色调。开启「光流 → 显示光流」可以查看物体在相邻帧之间的运动方向。
- 录制采集卡或主机串流时，保留游戏声音和游戏内的 HUD。Halcyon 的操作控件和性能数据不会录进视频。

<a name="requirements"></a>

## 💻 系统要求

- Windows 10 或 11（x64）和支持 Direct3D 12 及 Shader Model 6.2 的显卡。
- 采集 HDMI 信号需要采集卡。使用 PS 串流时，电脑和主机须在同一局域网内，PS4 或 PS5 须已开机并启用遥控游玩。

## 🖥️ 显卡兼容性

| 功能 | NVIDIA | AMD | Intel |
| :--- | :---: | :---: | :---: |
| Halcyon MEMC | ✅ | ✅ | ✅ |
| NVIDIA VFG | RTX 30+ | ❌ | ❌ |
| Intel XeSS-FG | ✅ | ✅ | ✅ |
| DLSS NR 神经渲染 | RTX 20+ | ❌ | ❌ |
| RTX 视频超分 / RTX HDR | RTX 20+ | ❌ | ❌ |
| FSR 1 / NIS / NGU | ✅ | ✅ | ✅ |
| 自动白平衡 / HUD 保护 | ✅ | ✅ | ✅ |
| NVOFA 光流 | GTX 16+ | ❌ | ❌ |
| FidelityFX / DIS 光流 | ✅ | ✅ | ✅ |
| NVIDIA Reflex | GTX 900+ | ❌ | ❌ |
| 硬件编解码器 | NVENC | VCN | QSV |

> 可用功能和补帧倍率取决于所选显卡、驱动和运行库。实际能看到的帧数还受显示器刷新率限制。

## 📦 快速上手

1. 如果使用 Windows 便携版，请将 ZIP 压缩包完整解压到有写入权限的文件夹，保留可执行文件、DLL 和 `runtime` 文件夹的相对位置。如果下载的是源码，请先[从源码构建](#build)。
2. 运行 `Halcyon-Vision.exe`，在预览区选择输入源。之后可以通过 Halcyon 名称旁的菜单切换。
3. 按 **F11** 进入全屏，按 **Esc** 退出全屏。移动鼠标即可再次显示操作控件。

| 输入源 | 操作 |
| --- | --- |
| **打开视频** | 选择本地文件。在「输入 → 音轨」中切换音轨，点击「×1.0」调整播放速度。 |
| **采集卡** | 在「输入」中选择设备和音频输入。首次使用时，建议将视频参数保留为「自动」，然后点击「开始采集」。 |
| **PS 串流** | 选择 PS4 或 PS5，填写主机的局域网 IPv4 地址并完成配对。选择手柄后点击「开始串流」。 |

<details>
<summary>在局域网内配对 PlayStation 主机</summary>

点击「导入配对」，选择从 chiaki-ng 导出的设置文件。也可以手动填写数字或 Base64 格式的「账号 ID」，在 PS5 的「关联设备」或 PS4 的「添加设备」中获取 8 位配对码，输入后点击「配对主机」。

Halcyon 为当前 Windows 用户保存一台主机的配对信息，通过局域网直连，无需登录 PSN。请妥善保管导出的设置文件，不要公开分享。

</details>

## 🎮 补帧与去重

补帧和去重默认关闭。如果游戏以 **30 FPS** 运行，采集卡却输出 **60 Hz** 信号，请在「补帧 → 重复帧处理」中选择 **60→30**，再开启 **2 倍补帧**，目标帧率就是 60 FPS。以 120 Hz 采集 40 FPS 游戏时，选择 **120→40**。播放本地视频时，程序按文件中的时间戳播放。

如需切换显卡，请打开「设置 → 硬件 → 运算显卡」。下次打开视频、开始采集或连接主机时，新设置就会生效。

## 🎥 录制

在「设置 → 录制」中选择保存目录和格式。采集卡或主机串流出现画面后，点击左下角的「开始录制」。点击计时器即可停止。

| 封装格式 | 视频编码 |
| --- | --- |
| MP4、MKV | H.264、HEVC、VP9 |
| MOV | H.264、HEVC |
| WebM | VP9 |

录制时，HDR 画面会转换为 BT.709 SDR。若录制意外中断，请选回原保存目录，点击「修复未完成录制」。程序会把可读取的片段另存为新文件，并保留原文件。

## 🌐 界面语言

通过「设置」旁的语言菜单，可切换德语、英语、西班牙语（拉丁美洲）、法语、意大利语、日语、韩语、葡萄牙语（巴西）、简体中文和繁体中文。

## 💾 设置与文件

更新前请备份录制文件和设置。以下文件夹与可执行文件位于同一目录。

| 文件夹 | 内容 |
| --- | --- |
| `data/` | 播放、采集和录制设置，编码器缓存，以及由 Windows 加密保护的主机配对信息 |
| `recordings/` | 录制文件的默认保存位置 |
| `weights/` | 自行导入的 madVR NGU 权重（可选） |

<a name="build"></a>

## 🛠️ 从源码构建

安装 PowerShell 7.2 或更高版本、Rust（x64 MSVC）、Visual Studio C++ 生成工具、Windows SDK 和 MSYS2 UCRT64。按照[构建指南](../build.md)准备外部 SDK、Intel 头文件和 FFmpeg 源码，然后在仓库根目录运行以下命令。

```powershell
pwsh -File .\build.ps1 -Action Build
.\target\release\halcyon-vision.exe
```

<details>
<summary>运行测试和制作便携版</summary>

运行 `pwsh -File .\build.ps1 -Action Test` 执行默认测试。备齐运行库和许可声明后，运行 `pwsh -File .\build.ps1 -Action Package`，在 `dist/` 中生成 Windows x64 便携版 ZIP 压缩包并校验其内容。

</details>

## ⚖️ 许可证

Halcyon-Vision 原创的播放器代码、着色器和构建脚本采用 [MIT 许可证](../../LICENSE)。授权范围不包括图标、第三方 SDK、运行库和模型权重。

独立的 PlayStation 串流助手使用 chiaki-ng，遵循 AGPL-3.0-only 及其 OpenSSL 例外条款。助手、相关补丁和其他依赖的许可信息见[第三方声明](../../THIRD_PARTY_NOTICES.md)。
