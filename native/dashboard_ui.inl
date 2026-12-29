// Included in ui.cpp with the host's palette, fonts, and double-buffered paint helpers.
// Row tags and view layout must match src/ui/dashboard.rs.
enum class DashboardKind : unsigned { Section, Row, Total, Subheading, Timing, Ring, Fps };
enum class DashBadge : unsigned { None, On, Off, Warning };
using DK = DashboardKind;
struct DashboardRowView { DK kind; DashBadge badge; float fraction; const wchar_t* label; const wchar_t* value; const wchar_t* extra; };
struct DashboardRow {
    DK kind;
    DashBadge badge;
    float fraction;
    std::wstring label, value, extra;
    RECT box{};
    int column = 0;
};
struct DashboardData {
    std::vector<DashboardRow> rows;
    std::vector<RECT> cards;
    std::array<std::array<float,31>,2> curves{};
    std::wstring accessible;
    int width = -1, dpi = 0, content = 0, wheelRemainder = 0;
};

void setDashboard(HWND w, DashboardData& d, const DashboardRowView* rows, size_t count, const float* curves) {
    bool changed = d.rows.size()!=count;
    bool graphChanged=false;
    d.rows.resize(count);
    for (size_t i=0;i<count;++i) {
        auto& dest=d.rows[i];
        const auto& src=rows[i];
        if (dest.kind!=src.kind || dest.badge!=src.badge || dest.label!=src.label || dest.value!=src.value || dest.extra!=src.extra) {
            dest={src.kind,src.badge,src.fraction,src.label,src.value,src.extra};
            changed=true;
        } else if (dest.fraction!=src.fraction) {
            dest.fraction=src.fraction;
            graphChanged=true;
        }
    }
    for (auto& line : d.curves) {
        if (!std::equal(line.begin(),line.end(),curves)) {
            std::copy_n(curves,line.size(),line.begin()); graphChanged=true;
        }
        curves+=line.size();
    }
    if (changed) {
        d.width=-1;
        std::wstring summary;
        for (const auto& row : d.rows) {
            summary+=row.label;
            if (!row.value.empty()) { summary+=L"  "; summary+=row.value; }
            if (!row.extra.empty()) { summary+=row.kind==DK::Fps?L"  1% Low  ":L"  "; summary+=row.extra; }
            summary+=L"\r\n";
        }
        if (summary!=d.accessible) { d.accessible=std::move(summary); SetWindowTextW(w,d.accessible.c_str()); }
    }
    if (changed || graphChanged) InvalidateRect(w,nullptr,FALSE);
}

int wrappedHeight(HDC dc, HFONT font, const std::wstring& str, int width) {
    RECT r{0,0,std::max(1,width),0};
    auto previous=SelectObject(dc,font);
    DrawTextW(dc,str.c_str(),-1,&r,DT_NOPREFIX|DT_CALCRECT|DT_WORDBREAK|DT_EDITCONTROL);
    SelectObject(dc,previous);
    return int(r.bottom);
}
struct DashCells { RECT key, val, track; };
// Leave room for the status marker and both margins when wrapping long mode names.
int dashBadgePadding(const Skin& s) { return s.px(18)+s.px(8); }
int dashboardTextWidth(HDC dc, const std::wstring& value) {
    SIZE extent{};
    GetTextExtentPoint32W(dc,value.data(),int(value.size()),&extent);
    return extent.cx;
}
DashCells dashCells(HDC dc, const Skin& s, const DashboardRow& row, RECT r) {
    const int right=r.right-s.px(12), left=r.left+s.px(12), gap=s.px(8);
    if (row.kind==DK::Timing || row.kind==DK::Total) {
        const int start=left+(right-left)*40/100;
        const int end=right-s.px(77);
        const int y=(r.top+r.bottom-s.px(5))/2;
        return {{left,r.top,start-gap,r.bottom},{end+gap,r.top,right,r.bottom},{start,y,end,y+s.px(5)}};
    }
    auto old=SelectObject(dc,s.captionFont);
    int available=std::max(0,right-left-gap);
    int valueWidth=dashboardTextWidth(dc,row.value);
    if (row.badge!=DashBadge::None) valueWidth=std::max(s.px(52),valueWidth+dashBadgePadding(s));
    if (row.kind==DK::Section) SelectObject(dc,s.bold);
    int keyWidth=std::min(dashboardTextWidth(dc,row.label),std::max(available*40/100,available-valueWidth));
    SelectObject(dc,old);
    int valueLeft=left+keyWidth+gap;
    if (row.badge!=DashBadge::None) valueLeft=std::max(valueLeft,right-valueWidth);
    return {{left,r.top,left+keyWidth,r.bottom},{valueLeft,r.top,right,r.bottom},{}};
}
int dashRowHeight(HDC dc, const Skin& s, const DashboardRow& row, int width) {
    const bool badge=row.badge!=DashBadge::None;
    if (row.kind==DK::Section && !badge) return s.px(29);
    if (row.kind==DK::Subheading) return s.px(27);
    if (row.kind==DK::Fps) return s.px(115);
    auto cells=dashCells(dc,s,row,{0,0,width,0});
    int keyHeight=wrappedHeight(dc,row.kind==DK::Section?s.bold:s.captionFont,row.label,cells.key.right-cells.key.left);
    int valHeight=wrappedHeight(dc,s.captionFont,row.value,cells.val.right-cells.val.left-(badge?dashBadgePadding(s):0));
    return std::max({s.px(row.kind==DK::Section?29:22),keyHeight+s.px(5),valHeight+s.px(badge?6:5)});
}

