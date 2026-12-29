// Included by ui.cpp so the modeless dialog can share the dashboard and
// button painters. It owns its fonts because it can move to another monitor.
namespace {
constexpr wchar_t settingsProperty[] = L"Halcyon.Settings";
constexpr UINT restoreDefaults = WM_APP + 2; // WM_RESTORE_DEFAULTS in ui.rs
constexpr UINT changeMode = WM_APP + 3, changeTheme = WM_APP + 4;
constexpr int firstCategory = 120, firstMode = 130, firstTheme = 140;
enum Page { RecordingPage, HardwarePage, InterfacePage, RestorePage, AboutPage, PageCount };
// The label array is assembled in dialog.rs.
enum SettingsLabels { Title, RecordingPath, Restore, Close, ModeLabel, ThemeLabel, Modes, Themes = Modes + 3,
                      Headings = Themes + ThemeCount, TabLabels = Headings + PageCount, GpuTitle = TabLabels + PageCount,
                      GpuStatus, GpuHint, CodecTitle, CodecList, GpuOptions };
constexpr wchar_t categoryIcons[]{0xe7c8, 0xe950, 0xe790, 0xe777, 0xe946};
constexpr wchar_t modeIcons[]{0xe7f4, 0xe706, 0xe708};
struct AboutCard { LPCWSTR heading, body; }; // dialog.rs, two versions then three credit groups
struct SettingsText { LPCWSTR const* labels; const AboutCard* cards; int count, selected; };

struct SettingsDialog {
    HWND window, body{}, close{}, notices{};
    HWND categories[PageCount]{}, heading{}, pathLabel{}, restore{};
    HWND record[9]{}, captions[9]{}, path{}, browse{}, openDir{}, repair{}, recHint{};
    HWND modeLabel{}, themeLabel{}, modes[3]{}, themes[ThemeCount]{};
    HWND gpuTitle{}, gpuChoice{}, gpuStatus{}, gpuHint{}, codecTitle{}, codecList{}, codecRule{};
    int page = 0, rail = 0;
    std::wstring names[PageCount];
    Skin skin;
    HFONT number{};
    int wheelRemainder = 0;
    struct ThumbDrag {
        int startY, startPos, travel, limit;
    } drag{};
    struct Version { HWND control{}; std::wstring name, value; };
    struct Group { HWND heading{}, editor{}; RECT box{}; };
    Version versions[2];
    Group groups[3];

    explicit SettingsDialog(HWND w) : window(w) {}
    ~SettingsDialog() { if (number) DeleteObject(number); }

    void select(int index) {
        page = index;
        for (int i = 0; i < PageCount; ++i)
            SendMessageW(categories[i], BM_SETCHECK, i == page ? BST_CHECKED : BST_UNCHECKED, 0);
        if (auto item = state<Item>(heading, itemProc)) item->glyph = categoryIcons[page];
        SetWindowTextW(heading, names[page].c_str());
        auto show = [](HWND child, bool visible) { ShowWindow(child, visible ? SW_SHOWNA : SW_HIDE); };
        for (auto w : {pathLabel, path, browse, openDir, repair, recHint}) show(w, page == RecordingPage);
        for (auto w : record) show(w, page == RecordingPage);
        for (auto w : captions) show(w, page == RecordingPage);
        for (auto w : {gpuTitle, gpuChoice, gpuStatus, codecTitle, codecList, codecRule}) show(w, page == HardwarePage);
        show(gpuHint, page == HardwarePage && GetWindowTextLengthW(gpuHint));
        show(modeLabel, page == InterfacePage);
        show(themeLabel, page == InterfacePage);
        for (auto w : modes) show(w, page == InterfacePage);
        for (auto w : themes) show(w, page == InterfacePage);
        show(restore, page == RestorePage);
        for (auto& version : versions) show(version.control, page == AboutPage);
        show(body, page == AboutPage);
        show(notices, page == AboutPage);
    }

    void syncOptions(const Skin& parent) {
        for (int i=0; i<3; ++i)
            SendMessageW(modes[i], BM_SETCHECK, unsigned(i)==parent.appearance ? BST_CHECKED : BST_UNCHECKED, 0);
        for (int i=0; i<ThemeCount; ++i)
            SendMessageW(themes[i], BM_SETCHECK, i==int(parent.theme) ? BST_CHECKED : BST_UNCHECKED, 0);
    }

