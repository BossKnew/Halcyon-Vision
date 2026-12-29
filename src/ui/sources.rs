use super::*;
use crate::remote;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Source {
    Video,
    Card,
    PlayStation,
    Choose,
}

pub(super) const SOURCE: usize = 15;
pub(super) const PROMPT: usize = 41;
pub(super) const PICK_VIDEO: usize = 42;
pub(super) const PICK_CARD: usize = 43;
pub(super) const PICK_STREAM: usize = 44;
pub(super) const SOURCE_NOTE: usize = 45;
pub(super) const FILE_OPEN: usize = 46;
pub(super) const FILE_CLOSE: usize = 47;
pub(super) const FILE_TOGGLE: usize = 48;
pub(super) const SPEED: usize = 49;
pub(super) const CONSOLE: usize = 50;
pub(super) const HOST: usize = 51;
pub(super) const PAIR_ID: usize = 52;
pub(super) const PAIR_PIN: usize = 53;
pub(super) const PASSCODE: usize = 54;
pub(super) const PAIR: usize = 55;
pub(super) const IMPORT: usize = 56;
pub(super) const UNPAIR: usize = 57;
pub(super) const STREAM: usize = 58;
pub(super) const STREAM_SIZE: usize = 59;
pub(super) const STREAM_FPS: usize = 60;
pub(super) const BITRATE: usize = 61;
pub(super) const CODEC: usize = 62;
pub(super) const PAD: usize = 63;
pub(super) const STREAM_STOP: usize = 64;
pub(super) const AUDIO_TRACK: usize = 65;
pub(super) const VIDEO_STOP: usize = 66;

const SPEEDS: [(u32, &str); 7] =
    [(50, "×0.5"), (75, "×0.75"), (100, "×1.0"), (125, "×1.25"), (150, "×1.5"), (175, "×1.75"), (200, "×2.0")];
pub(super) const NORMAL_SPEED: usize = 2;
pub(super) const PICKS: [usize; 3] = [PICK_VIDEO, PICK_CARD, PICK_STREAM];
pub(super) const CHOICES: [Text; 3] = [Text::VideoSource, Text::CardSource, Text::PsStreaming];

fn edit(hwnd: HWND) -> String {
    let mut text = [0; 64];
    let count = unsafe { GetWindowTextW(hwnd, &mut text) };
    String::from_utf16_lossy(&text[..count as usize]).trim().to_string()
}

impl App {
    pub(super) fn audio_track_labels(&self, status: Option<&file_playback::Status>) {
        let c = &self.controls;
        let lang = self.config.language;
        label(c[CAPTION + AUDIO_TRACK], lang.text(Text::AudioTrack));
        if combo_open(c[AUDIO_TRACK]) {
            return;
        }
        if let Some(status) = status
            && let Some(selected) = status.tracks.selected
        {
            let names: Vec<_> = status.tracks.list.iter().map(|track| track.label.as_str()).collect();
            combo(c[AUDIO_TRACK], &names, selected);
            c.field(AUDIO_TRACK, names.len() > 1 && !matches!(status.phase, Phase::Failed(_)));
        } else {
            let empty = match status.map(|s| &s.phase) {
                Some(Phase::Opening) => Text::Checking,
                Some(Phase::Failed(_)) => Text::Unavailable,
                _ => Text::NoAudio,
            };
            combo(c[AUDIO_TRACK], &[lang.text(empty)], 0);
            c.field(AUDIO_TRACK, false);
        }
    }

