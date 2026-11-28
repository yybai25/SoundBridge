use std::mem::size_of;

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, RECT},
        Graphics::{
            Dwm::{
                DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMWA_BORDER_COLOR, DWMWA_COLOR_DEFAULT,
                DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
            },
            Gdi::{
                BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen,
                CreateSolidBrush, DC_BRUSH, DEFAULT_CHARSET, DT_CALCRECT, DT_CENTER,
                DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
                DeleteObject, DrawFocusRect, DrawTextW, EndPaint, FW_NORMAL, FW_SEMIBOLD, FillRect,
                GGI_MARK_NONEXISTING_GLYPHS, GetDC, GetGlyphIndicesW, GetStockObject, HBRUSH, HDC,
                HFONT, HGDIOBJ, HPEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, ReleaseDC,
                RestoreDC, RoundRect, SaveDC, SelectObject, SetBkColor, SetBkMode, SetDCBrushColor,
                SetTextColor, TRANSPARENT,
            },
        },
        UI::WindowsAndMessaging::GetClientRect,
    },
    core::{PCWSTR, w},
};

use super::{
    graphics::{Graphics, SurfaceColors},
    layout::{Bounds, Font, Icon},
    palette::Palette,
};

pub(super) const fn scale(value: i32, dpi: u32) -> i32 {
    ((value as i64 * dpi as i64 + 48) / 96) as i32
}

pub(super) const fn unscale(pixels: i32, dpi: u32) -> i32 {
    ((pixels as i64 * 96 + dpi as i64 - 1) / dpi as i64) as i32
}

pub(super) struct Look {
    pub dark: bool,
    pub dpi: u32,
    pub palette: Palette,
    base_brush: HBRUSH,
    card_brush: HBRUSH,
    pen: HPEN,
    fonts: [HFONT; 5],
    icon_fonts: [HFONT; 2],
    graphics: Option<Graphics>,
}

impl Look {
    pub fn new(dark: bool, dpi: u32) -> Self {
        let palette = Palette::new(dark);
        let graphics = Graphics::new(dpi, "Segoe UI Variable Text").ok();
        // SAFETY: GDI copies the face names and values, and Look owns the returned objects.
        unsafe {
            let fonts = [
                (14, FW_NORMAL, w!("Segoe UI Variable Text")),
                (12, FW_NORMAL, w!("Segoe UI Variable Text")),
                (16, FW_SEMIBOLD, w!("Segoe UI Variable Text")),
                (28, FW_SEMIBOLD, w!("Segoe UI Variable Display")),
                (12, FW_NORMAL, w!("Consolas")),
            ]
            .map(|(height, weight, face)| create_font(dpi, height, weight.0, face));
            let icon_fonts = [w!("Segoe Fluent Icons"), w!("Segoe MDL2 Assets")]
                .map(|face| create_font(dpi, 16, FW_NORMAL.0, face));
            Self {
                dark,
                dpi,
                base_brush: CreateSolidBrush(palette.base),
                card_brush: CreateSolidBrush(palette.card),
                pen: CreatePen(PS_SOLID, 1, palette.border),
                palette,
                fonts,
                icon_fonts,
                graphics,
            }
        }
    }

    pub fn font(&self, font: Font) -> HFONT {
        self.fonts[font as usize]
    }

    pub fn color_control(&self, dc: HDC, card: bool, secondary: bool) -> HBRUSH {
        // SAFETY: the parent received this DC in WM_CTLCOLOR and is expected to configure it.
        unsafe {
            let p = &self.palette;
            SetTextColor(dc, if secondary { p.caption } else { p.ink });
            SetBkColor(dc, if card { p.card } else { p.base });
        }
        if card {
            self.card_brush
        } else {
            self.base_brush
        }
    }

