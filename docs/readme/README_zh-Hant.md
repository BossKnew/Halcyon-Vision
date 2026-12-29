<div align="center">

<img src="../icon.png" alt="Halcyon-Vision 圖示" width="120" height="120">

# Halcyon Vision

**在 Windows 上播放本機影片，預覽及錄製 HDMI 輸入畫面或 PS4、PS5 串流。**

[![版本 – v1.0.0](https://img.shields.io/badge/version-v1.0.0-4146c4?style=for-the-badge&labelColor=313f53)](https://github.com/BossKnew/Halcyon-Vision/releases/tag/v1.0.0)
[![平台 – Windows 10 或 11（x64）](https://img.shields.io/badge/platform-Windows%2010%20or%2011%20%28x64%29-814dbc?style=for-the-badge&labelColor=313f53)](#requirements)
[![授權條款 – MIT](https://img.shields.io/badge/license-MIT-ff51a6?style=for-the-badge&labelColor=313f53)](../../LICENSE)

[English](../../README.md) | [Español](README_es.md) | [日本語](README_ja.md) | [简体中文](README_zh-Hans.md) | **[繁體中文](README_zh-Hant.md)**

</div>

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="../media/halcyon-poster.jpg">
    <source type="image/avif" srcset="../media/halcyon-compare-6s.avif">
    <img src="../media/halcyon-compare-6s.webp" width="736" alt="日夜遊戲實錄對比。左側為 30 FPS 原始畫面，右側為開啟神經渲染的 Halcyon Vision 60 FPS 畫面。">
  </picture>
</p>

> [!NOTE]
> **特別感謝**
>
> - **測試與回饋** — Eason Zhong
> - **影片處理** — Likely7（[Veyra-NRVideo](https://github.com/Likely7/Veyra-NRVideo)）、Daniil Sokolyuk（[video2dlssnr](https://github.com/DaniilSokolyuk/video2dlssnr/tree/v1.4.1)）、gdd00 / LumeCraft Labs（[NGU-ce](https://github.com/LumeCraft-Labs/NGU-ce)）
> - **神經渲染與補幀** — ShortFuse 與 RankFTW（DLSS NR）、Xchen991（[RTX30-Broadcast-FrameGen](https://github.com/Xchen991/RTX30-Broadcast-FrameGen)）
> - **編解碼與光流** — FFmpeg、VideoLAN、OpenCV，以及 [DIS 與 DeepFlow 的研究團隊](../../THIRD_PARTY_NOTICES.md#special-thanks)

## ✨ 主要功能

- 可在 **本機影片**、**HDMI 擷取卡** 和 **PlayStation 串流** 三種輸入來源之間自由切換。
- 使用 **Halcyon MEMC** 進行 2 倍補幀。硬體支援時，也能選用 **NVIDIA VFG** 或 **Intel XeSS-FG**，最高可達 4 倍補幀。
- 在 **HUD** 面板開啟準星保護與字幕防殘影，減少補幀時的殘影和細部紋理閃爍。
- 當遊戲的風格化濾鏡讓畫面偏黃或偏藍時，開啟**自動白平衡**可減輕色偏，讓畫面看起來更自然、更舒適。
- 播放 HDR 影片。若片源為 SDR，可使用 **RTX 影片超解析度**、**AMD FSR 1** 或 **NVIDIA 影像縮放（NIS）** 提升解析度。
- 使用支援的 RTX 顯示卡時，可在「神經渲染 → 啟用神經渲染」調整畫面細節和色調。開啟「光流 → 顯示光流」，即可查看物體在相鄰影格間的移動方向。
- 錄製擷取卡或主機串流的畫面時，會保留遊戲音效和遊戲內的 HUD。Halcyon 的操作介面和效能數據不會出現在錄影檔中。

<a name="requirements"></a>

## 💻 系統需求

- Windows 10 或 11（x64）及支援 Direct3D 12 和 Shader Model 6.2 的顯示卡。
- 擷取 HDMI 訊號需要擷取卡。使用 PS 串流時，電腦和主機須連上同一個區域網路，PS4 或 PS5 須已開機並啟用遙控遊玩。

## 🖥️ 顯示卡相容性

| 功能 | NVIDIA | AMD | Intel |
| :--- | :---: | :---: | :---: |
| Halcyon MEMC | ✅ | ✅ | ✅ |
| NVIDIA VFG | RTX 30+ | ❌ | ❌ |
| Intel XeSS-FG | ✅ | ✅ | ✅ |
| DLSS NR 神經渲染 | RTX 20+ | ❌ | ❌ |
| RTX 影片超解析度 / RTX HDR | RTX 20+ | ❌ | ❌ |
| FSR 1 / NIS / NGU | ✅ | ✅ | ✅ |
| 自動白平衡 / HUD 保護 | ✅ | ✅ | ✅ |
| NVOFA 光流 | GTX 16+ | ❌ | ❌ |
| FidelityFX / DIS 光流 | ✅ | ✅ | ✅ |
| NVIDIA Reflex | GTX 900+ | ❌ | ❌ |
| 硬體編解碼器 | NVENC | VCN | QSV |

> 可用功能和補幀倍率取決於所選的顯示卡、驅動程式和執行階段元件。螢幕更新率也會限制每秒能顯示的影格數。

## 📦 快速上手

1. 若使用 Windows 免安裝版，請將 ZIP 壓縮檔完整解壓縮到有寫入權限的資料夾。執行檔、DLL 和 `runtime` 資料夾須維持原有的相對位置。若下載的是原始碼，請先[從原始碼建置](#build)。
2. 執行 `Halcyon-Vision.exe`，在預覽區選擇輸入來源。之後可透過 Halcyon 名稱旁的選單切換來源。
3. 按 **F11** 進入全螢幕，按 **Esc** 離開。移動滑鼠即可再次顯示操作介面。

| 輸入來源 | 操作方式 |
| --- | --- |
| **開啟影片** | 選擇本機檔案。在「輸入 → 音軌」切換音軌，按一下「×1.0」調整播放速度。 |
| **擷取卡** | 在「輸入」選擇裝置和音訊來源。第一次使用時，建議將視訊設定保留為「自動」，再按一下「開始擷取」。 |
| **PS 串流** | 選擇 PS4 或 PS5，輸入主機在區域網路內的 IPv4 位址並完成配對。選好控制器後，按一下「開始串流」。 |

<details>
<summary>透過區域網路配對 PlayStation 主機</summary>

按一下「匯入配對」，選擇從 chiaki-ng 匯出的設定檔。也可以自行輸入數字或 Base64 格式的「帳戶 ID」，再到 PS5 的「連結裝置」或 PS4 的「新增裝置」取得 8 位數配對碼。輸入配對碼後，按一下「配對主機」。

Halcyon 會為目前的 Windows 使用者儲存一台主機的配對資料，透過區域網路直接連線，無須登入 PSN。請妥善保管匯出的設定檔，避免公開分享。

</details>

## 🎮 補幀與重複影格處理

補幀和移除重複影格的功能預設為關閉。如果遊戲以 **30 FPS** 執行，而擷取卡輸出 **60 Hz** 訊號，請在「補幀 → 重複影格處理」選擇 **60→30**，再開啟 **2 倍補幀**，目標幀率就是 60 FPS。若以 120 Hz 擷取 40 FPS 的遊戲畫面，請選擇 **120→40**。播放本機影片時，程式會依照檔案內的時間戳記播放。

若要切換顯示卡，請開啟「設定 → 硬體 → 運算顯示卡」。下次開啟影片、開始擷取或連線至主機時，新設定就會生效。

## 🎥 錄製

在「設定 → 錄製」選擇儲存資料夾和檔案格式。看到擷取卡或主機串流的畫面後，按一下左下角的「開始錄製」。按一下計時器即可停止。

| 封裝格式 | 視訊編碼 |
| --- | --- |
| MP4、MKV | H.264、HEVC、VP9 |
| MOV | H.264、HEVC |
| WebM | VP9 |

錄製時，HDR 畫面會轉換為 BT.709 SDR。如果錄製意外中斷，請選取原本的儲存資料夾，再按一下「修復未完成錄製」。程式會將可讀取的片段另存成新檔，並保留原始檔案。

## 🌐 介面語言

透過「設定」旁的語言選單，可切換德文、英文、西班牙文（拉丁美洲）、法文、義大利文、日文、韓文、葡萄牙文（巴西）、簡體中文和繁體中文。

## 💾 設定與檔案

更新前請先備份錄影檔和設定。下列資料夾與執行檔位於同一個目錄。

| 資料夾 | 內容 |
| --- | --- |
| `data/` | 播放、擷取及錄製設定、編碼器快取，以及由 Windows 加密保護的主機配對資料 |
| `recordings/` | 錄影檔的預設儲存位置 |
| `weights/` | 自行匯入的 madVR NGU 權重（選用） |

<a name="build"></a>

## 🛠️ 從原始碼建置

安裝 PowerShell 7.2 以上版本、Rust（x64 MSVC）、Visual Studio C++ 建置工具、Windows SDK 和 MSYS2 UCRT64。依照[建置指南](../build.md)備妥外部 SDK、Intel 標頭檔和 FFmpeg 原始碼，再到存放庫根目錄執行下列命令。

```powershell
pwsh -File .\build.ps1 -Action Build
.\target\release\halcyon-vision.exe
```

<details>
<summary>執行測試及製作免安裝版</summary>

執行 `pwsh -File .\build.ps1 -Action Test` 即可執行預設測試。備妥執行階段元件和授權聲明後，執行 `pwsh -File .\build.ps1 -Action Package`，即可在 `dist/` 產生 Windows x64 免安裝版 ZIP 壓縮檔並驗證內容。

</details>

## ⚖️ 授權條款

Halcyon-Vision 原創的播放器程式碼、著色器及建置指令碼採用 [MIT 授權條款](../../LICENSE)。授權範圍不含圖示、第三方 SDK、執行階段元件及模型權重。

獨立的 PlayStation 串流輔助程式使用 chiaki-ng，遵循 AGPL-3.0-only 及其 OpenSSL 例外條款。輔助程式、相關修補檔和其他相依元件的授權資訊請參閱[第三方聲明](../../THIRD_PARTY_NOTICES.md)。
