use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
use windows_core::PWSTR;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Language {
    #[default]
    En,
    Hans,
    Hant,
    Es,
    Fr,
    Ja,
    De,
    Ko,
    Pt,
    It,
}

impl Language {
    pub const ALL: [Self; 10] =
        [Self::Hans, Self::Hant, Self::En, Self::Fr, Self::De, Self::It, Self::Ja, Self::Ko, Self::Pt, Self::Es];

    pub fn menu_index(self) -> usize {
        Self::ALL.iter().position(|&language| language == self).unwrap()
    }

    pub fn self_name(self) -> &'static str {
        [
            "English",
            "简体中文",
            "繁體中文",
            "Español",
            "Français",
            "日本語",
            "Deutsch",
            "한국어",
            "Português",
            "Italiano",
        ][self as usize]
    }

    pub fn locale(self) -> &'static str {
        ["en-US", "zh-Hans", "zh-Hant", "es-419", "fr-FR", "ja-JP", "de-DE", "ko-KR", "pt-BR", "it-IT"][self as usize]
    }

    pub fn from_locale(tag: &str) -> Option<Self> {
        let lower = tag.trim().to_ascii_lowercase();
        let mut subtags = lower.split(['-', '_']);
        match subtags.next()? {
            "en" => Some(Self::En),
            // In a Chinese language tag the script comes before the region.
            // The first subtag after zh also covers the legacy zh-CHT name.
            "zh" => Some(if matches!(subtags.next(), Some("hant" | "cht" | "hk" | "mo" | "tw")) {
                Self::Hant
            } else {
                Self::Hans
            }),
            "es" => Some(Self::Es),
            "fr" => Some(Self::Fr),
            "ja" => Some(Self::Ja),
            "de" => Some(Self::De),
            "ko" => Some(Self::Ko),
            "pt" => Some(Self::Pt),
            "it" => Some(Self::It),
            _ => None,
        }
    }

    pub fn system() -> Self {
        let (mut count, mut length) = (0, 0);
        if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut length) }.is_err()
            || length == 0
        {
            return Self::En;
        }
        let mut names = vec![0; length as usize];
        let result = unsafe {
            GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, Some(PWSTR(names.as_mut_ptr())), &mut length)
        };
        result.map_or(Self::En, |()| Self::from_preferred_ui_languages(&names))
    }

    fn from_preferred_ui_languages(names: &[u16]) -> Self {
        names
            .split(|code| *code == 0)
            .take_while(|name| !name.is_empty())
            .find_map(|name| Self::from_locale(&String::from_utf16_lossy(name)))
            .unwrap_or_default()
    }

    pub fn text(self, key: Text) -> &'static str {
        STRINGS[key as usize][self as usize]
    }

    // Only the narrow settings tabs need short labels. The corresponding
    // page headings keep the full translations.
    pub fn settings_tab(self, key: Text) -> &'static str {
        match (self, key) {
            (Self::Fr, Text::Recording) => "Enreg.",
            (Self::Fr, Text::Restore) => "Réinit.",
            (Self::De, Text::Restore) => "Reset",
            (Self::It, Text::Recording) => "Registra",
            (Self::It, Text::About) => "Info",
            (Self::Ja, Text::Hardware) => "ハード",
            (Self::Ja, Text::About) => "製品情報",
            _ => self.text(key),
        }
    }

    pub fn decimal(self, value: f64) -> String {
        self.localize_number(format!("{value:.2}"))
    }

    pub fn fps(self, value: f64) -> String {
        self.localize_number(format!("{value:.1}"))
    }

    fn localize_number(self, text: String) -> String {
        if matches!(self, Self::Es | Self::Fr | Self::De | Self::Pt | Self::It) { text.replace('.', ",") } else { text }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Text {
    NativeHdr,
    NativeFgFailed,
    Start,
    Stop,
    Fullscreen,
    ExitFullscreenHint,
    Performance,
    Collapse,
    Dedup,
    Vrr,
    Low,
    Medium,
    High,
    Zero,
    Flow,
    Ready,
    NoSignal,
    Busy,
    Simulated,
    NoInput,
    Capture,
    Unique,
    Target,
    Output,
    Generated,
    Held,
    Skipped,
    Timeouts,
    Copy,
    Deduplicate,
    Queue,
    Upload,
    OpticalFlow,
    Generation,
    Alignment,
    Present,
    DisplayEstimate,
    Submitted,
    Interval,
    FirstFrame,
    CaptureSettings,
    Resolution,
    RefreshRate,
    CaptureFormat,
    CaptureAudio,
    Auto,
    Off,
    EmbeddedAudio,
    Cancel,
    AudioDelay,
    AudioUnavailable,
    Quality,
    PeakBrightness,
    AutoPeak,
    PeakFallback,
    Sharpness,
    FsrAttenuation,
    FsrTip,
    NisTip,
    MiddleGray,
    Contrast,
    Saturation,
    WindowsHdrOff,
    RtxVideoUnavailable,
    RtxVsr,
    RtxHdr,
    VideoEnhancement,
    Upscaler,
    Checking,
    BalancedLatency,
    Vsync,
    OriginalSubmit,
    OriginalScanout,
    Reflex,
    On,
    ReflexXell,
    ReflexWait,
    OpenVideo,
    CloseVideo,
    Play,
    Pause,
    Replay,
    VideoFiles,
    AllFiles,
    VideoUnavailable,
    System,
    Light,
    Dark,
    Input,
    Frames,
    Image,
    Sync,
    Engine,
    Factor,
    Motion,
    Delay,
    Latency,
    Seek,
    Device,
    Refresh,
    Apply,
    DisplaySync,
    FileClock,
    ImportNgu,
    Imported,
    NotImported,
    InvalidNgu,
    NguMode,
    Precision,
    VeryHigh,
    NguInstallFailed,
    FlowTab,
    FlowPreset,
    FlowScale,
    FlowOverlay,
    FlowUnavailable,
    NrTab,
    NeuralRendering,
    NrScale,
    NrLatency,
    NrMotion,
    NrStyle,
    DefaultStyle,
    NaturalStyle,
    CinematicStyle,
    NrIntensity,
    NrLocalTone,
    NrLocalStructure,
    NrSkinStructure,
    AutoSkinMask,
    EnableNr,
    OfficialEdition,
    CompatibleEdition,
    VfgOption,
    ModelPreset,
    ClassicA,
    FastB,
    NrUnavailable,
    Dashboard,
    Resources,
    DedicatedMemory,
    FrameRate,
    FrameLow,
    LongestInterval,
    Stutters,
    SubmissionLatency,
    LatencyDetails,
    ProcessingTime,
    XellWait,
    Inactive,
    Unavailable,
    SignalSource,
    VideoFile,
    FramePacing,
    DashboardTab,
    WhiteBalance,
    ShadesOfGray,
    GrayEdge,
    SmartBalance,
    BalanceLock,
    OriginalView,
    VsrStandard,
    VsrHighBitrate,
    DynamicRange,
    AudioFormat,
    NoAudio,
    UniqueFps,
    QualityTier,
    Model,
    Official,
    Compatible,
    SystemMemory,
    BalanceAnalysis,
    XessPresent,
    SyncPresent,
    VfgPerformance,
    BoostAcceleration,
    DuplicateFrames,
    TipVfg,
    TipMemc,
    TipXess,
    TipBoost,
    TipHalfRate,
    TipThirdRate,
    TipAutoDedup,
    TipNvofa,
    TipFidelityFx,
    TipDis,
    TipVsr,
    TipStandard,
    TipHighBitrate,
    TipWhiteBalance,
    VfgSlow,
    Fallbacks,
    NoFallbacks,
    Settings,
    Interface,
    ColorMode,
    Theme,
    ViceCity,
    Cyberpunk,
    Zelda,
    Recording,
    Hardware,
    Restore,
    ComputeGpu,
    CurrentGpu,
    NextGpu,
    GpuPending,
    GpuMissing,
    HdrFallback,
    GpuDetecting,
    GenerationUnavailable,
    About,
    OpenSourceProjects,
    Copyright,
    SpecialThanks,
    ResetDefaults,
    ConfirmReset,
    ResetKeepsAppearance,
    Confirm,
    SaveFailed,
    Close,
    ChooseInput,
    Card,
    PsStreaming,
    AudioTrack,
    LocalPlay,
    Console,
    VideoSource,
    CardSource,
    Address,
    PairingCode,
    PairConsole,
    ImportConsole,
    Forget,
    Passcode,
    StreamStart,
    StreamStop,
    Bitrate,
    Gamepad,
    Deadzone,
    PairHint,
    InvalidPair,
    PairFailed,
    Pairing,
    ImportFailed,
    StreamFailed,
    Connecting,
    PinRequired,
    ConfirmForget,
    NeedLan,
    StreamFps,
    StreamCodec,
    StreamUnavailable,
    PairingUnavailable,
    AccountId,
    NguSharp,
    SpeedUltra,
    SpeedFast,
    SpeedMedium,
    SpeedSlow,
    Hud,
    HudAll,
    DynamicHud,
    AntiFlicker,
    HudLock,
    Crosshair,
    SubtitleHold,
    FpsOverlay,
    FpsSize,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Large,
    Small,
    HudHint,
    TipHudAll,
    TipDynamicHud,
    TipAntiFlicker,
    TipHudLock,
    TipCrosshair,
    TipSubtitleHold,
    Encoder,
    VideoCodec,
    Container,
    AudioCodec,
    SampleRate,
    AvgRate,
    OriginalSize,
    HardwareCodecs,
    CpuOnly,
    Decoder,
    RateFallback,
    CaptureChanged,
    StartRec,
    StopRec,
    RecPath,
    RecSize,
    RecFps,
    RecSound,
    RecBrowse,
    RecOpen,
    RecRepair,
    RecRepairOk,
    RecFound,
    RecFat,
    RecSpace,
    RecOk,
    RecError,
    RecWorking,
    RecSaving,
    RecSlow,
}

// Keep each translation key on one row in language order.
// Capitalize the first word and main words in Latin-script labels. Keep articles,
// prepositions and conjunctions within a phrase lowercase. Preserve product names,
// units and sentence case in explanatory text.
#[rustfmt::skip]
static STRINGS: [[&str; 10]; Text::RecSlow as usize + 1] = [
    ["Native HDR · Upscaling and RTX HDR Paused", "原生 HDR · 上采样和 RTX HDR 已暂停", "原生 HDR · 升頻與 RTX HDR 已暫停", "HDR Nativo · Escalado y RTX HDR en Pausa", "HDR Natif · Mise à l’Échelle et RTX HDR en Pause", "ネイティブ HDR · アップスケーリングと RTX HDR を一時停止", "Natives HDR · Skalierung und RTX HDR Pausiert", "네이티브 HDR · 업스케일링 및 RTX HDR 일시 중지", "HDR Nativo · Upscaling e RTX HDR em Pausa", "HDR Nativo · Upscaling e RTX HDR in Pausa"],
    ["HDR · Frame Generation Unavailable", "HDR 补帧不可用，正在播放原帧", "HDR 補幀不可用，正在播放原幀", "HDR · Interpolación no Disponible", "HDR · Interpolation Indisponible", "HDR · フレーム生成を利用できません", "HDR · Frame-Generierung nicht Verfügbar", "HDR · 프레임 생성 사용 불가", "HDR · Interpolação Indisponível", "HDR · Interpolazione non Disponibile"],
    ["Start Capture", "开始采集", "開始擷取", "Iniciar Captura", "Démarrer la Capture", "キャプチャ開始", "Aufnahme Starten", "캡처 시작", "Iniciar Captura", "Avvia Acquisizione"],
    ["Stop Capture", "停止采集", "停止擷取", "Detener Captura", "Arrêter la Capture", "キャプチャ停止", "Aufnahme Stoppen", "캡처 중지", "Parar Captura", "Ferma Acquisizione"],
    ["Fullscreen", "全屏", "全螢幕", "Pantalla Completa", "Plein Écran", "全画面", "Vollbild", "전체 화면", "Tela Cheia", "Schermo Intero"],
    ["Press Esc to exit fullscreen", "按 Esc 退出全屏", "按 Esc 離開全螢幕", "Presiona Esc para salir de pantalla completa", "Appuyez sur Échap pour quitter le plein écran", "Esc キーで全画面表示を終了", "Esc drücken, um den Vollbildmodus zu verlassen", "Esc 키를 눌러 전체 화면 종료", "Pressione Esc para sair da tela cheia", "Premi Esc per uscire dallo schermo intero"],
    ["Performance", "性能", "效能", "Rendimiento", "Performances", "パフォーマンス", "Leistung", "성능", "Desempenho", "Prestazioni"],
    ["Collapse", "收起", "收合", "Contraer", "Réduire", "折りたたむ", "Einklappen", "접기", "Recolher", "Riduci"],
    ["Auto Deduplication", "自动去重", "自動去除重複影格", "Quitar Duplicados Automáticamente", "Suppression Auto des Doublons", "重複フレームを自動除去", "Duplikate Automatisch Entfernen", "중복 프레임 자동 제거", "Remoção Automática de Duplicados", "Rimozione Automatica Duplicati"],
    ["Variable Refresh Rate", "可变刷新率", "可變更新頻率", "Frecuencia Variable (VRR)", "Fréquence Variable (VRR)", "可変リフレッシュレート", "Variable Bildwiederholrate", "가변 주사율", "Taxa de Atualização Variável", "Frequenza Variabile (VRR)"],
    ["Low", "低", "低", "Baja", "Faible", "低", "Niedrig", "낮음", "Baixa", "Bassa"],
    ["Medium", "中", "中", "Media", "Moyenne", "中", "Mittel", "중간", "Média", "Media"],
    ["High", "高", "高", "Alta", "Élevée", "高", "Hoch", "높음", "Alta", "Alta"],
    ["Zero Vectors", "零运动矢量", "零運動向量", "Vectores Nulos", "Vecteurs Nuls", "ゼロベクトル", "Nullvektoren", "제로 벡터", "Vetores Nulos", "Vettori Nulli"],
    ["Optical Flow", "光流", "光流", "Flujo Óptico", "Flux Optique", "オプティカルフロー", "Optischer Fluss", "옵티컬 플로", "Fluxo Óptico", "Flusso Ottico"],
    ["Ready", "就绪", "就緒", "Listo", "Prêt", "準備完了", "Bereit", "준비됨", "Pronto", "Pronto"],
    ["No Signal", "无信号", "無訊號", "Sin Señal", "Aucun Signal", "信号なし", "Kein Signal", "신호 없음", "Sem Sinal", "Nessun Segnale"],
    ["Capture Unavailable", "无法采集", "無法擷取", "Captura no Disponible", "Capture Indisponible", "キャプチャ不可", "Aufnahme nicht Verfügbar", "캡처할 수 없음", "Captura Indisponível", "Acquisizione non Disponibile"],
    ["Simulated Input", "模拟输入", "模擬輸入", "Entrada Simulada", "Entrée Simulée", "シミュレーション入力", "Simuliertes Signal", "시뮬레이션 입력", "Entrada Simulada", "Ingresso Simulato"],
    ["No Capture Device", "无采集设备", "沒有擷取裝置", "Sin Dispositivo de Captura", "Aucun Périphérique de Capture", "キャプチャ機器なし", "Kein Aufnahmegerät", "캡처 장치 없음", "Sem Dispositivo de Captura", "Nessun Dispositivo di Acquisizione"],
    ["Capture", "采集", "擷取", "Captura", "Capture", "キャプチャ", "Aufnahme", "캡처", "Captura", "Acquisizione"],
    ["After Dedup", "去重后", "去重後", "Sin Duplicados", "Sans Doublons", "重複除去後", "Ohne Duplikate", "중복 제거 후", "Sem Duplicados", "Senza Duplicati"],
    ["Target", "目标", "目標", "Objetivo", "Cible", "目標", "Ziel", "목표", "Meta", "Obiettivo"],
    ["Output", "输出", "輸出", "Salida", "Sortie", "出力", "Ausgabe", "출력", "Saída", "Uscita"],
    ["Generated", "生成", "產生", "Generados", "Générées", "生成", "Generiert", "생성", "Gerados", "Generati"],
    ["Held", "保持", "保留", "Retenidos", "Maintenues", "保持", "Gehalten", "유지", "Mantidos", "Mantenuti"],
    ["Skipped", "跳过", "略過", "Omitidos", "Ignorées", "スキップ", "Übersprungen", "건너뜀", "Ignorados", "Saltati"],
    ["Timeouts", "超时", "逾時", "Tiempos Agotados", "Délais Dépassés", "タイムアウト", "Zeitüberschreitungen", "시간 초과", "Tempo Esgotado", "Timeout"],
    ["Capture Copy", "采集拷贝", "擷取複製", "Copia de Captura", "Copie de Capture", "キャプチャのコピー", "Aufnahmekopie", "캡처 복사", "Cópia de Captura", "Copia di Acquisizione"],
    ["Deduplication", "去重", "去除重複影格", "Deduplicación", "Déduplication", "重複除去", "Duplikatentfernung", "중복 제거", "Deduplicação", "Deduplicazione"],
    ["Queue", "排队", "佇列", "Cola", "File", "キュー", "Warteschlange", "대기열", "Fila", "Coda"],
    ["Upload and Conversion", "上传与转换", "上傳與轉換", "Carga y Conversión", "Transfert et Conversion", "転送と変換", "Upload und Konvertierung", "업로드 및 변환", "Envio e Conversão", "Caricamento e Conversione"],
    ["Optical Flow", "光流", "光流", "Flujo Óptico", "Flux Optique", "オプティカルフロー", "Optischer Fluss", "옵티컬 플로", "Fluxo Óptico", "Flusso Ottico"],
    ["Frame Generation", "补帧", "補幀", "Generación de Fotogramas", "Génération d’Images", "フレーム生成", "Frame-Generierung", "프레임 생성", "Geração de Quadros", "Generazione di Fotogrammi"],
    ["Alignment", "帧对齐", "影格對齊", "Alineación", "Alignement", "フレーム整列", "Frame-Ausrichtung", "프레임 정렬", "Alinhamento", "Allineamento"],
    ["Present", "呈现", "呈現", "Presentación", "Présentation", "表示", "Darstellung", "표시", "Apresentação", "Presentazione"],
    ["To Display (DXGI est.)", "上屏延迟（DXGI 估算）", "顯示延遲（DXGI 估算）", "A Pantalla (est. DXGI)", "À l’Écran (est. DXGI)", "画面まで（DXGI 推定）", "Bis zur Anzeige (DXGI)", "화면까지(DXGI 추정)", "Até a Tela (est. DXGI)", "A Schermo (Stima DXGI)"],
    ["Submitted", "已提交", "已提交", "Enviados", "Soumises", "送出", "Übergeben", "제출됨", "Enviados", "Inviati"],
    ["Frame Interval", "出帧间隔", "影格間隔", "Intervalo de Fotogramas", "Intervalle d’Affichage", "フレーム間隔", "Frameintervall", "프레임 간격", "Intervalo de Quadros", "Intervallo Fotogrammi"],
    ["First Frame", "首帧", "首個影格", "Primer Fotograma", "Première Image", "初回フレーム", "Erstes Bild", "첫 프레임", "Primeiro Quadro", "Primo Fotogramma"],
    ["Capture Settings", "采集设置", "擷取設定", "Configuración de Captura", "Paramètres de Capture", "キャプチャ設定", "Aufnahmeeinstellungen", "캡처 설정", "Configurações de Captura", "Impostazioni di Acquisizione"],
    ["Resolution", "分辨率", "解析度", "Resolución", "Résolution", "解像度", "Auflösung", "해상도", "Resolução", "Risoluzione"],
    ["Refresh Rate", "刷新率", "更新頻率", "Frecuencia de Actualización", "Fréquence de Rafraîchissement", "リフレッシュレート", "Bildwiederholrate", "주사율", "Taxa de Atualização", "Frequenza di Aggiornamento"],
    ["Video Format", "视频格式", "視訊格式", "Formato de Video", "Format Vidéo", "映像形式", "Videoformat", "영상 형식", "Formato de Vídeo", "Formato Video"],
    ["Capture Audio", "采集音频", "擷取音訊", "Audio de Captura", "Audio de Capture", "キャプチャ音声", "Aufnahmeaudio", "캡처 오디오", "Áudio da Captura", "Audio Acquisito"],
    ["Automatic", "自动", "自動", "Automático", "Automatique", "自動", "Automatisch", "자동", "Automático", "Automatico"],
    ["Off", "关闭", "關閉", "Desactivado", "Désactivé", "オフ", "Aus", "끄기", "Desativado", "Disattivato"],
    ["Embedded Audio", "内嵌音频", "內嵌音訊", "Audio Integrado", "Audio Intégré", "埋め込み音声", "Eingebettetes Audio", "내장 오디오", "Áudio Incorporado", "Audio Incorporato"],
    ["Cancel", "取消", "取消", "Cancelar", "Annuler", "キャンセル", "Abbrechen", "취소", "Cancelar", "Annulla"],
    ["Audio Delay", "音频延迟", "音訊延遲", "Retardo de Audio", "Délai Audio", "音声遅延", "Audioverzögerung", "오디오 지연", "Atraso do Áudio", "Ritardo Audio"],
    ["Capture Audio Unavailable", "无法采集音频", "無法擷取音訊", "Audio de Captura no Disponible", "Audio de Capture Indisponible", "キャプチャ音声を取得できません", "Aufnahmeaudio nicht Verfügbar", "캡처 오디오를 사용할 수 없음", "Áudio da Captura Indisponível", "Audio Acquisito non Disponibile"],
    ["Quality", "质量", "畫質", "Calidad", "Qualité", "品質", "Qualität", "품질", "Qualidade", "Qualità"],
    ["Peak Brightness (nits)", "峰值亮度（尼特）", "峰值亮度（尼特）", "Brillo Máximo (nits)", "Luminosité Maximale (nits)", "ピーク輝度（nit）", "Spitzenhelligkeit (Nits)", "최대 밝기(nit)", "Brilho Máximo (nits)", "Luminosità di Picco (nit)"],
    ["Auto Peak", "自动峰值", "自動峰值", "Pico Auto.", "Pic Auto", "ピーク自動", "Auto-Spitze", "최대 밝기 자동", "Pico Auto.", "Picco Auto"],
    ["Auto · 400*", "自动 · 默认 400", "自動 · 預設 400", "Auto · 400*", "Auto · 400*", "自動 · 既定400", "Auto · 400*", "자동 · 기본 400", "Auto · 400*", "Auto · 400*"],
    ["Sharpness (%)", "锐化强度（%）", "銳利度（%）", "Nitidez (%)", "Netteté (%)", "シャープネス（%）", "Schärfe (%)", "선명도 (%)", "Nitidez (%)", "Nitidezza (%)"],
    ["Sharpening Attenuation", "锐化衰减", "銳化衰減", "Atenuación de Nitidez", "Atténuation de Netteté", "シャープネス減衰", "Schärfeabsenkung", "선명도 감쇠", "Atenuação da Nitidez", "Attenuazione Nitidezza"],
    ["0.0–2.0. Lower values sharpen more.", "范围 0.0～2.0，数值越小越锐利。", "範圍 0.0～2.0，數值越小越銳利。", "De 0 a 2. Un valor menor da más nitidez.", "De 0 à 2. Plus la valeur est faible, plus l’image est nette.", "0～2。小さいほどシャープになります。", "0 bis 2. Kleine Werte schärfen stärker.", "0~2. 값이 작을수록 더 선명합니다.", "De 0 a 2. Valores menores dão mais nitidez.", "Da 0 a 2. Valori inferiori aumentano la nitidezza."],
    ["0–100%. Higher values sharpen more.", "范围 0～100%，数值越大越锐利。", "範圍 0～100%，數值越大越銳利。", "De 0 a 100 %. Un valor mayor da más nitidez.", "De 0 à 100 %. Plus la valeur est élevée, plus l’image est nette.", "0～100%。大きいほどシャープになります。", "0 bis 100 %. Große Werte schärfen stärker.", "0~100%. 값이 클수록 더 선명합니다.", "De 0 a 100%. Valores maiores dão mais nitidez.", "Da 0 a 100%. Valori più alti aumentano la nitidezza."],
    ["Middle Gray (nits)", "中间灰（尼特）", "中間灰階（尼特）", "Gris Medio (nits)", "Gris Moyen (nits)", "中間グレー（nit）", "Mittelgrau (Nits)", "중간 회색(nit)", "Cinza Médio (nits)", "Grigio Medio (nit)"],
    ["Contrast (%)", "对比度（%）", "對比度（%）", "Contraste (%)", "Contraste (%)", "コントラスト（%）", "Kontrast (%)", "대비(%)", "Contraste (%)", "Contrasto (%)"],
    ["Saturation (%)", "饱和度（%）", "飽和度（%）", "Saturación (%)", "Saturation (%)", "彩度（%）", "Sättigung (%)", "채도(%)", "Saturação (%)", "Saturazione (%)"],
    ["Windows HDR Is Off", "Windows HDR 未开启", "Windows HDR 未開啟", "HDR de Windows Desactivado", "HDR Windows Désactivé", "Windows HDR はオフです", "Windows-HDR ist Aus", "Windows HDR 꺼짐", "HDR do Windows Desativado", "HDR di Windows Disattivato"],
    ["Unavailable", "不可用", "無法使用", "No Disponible", "Indisponible", "使用不可", "Nicht Verfügbar", "사용할 수 없음", "Indisponível", "Non Disponibile"],
    ["RTX VSR"; 10],
    ["RTX HDR"; 10],
    ["Video Enhancement", "画质增强", "畫質增強", "Mejora de Imagen", "Amélioration Vidéo", "映像補正", "Bildverbesserung", "화면 향상", "Melhoria de Imagem", "Miglioramento Video"],
    ["Upscaling Algorithm", "上采样算法", "升頻演算法", "Algoritmo de Reescalado", "Algorithme de Mise à l’Échelle", "アップスケーリング方式", "Skalierungsalgorithmus", "업스케일링 알고리즘", "Algoritmo de Ampliação", "Algoritmo di Upscaling"],
    ["Checking…", "检测中…", "檢查中…", "Comprobando…", "Vérification…", "確認中…", "Wird Geprüft…", "확인 중…", "Verificando…", "Verifica…"],
    ["Balanced", "均衡模式", "均衡模式", "Equilibrada", "Équilibrée", "バランス", "Ausgewogen", "균형", "Equilibrada", "Bilanciata"],
    ["Vertical Sync", "垂直同步", "垂直同步", "Sincronización Vertical", "Synchronisation Verticale", "垂直同期", "Vertikale Synchronisierung", "수직 동기화", "Sincronização Vertical", "Sincronizzazione Verticale"],
    ["Original Frame Submission Latency", "原帧提交延迟", "原始影格提交延遲", "Envío del Fotograma Original", "Soumission de l’Image Source", "元フレームの送信遅延", "Übergabe des Originalbilds", "원본 프레임 제출 지연", "Envio do Quadro Original", "Invio del Fotogramma Originale"],
    ["Original Frame Display Latency (est.)", "原帧上屏延迟（估算）", "原始影格顯示延遲（估算）", "Fotograma en Pantalla (est.)", "Affichage de l’Image Source (est.)", "元フレームの表示遅延（推定）", "Anzeige des Originalbilds (Geschätzt)", "원본 프레임 표시 지연(추정)", "Exibição do Quadro Original (est.)", "Visualizzazione Originale (Stima)"],
    ["NVIDIA Reflex Low Latency", "NVIDIA Reflex 低延迟", "NVIDIA Reflex 低延遲", "NVIDIA Reflex de Baja Latencia", "NVIDIA Reflex à Faible Latence", "NVIDIA Reflex 低遅延", "NVIDIA Reflex Niedrige Latenz", "NVIDIA Reflex 저지연", "NVIDIA Reflex de Baixa Latência", "NVIDIA Reflex a Bassa Latenza"],
    ["On", "开启", "開啟", "Activado", "Activé", "オン", "Ein", "켜짐", "Ativado", "Attivo"],
    ["Managed by XeLL", "由 XeLL 管理", "由 XeLL 管理", "Gestionado por XeLL", "Géré par XeLL", "XeLL が管理", "Von XeLL Verwaltet", "XeLL에서 관리", "Gerenciado pelo XeLL", "Gestito da XeLL"],
    ["Reflex Sleep", "Reflex 等待", "Reflex 等待", "Espera de Reflex", "Attente Reflex", "Reflex スリープ", "Reflex-Wartezeit", "Reflex 대기", "Espera do Reflex", "Attesa Reflex"],
    ["Open Video", "打开视频", "開啟影片", "Abrir Video", "Ouvrir une Vidéo", "動画を開く", "Video Öffnen", "동영상 열기", "Abrir Vídeo", "Apri Video"],
    ["Close Video", "关闭视频", "關閉影片", "Cerrar Video", "Fermer la Vidéo", "動画を閉じる", "Video Schließen", "동영상 닫기", "Fechar Vídeo", "Chiudi Video"],
    ["Play", "播放", "播放", "Reproducir", "Lire", "再生", "Abspielen", "재생", "Reproduzir", "Riproduci"],
    ["Pause", "暂停", "暫停", "Pausar", "Pause", "一時停止", "Pause", "일시 정지", "Pausar", "Pausa"],
    ["Replay", "重播", "重播", "Repetir", "Relire", "もう一度再生", "Erneut Abspielen", "다시 재생", "Repetir", "Ricomincia"],
    ["Video Files", "视频文件", "影片檔案", "Archivos de Video", "Fichiers Vidéo", "動画ファイル", "Videodateien", "동영상 파일", "Arquivos de Vídeo", "File Video"],
    ["All Files", "所有文件", "所有檔案", "Todos los Archivos", "Tous les Fichiers", "すべてのファイル", "Alle Dateien", "모든 파일", "Todos os Arquivos", "Tutti i File"],
    ["Video Unavailable", "无法播放视频", "無法播放影片", "No se Pudo Reproducir el Video", "Vidéo Indisponible", "動画を再生できません", "Video nicht Verfügbar", "동영상을 재생할 수 없음", "Vídeo Indisponível", "Video non Disponibile"],
    ["System", "系统", "系統", "Sistema", "Système", "システム", "System", "시스템", "Sistema", "Sistema"],
    ["Light", "浅色", "淺色", "Claro", "Clair", "ライト", "Hell", "라이트", "Claro", "Chiaro"],
    ["Dark", "深色", "深色", "Oscuro", "Sombre", "ダーク", "Dunkel", "다크", "Escuro", "Scuro"],
    ["Input", "输入", "輸入", "Entrada", "Entrée", "入力", "Eingang", "입력", "Entrada", "Ingresso"],
    ["Frames", "补帧", "補幀", "Cuadros", "Images", "フレーム", "Frames", "프레임", "Quadros", "Frame"],
    ["Image", "画质", "畫質", "Imagen", "Image", "画質", "Bild", "화질", "Imagem", "Immagine"],
    ["Sync", "同步", "同步", "Sinc.", "Synchro", "同期", "Sync", "동기화", "Sinc.", "Sinc."],
    ["Engine", "算法", "演算法", "Algoritmo", "Algorithme", "アルゴリズム", "Algorithmus", "알고리즘", "Algoritmo", "Algoritmo"],
    ["Multiplier", "倍率", "倍率", "Multiplicador", "Multiplicateur", "倍率", "Multiplikator", "배율", "Multiplicador", "Moltiplicatore"],
    ["Motion Vectors", "运动矢量", "運動向量", "Vectores de Movimiento", "Vecteurs de Mouvement", "動きベクトル", "Bewegungsvektoren", "모션 벡터", "Vetores de Movimento", "Vettori di Movimento"],
    ["Latency & Sync", "延迟与同步", "延遲與同步", "Latencia y Sincronización", "Latence et Synchronisation", "遅延と同期", "Latenz und Synchronisierung", "지연 및 동기화", "Latência e Sincronização", "Latenza e Sincronizzazione"],
    ["Latency Mode", "延迟模式", "延遲模式", "Modo de Latencia", "Mode de Latence", "遅延モード", "Latenzmodus", "지연 모드", "Modo de Latência", "Modalità di Latenza"],
    ["Seek", "播放进度", "播放進度", "Posición", "Position de Lecture", "再生位置", "Wiedergabeposition", "재생 위치", "Posição", "Posizione"],
    ["Capture Device", "采集设备", "擷取裝置", "Dispositivo de Captura", "Périphérique de Capture", "キャプチャ機器", "Aufnahmegerät", "캡처 장치", "Dispositivo de Captura", "Dispositivo di Acquisizione"],
    ["Refresh", "刷新", "重新整理", "Actualizar", "Actualiser", "更新", "Aktualisieren", "새로 고침", "Atualizar", "Aggiorna"],
    ["Apply", "应用", "套用", "Aplicar", "Appliquer", "適用", "Übernehmen", "적용", "Aplicar", "Applica"],
    ["Display Sync", "显示同步", "顯示同步", "Sincronización de Pantalla", "Synchronisation de l’Écran", "ディスプレイ同期", "Bildsynchronisierung", "화면 동기화", "Sincronização da Tela", "Sincronizzazione Schermo"],
    ["Controlled by Video Playback", "由视频播放控制", "由影片播放控制", "Controlado por el Video", "Géré par la Lecture Vidéo", "動画の再生に合わせて調整", "Durch Wiedergabe Gesteuert", "동영상 재생에 따라 제어", "Controlado pela Reprodução", "Gestito dalla Riproduzione"],
    ["Import ZIP", "导入权重", "匯入權重", "Importar ZIP", "Importer ZIP", "ZIP を読込", "ZIP Laden", "ZIP 가져오기", "Importar ZIP", "Importa ZIP"],
    ["Imported", "已导入", "已匯入", "Importado", "Importé", "読込済み", "Importiert", "가져옴", "Importado", "Importato"],
    ["Not Imported", "未导入", "未匯入", "No Importado", "Non Importé", "未読込", "Nicht Importiert", "가져오지 않음", "Não Importado", "Non Importato"],
    ["Invalid madVR NGU weights. Choose the original Halcyon-NGU-weights-v1.zip.", "权重校验失败。请选择未经修改的 Halcyon-NGU-weights-v1.zip。", "權重驗證失敗。請選擇原始的 Halcyon-NGU-weights-v1.zip。", "Pesos no válidos. Elige Halcyon-NGU-weights-v1.zip sin modificar.", "Poids invalides. Choisissez le fichier Halcyon-NGU-weights-v1.zip original.", "NGU の重みが無効です。元の Halcyon-NGU-weights-v1.zip を選択してください。", "Ungültige Gewichte. Originaldatei Halcyon-NGU-weights-v1.zip wählen.", "NGU 가중치가 잘못되었습니다. 원본 Halcyon-NGU-weights-v1.zip을 선택하세요.", "Pesos inválidos. Escolha o Halcyon-NGU-weights-v1.zip original.", "Pesi non validi. Scegli Halcyon-NGU-weights-v1.zip originale."],
    ["Mode", "模式", "模式", "Modo", "Mode", "モード", "Modus", "모드", "Modo", "Modalità"],
    ["Precision", "计算精度", "運算精度", "Precisión", "Précision", "演算精度", "Präzision", "정밀도", "Precisão", "Precisione"],
    ["Very High", "极高", "極高", "Muy Alta", "Très Haute", "最高", "Sehr Hoch", "매우 높음", "Muito Alta", "Molto Alta"],
    ["Cannot Import madVR NGU Weights", "无法导入 madVR NGU 权重", "無法匯入 madVR NGU 權重", "No se Pudo Importar madVR NGU", "Importation madVR NGU Impossible", "madVR NGU の読込に失敗しました", "madVR NGU-Import Fehlgeschlagen", "madVR NGU 가져오기 실패", "Falha ao Importar madVR NGU", "Importazione madVR NGU Fallita"],
    ["Flow", "光流", "光流", "Flujo", "Flux", "フロー", "Fluss", "흐름", "Fluxo", "Flusso"],
    ["Quality Preset", "质量预设", "品質預設", "Preajuste de Calidad", "Préréglage de Qualité", "品質プリセット", "Qualitätsstufe", "품질 프리셋", "Predefinição de Qualidade", "Preset Qualità"],
    ["Flow Resolution Scale", "光流分辨率比例", "光流解析度比例", "Resolución de Flujo", "Résolution du Flux", "フロー解像度の倍率", "Flussauflösung", "옵티컬 플로 해상도 비율", "Resolução de Fluxo", "Risoluzione del Flusso"],
    ["Show Optical Flow", "显示光流", "顯示光流", "Mostrar Flujo Óptico", "Afficher le Flux Optique", "オプティカルフローを表示", "Optischen Fluss Anzeigen", "옵티컬 플로 표시", "Mostrar Fluxo Óptico", "Mostra Flusso Ottico"],
    ["Optical Flow Unavailable", "光流不可用", "光流無法使用", "Flujo Óptico no Disponible", "Flux Optique Indisponible", "オプティカルフローを利用できません", "Optischer Fluss nicht Verfügbar", "옵티컬 플로 사용 불가", "Fluxo Óptico Indisponível", "Flusso Ottico non Disponibile"],
    ["NR", "神经渲染", "神經渲染", "NR", "NR", "NR", "NR", "NR", "NR", "NR"],
    ["Neural Rendering", "神经渲染", "神經渲染", "Renderizado Neuronal", "Rendu Neuronal", "ニューラルレンダリング", "Neuronales Rendering", "신경망 렌더링", "Renderização Neural", "Rendering Neurale"],
    ["Inference Resolution", "推理分辨率比例", "推論解析度比例", "Resolución de Inferencia", "Résolution d’Inférence", "推論解像度", "Inferenzauflösung", "추론 해상도", "Resolução de Inferência", "Risoluzione di Inferenza"],
    ["NR Latency", "NR 延迟", "NR 延遲", "Latencia NR", "Latence NR", "NR 遅延", "NR-Latenz", "NR 지연", "Latência NR", "Latenza NR"],
    ["Motion Vectors", "运动矢量", "運動向量", "Movimiento", "Mouvement", "動きベクトル", "Bewegung", "모션 벡터", "Movimento", "Movimento"],
    ["Style Preset", "风格预设", "風格預設", "Estilo", "Style", "スタイル", "Stil", "스타일", "Estilo", "Stile"],
    ["Default", "默认", "預設", "Predeterminado", "Par Défaut", "デフォルト", "Standard", "기본", "Padrão", "Predefinito"],
    ["Natural", "自然", "自然", "Natural", "Naturel", "ナチュラル", "Natürlich", "자연스러움", "Natural", "Naturale"],
    ["Cinematic", "电影感", "電影感", "Cinematográfico", "Cinéma", "シネマティック", "Filmisch", "시네마틱", "Cinematográfico", "Cinematografico"],
    ["NR Intensity (%)", "总强度（%）", "總強度（%）", "Intensidad NR (%)", "Intensité NR (%)", "NR 強度（%）", "NR-Stärke (%)", "NR 강도 (%)", "Intensidade NR (%)", "Intensità NR (%)"],
    ["Local Tone (%)", "局部色调（%）", "局部色調（%）", "Tono Local (%)", "Ton Local (%)", "局所トーン（%）", "Lokaler Ton (%)", "로컬 톤 (%)", "Tom Local (%)", "Tono Locale (%)"],
    ["Local Structure (%)", "局部结构（%）", "局部結構（%）", "Estructura Local (%)", "Structure Locale (%)", "局所構造（%）", "Lokale Struktur (%)", "로컬 구조 (%)", "Estrutura Local (%)", "Struttura Locale (%)"],
    ["Skin Texture (%)", "皮肤纹理（%）", "皮膚紋理（%）", "Textura de Piel (%)", "Texture de Peau (%)", "肌の質感（%）", "Hautstruktur (%)", "피부 질감(%)", "Textura da Pele (%)", "Texture della Pelle (%)"],
    ["Auto Skin Mask", "自动皮肤遮罩", "自動皮膚遮罩", "Máscara de Piel Automática", "Masque de Peau Auto", "自動スキンマスク", "Automatische Hautmaske", "자동 피부 마스크", "Máscara de Pele Automática", "Maschera Pelle Automatica"],
    ["Enable Neural Rendering", "启用神经渲染", "啟用神經渲染", "Activar Renderizado Neuronal", "Activer le Rendu Neuronal", "ニューラルレンダリングを有効化", "Neuronales Rendering Aktivieren", "신경망 렌더링 사용", "Ativar Renderização Neural", "Attiva Rendering Neurale"],
    ["Official (RTX 50)", "官方版（RTX 50）", "官方版（RTX 50）", "Oficial (RTX 50)", "Officielle (RTX 50)", "公式版（RTX 50）", "Offiziell (RTX 50)", "공식판 (RTX 50)", "Oficial (RTX 50)", "Ufficiale (RTX 50)"],
    ["Compatible (RTX 20+)", "兼容版（RTX 20+）", "相容版（RTX 20+）", "Compatible (RTX 20+)", "Compatible (RTX 20+)", "互換版（RTX 20+）", "Kompatibel (RTX 20+)", "호환판 (RTX 20+)", "Compatível (RTX 20+)", "Compatibile (RTX 20+)"],
    ["NVIDIA VFG (RTX 30+)", "NVIDIA VFG（RTX 30+）", "NVIDIA VFG（RTX 30+）", "NVIDIA VFG (RTX 30+)", "NVIDIA VFG (RTX 30+)", "NVIDIA VFG（RTX 30+）", "NVIDIA VFG (RTX 30+)", "NVIDIA VFG (RTX 30+)", "NVIDIA VFG (RTX 30+)", "NVIDIA VFG (RTX 30+)"],
    ["Model Preset", "模型预设", "模型預設", "Modelo", "Modèle", "モデルプリセット", "Modell", "모델 프리셋", "Modelo", "Modello"],
    ["Preset A · Classic", "预设 A（经典）", "預設 A（經典）", "A · Clásico", "A · Classique", "A（クラシック）", "A · Klassisch", "A · 클래식", "A · Clássico", "A · Classico"],
    ["Preset B · Fast", "预设 B（快速）", "預設 B（快速）", "B · Rápido", "B · Rapide", "B（高速）", "B · Schnell", "B · 고속", "B · Rápido", "B · Veloce"],
    ["Requires GeForce RTX 20–50 Series", "需要 GeForce RTX 20 至 50 系显卡", "需要 GeForce RTX 20 至 50 系顯示卡", "Requiere GeForce RTX Serie 20–50", "Nécessite une GeForce RTX Série 20 à 50", "GeForce RTX 20～50 シリーズが必要です", "GeForce RTX Serie 20–50 Erforderlich", "GeForce RTX 20~50 시리즈 필요", "Requer GeForce RTX Série 20–50", "Richiede GeForce RTX Serie 20–50"],
    ["Dashboard", "仪表盘", "儀表板", "Panel", "Tableau de Bord", "ダッシュボード", "Übersicht", "대시보드", "Painel", "Panoramica"],
    ["System Resources", "资源占用", "資源使用量", "Recursos del Sistema", "Ressources Système", "リソース使用率", "Systemauslastung", "리소스 사용량", "Recursos do Sistema", "Risorse di Sistema"],
    ["VRAM","独立显存","獨立顯存","VRAM","VRAM","VRAM","VRAM","VRAM","VRAM","VRAM"],
    ["Output FPS","输出帧率","輸出幀率","FPS de Salida","FPS de Sortie","出力 FPS","Ausgabe-FPS","출력 FPS","FPS de Saída","FPS in Uscita"],
    ["Per-Frame 1% Low","逐帧 1% Low","逐幀 1% Low","1% Low por Fotograma","1% Low par Image","フレーム別 1% Low","1% Low je Frame","프레임별 1% Low","1% Low por Quadro","1% Low per Fotogramma"],
    ["Longest Interval","最长帧间隔","最長幀間隔","Intervalo Máximo","Intervalle Maximal","最長フレーム間隔","Längstes Intervall","최장 프레임 간격","Maior Intervalo","Intervallo Massimo"],
    ["Stutters","卡顿次数","卡頓次數","Tirones","Saccades","カクつき回数","Ruckler","끊김 횟수","Engasgos","Scatti"],
    ["Submission Latency", "提交延迟", "提交延遲", "Latencia de Envío", "Délai de Soumission", "送信遅延", "Übergabelatenz", "제출 지연", "Latência de Envio", "Latenza di Invio"],
    ["Latency Breakdown","延迟明细","延遲明細","Detalle de Latencia","Détail des Latences","遅延の内訳","Latenzdetails","지연 세부 정보","Detalhes de Latência","Dettagli Latenza"],
    ["Processing Time","处理耗时","處理耗時","Procesamiento","Traitement","処理時間","Verarbeitung","처리 시간","Processamento","Elaborazione"],
    ["XeLL Wait","XeLL 等待","XeLL 等待","Espera XeLL","Attente XeLL","XeLL 待機","XeLL-Wartezeit","XeLL 대기","Espera XeLL","Attesa XeLL"],
    ["Standby", "待命", "待命", "En Espera", "En Veille", "待機中", "Standby", "대기", "Em Espera", "In Attesa"],
    ["Unavailable","不可用","無法使用","No Disponible","Indisponible","利用不可","Nicht Verfügbar","사용 불가","Indisponível","Non Disponibile"],
    ["Source", "输入源", "輸入來源", "Fuente", "Source", "ソース", "Quelle", "입력 소스", "Fonte", "Sorgente"],
    ["Video File", "视频文件", "影片檔案", "Archivo de Video", "Fichier Vidéo", "動画ファイル", "Videodatei", "동영상 파일", "Arquivo de Vídeo", "File Video"],
    ["Output FPS over Time", "输出帧率趋势", "輸出幀率趨勢", "Evolución de los FPS", "Évolution des FPS", "出力 FPS の推移", "FPS-Verlauf", "출력 FPS 추이", "Histórico de FPS", "Andamento degli FPS"],
    ["Overview", "仪表盘", "儀表板", "Panel", "Aperçu", "概要", "Übersicht", "대시보드", "Painel", "Riepilogo"],
    ["Auto White Balance","自动白平衡","自動白平衡","Balance de Blancos Auto.","Balance des Blancs Auto","自動ホワイトバランス","Autom. Weißabgleich","자동 화이트 밸런스","Balanço de Branco Auto.","Bilanciamento Bianco Auto."],
    ["Shades of Gray","亮部加权","亮部加權","Tonos de Gris","Nuances de Gris","グレーシェード","Graustufen","그레이 셰이드","Tons de Cinza","Tonalità di Grigio"],
    ["Gray Edge","灰边缘","灰邊緣","Bordes Grises","Contours Gris","グレーエッジ","Graukanten","그레이 에지","Bordas Cinza","Bordi Grigi"],
    ["Adaptive","自适应","自適應","Adaptativo","Adaptatif","適応型","Adaptiv","적응형","Adaptativo","Adattivo"],
    ["Lock", "锁定", "鎖定", "Bloquear", "Verrouiller", "固定", "Sperren", "고정", "Bloquear", "Blocca"],
    ["Original", "原画对照", "原畫對照", "Original", "Original", "元の映像", "Original", "원본", "Original", "Originale"],
    ["Standard","标准","標準","Estándar","Standard","標準","Standard","표준","Padrão","Standard"],
    ["High Bitrate", "高码率", "高位元率", "Alta Tasa de Bits", "Haut Débit", "高ビットレート", "Hohe Bitrate", "고비트레이트", "Alta Taxa de Bits", "Bitrate Elevato"],
    ["Dynamic Range","动态范围","動態範圍","Rango Dinámico","Plage Dynamique","ダイナミックレンジ","Dynamikumfang","다이내믹 레인지","Faixa Dinâmica","Gamma Dinamica"],
    ["Audio Format","音频格式","音訊格式","Formato de Audio","Format Audio","音声形式","Audioformat","오디오 형식","Formato de Áudio","Formato Audio"],
    ["No Audio Track","无音轨","無音軌","Sin Pista de Audio","Aucune Piste Audio","音声トラックなし","Keine Tonspur","오디오 트랙 없음","Sem Faixa de Áudio","Nessuna Traccia Audio"],
    ["FPS after Deduplication", "去重后帧率", "去重後幀率", "FPS sin Duplicados", "FPS sans Doublons", "重複除去後の FPS", "FPS ohne Duplikate", "중복 제거 후 FPS", "FPS sem Duplicados", "FPS senza Duplicati"],
    ["Quality","质量档位","品質檔位","Calidad","Qualité","画質","Qualität","품질","Qualidade","Qualità"],
    ["Model","模型","模型","Modelo","Modèle","モデル","Modell","모델","Modelo","Modello"],
    ["Official","官方版","官方版","Oficial","Officiel","公式版","Offiziell","공식","Oficial","Ufficiale"],
    ["Compatible","兼容版","相容版","Compatible","Compatible","互換版","Kompatibel","호환","Compatível","Compatibile"],
    ["RAM","内存","記憶體","RAM","RAM","RAM","RAM","RAM","RAM","RAM"],
    ["White Balance Analysis","白平衡分析","白平衡分析","Análisis de Balance de Blancos","Analyse de la Balance des Blancs","ホワイトバランス解析","Weißabgleichsanalyse","화이트 밸런스 분석","Análise do Balanço de Branco","Analisi del Bilanciamento del Bianco"],
    ["Intel XeSS-FG Present Call","Intel XeSS-FG 呈现","Intel XeSS-FG 呈現","Llamada Present de Intel XeSS-FG","Appel Present de Intel XeSS-FG","Intel XeSS-FG Present 呼び出し","Intel XeSS-FG Present-Aufruf","Intel XeSS-FG Present 호출","Chamada Present do Intel XeSS-FG","Chiamata Present di Intel XeSS-FG"],
    ["DXGI Present Call","DXGI 呈现","DXGI 呈現","Llamada Present de DXGI","Appel Present de DXGI","DXGI Present 呼び出し","DXGI Present-Aufruf","DXGI Present 호출","Chamada Present do DXGI","Chiamata Present di DXGI"],
    ["Halcyon Boost"; 10],
    ["Halcyon Boost Acceleration", "Halcyon Boost 加速", "Halcyon Boost 加速", "Aceleración Halcyon Boost", "Accélération Halcyon Boost", "Halcyon Boost で高速化", "Halcyon Boost-Beschleunigung", "Halcyon Boost 가속", "Aceleração Halcyon Boost", "Accelerazione Halcyon Boost"],
    ["Duplicate Frames", "重复帧处理", "重複影格處理", "Fotogramas Repetidos", "Images en Double", "重複フレーム", "Doppelte Frames", "중복 프레임", "Quadros Repetidos", "Fotogrammi Duplicati"],
    ["Best frame generation quality", "最佳补帧质量", "最佳補幀品質", "La mejor calidad de interpolación", "Qualité d’interpolation optimale", "最高品質のフレーム生成", "Beste Qualität für die Zwischenbildberechnung", "최고 품질의 프레임 생성", "Melhor qualidade de interpolação", "Massima qualità di interpolazione"],
    ["Lightweight 2× motion compensation. Performance uses up to 640×360, Standard up to 960×540.", "轻量级 2× 运动补偿。性能档最高以 640×360 搜索运动，标准档最高为 960×540。", "輕量級 2× 動態補償。效能模式最高以 640×360 搜尋移動，標準模式最高為 960×540。", "Compensación de movimiento 2×. Rendimiento hasta 640×360 y Estándar hasta 960×540.", "Compensation de mouvement 2×. Performances jusqu’à 640×360 et Standard jusqu’à 960×540.", "軽量な 2× 動き補償。動き探索はパフォーマンスで最大 640×360、標準で最大 960×540。", "Leichte 2×-Bewegungskompensation. Leistung bis 640×360, Standard bis 960×540.", "가벼운 2× 움직임 보상. 성능 모드는 최대 640×360, 표준 모드는 최대 960×540으로 움직임을 검색합니다.", "Compensação de movimento 2×. Desempenho até 640×360 e Padrão até 960×540.", "Compensazione del movimento 2×. Prestazioni fino a 640×360 e Standard fino a 960×540."],
    ["Intel’s cross-vendor frame generation module", "Intel 补帧模块，支持多个品牌的显卡", "Intel 補幀模組，支援多個品牌的顯示卡", "Generación de fotogramas de Intel para varias marcas de GPU", "Génération d’images Intel pour différentes marques de GPU", "複数メーカーの GPU に対応する Intel のフレーム生成機能", "Intel-Frame-Generierung für GPUs verschiedener Hersteller", "여러 제조사의 GPU를 지원하는 Intel 프레임 생성 모듈", "Geração de quadros da Intel para GPUs de várias marcas", "Generazione di fotogrammi Intel per GPU di diversi produttori"],
    ["Speeds up VFG at 2× on High and at 3× or 4× on all quality levels", "加速 VFG 高画质 2× 和所有画质下的 3×、4× 补帧", "加速 VFG 高畫質 2× 及所有畫質下的 3×、4× 補幀", "Acelera VFG a 2× en calidad alta y a 3× o 4× en todas las calidades", "Accélère VFG à 2× en qualité élevée et à 3× ou 4× à tous les niveaux de qualité", "高画質の 2× と全画質の 3×、4× で VFG を高速化", "Beschleunigt VFG bei 2× in hoher Qualität sowie bei 3× und 4× in allen Qualitätsstufen", "고화질 2배 및 모든 화질의 3배·4배에서 VFG 가속", "Acelera o VFG em 2× na qualidade alta e em 3× ou 4× em todas as qualidades", "Accelera VFG a 2× con qualità alta e a 3× o 4× con qualsiasi qualità"],
    ["Recommended for console games locked at 30 fps", "适合帧率锁定在 30 FPS 的主机游戏", "適合鎖定 30 FPS 的主機遊戲", "Recomendado para juegos de consola limitados a 30 fps", "Conseillé pour les jeux sur console limités à 30 i/s", "30 fps 固定のコンソールゲームにおすすめ", "Empfohlen für Konsolenspiele mit festen 30 FPS", "30fps로 고정된 콘솔 게임에 권장", "Recomendado para jogos de console travados a 30 fps", "Consigliato per giochi su console bloccati a 30 fps"],
    ["Recommended for console games locked at 40 fps", "适合帧率锁定在 40 FPS 的主机游戏", "適合鎖定 40 FPS 的主機遊戲", "Recomendado para juegos de consola limitados a 40 fps", "Conseillé pour les jeux sur console limités à 40 i/s", "40 fps 固定のコンソールゲームにおすすめ", "Empfohlen für Konsolenspiele mit festen 40 FPS", "40fps로 고정된 콘솔 게임에 권장", "Recomendado para jogos de console travados a 40 fps", "Consigliato per giochi su console bloccati a 40 fps"],
    ["Removes duplicate frames adaptively. Detection may be imperfect.", "自适应去除重复帧，识别可能不完全准确", "自適應移除重複影格，辨識可能不完全準確", "Elimina los fotogramas duplicados de forma adaptativa. Puede haber errores de detección.", "Supprime les doublons de façon adaptative. La détection peut manquer de précision.", "重複フレームを自動で除去します。検出に誤りが生じる場合があります。", "Entfernt doppelte Bilder adaptiv. Die Erkennung kann fehlerhaft sein.", "중복 프레임을 자동으로 제거합니다. 감지가 부정확할 수 있습니다.", "Remove quadros duplicados de forma adaptativa. A detecção pode falhar.", "Rimuove in modo adattivo i fotogrammi duplicati. Il rilevamento può essere impreciso."],
    ["Not recommended", "不推荐使用", "不建議使用", "No recomendado", "Déconseillé", "非推奨", "Nicht empfohlen", "권장하지 않음", "Não recomendado", "Non consigliato"],
    ["Recommended", "推荐使用", "建議使用", "Recomendado", "Recommandé", "推奨", "Empfohlen", "권장", "Recomendado", "Consigliato"],
    ["Low processing cost", "计算开销较低", "運算負擔較低", "Bajo consumo de recursos", "Faible coût de calcul", "処理負荷が低い方式", "Geringe Rechenlast", "낮은 처리 부하", "Baixo custo de processamento", "Basso costo di elaborazione"],
    ["Recommended for NVIDIA GPUs", "适合 NVIDIA 显卡", "適用於 NVIDIA 顯示卡", "Recomendado para GPU NVIDIA", "Conseillé pour les GPU NVIDIA", "NVIDIA GPU におすすめ", "Empfohlen für NVIDIA-Grafikkarten", "NVIDIA 그래픽 카드에 권장", "Recomendado para GPUs NVIDIA", "Consigliato per GPU NVIDIA"],
    ["For low-quality video and streaming", "适合低画质视频和串流", "適合低畫質影片與串流", "Para videos de baja calidad y streaming", "Pour les vidéos de faible qualité et le streaming", "低画質の動画やストリーミング向け", "Für Videos niedriger Qualität und Streaming", "저화질 영상 및 스트리밍에 적합", "Para vídeos de baixa qualidade e streaming", "Per video di bassa qualità e streaming"],
    ["For high-quality video and console capture cards", "适合高画质视频和游戏主机采集画面", "適合高畫質影片與遊戲主機擷取畫面", "Para videos de alta calidad y capturadoras de consola", "Pour les vidéos de haute qualité et les cartes de capture de console", "高画質の動画やゲーム機のキャプチャーカード向け", "Für hochwertige Videos und Konsolen-Capture-Karten", "고화질 영상 및 콘솔 캡처 카드에 적합", "Para vídeos de alta qualidade e placas de captura de console", "Per video di alta qualità e schede di acquisizione per console"],
    ["Reduces color casts from stylized game filters", "缓解游戏风格化滤镜带来的色偏", "減輕遊戲風格化濾鏡造成的色偏", "Reduce las dominantes de color de los filtros de juego", "Atténue les dominantes de couleur dues aux filtres du jeu", "ゲームの演出用フィルターによる色かぶりを軽減します", "Verringert Farbstiche durch stilisierte Spielfilter", "게임 필터로 인한 색상 왜곡을 줄입니다", "Reduz desvios de cor causados pelos filtros do jogo", "Riduce le dominanti cromatiche dovute ai filtri di gioco"],
    ["⚠️ Performance limited. Frame generation target out of reach.", "⚠️性能受限，无法达到补帧目标", "⚠️效能受限，無法達到補幀目標", "⚠️ Rendimiento insuficiente para la tasa objetivo.", "⚠️ Performances insuffisantes pour la cadence cible.", "⚠️ 性能不足のため目標フレームレートに達しません", "⚠️ Leistung reicht für die Zielbildrate nicht aus.", "⚠️ 성능 제한으로 목표 프레임률에 도달할 수 없습니다", "⚠️ Desempenho insuficiente para a taxa desejada.", "⚠️ Prestazioni insufficienti per la frequenza richiesta."],
    ["Fallbacks and Limits", "本次回退与性能限制", "本次回退與效能限制", "Alternativas y Límites", "Replis et Limites", "制限とフォールバック", "Ersatzmodi und Grenzen", "대체 동작 및 제한", "Alternativas e Limites", "Alternative e Limiti"],
    ["None Recorded", "暂无记录", "暫無紀錄", "Sin Registros", "Aucun", "なし", "Keine", "없음", "Sem Registros", "Nessuno"],
    ["Settings", "设置", "設定", "Ajustes", "Paramètres", "設定", "Einstellungen", "설정", "Configurações", "Impostazioni"],
    ["Interface", "界面", "介面", "Interfaz", "Interface", "表示", "Anzeige", "화면", "Interface", "Interfaccia"],
    ["Color Mode", "外观模式", "外觀模式", "Modo de Color", "Mode de Couleur", "カラーモード", "Farbmodus", "화면 모드", "Modo de Cor", "Modalità Colore"],
    ["Theme", "主题", "佈景主題", "Tema", "Thème", "テーマ", "Design", "테마", "Tema", "Tema"],
    ["Vice City", "罪恶都市", "罪惡城市", "Vice City", "Vice City", "バイスシティ", "Vice City", "바이스 시티", "Vice City", "Vice City"],
    ["Cyberpunk", "赛博朋克", "電馭叛客", "Cyberpunk", "Cyberpunk", "サイバーパンク", "Cyberpunk", "사이버펑크", "Cyberpunk", "Cyberpunk"],
    ["Zelda", "塞尔达", "薩爾達", "Zelda", "Zelda", "ゼルダ", "Zelda", "젤다", "Zelda", "Zelda"],
    ["Recording", "录制", "錄製", "Grabación", "Enregistrement", "録画", "Aufnahme", "녹화", "Gravação", "Registrazione"],
    ["Hardware", "硬件", "硬體", "Hardware", "Matériel", "ハードウェア", "Hardware", "하드웨어", "Hardware", "Hardware"],
    ["Restore", "还原", "還原", "Restaurar", "Réinitialisation", "リセット", "Zurücksetzen", "초기화", "Restaurar", "Ripristino"],
    ["Compute GPU", "运算显卡", "運算顯示卡", "GPU de Cálculo", "GPU de Calcul", "処理用 GPU", "Berechnungs-GPU", "연산 GPU", "GPU de Processamento", "GPU di Calcolo"],
    ["In Use", "当前使用", "目前使用", "En Uso", "En Cours", "使用中", "Aktiv", "사용 중", "Em Uso", "In Uso"],
    ["Next Session", "下次使用", "下次使用", "Próxima Sesión", "Prochaine Session", "次回使用", "Nächste Sitzung", "다음 세션", "Próxima Sessão", "Prossima Sessione"],
    ["Saved. Applies on next start of playback, capture or streaming.", "已保存，下次打开视频、启动采集或串流时生效。", "已儲存，下次播放、擷取或串流時生效。", "Se aplicará en la próxima sesión.", "Pris en compte à la prochaine session.", "次の再生・キャプチャ・配信から適用されます。", "Gespeichert. Gilt ab der nächsten Sitzung.", "저장됨. 다음 세션부터 적용됩니다.", "Salvo. Válido a partir da próxima sessão.", "Salvato. Si applica dalla prossima sessione."],
    ["Selected GPU unavailable. Using automatic selection.", "所选显卡不可用，已自动选择。原偏好已保留。", "所選顯示卡無法使用，已自動選擇。", "GPU no disponible. Selección automática.", "GPU indisponible. Sélection automatique.", "選択した GPU が利用できないため自動選択します。", "GPU nicht verfügbar. Automatische Auswahl.", "선택한 GPU를 사용할 수 없어 자동 선택합니다.", "GPU indisponível. Seleção automática.", "GPU non disponibile. Selezione automatica."],
    [" (SDR Unavailable)", "（无可用 SDR）", "（無可用 SDR）", " (sin SDR)", " (SDR Indisponible)", "（SDR なし）", " (kein SDR)", " (SDR 없음)", " (sem SDR)", " (SDR Assente)"],
    ["Detecting…", "正在检测…", "正在偵測…", "Detectando…", "Détection…", "検出中…", "Wird Ermittelt…", "감지 중…", "Detectando…", "Rilevamento…"],
    ["No Frame Generation Available", "当前显卡无可用的补帧算法", "目前顯示卡無可用的補幀演算法", "Generación no Disponible", "Génération Indisponible", "利用可能なフレーム生成方式なし", "Keine Frame-Generierung Verfügbar", "사용 가능한 프레임 생성 방식 없음", "Geração de Quadros Indisponível", "Generazione Fotogrammi non Disponibile"],
    ["About", "关于", "關於", "Acerca de", "À Propos", "このアプリについて", "Info", "정보", "Sobre", "Informazioni"],
    ["Open-Source Projects", "使用的开源项目", "使用的開源專案", "Proyectos de Código Abierto", "Projets Open Source", "オープンソースプロジェクト", "Open-Source-Projekte", "오픈 소스 프로젝트", "Projetos de Código Aberto", "Progetti Open Source"],
    ["Copyright", "版权声明", "版權聲明", "Derechos de Autor", "Droits d’Auteur", "著作権", "Urheberrechte", "저작권", "Direitos Autorais", "Diritti d’Autore"],
    ["Special Thanks", "特别鸣谢", "特別鳴謝", "Agradecimientos Especiales", "Remerciements Particuliers", "謝辞", "Besonderer Dank", "특별 감사", "Agradecimentos Especiais", "Ringraziamenti Speciali"],
    ["Restore Defaults", "恢复默认配置", "還原預設設定", "Restaurar Valores Predeterminados", "Rétablir les Paramètres par Défaut", "既定の設定に戻す", "Standardwerte Wiederherstellen", "기본 설정 복원", "Restaurar Padrões", "Ripristina Impostazioni Predefinite"],
    ["Restore default capture and playback settings?", "是否将采集和播放设置恢复为默认值？", "要將擷取與播放設定還原為預設值嗎？", "¿Restaurar los ajustes de captura y reproducción?", "Rétablir les paramètres de capture et de lecture par défaut ?", "キャプチャと再生の設定を初期値に戻しますか？", "Aufnahme- und Wiedergabeeinstellungen zurücksetzen?", "캡처 및 재생 설정을 초기화할까요?", "Restaurar as configurações de captura e reprodução?", "Ripristinare le impostazioni di acquisizione e riproduzione?"],
    ["Language, color mode and theme will stay the same.", "语言、外观模式和主题将保持不变。", "語言、外觀模式和佈景主題將保持不變。", "Se conservarán el idioma, el modo de color y el tema.", "La langue, le mode de couleur et le thème seront conservés.", "言語、カラーモード、テーマは変更されません。", "Sprache, Farbmodus und Design bleiben erhalten.", "언어, 화면 모드, 테마는 유지됩니다.", "O idioma, o modo de cor e o tema serão mantidos.", "Lingua, modalità colore e tema resteranno invariati."],
    ["OK", "确定", "確定", "Aceptar", "OK", "OK", "OK", "확인", "Confirmar", "OK"],
    ["Could not save settings in the application folder.", "无法将设置保存到软件目录。", "無法將設定儲存到軟體目錄。", "No se pudo guardar la configuración en la carpeta de la aplicación.", "Impossible d’enregistrer les paramètres dans le dossier de l’application.", "アプリのフォルダーに設定を保存できませんでした。", "Die Einstellungen konnten nicht im Programmordner gespeichert werden.", "앱 폴더에 설정을 저장할 수 없습니다.", "Não foi possível salvar as configurações na pasta do aplicativo.", "Impossibile salvare le impostazioni nella cartella dell’applicazione."],
    ["Close", "关闭", "關閉", "Cerrar", "Fermer", "閉じる", "Schließen", "닫기", "Fechar", "Chiudi"],
    ["Choose a Source", "请选择输入源", "請選擇輸入來源", "Elige una Fuente", "Choisir la Source", "入力を選択", "Quelle Wählen", "입력 선택", "Escolha a Fonte", "Scegli la Sorgente"],
    ["Capture Card", "采集卡", "擷取卡", "Capturadora", "Carte de Capture", "キャプチャカード", "Capture-Karte", "캡처 카드", "Placa de Captura", "Scheda di Cattura"],
    ["PS Streaming", "PS 串流", "PS 串流", "Transmisión PS", "Streaming PS", "PSストリーム", "PS-Streaming", "PS 스트리밍", "Streaming PS", "Streaming PS"],
    ["Audio Track", "音轨", "音軌", "Pista de Audio", "Piste Audio", "音声トラック", "Tonspur", "오디오 트랙", "Faixa de Áudio", "Traccia Audio"],
    ["PlayStation · LAN", "PlayStation · 局域网", "PlayStation · 區域網路", "PlayStation · LAN", "PlayStation · LAN", "PlayStation · LAN", "PlayStation · LAN", "PlayStation · LAN", "PlayStation · LAN", "PlayStation · LAN"],
    ["Console", "主机", "主機", "Consola", "Console", "本体", "Konsole", "콘솔", "Console", "Console"],
    ["Video", "视频文件", "影片檔案", "Video", "Vidéo", "動画", "Video", "동영상", "Vídeo", "Video"],
    ["Capture", "采集卡", "擷取卡", "Captura", "Capture", "キャプチャ", "Capture", "캡처 카드", "Captura", "Acquisizione"],
    ["Console IP Address", "主机 IP 地址", "主機 IP 位址", "IP de la Consola", "IP de la Console", "本体の IP", "Konsolen-IP", "콘솔 IP", "IP do Console", "IP della Console"],
    ["8-Digit Pairing Code", "8 位配对码", "8 位配對碼", "Código de 8 Dígitos", "Code à 8 Chiffres", "登録番号（8 桁）", "8-Stelliger Code", "8자리 페어링 코드", "Código de 8 Dígitos", "Codice a 8 Cifre"],
    ["Pair", "配对主机", "配對主機", "Vincular", "Associer", "ペアリング", "Koppeln", "페어링", "Vincular", "Associa"],
    ["Import Pairing", "导入配对", "匯入配對", "Importar", "Importer", "登録を読込", "Importieren", "가져오기", "Importar", "Importa"],
    ["Unpair", "解除配对", "解除配對", "Desvincular", "Dissocier", "登録解除", "Entkoppeln", "페어링 해제", "Desvincular", "Dissocia"],
    ["Console PIN (Optional)", "主机 PIN（选填）", "主機 PIN（選填）", "PIN de la Consola (Opcional)", "PIN de la Console (Facultatif)", "本体 PIN（任意）", "Konsolen-PIN (Optional)", "콘솔 PIN(선택 사항)", "PIN do Console (Opcional)", "PIN della Console (Facoltativo)"],
    ["Start Streaming", "开始串流", "開始串流", "Iniciar", "Démarrer", "開始", "Starten", "시작", "Iniciar", "Avvia"],
    ["Stop Streaming", "停止串流", "停止串流", "Detener", "Arrêter", "停止", "Stoppen", "중지", "Parar", "Ferma"],
    ["Bitrate", "码率", "位元速率", "Tasa de Bits", "Débit", "ビットレート", "Bitrate", "비트 전송률", "Taxa de Bits", "Bitrate"],
    ["Controller", "手柄", "控制器", "Mando", "Manette", "コントローラー", "Controller", "컨트롤러", "Controle", "Controller"],
    ["Pad 1 · 12% Dead Zone", "手柄 1 · 12% 死区", "控制器 1 · 12% 死區", "Mando 1 · Zona Muerta 12%", "Manette 1 · Zone Morte 12 %", "パッド 1 · デッドゾーン 12%", "Controller 1 · Totzone 12 %", "패드 1 · 데드존 12%", "Controle 1 · Zona Morta 12%", "Pad 1 · Zona Morta 12%"],
    ["Enable Remote Play, then link a device on the console. Enter the numeric or Base64 Account ID, or import a chiaki-ng INI.", "在主机上启用遥控游玩，选择关联设备。输入数字或 Base64 格式的账号 ID，或导入 chiaki-ng 的 INI 文件。", "在主機上啟用遙控遊玩並連結裝置。輸入數字或 Base64 格式的帳戶 ID，或匯入 chiaki-ng 的 INI 檔案。", "Activa Uso a distancia y vincula un dispositivo. Introduce el ID numérico o Base64 o importa un INI de chiaki-ng.", "Activez Lecture à distance et associez un appareil. Saisissez l’ID numérique ou Base64 ou importez un INI chiaki-ng.", "本体のリモートプレイで機器を登録。数値または Base64 の ID を入力するか、chiaki-ng の INI を読み込んでください。", "Remote Play aktivieren und Gerät verknüpfen. ID als Zahl oder Base64 eingeben oder chiaki-ng-INI importieren.", "리모트 플레이에서 기기를 연결하세요. 숫자 또는 Base64 ID를 입력하거나 chiaki-ng INI를 가져오세요.", "Ative o Uso remoto e vincule um dispositivo. Digite o ID numérico ou Base64 ou importe o INI do chiaki-ng.", "Attiva Riproduzione remota e associa un dispositivo. Inserisci ID numerico o Base64 o importa un INI di chiaki-ng."],
    ["Check the console IP, account ID and pairing code.", "请检查主机 IP、账号 ID 和配对码。", "請檢查主機 IP、帳戶 ID 和配對碼。", "Revisa la IP, el ID de cuenta y el código.", "Vérifiez l’IP, l’ID de compte et le code.", "IP アドレス、アカウント ID、登録番号を確認してください。", "IP, Konto-ID und Code prüfen.", "IP 주소, 계정 ID 및 코드를 확인하세요.", "Confira o IP, o ID da conta e o código.", "Verifica IP, ID account e codice."],
    ["Pairing failed. Check the IP and get a new code.", "配对失败，请核对主机地址并获取新配对码。", "配對失敗，請確認主機位址並取得新配對碼。", "Error al vincular. Comprueba la IP y pide otro código.", "Échec de l’association. Vérifiez l’IP et renouvelez le code.", "登録失敗。IPを確認し、新しい番号を取得してください。", "Koppeln fehlgeschlagen. IP prüfen und neuen Code holen.", "페어링 실패. IP 확인 후 새 코드를 받으세요.", "Falha ao vincular. Confira o IP e gere outro código.", "Associazione fallita. Verifica IP e genera un altro codice."],
    ["Pairing…", "正在配对…", "正在配對…", "Vinculando…", "Association…", "登録中…", "Koppeln…", "페어링 중…", "Vinculando…", "Associazione…"],
    ["No pairing found for this console model.", "未找到所选主机型号对应的有效配对。", "找不到所選主機型號的配對。", "Sin vínculo para este modelo.", "Aucune association pour ce modèle.", "対応する登録がありません。", "Keine Kopplung für dieses Modell.", "해당 모델의 페어링이 없습니다.", "Sem vínculo para este modelo.", "Nessuna associazione per il modello."],
    ["Check LAN IP, console power and Remote Play.", "连接失败，请检查局域网 IP、主机电源及遥控游玩设置。", "連線失敗，請檢查 IP、主機電源和遙控遊玩。", "Revisa IP, encendido y Uso a distancia.", "Vérifiez IP, alimentation et Lecture à distance.", "IP、電源、リモートプレイ設定を確認してください。", "IP, Strom und Remote Play prüfen.", "IP, 전원 및 리모트 플레이를 확인하세요.", "Confira IP, energia e Uso remoto.", "Verifica IP, alimentazione e Riproduzione remota."],
    ["Connecting…", "正在连接主机…", "正在連線…", "Conectando…", "Connexion…", "接続中…", "Verbinden…", "연결 중…", "Conectando…", "Connessione…"],
    ["Enter the four-digit console PIN.", "请输入正确的 4 位主机 PIN。", "請輸入正確的 4 位主機 PIN。", "Introduce el PIN de 4 cifras.", "Saisissez le PIN à 4 chiffres.", "4桁の本体 PIN を入力してください。", "Vierstellige PIN eingeben.", "4자리 PIN을 입력하세요.", "Insira o PIN de 4 dígitos.", "Inserisci il PIN a 4 cifre."],
    ["Remove this local pairing?", "确定删除本机保存的配对？", "刪除此電腦的配對？", "¿Quitar el vínculo local?", "Supprimer cette association locale ?", "この登録を削除しますか？", "Lokale Kopplung löschen?", "로컬 페어링을 삭제할까요?", "Excluir vínculo local?", "Eliminare questa associazione locale?"],
    ["Enter a private IPv4 address.", "请输入主机的局域网 IPv4 地址。", "請輸入主機的區域網路 IPv4 位址。", "Introduce una IPv4 privada.", "Saisissez une IPv4 privée.", "プライベート IPv4 を入力してください。", "Private IPv4-Adresse eingeben.", "사설 IPv4 주소를 입력하세요.", "Digite um IPv4 privado.", "Inserisci un IPv4 privato."],
    ["Frame Rate", "串流帧率", "串流幀率", "Fotogramas/s", "Images/s", "フレームレート", "Bildrate", "프레임률", "Quadros/s", "Fotogrammi/s"],
    ["Codec", "视频编码", "視訊編碼", "Códec", "Codec", "コーデック", "Codec", "코덱", "Codec", "Codec"],
    ["Remote Play component or decoder unavailable.", "串流组件或解码器不可用。", "串流元件或解碼器無法使用。", "Componente de Uso a distancia o decodificador no disponible.", "Composant de lecture à distance ou décodeur indisponible.", "リモートプレイ機能またはデコーダーを利用できません。", "Remote-Play-Komponente oder Decoder nicht verfügbar.", "리모트 플레이 구성 요소 또는 디코더를 사용할 수 없습니다.", "Componente do Uso remoto ou decodificador indisponível.", "Componente di riproduzione remota o decoder non disponibile."],
    ["Cannot open the saved pairing. Use the original Windows account or pair again.", "无法读取本地配对，请切回原 Windows 用户或重新配对。", "無法讀取配對，請切回原 Windows 使用者或重新配對。", "No se pudo leer el vínculo. Usa la cuenta original de Windows o vuelve a vincular la consola.", "Association illisible. Utilisez le compte Windows d’origine ou associez à nouveau la console.", "登録情報を読み込めません。元の Windows アカウントを使うか、再登録してください。", "Kopplung nicht lesbar. Ursprüngliches Windows-Konto verwenden oder neu koppeln.", "페어링 정보를 읽을 수 없습니다. 원래 Windows 계정을 사용하거나 다시 페어링하세요.", "Falha ao ler o pareamento. Use a conta original do Windows ou faça o pareamento novamente.", "Associazione illeggibile. Usa l’account Windows originale o ripeti l’associazione."],
    ["Account ID", "账号 ID", "帳戶 ID", "ID de Cuenta", "ID de Compte", "アカウント ID", "Konto-ID", "계정 ID", "ID da Conta", "ID Account"],
    ["Sharp", "锐利", "銳利", "Nítido", "Net", "シャープ", "Scharf", "선명하게", "Nítido", "Nitido"],
    ["Ultrafast", "极速", "極速", "Ultrarrápido", "Ultrarapide", "超高速", "Ultraschnell", "초고속", "Ultrarrápido", "Ultraveloce"],
    ["Fast", "快速", "快速", "Rápido", "Rapide", "高速", "Schnell", "고속", "Rápido", "Veloce"],
    ["Medium", "中速", "中速", "Normal", "Normal", "中速", "Mittel", "중속", "Normal", "Normale"],
    ["Slow", "慢速", "慢速", "Lento", "Lent", "低速", "Langsam", "저속", "Lento", "Lento"],
    ["HUD", "HUD", "HUD", "HUD", "HUD", "HUD", "HUD", "HUD", "HUD", "HUD"],
    ["Enable All", "一键启用", "一鍵啟用", "Activar Todo", "Tout Activer", "すべて有効にする", "Alle Aktivieren", "모두 켜기", "Ativar Tudo", "Attiva Tutto"],
    ["Dynamic HUD Protection", "动态 HUD 防拖影", "動態 HUD 防殘影", "Proteger HUD Dinámico", "Protéger le HUD Dynamique", "動的 HUD の残像軽減", "Dynamisches HUD Schützen", "동적 HUD 잔상 완화", "Proteger HUD Dinâmico", "Proteggi HUD Dinamico"],
    ["Reduce Texture Flicker", "纹理防闪烁", "紋理防閃爍", "Reducir Parpadeo", "Réduire le Scintillement", "テクスチャのちらつき軽減", "Texturflimmern Mindern", "텍스처 깜박임 완화", "Reduzir Cintilação", "Riduci lo Sfarfallio"],
    ["Static HUD Lock", "静态 HUD 锁定", "靜態 HUD 鎖定", "Fijar HUD Estático", "Verrouiller le HUD Fixe", "静止 HUD ロック", "Statisches HUD Fixieren", "정적 HUD 고정", "Fixar HUD Estático", "Blocca HUD Statico"],
    ["Protect Crosshair", "准心保护", "準星保護", "Proteger Retícula", "Protéger le Viseur", "照準保護", "Fadenkreuz Schützen", "조준점 보호", "Proteger Mira", "Proteggi Mirino"],
    ["Reduce Subtitle Trails", "字幕防拖影", "字幕防殘影", "Evitar Estela en Subtítulos", "Stabiliser les Sous-Titres", "字幕の残像を軽減", "Untertitel Stabilisieren", "자막 잔상 방지", "Evitar Rastro nas Legendas", "Stabilizza Sottotitoli"],
    ["FPS Overlay", "帧率显示", "幀率顯示", "FPS en Pantalla", "Affichage FPS", "FPS 表示", "FPS-Anzeige", "FPS 표시", "Exibir FPS", "Mostra FPS"],
    ["Font Size", "字体大小", "字型大小", "Tamaño", "Taille", "文字サイズ", "Schriftgröße", "글꼴 크기", "Tamanho", "Dimensione"],
    ["Top Left", "左上", "左上", "Arriba Izq.", "Haut Gauche", "左上", "Oben Links", "왼쪽 위", "Topo Esq.", "Alto a Sin."],
    ["Top Right", "右上", "右上", "Arriba Der.", "Haut Droite", "右上", "Oben Rechts", "오른쪽 위", "Topo Dir.", "Alto a Des."],
    ["Bottom Left", "左下", "左下", "Abajo Izq.", "Bas Gauche", "左下", "Unten Links", "왼쪽 아래", "Base Esq.", "Basso a Sin."],
    ["Bottom Right", "右下", "右下", "Abajo Der.", "Bas Droite", "右下", "Unten Rechts", "오른쪽 아래", "Base Dir.", "Basso a Des."],
    ["Large", "大", "大", "Grande", "Grande", "大", "Groß", "크게", "Grande", "Grande"],
    ["Small", "小", "小", "Pequeño", "Petite", "小", "Klein", "작게", "Pequeno", "Piccolo"],
    ["Applies during frame generation", "仅在补帧时生效", "僅在補幀時生效", "Se aplica al generar fotogramas", "Actif pendant la génération d’images", "フレーム生成時のみ有効", "Nur bei aktiver Frame-Generierung", "프레임 생성 중에만 적용", "Só durante a geração de quadros", "Solo durante la generazione dei frame"],
    ["Turn all five protections on or off together.", "同时开启或关闭下方五项保护。", "同時開啟或關閉下方五項保護。", "Activa o desactiva las cinco protecciones a la vez.", "Active ou désactive les cinq protections à la fois.", "5 つの保護機能をまとめて切り替えます。", "Alle fünf Schutzfunktionen zusammen ein- oder ausschalten.", "다섯 가지 보호 기능을 한 번에 켜거나 끕니다.", "Ativa ou desativa as cinco proteções de uma vez.", "Attiva o disattiva tutte e cinque le protezioni."],
    ["Reduce trails when numbers and bars change inside fixed frames.", "减少固定边框内血条、弹药数和倒计时变化时的残影。", "減少固定邊框內血條、彈藥數和倒數計時變動時的殘影。", "Reduce las estelas al cambiar barras y números en marcos fijos.", "Réduit les traînées des chiffres et jauges dans un cadre fixe.", "固定枠内の数値やゲージの変化による残像を抑えます。", "Mindert Schlieren bei wechselnden Zahlen und Balken in festen Rahmen.", "고정 테두리 안의 숫자나 게이지가 변할 때 잔상을 줄입니다.", "Reduz rastros quando números e barras mudam em molduras fixas.", "Riduce le scie di numeri e barre che cambiano in riquadri fissi."],
    ["Reduce flicker in foliage and fine textures during camera moves.", "减少转动视角时树叶、草地和细密纹理的明暗闪烁。", "減少轉動視角時樹葉、草地和細密紋理的明暗閃爍。", "Reduce el parpadeo de hojas y texturas finas al mover la cámara.", "Limite le scintillement du feuillage et des textures fines en mouvement.", "視点移動時の木の葉や細かな模様のちらつきを抑えます。", "Mindert Flimmern in Laub und feinen Texturen bei Kamerabewegungen.", "카메라 이동 시 나뭇잎과 미세한 질감의 깜박임을 줄입니다.", "Reduz a cintilação em folhas e texturas finas ao mover a câmera.", "Riduce lo sfarfallio di foglie e trame fini durante i movimenti della visuale."],
    ["Keep stationary HUD edges in place as the scene moves.", "在背景移动时稳定画面中位置固定的图标和状态条。", "在背景移動時穩定位置固定的圖示和狀態列。", "Mantiene fijos los bordes del HUD cuando se mueve el fondo.", "Stabilise les contours du HUD lorsque le fond bouge.", "背景が動いても HUD の輪郭を固定します。", "Hält feste HUD-Kanten bei bewegtem Hintergrund stabil.", "배경이 움직여도 고정된 HUD 윤곽을 유지합니다.", "Estabiliza o HUD quando o fundo se move.", "Stabilizza i contorni dell’HUD quando lo sfondo si muove."],
    ["Protect thin marks near the screen center.", "保护画面中心附近的细线和准心。", "保護畫面中央附近的細線和準星。", "Protege las líneas finas cerca del centro.", "Protège les traits fins au centre de l’écran.", "画面中央付近の細い線と照準を保護します。", "Schützt dünne Linien in der Bildmitte.", "화면 중앙의 가는 선과 조준점을 보호합니다.", "Protege linhas finas no centro da tela.", "Protegge le linee sottili al centro dello schermo."],
    ["Reduce trails on subtitles in the lower center of the picture.", "减少画面中下方字幕在补帧时出现的重影。", "減少畫面中下方字幕在補幀時出現的殘影。", "Reduce la estela de subtítulos en la zona inferior central.", "Réduit les traînées des sous-titres en bas au centre.", "画面下部中央に表示される字幕の残像を軽減します。", "Reduziert Schlieren bei Untertiteln unten in der Bildmitte.", "화면 하단 중앙의 자막 잔상을 줄입니다.", "Reduz rastros nas legendas na parte inferior central.", "Riduce le scie dei sottotitoli in basso al centro."],
    ["Encoder","编码器","編碼器","Codificador","Encodeur","エンコーダー","Encoder","인코더","Codificador","Encoder"],
    ["Video Codec","视频编码","視訊編碼","Códec de Vídeo","Codec Vidéo","映像コーデック","Videocodec","비디오 코덱","Codec de Vídeo","Codec Video"],
    ["Container","封装格式","封裝格式","Contenedor","Conteneur","コンテナ","Container","컨테이너","Contêiner","Contenitore"],
    ["Audio Codec","音频编码","音訊編碼","Códec de Audio","Codec Audio","音声コーデック","Audiocodec","오디오 코덱","Codec de Áudio","Codec Audio"],
    ["Sample Rate","采样率","取樣率","Frecuencia de Muestreo","Échantillonnage","サンプルレート","Abtastrate","샘플링 레이트","Taxa de Amostragem","Campionamento"],
    ["Target Bitrate · VBR (Mbps)","目标码率 · VBR（Mbps）","目標位元速率 · VBR（Mbps）","Tasa Objetivo · VBR (Mbps)","Débit Cible · VBR (Mbps)","目標ビットレート · VBR (Mbps)","Zielbitrate · VBR (Mbps)","목표 비트레이트 · VBR (Mbps)","Taxa Alvo · VBR (Mbps)","Bitrate Obiettivo · VBR (Mbps)"],
    ["Original","原始","原始","Original","Originale","オリジナル","Original","원본","Original","Originale"],
    ["Hardware Codecs","硬件编解码器","硬體編解碼器","Códecs de Hardware","Codecs Matériels","ハードウェアコーデック","Hardware-Codecs","하드웨어 코덱","Codecs de Hardware","Codec Hardware"],
    ["CPU only","仅限CPU","僅限CPU","Solo CPU","CPU uniquement","CPU のみ","Nur CPU","CPU 전용","Somente CPU","Solo CPU"],
    ["Decoder","解码器","解碼器","Decodificador","Décodeur","デコーダー","Decoder","디코더","Decodificador","Decodificatore"],
    [" · Auto (saved rate unavailable)"," · 自动（已选刷新率暂不可用）"," · 自動（原更新率暫不可用）"," · Auto (frecuencia no disponible)"," · Auto (fréquence indisponible)"," · 自動（設定レート無効）"," · Auto (Rate nicht verfügbar)"," · 자동 (설정 주파수 사용 불가)"," · Auto (taxa indisponível)"," · Auto (frequenza non disponibile)"],
    ["The requested mode is unavailable. Check the refreshed input options.","采集模式不可用，请检查更新后的输入选项。","擷取模式無法使用，請檢查更新後的輸入選項。","Modo no disponible. Revisa las opciones de entrada.","Mode indisponible. Vérifiez les options d’entrée.","使用できないモードです。入力設定を確認してください。","Modus nicht verfügbar. Eingabeoptionen prüfen.","모드를 사용할 수 없습니다. 입력 설정을 확인하세요.","Modo indisponível. Confira as opções de entrada.","Modalità non disponibile. Controlla le opzioni di ingresso."],
    ["Start Recording","开始录制","開始錄製","Iniciar grabación","Enregistrer","録画開始","Aufnahme starten","녹화 시작","Iniciar gravação","Avvia registrazione"],
    ["Stop Recording","停止录制","停止錄製","Detener grabación","Arrêter","録画停止","Aufnahme stoppen","녹화 중지","Parar gravação","Ferma registrazione"],
    ["Recording Folder","录屏保存路径","錄影儲存路徑","Carpeta de grabación","Dossier vidéo","録画保存先","Aufnahmeordner","녹화 폴더","Pasta de gravação","Cartella registrazioni"],
    ["Recording Resolution","录屏分辨率","錄影解析度","Resolución de grabación","Résolution vidéo","録画解像度","Aufnahmeauflösung","녹화 해상도","Resolução de gravação","Risoluzione video"],
    ["Recording Frame Rate","录屏帧率","錄影幀率","FPS de grabación","Cadence vidéo","録画フレームレート","Bildrate","녹화 프레임 속도","FPS da gravação","Frequenza fotogrammi"],
    ["Record Audio","录制音频","錄製音訊","Grabar audio","Enregistrer le son","音声を録音","Ton aufnehmen","오디오 녹음","Gravar áudio","Registra audio"],
    ["Browse","浏览","瀏覽","Examinar","Parcourir","参照","Auswählen","찾기","Procurar","Sfoglia"],
    ["Open Folder","打开目录","開啟資料夾","Abrir carpeta","Ouvrir","開く","Öffnen","폴더 열기","Abrir pasta","Apri cartella"],
    ["Repair Unfinished Recordings","修复未完成录制","修復未完成錄製","Reparar grabaciones","Réparer les vidéos","未完了の録画を修復","Aufnahmen reparieren","미완료 녹화 복구","Reparar gravações","Ripara registrazioni"],
    ["Recovered files saved separately","已另存修复后的文件","修復後的檔案已另存","Archivos recuperados por separado","Fichiers récupérés séparément","修復ファイルを別名で保存しました","Reparierte Dateien separat gespeichert","복구 파일을 따로 저장했습니다","Arquivos recuperados separadamente","File recuperati salvati separatamente"],
    ["Unfinished recordings found","发现未完成的录制，可在设置中修复","發現未完成的錄製，可在設定中修復","Grabaciones incompletas","Vidéos incomplètes","未完了の録画があります","Unvollständige Aufnahmen","미완료 녹화 발견","Gravações incompletas","Registrazioni incomplete"],
    ["FAT32 · Automatic split near 4 GB. Recording continues.","FAT32 · 单个文件接近 4 GB 时自动分片，录制不中断。","FAT32 · 檔案接近 4 GB 時自動分段，錄製不中斷。","FAT32 · División continua al acercarse a 4 GB.","FAT32 · Découpage continu à l’approche de 4 Go.","FAT32 · 4 GB 手前で録画を自動分割します。","FAT32 · Automatische Teilung vor 4 GB ohne Unterbrechung.","FAT32 · 4 GB 직전에 중단 없이 자동 분할합니다.","FAT32 · Divisão contínua perto de 4 GB.","FAT32 · Divisione continua prima di 4 GB."],
    ["Low disk space. Free at least 1 GB to record.","磁盘空间不足，请留出至少 1 GB 可用空间。","磁碟空間不足，請保留至少 1 GB。","Se necesita 1 GB libre.","Libérez au moins 1 Go.","空き容量が 1 GB 以上必要です。","Mindestens 1 GB freigeben.","1 GB 이상의 여유 공간이 필요합니다.","Libere pelo menos 1 GB.","Libera almeno 1 GB."],
    ["Recording saved","录制已保存","錄製已儲存","Grabación guardada","Vidéo enregistrée","録画を保存しました","Aufnahme gespeichert","녹화 저장됨","Gravação salva","Registrazione salvata"],
    ["Recording error","录制出错","錄製失敗","Error de grabación","Erreur d’enregistrement","録画エラー","Aufnahmefehler","녹화 오류","Erro de gravação","Errore di registrazione"],
    ["Preparing…","正在准备…","準備中…","Preparando…","Préparation…","準備中…","Vorbereitung…","준비 중…","Preparando…","Preparazione…"],
    ["Saving…","正在保存…","儲存中…","Guardando…","Enregistrement…","保存中…","Speichern…","저장 중…","Salvando…","Salvataggio…"],
    ["Encoder overloaded. Lower the frame rate or resolution.","编码器过载，请降低录制帧率或分辨率。","編碼器過載，請降低錄製幀率或解析度。","Codificador sobrecargado. Reduce FPS o resolución.","Encodeur saturé. Réduisez la cadence ou la résolution.","エンコーダー過負荷。解像度または FPS を下げてください。","Encoder überlastet. Bildrate oder Auflösung reduzieren.","인코더 과부하. FPS 또는 해상도를 낮추세요.","Codificador sobrecarregado. Reduza FPS ou resolução.","Encoder sovraccarico. Riduci FPS o risoluzione."],
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_locale_has_the_full_catalog_and_matches_windows() {
        for language in Language::ALL {
            assert_eq!(Language::from_locale(language.locale()), Some(language));
            assert!(STRINGS.iter().all(|row| !row[language as usize].is_empty()));
            assert_eq!(language.text(Text::VfgPerformance), "Halcyon Boost");
            assert!(language.text(Text::CompatibleEdition).contains("RTX 20+"));
            assert!(language.text(Text::VfgOption).contains("RTX 30+"));
            let toggle = language.text(Text::BoostAcceleration);
            assert!(toggle.contains("Halcyon Boost") && toggle != language.text(Text::VfgPerformance));
            assert!(!toggle.contains(crate::BOOST_VERSION));
        }
        assert_eq!(Language::Hans.text(Text::BoostAcceleration), "Halcyon Boost 加速");
        assert_eq!(
            Language::ALL.map(Language::locale),
            ["zh-Hans", "zh-Hant", "en-US", "fr-FR", "de-DE", "it-IT", "ja-JP", "ko-KR", "pt-BR", "es-419"]
        );
    }

    #[test]
    fn latin_ui_labels_capitalize_main_words() {
        use Text::*;
        let sync = [Delay, Latency, BalancedLatency, DisplaySync, Vsync, Vrr];
        assert_eq!(
            sync.map(|key| Language::En.text(key)),
            ["Latency & Sync", "Latency Mode", "Balanced", "Display Sync", "Vertical Sync", "Variable Refresh Rate"]
        );
        assert_eq!(Language::En.text(ChooseInput), "Choose a Source");
        assert_eq!(Language::En.text(ShadesOfGray), "Shades of Gray");
        assert_eq!(Language::En.text(ReflexXell), "Managed by XeLL");
        assert_eq!(Language::Es.text(Latency), "Modo de Latencia");
        assert_eq!(Language::Es.text(Delay), "Latencia y Sincronización");
        assert_eq!(Language::Es.text(Flow), "Flujo Óptico");
        assert_eq!(Language::Fr.text(DisplaySync), "Synchronisation de l’Écran");
        assert_eq!(Language::De.text(Delay), "Latenz und Synchronisierung");
        assert_eq!(Language::De.text(OpenVideo), "Video Öffnen");
        assert_eq!(Language::Pt.text(Vrr), "Taxa de Atualização Variável");
        assert_eq!(Language::It.text(Latency), "Modalità di Latenza");
        assert_eq!(Language::En.text(TipVfg), "Best frame generation quality");
    }

    #[test]
    fn system_theme_label_is_short_in_every_language() {
        assert_eq!(
            Language::ALL.map(|lang| lang.text(Text::System)),
            ["系统", "系統", "System", "Système", "System", "Sistema", "システム", "시스템", "Sistema", "Sistema"]
        );
    }

    #[test]
    fn chinese_hover_text_matches_each_control() {
        use Text::*;
        for (key, text) in [
            (FlowScale, "光流分辨率比例"),
            (TipVfg, "最佳补帧质量"),
            (TipXess, "Intel 补帧模块，支持多个品牌的显卡"),
            (TipBoost, "加速 VFG 高画质 2× 和所有画质下的 3×、4× 补帧"),
            (TipHalfRate, "适合帧率锁定在 30 FPS 的主机游戏"),
            (TipThirdRate, "适合帧率锁定在 40 FPS 的主机游戏"),
            (TipAutoDedup, "自适应去除重复帧，识别可能不完全准确"),
            (TipNvofa, "不推荐使用"),
            (TipFidelityFx, "推荐使用"),
            (TipDis, "计算开销较低"),
            (TipVsr, "适合 NVIDIA 显卡"),
            (TipStandard, "适合低画质视频和串流"),
            (TipHighBitrate, "适合高画质视频和游戏主机采集画面"),
            (TipWhiteBalance, "缓解游戏风格化滤镜带来的色偏"),
        ] {
            assert_eq!(super::Language::Hans.text(key), text);
        }
    }

    #[test]
    fn chinese_prefers_the_explicit_script_and_infers_it_from_the_region() {
        for tag in ["zh-HK", "zh-MO", "zh-TW", "zh-Hant-TW", "zh-Hant-CN", "zh-CHT", "zh-TW-u-nu-latn", " ZH_hK "] {
            assert_eq!(Language::from_locale(tag), Some(Language::Hant), "{tag}");
        }
        for tag in ["zh", "zh-CN", "zh-SG", "zh-MY", "zh-Hans-HK", "zh-CHS", "zh-CN-x-hant"] {
            assert_eq!(Language::from_locale(tag), Some(Language::Hans), "{tag}");
        }
    }

    #[test]
    fn other_regional_variants_use_the_catalog_for_their_primary_language() {
        for (catalog, tags) in [
            (Language::En, &["en", "en-GB", "en-AU", "en-CA"][..]),
            (Language::Es, &["es", "es-ES", "es-MX", "es-AR"]),
            (Language::Fr, &["fr", "fr-CA", "fr-BE", "fr-CH"]),
            (Language::De, &["de", "de-AT", "de-CH", "de-Latn-LU"]),
            (Language::It, &["it", "it-CH"]),
            (Language::Ja, &["ja", "ja-Jpan-JP"]),
            (Language::Ko, &["ko", "ko-KP", "ko-Kore-KR"]),
            (Language::Pt, &["pt", "pt-PT", "pt-AO"]),
        ] {
            for tag in tags {
                assert_eq!(Language::from_locale(tag), Some(catalog), "{tag}");
            }
        }
        for tag in ["", "nl-NL", "gsw-CH", "ru-RU", "sv-SE"] {
            assert_eq!(Language::from_locale(tag), None, "{tag}");
        }
    }

    #[test]
    fn windows_preferences_use_the_first_match_or_us_english() {
        let preferred = |names: &str| Language::from_preferred_ui_languages(&names.encode_utf16().collect::<Vec<_>>());
        assert_eq!(preferred("ru-RU\0zh-MO\0en-US\0\0"), Language::Hant);
        assert_eq!(preferred("en-GB\0fr-FR\0\0"), Language::En);
        assert_eq!(preferred("de-CH\0it-IT\0\0"), Language::De);
        assert_eq!(preferred("ru-RU\0nl-NL\0\0"), Language::En);
        assert_eq!(preferred("\0\0"), Language::En);
    }
}
