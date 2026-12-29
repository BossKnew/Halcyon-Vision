#pragma once
#include "hint_layer.h"

// A native combo may hold mouse capture on its popup list. Track the row under
// the pointer, not the keyboard highlight or the last committed selection.
class HoverHelp {
    struct Entry {
        HWND control, caption, list;
        int row;
        std::wstring text;
    };
    std::vector<Entry> entries;
    HWND popup = nullptr;
    HWND warning = nullptr;
    size_t active = SIZE_MAX;
    ULONGLONG since = 0;
    bool tracking = false;
    bool visible = false;
    bool on_list = false;

    void hide() {
        if (visible && IsWindow(popup)) ShowWindow(popup, SW_HIDE);
        visible = false;
        active = SIZE_MAX;
    }

public:
    // Separating placement from the window permits testing monitor edges
    // without moving the user's pointer or activating a drop-down.
    static RECT placement(RECT area, RECT list, POINT cursor, int dpi, HFONT font, const wchar_t* value,
                          bool warningText = false) {
        const auto px = [dpi](int n) { return MulDiv(n, dpi, 96); };
        const int pad = px(10);
        const bool beside = !IsRectEmpty(&list);
        // The native ComboLBox may promote itself back to HWND_TOPMOST on
        // mouse movement. Keep the hint completely outside its rectangle.
        const int left = list.left - area.left - pad, right = area.right - list.right - pad;
        const int side = std::max(left, right);
        const int maxWidth = std::min<int>(px(warningText ? 600 : 320), std::max<int>(1,area.right - area.left - 2*pad));
        const int wrap = beside && side >= px(180) ? std::min(maxWidth, side - 2*pad) : maxWidth;
        const auto bounds = HintLayer::measure(font, value, wrap);
        const int width = bounds.cx + 2 * pad, height = bounds.cy + 2 * px(6);
        LONG x = std::min(cursor.x + pad, area.right - width), y = cursor.y + px(20);
        if (y + height > area.bottom) y = cursor.y - height - pad;
        if (beside) {
            if (side >= width) {
                x = right >= width ? list.right + pad : list.left - pad - width;
                y = cursor.y - height / 2;
            } else {
                x = list.left;
                y = area.bottom - list.bottom >= height + pad ? list.bottom + pad : list.top - height - pad;
            }
        }
        x = std::max(area.left, std::min(x, area.right - width));
        y = std::max(area.top, std::min(y, area.bottom - height));
        return {x, y, x + width, y + height};
    }

private:
    void show(HWND owner, POINT cursor, int dpi, HFONT font, COLORREF surface, COLORREF ink) {
        if (!popup) {
            popup = CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                L"STATIC", nullptr, WS_POPUP | SS_NOPREFIX,
                0, 0, 0, 0, owner, nullptr, GetModuleHandleW(nullptr), nullptr);
            if (!popup) return;
        }
        MONITORINFO monitor{sizeof(monitor)};
        if (!GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST), &monitor)) return;
        RECT list{};
        if (on_list) GetWindowRect(entries[active].list, &list);
        const auto value = entries[active].text.c_str();
        const RECT bounds = placement(monitor.rcWork, list, cursor, dpi, font, value, entries[active].row == warningRow);
        const int width = bounds.right - bounds.left, height = bounds.bottom - bounds.top;
        const auto px = [dpi](int n) { return MulDiv(n, dpi, 96); };
        POINT origin{bounds.left, bounds.top};
        HintLayer layer(width, height);
        layer.label(px(6), surface, font, ink, value, px(10), px(6));
        SetWindowTextW(popup, value);
        if (!layer.present(popup, 255, &origin)) return;
        SetWindowPos(popup, HWND_TOPMOST, origin.x, origin.y, 0, 0,
                     SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER);
        visible = true;
    }

    size_t hit(HWND owner, POINT pt, bool& open) const {
        HWND target = WindowFromPoint(pt);
        // Check the popup first as it may overlap another registered field.
        for (size_t i = 0; i < entries.size(); ++i) {
            const auto& e = entries[i];
            if (!e.list || !IsWindowVisible(e.list)) continue;
            open = true;
            if (target != e.list) continue;
            POINT local = pt;
            ScreenToClient(e.list, &local);
            const auto row = SendMessageW(e.list, LB_ITEMFROMPOINT, 0, MAKELPARAM(local.x, local.y));
            RECT bounds{};
            if (!HIWORD(row) && (e.row < 0 || LOWORD(row) == e.row) &&
                SendMessageW(e.list, LB_GETITEMRECT, LOWORD(row), reinterpret_cast<LPARAM>(&bounds)) != LB_ERR &&
                PtInRect(&bounds, local)) return i;
        }
        if (open || (target != owner && !IsChild(owner, target))) return SIZE_MAX;
        for (size_t i = 0; i < entries.size(); ++i) {
            const auto& e = entries[i];
            RECT field{}, caption{};
            if (e.text.empty() || !IsWindowVisible(e.control) || !GetWindowRect(e.control, &field)) continue;
            if (e.caption && IsWindowVisible(e.caption) && GetWindowRect(e.caption, &caption))
                UnionRect(&field, &field, &caption);
            if (PtInRect(&field, pt) && (e.row < 0 || SendMessageW(e.control, CB_GETCURSEL, 0, 0) == e.row))
                return i;
        }
        return SIZE_MAX;
    }

    POINT track(HWND owner) {
        POINT pt{};
        bool open = false;
        const size_t next = GetCursorPos(&pt) && !IsIconic(owner) ? hit(owner, pt, open) : SIZE_MAX;
        if (next != active || open != on_list) {
            hide();
            since = GetTickCount64();
            active = next;
            on_list = open;
        }
        return pt;
    }

