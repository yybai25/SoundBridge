use std::{cell::RefCell, collections::VecDeque};

use windows::{
    Win32::{
        Foundation::{COLORREF, D2DERR_RECREATE_TARGET, RECT},
        Globalization::GetUserDefaultLocaleName,
        Graphics::{
            Direct2D::{
                Common::{D2D_RECT_F, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
                D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT,
                D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1DCRenderTarget,
                ID2D1Factory, ID2D1SolidColorBrush,
            },
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_METRICS,
                DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
            },
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::HDC,
        },
    },
    core::{BOOL, HSTRING, PCWSTR, Result, w},
};

use super::{
    layout::{Bounds, Font},
    paint::scale,
};

const CARD_RADIUS_DIP: i32 = 8;
// Keep line layouts alive across a scroll burst without accumulating each renamed device or width.
const TEXT_CACHE_CAPACITY: usize = 128;
// Labels measure their full height. The render target crops the draw to the actual control.
const TEXT_LAYOUT_HEIGHT: f32 = f32::MAX;
// LOCALE_NAME_MAX_LENGTH includes the terminating NUL.
const LOCALE_CAPACITY: usize = 85;

#[derive(Clone, Copy, Debug)]
pub(super) struct SurfaceColors {
    pub base: COLORREF,
    pub card: COLORREF,
    pub border: COLORREF,
}

struct Target {
    dc: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
}

impl Target {
    fn new(factory: &ID2D1Factory) -> Result<Self> {
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            // The caller has already scaled all geometry to physical pixels.
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        // SAFETY: The factory stays on its UI thread. The DC target is opaque for Win32 child
        // windows, and the brush belongs to that target for its entire lifetime.
        unsafe {
            let dc = factory.CreateDCRenderTarget(&properties)?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = dc.CreateSolidColorBrush(&color(COLORREF(0)), None)?;
            Ok(Self { dc, brush })
        }
    }
}

struct CachedText {
    font: Font,
    width: i32,
    text: Vec<u16>,
    layout: IDWriteTextLayout,
}

pub(super) struct Graphics {
    dpi: u32,
    factory: ID2D1Factory,
    target: RefCell<Option<Target>>,
    write: IDWriteFactory,
    formats: [IDWriteTextFormat; 5],
    text: RefCell<VecDeque<CachedText>>,
}

impl Graphics {
    pub(super) fn new(dpi: u32, face: &str) -> Result<Self> {
        let variable = face == "Segoe UI Variable Text";
        let face = HSTRING::from(face);
        let mut locale = [0u16; LOCALE_CAPACITY];
        // SAFETY: The locale buffer is writable for its stated length and both factories
        // take no caller-owned pointers. The Direct2D objects remain on the UI thread.
        unsafe {
            let locale = if GetUserDefaultLocaleName(&mut locale) > 0 {
                PCWSTR(locale.as_ptr())
            } else {
                w!("en-US")
            };
            let factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let target = Target::new(&factory)?;
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut installed_fonts = None;
            write.GetSystemFontCollection(&mut installed_fonts, false)?;
            let installed_face = |requested, fallback| {
                let Some(fonts) = &installed_fonts else {
                    return fallback;
                };
                let mut index = 0;
                let mut exists = BOOL::default();
                if fonts
                    .FindFamilyName(requested, &mut index, &mut exists)
                    .is_ok()
                    && exists.as_bool()
                {
                    requested
                } else {
                    fallback
                }
            };
            let format = |name, weight, size| {
                write.CreateTextFormat(
                    name,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    scale(size, dpi) as f32,
                    locale,
                )
            };
            let face = installed_face(PCWSTR(face.as_ptr()), w!("Segoe UI"));
            let heading = if variable {
                installed_face(w!("Segoe UI Variable Display"), face)
            } else {
                face
            };
            let formats = [
                format(face, DWRITE_FONT_WEIGHT_NORMAL, 14)?,
                format(face, DWRITE_FONT_WEIGHT_NORMAL, 12)?,
                format(face, DWRITE_FONT_WEIGHT_SEMI_BOLD, 16)?,
                format(heading, DWRITE_FONT_WEIGHT_SEMI_BOLD, 28)?,
                format(w!("Consolas"), DWRITE_FONT_WEIGHT_NORMAL, 12)?,
            ];
            Ok(Self {
                dpi,
                factory,
                target: RefCell::new(Some(target)),
                write,
                formats,
                text: RefCell::default(),
            })
        }
    }

