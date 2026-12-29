// Win32 controls retain their native input, focus, accessibility and notifications.
// The D3D preview and its letterbox are never subclassed.
#include <windows.h>
#include <commctrl.h>
#include <dwmapi.h>
#include <uxtheme.h>
#include <objidl.h>
#include <gdiplus.h>
#include <dxgi1_6.h>
#include <wrl/client.h>
#include <algorithm>
#include <array>
#include <initializer_list>
#include <memory>
#include <string>
#include <vector>
#include <cmath>
#include "hover_help.h"

namespace {
// Keep in sync with ui/surface.rs. Values are presentation roles, not command IDs.
enum Role : unsigned {
    Brand, Heading, Caption, Tab, Toggle, Radio, Segment, Choice,
    Slider, Number, Transport, TransportIcon, Primary, Status, Time, Timeline,
    Action, Note, Empty, Rule, Stats, Apply, Section, Weights, Dashboard, FullscreenHint, RateWarning, ToolbarIcon,
    SourceCard, Prompt, FpsOverlay, AccentToggle,
    ThemePreview, AutoToggle // Native dialogs only.
};
struct Palette {
    COLORREF surface, rail, field, disabledField, hover, edge, ink, muted, disabled, inactive, accent, tint, solid;
};
constexpr Palette light = {
    RGB(255,255,255), RGB(235,239,243), RGB(228,233,238), RGB(214,219,224), RGB(204,213,222), RGB(214,221,228),
    RGB(26,35,45), RGB(77,93,108), RGB(116,120,126), RGB(166,176,186),
    RGB(5,107,99), RGB(204,234,227), RGB(5,115,107)
};
constexpr Palette dark = {
    RGB(32,35,40), RGB(19,22,27), RGB(54,59,66), RGB(43,47,53), RGB(68,75,83), RGB(63,70,80),
    RGB(241,244,247), RGB(188,198,210), RGB(153,163,177), RGB(131,146,163),
    RGB(103,222,205), RGB(32,77,72), RGB(15,135,123)
};
// Halcyon-VC.svg goes from cobalt through violet to sunset pink.
constexpr Palette viceLight = {
    RGB(255,250,255), RGB(238,234,255), RGB(237,232,249), RGB(231,226,240), RGB(221,213,248), RGB(219,210,237),
    RGB(37,27,68), RGB(87,77,117), RGB(121,112,141), RGB(154,145,181),
    RGB(144,32,112), RGB(255,220,241), RGB(120,58,174)
};
constexpr Palette viceDark = {
    RGB(31,27,52), RGB(20,17,39), RGB(55,48,81), RGB(43,38,65), RGB(72,61,105), RGB(74,64,103),
    RGB(252,246,255), RGB(204,194,228), RGB(159,148,184), RGB(136,125,166),
    RGB(255,144,207), RGB(91,41,85), RGB(157,72,190)
};
// Theme order is shared with settings::Theme::ALL and dialog.rs.
enum ThemeId : unsigned { Teal, ViceCity, Cyberpunk, Zelda, ThemeCount };
// Night City yellow marks controls on dark surfaces, cyan on pale surfaces.
constexpr Palette cyberLight = {
    RGB(247,251,253), RGB(222,235,241), RGB(227,239,244), RGB(217,227,233), RGB(201,227,236), RGB(186,209,220),
    RGB(7,17,33), RGB(51,82,99), RGB(100,122,137), RGB(132,157,170),
    RGB(0,91,114), RGB(255,249,167), RGB(0,111,131)
};
constexpr Palette cyberDark = {
    RGB(17,21,34), RGB(8,11,18), RGB(35,47,65), RGB(29,36,51), RGB(45,65,82), RGB(56,74,92),
    RGB(243,250,255), RGB(170,199,213), RGB(138,158,177), RGB(109,135,156),
    RGB(252,238,10), RGB(7,65,79), RGB(0,143,164)
};
constexpr Palette forestLight = {
    RGB(255,253,242), RGB(232,239,222), RGB(231,239,226), RGB(222,229,215), RGB(208,227,211), RGB(201,215,199),
    RGB(7,44,37), RGB(63,95,81), RGB(105,125,115), RGB(142,165,150),
    RGB(12,96,74), RGB(250,236,184), RGB(16,102,80)
};
constexpr Palette forestDark = {
    RGB(27,40,37), RGB(17,26,24), RGB(43,60,56), RGB(37,50,47), RGB(55,76,69), RGB(66,86,80),
    RGB(248,248,242), RGB(199,207,205), RGB(154,163,162), RGB(130,141,140),
    RGB(249,218,121), RGB(35,65,56), RGB(30,138,107)
};
struct ThemeArt {
    int icon;
    Palette day, night;
    COLORREF dayCard, nightCard, swatches[3];
};
constexpr ThemeArt themeArt[] = {
    {HALCYON_TEAL_ICON_ID, light, dark, RGB(243,246,248), RGB(42,47,54),
        {RGB(3,77,88), RGB(15,135,123), RGB(103,222,205)}},
    {HALCYON_ICON_ID, viceLight, viceDark, RGB(248,243,255), RGB(43,37,68),
        {RGB(0,65,204), RGB(129,77,188), RGB(255,81,166)}},
    {HALCYON_CYBERPUNK_ICON_ID, cyberLight, cyberDark, RGB(238,246,250), RGB(24,33,48),
        {RGB(252,238,10), RGB(0,240,255), RGB(255,16,47)}},
    {HALCYON_ZELDA_ICON_ID, forestLight, forestDark, RGB(245,247,232), RGB(33,48,44),
        {RGB(16,88,71), RGB(72,200,149), RGB(249,218,121)}}
};
static_assert(std::size(themeArt) == ThemeCount);
// The video viewport keeps a dark backing across all themes.
constexpr COLORREF videoBacking = RGB(16,19,24);
struct PlaybackPalette {
    COLORREF surface, ink, disabled, time, active, idle, track, disabledThumb;
    COLORREF meterLabel, meterMissing, meterTrack, low, medium, high, critical;
    COLORREF empty, emptyIcon, emptyText;
};
constexpr COLORREF lightPlaybackGray = RGB(104,114,127);
constexpr PlaybackPalette lightPlayback = {
    .surface=light.surface, .ink=light.ink, .disabled=lightPlaybackGray, .time=light.muted,
    .active=RGB(6,124,115), .idle=lightPlaybackGray, .track=light.edge, .disabledThumb=light.inactive,
    .meterLabel=light.muted, .meterMissing=lightPlaybackGray, .meterTrack=light.edge,
    .low=RGB(13,132,83), .medium=RGB(164,115,0), .high=RGB(197,82,0), .critical=RGB(198,49,40),
    .empty=RGB(241,244,247), .emptyIcon=light.accent, .emptyText=light.muted
};
constexpr PlaybackPalette darkPlayback = {
    .surface=videoBacking, .ink=RGB(234,239,244), .disabled=dark.disabled, .time=RGB(183,195,207),
    .active=RGB(104,224,198), .idle=RGB(139,153,169), .track=RGB(61,68,79), .disabledThumb=RGB(87,98,111),
    .meterLabel=RGB(159,175,192), .meterMissing=RGB(115,132,150), .meterTrack=RGB(52,62,74),
    .low=RGB(89,217,157), .medium=RGB(246,213,92), .high=RGB(255,164,70), .critical=RGB(255,95,63),
    .empty=RGB(9,12,16), .emptyIcon=RGB(100,122,139), .emptyText=RGB(158,174,189)
};

constexpr PlaybackPalette themedPlayback(ThemeId theme, bool night) {
    if (theme == Teal) return night ? darkPlayback : lightPlayback;
    const auto& art = themeArt[theme];
    const auto& p = night ? art.night : art.day;
    auto out = night ? darkPlayback : lightPlayback;
    out.surface = night ? p.rail : p.surface;
    out.ink = out.emptyText = p.ink;
    out.disabled = out.meterMissing = p.disabled;
    out.time = out.meterLabel = p.muted;
    out.active = out.emptyIcon = theme == ViceCity ? (night ? RGB(255,125,194) : RGB(167,32,107))
        : theme == Cyberpunk && night ? RGB(0,240,255) : p.accent;
    out.idle = out.disabledThumb = p.inactive;
    out.track = out.meterTrack = p.edge;
    out.empty = theme == ViceCity ? (night ? RGB(13,11,29) : RGB(245,242,255))
        : night ? p.rail : art.dayCard;
    return out;
}

HICON loadIconResource(int id, int size) {
    return static_cast<HICON>(LoadImageW(GetModuleHandleW(nullptr), MAKEINTRESOURCEW(id),
                                        IMAGE_ICON, size, size, LR_DEFAULTCOLOR));
}

HICON loadThemeIcon(unsigned theme, int size) {
    return loadIconResource(themeArt[theme].icon, size);
}

struct Skin {
    HoverHelp help;
    ULONG_PTR gdi = 0;
    Palette p = light;
    bool night = false;
    ThemeId theme = Teal;
    PlaybackPalette media = lightPlayback;
    unsigned appearance = 0;
    std::wstring face;
    int dpi = 96, head = 0, split = 0, rail = 0, videoTop = 0, videoBottom = 0;
    bool idle = false;
    HFONT normal = nullptr, bold = nullptr, title = nullptr, captionFont = nullptr, icon = nullptr, navIcon = nullptr, large = nullptr;
    HBRUSH field = nullptr;
    HICON appIcon = nullptr, captionIcon = nullptr, brandIcon = nullptr;
    UINT iconDpi = 0;
    const PlaybackPalette& playback() const { return media; }
    int px(int n) const { return MulDiv(n, dpi, 96); }
    void updateWindowIcons(HWND window) {
        // The client layout can shrink to fit. The taskbar and caption still use the monitor DPI.
        const UINT monitorDpi = GetDpiForWindow(window);
        if (iconDpi == monitorDpi && appIcon && captionIcon) return;
        auto install = [&](HICON& owned, WPARAM slot, int metric) {
            const int size = GetSystemMetricsForDpi(metric, monitorDpi);
            auto next = loadIconResource(HALCYON_ICON_ID, size);
            if (!next) return;
            SendMessageW(window, WM_SETICON, slot, reinterpret_cast<LPARAM>(next));
            if (owned) DestroyIcon(owned);
            owned = next;
        };
        install(appIcon, ICON_BIG, SM_CXICON);
        install(captionIcon, ICON_SMALL, SM_CXSMICON);
        iconDpi = monitorDpi;
    }
    HFONT font(Role role) const {
        switch (role) {
            case Brand: case Heading: case Prompt: return title;
            case SourceCard: case ThemePreview: return bold;
            case Weights: case Caption: case Note: case Time: case Status: return captionFont;
            case Tab: return dpi<96 ? captionFont : bold;
            case TransportIcon: case ToolbarIcon: return icon;
            case Section: return bold;
            case Primary: case Segment: case Stats: case Apply: case AccentToggle: case AutoToggle: return bold;
            default: return normal;
        }
    }
    void clear() {
        for (auto h : {normal, bold, title, captionFont, icon, navIcon, large}) if (h) DeleteObject(h);
        if (field) DeleteObject(field);
        if (brandIcon) DestroyIcon(brandIcon);
        brandIcon = nullptr;
    }
    ~Skin() {
        clear();
        if (appIcon) DestroyIcon(appIcon);
        if (captionIcon) DestroyIcon(captionIcon);
        if (gdi) Gdiplus::GdiplusShutdown(gdi);
    }
};
struct Meter {
    std::wstring title, value;
    float ratio = -1.f;
};
struct DashboardData;
struct Item {
    Skin* skin;
    Role role;
    wchar_t glyph;
    bool hover = false;
    bool has_help = false;
    bool dragging = false;
    int dragX = 0;
    bool active = false;
    UINT disabledOptions = 0;
    bool disabled(int index) const { return unsigned(index) < 32 && (disabledOptions & (1u << index)); }
    int openSelection = CB_ERR;
    std::wstring cue;
    std::unique_ptr<std::array<Meter, 6>> meters;
    std::unique_ptr<DashboardData> dashboard;
    std::unique_ptr<HintLayer> layer;
    BYTE opacity = 255;
};

LRESULT CALLBACK hostProc(HWND, UINT, WPARAM, LPARAM, UINT_PTR, DWORD_PTR);
LRESULT CALLBACK itemProc(HWND, UINT, WPARAM, LPARAM, UINT_PTR, DWORD_PTR);
template <typename T> T* state(HWND w, SUBCLASSPROC proc) {
    DWORD_PTR ptr = 0;
    GetWindowSubclass(w, proc, 1, &ptr);
    return reinterpret_cast<T*>(ptr);
}
std::wstring contents(HWND w, Role role, int openSelection = CB_ERR) {
    // The owner-drawn dropdown can report empty window text while its list is
    // being populated. Draw the selected list entry directly, including item 0.
    if (role == Choice) {
        const auto index = openSelection != CB_ERR && SendMessageW(w, CB_GETDROPPEDSTATE, 0, 0)
            ? openSelection : SendMessageW(w, CB_GETCURSEL, 0, 0);
        if (index != CB_ERR) {
            const auto len = SendMessageW(w, CB_GETLBTEXTLEN, index, 0);
            if (len >= 0) {
                std::wstring label(static_cast<size_t>(len) + 1, L'\0');
                const auto copied = SendMessageW(w, CB_GETLBTEXT, index, reinterpret_cast<LPARAM>(label.data()));
                if (copied >= 0) {
                    label.resize(static_cast<size_t>(copied));
                    return label;
                }
            }
        }
    }
    if (role == Choice) {
        if (auto* item = state<Item>(w,itemProc)) return item->cue;
    }
    std::wstring s(static_cast<size_t>(GetWindowTextLengthW(w)) + 1, L'\0');
    s.resize(GetWindowTextW(w, s.data(), static_cast<int>(s.size())));
    return s;
}
void fill(HDC dc, RECT area, COLORREF color) {
    SetDCBrushColor(dc, color);
    FillRect(dc, &area, reinterpret_cast<HBRUSH>(GetStockObject(DC_BRUSH)));
}
void roundBox(HDC dc, RECT rc, int radius, COLORREF col) {
    using namespace Gdiplus;
    int w = rc.right-rc.left, h = rc.bottom-rc.top;
    int d = std::min({2*radius, w, h});
    if (d < 2) { fill(dc, rc, col); return; }
    Graphics g(dc);
    g.SetSmoothingMode(SmoothingModeAntiAlias);
    g.SetPixelOffsetMode(PixelOffsetModeHalf);
    GraphicsPath path;
    path.AddArc(rc.left,rc.top,d,d,180,90);
    path.AddArc(rc.right-d,rc.top,d,d,270,90);
    path.AddArc(rc.right-d,rc.bottom-d,d,d,0,90);
    path.AddArc(rc.left,rc.bottom-d,d,d,90,90);
    path.CloseFigure();
    SolidBrush brush(Color(GetRValue(col), GetGValue(col), GetBValue(col)));
    g.FillPath(&brush, &path);
}
void text(HDC dc, RECT rc, HFONT font, COLORREF color, const wchar_t* str, UINT flags) {
    if (!*str || rc.right <= rc.left) return;
    auto old = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, color);
    DrawTextW(dc, str, -1, &rc, flags|DT_NOPREFIX|DT_END_ELLIPSIS);
    SelectObject(dc, old);
}
COLORREF cardSurface(const Skin& s) {
    const auto& art = themeArt[s.theme];
    return s.night ? art.nightCard : art.dayCard;
}
void paintCard(HDC dc, RECT r, const Skin& s) {
    roundBox(dc, r, s.px(9), s.p.edge);
    InflateRect(&r, -1, -1);
    roundBox(dc, r, s.px(9), cardSurface(s));
}
#include "dashboard_ui.inl"

