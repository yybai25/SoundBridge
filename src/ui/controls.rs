use std::{cell::RefCell, ffi::c_void, mem::size_of, ptr};

use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{
        BeginPaint, DC_BRUSH, DC_PEN, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX,
        DT_SINGLELINE, DT_VCENTER, DrawTextW, EndPaint, FillRect, GetStockObject, HBRUSH, HDC,
        HOLLOW_BRUSH, InvalidateRect, NULL_PEN, PAINTSTRUCT, Polyline, RestoreDC, RoundRect,
        SaveDC, ScreenToClient, SelectObject, SetBkMode, SetDCBrushColor, SetDCPenColor,
        SetTextColor, TRANSPARENT,
    },
    UI::{
        Controls::{
            BST_CHECKED, BST_HOT, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDIS_DISABLED, CDIS_HOT,
            CDIS_SELECTED, CDRF_NOTIFYITEMDRAW, CDRF_SKIPDEFAULT, NMCUSTOMDRAW, SetWindowTheme,
            TBCD_CHANNEL, TBCD_THUMB, TBM_GETTHUMBRECT, TOOLTIPS_CLASSW, TTF_IDISHWND,
            TTF_SUBCLASS, TTM_ADDTOOLW, TTM_DELTOOLW, TTS_NOPREFIX, TTTOOLINFOW, WM_MOUSELEAVE,
        },
        Input::KeyboardAndMouse::{
            GetFocus, IsWindowEnabled, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging as wm,
    },
};
use windows::core::{PCWSTR, PWSTR, Result, w};
use wm::{
    BM_GETCHECK, BM_GETSTATE, BST_PUSHED, CreateWindowExW, DestroyWindow, UISF_HIDEFOCUS,
    WINDOW_STYLE, WM_QUERYUISTATE, WS_EX_NOACTIVATE, WS_EX_TOPMOST, WS_POPUP,
};

use super::{
    Action, Surface, THEME_STRINGS,
    layout::{Font, Icon, Item, Widget, volume_glyph},
    paint::{Look, scale},
    palette::blend,
    send,
};

pub(super) fn tooltip_label(item: &Item) -> Option<&str> {
    match item.widget {
        Widget::Mute => Some(crate::strings::get(
            "MuteButton.[using:Microsoft.UI.Xaml.Controls]ToolTipService.ToolTip",
        )),
        Widget::Button(Action::Exit) => Some(crate::strings::get(
            "ExitButton.[using:Microsoft.UI.Xaml.Controls]ToolTipService.ToolTip",
        )),
        Widget::Button(Action::Settings) => Some(&item.text),
        Widget::Button(Action::OpenUri(_)) if item.bounds.w <= 44 => Some(&item.text),
        _ => None,
    }
}

/// Owns one native tooltip and the text buffers referenced by its HWND tools.
pub(super) struct Tooltip {
    owner: HWND,
    hwnd: HWND,
    labels: RefCell<Vec<(HWND, Vec<u16>)>>,
}

impl Tooltip {
    pub(super) fn new(owner: HWND) -> Option<Self> {
        // SAFETY: The system tooltip class is registered and owner is this thread's live window.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                TOOLTIPS_CLASSW,
                PCWSTR::null(),
                WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX),
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                None,
                None,
            )
        }
        .ok()?;
        Some(Self {
            owner,
            hwnd,
            labels: RefCell::new(Vec::new()),
        })
    }

    pub(super) fn style(&self, dark: bool) {
        let theme = if dark {
            w!("DarkMode_Explorer")
        } else {
            w!("Explorer")
        };
        // SAFETY: The tooltip is live and the theme name is a static, terminated string.
        let _ = unsafe { SetWindowTheme(self.hwnd, theme, PCWSTR::null()) };
    }

    pub(super) fn add(&self, child: HWND, label: &str) {
        let mut text: Vec<u16> = label.encode_utf16().chain([0]).collect();
        let mut tool = self.tool(child);
        tool.lpszText = PWSTR(text.as_mut_ptr());
        if send(self.hwnd, TTM_ADDTOOLW, 0, (&raw const tool) as isize) != 0 {
            self.labels.borrow_mut().push((child, text));
        }
    }

    pub(super) fn remove(&self, child: HWND) {
        let mut labels = self.labels.borrow_mut();
        let Some(index) = labels.iter().position(|(hwnd, _)| *hwnd == child) else {
            return;
        };
        let (_, text) = labels.swap_remove(index);
        drop(labels);
        let tool = self.tool(child);
        send(self.hwnd, TTM_DELTOOLW, 0, (&raw const tool) as isize);
        drop(text);
    }

    fn tool(&self, child: HWND) -> TTTOOLINFOW {
        TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_IDISHWND | TTF_SUBCLASS,
            hwnd: self.owner,
            uId: child.0 as usize,
            ..Default::default()
        }
    }
}

