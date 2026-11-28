use std::mem::size_of;
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::{
    Foundation::COLORREF,
    Graphics::Gdi::{
        COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
        COLOR_WINDOWTEXT, GetSysColor,
    },
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW},
    },
};

pub(super) struct Palette {
    pub base: COLORREF,
    pub card: COLORREF,
    pub ink: COLORREF,
    pub caption: COLORREF,
    pub border: COLORREF,
    pub accent: COLORREF,
    pub accent_ink: COLORREF,
    pub hover: COLORREF,
    pub pressed: COLORREF,
    pub control: COLORREF,
    pub control_border: COLORREF,
    pub subtle_accent: COLORREF,
    pub high_contrast: bool,
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        if high_contrast() {
            // SAFETY: GetSysColor accepts the valid system role constants below.
            let (window, text, button, button_text, selected, selected_text) = unsafe {
                (
                    COLORREF(GetSysColor(COLOR_WINDOW)),
                    COLORREF(GetSysColor(COLOR_WINDOWTEXT)),
                    COLORREF(GetSysColor(COLOR_BTNFACE)),
                    COLORREF(GetSysColor(COLOR_BTNTEXT)),
                    COLORREF(GetSysColor(COLOR_HIGHLIGHT)),
                    COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT)),
                )
            };
            return Self {
                base: window,
                card: window,
                ink: text,
                caption: text,
                border: text,
                accent: selected,
                accent_ink: selected_text,
                hover: button,
                pressed: button,
                control: button,
                control_border: button_text,
                subtle_accent: window,
                high_contrast: true,
            };
        }
        let variant = if dark {
            UIColorType::AccentLight2
        } else {
            UIColorType::AccentDark1
        };
        let accent = UISettings::new()
            .and_then(|ui| ui.GetColorValue(variant))
            .map(|c| COLORREF(u32::from_le_bytes([c.R, c.G, c.B, 0])))
            .unwrap_or_else(|_| rgb(if dark { 0x60cdff } else { 0x0067c0 }));
        let accent_ink = rgb(if luminance(accent) > 0.179 {
            0x000000
        } else {
            0xffffff
        });
        let (base, card, ink, caption, border, hover, pressed, control, control_border) = if dark {
            (
                0x202020, 0x2b2b2b, 0xf7f7f7, 0xb9b9b9, 0x3b3b3b, 0x393939, 0x323232, 0x303030,
                0x595959,
            )
        } else {
            (
                0xf3f3f3, 0xfdfdfd, 0x1b1b1b, 0x565656, 0xe5e5e5, 0xececec, 0xe3e3e3, 0xfdfdfd,
                0xc7c7c7,
            )
        };
        Self {
            base: rgb(base),
            card: rgb(card),
            ink: rgb(ink),
            caption: rgb(caption),
            border: rgb(border),
            accent,
            accent_ink,
            hover: rgb(hover),
            pressed: rgb(pressed),
            control: rgb(control),
            control_border: rgb(control_border),
            subtle_accent: blend(rgb(card), accent, 12),
            high_contrast: false,
        }
    }
}

fn high_contrast() -> bool {
    let mut flags = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: SPI_GETHIGHCONTRAST writes one initialized HIGHCONTRASTW and its own string pointer.
    let queried = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            flags.cbSize,
            Some((&raw mut flags).cast()),
            Default::default(),
        )
        .is_ok()
    };
    queried && flags.dwFlags.contains(HCF_HIGHCONTRASTON)
}

pub(super) const fn rgb(hex: u32) -> COLORREF {
    COLORREF(((hex >> 16) & 0xff) | (hex & 0xff00) | ((hex & 0xff) << 16))
}

pub(super) fn blend(base: COLORREF, top: COLORREF, percent: u16) -> COLORREF {
    let a = base.0.to_le_bytes();
    let b = top.0.to_le_bytes();
    let mut out = [0; 4];
    for channel in 0..3 {
        out[channel] = ((u16::from(a[channel]) * (100 - percent) + u16::from(b[channel]) * percent)
            / 100) as u8;
    }
    COLORREF(u32::from_le_bytes(out))
}

fn luminance(color: COLORREF) -> f32 {
    let linear = |level: u8| {
        let encoded = f32::from(level) / 255.;
        if encoded <= 0.04045 {
            encoded / 12.92
        } else {
            ((encoded + 0.055) / 1.055).powf(2.4)
        }
    };
    let [red, green, blue, _] = color.0.to_le_bytes();
    0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
}