constexpr wchar_t playStationGlyph = 0xfffb; // PLAYSTATION_ICON in ui/surface.rs

// The three PS contours of PlayStation_logo.svg, converted to absolute cubic
// control points in its 200 x 154.81912 viewBox. Omit the separate registration mark.
void playStationIcon(HDC dc, float cx, float cy, int width, COLORREF ink) {
    using namespace Gdiplus;
    GraphicsPath path;
    const auto contour = [&](std::initializer_list<PointF> points) {
        path.AddBeziers(points.begin(), static_cast<INT>(points.size()));
        path.CloseFigure();
    };
    contour({{197.2391f, 117.9619f},
        {193.3714f, 122.8415f}, {183.8956f, 126.3225f}, {183.8956f, 126.3225f},
        {183.8956f, 126.3225f}, {113.4045f, 151.6424f}, {113.4045f, 151.6424f},
        {113.4045f, 151.6424f}, {113.4045f, 132.9695f}, {113.4045f, 132.9695f},
        {113.4045f, 132.9695f}, {165.2811f, 114.4855f}, {165.2811f, 114.4855f},
        {171.1681f, 112.3763f}, {172.0721f, 109.3945f}, {167.2869f, 107.8295f},
        {162.5108f, 106.2599f}, {153.8624f, 106.7096f}, {147.9709f, 108.8279f},
        {147.9709f, 108.8279f}, {113.4045f, 121.0021f}, {113.4045f, 121.0021f},
        {113.4045f, 121.0021f}, {113.4045f, 101.6232f}, {113.4045f, 101.6232f},
        {113.4045f, 101.6232f}, {115.3968f, 100.9486f}, {115.3968f, 100.9486f},
        {115.3968f, 100.9486f}, {125.3854f, 97.4137f}, {139.4305f, 95.8576f},
        {153.4757f, 94.3105f}, {170.6734f, 96.069f}, {184.1744f, 101.1869f},
        {199.3889f, 105.9946f}, {201.1023f, 113.0824f}, {197.2391f, 117.9619f}});
    contour({{120.1145f, 86.1659f},
        {120.1145f, 86.1659f}, {120.1145f, 38.4133f}, {120.1145f, 38.4133f},
        {120.1145f, 32.8051f}, {119.0801f, 27.6422f}, {113.8182f, 26.1805f},
        {109.7886f, 24.8898f}, {107.2881f, 28.6316f}, {107.2881f, 34.2352f},
        {107.2881f, 34.2352f}, {107.2881f, 153.8191f}, {107.2881f, 153.8191f},
        {107.2881f, 153.8191f}, {75.0378f, 143.5832f}, {75.0378f, 143.5832f},
        {75.0378f, 143.5832f}, {75.0378f, 1.f}, {75.0378f, 1.f},
        {88.7502f, 3.5455f}, {108.7273f, 9.5629f}, {119.4669f, 13.1833f},
        {146.7791f, 22.5602f}, {156.0391f, 34.2307f}, {156.0391f, 60.5266f},
        {156.0391f, 86.1569f}, {140.2175f, 95.8711f}, {120.1145f, 86.1659f}});
    contour({{15.862f, 131.0177f},
        {0.2428f, 126.6193f}, {-2.3567f, 117.4537f}, {4.7626f, 112.1739f},
        {11.3422f, 107.2988f}, {22.5315f, 103.629f}, {22.5315f, 103.629f},
        {22.5315f, 103.629f}, {68.773f, 87.1867f}, {68.773f, 87.1867f},
        {68.773f, 87.1867f}, {68.773f, 105.9316f}, {68.773f, 105.9316f},
        {68.773f, 105.9316f}, {35.4973f, 117.8405f}, {35.4973f, 117.8405f},
        {29.6193f, 119.9498f}, {28.7154f, 122.936f}, {33.4915f, 124.5011f},
        {38.2722f, 126.0661f}, {46.925f, 125.6209f}, {52.812f, 123.5071f},
        {52.812f, 123.5071f}, {68.773f, 117.7146f}, {68.773f, 117.7146f},
        {68.773f, 117.7146f}, {68.773f, 134.4851f}, {68.773f, 134.4851f},
        {67.7611f, 134.665f}, {66.6323f, 134.8449f}, {65.5889f, 135.0203f},
        {49.6234f, 137.6287f}, {32.619f, 136.5404f}, {15.862f, 131.0177f}});
    Graphics g(dc);
    g.SetSmoothingMode(SmoothingModeAntiAlias);
    g.SetPixelOffsetMode(PixelOffsetModeHalf);
    const float scale = width / 200.f;
    g.TranslateTransform(cx - scale * 100.f, cy - scale * 77.40956f);
    g.ScaleTransform(scale, scale);
    SolidBrush brush(Color(GetRValue(ink), GetGValue(ink), GetBValue(ink)));
    g.FillPath(&brush, &path);
}