    pub(super) fn source_labels(&self) {
        let c = &self.controls;
        let lang = self.config.language;
        let t = |key| lang.text(key);
        let tr = |id, key| label(c[id], t(key));
        let choose = |id, values: &[&str], index| {
            if !combo_open(c[id]) {
                combo(c[id], values, index);
            }
        };
        let title = match self.source {
            Source::Choose => Text::Input,
            Source::Video => Text::VideoFile,
            Source::PlayStation => Text::LocalPlay,
            Source::Card => Text::CaptureSettings,
        };
        if self.page == 0 {
            tr(HEADING, title);
            c.state(
                HEADING,
                false,
                match self.source {
                    Source::Video => 0xe8b2,
                    Source::PlayStation => surface::PLAYSTATION_ICON,
                    Source::Choose => surface::SOURCE_ICON,
                    Source::Card => 0xe714,
                },
            );
        }
        if self.launch.simulation.is_none() {
            let prompt = wide(t(Text::SignalSource));
            unsafe {
                SendMessageW(c[SOURCE], CB_SETCUEBANNER, None, Some(LPARAM(prompt.as_ptr() as isize)));
            }
            let index = if self.source == Source::Choose { usize::MAX } else { self.source as usize };
            choose(SOURCE, &CHOICES.map(t), index);
            c.state(
                SOURCE,
                false,
                if self.source == Source::PlayStation { surface::PLAYSTATION_ICON } else { surface::SOURCE_ICON },
            );
            tr(PROMPT, Text::ChooseInput);
            for (index, id) in PICKS.into_iter().enumerate() {
                tr(id, [Text::OpenVideo, Text::Card, Text::PsStreaming][index]);
                c.check(id, index == self.source as usize);
            }
        }
        tr(VIDEO_STOP, Text::CloseVideo);
        c.enable(VIDEO_STOP, self.file.is_some());
        choose(SPEED, &SPEEDS.map(|(_, label)| label), self.speed);
        if self.source == Source::PlayStation {
            tr(STREAM_STOP, Text::StreamStop);
            let cfg = &self.remote;
            let paired = cfg.keys.is_some();
            let busy = self.pairing.is_some();
            let live = self.stream.is_some();
            for (id, key) in [
                (CONSOLE, Text::Console),
                (HOST, Text::Address),
                (PAIR_ID, Text::AccountId),
                (PAIR_PIN, Text::PairingCode),
                (PASSCODE, Text::Passcode),
                (STREAM_SIZE, Text::Resolution),
                (STREAM_FPS, Text::StreamFps),
                (BITRATE, Text::Bitrate),
                (PAD, Text::Gamepad),
            ] {
                tr(CAPTION + id, key);
            }
            tr(CAPTION + CODEC, Text::StreamCodec);
            choose(CONSOLE, &["PS5", "PS4"], cfg.model);
            choose(STREAM_SIZE, &["1080p", "720p", "540p", "360p"], cfg.size);
            let rates = [60., 30.].map(|fps| format!("{} FPS", lang.fps(fps)));
            choose(STREAM_FPS, &rates.each_ref().map(String::as_str), cfg.fps);
            choose(
                BITRATE,
                &[t(Text::Auto), "5 Mbps", "10 Mbps", "15 Mbps", "20 Mbps", "30 Mbps", "50 Mbps"],
                cfg.bitrate,
            );
            choose(CODEC, &["H.264", "H.265"], cfg.codec);
            let pad = t(Text::Gamepad);
            choose(PAD, &[t(Text::Off), &format!("{pad} 1"), t(Text::Deadzone), &format!("{pad} 2")], cfg.pad);
            for id in [CONSOLE, HOST, PAIR_ID, PAIR_PIN, PASSCODE, STREAM_SIZE, STREAM_FPS, BITRATE, CODEC, PAD] {
                c.field(id, !busy && !live && !(id == CONSOLE && paired) && !(id == CODEC && cfg.model == 1));
            }
            tr(PAIR, if busy { Text::Cancel } else { Text::PairConsole });
            tr(IMPORT, Text::ImportConsole);
            tr(UNPAIR, Text::Forget);
            tr(STREAM, if live { Text::StreamStop } else { Text::StreamStart });
            c.enable(IMPORT, !busy);
            c.enable(UNPAIR, !live);
            c.enable(STREAM, paired && !busy);
            let note = if busy {
                Some(Text::Pairing)
            } else if live && self.last.source.is_none() {
                Some(Text::Connecting)
            } else {
                self.remote_note.or_else(|| (!paired).then_some(Text::PairHint))
            };
            label(c[SOURCE_NOTE], note.map_or("", t));
        } else if self.source == Source::Video {
            tr(FILE_OPEN, Text::OpenVideo);
            tr(FILE_CLOSE, Text::CloseVideo);
            if self.file.is_none() {
                tr(FILE_TOGGLE, Text::Play);
                c.enable(FILE_TOGGLE, false);
            }
            c.enable(FILE_CLOSE, self.file.is_some());
            self.audio_track_labels(self.file.as_ref().map(file_playback::Playback::status).as_ref());
        } else if self.source == Source::Choose {
            tr(SOURCE_NOTE, Text::ChooseInput);
        }
    }