    void translate(const SettingsText& text) {
        const auto* labels = text.labels;
        SetWindowTextW(window, (std::wstring(labels[0]) + L" \u00b7 Halcyon-Vision").c_str());
        for (int i = 0; i < PageCount; ++i) {
            names[i] = labels[Headings + i];
            SetWindowTextW(categories[i], labels[TabLabels + i]);
        }
        SetWindowTextW(gpuTitle, labels[GpuTitle]);
        SetWindowTextW(gpuStatus, labels[GpuStatus]);
        SetWindowTextW(gpuHint, labels[GpuHint]);
        SetWindowTextW(codecTitle,labels[CodecTitle]);
        if (contents(codecList,Note)!=labels[CodecList]) SetWindowTextW(codecList,labels[CodecList]);
        SendMessageW(gpuChoice, CB_RESETCONTENT, 0, 0);
        for (int i = 0; i < text.count; ++i)
            SendMessageW(gpuChoice, CB_ADDSTRING, 0, reinterpret_cast<LPARAM>(labels[GpuOptions+i]));
        SendMessageW(gpuChoice, CB_SETCURSEL, text.selected, 0);
        SetWindowTextW(pathLabel, labels[RecordingPath]);
        SetWindowTextW(restore, labels[Restore]);
        SetWindowTextW(close, labels[Close]);
        SetWindowTextW(modeLabel, labels[ModeLabel]);
        SetWindowTextW(themeLabel, labels[ThemeLabel]);
        for (int i=0; i<3; ++i) SetWindowTextW(modes[i], labels[Modes+i]);
        for (int i=0; i<ThemeCount; ++i) SetWindowTextW(themes[i], labels[Themes+i]);
        const auto* card = text.cards;
        for (auto& v : versions) {
            v.name = card->heading;
            v.value = card->body;
            SetWindowTextW(v.control, (v.name + L" " + v.value).c_str());
            ++card;
        }
        for (auto& g : groups) {
            SetWindowTextW(g.heading, card->heading);
            SetWindowTextW(g.editor, card->body);
            ++card;
        }
        select(page);
    }

    void drawVersion(const DRAWITEMSTRUCT& item) const {
        const auto& v = versions[item.CtlID - 101];
        const auto dc = item.hDC;
        RECT r = item.rcItem;
        fill(dc, r, skin.p.surface);
        paintCard(dc, r, skin);
        const UINT center = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
        const int mid = skin.px(33);
        text(dc, {0, skin.px(7), r.right, mid}, skin.bold, skin.p.ink, v.name.c_str(), center);
        text(dc, {0, mid - skin.px(3), r.right, r.bottom - skin.px(6)}, number, skin.p.accent, v.value.c_str(), center);
    }

    int measureGroups(int width) {
        auto dc = GetDC(body);
        auto old = SelectObject(dc, skin.captionFont);
        TEXTMETRICW metrics{};
        GetTextMetricsW(dc, &metrics);
        SelectObject(dc, old);
        ReleaseDC(body, dc);
        int top = 0;
        // Let each read-only edit do its own word wrapping, including fallback
        // fonts. Keep the entire selection visible within the scrolling page.
        for (auto& g : groups) {
            const int inset = skin.px(14);
            SendMessageW(g.heading, WM_SETFONT, WPARAM(skin.bold), FALSE);
            SendMessageW(g.editor, WM_SETFONT, WPARAM(skin.captionFont), FALSE);
            SendMessageW(g.editor, EM_SETMARGINS, EC_LEFTMARGIN | EC_RIGHTMARGIN, 0);
            MoveWindow(g.editor, inset, top, width - 2 * inset, skin.px(240), FALSE);
            const int lines = int(SendMessageW(g.editor, EM_GETLINECOUNT, 0, 0));
            g.box = {0, top, width, top + skin.px(38) + lines * metrics.tmHeight + skin.px(13)};
            top = g.box.bottom + skin.px(10);
        }
        return groups[2].box.bottom;
    }

    void positionGroups() {
        const int offset = GetScrollPos(body, SB_VERT);
        // Leave the old frame intact until the cards and all six children
        // can be repainted together at the new offset.
        constexpr UINT flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW | SWP_NOCOPYBITS;
        for (auto& g : groups) {
            const int left = skin.px(14), top = g.box.top - offset;
            SetWindowPos(g.heading, nullptr, skin.px(38), top + skin.px(6), g.box.right - skin.px(52), skin.px(28), flags);
            SetWindowPos(g.editor, nullptr, left, top + skin.px(38), g.box.right - 2 * left,
                         g.box.bottom - g.box.top - skin.px(38) - skin.px(11), flags);
        }
        RedrawWindow(body, nullptr, nullptr, RDW_INVALIDATE | RDW_ALLCHILDREN);
    }

