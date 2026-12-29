use super::*;
use crate::gpu::{self, Adapter, Features, ReflexState};
use crate::recording::codec::{Encoder, EncoderProbe, Inventory};
use std::sync::Arc;

// A worker returns all codecs, never a mask for a stale combo selection.
// Resolve the current selection on the UI thread in one lookup.
#[derive(Default)]
pub(super) struct EncoderCheck {
    target: Option<EncoderProbe>,
    pending: Option<std::thread::JoinHandle<Arc<Inventory>>>,
    inventory: Option<Arc<Inventory>>,
    mask: Option<u32>,
}
impl EncoderCheck {
    pub fn mask(&self) -> Option<u32> {
        self.mask
    }
    pub fn matches(&self, target: EncoderProbe) -> bool {
        self.target == Some(target)
    }
    pub fn checking(&self) -> bool {
        self.pending.is_some()
    }
    pub fn invalidate(&mut self) {
        *self = Self::default();
    }
    pub fn refresh(&mut self, requested: EncoderProbe, adapters: &[Adapter]) -> bool {
        if self.matches(requested) && self.mask.is_some() {
            return false;
        }
        let changed = !self.matches(requested);
        self.target = Some(requested);
        if let Some(job) = &self.pending {
            if !job.is_finished() {
                return changed;
            }
            self.inventory = self.pending.take().unwrap().join().ok();
        } else if self.inventory.is_none() {
            self.inventory = Inventory::cached(adapters);
        }
        if let Some(inventory) = &self.inventory {
            self.mask = Some(inventory.mask(requested));
            return true;
        }
        let adapters = adapters.to_vec();
        self.pending = Some(std::thread::spawn(move || Inventory::get(&adapters)));
        changed
    }
}

struct CodecReport<'a> {
    adapter: &'a str,
    encoder: Option<Encoder>,
    encode: u32,
    decode: u32,
}

impl<'a> CodecReport<'a> {
    fn new(adapter: &'a Adapter, adapters: &[Adapter], inventory: &Inventory) -> Self {
        let (encode, decode) = inventory.report(adapter, adapters);
        let encoder = Encoder::for_vendor(adapter.vendor).filter(|_| encode != 0);
        Self { adapter: &adapter.name, encoder, encode, decode }
    }

    fn describe(&self, lang: Language) -> String {
        let names = |mask: u32| {
            if mask == 0 {
                return lang.text(Text::Unavailable).to_owned();
            }
            ["H.264", "HEVC", "VP9", "AV1"]
                .into_iter()
                .enumerate()
                .filter_map(|(bit, name)| (mask & (1 << bit) != 0).then_some(name))
                .collect::<Vec<_>>()
                .join(" / ")
        };
        let title = match self.encoder {
            Some(engine) => format!("{}   ·   {}", Encoder::LABELS[engine as usize], self.adapter),
            None => self.adapter.to_owned(),
        };
        format!(
            "{title}\r\n{}  ·  {}\r\n{}  ·  {}",
            lang.text(Text::Encoder),
            names(self.encode),
            lang.text(Text::Decoder),
            names(self.decode)
        )
    }
}

impl Features {
    fn defaults(self, editions: u32, prefer_vfg: bool) -> Settings {
        let mut defaults = Settings::for_adapter(editions, prefer_vfg);
        if let Some(backend) = self.backend(defaults.backend) {
            defaults.backend = backend;
        }
        defaults
    }

    pub(super) fn has_generation(self) -> bool {
        self.vfg || self.xess || self.memc
    }

    pub(super) fn supports(self, backend: Backend) -> bool {
        match backend {
            Backend::Vfg => self.vfg,
            Backend::Xess => self.xess,
            Backend::Memc => self.memc,
        }
    }

    pub(super) fn backend(self, preferred: Backend) -> Option<Backend> {
        [preferred, Backend::Vfg, Backend::Xess, Backend::Memc].into_iter().find(|&b| self.supports(b))
    }
}

