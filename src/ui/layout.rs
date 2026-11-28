use crate::strings::get;

use super::{Action, Model};

pub(super) const BLUETOOTH: &str = "ms-settings:bluetooth";
const SOUND: &str = "ms-settings:sound";
const PAIR: &str = "ms-settings-connectabledevices:devicediscovery";
const CREDIT: &str = "https://github.com/ysc3839/AudioPlaybackConnector";
const CLI: &str = "SoundBridge.exe --open\r\nSoundBridge.exe --connect \"vivo X200\"\r\nSoundBridge.exe --disconnect [\"vivo X200\"]\r\nSoundBridge.exe --exit\r\nSoundBridge.exe --background";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Font {
    Body,
    Caption,
    Strong,
    Heading,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Bounds {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Bounds {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            x,
            y,
            w: w.max(1),
            h: h.max(1),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Widget {
    Logo,
    Text(Font),
    Button(Action),
    Check(bool, Action),
    Mute,
    VolumeLabel,
    DismissMessage,
    Slider(u8),
    Theme(usize),
    ReadOnly,
}

impl Widget {
    pub fn can_reuse(&self, next: &Self) -> bool {
        // A pending click must never be transferred to a different device if the
        // watcher inserts/removes a row while the user's mouse button is down.
        match (self, next) {
            (Self::Button(a), Self::Button(b)) => a == b,
            (Self::Check(_, Action::Pin(a)), Self::Check(_, Action::Pin(b))) => a == b,
            (Self::Check(_, a), Self::Check(_, b)) => {
                std::mem::discriminant(a) == std::mem::discriminant(b)
            }
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        }
    }
}

#[derive(Debug)]
pub(super) struct Item {
    pub bounds: Bounds,
    pub widget: Widget,
    pub text: String,
    pub card: bool,
}

#[derive(Default)]
pub(super) struct Layout {
    pub items: Vec<Item>,
    pub cards: Vec<Bounds>,
    pub height: i32,
}

struct Page<'a> {
    layout: Layout,
    margin: i32,
    width: i32,
    measure: &'a dyn Fn(&str, Font, i32) -> i32,
}

impl<'a> Page<'a> {
    fn new(width: i32, margin: i32, measure: &'a dyn Fn(&str, Font, i32) -> i32) -> Self {
        Self {
            layout: Layout::default(),
            margin,
            width: width - margin * 2,
            measure,
        }
    }

    fn item(&mut self, bounds: Bounds, widget: Widget, text: &str, card: bool) {
        self.layout.items.push(Item {
            bounds,
            widget,
            text: text.to_owned(),
            card,
        });
    }

    // Measure with the same font and width that the native child window will use.
    fn paragraph(&mut self, text: &str, font: Font, x: i32, y: i32, width: i32, card: bool) -> i32 {
        let h = (self.measure)(text, font, width).max(16);
        self.item(Bounds::new(x, y, width, h), Widget::Text(font), text, card);
        y + h
    }

    fn card(&mut self, top: i32, end: i32) -> i32 {
        self.layout
            .cards
            .push(Bounds::new(self.margin, top, self.width, end - top));
        end + 7
    }

    fn section(&mut self, title: &str, y: i32) -> i32 {
        self.paragraph(
            get(title),
            Font::Strong,
            self.margin + 1,
            y + 12,
            self.width - 2,
            false,
        ) + 8
    }

    fn setting(&mut self, y: i32, title: &str, description: &str, widget: Option<Widget>) -> i32 {
        let x = self.margin + 14;
        let w = self.width - 28;
        let mut next = y + 10;
        match &widget {
            Some(control @ (Widget::Check(..) | Widget::Button(_))) => {
                self.item(
                    Bounds::new(x, next, w, 28),
                    control.clone(),
                    get(title),
                    true,
                );
                next += 32;
            }
            _ => next = self.paragraph(get(title), Font::Strong, x, next, w, true) + 3,
        }
        next = self.paragraph(get(description), Font::Caption, x, next, w, true);
        if let Some(Widget::Theme(i)) = widget {
            self.item(
                Bounds::new(x, next + 6, w.min(220), 28),
                Widget::Theme(i),
                get(title),
                true,
            );
            next += 34;
        }
        self.card(y, next + 10)
    }
}

pub(super) const fn volume_glyph(level: u8) -> &'static str {
    match level {
        0 => "🔇",
        1..=33 => "🔈",
        34..=66 => "🔉",
        _ => "🔊",
    }
}

pub(super) fn flyout(m: &Model, width: i32, measure: &dyn Fn(&str, Font, i32) -> i32) -> Layout {
    let mut p = Page::new(width, 12, measure);
    let x = p.margin + 10;
    let w = p.width - 20;
    let mut y = 12;
    let mut online = m.devices.iter().filter(|device| device.connected);
    let subtitle = match (online.next(), online.next()) {
        (None, _) => get("Flyout_Subtitle_Idle").to_owned(),
        (Some(d), None) => get("Flyout_Subtitle_One").replace("{0}", &d.name),
        _ => get("Flyout_Subtitle_Many").replace("{0}", &(online.count() + 2).to_string()),
    };
    p.item(
        Bounds::new(x, y, 32, 32),
        Widget::Logo,
        "SoundBridge",
        false,
    );
    p.paragraph("SoundBridge", Font::Strong, x + 40, y + 5, w - 128, false);
    p.item(
        Bounds::new(x + w - 84, y, 84, 29),
        Widget::Button(Action::Settings),
        get("Menu_Settings"),
        false,
    );
    y = p.paragraph(&subtitle, Font::Caption, x, y + 31, w, false) + 12;
    if m.bluetooth_off {
        let top = y;
        y = p.paragraph(
            get("BluetoothOffBar.Title"),
            Font::Strong,
            x,
            y + 10,
            w,
            true,
        ) + 3;
        y = p.paragraph(get("BluetoothOffBar.Message"), Font::Caption, x, y, w, true) + 7;
        p.item(
            Bounds::new(x, y, 104, 28),
            Widget::Button(Action::TurnOnBluetooth),
            get("BluetoothOnButton.Content"),
            true,
        );
        y = p.card(top, y + 38);
    }
    if m.devices.is_empty() {
        let top = y;
        y = p.paragraph(get("EmptyTitle.Text"), Font::Strong, x, y + 14, w, true) + 4;
        y = p.paragraph(get("EmptyBody.Text"), Font::Body, x, y, w, true) + 10;
        p.item(
            Bounds::new(x, y, 132, 30),
            Widget::Button(Action::OpenUri(PAIR)),
            get("AddDeviceButton.Content"),
            true,
        );
        y = p.card(top, y + 42);
    } else {
        y = p.paragraph(get("PairedHeader.Text"), Font::Caption, x, y, w, false) + 6;
        for d in &m.devices {
            let top = y;
            y = p.paragraph(&d.name, Font::Strong, x, y + 8, w, true) + 2;
            y = p.paragraph(&d.status, Font::Caption, x, y, w, true) + 4;
            p.item(
                Bounds::new(x, y, w - 108, 28),
                Widget::Check(d.pinned, Action::Pin(d.id.clone())),
                get("AutoConnectHeader.Text"),
                true,
            );
            p.item(
                Bounds::new(x + w - 104, y, 104, 28),
                Widget::Button(Action::ToggleDevice(d.id.clone())),
                &d.action,
                true,
            );
            y = p.card(top, y + 36);
        }
    }
    if m.devices.iter().any(|d| d.connected) {
        y = p.paragraph(
            get("PhoneVolumeHeader.Text"),
            Font::Caption,
            x,
            y + 6,
            w,
            false,
        ) + 4;
        p.item(
            Bounds::new(x, y, 40, 29),
            Widget::Mute,
            volume_glyph(m.volume),
            false,
        );
        p.item(
            Bounds::new(x + 48, y, w - 94, 29),
            Widget::Slider(m.volume),
            get("PhoneVolumeHeader.Text"),
            false,
        );
        p.item(
            Bounds::new(x + w - 39, y + 5, 39, 24),
            Widget::VolumeLabel,
            &format!("{}%", m.volume),
            false,
        );
        y += 35;
    }
    y += 8;
    p.item(
        Bounds::new(x, y, 100, 29),
        Widget::Button(Action::OpenUri(BLUETOOTH)),
        get("FooterBluetooth.Text"),
        false,
    );
    p.item(
        Bounds::new(x + 106, y, 76, 29),
        Widget::Button(Action::OpenUri(SOUND)),
        get("FooterSound.Text"),
        false,
    );
    p.item(
        Bounds::new(x + w - 65, y, 65, 29),
        Widget::Button(Action::Exit),
        get("Menu_Exit"),
        false,
    );
    p.layout.height = y + 41;
    p.layout
}

pub(super) fn settings(
    m: &Model,
    width: i32,
    measure: &dyn Fn(&str, Font, i32) -> i32,
    message_hidden: bool,
) -> Layout {
    let mut p = Page::new(width, ((width - 760) / 2).max(20), measure);
    let x = p.margin + 14;
    let w = p.width - 28;
    let mut y = p.paragraph(
        get("SettingsHeading.Text"),
        Font::Heading,
        p.margin,
        16,
        p.width,
        false,
    );
    y = p.section("GeneralHeader.Text", y);
    for (title, desc, value, action) in [
        (
            "StartupHeader.Text",
            "StartupDescription.Text",
            m.startup,
            Action::Startup(!m.startup),
        ),
        (
            "RestoreHeader.Text",
            "RestoreDescription.Text",
            m.restore,
            Action::Restore(!m.restore),
        ),
        (
            "NotifyHeader.Text",
            "NotifyDescription.Text",
            m.notifications,
            Action::Notifications(!m.notifications),
        ),
    ] {
        y = p.setting(y, title, desc, Some(Widget::Check(value, action)));
    }
    let theme = match m.theme.as_str() {
        "Light" => 1,
        "Dark" => 2,
        _ => 0,
    };
    y = p.setting(
        y,
        "ThemeHeader.Text",
        "ThemeDescription.Text",
        Some(Widget::Theme(theme)),
    );
    y = p.section("VolumeHeader.Text", y);
    y = p.setting(
        y,
        "LockVolumeHeader.Text",
        "LockVolumeDescription.Text",
        Some(Widget::Check(
            m.lock_volume,
            Action::LockVolume(!m.lock_volume),
        )),
    );
    let top = y;
    y = p.paragraph(
        get("AbsoluteVolumeHeader.Text"),
        Font::Strong,
        x,
        y + 10,
        w,
        true,
    ) + 3;
    y = p.paragraph(
        get("AbsoluteVolumeDescription.Text"),
        Font::Caption,
        x,
        y,
        w,
        true,
    ) + 6;
    let (state, button) = if m.absolute_disabled {
        ("AbsoluteVolume_StateOff", "AbsoluteVolume_Restore")
    } else {
        ("AbsoluteVolume_StateOn", "AbsoluteVolume_Disable")
    };
    y = p.paragraph(get(state), Font::Body, x, y, w, true) + 6;
    p.item(
        Bounds::new(x, y, 120, 28),
        Widget::Button(Action::ToggleAbsolute),
        get(button),
        true,
    );
    y += 34;
    if !message_hidden && !m.absolute_message.is_empty() {
        y = p
            .paragraph(&m.absolute_message, Font::Strong, x, y, w - 32, true)
            .max(y + 26);
        p.item(
            Bounds::new(x + w - 26, y - 26, 26, 26),
            Widget::DismissMessage,
            "×",
            true,
        );
    }
    y = p.card(top, y + 8);
    y = p.section("DevicesHeader.Text", y);
    y = p.setting(
        y,
        "AutoConnectHeader.Text",
        "AutoConnectDescription.Text",
        None,
    );
    y = p.setting(
        y,
        "BluetoothHeader.Text",
        "BluetoothDescription.Text",
        Some(Widget::Button(Action::OpenUri(BLUETOOTH))),
    );
    y = p.section("HelpHeader.Text", y);
    let top = y;
    y = p.paragraph(get("TipsHeader.Text"), Font::Strong, x, y + 10, w, true);
    for key in [
        "Tip1.Text",
        "Tip2.Text",
        "Tip3.Text",
        "Tip4.Text",
        "Tip5.Text",
    ] {
        y = p.paragraph(get(key), Font::Caption, x, y + 6, w, true);
    }
    y = p.card(top, y + 12);
    let top = y;
    y = p.paragraph(
        get("CommandLineHeader.Text"),
        Font::Strong,
        x,
        y + 10,
        w,
        true,
    ) + 3;
    y = p.paragraph(
        get("CommandLineDescription.Text"),
        Font::Caption,
        x,
        y,
        w,
        true,
    ) + 6;
    let cli_height = (measure)(CLI, Font::Mono, w - 8) + 8;
    p.item(
        Bounds::new(x, y, w, cli_height),
        Widget::ReadOnly,
        CLI,
        true,
    );
    y = p.card(top, y + cli_height + 10);
    y = p.section("AboutHeader.Text", y);
    let top = y;
    y = p.paragraph("SoundBridge", Font::Strong, x, y + 10, w, true) + 2;
    y = p.paragraph(env!("CARGO_PKG_VERSION"), Font::Caption, x, y, w, true);
    y = p.card(top, y + 10);
    y = p.setting(
        y,
        "CreditHeader.Text",
        "CreditDescription.Text",
        Some(Widget::Button(Action::OpenUri(CREDIT))),
    );
    p.layout.height = y + 16;
    p.layout
}