void layoutDashboard(HDC dc, const Skin& s, DashboardData& d, int width) {
    d.cards.clear();
    d.width=width; d.dpi=s.dpi;
    const int gap=s.px(7), inset=s.px(7);
    const int w=std::max(1,width-s.px(4));
    int y=0, column=0;
    for (auto& row : d.rows) {
        if (row.kind==DK::Section || d.cards.empty()) {
            if (!d.cards.empty()) y=d.cards.back().bottom+gap;
            d.cards.push_back({0,y,w,y});
            column=0;
        }
        if (row.kind==DK::Ring) {
            // The four resource readings share one row, also at fractional DPI.
            const int span=w-2*inset;
            const int height=std::min(s.px(59),span/4-s.px(6))+s.px(24);
            row.column=column;
            row.box={inset+span*column/4,y,inset+span*(column+1)/4,y+height};
            if (++column==4) y+=height;
        } else {
            row.box={0,y,w,y+dashRowHeight(dc,s,row,w)};
            y=row.box.bottom;
        }
        d.cards.back().bottom=row.box.bottom+s.px(6);
    }
    d.content=d.cards.empty()?0:d.cards.back().bottom;
}

void dashboardRing(HDC dc, const Skin& s, RECT r, const DashboardRow& row) {
    const COLORREF colors[] = {
        s.p.accent, s.night?RGB(126,180,255):RGB(47,102,171),
        s.night?RGB(189,162,255):RGB(121,81,182), s.night?RGB(255,198,106):RGB(165,99,13)
    };
    const int size=r.bottom-r.top-s.px(24);
    const int x=(r.left+r.right-size)/2, y=r.top+s.px(1);
    const float stroke=4.5f*s.dpi/96.f;
    {
        using namespace Gdiplus;
        Graphics g(dc);
        g.SetSmoothingMode(SmoothingModeAntiAlias);
        g.SetPixelOffsetMode(PixelOffsetModeHalf);
        const RectF bounds(x+stroke/2,y+stroke/2,size-stroke,size-stroke);
        auto ink=[](COLORREF c) { return Color(GetRValue(c),GetGValue(c),GetBValue(c)); };
        Pen track(ink(s.p.edge),stroke), arc(ink(colors[row.column]),stroke);
        g.DrawEllipse(&track,bounds);
        if (row.fraction>=1.f) g.DrawEllipse(&arc,bounds);
        else if (row.fraction>0.f) {
            arc.SetStartCap(LineCapRound);
            arc.SetEndCap(LineCapRound);
            g.DrawArc(&arc,bounds,-90.f,360.f*row.fraction);
        }
    }
    constexpr UINT center=DT_SINGLELINE|DT_CENTER|DT_VCENTER;
    text(dc,{x,y,x+size,y+size},s.bold,row.fraction<0?s.p.muted:s.p.ink,row.value.c_str(),center);
    text(dc,{r.left,y+size+s.px(2),r.right,r.bottom},s.captionFont,s.p.muted,row.label.c_str(),center);
}