public:
    static constexpr UINT_PTR timer = 0x4843;
    static constexpr int warningRow = -2;

    // The layered warning is click-through, so mouse movement is usually
    // addressed to the video viewport. Start the normal one-second dwell
    // from the owner timer when the pointer actually enters its bounds.
    void watchWarning(HWND owner) {
        if (tracking || !warning || !IsWindowVisible(warning) || IsIconic(owner)) return;
        RECT area{};
        POINT pt{};
        if (GetWindowRect(warning, &area) && GetCursorPos(&pt) && PtInRect(&area, pt)) start(owner);
    }

    void add(HWND control, HWND caption, int row, const wchar_t* text) {
        if (row == warningRow) warning = *text ? control : nullptr;
        for (auto& e : entries) {
            if (control != e.control || row != e.row) continue;
            if (e.text != text) {
                if (active != SIZE_MAX && &entries[active] == &e) {
                    // Update an open multi-line warning on the next timer
                    // tick without forcing another one-second wait.
                    const auto prior = active;
                    hide();
                    if (row == warningRow && *text) active = prior;
                }
                e.text = text;
            }
            return;
        }
        COMBOBOXINFO combo{sizeof(combo)};
        if (row >= 0 || caption) GetComboBoxInfo(control, &combo);
        entries.push_back({control, caption, combo.hwndList, row, text});
    }

    void start(HWND owner) {
        if (tracking) return;
        tracking = SetTimer(owner, timer, 40, nullptr) != 0;
        if (tracking) track(owner); // Start the dwell on entry, before the first timer tick.
    }

    void cancel(HWND owner) {
        hide();
        if (tracking) KillTimer(owner, timer);
        tracking = false;
    }

    void tick(HWND owner, int dpi, HFONT font, COLORREF surface, COLORREF ink) {
        if (!tracking) return;
        const POINT pt = track(owner);
        if (active == SIZE_MAX) {
            if (!on_list) cancel(owner);
        } else if (!visible && GetTickCount64() - since >= 1000) {
            show(owner, pt, dpi, font, surface, ink);
        }
    }
};