impl Drop for Tooltip {
    fn drop(&mut self) {
        // SAFETY: The Surface drops its tooltip before it destroys the owner and controls.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

const THEME_CHROME_SUBCLASS: usize = 3;

/// Replaces the closed field's painting while the native combo owns its popup and input.
///
/// # Safety
/// The UI thread owns both windows, and the Surface stays at the same address until
/// the combo child is destroyed and this subclass is detached.
pub(super) unsafe fn install_theme_chrome(combo: HWND, surface: &Surface) -> Result<()> {
    // SAFETY: The caller ensures the Surface address lives for the lifetime of this child.
    unsafe {
        SetWindowSubclass(
            combo,
            Some(theme_chrome_proc),
            THEME_CHROME_SUBCLASS,
            ptr::from_ref(surface) as usize,
        )
        .ok()
    }
}

/// # Safety
/// Comctl32 calls this for the live combo and passes the Surface reference registered above.
unsafe extern "system" fn theme_chrome_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    match msg {
        wm::WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            // SAFETY: The Surface outlives the combo and BeginPaint owns this paint DC.
            unsafe {
                let surface = &*(data as *const Surface);
                let dc = BeginPaint(hwnd, &mut paint);
                draw_theme_chrome(hwnd, dc, &surface.look.borrow());
                let _ = EndPaint(hwnd, &paint);
            }
            return LRESULT(0);
        }
        wm::WM_PRINTCLIENT => {
            // SAFETY: The Surface outlives the combo and WM_PRINTCLIENT supplies its paint DC.
            unsafe {
                let surface = &*(data as *const Surface);
                draw_theme_chrome(hwnd, HDC(w.0 as *mut c_void), &surface.look.borrow());
            }
            return LRESULT(0);
        }
        wm::WM_ERASEBKGND => return LRESULT(1),
        wm::WM_MOUSEMOVE => {
            let mut mouse = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: The current control is the owner of this initialized tracking request.
            let _ = unsafe { TrackMouseEvent(&mut mouse) };
        }
        wm::WM_NCDESTROY => {
            // SAFETY: Detach our callback before the child is released, without touching Surface.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(theme_chrome_proc), id) };
        }
        _ => {}
    }
    // SAFETY: This callback is in the live control's native subclass chain.
    let result = unsafe { DefSubclassProc(hwnd, msg, w, l) };
    if matches!(
        msg,
        wm::WM_MOUSEMOVE
            | WM_MOUSELEAVE
            | wm::WM_SETFOCUS
            | wm::WM_KILLFOCUS
            | wm::WM_ENABLE
            | wm::WM_LBUTTONDOWN
            | wm::WM_LBUTTONUP
            | wm::CB_SHOWDROPDOWN
            | wm::CB_SETCURSEL
            | wm::WM_KEYDOWN
    ) {
        // SAFETY: Invalidating the child asks Win32 to use our paint handler after input.
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    }
    result
}

