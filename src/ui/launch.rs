//! Desktop and simulation launch options. Paths stay as OS strings so that
//! filenames do not have to round-trip through a text conversion.
use super::*;
use std::{
    ffi::{OsStr, OsString},
    ops::RangeInclusive,
    str::FromStr,
};

struct Argument<'a> {
    name: &'a OsStr,
    remaining: &'a mut dyn Iterator<Item = OsString>,
}

impl Argument<'_> {
    fn invalid(&self) -> String {
        format!("Invalid or missing value for {}.", self.name.to_string_lossy())
    }

    fn path(&mut self) -> Result<PathBuf, String> {
        self.remaining.next().map(PathBuf::from).ok_or_else(|| self.invalid())
    }

    fn parse<T>(&mut self, parse: impl FnOnce(&str) -> Option<T>) -> Result<T, String> {
        self.remaining.next().and_then(|value| parse(value.to_str()?)).ok_or_else(|| self.invalid())
    }

    fn number<T: FromStr + PartialOrd>(&mut self, range: RangeInclusive<T>) -> Result<T, String> {
        self.parse(|text| text.parse().ok().filter(|n| range.contains(n)))
    }

    fn choice<T, const N: usize>(&mut self, choices: [(&str, T); N]) -> Result<T, String> {
        self.parse(|text| choices.into_iter().find(|(name, _)| *name == text).map(|(_, value)| value))
    }
}

fn adapter_key(name: &str) -> Result<u64, String> {
    let adapters = crate::gpu::adapters();
    let mut matches = adapters.iter().filter(|a| a.name.to_lowercase().contains(name));
    let gpu = matches.next().ok_or_else(|| format!("No matching GPU: {name}"))?;
    if matches.next().is_some() || adapters.iter().filter(|a| a.key == gpu.key).count() != 1 {
        return Err(format!("Ambiguous GPU: {name}"));
    }
    Ok(gpu.key)
}

fn select_backend(settings: &mut Settings, name: &str) -> Option<()> {
    settings.flow.enabled = false;
    settings.generation_enabled = name != "preview";
    settings.backend = match name {
        "preview" | "vfg" => Backend::Vfg,
        "xess" => Backend::Xess,
        "memc" => Backend::Memc,
        provider => {
            // A flow provider is shorthand for XeSS with motion enabled.
            settings.flow.provider = FlowProvider::from_name(provider)?;
            settings.flow.enabled = true;
            Backend::Xess
        }
    };
    Some(())
}

impl Launch {
    pub(super) fn read() -> Result<Self, String> {
        let mut args = std::env::args_os().skip(1);
        let mode = args.next();
        if mode.as_deref().is_none_or(|mode| mode != "--simulate") {
            let file = mode.map(PathBuf::from);
            if file.as_ref().is_some_and(|path| !path.is_file()) || args.next().is_some() {
                return Err("Pass a local video file or use --simulate to play a synthetic input.".into());
            }
            let trace = std::env::var_os("HALCYON_LATENCY_TRACE").map(PathBuf::from);
            let report = std::env::var_os("HALCYON_LATENCY_REPORT").map(PathBuf::from);
            if trace.is_some() && trace == report {
                return Err("Use separate trace and report paths.".into());
            }
            return Ok(Self { file, trace, report, ..Self::default() });
        }
        Self::simulation_options(args)
    }

