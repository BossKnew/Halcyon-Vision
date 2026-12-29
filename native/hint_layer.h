#pragma once

// A premultiplied bitmap lets DWM blend the backing over live video without
// dimming the lettering. During a fade only SourceConstantAlpha changes.
class HintLayer {
    HDC dc = CreateCompatibleDC(nullptr);
    HBITMAP dib = nullptr;
    BYTE* pixels = nullptr;
    SIZE size;

public:
    static constexpr BYTE backingAlpha = (255 * 75 + 50) / 100;

    HintLayer(int width, int height) : size{width, height} {
        BITMAPINFO info{};
        auto& h = info.bmiHeader;
        h.biSize = sizeof(h);
        h.biWidth = width;
        h.biHeight = -height;
        h.biPlanes = 1;
        h.biBitCount = 32;
        void* data = nullptr;
        dib = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &data, nullptr, 0);
        if (dc && dib && SelectObject(dc, dib)) pixels = static_cast<BYTE*>(data);
    }
    HintLayer(const HintLayer&) = delete;
    HintLayer& operator=(const HintLayer&) = delete;
    ~HintLayer() {
        if (dc) DeleteDC(dc);
        if (dib) DeleteObject(dib);
    }

    template<class Paint>
    void paint(int radius, COLORREF backing, Paint foreground) {
        using namespace Gdiplus;
        if (!pixels) return;
        const int w = size.cx, h = size.cy;
        Bitmap bitmap(w, h, w * 4, PixelFormat32bppPARGB, pixels);
        Graphics g(&bitmap);
        g.Clear(Color(0, 0, 0, 0));
        g.SetSmoothingMode(SmoothingModeAntiAlias);
        g.SetPixelOffsetMode(PixelOffsetModeHalf);
        const int d = std::min({2 * radius, w, h});
        GraphicsPath path;
        path.AddArc(0, 0, d, d, 180, 90);
        path.AddArc(w - d, 0, d, d, 270, 90);
        path.AddArc(w - d, h - d, d, d, 0, 90);
        path.AddArc(0, h - d, d, d, 90, 90);
        path.CloseFigure();
        SolidBrush fill(Color(backingAlpha, GetRValue(backing), GetGValue(backing), GetBValue(backing)));
        g.FillPath(&fill, &path);
        foreground(g);
    }

    static SIZE measure(HFONT face, const wchar_t* value, int maxWidth) {
        HDC dc = CreateCompatibleDC(nullptr);
        auto old = SelectObject(dc, face);
        RECT bounds{0, 0, maxWidth, 0};
        DrawTextW(dc, value, -1, &bounds, DT_NOPREFIX | DT_WORDBREAK | DT_CALCRECT);
        SelectObject(dc, old);
        DeleteDC(dc);
        return {bounds.right, bounds.bottom};
    }

    void label(int radius, COLORREF backing, HFONT face, COLORREF ink, const wchar_t* value, int x = 0, int y = 0) {
        paint(radius, backing, [](auto&) {});
        // Use the same font fallback and metrics as the rest of the UI, including
        // the warning glyph. GDI writes no alpha, so draw a coverage mask first.
        HintLayer mask(size.cx, size.cy);
        if (!pixels || !mask.pixels) return;
        PatBlt(mask.dc, 0, 0, size.cx, size.cy, BLACKNESS);
        auto old = SelectObject(mask.dc, face);
        SetBkMode(mask.dc, TRANSPARENT);
        SetTextColor(mask.dc, RGB(255, 255, 255));
        RECT area{x, y, size.cx - x, size.cy - y};
        DrawTextW(mask.dc, value, -1, &area, DT_NOPREFIX | (x ? DT_WORDBREAK :
            DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS));
        SelectObject(mask.dc, old);
        GdiFlush();
        const BYTE color[]{GetBValue(ink), GetGValue(ink), GetRValue(ink), 255};
        for (int i = 0; i < size.cx * size.cy * 4; i += 4) {
            const BYTE* p = mask.pixels + i;
            const int coverage = (p[0] + 2 * p[1] + p[2] + 2) / 4;
            if (!coverage) continue;
            for (int c = 0; c < 4; ++c) {
                auto& channel = pixels[i + c];
                channel = BYTE((color[c] * coverage + channel * (255 - coverage) + 127) / 255);
            }
        }
    }

    void clear() {
        if (pixels) ZeroMemory(pixels, size_t(size.cx) * size.cy * 4);
    }

    bool present(HWND window, BYTE opacity, POINT* position = nullptr) {
        POINT origin{};
        BLENDFUNCTION blend{AC_SRC_OVER, 0, opacity, AC_SRC_ALPHA};
        return pixels && UpdateLayeredWindow(window, nullptr, position, &size, dc, &origin, 0, &blend, ULW_ALPHA);
    }

    void print(HDC target, BYTE opacity) const {
        if (pixels) GdiAlphaBlend(target, 0, 0, size.cx, size.cy, dc, 0, 0, size.cx, size.cy,
            {AC_SRC_OVER, 0, opacity, AC_SRC_ALPHA});
    }
};