pub(super) fn installed_editions(mut editions: u32) -> u32 {
    let runtime = crate::storage::runtime("dlss-nr");
    if !runtime.join("nvngx.dll_halcyon_nr.dll").is_file() {
        return 0;
    }
    for (edition, folder) in [(NrEdition::Official, "official"), (NrEdition::Compatible, "community")] {
        if !runtime.join(folder).join("nvngx_dlssnr.dll").is_file() {
            editions &= !(edition as u32);
        }
    }
    editions
}

fn selectable(list: &[Adapter]) -> impl Iterator<Item = &Adapter> {
    // Without a unique PnP path identical boards can have the same key.
    // They are eligible for Auto but cannot safely be pinned across boots.
    list.iter().filter(|a| list.iter().filter(|b| a.key == b.key).count() == 1)
}

pub(super) fn choose(list: &[Adapter], settings: Settings) -> u64 {
    let explicit = selectable(list).find(|a| a.key == settings.adapter_key);
    let prefer_nv = settings.active_backend() == Some(Backend::Vfg)
        || settings.neural_rendering
        || settings.video.hdr
        || settings.video.upscaler == Upscaler::Vsr;
    explicit.or_else(|| list.iter().find(|a| prefer_nv && a.nvidia())).or_else(|| list.first()).map_or(0, |a| a.luid)
}

// Use the same runtime checks for a new profile, Restore defaults and playback.
pub(super) fn profile(luid: u64) -> (u32, Features, Settings) {
    let (editions, vfg) = gpu::options_for(luid);
    let editions = installed_editions(editions);
    let features = gpu::features_for(luid, vfg, &crate::storage::runtime(""));
    (editions, features, features.defaults(editions, vfg))
}

pub(super) fn probe(luid: u64, launch: &Launch, legacy: Upscaler) -> Option<(std::thread::JoinHandle<u32>, Upscaler)> {
    // Off-screen UI fixtures supply their own capabilities. Do not launch
    // concurrent NGX probes or overwrite the fixture when one completes.
    #[cfg(test)]
    if launch.mock_device {
        return None;
    }
    let runtime = crate::storage::runtime("rtx-video");
    let cache = crate::storage::video_cache(launch.simulation.is_some());
    (luid != 0 && (runtime.join("nvngx_vsr.dll").is_file() || runtime.join("nvngx_truehdr.dll").is_file()))
        .then(|| (std::thread::spawn(move || gpu::rtx_support(luid, &runtime, &cache)), legacy))
}

impl App {
    pub(super) fn can_reflex(&self) -> bool {
        self.features.reflex
            && !(self.worker.is_some()
                && matches!(
                    self.last.reflex.details.state(),
                    ReflexState::Unavailable | ReflexState::Error | ReflexState::Stalled
                ))
    }

    pub(super) fn can_hdr(&self) -> bool {
        self.hdr_available && self.rtx_hdr_available && self.rtx_probe.is_none() && !self.native_hdr()
    }

    pub(super) fn saved_settings(&self) -> Settings {
        let mut settings = self.config;
        if self.vsr_fallback {
            settings.video.upscaler = Upscaler::Vsr;
        }
        settings
    }

    pub(super) fn refresh_hardware(&mut self, enumerate: bool) {
        if enumerate {
            let list = gpu::adapters();
            if self.adapters != list {
                self.adapters = list;
                self.record.encoders.invalidate();
                if unsafe { !GetPropW(self.window, w!("Halcyon.Settings")).0.is_null() } {
                    self.check_record_encoders();
                    self.update_timer();
                }
            }
        }
        if self.worker.is_some() {
            return;
        }
        let luid = choose(&self.adapters, self.saved_settings());
        self.activate_adapter(luid);
    }