    fn simulation_options(mut args: impl Iterator<Item = OsString>) -> Result<Self, String> {
        let mut simulation = Simulation::default();
        let mut settings = Settings::simulation();
        // Apply provider-specific values after the full command line has been
        // read so that --backend and --flow-provider can occur in either order.
        let mut flow_preset = None;
        let mut multiplier = None;
        let mut memc_preset = None;
        let mut report = None;
        let mut trace = None;
        let mut display_hz = None;
        let mut fullscreen = false;
        let mut foreground = false;
        let mut fullscreen_range = None;

        while let Some(option) = args.next() {
            let mut arg = Argument { name: &option, remaining: &mut args };
            let Some(key) = option.to_str() else { return Err(arg.invalid()) };
            match key {
                "--seconds" => simulation.seconds = arg.number(1..=60)?,
                "--1440p" => (simulation.width, simulation.height) = (2560, 1440),
                "--1080p" => (simulation.width, simulation.height) = (1920, 1080),
                "--540p" => (simulation.width, simulation.height) = (960, 540),
                "--5994" => simulation.rate = Rate::FPS_5994,
                "--120hz" => simulation.rate = Rate::FPS_120,
                "--11988" => simulation.rate = Rate::FPS_11988,
                "--console-jitter" => simulation.console_jitter = true,
                "--console-burst" => simulation.console_burst = true,
                "--30fps" => simulation.rate = Rate { num: 30, den: 1 },
                "--yuy2" => simulation.pixel = PixelFormat::Yuy2,
                "--input-transfer" => {
                    if !simulation.pixel.ten_bit() {
                        simulation.pixel = PixelFormat::P010;
                    }
                    (simulation.transfer, simulation.cycle_hdr) = arg.choice([
                        ("pq", (Transfer::Pq, false)),
                        ("hlg", (Transfer::Hlg, false)),
                        ("sdr", (Transfer::Sdr, false)),
                        ("cycle", (Transfer::Sdr, true)),
                    ])?;
                }
                "--format" => {
                    simulation.pixel =
                        arg.parse(|text| PixelFormat::ALL.into_iter().find(|p| p.label().eq_ignore_ascii_case(text)))?;
                }
                "--audio" => simulation.audio = Some(SimulationAudio::Silence),
                "--audio-tone" => simulation.audio = Some(SimulationAudio::Tone),
                "--jitter" => simulation.jitter = true,
                "--counter" => simulation.counter = true,
                "--pan" => simulation.pan = true,
                "--still-range" => {
                    simulation.still_range = Some(arg.parse(|value| {
                        let (first, end) = value.split_once("..")?;
                        let (first, end) = (first.parse().ok()?, end.parse().ok()?);
                        (first < end).then_some((first, end))
                    })?);
                }
                "--content" => simulation.content_fps = Some(arg.number(15..=60)?),

                "--gpu" => {
                    let name = arg.parse(|s| (!s.is_empty()).then(|| s.to_lowercase()))?;
                    settings.adapter_key = adapter_key(&name)?;
                }
                "--backend" => arg.parse(|name| select_backend(&mut settings, name))?,
                "--memc-preset" => {
                    memc_preset = Some(arg.parse(|name| MemcPreset::ALL.into_iter().find(|p| p.name() == name))?);
                }
                "--quality" => settings.quality = arg.choice([("low", 0), ("medium", 1), ("high", 2)])?,
                "--vfg-performance" => settings.vfg_performance = true,
                "--multiplier" => multiplier = Some(arg.number(2..=4)?),
                "--flow-preset" => flow_preset = Some(arg.parse(FlowPreset::from_name)?),
                "--flow-provider" => settings.flow.provider = arg.parse(FlowProvider::from_name)?,
                "--flow-scale" => settings.flow.scale = arg.parse(FlowScale::parse)?,
                "--show-flow" => settings.flow_overlay = true,

                "--vsr" => {
                    settings.video.quality = arg.number(1..=4)?;
                    settings.video.upscaler = Upscaler::Vsr;
                }
                "--vsr-model" => settings.video.vsr_model = arg.parse(VsrModel::parse)?,
                "--upscaler" | "--spatial-fallback" => settings.video.upscaler = arg.parse(Upscaler::from_name)?,
                "--white-balance" => settings.white_balance = arg.parse(WhiteBalance::parse)?,
                "--ngu-mode" => settings.video.ngu_mode = arg.choice([("standard", 0), ("sharp", 1)])?,
                "--ngu-quality" => settings.video.ngu_quality = arg.number(1..=4)?,
                "--ngu-precision" => {
                    settings.video.ngu_precision = arg.choice([("auto", 0), ("fp16", 1), ("fp32", 2)])?
                }
                "--hdr" => settings.video.hdr = true,

                "--dlss-nr" => settings.neural_rendering = true,
                "--nr-edition" => settings.nr_edition = arg.parse(NrEdition::parse)?,
                // Both editions need the temporary preset in case the adapter falls back.
                "--nr-preset" => settings.nr_presets = [arg.parse(NrPreset::parse)?; 2],
                "--nr-style" => settings.nr_tuning.style = arg.parse(NrStyle::parse)?,
                "--nr-intensity" | "--nr-local-tone" | "--nr-local-structure" | "--nr-skin-structure" => {
                    let (min, max) = NrTuning::STRENGTH;
                    let strength = arg.number(min..=max)?;
                    match key {
                        "--nr-intensity" => settings.nr_tuning.intensity = strength,
                        "--nr-local-tone" => settings.nr_tuning.local_tone = strength,
                        "--nr-local-structure" => settings.nr_tuning.local_structure = strength,
                        _ => settings.nr_tuning.skin_structure = strength,
                    }
                }
                "--nr-auto-skin-mask" => {
                    settings.nr_tuning.auto_skin_mask = arg.choice([("on", true), ("off", false)])?
                }
                "--nr-motion" => settings.nr_flow = arg.choice([("zero", false), ("flow", true)])?,
                "--nr-scale" => {
                    settings.nr_scale = arg.parse(|s| s.parse().ok().filter(|v| matches!(v, 50 | 75 | 100)))?
                }

                // Older smoke scripts may still pass a profile selector.
                "--balanced" | "--competitive" | "--smooth" | "--repair" => {}
                "--auto-sync" | "--vsync" => settings.display_sync = DisplaySync::Vsync,
                "--vrr" => settings.display_sync = DisplaySync::Vrr,
                "--reflex" => settings.reflex = ReflexMode::On,
                "--reflex-off" => settings.reflex = ReflexMode::Off,
                "--reflex-boost" => settings.reflex = ReflexMode::Boost,
                "--reflex-bypass" => settings.reflex = ReflexMode::Bypass,
                "--performance" => settings.performance = true,
                "--fullscreen" => fullscreen = true,
                "--foreground" => foreground = true,
                "--fullscreen-range" => {
                    fullscreen_range = Some(arg.parse(|value| {
                        let (a, b) = value.split_once("..")?;
                        let (a, b) = (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?);
                        (a > 0 && a < b).then_some((a, b))
                    })?)
                }
                "--hud-all" => settings.hud = Hud::ALL,
                "--hud-dynamic" => settings.hud.dynamic = true,
                "--hud-anti-flicker" => settings.hud.anti_flicker = true,
                "--hud-lock" => settings.hud.lock = true,
                "--hud-crosshair" => settings.hud.crosshair = true,
                "--hud-subtitles" => settings.hud.subtitles = true,
                "--no-dedup" => settings.dedup = DedupMode::Off,
                "--dedup" => settings.dedup = arg.parse(DedupMode::parse)?,
                "--report" => report = Some(arg.path()?),
                "--trace" => trace = Some(arg.path()?),
                "--display-hz" => display_hz = Some(arg.number(24.0..=360.0)?),
                "--locale" => settings.language = arg.parse(Language::from_locale)?,
                _ => return Err(arg.invalid()),
            }
        }

        if fullscreen_range.is_some_and(|(_, end)| fullscreen || end >= simulation.seconds) {
            return Err("Use --fullscreen-range start..end within the simulation instead of --fullscreen.".into());
        }
        if (simulation.console_jitter || simulation.console_burst)
            && (simulation.jitter
                || simulation.content_fps.is_some()
                || simulation.rate.num == 30
                || (simulation.console_jitter && simulation.console_burst))
        {
            return Err("Choose one console pattern with 60 or 120 Hz input and omit --content and --jitter.".into());
        }
        if simulation.rate.num == 30 {
            let fps = simulation.content_fps.get_or_insert(30);
            if *fps > 30 {
                return Err("Content rate cannot exceed input rate.".into());
            }
        }
        if let Some(preset) = memc_preset {
            if settings.backend != Backend::Memc {
                return Err("--memc-preset requires --backend memc.".into());
            }
            settings.memc_preset = preset;
        }
        if simulation.pan && (simulation.pixel != PixelFormat::Nv12 || simulation.counter) {
            return Err("--pan requires NV12 without --counter.".into());
        }
        if simulation.counter
            && ((simulation.width, simulation.height) != (3840, 2160)
                || simulation.pixel != PixelFormat::Nv12
                || simulation.jitter
                || simulation.console_jitter
                || simulation.console_burst
                || simulation.rate.fps() > 61.
                || simulation.content_fps.is_some()
                || simulation.still_range.is_some())
        {
            return Err("--counter requires the default 4K NV12 two-tick cadence.".into());
        }
        if !simulation.pixel.ten_bit() && (simulation.transfer != Transfer::Sdr || simulation.cycle_hdr) {
            return Err("Simulated HDR capture requires P010 or Y210.".into());
        }
        if let Some(factor) = multiplier {
            match settings.backend {
                Backend::Xess => settings.xess_multiplier = factor,
                Backend::Vfg => settings.multiplier = factor,
                Backend::Memc if factor != 2 => return Err("Halcyon MEMC supports 2× only.".into()),
                Backend::Memc => {}
            }
        }
        if let Some(preset) = flow_preset {
            settings.flow.set_preset(preset);
        }
        if trace.is_some() && trace == report {
            return Err("Use separate paths for --trace and --report.".into());
        }
        Ok(Self {
            #[cfg(test)]
            mock_device: false,
            simulation: Some(simulation),
            file: None,
            report,
            trace,
            display_hz,
            settings: Some(settings),
            fullscreen,
            foreground,
            fullscreen_range,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &[&str]) -> Result<Launch, String> {
        Launch::simulation_options(args.iter().map(OsString::from))
    }

    #[test]
    fn old_display_sync_argument_selects_vertical_sync() {
        for option in ["--vsync", "--auto-sync"] {
            assert_eq!(options(&[option]).unwrap().settings.unwrap().display_sync, DisplaySync::Vsync);
        }
        assert_eq!(options(&["--vrr"]).unwrap().settings.unwrap().display_sync, DisplaySync::Vrr);
    }

    #[test]
    fn foreground_simulation_is_explicit_and_independent_of_fullscreen() {
        assert!(!options(&["--fullscreen"]).unwrap().foreground);
        let launch = options(&["--foreground", "--fullscreen"]).unwrap();
        assert!(launch.foreground && launch.fullscreen);
        let range = options(&["--seconds", "30", "--fullscreen-range", "5..25"]).unwrap();
        assert_eq!(range.fullscreen_range, Some((5, 25)));
        for bad in ["0..5", "5..5", "3..31"] {
            assert!(options(&["--seconds", "30", "--fullscreen-range", bad]).is_err());
        }
        assert!(options(&["--seconds", "30", "--fullscreen", "--fullscreen-range", "5..25"]).is_err());
    }

    #[test]
    fn backend_options_follow_the_final_provider() {
        let config =
            options(&["--multiplier", "4", "--flow-preset", "low", "--backend", "dis"]).unwrap().settings.unwrap();
        assert_eq!(config.active_backend(), Some(Backend::Xess));
        assert_eq!(config.xess_multiplier, 4);
        assert!(config.flow.enabled);
        assert_eq!(config.flow.provider, FlowProvider::Dis);
        assert_eq!(config.flow.preset(), FlowPreset::Low);
        let memc = options(&["--memc-preset", "performance", "--backend", "memc"]).unwrap().settings.unwrap();
        assert_eq!(memc.memc_preset, MemcPreset::Performance);
        let preview = options(&["--backend", "dis", "--backend", "preview"]).unwrap().settings.unwrap();
        assert_eq!(preview.active_backend(), None);
        assert!(!preview.flow.enabled);
    }

    #[test]
    fn console_cadence_selects_native_transport_and_sampler_independently() {
        for (flag, rate) in [("--120hz", Rate::FPS_120), ("--11988", Rate::FPS_11988)] {
            let launch = options(&[flag, "--console-jitter", "--dedup", "120to40"]).unwrap();
            let sim = launch.simulation.unwrap();
            assert_eq!(sim.rate, rate);
            assert!(sim.console_jitter);
            assert_eq!(launch.settings.unwrap().dedup, DedupMode::ThirdRate);
        }
        for flag in ["--jitter", "--counter", "--30fps"] {
            assert!(options(&[flag, "--console-jitter"]).is_err());
            assert!(options(&[flag, "--console-burst"]).is_err());
        }
        assert!(options(&["--console-burst", "--console-jitter"]).is_err());
        assert!(options(&["--console-burst", "--content", "30"]).is_err());
        assert!(options(&["--console-burst"]).unwrap().simulation.unwrap().console_burst);
    }

    #[test]
    fn simulated_y210_and_hud_options() {
        let result = options(&[
            "--format",
            "Y210",
            "--input-transfer",
            "pq",
            "--hud-lock",
            "--hud-crosshair",
            "--hud-subtitles",
        ])
        .unwrap();
        let simulation = result.simulation.unwrap();
        assert_eq!((simulation.pixel, simulation.transfer), (PixelFormat::Y210, Transfer::Pq));
        assert_eq!(result.settings.unwrap().hud.flags(), 7);
        assert_eq!(options(&["--hud-dynamic", "--hud-anti-flicker"]).unwrap().settings.unwrap().hud.flags(), 24);
        assert_eq!(options(&["--hud-all"]).unwrap().settings.unwrap().hud, Hud::ALL);
    }

    #[test]
    fn missing_invalid_and_conflicting_arguments_keep_their_errors() {
        for args in [
            &["--seconds"][..],
            &["--seconds", "61"],
            &["--display-hz", "NaN"],
            &["--nr-scale", "51"],
            &["--still-range", "2..2"],
            &["--trace"],
            &["--unknown"],
        ] {
            assert_eq!(options(args).err().unwrap(), format!("Invalid or missing value for {}.", args[0]));
        }
        for (args, error) in [
            (&["--pan", "--counter"][..], "--pan requires NV12 without --counter."),
            (&["--pan", "--yuy2"][..], "--pan requires NV12 without --counter."),
            (&["--30fps", "--content", "31"][..], "Content rate cannot exceed input rate."),
            (&["--backend", "memc", "--multiplier", "3"], "Halcyon MEMC supports 2× only."),
            (&["--trace", "x", "--report", "x"], "Use separate paths for --trace and --report."),
            (&["--input-transfer", "pq", "--format", "NV12"], "Simulated HDR capture requires P010 or Y210."),
        ] {
            assert_eq!(options(args).err().unwrap(), error);
        }
    }

    #[test]
    fn legacy_flags_and_last_value_overrides_still_work() {
        let launch = options(&[
            "--smooth",
            "--competitive",
            "--repair",
            "--balanced",
            "--spatial-fallback",
            "nis",
            "--input-transfer",
            "cycle",
            "--input-transfer",
            "sdr",
            "--format",
            "nV12",
            "--30fps",
            "--1440p",
            "--pan",
            "--seconds",
            "1",
            "--seconds",
            "60",
            "--display-hz",
            "24",
            "--still-range",
            "7..9",
        ])
        .unwrap();
        let input = launch.simulation.unwrap();
        assert_eq!(input.seconds, 60);
        assert_eq!((input.width, input.height), (2560, 1440));
        assert!(input.pan);
        assert_eq!(input.content_fps, Some(30));
        assert_eq!(input.still_range, Some((7, 9)));
        assert_eq!(input.pixel, PixelFormat::Nv12);
        assert!(!input.cycle_hdr);
        assert_eq!(launch.display_hz, Some(24.0));
        assert_eq!(launch.settings.unwrap().video.upscaler, Upscaler::Nis);
    }
}
