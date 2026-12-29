use super::*;
use crate::{
    audio::Endpoint,
    capture::Capabilities,
    capture_settings::{CaptureMode, CaptureRequest},
    video::{PixelFormat, Rate},
};

type FormatChoice = (PixelFormat, Option<Transfer>);

struct Modes {
    native: Vec<CaptureMode>,
    resolutions: Vec<(u32, u32)>,
    rates: Vec<Rate>,
    formats: Vec<PixelFormat>,
}

impl Modes {
    fn new(native: Vec<CaptureMode>) -> Self {
        let mut resolutions: Vec<_> = native.iter().map(|mode| (mode.width, mode.height)).collect();
        resolutions.sort_by_key(|(width, height)| std::cmp::Reverse((width * height, *width, *height)));
        resolutions.dedup();
        Self { native, resolutions, rates: Vec::new(), formats: Vec::new() }
    }

    fn choices(&self) -> impl Iterator<Item = FormatChoice> + '_ {
        self.formats.iter().flat_map(|&format| {
            let overrides = [None, Some(Transfer::Pq), Some(Transfer::Hlg), Some(Transfer::Sdr)];
            let count = if format.ten_bit() { overrides.len() } else { 1 };
            overrides.into_iter().take(count).map(move |transfer| (format, transfer))
        })
    }

    fn choice(&self, index: usize) -> Option<FormatChoice> {
        // The first row always requests automatic pixel-format negotiation.
        self.choices().nth(index.checked_sub(1)?)
    }

    fn rates(&mut self, resolution: Option<(u32, u32)>) {
        self.rates = self
            .native
            .iter()
            .filter(|mode| resolution.is_none_or(|size| size == (mode.width, mode.height)))
            .map(|mode| mode.rate)
            .collect();
        self.rates.sort_by(|a, b| b.fps().total_cmp(&a.fps()));
        self.rates.dedup();
    }

    fn formats(&mut self, resolution: Option<(u32, u32)>, rate: Option<Rate>) {
        let request = CaptureRequest { resolution, rate, pixel: None };
        self.formats = self.native.iter().filter(|&&mode| request.accepts(mode)).map(|mode| mode.pixel).collect();
        self.formats.sort_by_key(|format| format.capture_priority());
        self.formats.dedup();
    }
}

pub(super) struct CapturePanel {
    language: Language,
    modes: Modes,
    rate_edited: bool,
    initial: CaptureSettings,
    audio: Vec<(AudioChoice, String)>,
}

impl CapturePanel {
    pub fn refresh(&mut self, window: HWND, caps: &Capabilities, saved: &CaptureSettings) {
        let mut pending = self.read(window);
        // The control can temporarily show Automatic while a saved rate is absent.
        if !self.rate_edited && pending.mode.rate.is_none() {
            pending.mode.rate = saved.mode.rate
        }
        self.initial = pending;
        self.modes = Modes::new(caps.modes.clone());
        self.init(window);
    }

    pub fn translate(&mut self, window: HWND, lang: Language) {
        self.initial = self.read(window);
        self.language = lang;
        for (choice, text) in &mut self.audio {
            let key = match choice {
                AudioChoice::Auto => Text::Auto,
                AudioChoice::Off => Text::Off,
                AudioChoice::Embedded => Text::EmbeddedAudio,
                AudioChoice::Endpoint(_) => continue,
            };
            *text = lang.text(key).into();
        }
        self.init(window);
    }

    pub fn init(&mut self, window: HWND) {
        let mut labels = vec![self.language.text(Text::Auto).to_string()];
        labels.extend(self.modes.resolutions.iter().map(|(w, h)| format!("{w} × {h}")));
        let mode = self.initial.mode;
        let resolution = mode
            .resolution
            .and_then(|size| self.modes.resolutions.iter().position(|&candidate| size == candidate))
            .map_or(0, |index| index + 1);
        fill(window, RESOLUTION, &labels, resolution);
        self.refresh_rates(window, mode.rate, mode.pixel.map(|p| (p, self.initial.transfer)));
        let audio_labels: Vec<_> = self.audio.iter().map(|(_, label)| label.as_str()).collect();
        let audio = self.audio.iter().position(|(choice, _)| *choice == self.initial.audio).unwrap_or(0);
        combo(control(window, AUDIO), &audio_labels, audio);
    }