    pub(super) fn activate_adapter(&mut self, luid: u64) {
        if luid == self.gpu_luid {
            return;
        }
        self.gpu_luid = luid;
        let (editions, features, defaults) = profile(luid);
        self.nr_editions = editions;
        self.features = features;
        self.defaults = defaults;
        self.vsr_available = false;
        self.rtx_hdr_available = false;
        if self.vsr_fallback {
            self.config.video.upscaler = Upscaler::Vsr;
            self.vsr_fallback = false;
        }
        // A previous NGX probe must exit before a new one may start.
        if self.rtx_probe.is_none() {
            self.start_gpu_probe();
        }
        self.update_timer();
        self.labels();
        self.layout();
    }

    pub(super) fn start_gpu_probe(&mut self) {
        self.probe_luid = self.gpu_luid;
        self.rtx_probe = probe(self.gpu_luid, &self.launch, Upscaler::Off);
        if self.rtx_probe.is_none() && self.config.video.upscaler == Upscaler::Vsr {
            self.vsr_fallback = true;
            self.config.video.upscaler = Upscaler::Off;
        }
    }

    pub(super) fn settings_dialog(&self, open: bool) {
        if !open && unsafe { GetPropW(self.window, w!("Halcyon.Settings")).0.is_null() } {
            return;
        }
        let lang = self.config.language;
        let mut options = vec![lang.text(Text::Auto).to_owned()];
        let key = self.config.adapter_key;
        let mut selected = 0;
        for gpu in selectable(&self.adapters) {
            if gpu.key == key {
                selected = options.len();
            }
            options.push(gpu.name.clone());
        }
        let missing = selected == 0 && key != 0;
        if missing {
            selected = options.len();
            options.push(lang.text(Text::Unavailable).to_owned());
        }
        let running = self.worker.is_some();
        let next = choose(&self.adapters, self.saved_settings());
        let id = if running { self.last.adapter_id } else { next };
        let current = self.adapters.iter().find(|a| a.luid == id).map_or_else(
            || {
                lang.text(if running && id == 0 && self.last.signal != Signal::Error {
                    Text::GpuDetecting
                } else {
                    Text::Unavailable
                })
            },
            |gpu| gpu.name.as_str(),
        );
        let status = format!("{}  ·  {current}", lang.text(if running { Text::CurrentGpu } else { Text::NextGpu }));
        let hint = if missing || (running && self.last.adapter_fallback) {
            lang.text(Text::GpuMissing)
        } else if running && self.gpu_luid != next {
            lang.text(Text::GpuPending)
        } else if !self.features.has_generation() {
            lang.text(Text::GenerationUnavailable)
        } else {
            ""
        };
        let codecs = if self.adapters.is_empty() {
            lang.text(Text::CpuOnly).to_owned()
        } else if let Some(inventory) = &self.record.encoders.inventory {
            self.adapters
                .iter()
                .map(|a| CodecReport::new(a, &self.adapters, inventory).describe(lang))
                .collect::<Vec<_>>()
                .join("\r\n\r\n")
        } else {
            lang.text(if self.record.encoders.checking() { Text::Checking } else { Text::Unavailable }).to_owned()
        };
        dialog::settings(self.window, lang, open, &options, selected, &status, hint, &codecs);
        self.recording_settings();
    }