void navigation_icon(HDC dc, RECT area, const Skin& s, COLORREF ink, wchar_t glyph) {
    if (glyph == playStationGlyph) {
        playStationIcon(dc, (area.left + area.right) * .5f, (area.top + area.bottom) * .5f, area.right - area.left, ink);
        return;
    }
    if (glyph == 0xfffe) {
        int x=(area.left+area.right)/2, y=(area.top+area.bottom)/2;
        for (int dx : {-8, 1}) for (int dy : {-8, 1}) {
            RECT tile{x+s.px(dx),y+s.px(dy),x+s.px(dx+7),y+s.px(dy+7)};
            HBRUSH edge=CreateSolidBrush(ink); FrameRect(dc,&tile,edge); DeleteObject(edge);
        }
        return;
    }
    if (glyph != 0xffff && glyph != 0xfffd) {
        const wchar_t icon[]{glyph, 0};
        text(dc, area, s.navIcon, ink, icon, DT_CENTER | DT_SINGLELINE | DT_VCENTER);
        return;
    }
    // Vector icons use the same 20 DIP box as the navigation font.
    using namespace Gdiplus;
    Graphics g(dc);
    g.SetSmoothingMode(SmoothingModeAntiAlias);
    g.TranslateTransform((area.left + area.right) * 0.5f, (area.top + area.bottom) * 0.5f);
    g.ScaleTransform(s.dpi / 96.f, s.dpi / 96.f);
    Pen pen(Color(GetRValue(ink), GetGValue(ink), GetBValue(ink)), 1.15f);
    pen.SetLineCap(LineCapRound, LineCapRound, DashCapRound);
    if (glyph == 0xfffd) {
        pen.SetWidth(1.3f);
        g.DrawEllipse(&pen,-7.5f,-7.5f,15.f,15.f);
        g.DrawLine(&pen,-3.8f,0.f,3.5f,0.f);
        g.DrawLine(&pen,0.4f,-3.1f,3.5f,0.f);
        g.DrawLine(&pen,0.4f,3.1f,3.5f,0.f);
        return;
    }
    for (float y : {-5.f, 0.f, 5.f}) {
        float x = y == 0 ? 9.f : 6.f;
        g.DrawBezier(&pen, -x, y + 1.5f, -1.f, y + 1.5f, -1.f, y - 1.5f, x, y - 1.5f);
        g.DrawLine(&pen, x - 2.f, y - 3.5f, x, y - 1.5f);
        g.DrawLine(&pen, x - 2.f, y + 0.5f, x, y - 1.5f);
    }
}
// Draw the warning at the control's DPI. Emoji fonts may otherwise override
// the requested red with a yellow glyph or a missing-character box.
void rateWarning(Gdiplus::Graphics& g, RECT area, const Skin& s) {
    using namespace Gdiplus;
    const bool overlay = s.head == 0;
    g.TranslateTransform(area.right * .5f, area.bottom * .5f);
    g.ScaleTransform(s.dpi / 96.f, s.dpi / 96.f);
    const Color red = (s.night || overlay) ? Color(255, 73, 83) : Color(204, 29, 46);
    SolidBrush body(red), ink(Color(255, 255, 255));
    const PointF triangle[] = {{0.f, -7.f}, {7.5f, 6.f}, {-7.5f, 6.f}};
    Pen edge(red, 1.7f);
    edge.SetLineJoin(LineJoinRound);
    g.FillPolygon(&body, triangle, 3);
    g.DrawPolygon(&edge, triangle, 3);
    Pen mark(Color(255, 255, 255), 1.8f);
    mark.SetLineCap(LineCapRound, LineCapRound, DashCapRound);
    g.DrawLine(&mark, 0.f, -2.6f, 0.f, 1.3f);
    g.FillEllipse(&ink, -1.f, 2.8f, 2.f, 2.f);
}
bool presentOverlay(HWND w, Item& item, BYTE opacity) {
    if (item.layer && item.opacity == opacity) return true;
    if (!item.layer) {
        RECT r{};
        if (!GetClientRect(w, &r) || !r.right || !r.bottom) return false;
        const auto& s = *item.skin;
        auto layer = std::make_unique<HintLayer>(r.right, r.bottom);
        if (item.role == FullscreenHint && GetWindowTextLengthW(w) == 0) {
            // The fixed-refresh viewport retains the layer after the hint fades.
            // Clear every pixel, including alpha. A window-wide alpha of zero
            // lets DWM drop the surface and re-enter independent flip.
            layer->clear();
        } else if (item.role == FpsOverlay) {
            LOGFONTW font{};
            GetObjectW(s.bold, sizeof(font), &font);
            font.lfHeight = -MulDiv(r.bottom, 2, 3);
            font.lfWeight = FW_BOLD;
            const auto face = CreateFontIndirectW(&font);
            layer->label(s.px(6), RGB(0, 5, 0), face ? face : s.bold,
                         RGB(65, 255, 75), contents(w, item.role).c_str());
            if (face) DeleteObject(face);
        } else if (item.role == RateWarning) {
            layer->paint(s.px(5), s.head == 0 ? videoBacking : s.playback().surface,
                [&](auto& g) { rateWarning(g, r, s); });
        } else {
            const auto message = contents(w, item.role);
            const bool multi = message.find(L'\n') != std::wstring::npos;
            layer->label(s.px(8), item.active ? RGB(184, 28, 40) : themeArt[s.theme].night.surface,
                item.active ? s.bold : s.normal, item.active ? RGB(255, 255, 255) : dark.ink,
                message.c_str(), multi ? s.px(12) : 0, multi ? s.px(7) : 0);
        }
        item.layer = std::move(layer);
    }
    if (!item.layer->present(w, opacity)) {
        item.layer.reset();
        return false;
    }
    item.opacity = opacity;
    return true;
}
void choiceIndicator(HDC dc, RECT area, const Skin& s, bool disabled) {
    area.right-=s.px(10);
    area.left=area.right-s.px(20);
    text(dc,area,s.icon,disabled?s.p.disabled:s.p.muted,disabled?L"\xE72E":L"\xE70D",DT_CENTER|DT_SINGLELINE|DT_VCENTER);
}
void draw(HWND w, HDC dc, RECT area, const Item& item) {
    auto& s = *item.skin;
    auto& p = s.p;
    const auto& playback = s.playback();
    auto role = item.role;
    auto px = [&](int n){return s.px(n);};
    bool enabled = IsWindowEnabled(w) != FALSE;
    const bool over = enabled && item.hover;
    bool selected = item.active;
    const bool transportChoice = role == Choice && item.glyph == 0xfffc;
    bool media = transportChoice || role == Transport || role == TransportIcon || role == Primary || role == Stats || role == Status || role == Time || role == Timeline;
    COLORREF bg = media ? playback.surface : role == Tab ? p.rail :
        (role == Empty || role == Prompt || role == SourceCard) ? playback.empty : p.surface;
    COLORREF ink = !enabled ? (media ? playback.disabled : p.disabled) : media ? playback.ink : p.ink;
    const auto field = enabled ? p.field : p.disabledField;
    // Use the HUD master switch's tint and ink for every emphasized button.
    // Hover moves the fill toward the same accent in both light and dark mode.
    const auto tint = [&] {
        if (!over) return p.tint;
        const auto mix = [](int a, int b) { return (7 * a + b + 4) / 8; };
        return RGB(mix(GetRValue(p.tint), GetRValue(p.accent)), mix(GetGValue(p.tint), GetGValue(p.accent)),
                   mix(GetBValue(p.tint), GetBValue(p.accent)));
    }();
    const auto drawButton = [&](int radius, bool emphasized) {
        const bool lit = enabled && emphasized;
        const auto color = lit ? tint : over ? p.hover : media ? p.field : field;
        if (lit) ink = p.accent;
        roundBox(dc, area, px(radius), color);
        return color;
    };
    const int width = area.right, height = area.bottom, half = height / 2;
    fill(dc, area, bg);
    if (role == Dashboard) {
        if (item.dashboard) paintDashboard(w, dc, area, s, *item.dashboard);
        return;
    }
    // The icon-only button keeps its localized action as its accessible window text.
    const bool iconOnly = role == TransportIcon || role == ToolbarIcon;
    const auto value = iconOnly ? std::wstring(1, item.glyph) : contents(w, role, item.openSelection);
    RECT r = area;
    UINT align = DT_SINGLELINE|DT_VCENTER|DT_CENTER;
    auto glyph = [&](int x,int y,int extent,COLORREF color,wchar_t ch,bool big=false) {
        const wchar_t a[]{ch,0};
        text(dc, {x,y,x+extent,y+extent}, big?s.large:s.icon, color, a, DT_SINGLELINE|DT_CENTER|DT_VCENTER);
    };
    if (role == Rule) { fill(dc,area,p.edge); return; }
    if (role == Stats) {
        if (!item.meters) return;
        const int gap = px(width < px(440) ? 6 : 10);
        const int radius = std::max(1,px(2));
        for (int i=0; i<6; ++i) {
            const auto& m=(*item.meters)[i];
            const int x = (width+gap)*i/6, right = (width+gap)*(i+1)/6-gap;
            const bool valid = m.ratio >= 0;
            const auto color = i==5 ? (m.ratio>=.95f ? playback.critical : m.ratio>=.8f ? playback.high : playback.active) :
                m.ratio>=1.f ? playback.critical : m.ratio>=.667f ? playback.high : m.ratio>=.333f ? playback.medium : playback.low;
            constexpr UINT flags = DT_SINGLELINE|DT_VCENTER|DT_LEFT;
            text(dc,{x,0,right,px(17)},s.captionFont,playback.meterLabel,m.title.c_str(),flags);
            text(dc,{x,px(17),right,px(38)},right-x<px(66)?s.captionFont:s.bold,
                valid ? playback.ink : playback.meterMissing,m.value.c_str(),flags);
            RECT track{x,px(42),right,px(42)+radius*2};
            roundBox(dc,track,radius,playback.meterTrack);
            if (valid) {
                track.right=x+std::clamp(int((right-x)*m.ratio+.5f),radius*2,std::max(radius*2,right-x));
                roundBox(dc,track,radius,color);
            }
        }
        return;
    }
    if (role == Empty) {
        glyph(width/2-px(22),half-px(37),px(44),playback.emptyIcon,item.glyph,true);
        text(dc, {0,half+px(13),width,height}, s.normal, playback.emptyText, value.c_str(), DT_CENTER|DT_SINGLELINE);
        return;
    }
    if (role == Prompt) {
        ink = playback.ink;
    } else if (role == SourceCard) {
        const bool active = selected || over || GetFocus() == w;
        roundBox(dc,r,px(14),active ? playback.active : p.edge);
        int border = std::max(1,px(selected ? 2 : 1));
        InflateRect(&r,-border,-border);
        roundBox(dc,r,px(14)-border,selected ? tint : over ? p.hover : p.surface);
        const int extent = px(44);
        const auto iconColor = active ? playback.active : p.accent;
        if (item.glyph == playStationGlyph)
            playStationIcon(dc, width * .5f, half - px(13), px(40), iconColor);
        else
            glyph((width-extent)/2,half-px(35),extent,iconColor,item.glyph,true);
        r.top = half + px(8);
        r.bottom = std::min<int>(height,half+px(36));
        ink = selected ? p.accent : p.ink;
    } else if (role == ThemePreview) {
        const auto& art = themeArt[item.glyph];
        const int border = std::max(1, px(selected ? 2 : 1));
        roundBox(dc, r, px(10), selected ? p.accent : over ? p.muted : p.edge);
        InflateRect(&r, -border, -border);
        roundBox(dc, r, px(10)-border, selected ? tint : over ? p.hover : cardSurface(s));
        const int side = std::min(px(46), height-px(12));
        if (HICON icon = loadThemeIcon(item.glyph, side)) {
            DrawIconEx(dc, px(16), half-side/2, icon, side, side, 0, nullptr, DI_NORMAL);
            DestroyIcon(icon);
        }
        const int left = px(76);
        if (selected) glyph(width-px(34),half-px(10),px(20),p.accent,0xe73e);
        for (int i=0; i<3; ++i) {
            const int x = left + px(23)*i;
            roundBox(dc, {x, half+px(7), x+px(19), half+px(14)}, px(4), art.swatches[i]);
        }
        r = {left, half-px(20), width-px(35), half+px(2)};
        align = DT_LEFT | DT_VCENTER | DT_SINGLELINE;
    } else if (role == Slider || role == Timeline) {
        int h = std::max(1,px(2)), radius = std::min(height/2,px((over||item.dragging)?7:6));
        const int inset = px(8);
        RECT bar{inset, half-h, std::max(inset + 1, width-inset), half+h};
        // A programmatic TBM_SETPOS can leave the cached thumb rectangle
        // unchanged. Use the same logical range for the fill and the thumb.
        const int lo = int(SendMessageW(w, TBM_GETRANGEMIN, 0, 0));
        const int hi = int(SendMessageW(w, TBM_GETRANGEMAX, 0, 0));
        const int value = int(SendMessageW(w, TBM_GETPOS, 0, 0));
        const int x = item.dragging ? std::clamp(item.dragX, int(bar.left), int(bar.right)) :
            bar.left + MulDiv(bar.right - bar.left, value - lo, std::max(1, hi - lo));
        auto active = media ? playback.active : p.solid;
        roundBox(dc,bar,h,media?playback.track:p.edge);
        if (enabled && x>bar.left) roundBox(dc,{bar.left,bar.top,x,bar.bottom},h,active);
        roundBox(dc,{x-radius,half-radius,x+radius,half+radius},radius,enabled?active:media?playback.disabledThumb:p.inactive);
    } else if (role == Brand) {
        // The toolbar follows the theme and layout DPI independently of the window icon.
        if (!s.brandIcon) s.brandIcon = loadThemeIcon(s.theme, px(32));
        DrawIconEx(dc, 0, half - px(16), s.brandIcon ? s.brandIcon : s.appIcon, px(32), px(32), 0, nullptr, DI_NORMAL);
        r.left=px(42); align=DT_LEFT|DT_SINGLELINE|DT_VCENTER;
    } else if (role == Tab) {
        drawButton(9, selected);
        if (selected && enabled)
            roundBox(dc,{px(4),half-px(14),px(7),half+px(14)},px(2),p.accent);
        else if (enabled && !over) ink = p.muted;
        navigation_icon(dc, {0, half-px(24), width, half+px(2)}, s, ink, item.glyph);
        r.top = half + px(3);
        r.bottom = half + px(25);
    } else if (role == Weights || role == Heading || role == Section || role == Caption || role == Note || role == Status || role == Time) {
        align=DT_LEFT|DT_SINGLELINE|DT_VCENTER;
        if (role == Note && height >= px(36)) align=DT_LEFT|DT_WORDBREAK;
        if (role == Weights) {
            ink = selected ? (s.night ? RGB(93,222,149) : RGB(12,118,63))
                           : (s.night ? RGB(255,179,83) : RGB(177,80,0));
            int radius = px(4);
            roundBox(dc, {px(2),half-radius,px(2)+2*radius,half+radius}, radius, ink);
            r.left = px(16);
        }
        if (role == Caption || role == Note) ink=enabled?p.muted:p.disabled;
        if (role == Time) {align=DT_RIGHT|DT_SINGLELINE|DT_VCENTER;ink=playback.time;}
        if (role == Status) {
            int z=px(4);
            roundBox(dc,{px(3),half-z,px(3)+2*z,half+z},z,selected?playback.active:playback.idle);
            r.left=px(20);
            align=DT_LEFT|DT_SINGLELINE|DT_VCENTER;
        } else if (role == Heading && item.glyph) {
            navigation_icon(dc, {0, 0, px(22), height}, s, p.accent, item.glyph);
            r.left=px(30);
        }
    } else if (role == Toggle || role == AccentToggle || role == AutoToggle || role == Radio) {
        const auto row = drawButton(7, role == AccentToggle || (role == Radio && selected));
        r.left=px(10); r.right-=px(role==Radio?34:54);
        align=DT_LEFT|DT_SINGLELINE|DT_VCENTER;
        if (role==Radio) {
            int cx=width-px(20), radius=px(7);
            auto dot = [&](int size,COLORREF color) {
                roundBox(dc,{cx-size,half-size,cx+size,half+size},size,color);
            };
            dot(radius,selected && enabled?p.accent:p.inactive);
            dot(radius-std::max(1,px(1)),row);
            if (selected) dot(px(4),enabled?p.accent:p.disabled);
        } else {
            int x=width-px(46), y=half-px(10);
            // Read-only status switches keep a muted field and show the active
            // state in the theme color without looking clickable on hover.
            if (role == AutoToggle && selected) ink = p.accent;
            const bool lit = selected && (role == AutoToggle || (enabled && role == AccentToggle));
            roundBox(dc,{x,y,x+px(36),y+px(20)},px(10),lit ? p.accent : selected&&enabled ? p.solid : p.inactive);
            int left=x+px(selected?19:3);
            roundBox(dc,{left,y+px(3),left+px(14),y+px(17)},px(7),lit ? p.surface : enabled ? RGB(255,255,255) : p.field);
        }
    } else if (role == Choice && !transportChoice) {
        roundBox(dc,area,px(7),over?p.hover:field);
        r.left=px(10); r.right-=px(30);
        if (item.glyph) {
            if (item.glyph==0xfffd || item.glyph==playStationGlyph)
                navigation_icon(dc,{px(8),0,px(28),height},s,ink,item.glyph);
            else glyph(px(8),half-px(10),px(20),ink,item.glyph);
            r.left=px(35);
        }
        choiceIndicator(dc,area,s,!enabled);
        align=DT_LEFT|DT_SINGLELINE|DT_VCENTER;
    } else {
        drawButton(7, role == Apply || selected);
        if (item.glyph && !iconOnly && !transportChoice) {
            const int offset = px(25);
            SIZE size{};auto old=SelectObject(dc,s.font(role));
            GetTextExtentPoint32W(dc,value.data(),static_cast<int>(value.size()),&size);
            SelectObject(dc,old);
            int x=std::max(px(3),(width-offset-static_cast<int>(size.cx))/2);
            glyph(x,half-px(10),px(20),ink,item.glyph);
            r.left=offset;
        }
    }
    if (role!=Slider && role!=Timeline) {
        text(dc,r,s.font(role),ink,value.c_str(),align);
    }
    if (GetFocus()==w && !(SendMessageW(w,WM_QUERYUISTATE,0,0)&UISF_HIDEFOCUS)) {
        InflateRect(&area,-2,-2);
        DrawFocusRect(dc,&area);
    }
}