void dashboardGraph(HDC dc,const Skin& s,RECT r,const DashboardRow& row,const DashboardData& d) {
    COLORREF first=s.p.accent;
    COLORREF second=s.night?RGB(255,198,106):RGB(159,92,0);
    int left=r.left+s.px(12), right=r.right-s.px(12);
    int top=r.top+s.px(41), bottom=r.bottom-s.px(18);
    constexpr UINT leftText=DT_SINGLELINE|DT_LEFT|DT_VCENTER, rightText=DT_SINGLELINE|DT_RIGHT|DT_VCENTER;
    // Leave the wider column for the full "1% Low" label and both decimals.
    int mid=left+(right-left)*42/100;
    auto legend=[&](int x,int end,COLORREF color,const std::wstring& name,const std::wstring& value,const wchar_t* window) {
        roundBox(dc,{x,r.top+s.px(9),x+s.px(11),r.top+s.px(12)},s.px(2),color);
        const auto label=name+L"  "+value;
        const auto old=SelectObject(dc,s.bold);
        const auto font=dashboardTextWidth(dc,label)<=end-x-s.px(16)?s.bold:s.captionFont;
        SelectObject(dc,old);
        text(dc,{x+s.px(15),r.top,end,r.top+s.px(21)},font,color,label.c_str(),leftText);
        text(dc,{x+s.px(15),r.top+s.px(19),end,r.top+s.px(35)},s.captionFont,s.p.muted,window,leftText);
    };
    legend(left,mid,first,L"FPS",row.value,L"2 s");
    legend(mid,right,second,L"1% Low",row.extra,L"200 ms \u00b7 10 s");
    float peak=1.f, ceiling=30.f;
    for(const auto& line:d.curves) for(float v:line) peak=std::max(peak,v);
    while(ceiling<peak*1.05f) ceiling+=ceiling<120.f?30.f:ceiling/2.f;
    left+=s.px(31); right-=s.px(3);
    for(int i=0;i<3;++i) {
        int y=top+(bottom-top)*i/2;
        fill(dc,{left,y,right,y+1},s.p.edge);
        auto label=std::to_wstring(int(ceiling*(2-i)/2));
        text(dc,{r.left+s.px(3),y-s.px(8),left-s.px(4),y+s.px(8)},s.captionFont,s.p.muted,label.c_str(),rightText);
    }
    for(int i=0;i<4;++i) {
        int x=left+(right-left)*i/3;
        fill(dc,{x,top,x+1,bottom},s.p.edge);
    }
    text(dc,{left,bottom+1,right,r.bottom},s.captionFont,s.p.muted,L"-30 s",leftText);
    text(dc,{left,bottom+1,right,r.bottom},s.captionFont,s.p.muted,L"0 s",rightText);
    using namespace Gdiplus;
    Graphics g(dc); g.SetSmoothingMode(SmoothingModeAntiAlias);
    auto line=[&](int j,COLORREF color,bool dashed) {
        Color ink(GetRValue(color),GetGValue(color),GetBValue(color));
        Pen pen(ink,(dashed?1.55f:2.2f)*s.dpi/96.f);
        if(dashed) pen.SetDashStyle(DashStyleDash);
        SolidBrush dot(ink);
        PointF previous{};
        bool have=false;
        for(size_t i=0;i<d.curves[j].size();++i) {
            float v=d.curves[j][i];
            if(!std::isfinite(v) || v<0) { have=false; continue; }
            PointF point(float(left)+(right-left)*float(i)/30.f,bottom-(bottom-top)*std::clamp(v/ceiling,0.f,1.f));
            if(have) g.DrawLine(&pen,previous,point);
            if(!have || i+1==d.curves[j].size()) {
                float radius=(dashed?1.5f:2.0f)*s.dpi/96.f;
                g.FillEllipse(&dot,point.X-radius,point.Y-radius,2*radius,2*radius);
            }
            have=true; previous=point;
        }
    };
    line(0,first,false);
    line(1,second,true);
}

