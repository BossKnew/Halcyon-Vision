<div align="center">

<img src="../icon.png" alt="Halcyon-Vision のアイコン" width="120" height="120">

# Halcyon Vision

**Windows でローカル動画を再生したり、HDMI キャプチャカードや PS4・PS5 からの映像をリアルタイムで視聴・録画したりできます。**

[![バージョン – v1.0.0](https://img.shields.io/badge/version-v1.0.0-4146c4?style=for-the-badge&labelColor=313f53)](https://github.com/BossKnew/Halcyon-Vision/releases/tag/v1.0.0)
[![対応 OS – Windows 10 / 11（x64）](https://img.shields.io/badge/platform-Windows%2010%20or%2011%20%28x64%29-814dbc?style=for-the-badge&labelColor=313f53)](#requirements)
[![ライセンス – MIT](https://img.shields.io/badge/license-MIT-ff51a6?style=for-the-badge&labelColor=313f53)](../../LICENSE)

[English](../../README.md) | [Español](README_es.md) | **[日本語](README_ja.md)** | [简体中文](README_zh-Hans.md) | [繁體中文](README_zh-Hant.md)

</div>

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="../media/halcyon-poster.jpg">
    <source type="image/avif" srcset="../media/halcyon-compare-6s.avif">
    <img src="../media/halcyon-compare-6s.webp" width="736" alt="ゲームの昼と夜のシーンを左右で比較。左はキャプチャした元の映像（30 FPS）、右は Halcyon Vision でニューラルレンダリングを有効にした映像（60 FPS）。">
  </picture>
</p>

> [!NOTE]
> **謝辞**
>
> - **テストとフィードバック** — Eason Zhong
> - **映像処理** — Likely7（[Veyra-NRVideo](https://github.com/Likely7/Veyra-NRVideo)）、Daniil Sokolyuk（[video2dlssnr](https://github.com/DaniilSokolyuk/video2dlssnr/tree/v1.4.1)）、gdd00 / LumeCraft Labs（[NGU-ce](https://github.com/LumeCraft-Labs/NGU-ce)）
> - **レンダリングとフレーム生成** — ShortFuse、RankFTW（DLSS NR）、Xchen991（[RTX30-Broadcast-FrameGen](https://github.com/Xchen991/RTX30-Broadcast-FrameGen)）
> - **コーデックとオプティカルフロー** — FFmpeg、VideoLAN、OpenCV、[DIS と DeepFlow の研究者の皆さま](../../THIRD_PARTY_NOTICES.md#special-thanks)

## ✨ 主な機能

- **ローカル動画**、**HDMI キャプチャカード**、**PlayStation のリモートプレイ**の 3 つの入力をいつでも切り替えられます。
- フレーム生成で映像の動きを滑らかにできます。**Halcyon MEMC** ではフレームレートを 2 倍に、対応 GPU で **NVIDIA VFG** または **Intel XeSS-FG** を使うと最大 4 倍に引き上げられます。
- **HUD** パネルでは、フレーム生成時に生じる照準や字幕の残像、細かなテクスチャのちらつきを軽減できます。
- ゲームの演出用フィルターで画面が黄色や青に偏って見えるときは、**自動ホワイトバランス**で色かぶりを抑え、自然な色合いに近づけられます。
- HDR 動画を再生できます。SDR 映像のアップスケーリングには **RTX Video Super Resolution**、**AMD FSR 1**、**NVIDIA Image Scaling** が使えます。
- 対応する RTX GPU では「**NR → ニューラルレンダリングを有効化**」で映像の細部や色調を調整できます。「**フロー → オプティカルフローを表示**」をオンにすると、フレーム間の動きを確認できます。
- ゲームの音声と HUD を含めて録画できます。Halcyon の操作パネルやパフォーマンス表示は録画に映り込みません。

<a name="requirements"></a>

## 💻 動作環境

- Windows 10 または 11（x64）と、Direct3D 12 および Shader Model 6.2 に対応した GPU が必要です。
- HDMI 入力にはキャプチャカードを接続してください。リモートプレイを使う場合は、PS4 または PS5 の電源を入れ、リモートプレイを有効にして、PC と同じローカルネットワークに接続してください。

## 🖥️ GPU 別の対応機能

| 機能 | NVIDIA | AMD | Intel |
| :--- | :---: | :---: | :---: |
| Halcyon MEMC | ✅ | ✅ | ✅ |
| NVIDIA VFG | RTX 30+ | ❌ | ❌ |
| Intel XeSS-FG | ✅ | ✅ | ✅ |
| DLSS NR ニューラルレンダリング | RTX 20+ | ❌ | ❌ |
| RTX Video Super Resolution / RTX HDR | RTX 20+ | ❌ | ❌ |
| FSR 1 / NIS / NGU | ✅ | ✅ | ✅ |
| 自動ホワイトバランス / HUD 保護 | ✅ | ✅ | ✅ |
| NVOFA オプティカルフロー | GTX 16+ | ❌ | ❌ |
| FidelityFX / DIS オプティカルフロー | ✅ | ✅ | ✅ |
| NVIDIA Reflex | GTX 900+ | ❌ | ❌ |
| ハードウェアコーデック | NVENC | VCN | QSV |

> 利用できる機能とフレーム生成の倍率は、選択した GPU、ドライバー、インストール済みのランタイムによって異なります。実際に表示できるフレーム数はディスプレイのリフレッシュレートにも左右されます。

## 📦 クイックスタート

1. Windows ポータブル版の ZIP ファイルを、書き込み可能なフォルダーに展開します。実行ファイル、DLL、`runtime` フォルダーの位置関係は変えないでください。ソースコードからビルドする場合は「[ソースからのビルド](#build)」を参照してください。
2. `Halcyon-Vision.exe` を起動し、プレビュー画面で入力を選びます。後から切り替えるには、Halcyon の名前の横にあるメニューを開きます。
3. **F11** キーで全画面表示に切り替え、**Esc** キーで元に戻します。操作パネルが隠れたら、マウスを動かすと再び表示されます。

| 入力 | 操作 |
| --- | --- |
| **動画を開く** | ファイルを選びます。「入力 → 音声トラック」で音声を切り替えられます。再生速度を変えるには「×1.0」をクリックします。 |
| **キャプチャカード** | 「入力」でキャプチャ機器と音声入力を選びます。初回は映像設定を「自動」のままにして「キャプチャ開始」をクリックします。 |
| **PSストリーム** | PS4 または PS5 を選び、本体のプライベート IPv4 アドレスを入力してペアリングします。コントローラーを選び、「開始」をクリックします。 |

<details>
<summary>ローカルネットワーク上の PlayStation とペアリングする</summary>

すでに chiaki-ng をお使いの場合は、「登録を読込」をクリックし、chiaki-ng からエクスポートした設定ファイルを開きます。

手動でペアリングする場合は、「アカウント ID」に数値または Base64 形式の ID を入力します。PS5 では「機器をリンク」、PS4 では「機器を登録する」を選びます。本体に表示された 8 桁の登録番号を Halcyon に入力し、「ペアリング」をクリックします。

Halcyon は、現在の Windows ユーザー用に本体 1 台分の登録情報を保存します。ローカルネットワーク経由で直接接続するため、PSN へのサインインは不要です。エクスポートした設定ファイルは他の人と共有しないでください。

</details>

## 🎮 フレーム生成と重複フレームの除去

初期設定ではどちらもオフです。ゲームが **30 FPS** で動作し、キャプチャカードが **60 Hz** の信号を出力している場合は、「フレーム → 重複フレーム」で **60→30** を選びます。次に **2×** のフレーム生成を有効にすると、目標フレームレートが 60 FPS になります。40 FPS のゲームを 120 Hz でキャプチャする場合は **120→40** を選びます。ローカル動画はファイルのタイムスタンプに従って再生されます。

GPU を切り替えるには「設定 → ハード → 処理用 GPU」を開きます。変更は、次に動画を開いたとき、キャプチャを開始したとき、またはゲーム機に接続したときに反映されます。

## 🎥 録画

「設定 → 録画」で保存先とファイル形式を選びます。キャプチャカードやゲーム機の映像が表示されたら、画面左下の「録画開始」をクリックします。録画を停止するには、録画時間の表示をクリックします。

| ファイル形式 | 映像コーデック |
| --- | --- |
| MP4、MKV | H.264、HEVC、VP9 |
| MOV | H.264、HEVC |
| WebM | VP9 |

録画時には HDR 映像が SDR（BT.709）に変換されます。録画が途中で中断した場合は、元の保存先フォルダーを選び直し、「未完了の録画を修復」をクリックしてください。元のファイルを残したまま、読み取れる部分を新しいファイルに保存します。

## 🌐 表示言語

「設定」の横にある言語メニューで、ドイツ語、英語、スペイン語（ラテンアメリカ）、フランス語、イタリア語、日本語、韓国語、ポルトガル語（ブラジル）、中国語（簡体字）、中国語（繁体字）を選べます。

## 💾 設定とファイル

アップデートの前に、録画ファイルと設定をバックアップしてください。以下のフォルダーは実行ファイルと同じ場所にあります。

| フォルダー | 内容 |
| --- | --- |
| `data/` | 再生・キャプチャ・録画の設定、エンコーダーのキャッシュ、Windows で保護されたゲーム機の登録情報 |
| `recordings/` | 録画ファイルの既定の保存先 |
| `weights/` | 別途インポートした madVR NGU のモデルの重み（任意） |

<a name="build"></a>

## 🛠️ ソースからのビルド

PowerShell 7.2 以降、Rust（x64 MSVC）、Visual Studio の C++ ビルドツール、Windows SDK、MSYS2 UCRT64 をインストールします。[ビルドガイド](../build.md)に従って外部 SDK、Intel のヘッダーファイル、FFmpeg のソースコードを準備し、リポジトリのルートで次のコマンドを実行します。

```powershell
pwsh -File .\build.ps1 -Action Build
.\target\release\halcyon-vision.exe
```

<details>
<summary>テストの実行とポータブル版の作成</summary>

`pwsh -File .\build.ps1 -Action Test` で標準のテストを実行できます。必要なランタイムとライセンス表記のファイルをすべて用意してから `pwsh -File .\build.ps1 -Action Package` を実行すると、`dist/` に Windows x64 用の ZIP ファイルが作成され、内容が検証されます。

</details>

## ⚖️ ライセンス

Halcyon-Vision 独自のプレーヤーコード、シェーダー、ビルドスクリプトには [MIT ライセンス](../../LICENSE)が適用されます。アイコン、サードパーティ製 SDK、ランタイムライブラリ、モデルの重みは対象外です。

PlayStation 用の補助プログラムは別プロセスで動作し、OpenSSL 例外条項付きの AGPL-3.0-only に基づいて chiaki-ng を使用しています。補助プログラム、パッチ、その他の依存関係については、[サードパーティに関するお知らせ](../../THIRD_PARTY_NOTICES.md)をご覧ください。