// The Win32 combo owns its popup list. Keep its native capture, scrolling and
// cancellation, but don't move its hot item or accept a click on a disabled row.
LRESULT CALLBACK listProc(HWND list, UINT msg, WPARAM wp, LPARAM lp, UINT_PTR id, DWORD_PTR ref) {
    if (msg==WM_NCDESTROY) RemoveWindowSubclass(list,listProc,id);
    if (msg==WM_MOUSEMOVE || msg==WM_LBUTTONDOWN || msg==WM_LBUTTONDBLCLK || msg==WM_LBUTTONUP) {
        auto hit=SendMessageW(list,LB_ITEMFROMPOINT,0,lp);
        auto item=state<Item>(reinterpret_cast<HWND>(ref),itemProc);
        if (item && !HIWORD(hit) && item->disabled(LOWORD(hit))) return 0;
    }
    return DefSubclassProc(list,msg,wp,lp);
}

// A single BitBlt keeps intermediate background fills out of the window.
void bufferedPaint(HDC target, RECT r, auto paint) {
    if (!target || r.right <= 0 || r.bottom <= 0) return;
    HDC dc = CreateCompatibleDC(target);
    HBITMAP bitmap = CreateCompatibleBitmap(target, r.right, r.bottom);
    if (dc && bitmap) {
        auto old = SelectObject(dc, bitmap);
        paint(dc);
        BitBlt(target, 0, 0, r.right, r.bottom, dc, 0, 0, SRCCOPY);
        SelectObject(dc, old);
    } else {
        paint(target);
    }
    if (bitmap) DeleteObject(bitmap);
    if (dc) DeleteDC(dc);
}