fn draw_theme_chrome(hwnd: HWND, dc: HDC, look: &Look) {
    let mut bounds = RECT::default();
    let mut cursor = POINT::default();
    // SAFETY: This is the live combo and both output structures are writable.
    let (enabled, over) = unsafe {
        if wm::GetClientRect(hwnd, &mut bounds).is_err() {
            return;
        }
        (
            IsWindowEnabled(hwnd).as_bool(),
            wm::GetCursorPos(&mut cursor).is_ok()
                && ScreenToClient(hwnd, &mut cursor).as_bool()
                && (bounds.left..bounds.right).contains(&cursor.x)
                && (bounds.top..bounds.bottom).contains(&cursor.y),
        )
    };
    let opened = send(hwnd, wm::CB_GETDROPPEDSTATE, 0, 0) != 0;
    let palette = &look.palette;
    let background = if opened {
        palette.pressed
    } else if enabled && over {
        palette.hover
    } else {
        palette.control
    };
    let ink = if enabled {
        palette.ink
    } else {
        palette.caption
    };
    let face = inset(bounds, scale(1, look.dpi));
    // SAFETY: The combo callback supplied the valid DC.
    let saved = unsafe { SaveDC(dc) };
    if saved == 0 {
        return;
    }
    fill(dc, &bounds, palette.card);
    rounded(
        dc,
        &face,
        scale(12, look.dpi),
        Some(background),
        Some(palette.control_border),
    );
    if let Some(key) = THEME_STRINGS.get(send(hwnd, wm::CB_GETCURSEL, 0, 0) as usize) {
        let mut label = inset(face, scale(10, look.dpi));
        label.top = face.top;
        label.bottom = face.bottom;
        label.right = face.right - scale(32, look.dpi);
        button_text(dc, &label, crate::strings::get(key), look, ink, false);
    }
    let x = face.right - scale(16, look.dpi);
    let y = (face.top + face.bottom) / 2;
    let half_width = scale(4, look.dpi);
    let direction = if opened { -1 } else { 1 };
    let half_height = direction * scale(2, look.dpi);
    let arrow = [
        POINT {
            x: x - half_width,
            y: y - half_height,
        },
        POINT {
            x,
            y: y + half_height,
        },
        POINT {
            x: x + half_width,
            y: y - half_height,
        },
    ];
    // SAFETY: The stock pen and point array are valid for this live DC.
    unsafe {
        SelectObject(dc, GetStockObject(DC_PEN));
        SetDCPenColor(dc, palette.caption);
        let _ = Polyline(dc, &arrow);
    }
    draw_focus(hwnd, dc, &face, look);
    // SAFETY: This is the state previously saved on the same paint DC.
    let _ = unsafe { RestoreDC(dc, saved) };
}

/// Draws a Fluent face for a control while its native HWND continues to handle input and accessibility.
///
/// # Safety
/// The notice must be a current NM_CUSTOMDRAW message from hwnd, with its valid paint DC.
pub(super) unsafe fn custom_draw(
    hwnd: HWND,
    notice: &NMCUSTOMDRAW,
    item: &Item,
    look: &Look,
) -> Option<LRESULT> {
    if matches!(item.widget, Widget::Slider(_)) {
        return draw_slider(hwnd, notice, item, look);
    }
    if notice.dwDrawStage != CDDS_PREPAINT
        || !matches!(
            item.widget,
            Widget::Button(_)
                | Widget::AccentButton(_)
                | Widget::Check(..)
                | Widget::Mute
                | Widget::DismissMessage
        )
    {
        return None;
    }

    let dc = notice.hdc;
    let bounds = notice.rc;
    let palette = &look.palette;
    // SAFETY: Called for the live native button and the associated custom-draw DC.
    let (saved, enabled) = unsafe { (SaveDC(dc), IsWindowEnabled(hwnd).as_bool()) };
    if saved == 0 {
        return None;
    }
    let native_state = send(hwnd, BM_GETSTATE, 0, 0) as u32;
    let state = ButtonState {
        hot: enabled && (notice.uItemState.contains(CDIS_HOT) || native_state & BST_HOT != 0),
        pressed: enabled
            && (notice.uItemState.contains(CDIS_SELECTED) || native_state & BST_PUSHED != 0),
        enabled,
    };
    let underlay = if item.card {
        palette.card
    } else {
        palette.base
    };
    let face = inset(bounds, scale(1, look.dpi));

    // The corners of a button retain the underlying card/window color.
    fill(dc, &bounds, underlay);
    match &item.widget {
        Widget::Check(_, action) => {
            let checked = send(hwnd, BM_GETCHECK, 0, 0) == BST_CHECKED.0 as isize;
            draw_check(dc, &face, item, look, action, checked, state);
        }
        Widget::Button(action) | Widget::AccentButton(action) => {
            draw_button(dc, &face, item, look, action, state);
        }
        Widget::Mute | Widget::DismissMessage => {
            if state.hot || state.pressed {
                let fill = if state.pressed {
                    palette.pressed
                } else {
                    palette.hover
                };
                rounded(dc, &face, scale(10, look.dpi), Some(fill), None);
            }
            let ink = if enabled {
                palette.ink
            } else {
                palette.caption
            };
            if matches!(item.widget, Widget::Mute) {
                let icon = if item.text == volume_glyph(0) {
                    Icon::Mute
                } else if item.text == volume_glyph(1) {
                    Icon::VolumeLow
                } else if item.text == volume_glyph(34) {
                    Icon::VolumeMedium
                } else {
                    Icon::VolumeHigh
                };
                // SAFETY: The icon is drawn into the current control's paint DC.
                unsafe { look.draw_icon(dc, icon, &face, ink) };
            } else {
                button_text(dc, &face, &item.text, look, ink, true);
            }
        }
        _ => unreachable!("custom drawing is limited to the native button variants"),
    }
    draw_focus(hwnd, dc, &face, look);
    // SAFETY: saved is the state saved from this DC above, and remains on its restore stack.
    let _ = unsafe { RestoreDC(dc, saved) };
    Some(LRESULT(CDRF_SKIPDEFAULT as isize))
}