    pub(super) fn clear_codes(&self) {
        for id in [PAIR_PIN, PAIR_ID, PASSCODE] {
            label(self.controls[id], "");
            unsafe {
                SendMessageW(self.controls[id], EM_EMPTYUNDOBUFFER, None, None);
            }
        }
    }

    fn switch_source(&mut self, source: Source) {
        if self.fullscreen.is_some() {
            self.toggle_fullscreen();
        }
        if source == Source::Video {
            // Keep the old input intact until a file has actually been selected.
            self.open_video();
            self.source_labels();
            return;
        }
        if self.source != source {
            if self.source == Source::PlayStation {
                self.remote_note = None;
            }
            self.stop();
            self.source = source;
            self.last = Snapshot::default();
            self.user_error = false;
            self.capture_panel = None;
        }
        self.page = 0;
        if source == Source::Card && self.capture_panel.is_none() {
            self.refresh_sources();
            if self.capture_panel.is_none() {
                self.prepare_capture();
            }
        }
        self.sync_dashboard();
        self.labels();
        self.layout();
        self.tick();
    }

    fn save_remote(&self) {
        if self.launch.simulation.is_none()
            && let Err(error) = self.remote.save()
        {
            self.save_error(error);
        }
    }

    fn console_host(&mut self) -> Option<String> {
        let host = edit(self.controls[HOST]);
        if remote::lan(&host) {
            Some(host)
        } else {
            self.remote_note = Some(Text::NeedLan);
            None
        }
    }

    fn pair_console(&mut self) {
        if self.pairing.take().is_some() {
            self.clear_codes();
            return;
        }
        let Some(host) = self.console_host() else { return };
        let Some(account) = remote::pairing_id(&edit(self.controls[PAIR_ID])) else {
            self.remote_note = Some(Text::InvalidPair);
            return;
        };
        let pin = edit(self.controls[PAIR_PIN]).replace(' ', "");
        self.remote.host = host;
        match remote::Pairing::start(&self.remote, account, &pin) {
            Ok(job) => {
                self.pairing = Some(job);
                self.clear_codes();
                self.update_timer();
            }
            Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => self.remote_note = Some(Text::InvalidPair),
            Err(_) => self.remote_note = Some(Text::StreamUnavailable),
        }
    }

    fn import_console(&mut self) {
        let lang = self.config.language;
        let path = match dialog::open_pairing(self.window, lang) {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(_) => {
                self.remote_note = Some(Text::ImportFailed);
                return;
            }
        };
        let hosts = remote::import(&path, self.remote.model).unwrap_or_default();
        if hosts.is_empty() {
            self.remote_note = Some(Text::ImportFailed);
            return;
        }
        let multiple = hosts.len() > 1;
        for (name, keys) in hosts {
            if multiple {
                let title = wide(lang.text(Text::ImportConsole));
                let message = wide(&format!("{}  ·  {name} ?", lang.text(Text::ImportConsole)));
                match unsafe {
                    MessageBoxW(Some(self.window), PCWSTR(message.as_ptr()), PCWSTR(title.as_ptr()), MB_YESNOCANCEL)
                } {
                    IDYES => (),
                    IDNO => continue,
                    _ => return,
                }
            }
            // Import the keys even if the user still needs to enter the LAN address.
            self.remote.host = self.console_host().unwrap_or_default();
            self.remote.keys = Some(keys);
            self.clear_codes();
            self.save_remote();
            return;
        }
    }

    fn toggle_stream(&mut self) {
        if self.stream.is_some() {
            self.stop();
            self.tick();
            return;
        }
        let Some(host) = self.console_host() else { return };
        self.remote.host = host;
        let pin = edit(self.controls[PASSCODE]);
        let requested = Instant::now();
        let trace = self.launch.trace.as_ref().map(|_| Arc::new(crate::latency_trace::LatencyTrace::new()));
        let feed = Arc::new(Feed::new(trace.clone()));
        let (tx, rx) = audio::pcm_channel();
        match remote::Stream::start(&self.remote, &pin, feed.clone(), tx) {
            Ok(stream) => {
                self.clear_codes();
                self.save_remote();
                self.stream = Some(stream);
                self.trace = trace;
                let sync = Arc::new(AvSync::default());
                self.start_worker(feed, requested, Some(sync.clone()));
                self.start_capture_audio(Some(audio::Source::Embedded(rx)), &sync);
                label(self.window, &format!("Halcyon-Vision · PS{}", 5 - self.remote.model));
            }
            Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => self.remote_note = Some(Text::PinRequired),
            Err(_) => self.remote_note = Some(Text::StreamUnavailable),
        }
    }

