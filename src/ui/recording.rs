use super::*;
use crate::{
    recording::codec::{Audio, Codec, Container, Encoder, EncoderProbe},
    recording::{self as rec, Config, Job},
    video::Rate,
};
use std::{
    fs,
    sync::atomic::Ordering::Relaxed,
    thread::{self, JoinHandle},
};

pub(super) struct Recording {
    config: Config,
    pub(super) encoders: hardware::EncoderCheck,
    job: Option<Job>,
    running_encoder: Option<Encoder>,
    repair: Option<JoinHandle<Result<usize, String>>>,
    split: bool,
    low: bool,
    check_at: Instant,
    unfinished: bool,
    toast: Option<(Text, Instant)>,
    locked: Vec<usize>,
}
impl Recording {
    pub fn new(config: Config) -> Self {
        let mut r = Self {
            config,
            encoders: Default::default(),
            job: None,
            running_encoder: None,
            repair: None,
            split: false,
            low: false,
            check_at: Instant::now(),
            unfinished: false,
            toast: None,
            locked: vec![],
        };
        r.refresh();
        r
    }
    pub fn active(&self) -> bool {
        self.job.is_some()
    }
    pub fn timer(&self) -> bool {
        self.active() || self.repair.is_some() || self.low || self.toast.is_some() || self.encoders.checking()
    }
    fn available_encoders(&self) -> impl Iterator<Item = Encoder> {
        let mask = self.encoders.mask().unwrap_or(0);
        Encoder::ALL.into_iter().filter(move |e| mask & e.bit() != 0)
    }
    pub(super) fn refresh(&mut self) {
        let dir = &self.config.dir;
        self.unfinished = !rec::pending(dir).is_empty();
        self.split = rec::fat32(dir);
        self.low = dir
            .ancestors()
            .find(|p| p.is_dir())
            .and_then(|p| rec::free(p).ok())
            .map_or(self.low, |n| n < rec::MIN_FREE);
        self.check_at = Instant::now() + Duration::from_secs(1)
    }
    fn show(&mut self, message: Text) {
        self.toast = Some((message, Instant::now() + Duration::from_secs(5)))
    }
}

fn automatic_label(lang: Language, encoder: Encoder) -> String {
    let auto = lang.text(Text::Auto);
    let label = Encoder::LABELS[encoder as usize];
    match lang {
        Language::Hans | Language::Hant | Language::Ja => format!("{auto}（{label}）"),
        _ => format!("{auto} ({label})"),
    }
}

fn item(dialog: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(Some(dialog), id).unwrap_or_default() }
}
fn allow(w: HWND, value: bool) {
    if enabled(w) != value {
        unsafe {
            let _ = EnableWindow(w, value);
        }
    }
}

