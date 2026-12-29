// Synchronous native dialog. Win32 handles modality and keyboard navigation,
// while the window, labels and buttons use the same skin as the toolbar.
namespace {
struct ResetDialog {
    LPCWSTR title, question, detail, ok, cancel;
    Skin skin;
    HWND icon{}, heading{}, note{}, accept{}, dismiss{};

    void layout(HWND window, const RECT* suggested = nullptr) {
        const HWND owner = GetWindow(window, GW_OWNER);
        auto* parent = state<Skin>(GetAncestor(owner, GA_ROOTOWNER), hostProc);
        if (!parent) return;
        const UINT dpi = GetDpiForWindow(window);
        applyWindowTheme(window, skin, darkAppearance(parent->appearance), parent->theme, dpi, parent->face.c_str());
        SendMessageW(heading, WM_SETFONT, WPARAM(skin.title), FALSE);
        SendMessageW(note, WM_SETFONT, WPARAM(skin.normal), FALSE);
        const auto px = [&](int n) { return skin.px(n); };
        const int pad = px(20), glyph = px(40), left = pad + glyph + px(14);
        RECT anchor{}, border{};
        if (suggested) anchor = *suggested;
        else GetWindowRect(owner, &anchor);
        MONITORINFO monitor{sizeof(monitor)};
        GetMonitorInfoW(MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST), &monitor);
        const auto work = monitor.rcWork;
        AdjustWindowRectExForDpi(&border, GetWindowLongW(window, GWL_STYLE), FALSE,
                                 GetWindowLongW(window, GWL_EXSTYLE), dpi);
        const int frame = border.right - border.left;
        const int limit = std::min(px(452), int(work.right - work.left) - frame - px(16));
        const HDC dc = GetDC(window);
        auto measure = [&](HFONT font, LPCWSTR value, int width) {
            RECT r{0, 0, width, 0};
            auto old = SelectObject(dc, font);
            DrawTextW(dc, value, -1, &r, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL);
            SelectObject(dc, old);
            return r;
        };
        const int maxText = limit - left - pad;
        const auto q = measure(skin.title, question, maxText);
        const auto info = measure(skin.normal, detail, maxText);
        ReleaseDC(window, dc);
        const int width = std::min(limit, std::max(px(328), left + int(std::max(q.right, info.right)) + pad + px(4)));
        const int noteY = pad + q.bottom + px(5);
        const int buttonsY = std::max(pad + glyph, noteY + int(info.bottom)) + px(24);
        const int buttonW = px(96), buttonH = px(36);
        const int w = width + frame;
        const int h = buttonsY + buttonH + pad + border.bottom - border.top;
        int x = suggested ? anchor.left : (anchor.left + anchor.right - w) / 2;
        int y = suggested ? anchor.top : (anchor.top + anchor.bottom - h) / 2;
        x = std::max(int(work.left), std::min(x, int(work.right) - w));
        y = std::max(int(work.top), std::min(y, int(work.bottom) - h));
        SetWindowPos(window, nullptr, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        MoveWindow(icon, pad, pad + px(2), glyph, glyph, FALSE);
        MoveWindow(heading, left, pad, width - left - pad, q.bottom + 1, FALSE);
        MoveWindow(note, left, noteY, width - left - pad, info.bottom + 1, FALSE);
        MoveWindow(accept, width - pad - (cancel ? 2 * buttonW + px(8) : buttonW), buttonsY, buttonW, buttonH, FALSE);
        MoveWindow(dismiss, width - pad - buttonW, buttonsY, buttonW, buttonH, FALSE);
        RedrawWindow(window, nullptr, nullptr, RDW_ERASE | RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_FRAME);
    }
};

INT_PTR CALLBACK resetProc(HWND w, UINT msg, WPARAM wp, LPARAM lp) {
    auto* d = reinterpret_cast<ResetDialog*>(GetWindowLongPtrW(w, DWLP_USER));
    if (msg == WM_INITDIALOG) {
        d = reinterpret_cast<ResetDialog*>(lp);
        SetWindowLongPtrW(w, DWLP_USER, lp);
        SetDialogDpiChangeBehavior(w, DDC_DISABLE_ALL, DDC_DISABLE_ALL);
        SetWindowTextW(w, d->title);
        d->icon = dialogChild(w, L"STATIC", SS_OWNERDRAW, 100);
        d->heading = dialogChild(w, L"STATIC", SS_LEFT | SS_NOPREFIX, 101, 0, d->question);
        d->note = dialogChild(w, L"STATIC", SS_LEFT | SS_NOPREFIX, 102, 0, d->detail);
        const DWORD button = WS_TABSTOP | BS_OWNERDRAW | BS_NOTIFY;
        d->accept = dialogChild(w, L"BUTTON", button, IDOK, 0, d->ok);
        d->dismiss = dialogChild(w, L"BUTTON", button, IDCANCEL, 0, d->cancel);
        d->layout(w);
        if (!d->heading || !d->note || !styleControl(d->accept, &d->skin, Apply, 0)
            || !styleControl(d->dismiss, &d->skin, Action, 0)) {
            EndDialog(w, IDCANCEL);
            return TRUE;
        }
        if (!d->cancel) ShowWindow(d->dismiss, SW_HIDE);
        SetFocus(d->cancel ? d->dismiss : d->accept);
        return FALSE;
    }
    if (!d) return FALSE;
    const auto& s = d->skin;
    if (msg == WM_DRAWITEM && wp == 100) {
        const auto& item = *reinterpret_cast<DRAWITEMSTRUCT*>(lp);
        fill(item.hDC, item.rcItem, s.p.surface);
        roundBox(item.hDC, item.rcItem, s.px(10), s.p.tint);
        text(item.hDC, item.rcItem, s.navIcon, s.p.accent, d->cancel ? L"\xe777" : L"\xe7ba", DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        return TRUE;
    }
    if (msg == WM_CTLCOLORDLG || msg == WM_CTLCOLORSTATIC) {
        const HDC dc = reinterpret_cast<HDC>(wp);
        SetTextColor(dc, reinterpret_cast<HWND>(lp) == d->note ? s.p.muted : s.p.ink);
        SetBkColor(dc, s.p.surface);
        SetDCBrushColor(dc, s.p.surface);
        return reinterpret_cast<INT_PTR>(GetStockObject(DC_BRUSH));
    }
    if (msg == WM_DPICHANGED) {
        d->layout(w, reinterpret_cast<RECT*>(lp));
        return TRUE;
    }
    if (msg == WM_SETTINGCHANGE) {
        RECT current{};
        GetWindowRect(w, &current);
        d->layout(w, &current);
        return TRUE;
    }
    if (msg == WM_CLOSE) {
        EndDialog(w, IDCANCEL);
        return TRUE;
    }
    if (msg == WM_COMMAND && (LOWORD(wp) == IDOK || LOWORD(wp) == IDCANCEL)) {
        if (HIWORD(wp) == BN_SETFOCUS) SendMessageW(w, DM_SETDEFID, LOWORD(wp), 0);
        if (HIWORD(wp) == BN_CLICKED) EndDialog(w, LOWORD(wp));
        return TRUE;
    }
    return FALSE;
}
}

extern "C" int hal_ui_confirm_reset(HWND owner, LPCWSTR title, LPCWSTR question, LPCWSTR detail,
                                   LPCWSTR ok, LPCWSTR cancel) {
    const auto* parent = state<Skin>(owner, hostProc);
    const auto settings = settingsWindow(owner);
    if (!parent || (cancel && !settings)) return 0;
    ResetDialog dialog{title, question, detail, ok, cancel};
    const bool enabled = IsWindowEnabled(owner) != FALSE;
    if (enabled && settings) EnableWindow(owner, FALSE);
    const auto result = DialogBoxIndirectParamW(GetModuleHandleW(nullptr), &dialogForm.dialog, settings ? settings : owner,
                                                resetProc, reinterpret_cast<LPARAM>(&dialog));
    if (enabled && settings) EnableWindow(owner, TRUE);
    if (dialog.skin.night != parent->night) PostMessageW(owner, WM_THEMECHANGED, 0, 0);
    return result == IDOK;
}