// A single-line EDIT starts at the client origin. Keep its centered line and
// rounded margins fixed across focus changes. USER32 owns the text, selection,
// password masking, IME and caret, even when the field is idle.
LRESULT editorProc(HWND w, UINT msg, WPARAM wp, LPARAM lp, const Skin& s) {
    if (msg == WM_NCCALCSIZE) {
        auto& r = wp ? reinterpret_cast<NCCALCSIZE_PARAMS*>(lp)->rgrc[0] : *reinterpret_cast<RECT*>(lp);
        TEXTMETRICW metrics{};
        if (HDC dc = GetDC(w)) {
            auto old = SelectObject(dc, s.normal);
            GetTextMetricsW(dc, &metrics);
            SelectObject(dc, old);
            ReleaseDC(w, dc);
        }
        const LONG space = r.bottom - r.top - metrics.tmHeight;
        if (metrics.tmHeight > 0 && space > 0) {
            r.top += space / 2;
            r.bottom = r.top + metrics.tmHeight;
        }
        return 0;
    }
    if (msg == WM_NCHITTEST) return HTCLIENT; // Include both margins in the hit area.
    if (msg == WM_SETFONT || msg == WM_ENABLE) {
        auto result = DefSubclassProc(w, msg, wp, lp);
        if (msg == WM_SETFONT)
            SetWindowPos(w, nullptr, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        RedrawWindow(w, nullptr, nullptr, RDW_FRAME | RDW_INVALIDATE);
        return result;
    }
    if (msg == WM_ERASEBKGND) return 1;
    if (msg == WM_NCPAINT || (msg == WM_PRINT && (lp & PRF_NONCLIENT))) {
        RECT window{}, client{};
        GetWindowRect(w, &window);
        GetClientRect(w, &client);
        MapWindowPoints(w, nullptr, reinterpret_cast<POINT*>(&client), 2);
        OffsetRect(&client, -window.left, -window.top);
        OffsetRect(&window, -window.left, -window.top);
        HDC dc = msg == WM_NCPAINT ? GetWindowDC(w) : reinterpret_cast<HDC>(wp);
        if (!dc) return 0;
        const auto saved = SaveDC(dc);
        ExcludeClipRect(dc, client.left, client.top, client.right, client.bottom);
        bufferedPaint(dc, window, [&](HDC buffer) {
            fill(buffer, window, s.p.surface);
            roundBox(buffer, window, s.px(5), IsWindowEnabled(w) ? s.p.field : s.p.disabledField);
        });
        RestoreDC(dc, saved);
        if (msg == WM_NCPAINT) ReleaseDC(w, dc);
        else if (lp & PRF_CLIENT) {
            const auto origin = SaveDC(dc);
            OffsetViewportOrgEx(dc, client.left, client.top, nullptr);
            SendMessageW(w, WM_PRINTCLIENT, wp, PRF_CLIENT);
            RestoreDC(dc, origin);
        }
        return 0;
    }
    if (msg == WM_PAINT || msg == WM_PRINTCLIENT) {
        PAINTSTRUCT ps{};
        HDC target = msg == WM_PAINT ? BeginPaint(w, &ps) : reinterpret_cast<HDC>(wp);
        RECT r{};
        GetClientRect(w, &r);
        bufferedPaint(target, r, [&](HDC dc) {
            fill(dc, r, IsWindowEnabled(w) ? s.p.field : s.p.disabledField);
            DefSubclassProc(w, WM_PRINTCLIENT, reinterpret_cast<WPARAM>(dc), PRF_CLIENT);
        });
        if (msg == WM_PAINT) EndPaint(w, &ps);
        return 0;
    }
    return DefSubclassProc(w, msg, wp, lp);
}

LRESULT CALLBACK itemProc(HWND w, UINT msg, WPARAM wp, LPARAM lp, UINT_PTR id, DWORD_PTR ref) {
    auto* item=reinterpret_cast<Item*>(ref);
    auto role=item->role;
    if (role == Choice && msg == CB_SETCUEBANNER) {
        // CBS_OWNERDRAWFIXED does not render the system cue banner.
        const auto* cue = reinterpret_cast<LPCWSTR>(lp);
        if (cue && item->cue != cue) {
            item->cue = cue;
            InvalidateRect(w,nullptr,FALSE);
        }
        return TRUE;
    }
    if (msg == WM_MOUSEMOVE && item->has_help) item->skin->help.start(GetParent(w));
    if (msg==WM_NCDESTROY) {
        RemoveWindowSubclass(w,itemProc,id);
        delete item;
        return DefSubclassProc(w,msg,wp,lp);
    }
    if (role == FullscreenHint || role == RateWarning || role == FpsOverlay) {
        if (msg == WM_NCHITTEST) return HTTRANSPARENT;
        if (msg == WM_SIZE || msg == WM_SETTEXT) item->layer.reset();
        if (msg == WM_PAINT) {
            ValidateRect(w, nullptr);
            return 0;
        }
        if (msg == WM_PRINTCLIENT) {
            if (item->layer) item->layer->print(reinterpret_cast<HDC>(wp), item->opacity);
            return 0;
        }
    }
    if (role==Dashboard && item->dashboard) {
        LRESULT result{};
        if (scrollInput(w,msg,wp,*item->skin,item->dashboard->wheelRemainder,result,
                        [w] { InvalidateRect(w,nullptr,FALSE); })) return result;
    }
    if (role == Number) return editorProc(w, msg, wp, lp, *item->skin);
    if (role == Slider || role == Timeline) {
        if (msg == TBM_GETCHANNELRECT && lp) {
            auto& r = *reinterpret_cast<RECT*>(lp);
            GetClientRect(w, &r);
            const int inset = item->skin->px(8), half = r.bottom/2, h = item->skin->px(2);
            r = {inset,half-h,r.right-inset,half+h};
            return 0;
        }
        auto seek = [&](UINT action) {
            RECT r{}; GetClientRect(w, &r);
            int inset = item->skin->px(8);
            int length = std::max(1, int(r.right) - 2*inset);
            int x = std::clamp(int(short(LOWORD(lp))) - inset, 0, length);
            item->dragX = x + inset;
            const int lo = int(SendMessageW(w, TBM_GETRANGEMIN, 0, 0));
            const int hi = int(SendMessageW(w, TBM_GETRANGEMAX, 0, 0));
            const int pos = lo + MulDiv(x, hi-lo, length);
            const bool changed = pos != int(SendMessageW(w, TBM_GETPOS, 0, 0));
            if (changed) SendMessageW(w, TBM_SETPOS, FALSE, pos);
            InvalidateRect(w,nullptr,FALSE);
            if (changed || role == Timeline || action != TB_THUMBTRACK)
                SendMessageW(GetParent(w), WM_HSCROLL, MAKEWPARAM(action, pos), reinterpret_cast<LPARAM>(w));
        };
        if ((msg == WM_LBUTTONDOWN || msg == WM_LBUTTONDBLCLK) && IsWindowEnabled(w)) {
            SetFocus(w); SetCapture(w); item->dragging = true;
            seek(TB_THUMBTRACK); return 0;
        }
        if (msg == WM_MOUSEMOVE && item->dragging) { seek(TB_THUMBTRACK); return 0; }
        if (msg == WM_LBUTTONUP && item->dragging) {
            item->dragging = false;
            seek(role == Timeline ? TB_THUMBPOSITION : TB_ENDTRACK);
            if (GetCapture() == w) ReleaseCapture();
            return 0;
        }
        if ((msg == WM_CAPTURECHANGED || msg == WM_CANCELMODE) && item->dragging) {
            item->dragging = false;
            if (GetCapture() == w) ReleaseCapture();
            InvalidateRect(w,nullptr,FALSE);
            SendMessageW(GetParent(w), WM_HSCROLL, TB_ENDTRACK, reinterpret_cast<LPARAM>(w));
        }
    }
    if (role==Choice && item->disabledOptions) {
        if (msg==CB_SETCURSEL && item->disabled(int(wp))) return CB_ERR;
        if (msg==CB_SELECTSTRING && item->disabled(int(SendMessageW(w,CB_FINDSTRING,wp,lp)))) return CB_ERR;
        // Never let incremental search or an endpoint key land on an unavailable backend.
        if (msg==WM_CHAR && wp>VK_SPACE) return 0;
        const bool first=msg==WM_KEYDOWN && (wp==VK_HOME || wp==VK_PRIOR);
        const bool last=msg==WM_KEYDOWN && (wp==VK_END || wp==VK_NEXT);
        int step=0;
        if (msg==WM_KEYDOWN && (wp==VK_UP || wp==VK_LEFT)) step=-1;
        if (msg==WM_KEYDOWN && (wp==VK_DOWN || wp==VK_RIGHT)) step=1;
        if (msg==WM_MOUSEWHEEL && !SendMessageW(w,CB_GETDROPPEDSTATE,0,0))
            step=GET_WHEEL_DELTA_WPARAM(wp)>0?-1:1;
        if (first || last || step) {
            const int count=int(SendMessageW(w,CB_GETCOUNT,0,0));
            const int selected=int(SendMessageW(w,CB_GETCURSEL,0,0));
            if (first || last) step=first?1:-1;
            int next=first?0:last?count-1:selected+step;
            while (next>=0 && next<count && item->disabled(next)) next+=step;
            if (next>=0 && next<count && next!=selected) {
                SendMessageW(w,CB_SETCURSEL,next,0);
                SendMessageW(GetParent(w),WM_COMMAND,MAKEWPARAM(GetDlgCtrlID(w),CBN_SELCHANGE),reinterpret_cast<LPARAM>(w));
            }
            return 0;
        }
    }
    // Stock BUTTON and STATIC can draw synchronously from WM_SETTEXT, focus
    // and check messages, bypassing the double buffer in WM_PAINT.
    const bool ownerDraw = role!=Choice && role!=Slider && role!=Timeline;
    if (ownerDraw && msg==WM_SETTEXT) {
        auto result=DefWindowProcW(w,msg,wp,lp);
        InvalidateRect(w,nullptr,FALSE);
        return result;
    }
    if (role==Radio || role==Toggle || role==AccentToggle || role==AutoToggle || role==Tab || role==Segment || role==ThemePreview) {
        if (msg==BM_GETCHECK) return item->active ? BST_CHECKED : BST_UNCHECKED;
        if (msg==BM_SETCHECK) {
            if (item->active!=(wp==BST_CHECKED)) {
                item->active=wp==BST_CHECKED;
                InvalidateRect(w,nullptr,FALSE);
            }
            return 0;
        }
    }
    if (msg==WM_ERASEBKGND) return 1;
    if (msg==WM_PAINT || msg==WM_PRINTCLIENT) {
        PAINTSTRUCT ps{};
        HDC target=msg==WM_PAINT?BeginPaint(w,&ps):reinterpret_cast<HDC>(wp);
        RECT r{};GetClientRect(w,&r);
        bufferedPaint(target, r, [&](HDC dc) { draw(w, dc, r, *item); });
        if (msg==WM_PAINT) EndPaint(w,&ps);
        return 0;
    }
    if (msg==WM_MOUSEMOVE && !item->hover && (GetWindowLongW(w,GWL_STYLE)&WS_TABSTOP)) {
        TRACKMOUSEEVENT t{sizeof(t),TME_LEAVE,w,0};
        TrackMouseEvent(&t);item->hover=true;InvalidateRect(w,nullptr,FALSE);
    }
    if (msg==WM_MOUSELEAVE) {item->hover=false;InvalidateRect(w,nullptr,FALSE);}
    if (msg==WM_SETTEXT || msg==WM_ENABLE || msg==WM_SETFOCUS || msg==WM_KILLFOCUS ||
        msg==CB_SETCURSEL || msg==TBM_SETPOS || (msg==WM_UPDATEUISTATE && GetFocus()==w) ||
        msg==WM_LBUTTONUP || msg==WM_LBUTTONDOWN || msg==WM_KEYUP ||
        (msg==WM_MOUSEMOVE && (wp & MK_LBUTTON))) {
        auto result=DefSubclassProc(w,msg,wp,lp);
        InvalidateRect(w,nullptr,FALSE);
        return result;
    }
    return DefSubclassProc(w,msg,wp,lp);
}

bool choiceMessage(const Skin& s,UINT msg,LPARAM lp) {
    if (msg==WM_MEASUREITEM) {
        auto* measure=reinterpret_cast<MEASUREITEMSTRUCT*>(lp);
        if (measure && measure->CtlType==ODT_COMBOBOX) {
            measure->itemHeight=s.px(32);
            return TRUE;
        }
    }
    if (msg==WM_DRAWITEM) {
        auto* drawItem=reinterpret_cast<DRAWITEMSTRUCT*>(lp);
        if (drawItem && drawItem->CtlType==ODT_COMBOBOX) {
            auto& d=*drawItem;
            auto item=state<Item>(d.hwndItem,itemProc);
            if (!item) return false;
            if (d.itemState & ODS_COMBOBOXEDIT) {
                InvalidateRect(d.hwndItem,nullptr,FALSE);
                return TRUE;
            }
            int index=static_cast<int>(d.itemID);
            bool disabled=item->disabled(index) || !IsWindowEnabled(d.hwndItem);
            bool selected=!disabled && (d.itemState & ODS_SELECTED);
            fill(d.hDC,d.rcItem,disabled?s.p.disabledField:selected?s.p.tint:s.p.field);
            auto n=SendMessageW(d.hwndItem,CB_GETLBTEXTLEN,index,0);
            if (n>=0) {
                std::wstring label(static_cast<size_t>(n)+1,L'\0');
                SendMessageW(d.hwndItem,CB_GETLBTEXT,index,reinterpret_cast<LPARAM>(label.data()));
                RECT r=d.rcItem;
                InflateRect(&r,-s.px(10),0);
                if (disabled) {
                    choiceIndicator(d.hDC,d.rcItem,s,true);
                    r.right-=s.px(24);
                }
                text(d.hDC,r,s.normal,disabled?s.p.disabled:selected?s.p.accent:s.p.ink,label.c_str(),
                     DT_LEFT|DT_SINGLELINE|DT_VCENTER);
            }
            return TRUE;
        }
    }
    return false;
}

LRESULT CALLBACK hostProc(HWND w, UINT msg, WPARAM wp, LPARAM lp, UINT_PTR id, DWORD_PTR ref) {
    auto& s=*reinterpret_cast<Skin*>(ref);
    if (msg == WM_TIMER && wp == 1) s.help.watchWarning(w);
    if (msg == WM_TIMER && wp == HoverHelp::timer) {
        s.help.tick(w, s.dpi, s.captionFont, s.p.surface, s.p.ink);
        return 0;
    }
    // Static captions and disabled controls can report motion to the host.
    if (msg == WM_COMMAND && lp && (HIWORD(wp) == CBN_DROPDOWN || HIWORD(wp) == CBN_SELENDOK ||
                                   HIWORD(wp) == CBN_SELENDCANCEL || HIWORD(wp) == CBN_CLOSEUP)) {
        HWND menu = reinterpret_cast<HWND>(lp);
        if (auto* item = state<Item>(menu,itemProc); item && item->role == Choice && item->glyph) {
            // Keep the toolbar caption stable as the pointer moves over the list.
            item->openSelection = HIWORD(wp) == CBN_DROPDOWN ? int(SendMessageW(menu,CB_GETCURSEL,0,0)) : CB_ERR;
            InvalidateRect(menu, nullptr, FALSE);
        }
    }
    if (msg == WM_MOUSEMOVE || (msg == WM_COMMAND && HIWORD(wp) == CBN_DROPDOWN))
        s.help.start(w);
    if (msg == WM_DESTROY || msg == WM_CANCELMODE || (msg == WM_ACTIVATE && LOWORD(wp) == WA_INACTIVE)
        || (msg == WM_COMMAND && HIWORD(wp) == CBN_CLOSEUP)) s.help.cancel(w);
    if (msg==WM_MOUSEWHEEL) {
        POINT point{short(LOWORD(lp)),short(HIWORD(lp))};
        HWND child=WindowFromPoint(point);
        if (child && GetParent(child)==w) {
            auto* item=state<Item>(child,itemProc);
            if (item && item->role==Dashboard && item->dashboard) return SendMessageW(child,msg,wp,lp);
        }
    }
    if (msg==WM_NCDESTROY) {
        RemoveWindowSubclass(w,hostProc,id);
        delete &s;
        return DefSubclassProc(w,msg,wp,lp);
    }
    if (choiceMessage(s,msg,lp)) return TRUE;
    if (msg==WM_DRAWITEM) {
        auto* drawItem=reinterpret_cast<DRAWITEMSTRUCT*>(lp);
        if (drawItem && (drawItem->CtlType==ODT_BUTTON || drawItem->CtlType==ODT_STATIC)
            && state<Item>(drawItem->hwndItem,itemProc)) {
            // Defer synchronous owner-draw requests until the command has settled.
            InvalidateRect(drawItem->hwndItem,nullptr,FALSE);
            return TRUE;
        }
    }
    if (msg==WM_CTLCOLORBTN && state<Item>(reinterpret_cast<HWND>(lp),itemProc))
        return reinterpret_cast<LRESULT>(GetStockObject(HOLLOW_BRUSH));
    if (msg==WM_CTLCOLORLISTBOX || msg==WM_CTLCOLOREDIT || msg==WM_CTLCOLORSTATIC) {
        auto dc=reinterpret_cast<HDC>(wp);
        auto child=reinterpret_cast<HWND>(lp);
        const bool enabled = IsWindowEnabled(child);
        SetTextColor(dc,enabled?s.p.ink:s.p.disabled);
        if (!enabled && msg == WM_CTLCOLORSTATIC) {
            SetBkColor(dc, s.p.disabledField);
            SetDCBrushColor(dc, s.p.disabledField);
            return reinterpret_cast<LRESULT>(GetStockObject(DC_BRUSH));
        }
        SetBkColor(dc,s.p.field);
        return reinterpret_cast<LRESULT>(s.field);
    }
    if (msg==WM_ERASEBKGND) return 1;
    if (msg==WM_PAINT || msg==WM_PRINTCLIENT) {
        PAINTSTRUCT ps{};
        HDC dc=msg==WM_PAINT?BeginPaint(w,&ps):reinterpret_cast<HDC>(wp);
        RECT r{};GetClientRect(w,&r);
        // Use the same bounds as the D3D host so resizing never exposes a light
        // flash behind the picture, or a dark margin around the controls.
        if(s.head) fill(dc,{0,0,r.right,s.head-1},s.p.surface);
        const auto surface = s.playback().surface;
        fill(dc,{0,s.head,s.split,s.videoTop},surface);
        fill(dc,{0,s.videoTop,s.split,s.videoBottom},s.idle ? s.playback().empty : videoBacking);
        fill(dc,{0,s.videoBottom,s.split,r.bottom},surface);
        fill(dc,{s.split,s.head,s.rail,r.bottom},s.p.surface);
        if(s.rail<r.right) {
            fill(dc,{s.rail+1,s.head,r.right,r.bottom},s.p.rail);
            fill(dc,{s.rail,s.head,s.rail+1,r.bottom},s.p.edge);
        }
        if(s.head) fill(dc,{0,s.head-1,r.right,s.head},s.p.edge);
        if(msg==WM_PAINT) EndPaint(w,&ps);
        return 0;
    }
    return DefSubclassProc(w,msg,wp,lp);
}
void matchFont(HWND w, Item& it) {
    auto& s=*it.skin;
    SendMessageW(w,WM_SETFONT,reinterpret_cast<WPARAM>(s.font(it.role)),FALSE);
    if(it.role==Number || it.role==Choice || it.role==Dashboard)
        SetWindowTheme(w,s.night?L"DarkMode_Explorer":L"Explorer",nullptr);
    if(it.role==Choice) {
        SendMessageW(w,CB_SETITEMHEIGHT,0,s.px(32));
        // Win32 adds a theme-dependent frame to the closed selection field.
        // Measure it so the exterior matches the other 36-DIP controls.
        SendMessageW(w,CB_SETITEMHEIGHT,static_cast<WPARAM>(-1),s.px(30));
        RECT bounds{};
        GetWindowRect(w,&bounds);
        int border=bounds.bottom-bounds.top-s.px(30);
        SendMessageW(w,CB_SETITEMHEIGHT,static_cast<WPARAM>(-1),s.px(36)-border);
    }
}
}