#[derive(Clone, Copy)]
struct ButtonState {
    hot: bool,
    pressed: bool,
    enabled: bool,
}

fn draw_button(
    dc: HDC,
    bounds: &RECT,
    item: &Item,
    look: &Look,
    action: &Action,
    state: ButtonState,
) {
    let palette = &look.palette;
    let accent = matches!(item.widget, Widget::AccentButton(_)) && state.enabled;
    let is_toolbar = !item.card
        && matches!(action, Action::Settings | Action::OpenUri(_) | Action::Exit)
        && !accent;
    let (background, border) = if accent {
        let mut color = palette.accent;
        if !palette.high_contrast {
            if state.pressed {
                color = blend(color, palette.base, 22);
            } else if state.hot {
                color = blend(color, palette.base, 11);
            }
        }
        (Some(color), None)
    } else {
        let background = if state.pressed {
            Some(palette.pressed)
        } else if state.hot {
            Some(palette.hover)
        } else if is_toolbar {
            None
        } else {
            Some(palette.control)
        };
        (background, (!is_toolbar).then_some(palette.control_border))
    };
    if background.is_some() || border.is_some() {
        rounded(dc, bounds, scale(12, look.dpi), background, border);
    }
    let ink = if accent {
        palette.accent_ink
    } else if state.enabled {
        palette.ink
    } else {
        palette.caption
    };
    let icon = match action {
        Action::Settings => Some(Icon::Settings),
        Action::Exit => Some(Icon::Power),
        Action::OpenUri("ms-settings:bluetooth") => Some(Icon::Bluetooth),
        Action::OpenUri("ms-settings:sound") => Some(Icon::Volume),
        Action::OpenUri("ms-settings-connectabledevices:devicediscovery") => Some(Icon::Bluetooth),
        Action::OpenUri(_) => Some(Icon::Link),
        _ => None,
    };
    if let Some(icon) = icon {
        if matches!(action, Action::Settings) || item.bounds.w <= 44 {
            // SAFETY: The icon is drawn into the current control's paint DC.
            unsafe { look.draw_icon(dc, icon, bounds, ink) };
            return;
        }
        let icon_width = scale(17, look.dpi);
        let gap = scale(6, look.dpi);
        let mut text = inset(*bounds, scale(6, look.dpi));
        let max_text = (text.right - text.left - icon_width - gap).max(1);
        let width = text_width(dc, &item.text, look).min(max_text);
        let group = centered(*bounds, width + icon_width + gap, text.bottom - text.top);
        // SAFETY: The icon is drawn into the current control's paint DC.
        unsafe {
            look.draw_icon(
                dc,
                icon,
                &RECT {
                    right: group.left + icon_width,
                    ..group
                },
                ink,
            );
        }
        text.left = group.left + icon_width + gap;
        text.right = group.right;
        button_text(dc, &text, &item.text, look, ink, false);
    } else {
        button_text(
            dc,
            &inset(*bounds, scale(7, look.dpi)),
            &item.text,
            look,
            ink,
            true,
        );
    }
}

