use crate::i18n::{Language, Text};
use crate::storage;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Theme {
    Default,
    #[default]
    ViceCity,
    Cyberpunk,
    Zelda,
}

impl Theme {
    pub const ALL: [Self; 4] = [Self::Default, Self::ViceCity, Self::Cyberpunk, Self::Zelda];

    fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::ViceCity => "vice_city",
            Self::Cyberpunk => "cyberpunk",
            Self::Zelda => "zelda",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Backend {
    #[default]
    Vfg,
    Xess,
    Memc,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MemcPreset {
    #[default]
    Performance,
    Standard,
}

impl MemcPreset {
    pub const ALL: [Self; 2] = [Self::Performance, Self::Standard];

    pub fn name(self) -> &'static str {
        match self {
            Self::Performance => "performance",
            Self::Standard => "standard",
        }
    }

    pub fn guide(self, width: u32, height: u32) -> [u32; 2] {
        let (w, h) = match self {
            Self::Performance => (640, 360),
            Self::Standard => (960, 540),
        };
        let scale = (w as f64 / width as f64).min(h as f64 / height as f64).min(1.0);
        [width, height].map(|v| ((v as f64 * scale).round() as u32).max(1))
    }
}

impl Backend {
    pub const ALL: [Self; 3] = [Self::Vfg, Self::Xess, Self::Memc];

    pub fn label(self) -> &'static str {
        match self {
            Self::Vfg => "NVIDIA VFG",
            Self::Xess => "Intel XeSS-FG",
            Self::Memc => "Halcyon MEMC",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DedupMode {
    #[default]
    Off,
    HalfRate,
    ThirdRate,
    Auto,
}

impl DedupMode {
    pub const ALL: [Self; 4] = [Self::Off, Self::HalfRate, Self::ThirdRate, Self::Auto];

    pub fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Off => lang.text(Text::Off),
            Self::HalfRate => "60→30",
            Self::ThirdRate => "120→40",
            Self::Auto => lang.text(Text::Dedup),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::HalfRate => "60to30",
            Self::ThirdRate => "120to40",
            Self::Auto => "auto",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "true" | "auto" => Some(Self::Auto),
            "false" | "off" => Some(Self::Off),
            "60to30" => Some(Self::HalfRate),
            "120to40" => Some(Self::ThirdRate),
            _ => None,
        }
    }

    pub fn for_rate(self, rate: crate::video::Rate) -> Self {
        match self {
            Self::HalfRate if !(59.0..=61.0).contains(&rate.fps()) => Self::Off,
            // Allow rounded driver reports such as 119.88 or 119.9.
            Self::ThirdRate if ![120., 120000. / 1001.].iter().any(|hz| (rate.fps() - hz).abs() < 0.025) => Self::Off,
            _ => self,
        }
    }

    pub fn stride(self) -> Option<u32> {
        match self {
            Self::HalfRate => Some(2),
            Self::ThirdRate => Some(3),
            _ => None,
        }
    }
}

// These values are also the bits in the renderer's supported-edition mask.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum NrEdition {
    #[default]
    Official = 1,
    Compatible = 2,
}

impl NrEdition {
    pub const ALL: [Self; 2] = [Self::Official, Self::Compatible];

    pub fn available(self, supported: u32) -> bool {
        supported & self as u32 != 0
    }

    pub fn for_adapter(self, supported: u32) -> Self {
        if self.available(supported) {
            self
        } else {
            Self::ALL.into_iter().find(|e| e.available(supported)).unwrap_or(self)
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Official => "official",
            Self::Compatible => "compatible",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|edition| edition.name() == name)
    }
}

// Values consumed by the NGX render-preset hint at CreateFeature.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum NrPreset {
    A = 1,
    #[default]
    B = 2,
}