impl App {
    fn recording_target(&self, format: crate::video::VideoFormat) -> ([u32; 2], Rate) {
        let screen = monitor_rect(self.window)
            .map_or([format.width, format.height], |r| [(r.right - r.left) as u32, (r.bottom - r.top) as u32]);
        self.record.config.output(format, self.worker_settings(), screen, self.last.target_fps)
    }
    fn recording_probe(&self) -> EncoderProbe {
        let config = &self.record.config;
        // With no live picture Original has no dimensions yet. Use a reference
        // signal until the real target is known. Job::start also rechecks it.
        let (size, rate) = match self.last.source {
            Some(f) if self.worker.is_some() && self.recording_available() => self.recording_target(f),
            _ => (crate::recording::short_size([1920, 1080], config.short), config.fps.unwrap_or(Rate::FPS_60)),
        };
        config.probe(size, rate, EncoderProbe::devices(&self.adapters))
    }
    fn recording_encoder_unavailable(&self) -> bool {
        self.record.encoders.mask() == Some(0) && self.record.encoders.matches(self.recording_probe())
    }
    pub(super) fn check_record_encoders(&mut self) -> bool {
        if self.record.active() && self.record.running_encoder.is_none() {
            return false;
        }
        #[cfg(test)]
        if self.launch.mock_device {
            return false;
        }
        let request = self.recording_probe();
        let changed = self.record.encoders.refresh(request, &self.adapters);
        if !self.record.active()
            && self.record.config.encoder.is_some_and(|e| {
                !request.candidate(e) || self.record.encoders.mask().is_some_and(|mask| mask & e.bit() == 0)
            })
        {
            self.record.config.encoder = None;
        }
        changed
    }
    pub(super) fn recording_settings(&self) {
        let d = HWND(unsafe { GetPropW(self.window, w!("Halcyon.Settings")) }.0);
        if d.0.is_null() {
            return;
        }
        let control = |id| item(d, id);
        let lang = self.config.language;
        let text = |key| lang.text(key);
        let r = &self.record;
        let p = &r.config;
        let edit = !r.active() && r.repair.is_none();
        for (i, key) in [
            Text::RecSize,
            Text::RecFps,
            Text::AvgRate,
            Text::Container,
            Text::VideoCodec,
            Text::Encoder,
            Text::RecSound,
            Text::AudioCodec,
            Text::SampleRate,
        ]
        .into_iter()
        .enumerate()
        {
            label(control(170 + i as i32), text(key));
            allow(
                control(160 + i as i32),
                edit && match i {
                    5 => r.encoders.mask().is_some_and(|m| m != 0),
                    7 => p.sound,
                    8 => p.sound && p.audio == Audio::Aac,
                    _ => true,
                },
            );
        }
        label(control(180), &p.dir.to_string_lossy());
        label(control(181), text(Text::RecBrowse));
        allow(control(181), edit);
        label(control(182), text(Text::RecOpen));
        label(control(183), text(if r.repair.is_some() { Text::RecWorking } else { Text::RecRepair }));
        allow(control(183), edit && r.unfinished && !r.low);
        let hint = if r.low {
            Some(Text::RecSpace)
        } else if r.split {
            Some(Text::RecFat)
        } else if r.unfinished {
            Some(Text::RecFound)
        } else {
            r.toast.map(|(key, _)| key)
        };
        label(control(184), hint.map_or("", text));
        let menu = |id, items: &[&str], i| {
            let w = control(id);
            if !combo_open(w) {
                combo(w, items, i)
            }
        };
        let original = text(Text::OriginalSize);
        menu(160, &[original, "1080p", "1440p", "2160p"], rec::SIZES.iter().position(|v| *v == p.short).unwrap_or(0));
        menu(
            161,
            &[original, "29.97", "30", "59.94", "60", "120"],
            rec::RATES.iter().position(|v| *v == p.fps).unwrap_or(0),
        );
        if unsafe { GetFocus() } != control(162) {
            label(control(162), &p.mbps.to_string())
        }
        menu(163, &["MP4", "MOV", "MKV", "WebM"], p.container as usize);
        let codecs: Vec<_> = p.container.recording_codecs().collect();
        menu(
            164,
            &codecs.iter().map(|&c| Codec::LABELS[c as usize]).collect::<Vec<_>>(),
            codecs.iter().position(|&c| c == p.codec).unwrap_or(0),
        );
        if r.active() {
            let label = match r.running_encoder {
                Some(engine) if p.encoder == Some(engine) => Encoder::LABELS[engine as usize].to_owned(),
                Some(engine) => automatic_label(lang, engine),
                None => text(Text::RecWorking).to_owned(),
            };
            menu(165, &[&label], 0);
        } else {
            let encoders: Vec<_> = r.available_encoders().collect();
            let first = match r.encoders.mask() {
                None => text(Text::Checking).to_owned(),
                Some(mask) => Encoder::preferred(mask)
                    .map_or_else(|| text(Text::Unavailable).to_owned(), |e| automatic_label(lang, e)),
            };
            menu(
                165,
                &std::iter::once(first.as_str())
                    .chain(encoders.iter().map(|&e| Encoder::LABELS[e as usize]))
                    .collect::<Vec<_>>(),
                encoders.iter().position(|&e| Some(e) == p.encoder).map_or(0, |i| i + 1),
            );
        }
        menu(166, &[text(Text::Off), text(Text::On)], p.sound as usize);
        let sounds: Vec<_> = rec::AUDIO.into_iter().filter(|&a| p.container.supports_audio(a)).collect();
        menu(
            167,
            &sounds.iter().map(|&a| ["AAC", "Opus"][a as usize]).collect::<Vec<_>>(),
            sounds.iter().position(|&a| a == p.audio).unwrap_or(0),
        );
        menu(168, &["44.1 kHz", "48 kHz"], usize::from(p.hz == 48000));
        for id in [107, 117, 130, 131, 132].into_iter().chain(140..140 + Theme::ALL.len() as i32) {
            allow(control(id), !r.active() && (id != 107 || r.repair.is_none()))
        }
    }
    pub(super) fn recording_change(&mut self, d: HWND, id: i32) {
        let lang = self.config.language;
        if id == 182 {
            let dir = &self.record.config.dir;
            if let Err(e) = fs::create_dir_all(dir)
                .and_then(|()| std::process::Command::new("explorer.exe").arg(dir).spawn().map(|_| ()))
            {
                dialog::notice(d, lang, Text::RecError, &e.to_string())
            }
            return;
        }
        if self.record.active() || self.record.repair.is_some() || !enabled(item(d, id)) {
            return;
        }
        let encoders = self.record.available_encoders().collect::<Vec<_>>();
        let p = &mut self.record.config;
        let i = if (160..=168).contains(&id) && id != 162 { selection(item(d, id)).unwrap_or(0) } else { 0 };
        match id {
            160 => p.short = rec::SIZES.get(i).copied().flatten(),
            161 => p.fps = rec::RATES.get(i).copied().flatten(),
            162 => {
                let mut buf = [0u16; 32];
                let n = unsafe { GetWindowTextW(item(d, id), &mut buf) };
                if let Ok(v) = String::from_utf16_lossy(&buf[..n as usize]).trim().replace(',', ".").parse::<f64>()
                    && (0.1..=1000.).contains(&v)
                {
                    p.mbps = v
                }
                label(item(d, id), &p.mbps.to_string());
            }
            163 => {
                if let Some(&c) = Container::ALL.get(i) {
                    p.container = c
                }
            }
            164 => {
                if let Some(c) = p.container.recording_codecs().nth(i) {
                    p.codec = c
                }
            }
            165 => p.encoder = i.checked_sub(1).and_then(|i| encoders.get(i).copied()),
            166 => p.sound = i == 1,
            167 => {
                if let Some(a) = rec::AUDIO.into_iter().filter(|&a| p.container.supports_audio(a)).nth(i) {
                    p.audio = a
                }
            }
            168 => p.hz = if i == 0 { 44100 } else { 48000 },
            181 => match dialog::choose(d, lang, "folder") {
                Ok(Some(dir)) => {
                    p.dir = dir;
                    self.record.toast = None;
                    self.record.refresh()
                }
                Ok(None) => return,
                Err(e) => {
                    dialog::notice(d, lang, Text::RecError, &e.to_string());
                    return;
                }
            },
            183 if self.record.unfinished && !self.record.low => {
                let dir = p.dir.clone();
                self.record.repair = Some(thread::spawn(move || rec::repair(&dir)));
            }
            _ => return,
        }
        self.record.config.normalize();
        self.check_record_encoders();
        if self.launch.simulation.is_none()
            && let Err(e) = self.record.config.save()
        {
            self.save_error(e)
        }
        self.recording_settings();
        self.record_labels();
        self.update_timer();
        self.layout()
    }
    pub(super) fn recording_available(&self) -> bool {
        self.record.active() || matches!(self.source, Source::Card | Source::PlayStation)
    }
    fn can_record(&self) -> bool {
        self.recording_available()
            && self.record.repair.is_none()
            && self.worker.is_some()
            && !(self.rtx_probe.is_some() && (self.config.video.upscaler == Upscaler::Vsr || self.config.video.hdr))
            && self.last.signal == Signal::Live
            && self.last.source.is_some()
            && !self.record.low
            && !self.recording_encoder_unavailable()
    }
    pub(super) fn record_note(&self) -> String {
        let r = &self.record;
        let lang = self.config.language;
        if r.low {
            return "⚠  < 1 GB".into();
        }
        if !r.active() && self.recording_encoder_unavailable() {
            return format!("{} · {}", lang.text(Text::Encoder), lang.text(Text::Unavailable));
        }
        if let Some((key, _)) = r.toast {
            return lang.text(key).to_owned();
        }
        if r.split {
            return r
                .job
                .as_ref()
                .map_or("FAT32 · 4 GB".into(), |j| format!("FAT32 · Part {:03}", j.status.part.load(Relaxed).max(1)));
        }
        if r.unfinished && !r.active() {
            return lang.text(Text::RecFound).into();
        }
        String::new()
    }
    pub(super) fn record_labels(&mut self) {
        use surface::Role::*;
        let c = &self.controls;
        let lang = self.config.language;
        let r = &self.record;
        let title = if let Some(j) = &r.job {
            if j.status.stopping() {
                lang.text(Text::RecSaving).into()
            } else if let Some(n) = j.status.duration() {
                format!("{:02}:{:02}:{:02}", n / 3600, n / 60 % 60, n % 60)
            } else {
                lang.text(Text::RecWorking).into()
            }
        } else {
            lang.text(Text::StartRec).into()
        };
        if !text_matches(c[RECORD], &wide(&title)) {
            let tip = lang.text(if r.active() {
                Text::StopRec
            } else if r.low {
                Text::RecSpace
            } else if r.split {
                Text::RecFat
            } else {
                Text::StartRec
            });
            unsafe {
                surface::hal_ui_tip(c[RECORD], HWND::default(), -1, PCWSTR(wide(tip).as_ptr()));
            }
        }
        label(c[RECORD], &title);
        label(c[REC_NOTE], &self.record_note());
        c.state(RECORD, r.active(), if r.active() { surface::STOP_ICON } else { 0xe7c8 });
        c.enable(RECORD, r.job.as_ref().map_or_else(|| self.can_record(), |j| !j.status.stopping()));
        if r.active() {
            for (id, w, role) in c.items() {
                if !matches!(id, RECORD | FULLSCREEN | PERFORMANCE | SETTINGS)
                    && matches!(
                        role,
                        Toggle
                            | Radio
                            | Segment
                            | Choice
                            | Slider
                            | Number
                            | Transport
                            | TransportIcon
                            | Primary
                            | Action
                            | Apply
                            | SourceCard
                            | AccentToggle
                    )
                    && enabled(w)
                {
                    if !self.record.locked.contains(&id) {
                        self.record.locked.push(id)
                    }
                    c.enable(id, false);
                }
            }
        }
    }
    pub(super) fn toggle_record(&mut self) {
        if let Some(job) = &self.record.job {
            job.status.stop();
            self.record_labels();
            return;
        }
        if !self.can_record() {
            return;
        }
        let lang = self.config.language;
        let dir = &self.record.config.dir;
        let available = match fs::create_dir_all(dir).and_then(|()| rec::free(dir)) {
            Ok(n) => n,
            Err(e) => {
                dialog::notice(self.window, lang, Text::RecError, &e.to_string());
                return;
            }
        };
        self.record.refresh();
        if available < rec::MIN_FREE {
            self.record.low = true;
            dialog::notice(self.window, lang, Text::Recording, lang.text(Text::RecSpace));
        } else if let (Some(worker), Some(format)) = (&self.worker, self.last.source) {
            let (size, rate) = self.recording_target(format);
            if size.iter().any(|&n| !(2..=8192).contains(&n)) {
                dialog::notice(self.window, lang, Text::RecError, &format!("{} × {}", size[0], size[1]));
                return;
            }
            self.record.toast = None;
            self.record.job = Some(Job::start(
                worker,
                self.record.config.clone(),
                size,
                rate,
                self.audio_sync.clone(),
                self.record.split,
            ));
        }
        self.record_labels();
        self.recording_settings();
        self.layout();
        self.update_timer()
    }
    pub(super) fn finish_record(&mut self, closing: bool) {
        let Some(mut job) = self.record.job.take() else { return };
        let result = job.finish();
        self.record.running_encoder = None;
        if let Some(worker) = &self.worker {
            worker.send(Command::Record(None))
        }
        for id in self.record.locked.drain(..) {
            self.controls.enable(id, true)
        }
        if closing {
            return;
        }
        self.record.refresh();
        // A first-use check can have ruled out a board for this output.
        self.record.encoders.invalidate();
        if unsafe { !GetPropW(self.window, w!("Halcyon.Settings")).0.is_null() } {
            self.check_record_encoders();
        }
        let lang = self.config.language;
        let error = if job.status.low.load(Relaxed) || self.record.low {
            self.record.low = true;
            Some(lang.text(Text::RecSpace).into())
        } else if job.status.slow.load(Relaxed) {
            Some(lang.text(Text::RecSlow).into())
        } else if let Err(e) = result {
            Some(e)
        } else {
            if job.status.duration().is_some() {
                self.record.show(Text::RecOk)
            }
            None
        };
        self.labels();
        self.recording_settings();
        self.layout();
        if let Some(msg) = error {
            dialog::notice(self.window, lang, Text::RecError, &msg)
        }
    }
    pub(super) fn record_tick(&mut self) {
        if let Some(job) = &self.record.job {
            job.status.lost.store(self.last.signal != Signal::Live || self.worker.is_none(), Relaxed);
            if job.done() {
                self.finish_record(false);
                return;
            }
        }
        let now = Instant::now();
        let running = self.record.job.as_ref().and_then(|job| job.status.encoder());
        let mut refresh = self.record.running_encoder != running;
        self.record.running_encoder = running;
        let checking = self.record.encoders.checking();
        if (checking || unsafe { !GetPropW(self.window, w!("Halcyon.Settings")).0.is_null() })
            && self.check_record_encoders()
        {
            if (checking || self.record.active()) && !self.record.encoders.checking() {
                self.settings_dialog(false);
            }
            refresh = true;
        }
        if self.record.repair.as_ref().is_some_and(JoinHandle::is_finished) {
            let result = self.record.repair.take().unwrap().join().unwrap_or_else(|_| Err("Repair failed".into()));
            self.record.refresh();
            refresh = true;
            match result {
                Ok(_) => self.record.show(Text::RecRepairOk),
                Err(e) => dialog::notice(self.window, self.config.language, Text::RecError, &e),
            }
        }
        if self.record.low && now >= self.record.check_at {
            self.record.check_at = now + Duration::from_secs(1);
            if self
                .record
                .config
                .dir
                .ancestors()
                .find(|p| p.is_dir())
                .and_then(|p| rec::free(p).ok())
                .is_some_and(|n| n >= rec::MIN_FREE)
            {
                self.record.low = false;
                refresh = true
            }
        }
        if self.record.toast.is_some_and(|(_, deadline)| now >= deadline) {
            self.record.toast = None;
            refresh = true
        }
        if refresh {
            self.recording_settings();
            self.layout()
        }
        self.record_labels()
    }
}