fn draw_check(
    dc: HDC,
    bounds: &RECT,
    item: &Item,
    look: &Look,
    action: &Action,
    checked: bool,
    state: ButtonState,
) {
    let palette = &look.palette;
    let ink = if state.enabled {
        palette.ink
    } else {
        palette.caption
    };
    if matches!(action, Action::Pin(_)) {
        if state.hot || state.pressed {
            let background = if state.pressed {
                palette.pressed
            } else {
                palette.hover
            };
            rounded(dc, bounds, scale(10, look.dpi), Some(background), None);
        }
        let left = bounds.left + scale(4, look.dpi);
        let size = scale(17, look.dpi);
        let mark = RECT {
            left,
            right: left + size,
            ..centered(*bounds, size, size)
        };
        let (background, edge) = if checked && state.enabled {
            (palette.accent, palette.accent)
        } else {
            (palette.control, palette.control_border)
        };
        rounded(dc, &mark, scale(7, look.dpi), Some(background), Some(edge));
        if checked {
            button_text(
                dc,
                &mark,
                "✓",
                look,
                if state.enabled {
                    palette.accent_ink
                } else {
                    ink
                },
                true,
            );
        }
        let label = RECT {
            left: mark.right + scale(7, look.dpi),
            ..*bounds
        };
        button_text(dc, &label, &item.text, look, ink, false);
        return;
    }

    let track_width = scale(38, look.dpi);
    let track_height = scale(19, look.dpi);
    let track = centered(*bounds, track_width, track_height);
    let (fill, edge, thumb) = if checked && state.enabled {
        let fill = if state.pressed && !palette.high_contrast {
            blend(palette.accent, palette.base, 18)
        } else if state.hot && !palette.high_contrast {
            blend(palette.accent, palette.base, 10)
        } else {
            palette.accent
        };
        (fill, fill, palette.accent_ink)
    } else {
        let fill = if state.hot {
            palette.hover
        } else {
            palette.control
        };
        (
            fill,
            palette.control_border,
            if state.enabled {
                palette.caption
            } else {
                palette.control_border
            },
        )
    };
    rounded(dc, &track, track_height, Some(fill), Some(edge));
    let knob_size = scale(if state.pressed { 12 } else { 10 }, look.dpi);
    let inset = scale(4, look.dpi);
    let left = if checked {
        track.right - inset - knob_size
    } else {
        track.left + inset
    };
    let knob = RECT {
        left,
        right: left + knob_size,
        ..centered(track, knob_size, knob_size)
    };
    rounded(dc, &knob, knob_size, Some(thumb), None);
}

fn draw_slider(hwnd: HWND, notice: &NMCUSTOMDRAW, item: &Item, look: &Look) -> Option<LRESULT> {
    if look.palette.high_contrast {
        return None;
    }
    if notice.dwDrawStage == CDDS_PREPAINT {
        let underlay = if item.card {
            look.palette.card
        } else {
            look.palette.base
        };
        // SAFETY: The DC is live for the slider's native paint notification.
        let saved = unsafe { SaveDC(notice.hdc) };
        if saved != 0 {
            fill(notice.hdc, &notice.rc, underlay);
            // SAFETY: Restore the state saved on the same slider DC.
            let _ = unsafe { RestoreDC(notice.hdc, saved) };
        }
        return Some(LRESULT(CDRF_NOTIFYITEMDRAW as isize));
    }
    if notice.dwDrawStage != CDDS_ITEMPREPAINT {
        return None;
    }
    let dc = notice.hdc;
    let palette = &look.palette;
    let enabled = !notice.uItemState.contains(CDIS_DISABLED);
    let accent = if enabled {
        palette.accent
    } else {
        palette.caption
    };
    match notice.dwItemSpec as u32 {
        TBCD_CHANNEL => {
            let mut thumb = RECT::default();
            send(hwnd, TBM_GETTHUMBRECT, 0, (&raw mut thumb) as isize);
            let height = scale(4, look.dpi);
            let center = (thumb.bottom + thumb.top) / 2;
            let rail = RECT {
                top: center - height / 2,
                bottom: center - height / 2 + height,
                ..notice.rc
            };
            let pos = ((thumb.right + thumb.left) / 2).min(rail.right);
            // SAFETY: The DC is live for the slider's native paint notification.
            let saved = unsafe { SaveDC(dc) };
            if saved == 0 {
                return None;
            }
            rounded(dc, &rail, height, Some(palette.control_border), None);
            if pos > rail.left {
                let active = RECT { right: pos, ..rail };
                rounded(dc, &active, height, Some(accent), None);
            }
            // SAFETY: Restore the state saved on the same slider DC.
            let _ = unsafe { RestoreDC(dc, saved) };
        }
        TBCD_THUMB => {
            let ring_size = scale(19, look.dpi);
            let core_size = scale(
                if notice.uItemState.contains(CDIS_SELECTED) {
                    9
                } else {
                    11
                },
                look.dpi,
            );
            let ring = centered(notice.rc, ring_size, ring_size);
            let core = centered(ring, core_size, core_size);
            // SAFETY: The DC is live for the slider's native paint notification.
            let saved = unsafe { SaveDC(dc) };
            if saved == 0 {
                return None;
            }
            rounded(
                dc,
                &ring,
                ring_size,
                Some(palette.control),
                Some(palette.control_border),
            );
            rounded(dc, &core, core_size, Some(accent), None);
            // SAFETY: Restore the state saved on the same slider DC.
            let _ = unsafe { RestoreDC(dc, saved) };
        }
        _ => {}
    }
    Some(LRESULT(CDRF_SKIPDEFAULT as isize))
}

