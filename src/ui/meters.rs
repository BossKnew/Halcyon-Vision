use super::*;
use std::{
    cell::Cell,
    sync::{
        Mutex,
        mpsc::{self, SyncSender},
    },
};

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct HardwareSample {
    pub cpu: f32,
    pub gpu: f32,
    pub vram_used: u64,
    pub vram_total: u64,
    pub ram_used: u64,
    pub ram_total: u64,
}

impl Default for HardwareSample {
    fn default() -> Self {
        Self { cpu: -1., gpu: -1., vram_used: 0, vram_total: 0, ram_used: 0, ram_total: 0 }
    }
}

#[derive(Default)]
struct HardwareHistory {
    id: u64,
    latest: Option<(Instant, HardwareSample)>,
}

// Enumerating adapters and polling drivers never block painting or presentation.
pub(super) struct GpuMonitor {
    request: SyncSender<(u64, bool)>,
    value: Arc<Mutex<HardwareHistory>>,
    sent: Cell<Option<(Instant, u64, bool)>>,
}

impl GpuMonitor {
    pub(super) fn new() -> Self {
        let (request, rx) = mpsc::sync_channel(1);
        let value = Arc::new(Mutex::new(HardwareHistory::default()));
        let output = value.clone();
        std::thread::spawn(move || {
            while let Ok((id, detailed)) = rx.recv() {
                let mut reading = HardwareSample::default();
                unsafe {
                    hal_hardware_sample(id, u32::from(detailed), &mut reading);
                }
                let now = Instant::now();
                let mut h = output.lock().unwrap();
                if h.id != id {
                    *h = HardwareHistory { id, ..Default::default() };
                }
                h.latest = Some((now, reading));
            }
        });
        Self { request, value, sent: Cell::new(None) }
    }

    fn sample(&self, id: u64, detailed: bool, now: Instant) -> HardwareSample {
        let period = if detailed { Duration::from_secs(1) } else { Duration::from_millis(500) };
        let deadline =
            self.sent.get().filter(|(_, prev, detail)| *prev == id && *detail == detailed).map(|(at, _, _)| at);
        if deadline.is_none_or(|at| now >= at) && self.request.try_send((id, detailed)).is_ok() {
            let next = deadline.map(|at| at + period).filter(|next| *next > now).unwrap_or(now + period);
            self.sent.set(Some((next, id, detailed)));
        }
        let h = self.value.lock().unwrap();
        if h.id != id {
            return HardwareSample::default();
        }
        let current = h.latest.filter(|(at, _)| now.saturating_duration_since(*at) < Duration::from_secs(3));
        current.map(|(_, value)| value).unwrap_or_default()
    }
}

unsafe extern "C" {
    fn hal_hardware_sample(adapter: u64, detailed: u32, out: *mut HardwareSample);
    fn hal_ui_meters(window: HWND, labels: *const *const u16, values: *const *const u16, ratios: *const f32);
}

// In the same order as Language. These compact labels fit the narrow player.
const LABELS: [[&str; 7]; 10] = [
    ["Input", "Gen", "Flow", "Image", "Display", "Submit", "GPU"],
    ["输入", "补帧", "光流", "增强", "上屏", "提交", "GPU"],
    ["輸入", "補幀", "光流", "增強", "顯示", "提交", "GPU"],
    ["Entrada", "Gen.", "Flujo", "Imagen", "Salida", "Envío", "GPU"],
    ["Entrée", "Gén.", "Flux", "Image", "Écran", "Envoi", "GPU"],
    ["入力", "補間", "フロー", "画質", "表示", "送信", "GPU"],
    ["Eingang", "Gen.", "Fluss", "Bild", "Bild", "Senden", "GPU"],
    ["입력", "보간", "흐름", "화질", "화면", "제출", "GPU"],
    ["Entrada", "Ger.", "Fluxo", "Imagem", "Tela", "Envio", "GPU"],
    ["Input", "Gen.", "Flusso", "Video", "Uscita", "Invio", "GPU"],
];

impl App {
    pub(super) fn update_meters(&self) {
        let dashboard = self.dashboard_visible();
        if (!self.meters_open && !dashboard) || self.fullscreen.is_some() {
            return;
        }
        let active = self.worker.is_some() && self.last.signal == Signal::Live;
        let meters = if active { self.last.live_ms } else { Default::default() };
        let now = Instant::now();
        let hardware = self.gpu_monitor.get_or_init(GpuMonitor::new).sample(self.last.adapter_id, dashboard, now);
        if dashboard {
            self.draw_dashboard(now, hardware);
        }
        if !self.meters_open {
            return;
        }
        let vectors = self.flow_meter();
        let motion = if vectors { meters.flow } else { meters.generation };
        let ms = |value: Option<f64>| value.unwrap_or(-1.0) as f32;
        let values = [
            ms(meters.input),
            ms(motion),
            ms(meters.enhancement),
            ms(meters.nr),
            ms(meters.display.or(meters.submit)),
            hardware.gpu,
        ];
        self.draw_meters(values, meters.display.is_some(), vectors, self.last.target_fps);
    }

    pub(super) fn flow_meter(&self) -> bool {
        let settings = self.worker_settings();
        settings.active_backend() != Some(Backend::Vfg) && settings.needs_flow(settings.neural_rendering, true)
    }

    pub(super) fn draw_meters(&self, values: [f32; 6], scanout: bool, vectors: bool, target_fps: f64) {
        let lang = self.config.language;
        let names = LABELS[lang as usize];
        let labels = [
            names[0],
            names[if vectors { 2 } else { 1 }],
            names[3],
            "NR",
            names[if scanout { 4 } else { 5 }],
            names[6],
        ]
        .map(wide);
        let comma = lang.decimal(1.5).contains(',');
        let numbers: [_; 6] = std::array::from_fn(|i| {
            let v = values[i];
            let s = if !v.is_finite() || v < 0.0 {
                "—".to_owned()
            } else if i == 5 {
                format!("{v:.0}%")
            } else if v >= 100.0 {
                format!("{v:.0} ms")
            } else {
                format!("{v:.1} ms")
            };
            wide(&if comma { s.replace('.', ",") } else { s })
        });
        let fps = if target_fps > 0.0 { target_fps as f32 } else { 60.0 };
        let frame_ms = 1000.0 / fps;
        let ratios: [f32; 6] = std::array::from_fn(|i| {
            let v = values[i];
            if !v.is_finite() || v < 0.0 {
                return -1.0;
            }
            let budget = match i {
                5 => 100.0,
                4 => 3.0 * frame_ms,
                _ => frame_ms,
            };
            (v / budget).min(1.0)
        });
        let labels = labels.each_ref().map(|s| s.as_ptr());
        let numbers = numbers.each_ref().map(|s| s.as_ptr());
        unsafe {
            hal_ui_meters(self.controls[METERS], labels.as_ptr(), numbers.as_ptr(), ratios.as_ptr());
        }
    }
}
