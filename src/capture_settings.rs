use crate::storage;
use crate::video::{PixelFormat, Rate, Transfer, VideoFormat};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CaptureMode {
    pub width: u32,
    pub height: u32,
    pub rate: Rate,
    pub pixel: PixelFormat,
}

impl From<VideoFormat> for CaptureMode {
    fn from(format: VideoFormat) -> Self {
        Self { width: format.width, height: format.height, rate: format.rate, pixel: format.pixel }
    }
}

// Only the explicitly selected fields constrain native mode negotiation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CaptureRequest {
    pub resolution: Option<(u32, u32)>,
    pub rate: Option<Rate>,
    pub pixel: Option<PixelFormat>,
}

impl From<VideoFormat> for CaptureRequest {
    fn from(format: VideoFormat) -> Self {
        Self { resolution: Some((format.width, format.height)), rate: Some(format.rate), pixel: Some(format.pixel) }
    }
}

impl CaptureRequest {
    pub fn accepts(self, mode: CaptureMode) -> bool {
        self.resolution.is_none_or(|size| size == (mode.width, mode.height))
            && self.rate.is_none_or(|rate| rate == mode.rate)
            && self.pixel.is_none_or(|pixel| pixel == mode.pixel)
    }

    pub(crate) fn from_ini(value: &str) -> Option<Self> {
        let [width, height, num, den, label] = value.split('/').collect::<Vec<_>>().try_into().ok()?;
        Some(Self {
            resolution: match (width, height) {
                ("auto", "auto") => None,
                _ => Some((width.parse().ok()?, height.parse().ok()?)),
            },
            rate: match (num, den) {
                ("auto", "auto") => None,
                _ => Some(Rate::ratio(num.parse().ok()?, den.parse().ok()?)?),
            },
            pixel: match label {
                "auto" => None,
                _ => Some(PixelFormat::ALL.into_iter().find(|pixel| pixel.label() == label)?),
            },
        })
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum AudioChoice {
    #[default]
    Auto,
    Off,
    Embedded,
    Endpoint(String),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CaptureSettings {
    pub mode: CaptureRequest,
    // Some cards offer 10-bit video with no HDMI transfer-function metadata.
    // Only an explicitly selected 10-bit mode may override the driver.
    pub transfer: Option<Transfer>,
    pub audio: AudioChoice,
}

#[derive(Default)]
pub(crate) struct CapturePreferences {
    pub selected: Option<String>,
    cards: BTreeMap<String, CaptureSettings>,
}

impl CapturePreferences {
    pub fn get(&self, id: &str) -> CaptureSettings {
        self.cards.get(id).cloned().unwrap_or_default()
    }

    pub fn set(&mut self, id: String, settings: CaptureSettings) {
        self.cards.insert(id, settings);
    }

    pub fn load() -> std::io::Result<Self> {
        Ok(Self::from_ini(&storage::load_or_create("capture.ini", String::new)?))
    }

    fn from_ini(text: &str) -> Self {
        let mut preferences = Self::default();
        let mut current = None;
        for line in text.lines() {
            if let Some(id) = line.strip_prefix("device=").filter(|id| !id.is_empty()) {
                preferences.selected = Some(id.to_owned());
            } else if let Some(id) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
                current = Some(preferences.cards.entry(id.to_string()).or_default());
            } else if let Some(settings) = current.as_deref_mut() {
                if let Some(mode) = line.strip_prefix("mode=") {
                    settings.mode = CaptureRequest::from_ini(mode).unwrap_or_default();
                } else if let Some(value) = line.strip_prefix("p010_transfer=") {
                    settings.transfer = match value {
                        "pq" => Some(Transfer::Pq),
                        "hlg" => Some(Transfer::Hlg),
                        "sdr" => Some(Transfer::Sdr),
                        _ => None,
                    };
                } else if let Some(value) = line.strip_prefix("audio=") {
                    settings.audio = match value {
                        "off" => AudioChoice::Off,
                        "embedded" => AudioChoice::Embedded,
                        value => value
                            .strip_prefix("endpoint:")
                            .map_or(AudioChoice::Auto, |id| AudioChoice::Endpoint(id.to_string())),
                    };
                }
            }
        }
        for config in preferences.cards.values_mut() {
            if !config.mode.pixel.is_some_and(PixelFormat::ten_bit) {
                config.transfer = None;
            }
        }
        preferences
    }

    fn ini(&self) -> String {
        use std::fmt::Write;
        let mut text = String::new();
        if let Some(id) = &self.selected {
            let _ = writeln!(text, "device={id}");
        }
        for (id, settings) in &self.cards {
            let _ = writeln!(text, "[{id}]");
            let mode = settings.mode;
            if mode != CaptureRequest::default() {
                let pair = |value: Option<(u32, u32)>| {
                    value.map_or_else(|| "auto/auto".to_owned(), |(a, b)| format!("{a}/{b}"))
                };
                let size = pair(mode.resolution);
                let rate = pair(mode.rate.map(|r| (r.num, r.den)));
                let _ = writeln!(text, "mode={size}/{rate}/{}", mode.pixel.map_or("auto", PixelFormat::label));
            }
            if let Some(transfer) = settings.transfer
                && settings.mode.pixel.is_some_and(PixelFormat::ten_bit)
            {
                let label = match transfer {
                    Transfer::Pq => "pq",
                    Transfer::Hlg => "hlg",
                    Transfer::Sdr => "sdr",
                };
                let _ = writeln!(text, "p010_transfer={label}");
            }
            match &settings.audio {
                AudioChoice::Auto => text.push_str("audio=auto\n"),
                AudioChoice::Off => text.push_str("audio=off\n"),
                AudioChoice::Embedded => text.push_str("audio=embedded\n"),
                AudioChoice::Endpoint(id) => {
                    let _ = writeln!(text, "audio=endpoint:{id}");
                }
            }
        }
        text
    }

    pub fn save(&self) -> std::io::Result<()> {
        storage::save("capture.ini", &self.ini())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_choices_round_trip_independently_and_match_only_pinned_fields() {
        let native = CaptureMode { width: 3840, height: 2160, rate: Rate::FPS_5994, pixel: PixelFormat::Nv12 };
        for mask in 0..8 {
            let mode = CaptureRequest {
                resolution: (mask & 1 != 0).then_some((3840, 2160)),
                rate: (mask & 2 != 0).then_some(native.rate),
                pixel: (mask & 4 != 0).then_some(native.pixel),
            };
            let mut db = CapturePreferences::default();
            db.set("HDMI".into(), CaptureSettings { mode, ..Default::default() });
            let restored = CapturePreferences::from_ini(&db.ini()).get("HDMI").mode;
            assert_eq!(restored, mode);
            assert!(restored.accepts(native));
            assert_eq!(restored.accepts(CaptureMode { width: 1920, ..native }), mode.resolution.is_none());
            assert_eq!(restored.accepts(CaptureMode { rate: Rate::FPS_60, ..native }), mode.rate.is_none());
            assert_eq!(restored.accepts(CaptureMode { pixel: PixelFormat::Yuy2, ..native }), mode.pixel.is_none());
        }
        let old = CapturePreferences::from_ini("[HDMI]\nmode=3840/2160/60000/1001/NV12\n");
        assert_eq!(old.get("HDMI").mode.pixel, Some(PixelFormat::Nv12));
        assert_eq!(old.get("HDMI").mode.rate, Some(Rate::FPS_5994));
    }

    #[test]
    fn ten_bit_override_is_per_card_and_never_leaks_into_eight_bit_modes() {
        for pixel in [PixelFormat::P010, PixelFormat::Y210] {
            for transfer in [None, Some(Transfer::Pq), Some(Transfer::Hlg), Some(Transfer::Sdr)] {
                let mode =
                    CaptureRequest { resolution: Some((3840, 2160)), rate: Some(Rate::FPS_60), pixel: Some(pixel) };
                let settings = CaptureSettings { mode, transfer, audio: AudioChoice::Auto };
                let mut db = CapturePreferences::default();
                db.set("HDMI".into(), settings.clone());
                let ini = db.ini();
                assert_eq!(CapturePreferences::from_ini(&ini).get("HDMI"), settings);
                assert_eq!(
                    CapturePreferences::from_ini(&ini.replace(pixel.label(), "NV12")).get("HDMI").transfer,
                    None
                );
            }
        }
    }

    #[test]
    fn preferences_restore_exact_rates_and_endpoint_ids_per_card() {
        let settings = CaptureSettings {
            mode: CaptureRequest {
                resolution: Some((3840, 2160)),
                rate: Some(Rate::FPS_5994),
                pixel: Some(PixelFormat::Yuy2),
            },
            transfer: None,
            audio: AudioChoice::Endpoint("{0.0.1.00000000}.{test}".into()),
        };
        let mut preferences = CapturePreferences { selected: Some("capture-link".into()), ..Default::default() };
        preferences.set("capture-link".into(), settings.clone());
        let restored = CapturePreferences::from_ini(&preferences.ini());
        assert_eq!(restored.selected.as_deref(), Some("capture-link"));
        assert_eq!(CapturePreferences::from_ini("").selected, None);
        assert_eq!(restored.get("capture-link"), settings);
        assert_eq!(restored.get("other-card"), CaptureSettings::default());
        assert_eq!(Rate::ratio(120_000, 2002), Some(Rate::FPS_5994));
        assert_ne!(Rate::ratio(60, 1), Some(Rate::FPS_5994));
    }
}