    void layout(bool center = false, const RECT* suggested = nullptr) {
        const auto owner = GetWindow(window, GW_OWNER);
        const auto* parent = state<Skin>(owner, hostProc);
        if (!parent) return;
        const auto dpi = GetDpiForWindow(window);
        // Match the player's reduced layout scale on small desktops. Keep the
        // caption and frame at the native DPI when moving between displays.
        const int layoutDpi = dpi == GetDpiForWindow(owner) ? parent->dpi : int(dpi);
        if (applyWindowTheme(window, skin, parent->night, parent->theme, layoutDpi, parent->face.c_str())) {
            if (number) DeleteObject(number);
            number = CreateFontW(-skin.px(32), 0, 0, 0, FW_SEMIBOLD, 0, 0, 0, DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");
            SetWindowTheme(body, skin.night ? L"DarkMode_Explorer" : L"Explorer", nullptr);
        }
        RECT anchor{};
        GetWindowRect(center ? owner : window, &anchor);
        if (suggested) anchor = *suggested;
        MONITORINFO monitor{sizeof(monitor)};
        GetMonitorInfoW(MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST), &monitor);
        const auto work = monitor.rcWork;
        const auto px = [&](int n) { return skin.px(n); };
        RECT frame{};
        AdjustWindowRectExForDpi(&frame, GetWindowLongW(window, GWL_STYLE), FALSE,
                                GetWindowLongW(window, GWL_EXSTYLE), dpi);
        const int borderX = frame.right - frame.left, borderY = frame.bottom - frame.top;
        const int pad = px(18), gap = px(10), header = px(82), footer = px(66);
        const int width = std::min(px(660), int(work.right - work.left) - borderX - px(20));
        const int height = std::min(px(464), int(work.bottom - work.top) - borderY - px(20));
        // Use the same rounding as the player navigation in ui/layout.rs.
        rail = px(92);
        const int left = rail + pad;
        const int inner = width - left - pad, half = (inner - gap) / 2;
        const int top = px(68), start = top + header + gap, available = height - start - footer;
        int content = measureGroups(inner);
        if (content > available) content = measureGroups(inner - GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) - px(4));
        const int w = width + borderX, h = height + borderY;
        int x = center ? (anchor.left + anchor.right - w) / 2 : anchor.left;
        int y = center ? (anchor.top + anchor.bottom - h) / 2 : anchor.top;
        x = std::max(int(work.left), std::min(x, int(work.right) - w));
        y = std::max(int(work.top), std::min(y, int(work.bottom) - h));
        SetWindowPos(window, nullptr, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        const int inset = px(8);
        const int tabHeight = std::min(px(72), (height - 2 * px(12) - (PageCount-1) * inset) / PageCount);
        for (int i = 0; i < PageCount; ++i)
            MoveWindow(categories[i], inset, px(12) + (inset + tabHeight) * i, rail - 2 * inset, tabHeight, FALSE);
        MoveWindow(heading, left, px(9), inner, px(36), FALSE);
        const int row=std::min(px(68),(height-footer-top-px(46))/4);
        const int col=(inner-2*gap)/3;
        const int field=std::min(px(34),row-px(26));
        const int labelH=row-field-px(6);
        MoveWindow(pathLabel,left,top,inner,labelH,FALSE);
        MoveWindow(path,left,top+labelH,inner-px(210)-2*gap,field,FALSE);
        MoveWindow(browse,left+inner-px(210)-gap,top+labelH,px(86),field,FALSE);
        MoveWindow(openDir,left+inner-px(124),top+labelH,px(124),field,FALSE);
        for (int i=0; i<9; ++i) {
            const int cx=left+(col+gap)*(i%3), cy=top+row*(1+i/3);
            MoveWindow(captions[i],cx,cy,col,labelH,FALSE);
            if (i!=2) {
                SendMessageW(record[i],CB_SETITEMHEIGHT,-1,field-px(5));
                SendMessageW(record[i],CB_SETITEMHEIGHT,0,px(30));
            }
            MoveWindow(record[i],cx,cy+labelH,col,i==2 ? field : px(238),FALSE);
        }
        MoveWindow(recHint,left,top+4*row,inner,height-footer-top-4*row,FALSE);
        MoveWindow(repair,left,height-px(51),inner-px(145),px(36),FALSE);
        MoveWindow(gpuTitle, left, top, inner, px(24), FALSE);
        SendMessageW(gpuChoice, CB_SETITEMHEIGHT, -1, px(32));
        SendMessageW(gpuChoice, CB_SETITEMHEIGHT, 0, px(32));
        MoveWindow(gpuChoice, left, top+px(32), inner, px(224), FALSE);
        MoveWindow(gpuStatus, left, top+px(82), inner, px(28), FALSE);
        MoveWindow(gpuHint, left, top+px(114), inner, px(28), FALSE);
        const int codecs=top+px(GetWindowTextLengthW(gpuHint) ? 150 : 124);
        MoveWindow(codecRule,left,codecs,inner,px(1),FALSE);
        MoveWindow(codecTitle,left,codecs+px(14),inner,px(24),FALSE);
        SendMessageW(codecList,WM_SETFONT,WPARAM(skin.captionFont),FALSE);
        SendMessageW(codecList,EM_SETMARGINS,EC_LEFTMARGIN|EC_RIGHTMARGIN,0);
        const int listHeight = std::max(px(32),height-footer-codecs-px(53));
        MoveWindow(codecList,left,codecs+px(49),inner,listHeight,FALSE);
        // Keep the scrollbar out of the way when the complete list fits.
        const int lineHeight = HintLayer::measure(skin.captionFont, L"Ag", inner).cy;
        ShowScrollBar(codecList, SB_VERT, SendMessageW(codecList, EM_GETLINECOUNT, 0, 0) * lineHeight > listHeight);
        MoveWindow(modeLabel, left, top, inner, px(24), FALSE);
        for (int i=0; i<3; ++i) {
            int x = (inner + inset) * i / 3;
            int right = (inner + inset) * (i+1) / 3 - inset;
            MoveWindow(modes[i], left+x, top+px(32), right-x, px(36), FALSE);
        }
        MoveWindow(themeLabel, left, top+px(92), inner, px(24), FALSE);
        const int tileTop = top+px(124);
        const int tileHeight = std::min(px(82), (height - footer - tileTop - gap) / 2);
        for (int i=0; i<ThemeCount; ++i) {
            const int x = i%2 ? half+gap : 0;
            MoveWindow(themes[i], left+x, tileTop+(i/2)*(tileHeight+gap),
                       x ? inner-x : half, tileHeight, FALSE);
        }
        syncOptions(*parent);
        MoveWindow(restore, left, top, std::min(inner, px(316)), px(36), FALSE);
        MoveWindow(versions[0].control, left, top, half, header, FALSE);
        MoveWindow(versions[1].control, left + half + gap, top, inner - half - gap, header, FALSE);
        MoveWindow(body, left, start, inner, available, FALSE);
        SCROLLINFO scroll{sizeof(scroll), SIF_RANGE | SIF_PAGE, 0, content - 1, UINT(available)};
        SetScrollInfo(body, SB_VERT, &scroll, TRUE);
        positionGroups();
        MoveWindow(notices, left, height - footer + px(18), inner - px(118), px(28), FALSE);
        MoveWindow(close, width - pad - px(104), height - footer + px(14), px(104), px(36), FALSE);
        RedrawWindow(window, nullptr, nullptr, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
    }
};

LRESULT CALLBACK aboutBody(HWND w, UINT msg, WPARAM wp, LPARAM lp, UINT_PTR id, DWORD_PTR ref) {
    auto& d = *reinterpret_cast<SettingsDialog*>(ref);
    auto& s = d.skin;
    if (msg == WM_NCDESTROY) RemoveWindowSubclass(w, aboutBody, id);
    // STATIC with SS_NOTIFY reports HTCLIENT over the native scrollbar too.
    // Preserve its client behavior but route the non-client strip to the bar.
    if (msg == WM_NCHITTEST && DefWindowProcW(w, msg, wp, lp) == HTVSCROLL) return HTVSCROLL;
    if ((msg == WM_NCLBUTTONDOWN || msg == WM_NCLBUTTONDBLCLK) && wp == HTVSCROLL) {
        SCROLLBARINFO bar{sizeof(bar)};
        SCROLLINFO info{sizeof(info), SIF_RANGE | SIF_PAGE | SIF_POS};
        const int y = short(HIWORD(lp));
        if (GetScrollBarInfo(w, OBJID_VSCROLL, &bar) && GetScrollInfo(w, SB_VERT, &info)
            && y >= bar.rcScrollBar.top + bar.xyThumbTop && y < bar.rcScrollBar.top + bar.xyThumbBottom) {
            const int travel = bar.rcScrollBar.bottom - bar.rcScrollBar.top - 2 * bar.dxyLineButton
                             - (bar.xyThumbBottom - bar.xyThumbTop);
            const int limit = info.nMax - int(info.nPage) + 1;
            if (travel > 0 && limit > 0) {
                SetFocus(w);
                SetCapture(w);
                if (GetCapture() == w) d.drag = {y, info.nPos, travel, limit};
                return 0;
            }
        }
        return DefWindowProcW(w, msg, wp, lp);
    }
    if (d.drag.travel && (msg == WM_MOUSEMOVE || msg == WM_LBUTTONUP)) {
        POINT p{0, short(HIWORD(lp))};
        ClientToScreen(w, &p);
        const int pos = std::clamp(d.drag.startPos + MulDiv(p.y - d.drag.startY, d.drag.limit, d.drag.travel), 0, d.drag.limit);
        if (GetScrollPos(w, SB_VERT) != pos) {
            SetScrollPos(w, SB_VERT, pos, TRUE);
            d.positionGroups();
        }
        if (msg == WM_LBUTTONUP) {
            d.drag = {};
            if (GetCapture() == w) ReleaseCapture();
        }
        return 0;
    }
    if (msg == WM_CAPTURECHANGED || msg == WM_CANCELMODE || msg == WM_NCDESTROY) d.drag = {};
    if (msg == WM_ERASEBKGND) return 1;
    if (msg == WM_CTLCOLORSTATIC) {
        auto dc = reinterpret_cast<HDC>(wp);
        SetTextColor(dc, s.p.ink);
        SetBkColor(dc, cardSurface(s));
        SetDCBrushColor(dc, cardSurface(s));
        return reinterpret_cast<LRESULT>(GetStockObject(DC_BRUSH));
    }
    if (msg == WM_PAINT || msg == WM_PRINTCLIENT) {
        PAINTSTRUCT ps{};
        auto dc = msg == WM_PAINT ? BeginPaint(w, &ps) : reinterpret_cast<HDC>(wp);
        RECT area{};
        GetClientRect(w, &area);
        fill(dc, area, s.p.surface);
        const wchar_t icons[]{0xe943, 0xe8a5, 0xeb51};
        int i = 0;
        for (const auto& g : d.groups) {
            auto r = g.box;
            OffsetRect(&r, 0, -GetScrollPos(w, SB_VERT));
            paintCard(dc, r, s);
            const wchar_t glyph[]{icons[i++], 0};
            text(dc, {s.px(12), r.top + s.px(6), s.px(32), r.top + s.px(34)}, s.icon,
                 s.p.accent, glyph, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        }
        if (msg == WM_PAINT) EndPaint(w, &ps);
        return 0;
    }
    if (msg == WM_COMMAND && HIWORD(wp) == EN_SETFOCUS) {
        RECT page{};
        GetClientRect(w, &page);
        const int pos = GetScrollPos(w, SB_VERT);
        for (const auto& g : d.groups) if (g.editor == reinterpret_cast<HWND>(lp)) {
            if (g.box.top < pos || g.box.bottom > pos + page.bottom) {
                SetScrollPos(w, SB_VERT, g.box.top, TRUE);
                if (GetScrollPos(w, SB_VERT) != pos) d.positionGroups();
            }
        }
    }
    LRESULT result{};
    if (scrollInput(w, msg, wp, s, d.wheelRemainder, result, [&d] { d.positionGroups(); })) return result;
    return DefSubclassProc(w, msg, wp, lp);
}

INT_PTR CALLBACK settingsProc(HWND w, UINT msg, WPARAM wp, LPARAM lp) {
    auto* d = reinterpret_cast<SettingsDialog*>(GetWindowLongPtrW(w, DWLP_USER));
    if (msg == WM_INITDIALOG) {
        d = new SettingsDialog(w);
        SetWindowLongPtrW(w, DWLP_USER, reinterpret_cast<LONG_PTR>(d));
        SetDialogDpiChangeBehavior(w, DDC_DISABLE_ALL, DDC_DISABLE_ALL);
        for (int i = 0; i < PageCount; ++i)
            d->categories[i] = dialogChild(w, L"BUTTON", WS_TABSTOP | BS_OWNERDRAW, firstCategory + i);
        d->heading = dialogChild(w, L"STATIC", SS_OWNERDRAW, 105);
        d->pathLabel = dialogChild(w,L"STATIC",SS_OWNERDRAW,106);
        d->path=dialogChild(w,L"EDIT",ES_READONLY|ES_AUTOHSCROLL,180);
        d->browse=dialogChild(w,L"BUTTON",WS_TABSTOP|BS_OWNERDRAW,181);
        d->openDir=dialogChild(w,L"BUTTON",WS_TABSTOP|BS_OWNERDRAW,182);
        d->repair=dialogChild(w,L"BUTTON",WS_TABSTOP|BS_OWNERDRAW,183);
        d->recHint=dialogChild(w,L"STATIC",SS_OWNERDRAW,184);
        for (int i=0;i<9;++i) {
            d->captions[i]=dialogChild(w,L"STATIC",SS_OWNERDRAW,170+i);
            d->record[i]=i==2 ? dialogChild(w,L"EDIT",WS_TABSTOP|ES_CENTER|ES_AUTOHSCROLL,160+i)
                : dialogChild(w,L"COMBOBOX",WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST|CBS_HASSTRINGS|CBS_OWNERDRAWFIXED|CBS_NOINTEGRALHEIGHT,160+i);
        }
        SendMessageW(d->record[2],EM_SETLIMITTEXT,8,0);
        d->gpuTitle = dialogChild(w, L"STATIC", SS_OWNERDRAW, 116);
        d->gpuChoice = dialogChild(w, L"COMBOBOX", WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST | CBS_HASSTRINGS | CBS_OWNERDRAWFIXED | CBS_NOINTEGRALHEIGHT, 117);
        d->gpuStatus = dialogChild(w, L"STATIC", SS_OWNERDRAW, 118);
        d->gpuHint = dialogChild(w, L"STATIC", SS_OWNERDRAW, 119);
        d->codecTitle = dialogChild(w,L"STATIC",SS_OWNERDRAW,150);
        d->codecList = dialogChild(w,L"EDIT",WS_TABSTOP|ES_MULTILINE|ES_READONLY|ES_AUTOVSCROLL|WS_VSCROLL,151);
        d->codecRule = dialogChild(w,L"STATIC",SS_OWNERDRAW,152);
        d->restore = dialogChild(w, L"BUTTON", WS_TABSTOP | BS_OWNERDRAW, 107);
        d->modeLabel = dialogChild(w, L"STATIC", SS_OWNERDRAW, 108);
        d->themeLabel = dialogChild(w, L"STATIC", SS_OWNERDRAW, 109);
        for (int i=0; i<3; ++i) d->modes[i] = dialogChild(w, L"BUTTON", WS_TABSTOP | BS_OWNERDRAW, firstMode+i);
        for (int i=0; i<ThemeCount; ++i) d->themes[i] = dialogChild(w, L"BUTTON", WS_TABSTOP | BS_OWNERDRAW, firstTheme+i);
        for (int i = 0; i < 2; ++i) d->versions[i].control = dialogChild(w, L"STATIC", SS_OWNERDRAW, 101 + i);
        d->body = dialogChild(w, L"STATIC", WS_CLIPCHILDREN | WS_VSCROLL | SS_NOTIFY, 103, WS_EX_CONTROLPARENT);
        SetWindowSubclass(d->body, aboutBody, 1, reinterpret_cast<DWORD_PTR>(d));
        int id = 110;
        for (auto& g : d->groups) {
            g.heading = dialogChild(d->body, L"STATIC", SS_LEFT | SS_CENTERIMAGE | SS_NOPREFIX, id++);
            g.editor = dialogChild(d->body, L"EDIT", WS_TABSTOP | ES_READONLY | ES_MULTILINE, id++);
        }
        d->notices = dialogChild(w, L"STATIC", SS_OWNERDRAW, 104);
        SetWindowTextW(d->notices, L"THIRD_PARTY_NOTICES.md   \x00b7   licenses/");
        d->close = dialogChild(w, L"BUTTON", WS_TABSTOP | BS_OWNERDRAW, IDOK);
        d->translate(*reinterpret_cast<const SettingsText*>(lp));
        d->layout(true);
        for (int i = 0; i < PageCount; ++i) styleControl(d->categories[i], &d->skin, Tab, categoryIcons[i]);
        styleControl(d->pathLabel,&d->skin,Caption,0);
        styleControl(d->path,&d->skin,Number,0);
        styleControl(d->browse,&d->skin,Action,0);
        styleControl(d->openDir,&d->skin,Action,0);
        styleControl(d->repair,&d->skin,Action,0xe90f);
        styleControl(d->recHint,&d->skin,Note,0);
        for (int i=0;i<9;++i) {
            styleControl(d->captions[i],&d->skin,Caption,0);
            styleControl(d->record[i],&d->skin,i==2 ? Number : Choice,0);
        }
        styleControl(d->modeLabel, &d->skin, Section, 0);
        styleControl(d->gpuTitle, &d->skin, Section, 0);
        styleControl(d->gpuChoice, &d->skin, Choice, 0);
        styleControl(d->gpuStatus, &d->skin, Caption, 0);
        styleControl(d->gpuHint, &d->skin, Note, 0);
        styleControl(d->codecTitle,&d->skin,Section,0);
        styleControl(d->codecRule,&d->skin,Rule,0);
        styleControl(d->themeLabel, &d->skin, Section, 0);
        for (int i=0; i<3; ++i) styleControl(d->modes[i], &d->skin, Segment, modeIcons[i]);
        for (int i=0; i<ThemeCount; ++i) styleControl(d->themes[i], &d->skin, ThemePreview, i);
        if (auto parent = state<Skin>(GetWindow(w, GW_OWNER), hostProc)) d->syncOptions(*parent);
        styleControl(d->heading, &d->skin, Heading, categoryIcons[0]);
        styleControl(d->restore, &d->skin, Apply, 0xe777);
        styleControl(d->notices, &d->skin, Note, 0);
        styleControl(d->close, &d->skin, Action, 0);
        d->select(0);
        SetFocus(d->categories[0]);
        return FALSE;
    }
    if (!d) return FALSE;
    if (msg==WM_CTLCOLOREDIT || msg==WM_CTLCOLORLISTBOX || (msg==WM_CTLCOLORSTATIC &&
        (reinterpret_cast<HWND>(lp)==d->path || reinterpret_cast<HWND>(lp)==d->record[2]))) {
        auto dc=reinterpret_cast<HDC>(wp);
        const auto& p=d->skin.p;
        const bool enabled=IsWindowEnabled(reinterpret_cast<HWND>(lp));
        SetTextColor(dc,enabled ? p.ink : p.disabled);
        SetBkColor(dc,enabled ? p.field : p.disabledField);
        SetDCBrushColor(dc,enabled ? p.field : p.disabledField);
        return reinterpret_cast<INT_PTR>(GetStockObject(DC_BRUSH));
    }
    if (msg==WM_CTLCOLORSTATIC && reinterpret_cast<HWND>(lp)==d->codecList) {
        auto dc=reinterpret_cast<HDC>(wp);
        SetTextColor(dc,d->skin.p.ink);
        SetBkColor(dc,d->skin.p.surface);
        SetDCBrushColor(dc,d->skin.p.surface);
        return reinterpret_cast<INT_PTR>(GetStockObject(DC_BRUSH));
    }
    if (msg == WM_COMMAND && LOWORD(wp) == 117 && HIWORD(wp) == CBN_SELCHANGE && d->page == HardwarePage) {
        auto selected = SendMessageW(d->gpuChoice, CB_GETCURSEL, 0, 0);
        if (selected != CB_ERR) SendMessageW(GetWindow(w, GW_OWNER), WM_APP+5, selected, reinterpret_cast<LPARAM>(w));
        return TRUE;
    }
    if (msg==WM_COMMAND && d->page==RecordingPage) {
        const int id=LOWORD(wp), event=HIWORD(wp);
        if ((id>=181 && id<=183 && event==BN_CLICKED) ||
            (id==162 && event==EN_KILLFOCUS) ||
            (id>=160 && id<=168 && id!=162 && (event==CBN_SELENDOK ||
                (event==CBN_SELCHANGE && !SendMessageW(reinterpret_cast<HWND>(lp),CB_GETDROPPEDSTATE,0,0))))) {
            SendMessageW(GetWindow(w,GW_OWNER),WM_APP+6,id,reinterpret_cast<LPARAM>(w));
            return TRUE;
        }
    }
    if (msg == WM_DRAWITEM && (wp == 117 || (wp>=160 && wp<=168))) {
        const auto& item = *reinterpret_cast<DRAWITEMSTRUCT*>(lp);
        if (item.itemState & ODS_COMBOBOXEDIT) {
            InvalidateRect(item.hwndItem, nullptr, FALSE);
        } else if (item.itemID != UINT(-1)) {
            const auto& skin = d->skin;
            bool active = item.itemState & ODS_SELECTED;
            fill(item.hDC, item.rcItem, active ? skin.p.tint : skin.p.field);
            auto n = SendMessageW(item.hwndItem, CB_GETLBTEXTLEN, item.itemID, 0);
            if (n >= 0) {
                std::wstring label(size_t(n)+1, L'\0');
                SendMessageW(item.hwndItem, CB_GETLBTEXT, item.itemID, reinterpret_cast<LPARAM>(label.data()));
                auto box = item.rcItem;
                InflateRect(&box, -skin.px(10), 0);
                text(item.hDC, box, skin.normal, active ? skin.p.accent : skin.p.ink, label.c_str(), DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            }
        }
        return TRUE;
    }
    if (msg == WM_COMMAND && HIWORD(wp) == BN_CLICKED) {
        const int id = LOWORD(wp);
        if (id >= firstCategory && id < firstCategory + PageCount) {
            d->select(id - firstCategory);
            return TRUE;
        }
        if (d->page == InterfacePage && id >= firstMode && id < firstMode+3) {
            SendMessageW(GetWindow(w, GW_OWNER), changeMode, id-firstMode, reinterpret_cast<LPARAM>(w));
            return TRUE;
        }
        if (d->page == InterfacePage && id >= firstTheme && id < firstTheme+ThemeCount) {
            SendMessageW(GetWindow(w, GW_OWNER), changeTheme, id-firstTheme, reinterpret_cast<LPARAM>(w));
            return TRUE;
        }
        if (id == 107 && d->page == RestorePage) {
            SendMessageW(GetWindow(w, GW_OWNER), restoreDefaults, 0, reinterpret_cast<LPARAM>(w));
            return TRUE;
        }
    }
    if (msg == WM_DRAWITEM && (wp == 101 || wp == 102)) {
        d->drawVersion(*reinterpret_cast<const DRAWITEMSTRUCT*>(lp));
        return TRUE;
    }
    if (msg == WM_ERASEBKGND) {
        RECT area{};
        GetClientRect(w, &area);
        const auto dc = reinterpret_cast<HDC>(wp);
        const auto& s = d->skin;
        fill(dc, area, s.p.surface);
        fill(dc, {0, 0, d->rail, area.bottom}, s.p.rail);
        fill(dc, {d->rail, 0, d->rail + 1, area.bottom}, s.p.edge);
        fill(dc, {d->rail + s.px(18), s.px(52), area.right - s.px(18), s.px(52) + 1}, s.p.edge);
        return TRUE;
    }
    if (msg == WM_DPICHANGED) {
        d->layout(false, reinterpret_cast<RECT*>(lp));
        return TRUE;
    }
    if (msg == WM_CLOSE || (msg == WM_COMMAND && (LOWORD(wp) == IDOK || LOWORD(wp) == IDCANCEL))) {
        DestroyWindow(w);
        return TRUE;
    }
    if (msg == WM_NCDESTROY) {
        RemovePropW(GetWindow(w, GW_OWNER), settingsProperty);
        SetWindowLongPtrW(w, DWLP_USER, 0);
        delete d;
    }
    return FALSE;
}

HWND settingsWindow(HWND owner) { return static_cast<HWND>(GetPropW(owner, settingsProperty)); }

void refreshSettings(HWND owner) {
    if (auto window = settingsWindow(owner))
        reinterpret_cast<SettingsDialog*>(GetWindowLongPtrW(window, DWLP_USER))->layout();
}
}

extern "C" void hal_ui_settings(HWND owner, LPCWSTR const* strings, const AboutCard* cards, int count, int selected, int open) {
    const SettingsText labels{strings, cards, count, selected};
    if (auto existing = settingsWindow(owner)) {
        if (open) SetForegroundWindow(existing);
        else {
            auto* d = reinterpret_cast<SettingsDialog*>(GetWindowLongPtrW(existing, DWLP_USER));
            d->translate(labels);
            d->layout();
        }
        return;
    }
    if (!open) return;
    if (auto window = CreateDialogIndirectParamW(GetModuleHandleW(nullptr), &dialogForm.dialog, owner, settingsProc,
                                                 reinterpret_cast<LPARAM>(&labels))) {
        SetPropW(owner, settingsProperty, window);
        ShowWindow(window, SW_SHOW);
    }
}

extern "C" int hal_ui_settings_message(HWND owner, const MSG* message) {
    auto window = settingsWindow(owner);
    if (!window || GetAncestor(message->hwnd, GA_ROOT) != window) return FALSE;
    const auto key = message->wParam;
    auto* d = reinterpret_cast<SettingsDialog*>(GetWindowLongPtrW(window, DWLP_USER));
    const int index = GetDlgCtrlID(message->hwnd) - firstCategory;
    if (message->message == WM_KEYDOWN && index >= 0 && index < PageCount && (key == VK_UP || key == VK_DOWN)) {
        const int next = (index + (key == VK_UP ? PageCount-1 : 1)) % PageCount;
        d->select(next);
        SetFocus(d->categories[next]);
        return TRUE;
    }
    if (d->page == InterfacePage && message->message == WM_KEYDOWN) {
        const auto id = GetDlgCtrlID(message->hwnd);
        const bool mode = id >= firstMode && id < firstMode+3;
        const bool tile = id >= firstTheme && id < firstTheme+ThemeCount;
        const bool horizontal = key == VK_LEFT || key == VK_RIGHT;
        if ((horizontal && (tile || mode)) || (tile && (key == VK_UP || key == VK_DOWN))) {
            const int start = mode ? firstMode : firstTheme;
            const int next = mode ? (id - start + (key == VK_LEFT ? 2 : 1)) % 3
                                  : (id - start) ^ (horizontal ? 1 : 2);
            auto child = GetDlgItem(window, start+next);
            SetFocus(child);
            SendMessageW(child, BM_CLICK, 0, 0);
            return TRUE;
        }
    }
    if (d->page == AboutPage && (message->message == WM_MOUSEWHEEL || (message->message == WM_KEYDOWN &&
        (key == VK_PRIOR || key == VK_NEXT || key == VK_HOME || key == VK_END || key == VK_UP || key == VK_DOWN)
        && GetKeyState(VK_SHIFT) >= 0 && GetKeyState(VK_CONTROL) >= 0))) {
        SendDlgItemMessageW(window, 103, message->message, key, message->lParam);
        return TRUE;
    }
    auto event = *message;
    return IsDialogMessageW(window, &event);
}