    pub(super) fn change_gpu(&mut self, index: usize) {
        let mut proposed = self.saved_settings();
        proposed.adapter_key = if index == 0 {
            0
        } else if let Some(gpu) = selectable(&self.adapters).nth(index - 1) {
            gpu.key
        } else {
            self.settings_dialog(false);
            return;
        };
        if proposed.adapter_key == self.config.adapter_key {
            return;
        }
        if self.launch.simulation.is_none()
            && let Err(error) = proposed.save()
        {
            self.settings_dialog(false);
            self.save_error(error);
            return;
        }
        self.config.adapter_key = proposed.adapter_key;
        self.refresh_hardware(false);
        self.settings_dialog(false);
        self.labels();
        self.layout();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Requires local D3D12 devices and the staged application runtimes"]
    fn probe_installed_adapters() {
        let runtime = crate::storage::runtime("");
        let adapters = gpu::adapters();
        assert!(!adapters.is_empty());
        for adapter in adapters {
            let (nr, vfg) = gpu::options_for(adapter.luid);
            let features = gpu::features_for(adapter.luid, vfg, &runtime);
            let rtx = gpu::rtx_support(
                adapter.luid,
                &runtime.join("rtx-video"),
                &crate::storage::root().join("test-rtx-cache"),
            );
            eprintln!("{} key={:016x} {features:?} nr={nr} rtx={rtx}", adapter.name, adapter.key);
            if !adapter.nvidia() {
                assert!(!features.vfg && !features.reflex && nr == 0 && rtx == 0);
            }
        }
    }

    #[test]
    fn old_encoder_result_never_unlocks_a_new_target() {
        use crate::recording::codec::Codec;
        let target = EncoderProbe {
            codec: Codec::Avc,
            size: [1920, 1080],
            rate: Rate::FPS_60,
            mbps: 25.,
            devices: Encoder::Nvenc.bit(),
        };
        // Simulate changing the codec while a single inventory job is completing.
        let vp9 = EncoderProbe { codec: Codec::Vp9, ..target };
        let mut check = EncoderCheck {
            target: Some(target),
            pending: Some(std::thread::spawn(Inventory::fixture_nvenc)),
            inventory: None,
            mask: None,
        };
        while check.checking() {
            check.refresh(vp9, &[]);
            std::thread::yield_now();
        }
        assert_eq!(check.mask(), Some(0));
        assert!(check.matches(vp9));
        assert!(!check.matches(target));
        assert!(!check.matches(EncoderProbe { size: [3840, 2160], ..vp9 }));
        assert!(!check.matches(EncoderProbe { rate: Rate::FPS_120, ..vp9 }));
        assert!(!check.matches(EncoderProbe { mbps: 50., ..vp9 }));
        assert!(check.refresh(target, &[]));
        assert_eq!(check.mask(), Some(Encoder::Nvenc.bit()));
        assert!(!check.checking());
    }

    #[test]
    fn default_sync_and_hardware_profiles() {
        for bits in 0..8 {
            let f = Features { vfg: bits & 1 != 0, xess: bits & 2 != 0, memc: bits & 4 != 0, ..Default::default() };
            for editions in 0..4 {
                let s = f.defaults(editions, f.vfg);
                assert_eq!(s.display_sync, DisplaySync::Vsync);
                assert_eq!(s.adapter_key, 0);
                assert!(!s.neural_rendering && !s.generation_enabled && !s.video.hdr);
                assert!(editions == 0 || s.nr_edition.available(editions));
                assert!(bits == 0 || f.supports(s.backend));
            }
        }
    }

    #[test]
    fn reset_repopulates_controls_for_each_hardware_family() {
        use super::super::surface::Role;
        use crate::settings::{FpsSize, Hud, WhiteBalance};
        let values = |app: &App| {
            app.controls
                .items()
                .filter_map(|(id, h, role)| {
                    let msg = match role {
                        Role::Toggle | Role::AccentToggle | Role::Radio | Role::Segment => BM_GETCHECK,
                        Role::Choice => CB_GETCURSEL,
                        Role::Slider => TBM_GETPOS,
                        _ => return None,
                    };
                    Some((id, enabled(h), unsafe { SendMessageW(h, msg, None, None).0 }))
                })
                .collect::<Vec<_>>()
        };
        audit::with_offscreen_app(w!("HalcyonHardwareDefaults"), |_, state| {
            let mut state = state.borrow_mut();
            let app = state.as_mut().unwrap();
            app.change(TAB, 0);
            for (features, editions) in [
                (Features { vfg: true, xess: true, memc: true, reflex: true }, 3),
                (Features { vfg: true, reflex: true, ..Default::default() }, 2),
                (Features { xess: true, memc: true, ..Default::default() }, 0),
                (Features { memc: true, ..Default::default() }, 0),
                (Features::default(), 0),
            ] {
                app.features = features;
                app.nr_editions = editions;
                app.gpu_luid = u64::from(features.has_generation());
                app.adapters = if app.gpu_luid == 0 {
                    vec![]
                } else {
                    vec![Adapter {
                        key: 12,
                        luid: 1,
                        name: "GPU".into(),
                        vendor: if features.vfg { 0x10de } else { 0x8086 },
                    }]
                };
                app.defaults = features.defaults(editions, features.vfg);
                app.config = Settings { language: Language::Hans, appearance: Appearance::Dark, ..app.defaults };
                app.capture_preferences = CapturePreferences::default();
                app.prepare_capture();
                app.labels();
                let baseline = values(app);
                let mut changed = Settings {
                    generation_enabled: true,
                    quality: 2,
                    multiplier: 4,
                    xess_multiplier: 3,
                    adapter_key: 12,
                    backend: Backend::Memc,
                    memc_preset: MemcPreset::Standard,
                    vfg_performance: true,
                    hud: Hud::ALL,
                    flow_overlay: true,
                    fps_position: FpsPosition::BottomRight,
                    fps_size: FpsSize::Large,
                    neural_rendering: true,
                    nr_flow: false,
                    nr_scale: 100,
                    nr_presets: [NrPreset::A; 2],
                    display_sync: DisplaySync::Vrr,
                    reflex: ReflexMode::On,
                    performance: true,
                    white_balance: WhiteBalance::Smart,
                    balance_strength: 25,
                    ..app.config
                };
                changed.flow.enabled = true;
                changed.flow.provider = FlowProvider::Nvofa;
                changed.nr_tuning.intensity = 32;
                changed.video.upscaler = Upscaler::Nis;
                changed.video.nis_sharpness = 79;
                changed.video.fsr_attenuation = 3;
                changed.video.hdr = true;
                changed.video.contrast = 77;
                app.config = changed;
                app.labels();
                assert_ne!(values(app), baseline);
                app.restore_defaults().unwrap();
                for (actual, expected) in values(app).into_iter().zip(baseline) {
                    assert_eq!(actual, expected, "control {} for {features:?}", actual.0);
                }
            }
        });
    }

    #[test]
    fn defaults_use_memc_performance_when_neither_vendor_backend_is_available() {
        let mut features = Features { memc: true, ..Default::default() };
        for prefer_vfg in [false, true] {
            let defaults = features.defaults(0, prefer_vfg);
            assert_eq!((defaults.backend, defaults.memc_preset), (Backend::Memc, MemcPreset::Performance));
            assert!(!defaults.generation_enabled);
        }
        features.xess = true;
        assert_eq!(features.defaults(0, true).backend, Backend::Xess);
        features.vfg = true;
        assert_eq!(features.defaults(0, true).backend, Backend::Vfg);
    }

    #[test]
    fn pinned_gpu_wins_and_ambiguous_or_missing_identity_uses_auto() {
        let card = |luid, key, nvidia| Adapter {
            luid,
            key,
            vendor: if nvidia { 0x10de } else { 0x8086 },
            name: String::new(),
        };
        let mut list = vec![card(7, 51, false), card(8, 52, true)];
        let mut s = Settings::simulation();
        assert_eq!(choose(&list, s), 8);
        s.adapter_key = 51;
        assert_eq!(choose(&list, s), 7);
        list.reverse();
        list[1].luid = 20;
        assert_eq!(choose(&list, s), 20);
        list.push(card(9, 51, false));
        assert_eq!(choose(&list, s), 8);
        s.adapter_key = 99;
        assert_eq!(choose(&list, s), 8);
        assert_eq!(choose(&[], s), 0);
    }
}