    fn resolution(&self, window: HWND) -> Option<(u32, u32)> {
        self.modes.resolutions.get(index(window, RESOLUTION).checked_sub(1)?).copied()
    }

    fn rate(&self, window: HWND) -> Option<Rate> {
        self.modes.rates.get(index(window, RATE).checked_sub(1)?).copied()
    }

    fn refresh_rates(&mut self, window: HWND, previous: Option<Rate>, format: Option<FormatChoice>) {
        self.modes.rates(self.resolution(window));
        let mut labels: Vec<_> = self
            .modes
            .rates
            .iter()
            .map(|rate| {
                if rate.den == 1 {
                    format!("{} Hz", rate.num)
                } else {
                    format!("{} Hz", self.language.decimal(rate.fps()))
                }
            })
            .collect();
        for (index, rate) in self.modes.rates.iter().enumerate() {
            if self
                .modes
                .rates
                .iter()
                .any(|other| other != rate && self.language.decimal(other.fps()) == self.language.decimal(rate.fps()))
            {
                labels[index] = format!("{} ({}/{})", labels[index], rate.num, rate.den);
            }
        }
        let selected = self.modes.rates.iter().position(|&rate| Some(rate) == previous).map_or(0, |i| i + 1);
        labels.insert(0, self.language.text(Text::Auto).into());
        fill(window, RATE, &labels, selected);
        unsafe {
            let _ = EnableWindow(control(window, RATE), !self.modes.rates.is_empty());
        }
        self.refresh_formats(window, format);
    }

    fn refresh_formats(&mut self, window: HWND, previous: Option<FormatChoice>) {
        self.modes.formats(self.resolution(window), self.rate(window));
        let mut labels = vec![self.language.text(Text::Auto).to_owned()];
        labels.extend(self.modes.choices().map(|(format, transfer)| match transfer {
            Some(Transfer::Pq) => format!("{} · HDR10 (PQ)", format.label()),
            Some(Transfer::Hlg) => format!("{} · HLG", format.label()),
            Some(Transfer::Sdr) => format!("{} · SDR", format.label()),
            None if format.ten_bit() => format!("{} · {}", format.label(), self.language.text(Text::Auto)),
            None => format.label().into(),
        }));
        let enabled = !self.modes.formats.is_empty();
        let selected = self.modes.choices().position(|format| Some(format) == previous).map_or(0, |i| i + 1);
        let field = control(window, FORMAT);
        fill(window, FORMAT, &labels, selected);
        unsafe {
            let _ = EnableWindow(field, enabled);
        }
    }

    pub fn update(&mut self, window: HWND, id: usize) {
        let format = self.modes.choice(index(window, FORMAT));
        if id == RESOLUTION {
            self.refresh_rates(window, self.rate(window), format);
        } else if id == RATE {
            self.rate_edited = true;
            self.refresh_formats(window, format);
        }
    }

    // An unavailable pinned rate displays Automatic. Applying an unrelated
    // audio change must not erase the preference while the console is at 60 Hz.
    pub fn committed(&self, window: HWND, saved: &CaptureSettings) -> CaptureSettings {
        let mut next = self.read(window);
        if !self.rate_edited
            && next.mode.resolution == saved.mode.resolution
            && next.mode.pixel == saved.mode.pixel
            && next.mode.rate.is_none()
            && saved.mode.rate.is_some_and(|rate| !self.modes.rates.contains(&rate))
        {
            next.mode.rate = saved.mode.rate;
        }
        next
    }

    pub fn read(&self, window: HWND) -> CaptureSettings {
        let choice = self.modes.choice(index(window, FORMAT));
        let mode = CaptureRequest {
            resolution: self.resolution(window),
            rate: self.rate(window),
            pixel: choice.map(|(pixel, _)| pixel),
        };
        CaptureSettings {
            mode,
            transfer: choice.and_then(|(_, transfer)| transfer),
            audio: self.audio[index(window, AUDIO)].0.clone(),
        }
    }
}

fn control(window: HWND, id: usize) -> HWND {
    unsafe { GetDlgItem(Some(window), id as i32).unwrap() }
}