impl NrPreset {
    pub const fn name(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        [Self::A, Self::B].into_iter().find(|p| p.name().eq_ignore_ascii_case(name))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NrModel {
    pub edition: NrEdition,
    pub preset: NrPreset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NrFallback {
    pub requested: NrModel,
    pub restored: NrModel,
    pub revision: u64,
}

impl NrFallback {
    pub fn apply(self, settings: &mut Settings, edition: NrEdition) -> bool {
        if settings.nr_revision != self.revision || settings.model_for(edition) != self.requested {
            return false;
        }
        if edition != self.restored.edition {
            settings.nr_edition = self.restored.edition;
        }
        settings.set_nr_preset(self.restored.edition, self.restored.preset);
        true
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum NrStyle {
    #[default]
    Default,
    Natural,
    Cinematic,
}

impl NrStyle {
    pub const ALL: [Self; 3] = [Self::Default, Self::Natural, Self::Cinematic];

    fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Natural => "natural",
            Self::Cinematic => "cinematic",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NrTuning {
    pub style: NrStyle,
    pub intensity: i32,
    pub local_tone: i32,
    pub local_structure: i32,
    pub skin_structure: i32,
    pub auto_skin_mask: bool,
}

impl NrTuning {
    pub const STRENGTH: (i32, i32) = (0, 100);
}

impl Default for NrTuning {
    fn default() -> Self {
        Self {
            style: NrStyle::Default,
            intensity: 100,
            local_tone: 100,
            local_structure: 100,
            skin_structure: 100,
            auto_skin_mask: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum FlowProvider {
    #[default]
    Nvofa = 1,
    FidelityFx,
    Dis,
}

impl FlowProvider {
    pub const ALL: [Self; 3] = [Self::Nvofa, Self::FidelityFx, Self::Dis];

    pub fn label(self) -> &'static str {
        match self {
            Self::Nvofa => "NVOFA",
            Self::FidelityFx => "AMD FidelityFX",
            Self::Dis => "DIS",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Nvofa => "nvofa",
            Self::FidelityFx => "fidelityfx",
            Self::Dis => "dis",
        }
    }

    pub fn from_name(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|provider| provider.name() == value)
    }

    pub fn index(self) -> usize {
        self as usize - 1
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum FlowPreset {
    Low,
    Medium,
    High,
}

impl FlowPreset {
    pub const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];

    pub fn label(self, provider: FlowProvider, lang: Language) -> String {
        let i = self as usize;
        let level = lang.text([Text::Low, Text::Medium, Text::High][i]);
        let speed = match provider {
            FlowProvider::Nvofa => [Text::SpeedFast, Text::SpeedMedium, Text::SpeedSlow][i],
            FlowProvider::Dis => [Text::SpeedUltra, Text::SpeedFast, Text::SpeedMedium][i],
            FlowProvider::FidelityFx => return level.to_owned(),
        };
        format!("{level}  ·  {}", lang.text(speed))
    }

    fn name(self) -> &'static str {
        ["low", "medium", "high"][self as usize]
    }

    pub fn from_name(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| preset.name() == value)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum FlowScale {
    Full = 1,
    Half = 2,
    Quarter = 4,
}

impl FlowScale {
    pub const ALL: [Self; 3] = [Self::Full, Self::Half, Self::Quarter];

    pub fn percent(self) -> u32 {
        100 / self as u32
    }

    pub fn parse(value: &str) -> Option<Self> {
        let percent = value.strip_suffix('%').unwrap_or(value).parse::<u32>().ok()?;
        Self::ALL.into_iter().find(|scale| scale.percent() == percent)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FlowSettings {
    pub enabled: bool,
    pub provider: FlowProvider,
    pub presets: [FlowPreset; 3],
    pub scale: FlowScale,
}

impl Default for FlowSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: FlowProvider::FidelityFx,
            scale: FlowScale::Half,
            presets: [FlowPreset::Low, FlowPreset::Medium, FlowPreset::Medium],
        }
    }
}

impl FlowSettings {
    pub fn preset(self) -> FlowPreset {
        self.presets[self.provider.index()]
    }

    pub fn set_preset(&mut self, preset: FlowPreset) {
        self.presets[self.provider.index()] = preset;
    }

    pub fn active(self) -> Option<(FlowProvider, FlowPreset, FlowScale)> {
        self.enabled.then_some((self.provider, self.preset(), self.scale))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum DisplaySync {
    #[default]
    Vsync,
    // Value 1 was Automatic. Keep the native interface stable.
    Vrr = 2,
}

impl DisplaySync {
    pub fn name(self) -> &'static str {
        match self {
            Self::Vsync => "vsync",
            Self::Vrr => "vrr",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum ReflexMode {
    #[default]
    Off,
    On,
    Bypass,
    Boost,
}

impl ReflexMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Bypass => "bypass",
            Self::Boost => "boost",
        }
    }

    pub fn enabled(self) -> bool {
        matches!(self, Self::On | Self::Boost)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Upscaler {
    #[default]
    Off,
    Vsr,
    Fsr1,
    Nis,
    Ngu,
}

impl Upscaler {
    pub const ALL: [Self; 5] = [Self::Off, Self::Vsr, Self::Fsr1, Self::Nis, Self::Ngu];

    pub fn spatial(self) -> bool {
        matches!(self, Self::Fsr1 | Self::Nis | Self::Ngu)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Vsr => "vsr",
            Self::Fsr1 => "fsr1",
            Self::Nis => "nis",
            Self::Ngu => "ngu",
        }
    }

    pub fn label(self, language: Language) -> &'static str {
        match self {
            Self::Off => language.text(Text::Off),
            Self::Vsr => language.text(Text::RtxVsr),
            Self::Fsr1 => "AMD FSR 1.0",
            Self::Nis => "NVIDIA Image Scaling",
            Self::Ngu => "madVR NGU",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
// Values are the shader ABI. The order of the dropdown is independent.
pub(crate) enum WhiteBalance {
    #[default]
    Off = 0,
    ShadesOfGray = 2,
    GrayEdge = 3,
    Smart = 5,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BalanceView {
    #[default]
    Auto,
    Lock,
    Original,
}

impl BalanceView {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Lock, Self::Original];
}

impl WhiteBalance {
    pub const ALL: [Self; 4] = [Self::Off, Self::Smart, Self::GrayEdge, Self::ShadesOfGray];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&mode| mode == self).unwrap()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::ShadesOfGray => "shades-of-gray",
            Self::GrayEdge => "gray-edge",
            Self::Smart => "smart",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        if name == "adaptive" {
            return Some(Self::Smart);
        }
        Self::ALL.into_iter().find(|mode| mode.name() == name)
    }

    pub fn label(self, lang: Language) -> &'static str {
        lang.text(match self {
            Self::Off => Text::Off,
            Self::ShadesOfGray => Text::ShadesOfGray,
            Self::GrayEdge => Text::GrayEdge,
            Self::Smart => Text::SmartBalance,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum VsrModel {
    #[default]
    Standard,
    HighBitrate,
}

impl VsrModel {
    pub fn name(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::HighBitrate => "high-bitrate",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "standard" => Some(Self::Standard),
            "high-bitrate" => Some(Self::HighBitrate),
            _ => None,
        }
    }

    pub fn label(self, language: Language) -> &'static str {
        language.text(match self {
            Self::Standard => Text::VsrStandard,
            Self::HighBitrate => Text::VsrHighBitrate,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VideoEnhancement {
    pub upscaler: Upscaler,
    pub vsr_model: VsrModel,
    pub ngu_mode: u32,
    pub ngu_quality: u32,
    pub ngu_precision: u32,
    pub quality: u32,
    pub hdr: bool,
    pub auto_peak: bool,
    pub peak: i32,
    // Integer ticks avoid rounding drift between the thumb and the text editor.
    pub nis_sharpness: i32,   // 0 to 100 percent
    pub fsr_attenuation: i32, // 0 to 20 tenths of a stop
    pub middle_gray: i32,
    pub contrast: i32,
    pub saturation: i32,
}

impl Default for VideoEnhancement {
    fn default() -> Self {
        Self {
            upscaler: Upscaler::Off,
            vsr_model: VsrModel::Standard,
            ngu_mode: 0,
            ngu_quality: 2,
            ngu_precision: 0,
            quality: 2,
            hdr: false,
            auto_peak: true,
            peak: 400,
            middle_gray: 50,
            contrast: 0,
            saturation: 0,
            nis_sharpness: 50,
            fsr_attenuation: 10,
        }
    }
}

impl VideoEnhancement {
    pub const PEAK: (i32, i32) = (400, 2000);
    pub const MIDDLE_GRAY: (i32, i32) = (10, 100);
    pub const ADJUSTMENT: (i32, i32) = (-100, 100);

    pub fn decimal_ticks(input: &str, scale: i32) -> Option<i32> {
        let input = input.trim().replace(',', ".");
        if !input.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+')) {
            return None;
        }
        let value = input.parse::<f64>().ok()? * f64::from(scale);
        value.is_finite().then(|| value.round() as i32)
    }

    pub fn sharpness(self) -> Option<i32> {
        match self.upscaler {
            Upscaler::Nis => Some(self.nis_sharpness),
            Upscaler::Fsr1 => Some(self.fsr_attenuation),
            _ => None,
        }
    }

    pub fn output_peak(self, display: u32) -> i32 {
        if !self.auto_peak {
            return self.peak;
        }
        if !(100..=10000).contains(&display) {
            return Self::PEAK.0;
        }
        (display as i32).clamp(Self::PEAK.0, Self::PEAK.1)
    }

    pub fn hdr_values(self) -> [u32; 4] {
        // Zero requests the current output's luminance at evaluation time.
        [
            if self.auto_peak { 0 } else { self.peak as u32 },
            self.middle_gray as u32,
            (self.contrast + 100) as u32,
            (self.saturation + 100) as u32,
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FpsPosition {
    #[default]
    Off,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl FpsPosition {
    pub const ALL: [Self; 5] = [Self::Off, Self::TopLeft, Self::TopRight, Self::BottomLeft, Self::BottomRight];

    fn name(self) -> &'static str {
        ["off", "top-left", "top-right", "bottom-left", "bottom-right"][self as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FpsSize {
    Large,
    #[default]
    Medium,
    Small,
}

impl FpsSize {
    pub const ALL: [Self; 3] = [Self::Large, Self::Medium, Self::Small];

    fn name(self) -> &'static str {
        ["large", "medium", "small"][self as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Hud {
    pub lock: bool,
    pub crosshair: bool,
    pub subtitles: bool,
    pub dynamic: bool,
    pub anti_flicker: bool,
}

impl Hud {
    // The master switch is derived. There is no sixth setting that can go stale.
    pub const ALL: Self = Self { lock: true, crosshair: true, subtitles: true, dynamic: true, anti_flicker: true };

    pub fn flags(self) -> u32 {
        u32::from(self.lock)
            | (u32::from(self.crosshair) << 1)
            | (u32::from(self.subtitles) << 2)
            | (u32::from(self.dynamic) << 3)
            | (u32::from(self.anti_flicker) << 4)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    pub fps_position: FpsPosition,
    pub fps_size: FpsSize,
    pub hud: Hud,
    pub generation_enabled: bool,
    pub backend: Backend,
    pub quality: u32,
    pub multiplier: u32,
    pub xess_multiplier: u32,
    pub memc_preset: MemcPreset,
    pub vfg_performance: bool,
    pub flow: FlowSettings,
    pub flow_overlay: bool,
    pub neural_rendering: bool,
    pub nr_edition: NrEdition,
    pub nr_presets: [NrPreset; 2],
    // Session-only. A late failed creation must not revert a newer user selection.
    pub nr_revision: u64,
    pub nr_flow: bool,
    pub nr_scale: u32,
    pub nr_tuning: NrTuning,
    pub dedup: DedupMode,
    pub display_sync: DisplaySync,
    pub reflex: ReflexMode,
    pub performance: bool,
    pub adapter_key: u64,
    pub language: Language,
    pub appearance: Appearance,
    pub theme: Theme,
    pub white_balance: WhiteBalance,
    pub balance_strength: u32,
    pub balance_view: BalanceView, // temporary preview, never restore a previous session's lock
    pub video: VideoEnhancement,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            fps_position: FpsPosition::default(),
            fps_size: FpsSize::default(),
            hud: Hud::default(),
            generation_enabled: false,
            backend: Backend::Vfg,
            quality: 1,
            multiplier: 2,
            xess_multiplier: 2,
            memc_preset: MemcPreset::Performance,
            vfg_performance: false,
            flow: FlowSettings::default(),
            flow_overlay: false,
            neural_rendering: false,
            nr_edition: NrEdition::Official,
            nr_presets: [NrPreset::B; 2],
            nr_revision: 0,
            nr_flow: true, // 0.5.0 supplied optical flow whenever NR was active.
            nr_scale: 50,
            nr_tuning: NrTuning::default(),
            dedup: DedupMode::Off,
            display_sync: DisplaySync::default(),
            reflex: ReflexMode::Off,
            performance: false,
            adapter_key: 0,
            language: Language::system(),
            appearance: Appearance::System,
            theme: Theme::default(),
            white_balance: WhiteBalance::Off,
            balance_strength: 100,
            balance_view: BalanceView::Auto,
            video: VideoEnhancement::default(),
        }
    }
}

impl Settings {
    pub fn for_adapter(nr_editions: u32, prefer_vfg: bool) -> Self {
        Self {
            backend: if prefer_vfg { Backend::Vfg } else { Backend::Xess },
            nr_edition: NrEdition::Official.for_adapter(nr_editions),
            ..Self::default()
        }
    }

    // The command-line benchmark needs a fixed workload across adapters.
    pub fn simulation() -> Self {
        Self {
            generation_enabled: true,
            backend: Backend::Vfg,
            flow: FlowSettings { provider: FlowProvider::Nvofa, ..Default::default() },
            dedup: DedupMode::Auto,
            ..Self::default()
        }
    }

    pub fn selected_multiplier(self) -> u32 {
        match self.backend {
            Backend::Vfg => self.multiplier,
            Backend::Xess => self.xess_multiplier,
            Backend::Memc => 2,
        }
    }

    pub fn supports_vfg_indexing(self) -> bool {
        self.backend == Backend::Vfg
            && (self.multiplier >= 3 || (self.multiplier == 2 && self.quality == 2))
            && self.quality <= 2
    }

    pub fn model_for(self, edition: NrEdition) -> NrModel {
        NrModel { edition, preset: self.nr_presets[edition as usize - 1] }
    }

    pub fn nr_model(self) -> NrModel {
        self.model_for(self.nr_edition)
    }

    pub fn set_nr_preset(&mut self, edition: NrEdition, preset: NrPreset) {
        self.nr_presets[edition as usize - 1] = preset;
    }

    // VFG accepts packed PQ and XeSS-FG consumes the HDR10 swap chain.
    // Upscalers and RTX HDR still require the SDR enhancement path.
    // Keep the saved configuration intact for the next SDR source.
    pub fn for_signal(mut self, native_hdr: bool) -> Self {
        if native_hdr {
            self.video.hdr = false;
            self.video.upscaler = Upscaler::Off;
        }
        self
    }

    pub fn active_backend(self) -> Option<Backend> {
        self.generation_enabled.then_some(self.backend)
    }

    pub fn source_flow(self, nr_active: bool) -> bool {
        self.flow_overlay || (nr_active && self.nr_flow && self.nr_tuning.intensity > 0)
    }

    pub fn needs_flow(self, nr_active: bool, xess_loaded: bool) -> bool {
        self.source_flow(nr_active)
            || (xess_loaded && self.active_backend() == Some(Backend::Xess) && self.flow.enabled)
    }

    pub fn load(defaults: Self, resolve: impl FnOnce(Self) -> Self) -> std::io::Result<(Self, Upscaler)> {
        let text = storage::load_or_create("settings.ini", || defaults.ini())?;
        let selected = resolve(Self::parse(&text, defaults).0);
        Ok(Self::parse(&text, selected))
    }

    #[cfg(test)]
    fn from_ini(text: &str) -> Self {
        Self::read_ini(text).0
    }

    #[cfg(test)]
    fn read_ini(text: &str) -> (Self, Upscaler) {
        Self::parse(text, Self::default())
    }

    fn parse(text: &str, mut settings: Self) -> (Self, Upscaler) {
        let mut display_sync = None;
        let mut upscaler = None;
        let mut legacy_vsr = false;
        let mut auto_peak = None;
        let mut legacy_spatial = Upscaler::Off;
        let mut motion = None;
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            let number = |range: (i32, i32), default| {
                value.parse::<i32>().map_or(default, |value| value.clamp(range.0, range.1))
            };
            match (key, value) {
                ("compute_adapter", key) => settings.adapter_key = u64::from_str_radix(key, 16).unwrap_or(0),
                ("backend", "preview") | ("generation_enabled", "false") => settings.generation_enabled = false,
                ("generation_enabled", "true") => settings.generation_enabled = true,
                ("backend", "vfg") => settings.backend = Backend::Vfg,
                ("backend", "xess") => settings.backend = Backend::Xess,
                ("backend", "memc") => settings.backend = Backend::Memc,
                ("memc_preset", "standard") => settings.memc_preset = MemcPreset::Standard,
                ("memc_preset", "performance") => settings.memc_preset = MemcPreset::Performance,
                ("quality", "0") => settings.quality = 0,
                ("quality", "2") => settings.quality = 2,
                ("multiplier", "3") => settings.multiplier = 3,
                ("multiplier", "4") => settings.multiplier = 4,
                ("xess_multiplier", "3") => settings.xess_multiplier = 3,
                ("xess_multiplier", "4") => settings.xess_multiplier = 4,
                ("vfg_performance", value) => settings.vfg_performance = value == "true",
                ("motion", value) => motion = FlowProvider::from_name(value),
                ("flow_overlay", value) => settings.flow_overlay = value == "true",
                ("dlss_nr", value) => settings.neural_rendering = value == "true",
                ("nr_edition", value) => {
                    if let Some(edition) = NrEdition::parse(value) {
                        settings.nr_edition = edition;
                    }
                }
                ("nr_motion", "zero") => settings.nr_flow = false,
                ("nr_preset_official", value) => {
                    if let Some(p) = NrPreset::parse(value) {
                        settings.set_nr_preset(NrEdition::Official, p);
                    }
                }
                ("nr_preset_compatible", value) => {
                    if let Some(p) = NrPreset::parse(value) {
                        settings.set_nr_preset(NrEdition::Compatible, p);
                    }
                }
                ("nr_motion", "flow") => settings.nr_flow = true,
                ("nr_style", value) => {
                    if let Some(style) = NrStyle::parse(value) {
                        settings.nr_tuning.style = style;
                    }
                }
                ("nr_intensity", _) => settings.nr_tuning.intensity = number(NrTuning::STRENGTH, 100),
                ("nr_local_tone", _) => settings.nr_tuning.local_tone = number(NrTuning::STRENGTH, 100),
                ("nr_local_structure", _) => settings.nr_tuning.local_structure = number(NrTuning::STRENGTH, 100),
                ("nr_skin_structure", _) => settings.nr_tuning.skin_structure = number(NrTuning::STRENGTH, 100),
                ("nr_auto_skin_mask", "false") => settings.nr_tuning.auto_skin_mask = false,
                ("nr_auto_skin_mask", "true") => settings.nr_tuning.auto_skin_mask = true,
                ("nr_scale", value) => {
                    if let Ok(percent @ (50 | 75 | 100)) = value.parse() {
                        settings.nr_scale = percent;
                    }
                }
                ("flow", value) => {
                    if let Some(provider) = FlowProvider::from_name(value) {
                        settings.flow.provider = provider;
                    }
                }
                ("flow_scale", value) => {
                    if let Some(scale) = FlowScale::parse(value) {
                        settings.flow.scale = scale;
                    }
                }
                (key, value)
                    if let Some(provider) = key.strip_suffix("_preset").and_then(FlowProvider::from_name)
                        && let Some(preset) = FlowPreset::from_name(value) =>
                {
                    settings.flow.presets[provider.index()] = preset;
                }
                ("fps_position", value) => {
                    settings.fps_position =
                        FpsPosition::ALL.into_iter().find(|p| p.name() == value).unwrap_or_default();
                }
                ("fps_size", value) => {
                    settings.fps_size = FpsSize::ALL.into_iter().find(|s| s.name() == value).unwrap_or_default();
                }
                ("hud_lock", value) => settings.hud.lock = value == "true",
                ("hud_crosshair", value) => settings.hud.crosshair = value == "true",
                ("hud_subtitles", value) => settings.hud.subtitles = value == "true",
                ("hud_dynamic", value) => settings.hud.dynamic = value == "true",
                ("hud_anti_flicker", value) => settings.hud.anti_flicker = value == "true",
                ("dedup", value) => {
                    if let Some(mode) = DedupMode::parse(value) {
                        settings.dedup = mode;
                    }
                }
                ("vrr", "true") => settings.display_sync = DisplaySync::Vrr,
                ("display_sync", "vsync") => display_sync = Some(DisplaySync::Vsync),
                ("display_sync", "automatic") => display_sync = Some(DisplaySync::Vsync),
                ("display_sync", "vrr") => display_sync = Some(DisplaySync::Vrr),
                ("reflex", "on") => settings.reflex = ReflexMode::On,
                ("reflex", "off") => settings.reflex = ReflexMode::Off,
                ("performance", "true") => settings.performance = true,
                ("appearance", "light") => settings.appearance = Appearance::Light,
                ("appearance", "dark") => settings.appearance = Appearance::Dark,
                ("theme", name) => {
                    if let Some(theme) = Theme::ALL.into_iter().find(|t| t.name() == name) {
                        settings.theme = theme;
                    }
                }
                ("upscaler", value) => upscaler = Upscaler::from_name(value),
                ("white_balance", "gray-world" | "gray-index") => settings.white_balance = WhiteBalance::Smart,
                ("white_balance", value) => settings.white_balance = WhiteBalance::parse(value).unwrap_or_default(),
                ("balance_strength", _) => settings.balance_strength = ((number((0, 100), 100) + 12) / 25 * 25) as u32,
                ("ngu_mode", _) => settings.video.ngu_mode = number((0, 1), 0) as u32,
                ("ngu_quality", _) => settings.video.ngu_quality = number((1, 4), 2) as u32,
                ("ngu_precision", _) => settings.video.ngu_precision = number((0, 2), 0) as u32,
                ("rtx_vsr", "true") => legacy_vsr = true,
                ("rtx_vsr_model", name) => settings.video.vsr_model = VsrModel::parse(name).unwrap_or_default(),
                ("rtx_vsr_quality", _) => settings.video.quality = number((1, 4), 2) as u32,
                ("spatial_fallback", value) => legacy_spatial = Upscaler::from_name(value).unwrap_or_default(),
                ("rtx_hdr", "true") => settings.video.hdr = true,
                ("rtx_hdr_peak", _) if value.parse::<i32>().is_ok() => {
                    // Older profiles stored a numeric value, even at 400 nits.
                    settings.video.peak = number(VideoEnhancement::PEAK, 400);
                    settings.video.auto_peak = false;
                }
                ("rtx_hdr_peak_auto", "true" | "false") => auto_peak = Some(value == "true"),
                ("nis_sharpness", _) => {
                    settings.video.nis_sharpness =
                        VideoEnhancement::decimal_ticks(value, 1).unwrap_or(settings.video.nis_sharpness).clamp(0, 100)
                }
                ("fsr_attenuation", _) => {
                    settings.video.fsr_attenuation = VideoEnhancement::decimal_ticks(value, 10)
                        .unwrap_or(settings.video.fsr_attenuation)
                        .clamp(0, 20)
                }
                ("rtx_hdr_middle_gray", _) => settings.video.middle_gray = number(VideoEnhancement::MIDDLE_GRAY, 50),
                ("rtx_hdr_contrast", _) => settings.video.contrast = number(VideoEnhancement::ADJUSTMENT, 0),
                ("rtx_hdr_saturation", _) => settings.video.saturation = number(VideoEnhancement::ADJUSTMENT, 0),
                ("language", locale) => {
                    if let Some(language) = Language::from_locale(locale) {
                        settings.language = language;
                    }
                }
                _ => {}
            }
        }
        if let Some(auto) = auto_peak {
            settings.video.auto_peak = auto;
        }
        // Legacy files may only have motion=, or a stale remembered flow=.
        if let Some(provider) = motion {
            settings.flow.enabled = true;
            settings.flow.provider = provider;
        }
        settings.display_sync = display_sync.unwrap_or(settings.display_sync);
        // Only older files could request two algorithms. Keep their non-RTX
        // choice until the background adapter check resolves that ambiguity.
        if upscaler.is_some() || !legacy_spatial.spatial() {
            legacy_spatial = Upscaler::Off;
        }
        settings.video.upscaler = upscaler.unwrap_or(if legacy_vsr { Upscaler::Vsr } else { legacy_spatial });
        (settings, legacy_spatial)
    }

    pub fn save(self) -> std::io::Result<()> {
        storage::save("settings.ini", &self.ini())
    }

    fn ini(self) -> String {
        let backend = match self.backend {
            Backend::Vfg => "vfg",
            Backend::Xess => "xess",
            Backend::Memc => "memc",
        };
        let flow = self.flow.provider.name();
        let motion = if self.flow.enabled { flow } else { "zero" };
        let [nvofa, fidelityfx, dis] = self.flow.presets.map(FlowPreset::name);
        let scale = self.flow.scale.percent();
        let video = self.video;
        let white_balance = self.white_balance.name();
        let balance_strength = self.balance_strength;
        let (overlay, nr, nr_scale) = (self.flow_overlay, self.neural_rendering, self.nr_scale);
        let nr_edition = self.nr_edition.name();
        let [official, compatible] = self.nr_presets.map(NrPreset::name);
        let NrTuning { style, intensity, local_tone, local_structure, skin_structure, auto_skin_mask } = self.nr_tuning;
        let nr_style = style.name();
        let adapter = if self.adapter_key == 0 { "auto".to_owned() } else { format!("{:016x}", self.adapter_key) };
        let nr_motion = if self.nr_flow { "flow" } else { "zero" };
        format!(
            "compute_adapter={adapter}\nbackend={backend}\ngeneration_enabled={}\nquality={}\nmultiplier={}\nxess_multiplier={}\nmemc_preset={}\nvfg_performance={}\nmotion={motion}\nflow={flow}\n\
             flow_scale={scale}\nnvofa_preset={nvofa}\nfidelityfx_preset={fidelityfx}\ndis_preset={dis}\n\
             flow_overlay={overlay}\ndlss_nr={nr}\nnr_edition={nr_edition}\nnr_motion={nr_motion}\nnr_scale={nr_scale}\n\
             nr_preset_official={official}\nnr_preset_compatible={compatible}\n\
             nr_style={nr_style}\nnr_intensity={intensity}\nnr_local_tone={local_tone}\nnr_local_structure={local_structure}\n\
             nr_skin_structure={skin_structure}\nnr_auto_skin_mask={auto_skin_mask}\n\
             fps_position={}\nfps_size={}\nhud_lock={}\nhud_crosshair={}\nhud_subtitles={}\n\
             hud_dynamic={}\nhud_anti_flicker={}\n\
             dedup={}\nrepair=false\nvrr={}\nlatency=balanced\ndisplay_sync={}\nreflex={}\nperformance={}\nlanguage={}\n\
             appearance={}\ntheme={}\nwhite_balance={white_balance}\nbalance_strength={balance_strength}\nupscaler={}\nngu_mode={}\nngu_quality={}\nngu_precision={}\nrtx_vsr_model={}\nrtx_vsr_quality={}\nrtx_hdr={}\nrtx_hdr_peak={}\nrtx_hdr_peak_auto={}\nnis_sharpness={}\nfsr_attenuation={:.1}\nrtx_hdr_middle_gray={}\nrtx_hdr_contrast={}\nrtx_hdr_saturation={}\n",
            self.generation_enabled,
            self.quality,
            self.multiplier,
            self.xess_multiplier,
            self.memc_preset.name(),
            self.vfg_performance,
            self.fps_position.name(),
            self.fps_size.name(),
            self.hud.lock,
            self.hud.crosshair,
            self.hud.subtitles,
            self.hud.dynamic,
            self.hud.anti_flicker,
            self.dedup.name(),
            self.display_sync == DisplaySync::Vrr,
            self.display_sync.name(),
            if self.reflex == ReflexMode::On { "on" } else { "off" },
            self.performance,
            self.language.locale(),
            self.appearance.name(),
            self.theme.name(),
            video.upscaler.name(),
            video.ngu_mode,
            video.ngu_quality,
            video.ngu_precision,
            video.vsr_model.name(),
            video.quality,
            video.hdr,
            video.peak,
            video.auto_peak,
            video.nis_sharpness,
            video.fsr_attenuation as f64 / 10.,
            video.middle_gray,
            video.contrast,
            video.saturation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memc_presets_keep_other_multipliers_and_scale_only_the_motion_search() {
        let mut s = Settings::from_ini("backend=memc\ngeneration_enabled=true\nmultiplier=4\nxess_multiplier=3");
        assert_eq!(s.active_backend(), Some(Backend::Memc));
        assert_eq!(s.memc_preset, MemcPreset::Performance);
        assert_eq!(s.selected_multiplier(), 2);
        assert_eq!(s.memc_preset.guide(3840, 2160), [640, 360]);
        s.memc_preset = MemcPreset::Standard;
        assert_eq!(s.memc_preset.guide(3840, 2160), [960, 540]);
        assert_eq!(s.memc_preset.guide(1440, 1080), [720, 540]);
        assert_eq!(s.memc_preset.guide(320, 240), [320, 240]);
        assert_eq!(Settings::from_ini(&s.ini()), s);
        assert_eq!((s.multiplier, s.xess_multiplier), (4, 3));
        assert_eq!(s.for_signal(true).active_backend(), Some(Backend::Memc));
    }

    #[test]
    fn portable_adapter_preference_uses_a_stable_key() {
        let s = Settings { adapter_key: 0xef00123456781234, ..Default::default() };
        assert_eq!(Settings::from_ini(&s.ini()).adapter_key, s.adapter_key);
        for ini in ["", "compute_adapter=auto", "compute_adapter=bad-key"] {
            assert_eq!(Settings::from_ini(ini).adapter_key, 0);
        }
    }

    #[test]
    fn white_balance_round_trips_and_stays_available_on_hdr() {
        assert_eq!(WhiteBalance::ALL.map(|m| m.label(Language::Hans)), ["关闭", "自适应", "灰边缘", "亮部加权"]);
        assert_eq!(WhiteBalance::ALL.map(|m| m as u32), [0, 5, 3, 2]);
        for name in ["gray-world", "gray-index", "adaptive"] {
            assert_eq!(Settings::from_ini(&format!("white_balance={name}")).white_balance, WhiteBalance::Smart);
        }
        let preview = Settings::from_ini("white_balance=smart\nbalance_strength=48");
        assert_eq!(
            (preview.white_balance, preview.balance_strength, preview.balance_view),
            (WhiteBalance::Smart, 50, BalanceView::Auto)
        );
        for text in ["upscaler=fsr1", "white_balance=unknown"] {
            assert_eq!(Settings::from_ini(text).white_balance, WhiteBalance::Off);
        }
        for white_balance in WhiteBalance::ALL {
            let state = Settings { white_balance, ..Default::default() };
            assert_eq!(Settings::from_ini(&state.ini()), state);
            assert_eq!(state.for_signal(true).white_balance, white_balance);
        }
    }

    #[test]
    fn desktop_defaults_match_the_render_adapter_and_survive_reload() {
        let compatible = NrEdition::Compatible as u32;
        for (mask, prefer_vfg, backend, edition) in [
            (compatible | NrEdition::Official as u32, true, Backend::Vfg, NrEdition::Official),
            (compatible, true, Backend::Vfg, NrEdition::Compatible),
            (compatible, false, Backend::Xess, NrEdition::Compatible),
            (0, false, Backend::Xess, NrEdition::Official),
        ] {
            let defaults = Settings::for_adapter(mask, prefer_vfg);
            assert_eq!(defaults.backend, backend);
            assert!(!defaults.generation_enabled && !defaults.vfg_performance && !defaults.flow.enabled);
            assert_eq!((defaults.quality, defaults.selected_multiplier(), defaults.dedup), (1, 2, DedupMode::Off));
            assert_eq!(
                (defaults.flow.provider, defaults.flow.preset(), defaults.flow.scale),
                (FlowProvider::FidelityFx, FlowPreset::Medium, FlowScale::Half)
            );
            assert!(!defaults.flow_overlay && !defaults.video.hdr && !defaults.neural_rendering);
            assert_eq!((defaults.video.upscaler, defaults.white_balance), (Upscaler::Off, WhiteBalance::Off));
            assert_eq!((defaults.display_sync, defaults.reflex), (DisplaySync::Vsync, ReflexMode::Off));
            assert_eq!(
                (defaults.nr_edition, defaults.nr_model().preset, defaults.nr_flow, defaults.nr_scale),
                (edition, NrPreset::B, true, 50)
            );
            let t = defaults.nr_tuning;
            assert_eq!(t.style, NrStyle::Default);
            assert_eq!([t.intensity, t.local_tone, t.local_structure, t.skin_structure], [100; 4]);
            assert_eq!(Settings::parse("", defaults).0, defaults);
            assert_eq!(Settings::parse(&defaults.ini(), Settings::for_adapter(0, !prefer_vfg)).0, defaults);
            assert_eq!(Settings::parse("generation_enabled=true", defaults).0.active_backend(), Some(backend));
        }
    }

    #[test]
    fn appearance_and_locale_round_trip_independently() {
        assert_eq!(Settings::from_ini("appearance=unknown\n").appearance, Appearance::System);
        assert_eq!(Settings::from_ini("backend=xess\n").appearance, Appearance::System);
        assert_eq!(Settings::default().theme, Theme::ViceCity);
        assert_eq!(Settings::from_ini("appearance=dark\n").theme, Theme::ViceCity);
        assert_eq!(Settings::from_ini("theme=unknown\n").theme, Theme::ViceCity);
        assert_eq!(Settings::from_ini("theme=default\n").theme, Theme::Default);
        for language in Language::ALL {
            for appearance in Appearance::ALL {
                for theme in Theme::ALL {
                    let state = Settings { language, appearance, theme, ..Settings::default() };
                    assert_eq!(Settings::from_ini(&state.ini()), state);
                }
            }
        }
    }

    #[test]
    fn dedup_modes_round_trip_and_half_rate_only_applies_to_60_hz() {
        use crate::video::Rate;
        for mode in DedupMode::ALL {
            let settings = Settings { dedup: mode, ..Settings::default() };
            assert_eq!(Settings::from_ini(&settings.ini()), settings);
        }
        assert_eq!(Settings::from_ini("dedup=unknown").dedup, DedupMode::Off);
        for rate in [Rate::FPS_60, Rate::FPS_5994] {
            assert_eq!(DedupMode::HalfRate.for_rate(rate), DedupMode::HalfRate);
        }
        for rate in [Rate::FPS_120, Rate::FPS_11988, Rate::ratio(11988, 100).unwrap()] {
            assert_eq!(DedupMode::ThirdRate.for_rate(rate), DedupMode::ThirdRate);
        }
        for hz in [30, 60, 90, 100, 119, 121, 144, 240] {
            assert_eq!(DedupMode::ThirdRate.for_rate(Rate::ratio(hz, 1).unwrap()), DedupMode::Off);
        }
        for hz in [24, 30, 50, 120] {
            assert_eq!(DedupMode::HalfRate.for_rate(Rate::ratio(hz, 1).unwrap()), DedupMode::Off);
        }
    }

    #[test]
    fn latency_and_sync_choices_migrate_independently() {
        for mode in ["balanced", "smooth", "competitive"] {
            for dedup in [true, false] {
                let settings =
                    Settings::from_ini(&format!("latency={mode}\nrepair=true\ndedup={dedup}\nmultiplier=4\n"));
                let dedup = if dedup { DedupMode::Auto } else { DedupMode::Off };
                assert_eq!(settings, Settings { dedup, multiplier: 4, ..Settings::default() });
                assert!(settings.ini().contains("\nlatency=balanced\n"));
            }
        }
        let legacy = Settings::from_ini("repair=true\nvrr=true\n");
        assert_eq!(legacy.display_sync, DisplaySync::Vrr);
        assert_eq!(Settings::from_ini(&legacy.ini()), legacy);
        assert_eq!(Settings::default().display_sync, DisplaySync::Vsync);
        assert_eq!(Settings::from_ini("display_sync=vsync\n").display_sync, DisplaySync::Vsync);
        let competitive =
            Settings::from_ini("latency=competitive\ndisplay_sync=automatic\nrepair=true\nvrr=true\ndedup=false\n");
        assert_eq!(competitive.display_sync, DisplaySync::Vsync);
        assert!(competitive.ini().contains("display_sync=vsync\n"));
        assert_eq!(Settings::from_ini(&competitive.ini()), competitive);
        assert_eq!(legacy.reflex, ReflexMode::Off);
        let with_reflex = Settings { reflex: ReflexMode::On, ..competitive };
        assert_eq!(Settings::from_ini(&with_reflex.ini()), with_reflex);
    }

    #[test]
    fn saved_language_aliases_restore_the_canonical_catalog() {
        for (saved, catalog) in [("zh-HK", "zh-Hant"), ("zh-MO", "zh-Hant"), ("pt-PT", "pt-BR")] {
            let settings = Settings::from_ini(&format!("language={saved}\n"));
            assert_eq!(settings.language.locale(), catalog);
            assert_eq!(Settings::from_ini(&settings.ini()).language, settings.language);
        }
    }

    #[test]
    fn generation_switch_preserves_config_and_loads_legacy_preview() {
        let mut settings =
            Settings::from_ini("backend=xess\ngeneration_enabled=true\nmotion=fidelityfx\nquality=2\nmultiplier=4\n");
        assert_eq!(settings.active_backend(), Some(Backend::Xess));
        assert_eq!(settings.selected_multiplier(), 2); // Legacy file stores only the VFG selection.
        settings.xess_multiplier = 3;
        assert_eq!(Settings::from_ini(&settings.ini()).selected_multiplier(), 3);
        assert_eq!(Settings { backend: Backend::Vfg, ..settings }.selected_multiplier(), 4);
        settings.generation_enabled = false;
        let mut restored = Settings::from_ini(&settings.ini());
        assert_eq!(restored, settings);
        assert_eq!(restored.active_backend(), None);
        restored.generation_enabled = true;
        assert_eq!(restored.active_backend(), Some(Backend::Xess));
        assert_eq!(restored.flow.active(), Some((FlowProvider::FidelityFx, FlowPreset::Medium, FlowScale::Half)));

        let legacy = Settings::from_ini("backend=preview\nquality=0\nmultiplier=3\n");
        assert_eq!(legacy.active_backend(), None);
        assert_eq!((legacy.backend, legacy.quality, legacy.multiplier), (Backend::Vfg, 0, 3));
        assert!(!legacy.vfg_performance);
        let optimized = Settings { vfg_performance: true, multiplier: 4, ..Settings::default() };
        assert_eq!(Settings::from_ini(&optimized.ini()), optimized);
        assert!(optimized.supports_vfg_indexing());
        for quality in 0..=2 {
            for multiplier in [3, 4] {
                assert!(Settings { quality, multiplier, ..optimized }.supports_vfg_indexing());
            }
        }
        assert!(!Settings { backend: Backend::Xess, ..optimized }.supports_vfg_indexing());
        assert!(!Settings { multiplier: 2, ..optimized }.supports_vfg_indexing());
        assert!(Settings { multiplier: 2, quality: 2, ..optimized }.supports_vfg_indexing());
    }

    #[test]
    fn flow_presets_and_scale_survive_switching_and_zero_motion() {
        let mut settings = Settings::from_ini("motion=zero\nflow=dis\nflow_scale=75\ndis_preset=bad\n");
        assert_eq!(settings.flow.provider, FlowProvider::Dis);
        assert_eq!(settings.flow.preset(), FlowPreset::Medium);
        assert_eq!(settings.flow.scale, FlowScale::Half);
        assert_eq!(settings.flow.active(), None);
        assert!(!settings.flow_overlay && !settings.neural_rendering);
        assert!(Settings::from_ini("dlss_nr=true").nr_flow);
        assert_eq!(settings.nr_edition, NrEdition::Official);
        settings.nr_edition = NrEdition::Compatible;
        settings.nr_flow = false;
        assert_eq!(Settings::from_ini("nr_scale=0").nr_scale, 50);
        settings.flow_overlay = true;
        settings.neural_rendering = true;
        settings.nr_scale = 75;
        for (provider, preset) in FlowProvider::ALL.into_iter().zip(FlowPreset::ALL) {
            settings.flow.provider = provider;
            settings.flow.set_preset(preset);
        }
        for provider in FlowProvider::ALL {
            settings.flow.provider = provider;
            for scale in FlowScale::ALL {
                settings.flow.scale = scale;
                for enabled in [false, true] {
                    settings.flow.enabled = enabled;
                    let restored = Settings::from_ini(&settings.ini());
                    assert_eq!(restored, settings);
                    assert_eq!(
                        restored.flow.active(),
                        enabled.then_some((provider, FlowPreset::ALL[provider.index()], scale))
                    );
                }
            }
        }
    }

    #[test]
    fn nr_style_and_adjustments_survive_round_trip_and_legacy_settings() {
        assert_eq!(Settings::from_ini("dlss_nr=true\nnr_edition=compatible").nr_tuning, NrTuning::default());
        for style in NrStyle::ALL {
            for auto_skin_mask in [false, true] {
                let nr_tuning = NrTuning {
                    style,
                    intensity: 25,
                    local_tone: 0,
                    local_structure: 67,
                    skin_structure: 30,
                    auto_skin_mask,
                };
                let config = Settings { nr_tuning, ..Settings::default() };
                assert_eq!(Settings::from_ini(&config.ini()), config);
            }
        }
        let invalid = Settings::from_ini(
            "nr_style=bogus\nnr_auto_skin_mask=x\nnr_intensity=130\nnr_local_tone=-1\nnr_skin_structure=bad",
        );
        assert_eq!(invalid.nr_tuning, NrTuning { local_tone: 0, ..NrTuning::default() });
    }

    #[test]
    fn nr_editions_remember_models_and_ignore_stale_fallbacks() {
        let mut config = Settings::from_ini("nr_edition=official\nnr_preset_compatible=unknown");
        assert_eq!(config.nr_presets, [NrPreset::B; 2]);
        config.set_nr_preset(NrEdition::Compatible, NrPreset::A);
        assert_eq!(Settings::from_ini(&config.ini()), config);
        let available = config.nr_edition.for_adapter(NrEdition::Compatible as u32);
        let requested = config.model_for(available);
        let restored = NrModel { preset: NrPreset::B, ..requested };
        let fallback = NrFallback { requested, restored, revision: config.nr_revision };
        config.nr_revision += 1;
        assert!(!fallback.apply(&mut config, available));
        let current = NrFallback { revision: config.nr_revision, ..fallback };
        assert!(!current.apply(&mut config, NrEdition::Official));
        assert!(current.apply(&mut config, available));
        assert_eq!(config.nr_presets, [NrPreset::B; 2]);
        assert_eq!(config.nr_edition, NrEdition::Official);
        assert!(!current.apply(&mut config, available));
    }

    #[test]
    fn native_hdr_bypasses_sdr_processing_without_changing_preferences() {
        for engine in Backend::ALL {
            for upscaler in Upscaler::ALL {
                let mut selected = Settings { generation_enabled: true, backend: engine, ..Default::default() };
                selected.video.hdr = true;
                selected.video.upscaler = upscaler;
                let active = selected.for_signal(true);
                assert_eq!(active.active_backend(), Some(engine));
                assert_eq!(Settings { generation_enabled: false, ..selected }.for_signal(true).active_backend(), None);
                assert!(!active.video.hdr);
                assert_eq!(active.video.upscaler, Upscaler::Off);
                assert_eq!(selected.for_signal(false), selected);
                assert_eq!(selected.active_backend(), Some(engine));
                assert_eq!(selected.video.upscaler, upscaler);
                assert!(selected.video.hdr);
            }
        }
    }

    #[test]
    fn rtx_video_preserves_app_settings_and_maps_neutral_hdr_adjustments() {
        let legacy = Settings::from_ini("backend=xess\n");
        assert!(legacy.video.auto_peak);
        assert_eq!(legacy.video.hdr_values(), [0, 50, 100, 100]);
        assert_eq!(legacy.video.upscaler, Upscaler::Off);
        let settings = Settings::from_ini(
            "rtx_vsr=true\nrtx_vsr_quality=4\nrtx_hdr=true\nrtx_hdr_peak=1250\nrtx_hdr_middle_gray=65\nrtx_hdr_contrast=-17\nrtx_hdr_saturation=35\n",
        );
        assert_eq!(settings.video.hdr_values(), [1250, 65, 83, 135]);
        assert!(settings.video.upscaler == Upscaler::Vsr && settings.video.hdr);
        assert_eq!(settings.video.quality, 4);
        assert_eq!(settings.video.vsr_model, VsrModel::Standard);
        assert_eq!(Settings::from_ini("rtx_vsr_model=unknown").video.vsr_model, VsrModel::Standard);
        assert_eq!(Settings::from_ini(&settings.ini()), settings);
        for upscaler in Upscaler::ALL {
            let mut settings = settings;
            settings.video.upscaler = upscaler;
            settings.video.vsr_model = VsrModel::HighBitrate;
            assert_eq!(Settings::from_ini(&settings.ini()), settings);
        }
    }

    #[test]
    fn hud_and_fullscreen_settings_round_trip_independently() {
        let defaults = Settings::from_ini("fps_position=invalid\nfps_size=bad");
        assert_eq!((defaults.fps_position, defaults.fps_size), (FpsPosition::Off, FpsSize::Medium));
        assert_eq!(defaults.hud.flags(), 0);
        assert_eq!((defaults.video.fsr_attenuation, defaults.video.nis_sharpness), (10, 50));
        for fps_position in FpsPosition::ALL {
            for fps_size in FpsSize::ALL {
                for flags in 0..32 {
                    let hud = Hud {
                        lock: flags & 1 != 0,
                        crosshair: flags & 2 != 0,
                        subtitles: flags & 4 != 0,
                        dynamic: flags & 8 != 0,
                        anti_flicker: flags & 16 != 0,
                    };
                    assert_eq!(hud == Hud::ALL, flags == 31);
                    let s = Settings { fps_position, fps_size, hud, ..defaults };
                    assert_eq!(Settings::from_ini(&s.ini()), s);
                    assert_eq!(hud.flags(), flags);
                }
            }
        }
    }

    #[test]
    fn display_peak_and_sharpness_preserve_user_overrides() {
        let mut auto = Settings::from_ini("nis_sharpness=33.7\nfsr_attenuation=0.752\n");
        assert!(auto.video.auto_peak);
        for (display, nits) in [(0, 400), (280, 400), (820, 820), (2500, 2000), (11000, 400)] {
            assert_eq!(auto.video.output_peak(display), nits);
        }
        for (upscaler, value) in [(Upscaler::Nis, Some(34)), (Upscaler::Fsr1, Some(8)), (Upscaler::Ngu, None)] {
            auto.video.upscaler = upscaler;
            assert_eq!(auto.video.sharpness(), value);
            assert_eq!(Settings::from_ini(&auto.ini()), auto);
        }
        let limits = Settings::from_ini("nis_sharpness=999\nfsr_attenuation=20");
        assert_eq!((limits.video.nis_sharpness, limits.video.fsr_attenuation), (100, 20));
        assert_eq!(VideoEnhancement::decimal_ticks("1,327", 10), Some(13));
        assert_eq!(VideoEnhancement::decimal_ticks("NaN", 10), None);
        let manual = Settings::from_ini("rtx_hdr_peak=400\n");
        assert!(!manual.video.auto_peak);
        assert_eq!(manual.video.output_peak(1200), 400);
        assert_eq!(Settings::from_ini(&manual.ini()), manual);
        let remembered = Settings::from_ini("rtx_hdr_peak_auto=true\nrtx_hdr_peak=950");
        assert_eq!(remembered.video.output_peak(700), 700);
        assert_eq!(remembered.video.peak, 950);
        assert_eq!(Settings::from_ini(&remembered.ini()), remembered);
    }

    #[test]
    fn ngu_controls_round_trip_independently() {
        let text = "upscaler=ngu\nngu_mode=1\nngu_quality=4\nngu_precision=2\nrtx_vsr_quality=3\n";
        let s = Settings::from_ini(text);
        assert_eq!(s.video.upscaler, Upscaler::Ngu);
        assert_eq!((s.video.ngu_mode, s.video.ngu_quality, s.video.ngu_precision, s.video.quality), (1, 4, 2, 3));
        assert_eq!(s, Settings::from_ini(&s.ini()));
        let defaults = Settings::from_ini("upscaler=ngu");
        assert_eq!((defaults.video.ngu_mode, defaults.video.ngu_quality, defaults.video.ngu_precision), (0, 2, 0));
    }

    #[test]
    fn first_launch_displays_off_then_remembers_every_explicit_choice() {
        for ini in ["", "language=zh-Hans\n", "upscaler=\n", "upscaler=unknown\n"] {
            assert_eq!(Settings::from_ini(ini).video.upscaler, Upscaler::Off);
        }
        let mut settings = Settings::default();
        for mode in Upscaler::ALL.into_iter().chain([Upscaler::Off]) {
            settings.video.upscaler = mode;
            settings = Settings::from_ini(&settings.ini());
            assert_eq!(settings.video.upscaler, mode);
        }
    }

    #[test]
    fn upscaler_migration_resolves_legacy_pairs_and_respects_hardware() {
        for text in ["spatial_fallback=nis\nrtx_vsr=true", "rtx_vsr=true\nspatial_fallback=nis"] {
            let (settings, legacy) = Settings::read_ini(text);
            assert_eq!(settings.video.upscaler, Upscaler::Vsr);
            assert_eq!(legacy, Upscaler::Nis);
        }
        assert_eq!(Settings::read_ini("upscaler=vsr\nspatial_fallback=nis").1, Upscaler::Off);
        assert_eq!(Settings::read_ini("rtx_vsr=true").1, Upscaler::Off);
        assert_eq!(Settings::from_ini("spatial_fallback=fsr1").video.upscaler, Upscaler::Fsr1);
        assert_eq!(Settings::from_ini("upscaler=off\nrtx_vsr=true").video.upscaler, Upscaler::Off);
    }
}
