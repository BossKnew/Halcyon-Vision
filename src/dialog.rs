use crate::i18n::{Language, Text};
use crate::wide;
use std::{
    ffi::OsString,
    io::Write,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::AsRawHandle,
    },
    path::PathBuf,
    process::Command,
};
use windows::Win32::{
    Foundation::{E_FAIL, HANDLE, HWND, WAIT_OBJECT_0},
    UI::{
        Controls::Dialogs::*,
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
        WindowsAndMessaging::*,
    },
};
use windows_core::{Error, PCWSTR, PWSTR, Result};

pub(crate) const TBM_GETPOS: u32 = WM_USER;

#[repr(C)]
struct AboutCard {
    heading: *const u16,
    body: *const u16,
}

unsafe extern "C" {
    fn hal_ui_confirm_reset(
        owner: HWND,
        title: PCWSTR,
        question: PCWSTR,
        detail: PCWSTR,
        ok: PCWSTR,
        cancel: PCWSTR,
    ) -> i32;
    fn hal_ui_settings(
        owner: HWND,
        labels: *const *const u16,
        cards: *const AboutCard,
        choices: i32,
        selected: i32,
        open: i32,
    );
    pub(crate) fn hal_ui_settings_message(owner: HWND, message: *const MSG) -> i32;
}

