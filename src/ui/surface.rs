use super::*;
use std::ops::Index;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

// Shared with native/ui.cpp. The renderer only receives visual roles and state.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u32)]
pub(super) enum Role {
    Brand,
    Heading,
    Caption,
    Tab,
    Toggle,
    Radio,
    Segment,
    Choice,
    Slider,
    Number,
    Transport,
    TransportIcon,
    Primary,
    Status,
    Time,
    Timeline,
    Action,
    Note,
    Empty,
    Rule,
    Stats,
    Apply,
    Section,
    Weights,
    Dashboard,
    FullscreenHint,
    RateWarning,
    ToolbarIcon,
    SourceCard,
    Prompt,
    FpsOverlay,
    AccentToggle,
}

unsafe extern "C" {
    fn hal_ui_init(window: HWND) -> i32;
    fn hal_ui_theme(window: HWND, appearance: u32, theme: u32, dpi: i32, face: PCWSTR) -> i32;
    fn hal_ui_layout(window: HWND, header: i32, split: i32, rail: i32, video_top: i32, video_bottom: i32, idle: i32);
    fn hal_ui_style(control: HWND, role: Role, icon: u32) -> i32;
    fn hal_ui_state(control: HWND, active: i32, icon: u32);
    fn hal_ui_overlay(control: HWND, opacity: u8) -> i32;
    fn hal_ui_disable_options(control: HWND, mask: u32);
    pub(super) fn hal_ui_tip(control: HWND, caption: HWND, option: i32, text: PCWSTR);
    fn hal_ui_measure(control: HWND, text: PCWSTR) -> i32;
    fn hal_ui_menu_width(control: HWND, face: PCWSTR, labels: *const PCWSTR, count: usize) -> i32;
    fn hal_ui_hdr(window: HWND, peak: *mut u32) -> i32;
}

pub(super) const TABS: [Text; 8] =
    [Text::Input, Text::Frames, Text::FlowTab, Text::Image, Text::Sync, Text::NrTab, Text::DashboardTab, Text::Hud];
pub(super) const NAV_ORDER: [usize; TABS.len()] =
    [DASH_PAGE, 0, 1, HUD_PAGE, FLOW_PAGE, IMAGE_PAGE, SYNC_PAGE, NR_PAGE];
pub(super) fn tab_id(page: usize) -> usize {
    match page {
        DASH_PAGE => DASH_TAB,
        HUD_PAGE => HUD_TAB,
        _ => TAB + page,
    }
}
pub(super) const PLAY_ICON: u32 = 0xe768;
pub(super) const STOP_ICON: u32 = 0xe71a;
const TRANSPORT_CHOICE: u32 = 0xfffc; // Centered, text-only menu in the playback bar.
pub(super) const PLAYSTATION_ICON: u32 = 0xfffb; // PlayStation_logo.svg contours in native/ui.cpp.
pub(super) const SOURCE_ICON: u32 = 0xfffd; // Circle and arrow drawn in navigation_icon.
const FLOW_ICON: u32 = 0xffff; // Drawn by navigation_icon in native/ui.cpp.
pub(super) const TAB_ICONS: [u32; TABS.len()] = [0xe714, 0xe8b1, FLOW_ICON, 0xeb9f, 0xec4a, 0xe950, 0xfffe, 0xe7b3];
pub(super) const TITLES: [Text; TABS.len()] = [
    Text::CaptureSettings,
    Text::Generation,
    Text::OpticalFlow,
    Text::VideoEnhancement,
    Text::Delay,
    Text::NeuralRendering,
    Text::Dashboard,
    Text::Hud,
];

pub(super) struct Controls {
    parent: HWND,
    toolbar_size: std::cell::Cell<(i32, i32)>,
    items: Vec<(usize, HWND, Role)>,
    pub video_area: HWND,
    pub video: HWND,
}

impl Index<usize> for Controls {
    type Output = HWND;
    fn index(&self, id: usize) -> &HWND {
        &self.items.iter().find(|item| item.0 == id).expect("registered control").1
    }
}

pub(super) fn measure(window: HWND, value: &str) -> i32 {
    unsafe { hal_ui_measure(window, PCWSTR(wide(value).as_ptr())) }
}