    fn layout(&self, text: &[u16], font: Font, width: i32) -> Result<IDWriteTextLayout> {
        let width = width.max(1);
        let mut entries = self.text.borrow_mut();
        if let Some(cached) = entries
            .iter()
            .find(|cached| cached.font == font && cached.width == width && cached.text == text)
        {
            return Ok(cached.layout.clone());
        }
        // SAFETY: The factory copies the UTF-16 input, and the format remains live.
        let layout = unsafe {
            self.write.CreateTextLayout(
                text,
                &self.formats[font as usize],
                width as f32,
                TEXT_LAYOUT_HEIGHT,
            )?
        };
        if entries.len() == TEXT_CACHE_CAPACITY {
            entries.pop_front();
        }
        entries.push_back(CachedText {
            font,
            width,
            text: text.to_vec(),
            layout: layout.clone(),
        });
        Ok(layout)
    }

    pub(super) fn measure(&self, text: &[u16], font: Font, width_px: i32) -> Option<i32> {
        let layout = self.layout(text, font, width_px).ok()?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: The layout is valid and the metrics destination is writable.
        unsafe { layout.GetMetrics(&mut metrics) }.ok()?;
        Some(metrics.height.ceil() as i32)
    }

    /// Draws a label with the same layout used to measure it.
    ///
    /// # Safety
    /// The DC and area must belong to the current control paint or print callback.
    pub(super) unsafe fn label(
        &self,
        dc: HDC,
        area: &RECT,
        text: &[u16],
        font: Font,
        fg: COLORREF,
        bg: COLORREF,
    ) -> bool {
        let Ok(layout) = self.layout(text, font, area.right - area.left) else {
            return false;
        };
        // SAFETY: The caller owns the DC, and all resources are used within this draw.
        unsafe {
            self.paint(dc, area, |target| {
                target.dc.Clear(Some(&color(bg)));
                target.brush.SetColor(&color(fg));
                target.dc.DrawTextLayout(
                    Default::default(),
                    &layout,
                    &target.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            })
        }
    }

    /// Draws the page background and the portions of its rounded cards that intersect the DC.
    ///
    /// # Safety
    /// The DC and clip must belong to the current surface paint or print callback.
    pub(super) unsafe fn cards(
        &self,
        dc: HDC,
        clip: &RECT,
        cards: &[Bounds],
        scroll: i32,
        colors: SurfaceColors,
    ) -> bool {
        let dpi = self.dpi;
        let scroll = scale(scroll, dpi);
        let radius = scale(CARD_RADIUS_DIP, dpi) as f32;
        // SAFETY: The caller owns the DC. Every card is expressed relative to the bound clip.
        unsafe {
            self.paint(dc, clip, |target| {
                target.dc.Clear(Some(&color(colors.base)));
                let fill = color(colors.card);
                let stroke = color(colors.border);
                for bounds in cards {
                    let top = scale(bounds.y, dpi) - scroll;
                    let bottom = scale(bounds.y + bounds.h, dpi) - scroll;
                    if bottom <= clip.top || top >= clip.bottom {
                        continue;
                    }
                    let rect = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: (scale(bounds.x, dpi) - clip.left) as f32 + 0.5,
                            top: (top - clip.top) as f32 + 0.5,
                            right: (scale(bounds.x + bounds.w, dpi) - clip.left) as f32 - 0.5,
                            bottom: (bottom - clip.top) as f32 - 0.5,
                        },
                        radiusX: radius,
                        radiusY: radius,
                    };
                    target.brush.SetColor(&fill);
                    target.dc.FillRoundedRectangle(&rect, &target.brush);
                    target.brush.SetColor(&stroke);
                    target
                        .dc
                        .DrawRoundedRectangle(&rect, &target.brush, 1.0, None);
                }
            })
        }
    }

    /// # Safety
    /// The DC must be live for this draw and the callback must only use resources from this target.
    unsafe fn paint(&self, dc: HDC, clip: &RECT, draw: impl FnOnce(&Target)) -> bool {
        if clip.left >= clip.right || clip.top >= clip.bottom {
            return true;
        }
        let Ok(mut resources) = self.target.try_borrow_mut() else {
            return false;
        };
        if resources.is_none() {
            *resources = Target::new(&self.factory).ok();
        }
        let Some(target) = resources.as_ref() else {
            return false;
        };
        // SAFETY: BindDC associates this live DC for one balanced BeginDraw/EndDraw pair.
        let result = unsafe {
            if target.dc.BindDC(dc, clip).is_err() {
                return false;
            }
            target.dc.BeginDraw();
            draw(target);
            target.dc.EndDraw(None, None)
        };
        if result
            .as_ref()
            .is_err_and(|error| error.code() == D2DERR_RECREATE_TARGET)
        {
            *resources = None;
        }
        result.is_ok()
    }
}

fn color(value: COLORREF) -> D2D1_COLOR_F {
    let [r, g, b, _] = value.0.to_le_bytes();
    D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: 1.0,
    }
}