pub(crate) fn error(owner: Option<HWND>, title: &str, message: &str) {
    let (title, message) = (wide(title), wide(message));
    unsafe { MessageBoxW(owner, PCWSTR(message.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONERROR) };
}

pub(crate) fn notice(owner: HWND, lang: Language, title: Text, message: &str) {
    unsafe {
        hal_ui_confirm_reset(
            owner,
            windows_core::w!("Halcyon-Vision"),
            PCWSTR(wide(lang.text(title)).as_ptr()),
            PCWSTR(wide(message).as_ptr()),
            PCWSTR(wide(lang.text(Text::Confirm)).as_ptr()),
            PCWSTR::null(),
        );
    }
}
pub(crate) fn confirm_reset(owner: HWND, lang: Language) -> bool {
    let labels = [Text::ResetDefaults, Text::ConfirmReset, Text::ResetKeepsAppearance, Text::Confirm, Text::Cancel]
        .map(|key| wide(lang.text(key)));
    let [title, question, detail, ok, cancel] = labels.each_ref().map(|s| PCWSTR(s.as_ptr()));
    unsafe { hal_ui_confirm_reset(owner, title, question, detail, ok, cancel) != 0 }
}

pub(crate) fn settings(
    owner: HWND,
    lang: Language,
    open: bool,
    choices: &[String],
    selected: usize,
    status: &str,
    hint: &str,
    codecs: &str,
) {
    let projects = "FFmpeg · dav1d · zlib · MinGW-w64 · GCC runtime\n\
        windows-rs · AMD FidelityFX SDK / FSR 1 · NVIDIA Image Scaling / NVAPI\n\
        video2dlssnr · RTX30-Broadcast-FrameGen\n\
        chiaki-ng 1.10.1 · PlayStation Remote Play · AGPL-3.0-only + OpenSSL exception\n\
        github.com/chiaki-ng/chiaki-ng · runtime/remote/source.zip\n\
        SDL 3 · Opus · OpenSSL · nanopb · Jerasure · GF-Complete";
    let copyright = "FidelityFX SDK / FSR 1 © 2026, 2021 Advanced Micro Devices, Inc.\n\
        NVIDIA Image Scaling / NVAPI © 2022, 2024 NVIDIA Corporation & Affiliates\n\
        NVIDIA Video Effects, CUDA, RTX Video, Optical Flow, DLSS & Reflex © NVIDIA Corporation\n\
        XeSS SDK / XeLL © 2025 Intel Corporation\nwindows-rs © Microsoft Corporation\n\
        dav1d © 2018–2025 VideoLAN and dav1d authors\n\
        zlib © 1995–2026 Jean-loup Gailly and Mark Adler";
    let thanks = "Daniil Sokolyuk — video2dlssnr\n\
        Eason Zhong — Key testing and feedback.\n\
        gdd00 / LumeCraft Labs — NGU-ce\n\
        Likely7 — Veyra-NRVideo\n\
        OpenCV · FFmpeg · VideoLAN\n\
        Philippe Weinzaepfel, Jérôme Revaud, Zaid Harchaoui, Cordelia Schmid — DeepFlow\n\
        ShortFuse · RankFTW — DLSS NR\n\
        Till Kroeger, Radu Timofte, Dengxin Dai, Luc Van Gool — DIS\n\
        Xchen991 — RTX30-Broadcast-FrameGen";
    let strings = [
        ("Halcyon-Vision", env!("HALCYON_VERSION")),
        ("Halcyon Boost", crate::BOOST_VERSION),
        (lang.text(Text::OpenSourceProjects), projects),
        (lang.text(Text::Copyright), copyright),
        (lang.text(Text::SpecialThanks), thanks),
    ]
    .map(|(name, body)| (wide(name), wide(&body.replace('\n', "\r\n"))));
    let cards = strings.each_ref().map(|(name, body)| AboutCard { heading: name.as_ptr(), body: body.as_ptr() });
    // Keep in sync with SettingsLabels in settings_ui.inl.
    let categories = [Text::Recording, Text::Hardware, Text::Interface, Text::Restore, Text::About];
    let labels = [
        Text::Settings,
        Text::RecPath,
        Text::ResetDefaults,
        Text::Close,
        Text::ColorMode,
        Text::Theme,
        Text::System,
        Text::Light,
        Text::Dark,
        Text::DefaultStyle,
        Text::ViceCity,
        Text::Cyberpunk,
        Text::Zelda,
    ]
    .map(|key| wide(lang.text(key)));
    let titles = categories.map(|key| wide(lang.text(key)));
    let tabs = categories.map(|key| wide(lang.settings_tab(key)));
    let hardware = [
        wide(lang.text(Text::ComputeGpu)),
        wide(status),
        wide(hint),
        wide(lang.text(Text::HardwareCodecs)),
        wide(codecs),
    ];
    let options: Vec<_> = choices.iter().map(|s| wide(s)).collect();
    let pointers: Vec<_> =
        labels.iter().chain(&titles).chain(&tabs).chain(&hardware).chain(&options).map(|s| s.as_ptr()).collect();
    unsafe {
        hal_ui_settings(owner, pointers.as_ptr(), cards.as_ptr(), choices.len() as i32, selected as i32, open.into())
    }
}

pub(crate) fn open_video(parent: HWND, language: Language) -> Result<Option<PathBuf>> {
    choose(parent, language, "video")
}

pub(crate) fn open_ngu(parent: HWND, language: Language) -> Result<Option<PathBuf>> {
    choose(parent, language, "weights")
}

pub(crate) fn open_pairing(parent: HWND, language: Language) -> Result<Option<PathBuf>> {
    choose(parent, language, "pairing")
}

pub(crate) const PICKER_MODE: &str = "--halcyon-file-picker";

// The renderer uses a private USERPROFILE to contain driver caches. Shell
// folders are cached per process, so changing that variable around a dialog
// would both race the renderer and sometimes leave Desktop pointing at data/.
pub(crate) fn choose(parent: HWND, language: Language, kind: &str) -> Result<Option<PathBuf>> {
    let mut picker = Command::new(std::env::current_exe()?);
    picker.arg(PICKER_MODE).arg(parent.0.addr().to_string()).arg(language.locale()).arg(kind);
    match crate::storage::shell_profile() {
        Some(profile) => picker.env("USERPROFILE", profile),
        None => picker.env_remove("USERPROFILE"),
    };
    // Drain the anonymous pipe even for long paths. The owner must process
    // messages while the common dialog disables and re-enables its window.
    let reader = std::thread::Builder::new().spawn(move || picker.output())?;
    let handle = HANDLE(reader.as_raw_handle());
    let mut msg = MSG::default();
    unsafe {
        loop {
            let event = MsgWaitForMultipleObjectsEx(Some(&[handle]), u32::MAX, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            if event == WAIT_OBJECT_0 {
                break;
            }
            if event.0 != WAIT_OBJECT_0.0 + 1 {
                return Err(Error::from_thread());
            }
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    return Ok(None);
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    let output = reader.join().map_err(|_| Error::new(E_FAIL, "File dialog failed"))??;
    if !output.status.success() || output.stdout.len() % 2 != 0 || output.stdout.len() > 65536 {
        return Err(Error::new(E_FAIL, format!("File dialog ({})", output.status)));
    }
    if output.stdout.is_empty() {
        return Ok(None);
    }
    let path: Vec<_> = output.stdout.as_chunks::<2>().0.iter().map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
    Ok(Some(OsString::from_wide(&path).into()))
}

// This short-lived mode does not initialize playback, read settings, or save
// any state. Only the selected UTF-16 path is sent back to the owning player.
pub(crate) fn run_picker() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let Some(owner) = args.next().and_then(|s| s.to_str()?.parse::<usize>().ok()) else { return 1 };
    let Some(lang) = args.next().and_then(|s| Language::from_locale(s.to_str()?)) else { return 1 };
    let parent = HWND(owner as *mut _);
    let mut class = [0; 32];
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let n = GetClassNameW(GetAncestor(parent, GA_ROOTOWNER), &mut class);
        if !class[..n as usize].iter().copied().eq("HalcyonWindow".encode_utf16()) {
            return 1;
        }
    }
    let (title, kind, patterns) = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("folder") => (Text::RecPath, "folder", ""),
        Some("video") => (
            Text::OpenVideo,
            lang.text(Text::VideoFiles),
            "*.mp4;*.m4v;*.mov;*.wmv;*.avi;*.mkv;*.webm;*.mpg;*.mpeg;*.ts;*.mts;*.m2ts;*.flv;*.ogv;*.mxf;*.vob;*.3gp",
        ),
        Some("weights") => (Text::ImportNgu, "madVR NGU ZIP", "*.zip"),
        Some("pairing") => (Text::ImportConsole, "chiaki-ng", "*.ini;*.conf"),
        _ => return 1,
    };
    match show_picker(parent, lang, title, kind, patterns) {
        Ok(Some(path)) => {
            let bytes: Vec<u8> = path.as_os_str().encode_wide().flat_map(u16::to_le_bytes).collect();
            let mut out = std::io::stdout().lock();
            if out.write_all(&bytes).and_then(|()| out.flush()).is_ok() { 0 } else { 2 }
        }
        Ok(None) => 0,
        Err(_) => 3,
    }
}

fn show_picker(parent: HWND, language: Language, title: Text, kind: &str, patterns: &str) -> Result<Option<PathBuf>> {
    if title == Text::RecPath {
        use windows::Win32::{System::Com::*, UI::Shell::*};
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dlg.SetOptions(dlg.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_PICKFOLDERS | FOS_DONTADDTORECENT)?;
            let caption = wide(language.text(title));
            dlg.SetTitle(PCWSTR(caption.as_ptr()))?;
            if let Err(e) = dlg.Show(Some(parent)) {
                if e.code() == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() {
                    return Ok(None);
                }
                return Err(e);
            }
            let path = dlg.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let value = OsString::from_wide(path.as_wide());
            CoTaskMemFree(Some(path.0.cast()));
            return Ok(Some(value.into()));
        }
    }
    let title = wide(language.text(title));
    let filter: Vec<u16> = [kind, patterns, language.text(Text::AllFiles), "*.*", ""]
        .into_iter()
        .flat_map(|text| text.encode_utf16().chain(Some(0)))
        .collect();
    let mut path = vec![0; 32_768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: parent,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(path.as_mut_ptr()),
        nMaxFile: path.len() as u32,
        Flags: OFN_EXPLORER
            | OFN_ENABLESIZING
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR
            | OFN_DONTADDTORECENT,
        ..Default::default()
    };
    unsafe {
        let selected = GetOpenFileNameW(&mut dialog);
        if selected.as_bool() {
            let length = path.iter().position(|&code| code == 0).unwrap_or(path.len());
            return Ok(Some(PathBuf::from(OsString::from_wide(&path[..length]))));
        }
        let error = CommDlgExtendedError();
        if error.0 == 0 { Ok(None) } else { Err(Error::new(E_FAIL, format!("Open file dialog ({:#x}).", error.0))) }
    }
}