    pub(super) fn poll_remote(&mut self) {
        if let Some(job) = &mut self.pairing {
            match job.poll() {
                Ok(None) => return,
                Ok(Some(keys)) => {
                    self.remote.keys = Some(keys);
                    self.remote_note = None;
                    self.save_remote();
                }
                Err(_) => self.remote_note = Some(Text::PairFailed),
            }
            self.pairing = None;
            self.labels();
            self.layout();
        }
        if let Some(stream) = &mut self.stream
            && let Some(status) = stream.finished(self.last.source.is_some())
        {
            if self.fullscreen.is_some() {
                self.toggle_fullscreen();
            }
            self.stop();
            self.last = Snapshot::default();
            self.remote_note = match status {
                0 => None,
                5 => Some(Text::PinRequired),
                6 => Some(Text::StreamUnavailable),
                _ => Some(Text::StreamFailed),
            };
            self.labels();
            self.layout();
        }
    }

    pub(super) fn source_action(&mut self, id: usize) {
        let selected = if matches!(
            id,
            SOURCE | CONSOLE | STREAM_SIZE | STREAM_FPS | BITRATE | CODEC | PAD | SPEED | AUDIO_TRACK
        ) {
            selection(self.controls[id]).unwrap_or(usize::MAX)
        } else {
            usize::MAX
        };
        match id {
            SOURCE => {
                if let Some(&source) = [Source::Video, Source::Card, Source::PlayStation].get(selected)
                    && (source != self.source || self.page != 0)
                {
                    if source == self.source {
                        self.change(TAB, 0);
                    } else {
                        self.switch_source(source);
                    }
                }
                return;
            }
            PICK_VIDEO | FILE_OPEN => return self.switch_source(Source::Video),
            PICK_CARD => return self.switch_source(Source::Card),
            PICK_STREAM => return self.switch_source(Source::PlayStation),
            FILE_CLOSE | VIDEO_STOP if self.file.is_some() => {
                if self.fullscreen.is_some() {
                    self.toggle_fullscreen();
                }
                self.stop();
                self.tick();
                return;
            }
            AUDIO_TRACK => {
                if let Some(file) = &self.file {
                    let tracks = file.status().tracks;
                    if selected < tracks.list.len() && tracks.selected != Some(selected) {
                        file.select_audio(selected);
                    }
                }
                return;
            }
            SPEED => {
                if let (Some(file), Some(&(speed, _))) = (&self.file, SPEEDS.get(selected))
                    && self.speed != selected
                {
                    self.speed = selected;
                    file.set_speed(speed);
                }
                return;
            }
            _ if self.source != Source::PlayStation => return,
            _ => (),
        }
        self.remote_note = None;
        match id {
            PAIR => self.pair_console(),
            IMPORT => self.import_console(),
            UNPAIR => {
                let msg = wide(self.config.language.text(Text::ConfirmForget));
                if unsafe {
                    MessageBoxW(Some(self.window), PCWSTR(msg.as_ptr()), w!("Halcyon-Vision"), MB_YESNO | MB_DEFBUTTON2)
                } == IDYES
                {
                    self.remote.keys = None;
                    self.remote.host.clear();
                    label(self.controls[HOST], "");
                    self.clear_codes();
                    self.save_remote();
                }
            }
            STREAM => self.toggle_stream(),
            STREAM_STOP if self.stream.is_some() => self.toggle_stream(),
            _ => {
                let config = &mut self.remote;
                let field = match id {
                    CONSOLE if selected < 2 => &mut config.model,
                    STREAM_SIZE if selected < 4 => &mut config.size,
                    STREAM_FPS if selected < 2 => &mut config.fps,
                    BITRATE if selected < remote::BITRATES.len() => &mut config.bitrate,
                    CODEC if selected < 2 => &mut config.codec,
                    PAD if selected < 4 => &mut config.pad,
                    _ => return,
                };
                if *field == selected {
                    return;
                }
                *field = selected;
                if config.model == 1 {
                    config.codec = 0;
                }
                self.save_remote();
            }
        }
        self.labels();
        self.layout();
        self.update_timer();
    }
}