struct DashBadgeColors { COLORREF ink, background; };
DashBadgeColors dashBadgeColors(bool night, DashBadge badge) {
    if (badge==DashBadge::On)
        return night ? DashBadgeColors{RGB(103,239,189),RGB(23,79,67)} : DashBadgeColors{RGB(0,100,74),RGB(206,243,228)};
    if (badge==DashBadge::Off)
        return night ? DashBadgeColors{RGB(255,172,170),RGB(89,52,62)} : DashBadgeColors{RGB(161,45,69),RGB(255,226,229)};
    return night ? DashBadgeColors{RGB(255,209,124),RGB(87,68,37)} : DashBadgeColors{RGB(131,71,0),RGB(255,237,200)};
}

void paintDashBadge(HDC dc,const Skin& s,RECT box,const DashboardRow& row) {
    const auto colors=dashBadgeColors(s.night,row.badge);
    const int h=wrappedHeight(dc,s.captionFont,row.value,box.right-box.left-dashBadgePadding(s));
    const int center=(box.top+box.bottom)/2;
    const int height=std::max(s.px(18),h+s.px(2));
    box.top=center-height/2;
    box.bottom=box.top+height;
    roundBox(dc,box,s.px(7),colors.background);
    const int radius=s.px(3), x=box.left+s.px(10);
    RECT marker{x-radius,center-radius,x+radius,center+radius};
    roundBox(dc,marker,radius,colors.ink);
    if(row.badge==DashBadge::Off) {
        InflateRect(&marker,-s.px(1),-s.px(1));
        roundBox(dc,marker,radius,colors.background);
    }
    text(dc,{box.left+s.px(18),center-h/2,box.right-s.px(8),center-h/2+h},s.captionFont,colors.ink,
        row.value.c_str(),DT_WORDBREAK|DT_EDITCONTROL|DT_CENTER);
}

void paintDashboard(HWND w,HDC dc,RECT area,const Skin& s,DashboardData& d) {
    if(d.width!=area.right || d.dpi!=s.dpi) layoutDashboard(dc,s,d,area.right);
    SCROLLINFO si{sizeof(si),SIF_RANGE|SIF_PAGE,0,std::max(0,d.content-1),UINT(area.bottom)};
    SCROLLINFO current{sizeof(current),SIF_ALL};
    GetScrollInfo(w,SB_VERT,&current);
    if(current.nMax!=si.nMax || current.nPage!=si.nPage) SetScrollInfo(w,SB_VERT,&si,TRUE);
    int offset=GetScrollPos(w,SB_VERT);
    const auto& p=s.p;
    for(auto box:d.cards) {
        OffsetRect(&box,0,-offset);
        if(box.bottom<0 || box.top>=area.bottom) continue;
        paintCard(dc,box,s);
    }
    for(const auto& row:d.rows) {
        RECT r=row.box; OffsetRect(&r,0,-offset);
        if(r.bottom<0 || r.top>=area.bottom) continue;
        constexpr UINT single=DT_SINGLELINE|DT_VCENTER;
        if(row.kind==DK::Section && row.badge==DashBadge::None) {
            RECT heading{r.left+s.px(12),r.top,r.right-s.px(12),r.bottom};
            if(!row.value.empty()) {
                text(dc,heading,s.captionFont,p.muted,row.value.c_str(),single|DT_RIGHT);
                const auto old=SelectObject(dc,s.captionFont);
                heading.right-=dashboardTextWidth(dc,row.value)+s.px(6);
                SelectObject(dc,old);
            }
            text(dc,heading,s.bold,p.ink,row.label.c_str(),single);
        } else if(row.kind==DK::Subheading) {
            RECT heading{r.left+s.px(12),r.top+s.px(5),r.right-s.px(12),r.bottom};
            fill(dc,{heading.left,r.top+s.px(3),heading.right,r.top+s.px(3)+1},p.edge);
            text(dc,heading,s.captionFont,p.muted,row.value.c_str(),single|DT_RIGHT);
            text(dc,heading,s.captionFont,s.night?RGB(126,180,255):RGB(47,102,171),row.label.c_str(),single);
        } else if(row.kind==DK::Fps) {
            dashboardGraph(dc,s,r,row,d);
        } else if(row.kind==DK::Ring) {
            dashboardRing(dc,s,r,row);
        } else {
            auto cells=dashCells(dc,s,row,r);
            auto wrap=[&](RECT rc,const std::wstring& str,COLORREF ink,bool right) {
                HFONT font=row.kind==DK::Section?s.bold:s.captionFont;
                int h=wrappedHeight(dc,font,str,rc.right-rc.left);
                rc.top+=std::max(0,(int(rc.bottom-rc.top)-h)/2);
                text(dc,rc,font,ink,str.c_str(),DT_WORDBREAK|DT_EDITCONTROL|(right?DT_RIGHT:DT_LEFT));
            };
            wrap(cells.key,row.label,row.kind==DK::Section?p.ink:p.muted,false);
            if(row.kind==DK::Timing || row.kind==DK::Total) {
                auto bar=cells.track;
                roundBox(dc,bar,s.px(3),p.edge);
                if(row.fraction>0.f && bar.right>bar.left) {
                    int length=std::max(s.px(2),int(std::lround((bar.right-bar.left)*row.fraction)));
                    bar.right=bar.left+length;
                    roundBox(dc,bar,s.px(3),row.kind==DK::Total?p.accent:(s.night?RGB(126,180,255):RGB(47,102,171)));
                }
                wrap(cells.val,row.value,row.fraction<0?p.muted:p.ink,true);
            } else if(row.badge!=DashBadge::None) {
                paintDashBadge(dc,s,cells.val,row);
            } else {
                wrap(cells.val,row.value,p.ink,true);
            }
        }
    }
    if(GetFocus()==w && !(SendMessageW(w,WM_QUERYUISTATE,0,0)&UISF_HIDEFOCUS)) DrawFocusRect(dc,&area);
}