fn draw_focus(hwnd: HWND, dc: HDC, bounds: &RECT, look: &Look) {
    // SAFETY: GetFocus is a read-only query of the current UI thread.
    if unsafe { GetFocus() } == hwnd
        && send(hwnd, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0
    {
        let outline = inset(*bounds, 1);
        let inset_outline = inset(outline, 1);
        rounded(
            dc,
            &outline,
            scale(11, look.dpi),
            None,
            Some(look.palette.ink),
        );
        rounded(
            dc,
            &inset_outline,
            scale(10, look.dpi),
            None,
            Some(look.palette.base),
        );
    }
}

fn text_width(dc: HDC, value: &str, look: &Look) -> i32 {
    let mut text: Vec<_> = value.encode_utf16().collect();
    let mut bounds = RECT::default();
    // SAFETY: Passed GDI handles are valid throughout the enclosing paint call.
    unsafe {
        SelectObject(dc, look.font(Font::Body).into());
        DrawTextW(
            dc,
            &mut text,
            &mut bounds,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
    }
    bounds.right - bounds.left
}

fn button_text(dc: HDC, bounds: &RECT, value: &str, look: &Look, ink: COLORREF, center: bool) {
    let mut text: Vec<_> = value.encode_utf16().collect();
    let mut bounds = *bounds;
    let mut flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
    if center {
        flags |= DT_CENTER;
    }
    // SAFETY: The acquired paint DC, selected font, and text slice live through DrawTextW.
    unsafe {
        SelectObject(dc, look.font(Font::Body).into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, ink);
        DrawTextW(dc, &mut text, &mut bounds, flags);
    }
}

fn fill(dc: HDC, rect: &RECT, color: COLORREF) {
    // SAFETY: The stock DC brush's color is scoped to the caller's saved paint DC.
    unsafe {
        SetDCBrushColor(dc, color);
        FillRect(dc, rect, HBRUSH(GetStockObject(DC_BRUSH).0));
    }
}

fn rounded(dc: HDC, rect: &RECT, diameter: i32, fill: Option<COLORREF>, border: Option<COLORREF>) {
    // SAFETY: GDI stock objects can be selected into this live, saved paint DC.
    unsafe {
        if let Some(color) = fill {
            SelectObject(dc, GetStockObject(DC_BRUSH));
            SetDCBrushColor(dc, color);
        } else {
            SelectObject(dc, GetStockObject(HOLLOW_BRUSH));
        }
        if let Some(color) = border {
            SelectObject(dc, GetStockObject(DC_PEN));
            SetDCPenColor(dc, color);
        } else {
            SelectObject(dc, GetStockObject(NULL_PEN));
        }
        let _ = RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            diameter,
            diameter,
        );
    }
}

fn inset(bounds: RECT, delta: i32) -> RECT {
    RECT {
        left: bounds.left + delta,
        top: bounds.top + delta,
        right: bounds.right - delta,
        bottom: bounds.bottom - delta,
    }
}

fn centered(bounds: RECT, width: i32, height: i32) -> RECT {
    let left = (bounds.left + bounds.right - width) / 2;
    let top = (bounds.top + bounds.bottom - height) / 2;
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}