extern "C" int hal_ui_init(HWND parent) {
    auto s=std::make_unique<Skin>();
    Gdiplus::GdiplusStartupInput opts;
    if(Gdiplus::GdiplusStartup(&s->gdi,&opts,nullptr)!=Gdiplus::Ok) return 0;
    if(!SetWindowSubclass(parent,hostProc,1,reinterpret_cast<DWORD_PTR>(s.get()))) return 0;
    s.release();
    return 1;
}
namespace {
bool applyWindowTheme(HWND parent, Skin& s, bool night, ThemeId theme, int dpi, const wchar_t* face) {
    const bool switched = s.theme != theme;
    s.theme = theme;
    s.updateWindowIcons(parent);
    if(!switched && s.field && s.night==night && s.dpi==dpi && s.face==face) return false;
    s.help.cancel(parent);
    s.clear();
    s.dpi=dpi; s.night=night; s.p=night ? themeArt[theme].night : themeArt[theme].day; s.face=face;
    s.media = themedPlayback(theme, night);
    auto font=[&](int height,int weight,const wchar_t* name=nullptr){
        return CreateFontW(-s.px(height),0,0,0,weight,0,0,0,DEFAULT_CHARSET,OUT_DEFAULT_PRECIS,CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,DEFAULT_PITCH,name?name:face);
    };
    s.normal=font(14,400);s.bold=font(14,600);s.title=font(17,600);s.captionFont=font(13,400);
    s.icon=font(16,400,L"Segoe Fluent Icons");s.navIcon=font(20,400,L"Segoe Fluent Icons");
    s.large=font(32,400,L"Segoe Fluent Icons");
    s.field=CreateSolidBrush(s.p.field);
    BOOL value=night;
    DwmSetWindowAttribute(parent,DWMWA_USE_IMMERSIVE_DARK_MODE,&value,sizeof(value));
    if (theme != Teal || switched) {
        const COLORREF caption = theme != Teal ? s.p.rail : DWMWA_COLOR_DEFAULT;
        DwmSetWindowAttribute(parent, DWMWA_CAPTION_COLOR, &caption, sizeof(caption));
    }
    for(HWND child=GetWindow(parent,GW_CHILD);child;child=GetWindow(child,GW_HWNDNEXT)) {
        if(auto it=state<Item>(child,itemProc)) {
            matchFont(child,*it);
            if (it->layer) {
                it->layer.reset();
                if (IsWindowVisible(child)) presentOverlay(child, *it, it->opacity);
            }
            InvalidateRect(child,nullptr,FALSE);
        }
    }
    RedrawWindow(parent,nullptr,nullptr,RDW_INVALIDATE|RDW_NOCHILDREN);
    return true;
}
int styleControl(HWND w, Skin* skin, unsigned role, unsigned glyph) {
    auto item=std::make_unique<Item>(Item{skin,static_cast<Role>(role),static_cast<wchar_t>(glyph)});
    if(!skin || !SetWindowSubclass(w,itemProc,1,reinterpret_cast<DWORD_PTR>(item.get()))) return 0;
    matchFont(w,*item.release());
    return 1;
}

bool darkAppearance(unsigned mode) {
    DWORD lightApps=1,bytes=sizeof(lightApps);
    if(mode==0) RegGetValueW(HKEY_CURRENT_USER,L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        L"AppsUseLightTheme",RRF_RT_REG_DWORD,nullptr,&lightApps,&bytes);
    return mode==0?!lightApps:mode==2;
}

// Both dialogs create their localized controls at runtime and size them for
// the owner's monitor. Composite at the dialog level for CS_PARENTDC statics.
struct alignas(DWORD) DialogForm { DLGTEMPLATE dialog; WORD menu, windowClass, title; };
constexpr DialogForm dialogForm{{WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN | DS_CENTER | DS_MODALFRAME,
    WS_EX_COMPOSITED, 0, 0, 0, 320, 240}, 0, 0, 0};

HWND dialogChild(HWND parent, LPCWSTR type, DWORD style, int id, DWORD ex = 0, LPCWSTR label = L"") {
    return CreateWindowExW(ex, type, label, WS_CHILD | WS_VISIBLE | style, 0, 0, 0, 0,
        parent, reinterpret_cast<HMENU>(INT_PTR(id)), GetModuleHandleW(nullptr), nullptr);
}
}
#include "settings_ui.inl"
#include "reset_ui.inl"
extern "C" int hal_ui_theme(HWND parent, unsigned mode, unsigned theme, int dpi, const wchar_t* face) {
    auto& s=*state<Skin>(parent,hostProc);
    const bool modeChanged = s.appearance != mode;
    s.appearance = mode;
    const bool night = darkAppearance(mode);
    if(applyWindowTheme(parent,s,night,theme<ThemeCount ? ThemeId(theme) : Teal,dpi,face) || modeChanged) refreshSettings(parent);
    return night;
}
extern "C" int hal_ui_style(HWND w,unsigned role,unsigned glyph) {
    return styleControl(w,state<Skin>(GetParent(w),hostProc),role,glyph);
}
extern "C" void hal_ui_meters(HWND w, const wchar_t* const* labels, const wchar_t* const* values, const float* ratios) {
    auto* it = state<Item>(w,itemProc);
    if (!it || it->role!=Stats) return;
    if (!it->meters) it->meters = std::make_unique<std::array<Meter,6>>();
    bool changed=false;
    for (int i=0; i<6; ++i) {
        auto& m=(*it->meters)[i];
        if (m.title!=labels[i] || m.value!=values[i] || m.ratio!=ratios[i]) {
            m={labels[i],values[i],ratios[i]};
            changed=true;
        }
    }
    if (changed) {
        std::wstring summary;
        for (const auto& m : *it->meters) {
            if (!summary.empty()) summary += L"  ";
            summary += m.title + L" " + m.value;
        }
        SetWindowTextW(w,summary.c_str());
    }
}
extern "C" void hal_ui_dashboard(HWND w, const DashboardRowView* rows, size_t count, const float* curves) {
    auto* it=state<Item>(w,itemProc);
    if (!it || it->role!=Dashboard) return;
    if (!it->dashboard) it->dashboard=std::make_unique<DashboardData>();
    setDashboard(w,*it->dashboard,rows,count,curves);
}
extern "C" void hal_ui_state(HWND w,int active,unsigned glyph) {
    auto& it=*state<Item>(w,itemProc);
    if(it.active==(active!=0) && (!glyph || it.glyph==glyph)) return;
    it.active=active!=0;
    it.layer.reset();
    if(glyph) it.glyph=static_cast<wchar_t>(glyph);
    InvalidateRect(w,nullptr,FALSE);
}
extern "C" int hal_ui_overlay(HWND w, BYTE opacity) {
    auto* item = state<Item>(w, itemProc);
    return item && (item->role == FullscreenHint || item->role == RateWarning || item->role == FpsOverlay) && presentOverlay(w, *item, opacity);
}
extern "C" void hal_ui_tip(HWND w, HWND caption, int row, const wchar_t* text) {
    if (auto* item = state<Item>(w, itemProc)) {
        item->has_help = true;
        if (caption) {
            if (auto* label = state<Item>(caption, itemProc)) label->has_help = true;
        }
        item->skin->help.add(w, caption, item->role == RateWarning ? HoverHelp::warningRow : row, text);
    }
}
extern "C" void hal_ui_disable_options(HWND w,UINT mask) {
    auto& it=*state<Item>(w,itemProc);
    if (it.disabledOptions==mask) return;
    it.disabledOptions=mask;
    COMBOBOXINFO info{sizeof(info)};
    if (GetComboBoxInfo(w,&info)) {
        if (mask) SetWindowSubclass(info.hwndList,listProc,1,reinterpret_cast<DWORD_PTR>(w));
        else RemoveWindowSubclass(info.hwndList,listProc,1);
        InvalidateRect(info.hwndList,nullptr,FALSE);
    }
}
extern "C" void hal_ui_layout(HWND parent,int header,int split,int rail,int videoTop,int videoBottom,int idle) {
    auto& s=*state<Skin>(parent,hostProc);
    if(s.head==header && s.split==split && s.rail==rail && s.videoTop==videoTop && s.videoBottom==videoBottom && s.idle==bool(idle)) return;
    s.idle=bool(idle);
    s.head=header;s.split=split;s.rail=rail;
    s.videoTop=videoTop; s.videoBottom=videoBottom;
    InvalidateRect(parent,nullptr,FALSE);
}
extern "C" int hal_ui_measure(HWND w,const wchar_t* str) {
    auto& it=*state<Item>(w,itemProc);
    auto dc=GetDC(w);auto old=SelectObject(dc,it.skin->font(it.role));
    RECT rect{};
    DrawTextW(dc,str,-1,&rect,DT_NOPREFIX|DT_SINGLELINE|DT_CALCRECT);
    SelectObject(dc,old);ReleaseDC(w,dc);
    return rect.right;
}
// Measure the closed toolbar choices in the face used by each locale, without
// switching the visible controls to that language. Called once per DPI change.
extern "C" int hal_ui_menu_width(HWND w, const wchar_t* face, const wchar_t* const* labels, size_t count) {
    const auto& skin = *state<Item>(w, itemProc)->skin;
    LOGFONTW lf{};
    GetObjectW(skin.normal, sizeof(lf), &lf);
    wcscpy_s(lf.lfFaceName, face);
    auto font = CreateFontIndirectW(&lf);
    auto dc = GetDC(w);
    auto old = SelectObject(dc, font ? font : skin.normal);
    LONG width = 0;
    for (size_t i = 0; i < count; ++i) {
        RECT rect{};
        DrawTextW(dc, labels[i], -1, &rect, DT_NOPREFIX | DT_SINGLELINE | DT_CALCRECT);
        width = std::max(width, rect.right);
    }
    SelectObject(dc, old);
    ReleaseDC(w, dc);
    if (font) DeleteObject(font);
    return width;
}
// Probe the monitor independently of the requested effect. In the worker the
// DXGI HDR flag is intentionally sampled only after RTX HDR has been requested.
extern "C" int hal_ui_hdr(HWND w, UINT* peak) {
    *peak = 0;
    using Microsoft::WRL::ComPtr;
    auto monitor=MonitorFromWindow(w,MONITOR_DEFAULTTONEAREST);
    ComPtr<IDXGIFactory1> factory;
    if(FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return -1;
    ComPtr<IDXGIAdapter1> adapter;
    for(UINT i=0;factory->EnumAdapters1(i,&adapter)==S_OK;i++) {
        ComPtr<IDXGIOutput> out;
        for(UINT j=0;adapter->EnumOutputs(j,&out)==S_OK;j++) {
            ComPtr<IDXGIOutput6> output;
            DXGI_OUTPUT_DESC1 desc{};
            if(SUCCEEDED(out.As(&output)) && SUCCEEDED(output->GetDesc1(&desc)) && desc.Monitor==monitor) {
                if (desc.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) return 0;
                if (desc.MaxLuminance >= 100 && desc.MaxLuminance <= 10000) *peak = UINT(desc.MaxLuminance + .5f);
                return 1;
            }
        }
    }
    return -1;
}