    pub fn measure(&self, dc: HDC, s: &str, font: Font, width: i32) -> i32 {
        let width = scale(width.max(1), self.dpi);
        let mut text: Vec<u16> = s.encode_utf16().collect();
        // The selectable command-line example is a native Edit control.
        if font != Font::Mono
            && let Some(height) = self
                .graphics
                .as_ref()
                .and_then(|g| g.measure(&text, font, width))
        {
            return unscale(height, self.dpi) + 2;
        }
        let mut rect = RECT {
            right: width,
            ..Default::default()
        };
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

    /// # Safety
    /// The DC and rectangle must be valid for the current owner-draw message.
    pub unsafe fn label(&self, dc: HDC, rect: &RECT, text: &str, font: Font, card: bool) {
        let fg = if font == Font::Caption {
            self.palette.caption
        } else {
            self.palette.ink
        };
        let bg = if card {
            self.palette.card
        } else {
            self.palette.base
        };
        let mut text: Vec<_> = text.encode_utf16().collect();
        // SAFETY: The render target and GDI fallback both use the DC only during this call.
        unsafe {
            if self
                .graphics
                .as_ref()
                .is_some_and(|g| g.label(dc, rect, &text, font, fg, bg))
            {
                return;
            }
            let saved = SaveDC(dc);
            if saved == 0 {
                return;
            }
            FillRect(
                dc,
                rect,
                self.color_control(dc, card, font == Font::Caption),
            );
            SelectObject(dc, self.font(font).into());
            SetBkMode(dc, TRANSPARENT);
            let mut region = *rect;
            DrawTextW(dc, &mut text, &mut region, DT_NOPREFIX | DT_WORDBREAK);
            let _ = RestoreDC(dc, saved);
        }
    }

    /// # Safety
    /// The DC and rectangle must be valid for the native combo's owner-draw message.
    pub unsafe fn combo_label(
        &self,
        dc: HDC,
        rect: &RECT,
        text: &str,
        in_field: bool,
        selected: bool,
        focused: bool,
    ) {
        let p = &self.palette;
        let (bg, fg) = if selected && p.high_contrast {
            (p.accent, p.accent_ink)
        } else if selected && !in_field {
            (p.subtle_accent, p.ink)
        } else if in_field {
            (p.control, p.ink)
        } else {
            (p.card, p.ink)
        };
        let mut text: Vec<_> = text.encode_utf16().collect();
        let mut region = *rect;
        region.left += scale(8, self.dpi);
        region.right -= scale(4, self.dpi);
        // SAFETY: The saved DC and stock brush are valid throughout this draw.
        unsafe {
            let saved = SaveDC(dc);
            if saved == 0 {
                return;
            }
            SetDCBrushColor(dc, bg);
            FillRect(dc, rect, HBRUSH(GetStockObject(DC_BRUSH).0));
            SelectObject(dc, self.font(Font::Body).into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, fg);
            DrawTextW(
                dc,
                &mut text,
                &mut region,
                DT_NOPREFIX | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            if focused {
                let _ = DrawFocusRect(dc, rect);
            }
            let _ = RestoreDC(dc, saved);
        }
    }

    /// # Safety
    /// The caller owns a live DC covering the requested rectangle.
    pub unsafe fn draw_icon(&self, dc: HDC, icon: Icon, rect: &RECT, color: COLORREF) {
        let (character, fallback) = icon_glyph(icon);
        let mut region = *rect;
        // SAFETY: The icon fonts are owned by Look and the UTF-16 buffers and glyph
        // index remain live throughout each call.
        unsafe {
            let saved = SaveDC(dc);
            if saved == 0 {
                return;
            }
            SetTextColor(dc, color);
            SetBkMode(dc, TRANSPARENT);
            let units = [character, 0];
            let has_glyph = self.icon_fonts.iter().copied().any(|font| {
                if font.is_invalid() {
                    return false;
                }
                SelectObject(dc, font.into());
                let mut index = u16::MAX;
                GetGlyphIndicesW(
                    dc,
                    PCWSTR(units.as_ptr()),
                    1,
                    &mut index,
                    GGI_MARK_NONEXISTING_GLYPHS,
                ) == 1
                    && index != u16::MAX
            });
            let mut text = [if has_glyph { character } else { fallback }];
            if !has_glyph {
                SelectObject(dc, self.font(Font::Strong).into());
            }
            DrawTextW(
                dc,
                &mut text,
                &mut region,
                DT_NOPREFIX | DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            let _ = RestoreDC(dc, saved);
        }
    }

    pub fn style_window(&self, hwnd: HWND, flyout: bool) {
        let dark: i32 = i32::from(self.dark && !self.palette.high_contrast);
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
            let material = if flyout || self.palette.high_contrast {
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
            let border = if flyout && !self.palette.high_contrast {
                self.palette.border.0
            } else {
                DWMWA_COLOR_DEFAULT
            };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&raw const border).cast(),
                size_of_val(&border) as u32,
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
            let colors = SurfaceColors {
                base: self.palette.base,
                card: self.palette.card,
                border: self.palette.border,
            };
            if self
                .graphics
                .as_ref()
                .is_some_and(|g| g.cards(dc, clip, cards, scroll, colors))
            {
                return;
            }
            FillRect(dc, clip, self.base_brush);
            let brush = SelectObject(dc, self.card_brush.into());
            let pen = SelectObject(dc, self.pen.into());
            let offset = scale(scroll, self.dpi);
            for r in cards {
                let y = scale(r.y, self.dpi) - offset;
                let bottom = scale(r.y + r.h, self.dpi) - offset;
                if bottom >= clip.top && y <= clip.bottom {
                    let radius = scale(16, self.dpi);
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
            for obj in self
                .fonts
                .into_iter()
                .chain(self.icon_fonts)
                .map(HGDIOBJ::from)
                .chain([
                    self.pen.into(),
                    self.card_brush.into(),
                    self.base_brush.into(),
                ])
            {
                let _ = DeleteObject(obj);
            }
        }
    }
}

/// # Safety
/// Face is a valid NUL-terminated font name for this call.
unsafe fn create_font(dpi: u32, height: i32, weight: u32, face: PCWSTR) -> HFONT {
    // SAFETY: GDI copies the font name and returns a caller-owned handle.
    unsafe {
        CreateFontW(
            -scale(height, dpi),
            0,
            0,
            0,
            weight as i32,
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
    }
}

fn icon_glyph(icon: Icon) -> (u16, u16) {
    use Icon::*;
    // Segoe Fluent and MDL2 glyphs, with generic Unicode symbols for fallback.
    match icon {
        Phone => (0xe8cc, '▯' as u16),
        Bluetooth => (0xe702, '◇' as u16),
        Startup => (0xe7e8, '⏻' as u16),
        Restore => (0xe81c, '↶' as u16),
        Bell => (0xea8f, '♪' as u16),
        Theme => (0xe790, '◐' as u16),
        Volume => (0xe767, '♪' as u16),
        Pin => (0xe718, '+' as u16),
        Info => (0xe946, 'ⓘ' as u16),
        Link => (0xe8a7, '↗' as u16),
        Terminal => (0xe756, '>' as u16),
        Settings => (0xe713, '⚙' as u16),
        Power => (0xe7e8, '⏻' as u16),
        Mute => (0xe74f, '×' as u16),
        VolumeLow => (0xe993, '♪' as u16),
        VolumeMedium => (0xe994, '♪' as u16),
        VolumeHigh => (0xe995, '♪' as u16),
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