fn face(lang: Language) -> PCWSTR {
    match lang {
        Language::Hans => w!("Microsoft YaHei UI"),
        Language::Hant => w!("Microsoft JhengHei UI"),
        Language::Ja => w!("Yu Gothic UI"),
        Language::Ko => w!("Malgun Gothic"),
        _ => w!("Segoe UI"),
    }
}

pub(super) fn enabled(window: HWND) -> bool {
    unsafe { IsWindowEnabled(window).as_bool() }
}

pub(super) fn show(window: HWND, visible: bool) {
    unsafe {
        if (GetWindowLongW(window, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0) != visible {
            let _ = ShowWindow(window, if visible { SW_SHOWNA } else { SW_HIDE });
        }
    }
}

impl Controls {
    pub fn toolbar_width(&self, dpi: i32) -> i32 {
        let (previous, width) = self.toolbar_size.get();
        if previous == dpi {
            return width;
        }
        let widest = Language::ALL
            .into_iter()
            .map(|lang| {
                let labels: Vec<_> = [lang.self_name(), lang.text(Text::SignalSource)]
                    .into_iter()
                    .chain(CHOICES.map(|key| lang.text(key)))
                    .map(wide)
                    .collect();
                let ptrs: Vec<_> = labels.iter().map(|s| PCWSTR(s.as_ptr())).collect();
                unsafe { hal_ui_menu_width(self[LANGUAGE], face(lang), ptrs.as_ptr(), ptrs.len()) }
            })
            .max()
            .unwrap_or_default();
        // Match the icon and arrow insets of the closed native choice.
        let width = widest + (35 * dpi + 48) / 96 + (30 * dpi + 48) / 96 + (2 * dpi + 48) / 96;
        self.toolbar_size.set((dpi, width));
        width
    }

    pub fn new(parent: HWND, instance: HINSTANCE, settings: Settings) -> Result<Self, String> {
        use Role::*;
        unsafe {
            InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_BAR_CLASSES,
            })
            .ok()
            .map_err(|error| format!("InitCommonControlsEx: {error}"))?;
            if hal_ui_init(parent) == 0 {
                return Err("Could not initialize native UI".into());
            }
            hal_ui_theme(
                parent,
                settings.appearance as u32,
                settings.theme as u32,
                GetDpiForWindow(parent) as i32,
                face(settings.language),
            );
        }
        let child = |host, class, style: WINDOW_STYLE, id| unsafe {
            CreateWindowExW(
                if matches!(id, FULLSCREEN_HINT | PERFORMANCE_HINT | RATE_WARNING | FPS_OVERLAY) {
                    WS_EX_LAYERED | WS_EX_TRANSPARENT
                } else {
                    WINDOW_EX_STYLE(0)
                },
                class,
                w!(""),
                WS_CHILD | style,
                0,
                0,
                0,
                0,
                Some(host),
                Some(HMENU(id as *mut c_void)),
                Some(instance),
                None,
            )
            .map_err(|error| format!("Create child {id}: {error}"))
        };
        let video_area = child(parent, VIDEO_AREA_CLASS, WS_CLIPCHILDREN | WS_CLIPSIBLINGS, 0)?;
        let video = child(video_area, PREVIEW_CLASS, WS_CLIPSIBLINGS, 0)?;
        let mut items = Vec::new();
        let mut add = |id, role, glyph| -> Result<(), String> {
            let (class, style) = match role {
                Choice => (
                    w!("COMBOBOX"),
                    WS_TABSTOP.0 | WS_VSCROLL.0 | (CBS_DROPDOWNLIST | CBS_HASSTRINGS | CBS_OWNERDRAWFIXED) as u32,
                ),
                Dashboard => {
                    use windows::Win32::System::SystemServices::{SS_NOTIFY, SS_OWNERDRAW};
                    (w!("STATIC"), SS_OWNERDRAW.0 | SS_NOTIFY.0 | WS_TABSTOP.0 | WS_VSCROLL.0)
                }
                Slider | Timeline => (TRACKBAR_CLASSW, WS_TABSTOP.0 | TBS_NOTICKS),
                Number => (
                    w!("EDIT"),
                    WS_TABSTOP.0
                        | ES_CENTER as u32
                        | ES_AUTOHSCROLL as u32
                        | if matches!(id, PAIR_PIN | PASSCODE) { (ES_PASSWORD | ES_NUMBER) as u32 } else { 0 },
                ),
                Brand | Heading | Section | Caption | Note | Weights | Empty | Prompt | Rule | Time | Status
                | Stats | FullscreenHint | RateWarning | FpsOverlay => {
                    (w!("STATIC"), windows::Win32::System::SystemServices::SS_OWNERDRAW.0)
                }
                _ => (w!("BUTTON"), WS_TABSTOP.0 | BS_OWNERDRAW as u32),
            };
            let win = child(parent, class, WS_CLIPSIBLINGS | WINDOW_STYLE(style), id)?;
            unsafe {
                if hal_ui_style(win, role, glyph) == 0 {
                    return Err("Could not style native control".into());
                }
                if role == Number {
                    let limit = match id {
                        HOST => 15,
                        PAIR_PIN => 8,
                        PASSCODE => 4,
                        PAIR_ID => 20,
                        i if i == NIS_SHARP + 1 || i == FSR_ATTENUATION + 1 => 10,
                        _ => 5,
                    };
                    SendMessageW(win, EM_SETLIMITTEXT, Some(WPARAM(limit)), None);
                }
            }
            items.push((id, win, role));
            Ok(())
        };
        for (id, role, glyph) in [
            (BRAND, Brand, 0),
            (SOURCE, Choice, SOURCE_ICON),
            (SETTINGS, ToolbarIcon, 0xe713),
            (LANGUAGE, Choice, 0xe774),
            (STATUS, Status, 0),
            (OUTPUT_RATES, Time, 0),
            (RATE_WARNING, RateWarning, 0),
            (FPS_OVERLAY, FpsOverlay, 0),
            (METERS, Stats, 0),
            (EMPTY, Empty, 0xe714),
            (PROMPT, Prompt, 0),
            (PICK_VIDEO, SourceCard, 0xe8b2),
            (PICK_CARD, SourceCard, 0xe714),
            (PICK_STREAM, SourceCard, PLAYSTATION_ICON),
            (FULLSCREEN_HINT, FullscreenHint, 0),
            (PERFORMANCE_HINT, FullscreenHint, 0),
            (RECORD, Transport, 0xe7c8),
            (REC_NOTE, Caption, 0),
            (STREAM_STOP, Primary, STOP_ICON),
            (PLAY_PAUSE, TransportIcon, PLAY_ICON),
            (VIDEO_STOP, TransportIcon, STOP_ICON),
            (SPEED, Choice, TRANSPORT_CHOICE),
            (PERFORMANCE, Transport, 0xe9d9),
            (FULLSCREEN, Transport, 0xe740),
            (TIMELINE, Timeline, 0),
            (TIME, Time, 0),
            (HEADING, Heading, 0),
            (DIVIDER, Rule, 0),
            (SECTION_RULE, Rule, 0),
            (REFLEX_RULE, Rule, 0),
            (HINT, Note, 0),
        ] {
            add(id, role, glyph)?;
        }
        for page in NAV_ORDER {
            add(tab_id(page), Tab, TAB_ICONS[page])?;
        }
        add(DASH_BODY, Dashboard, 0)?;
        for id in
            [AUDIO_TRACK, CONSOLE, HOST, PAIR_PIN, PAIR_ID, PASSCODE, STREAM_SIZE, STREAM_FPS, BITRATE, CODEC, PAD]
        {
            add(CAPTION + id, Caption, 0)?;
            add(id, if matches!(id, HOST | PAIR_PIN | PAIR_ID | PASSCODE) { Number } else { Choice }, 0)?;
        }
        for (id, role, glyph) in [
            (FILE_OPEN, Apply, 0xe8e5),
            (FILE_CLOSE, Action, 0xe711),
            (FILE_TOGGLE, Action, PLAY_ICON),
            (PAIR, Apply, 0),
            (IMPORT, Action, 0),
            (UNPAIR, Action, 0),
            (STREAM, Apply, 0),
            (SOURCE_NOTE, Note, 0),
        ] {
            add(id, role, glyph)?;
        }
        for id in [INPUT, RESOLUTION, RATE, FORMAT, AUDIO] {
            add(CAPTION + id, Caption, 0)?;
            add(id, Choice, 0)?;
            if id == INPUT {
                add(REFRESH, Action, 0xe72c)?;
            }
        }
        add(CAPTURE_APPLY, Apply, 0)?;
        add(CAPTURE_CANCEL, Action, 0)?;
        add(START, Apply, PLAY_ICON)?;
        add(GENERATION, Toggle, 0)?;
        add(HUD_ALL, AccentToggle, 0)?;
        for id in HUD_OPTIONS {
            add(id, Toggle, 0)?;
        }
        add(VFG_PERFORMANCE, Toggle, 0)?;
        add(FLOW_OVERLAY, Toggle, 0)?;
        add(NR_ENABLE, Toggle, 0)?;
        add(NR_MASK, Toggle, 0)?;
        add(CAPTION + NR_PRESET_A, Caption, 0)?;
        add(NR_PRESET_A, Segment, 0)?;
        add(NR_PRESET_B, Segment, 0)?;
        for id in [
            BACKEND,
            MULTIPLIER,
            QUALITY,
            MOTION,
            DEDUP,
            FPS_POSITION,
            FPS_SIZE,
            FLOW,
            FLOW_PRESET,
            FLOW_SCALE,
            NR,
            NR_SCALE,
            NR_MOTION,
            NR_STYLE,
        ] {
            add(CAPTION + id, Caption, 0)?;
            add(id, Choice, 0)?;
        }
        add(CAPTION + UPSCALER, Section, 0)?;
        add(UPSCALER, Choice, 0)?;
        add(CAPTION + WHITE_BALANCE, Section, 0)?;
        add(WHITE_BALANCE, Choice, 0)?;
        add(BALANCE_STRENGTH, Choice, 0)?;
        add(BALANCE_VIEW, Choice, 0)?;
        add(NGU_STATUS, Weights, 0)?;
        add(NGU_IMPORT, Action, 0xe8e5)?;
        for id in [NGU_MODE, NGU_QUALITY, NGU_PRECISION] {
            add(CAPTION + id, Caption, 0)?;
            add(id, Choice, 0)?;
        }
        add(CAPTION + VSR_STANDARD, Caption, 0)?;
        add(VSR_STANDARD, Segment, 0)?;
        add(VSR_HIGH_BITRATE, Segment, 0)?;
        add(CAPTION + LEVEL, Caption, 0)?;
        for i in 0..4 {
            add(LEVEL + i, Segment, 0)?;
        }
        add(HDR, Toggle, 0)?;
        add(AUTO_PEAK, Segment, 0)?;
        for (_, id, _) in FIELDS.into_iter().chain(NR_FIELDS).chain(SHARP_FIELDS) {
            add(CAPTION + id, Caption, 0)?;
            add(id, Slider, 0)?;
            add(id + 1, Number, 0)?;
        }
        add(CAPTION + BALANCED, Section, 0)?;
        add(BALANCED, Radio, 0)?;
        add(CAPTION + SYNC_SECTION, Section, 0)?;
        for id in [VSYNC, VRR] {
            add(id, Radio, 0)?;
        }
        add(REFLEX, Toggle, 0)?;
        let controls = Self { parent, toolbar_size: Default::default(), items, video_area, video };
        for (_, id, (min, max)) in
            FIELDS.into_iter().chain(NR_FIELDS).chain(SHARP_FIELDS).chain([(Text::Seek, TIMELINE, (0, TIMELINE_STEPS))])
        {
            let bar = controls[id];
            unsafe {
                SendMessageW(bar, TBM_SETRANGEMIN, None, Some(LPARAM(min as isize)));
                SendMessageW(bar, TBM_SETRANGEMAX, None, Some(LPARAM(max as isize)));
                SendMessageW(bar, TBM_SETLINESIZE, None, Some(LPARAM(if id == TIMELINE { 10 } else { 1 })));
                SendMessageW(
                    bar,
                    TBM_SETPAGESIZE,
                    None,
                    Some(LPARAM(match id {
                        TIMELINE => 500,
                        PEAK => 100,
                        FSR_ATTENUATION => 2,
                        _ => 5,
                    })),
                );
            }
        }
        Ok(controls)
    }

    pub fn theme(&self, settings: Settings, dpi: i32) -> bool {
        for (id, option, key) in [
            (SETTINGS, -1, Text::Settings),
            (BACKEND, Backend::Vfg as i32, Text::TipVfg),
            (BACKEND, Backend::Xess as i32, Text::TipXess),
            (BACKEND, Backend::Memc as i32, Text::TipMemc),
            (VFG_PERFORMANCE, -1, Text::TipBoost),
            (HUD_ALL, -1, Text::TipHudAll),
            (HUD_LOCK, -1, Text::TipHudLock),
            (HUD_DYNAMIC, -1, Text::TipDynamicHud),
            (HUD_ANTI_FLICKER, -1, Text::TipAntiFlicker),
            (HUD_CROSSHAIR, -1, Text::TipCrosshair),
            (HUD_SUBTITLES, -1, Text::TipSubtitleHold),
            (DEDUP, DedupMode::HalfRate as i32, Text::TipHalfRate),
            (DEDUP, DedupMode::ThirdRate as i32, Text::TipThirdRate),
            (DEDUP, DedupMode::Auto as i32, Text::TipAutoDedup),
            (FLOW, FlowProvider::Nvofa.index() as i32, Text::TipNvofa),
            (FLOW, FlowProvider::FidelityFx.index() as i32, Text::TipFidelityFx),
            (FLOW, FlowProvider::Dis.index() as i32, Text::TipDis),
            (UPSCALER, Upscaler::Vsr as i32, Text::TipVsr),
            (VSR_STANDARD, -1, Text::TipStandard),
            (VSR_HIGH_BITRATE, -1, Text::TipHighBitrate),
            (WHITE_BALANCE, -1, Text::TipWhiteBalance),
            (NIS_SHARP, -1, Text::NisTip),
            (FSR_ATTENUATION, -1, Text::FsrTip),
        ] {
            let caption = if matches!(id, WHITE_BALANCE | NIS_SHARP | FSR_ATTENUATION) {
                self[CAPTION + id]
            } else {
                HWND::default()
            };
            unsafe {
                hal_ui_tip(self[id], caption, option, PCWSTR(wide(settings.language.text(key)).as_ptr()));
            }
        }
        unsafe {
            hal_ui_theme(self.parent, settings.appearance as u32, settings.theme as u32, dpi, face(settings.language))
                != 0
        }
    }

    pub fn hdr_output(&self) -> (bool, u32) {
        // Unknown display capabilities must not lock out a working configuration.
        let mut peak = 0;
        let available = unsafe { hal_ui_hdr(self.video_area, &mut peak) != 0 };
        (available, peak)
    }

    pub fn chrome(&self, header: i32, split: i32, rail: i32, video_top: i32, video_bottom: i32, idle: bool) {
        unsafe {
            hal_ui_layout(self.parent, header, split, rail, video_top, video_bottom, idle.into());
        }
    }

    pub fn items(&self) -> impl Iterator<Item = (usize, HWND, Role)> + '_ {
        self.items.iter().copied()
    }

    pub fn state(&self, id: usize, active: bool, icon: u32) {
        unsafe {
            hal_ui_state(self[id], i32::from(active), icon);
        }
    }

    pub fn check(&self, id: usize, active: bool) {
        self.state(id, active, 0);
    }

    pub fn overlay(&self, id: usize, opacity: u8) -> bool {
        unsafe { hal_ui_overlay(self[id], opacity) != 0 }
    }

    pub fn warning_tip(&self, text: &str) {
        unsafe { hal_ui_tip(self[RATE_WARNING], HWND::default(), -1, PCWSTR(wide(text).as_ptr())) }
    }

    pub fn disable_option(&self, id: usize, index: Option<usize>) {
        self.disable_options(id, index.map_or(0, |i| 1 << i))
    }

    pub fn disable_options(&self, id: usize, mask: u32) {
        unsafe { hal_ui_disable_options(self[id], mask) }
    }

    pub fn enable(&self, id: usize, on: bool) {
        let window = self[id];
        if enabled(window) != on {
            unsafe {
                let _ = EnableWindow(window, on);
            }
        }
    }

    pub fn field(&self, id: usize, on: bool) {
        self.enable(CAPTION + id, on);
        self.enable(id, on);
    }
}