template<class OnScroll>
bool scrollInput(HWND w,UINT msg,WPARAM wp,const Skin& s,int& wheelRemainder,LRESULT& result,OnScroll onScroll) {
    if(msg==WM_LBUTTONDOWN) { SetFocus(w); return true; }
    if(msg==WM_GETDLGCODE) { result=DLGC_WANTARROWS; return true; }
    if(msg!=WM_VSCROLL && msg!=WM_MOUSEWHEEL && msg!=WM_KEYDOWN) return false;
    SCROLLINFO si{sizeof(si),SIF_ALL}; GetScrollInfo(w,SB_VERT,&si);
    int pos=si.nPos, line=s.px(22), page=std::max(line,int(si.nPage)-line);
    if(msg==WM_MOUSEWHEEL) {
        UINT lines=3; SystemParametersInfoW(SPI_GETWHEELSCROLLLINES,0,&lines,0);
        wheelRemainder+=GET_WHEEL_DELTA_WPARAM(wp);
        pos-=(wheelRemainder/WHEEL_DELTA)*(lines==WHEEL_PAGESCROLL?page:int(lines)*line);
        wheelRemainder%=WHEEL_DELTA;
    } else if(msg==WM_VSCROLL) {
        switch(LOWORD(wp)) {
            case SB_LINEUP: pos-=line; break; case SB_LINEDOWN: pos+=line; break;
            case SB_PAGEUP: pos-=page; break; case SB_PAGEDOWN: pos+=page; break;
            case SB_TOP: pos=0; break; case SB_BOTTOM: pos=si.nMax; break;
            case SB_THUMBTRACK: case SB_THUMBPOSITION: pos=si.nTrackPos; break;
            default: return true;
        }
    } else {
        switch(wp) {
            case VK_UP: pos-=line; break; case VK_DOWN: pos+=line; break;
            case VK_PRIOR: pos-=page; break; case VK_NEXT: pos+=page; break;
            case VK_HOME: pos=0; break; case VK_END: pos=si.nMax; break;
            default: return false;
        }
    }
    // nMax is inclusive. Avoid repainting at either edge or when the page fits.
    const int last=std::max(si.nMin,si.nMax-std::max(0,int(si.nPage)-1));
    pos=std::clamp(pos,si.nMin,last);
    if(pos!=si.nPos) {
        si.fMask=SIF_POS; si.nPos=pos;
        SetScrollInfo(w,SB_VERT,&si,TRUE);
        onScroll();
    }
    return true;
}