fn index(window: HWND, id: usize) -> usize {
    selection(control(window, id)).unwrap_or(0)
}

fn fill(window: HWND, id: usize, labels: &[String], selected: usize) {
    combo(control(window, id), &labels.iter().map(String::as_str).collect::<Vec<_>>(), selected);
}

pub(super) fn choices(
    language: Language,
    capabilities: Capabilities,
    endpoints: Vec<Endpoint>,
    initial: CaptureSettings,
) -> CapturePanel {
    let mut audio = vec![
        (AudioChoice::Auto, language.text(Text::Auto).into()),
        (AudioChoice::Off, language.text(Text::Off).into()),
    ];
    if capabilities.embedded_audio {
        audio.push((AudioChoice::Embedded, language.text(Text::EmbeddedAudio).into()));
    }
    audio.extend(endpoints.into_iter().map(|endpoint| (AudioChoice::Endpoint(endpoint.id), endpoint.name)));
    if !audio.iter().any(|(choice, _)| *choice == initial.audio) {
        audio.push((initial.audio.clone(), language.text(Text::AudioUnavailable).into()));
    }
    CapturePanel { rate_edited: false, language, modes: Modes::new(capabilities.modes), initial, audio }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_bit_choices_only_exist_for_a_matching_native_tuple() {
        let p010 = CaptureMode { width: 3840, height: 2160, rate: Rate::FPS_5994, pixel: PixelFormat::P010 };
        let nv12 = CaptureMode { pixel: PixelFormat::Nv12, ..p010 };
        let mut modes = Modes::new(vec![
            p010,
            nv12,
            p010,
            CaptureMode { pixel: PixelFormat::Y210, ..p010 },
            CaptureMode { rate: Rate::FPS_60, ..nv12 },
        ]);
        modes.formats(Some((3840, 2160)), Some(Rate::FPS_5994));
        assert_eq!(
            modes.choices().collect::<Vec<_>>(),
            [
                (PixelFormat::Nv12, None),
                (PixelFormat::P010, None),
                (PixelFormat::P010, Some(Transfer::Pq)),
                (PixelFormat::P010, Some(Transfer::Hlg)),
                (PixelFormat::P010, Some(Transfer::Sdr)),
                (PixelFormat::Y210, None),
                (PixelFormat::Y210, Some(Transfer::Pq)),
                (PixelFormat::Y210, Some(Transfer::Hlg)),
                (PixelFormat::Y210, Some(Transfer::Sdr)),
            ]
        );
        modes.formats(Some((3840, 2160)), Some(Rate::FPS_60));
        assert_eq!(modes.choices().collect::<Vec<_>>(), [(PixelFormat::Nv12, None)]);
    }

    #[test]
    fn mode_choices_keep_native_resolution_rate_and_pixel_tuples() {
        let uhd = CaptureMode { width: 3840, height: 2160, rate: Rate::FPS_5994, pixel: PixelFormat::Nv12 };
        let hd = CaptureMode { width: 1920, height: 1080, rate: Rate::FPS_60, pixel: PixelFormat::Yuy2 };
        let mut modes = Modes::new(vec![uhd, uhd, hd]);
        assert_eq!(modes.resolutions, [(3840, 2160), (1920, 1080)]);
        modes.rates(None);
        assert_eq!(modes.rates, [Rate::FPS_60, Rate::FPS_5994]);
        modes.formats(None, None);
        assert_eq!(modes.formats, [PixelFormat::Nv12, PixelFormat::Yuy2]);
        assert_eq!(modes.choice(0), None);
        assert_eq!(modes.choice(1), Some((PixelFormat::Nv12, None)));
        modes.formats(None, Some(Rate::FPS_60));
        assert_eq!(modes.formats, [PixelFormat::Yuy2]);
        modes.formats(Some((3840, 2160)), None);
        assert_eq!(modes.formats, [PixelFormat::Nv12]);
        modes.rates(Some((3840, 2160)));
        assert_eq!(modes.rates, [Rate::FPS_5994]);
        modes.formats(Some((3840, 2160)), Some(Rate::FPS_60));
        assert!(modes.formats.is_empty());
        modes.formats(Some((3840, 2160)), Some(Rate::FPS_5994));
        assert_eq!(modes.formats, [PixelFormat::Nv12]);
    }
}
