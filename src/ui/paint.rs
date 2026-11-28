use std::mem::size_of;

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, RECT},
        Graphics::{
            Dwm::{
                DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMWA_SYSTEMBACKDROP_TYPE,
                DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
                DwmSetWindowAttribute,
            },
            Gdi::{
                BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen,
                CreateSolidBrush, DEFAULT_CHARSET, DT_CALCRECT, DT_NOPREFIX, DT_WORDBREAK,
                DeleteObject, DrawTextW, EndPaint, FW_NORMAL, FW_SEMIBOLD, FillRect, GetDC, HBRUSH,
                HDC, HFONT, HGDIOBJ, HPEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, ReleaseDC,
                RoundRect, SelectObject, SetBkColor, SetTextColor,
            },
        },
        UI::WindowsAndMessaging::GetClientRect,
    },
    core::w,
};

use super::layout::{Bounds, Font};

pub(super) const fn scale(value: i32, dpi: u32) -> i32 {
    ((value as i64 * dpi as i64 + 48) / 96) as i32
}

pub(super) const fn unscale(pixels: i32, dpi: u32) -> i32 {
    ((pixels as i64 * 96 + dpi as i64 - 1) / dpi as i64) as i32
}

pub(super) struct Look {
    pub dark: bool,
    pub dpi: u32,
    base: COLORREF,
    card: COLORREF,
    ink: COLORREF,
    caption: COLORREF,
    base_brush: HBRUSH,
    card_brush: HBRUSH,
    pen: HPEN,
    fonts: [HFONT; 5],
}

impl Look {
    pub fn new(dark: bool, dpi: u32) -> Self {
        let gray = |g: u32| COLORREF(g * 0x10101);
        let (base, card, border, ink, caption) = if dark {
            (gray(32), gray(45), gray(60), gray(248), gray(204))
        } else {
            (gray(244), gray(252), gray(222), gray(27), gray(85))
        };
        // SAFETY: GDI copies the face names and values, and Look owns the returned objects.
        unsafe {
            let fonts = [
                (14, FW_NORMAL, w!("Segoe UI")),
                (12, FW_NORMAL, w!("Segoe UI")),
                (15, FW_SEMIBOLD, w!("Segoe UI")),
                (26, FW_SEMIBOLD, w!("Segoe UI")),
                (12, FW_NORMAL, w!("Consolas")),
            ]
            .map(|(height, weight, face)| {
                CreateFontW(
                    -scale(height, dpi),
                    0,
                    0,
                    0,
                    weight.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    face,
                )
            });
            Self {
                dark,
                dpi,
                base,
                card,
                ink,
                caption,
                base_brush: CreateSolidBrush(base),
                card_brush: CreateSolidBrush(card),
                pen: CreatePen(PS_SOLID, 1, border),
                fonts,
            }
        }
    }

    pub fn font(&self, font: Font) -> HFONT {
        self.fonts[font as usize]
    }

    pub fn color_control(&self, dc: HDC, card: bool, secondary: bool) -> HBRUSH {
        // SAFETY: the parent received this DC in WM_CTLCOLOR and is expected to configure it.
        unsafe {
            SetTextColor(dc, if secondary { self.caption } else { self.ink });
            SetBkColor(dc, if card { self.card } else { self.base });
        }
        if card {
            self.card_brush
        } else {
            self.base_brush
        }
    }

    pub fn measure(&self, dc: HDC, s: &str, font: Font, width: i32) -> i32 {
        let mut rect = RECT {
            right: scale(width.max(1), self.dpi),
            ..Default::default()
        };
        let mut text: Vec<u16> = s.encode_utf16().collect();
        // SAFETY: dc is live during the layout pass. DrawText is given the slice length by windows-rs.
        unsafe {
            let old = SelectObject(dc, self.font(font).into());
            DrawTextW(
                dc,
                &mut text,
                &mut rect,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
            );
            SelectObject(dc, old);
        }
        unscale(rect.bottom, self.dpi) + 2
    }

    pub fn style_window(&self, hwnd: HWND, flyout: bool) {
        let dark: i32 = i32::from(self.dark);
        // SAFETY: each property has a live pointer of the expected 32-bit type. Older
        // versions of DWM reject unsupported properties and use the solid fallback.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark).cast(),
                size_of::<i32>() as u32,
            );
            let corners = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corners).cast(),
                size_of_val(&corners) as u32,
            );
            // Keep DWM material in the settings frame. GDI controls and their client
            // background are fully opaque and do not supply composition alpha.
            let material = if flyout {
                DWMSBT_NONE
            } else {
                DWMSBT_MAINWINDOW
            };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&raw const material).cast(),
                size_of_val(&material) as u32,
            );
        }
    }

    pub fn paint(&self, hwnd: HWND, cards: &[Bounds], scroll: i32) {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: BeginPaint/EndPaint bracket the paint DC. The update rect is
        // populated by BeginPaint and comes from the same window as the DC.
        unsafe {
            let dc = BeginPaint(hwnd, &mut ps);
            self.draw(dc, &ps.rcPaint, cards, scroll);
            let _ = EndPaint(hwnd, &ps);
        }
    }

    /// # Safety
    /// The caller supplies the DC for this window's current WM_PRINTCLIENT message.
    pub(super) unsafe fn print_client(&self, hwnd: HWND, dc: HDC, cards: &[Bounds], scroll: i32) {
        let mut client = RECT::default();
        // SAFETY: The caller provides a live window and a DC configured for its client coordinates.
        unsafe {
            if GetClientRect(hwnd, &mut client).is_ok() {
                self.draw(dc, &client, cards, scroll);
            }
        }
    }

    /// # Safety
    /// The DC must remain valid for this call and use this window's client coordinates.
    unsafe fn draw(&self, dc: HDC, clip: &RECT, cards: &[Bounds], scroll: i32) {
        // SAFETY: GDI resources are owned by Look, and restored to the DC before returning.
        unsafe {
            FillRect(dc, clip, self.base_brush);
            let brush = SelectObject(dc, self.card_brush.into());
            let pen = SelectObject(dc, self.pen.into());
            let offset = scale(scroll, self.dpi);
            for r in cards {
                let y = scale(r.y, self.dpi) - offset;
                let bottom = scale(r.y + r.h, self.dpi) - offset;
                if bottom >= clip.top && y <= clip.bottom {
                    let radius = scale(12, self.dpi);
                    let _ = RoundRect(
                        dc,
                        scale(r.x, self.dpi),
                        y,
                        scale(r.x + r.w, self.dpi),
                        bottom,
                        radius,
                        radius,
                    );
                }
            }
            SelectObject(dc, pen);
            SelectObject(dc, brush);
        }
    }
}

impl Drop for Look {
    fn drop(&mut self) {
        // SAFETY: every deleted handle was created by Look and is no longer selected.
        unsafe {
            for obj in self.fonts.iter().copied().map(HGDIOBJ::from).chain([
                self.pen.into(),
                self.card_brush.into(),
                self.base_brush.into(),
            ]) {
                let _ = DeleteObject(obj);
            }
        }
    }
}

pub(super) struct MeasureDc(HWND, pub HDC);
impl MeasureDc {
    pub fn new(hwnd: HWND) -> Self {
        // SAFETY: paired with ReleaseDC in Drop on this UI thread.
        Self(hwnd, unsafe { GetDC(Some(hwnd)) })
    }
}
impl Drop for MeasureDc {
    fn drop(&mut self) {
        // SAFETY: the DC belongs to the same window and thread that obtained it.
        unsafe {
            ReleaseDC(Some(self.0), self.1);
        }
    }
}
