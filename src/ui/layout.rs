use crate::strings::get;

use super::{Action, Model};

pub(super) const BLUETOOTH: &str = "ms-settings:bluetooth";
const SOUND: &str = "ms-settings:sound";
const PAIR: &str = "ms-settings-connectabledevices:devicediscovery";
const CREDIT: &str = "https://github.com/ysc3839/AudioPlaybackConnector";
const CLI: &str = "SoundBridge.exe --open\r\nSoundBridge.exe --connect \"vivo X200\"\r\nSoundBridge.exe --disconnect [\"vivo X200\"]\r\nSoundBridge.exe --exit\r\nSoundBridge.exe --background";
const CONTROL_HEIGHT: i32 = 32;
const CARD_INSET: i32 = 14;
const ROW_ICON_SIZE: i32 = 20;
const ROW_ICON_SPACE: i32 = 34;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Font {
    Body,
    Caption,
    Strong,
    Heading,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Icon {
    Phone,
    Bluetooth,
    Startup,
    Restore,
    Bell,
    Theme,
    Volume,
    Pin,
    Info,
    Link,
    Terminal,
    Settings,
    Power,
    Mute,
    VolumeLow,
    VolumeMedium,
    VolumeHigh,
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
    Icon(Icon),
    Text(Font),
    Button(Action),
    AccentButton(Action),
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
            (Self::Button(a) | Self::AccentButton(a), Self::Button(b) | Self::AccentButton(b)) => {
                a == b
            }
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

    fn icon(&mut self, icon: Icon, x: i32, y: i32) {
        self.item(
            Bounds::new(x, y, ROW_ICON_SIZE, ROW_ICON_SIZE),
            Widget::Icon(icon),
            "",
            true,
        );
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
        end + 4
    }

    fn section(&mut self, title: &str, y: i32) -> i32 {
        self.paragraph(
            get(title),
            Font::Strong,
            self.margin + 1,
            y + 14,
            self.width - 2,
            false,
        ) + 8
    }

    fn setting(
        &mut self,
        top: i32,
        icon: Icon,
        title: &str,
        description: &str,
        control: Option<Widget>,
    ) -> i32 {
        let inset = self.margin + CARD_INSET;
        let x = inset + ROW_ICON_SPACE;
        let right = self.margin + self.width - CARD_INSET;
        let control_width = match &control {
            Some(Widget::Theme(_)) => 168,
            Some(Widget::Check(..)) => 50,
            Some(_) => 44,
            None => 0,
        };
        let stacked = control_width > 80 && right - x - control_width < 190;
        let text_width = right
            - x
            - if control_width != 0 && !stacked {
                control_width + 14
            } else {
                0
            };
        let body_y = top + 12;
        let caption_y = self.paragraph(title, Font::Body, x, body_y, text_width, true) + 2;
        let mut bottom = self.paragraph(description, Font::Caption, x, caption_y, text_width, true);
        self.icon(icon, inset, body_y + 4);
        if let Some(widget) = control {
            let y = if stacked {
                bottom + 8
            } else {
                body_y + (bottom - body_y - CONTROL_HEIGHT).max(0) / 2
            };
            self.item(
                Bounds::new(right - control_width, y, control_width, CONTROL_HEIGHT),
                widget,
                title,
                true,
            );
            bottom = bottom.max(y + CONTROL_HEIGHT);
        }
        self.card(top, bottom + 12)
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
    let mut p = Page::new(width, 16, measure);
    let left = p.margin;
    let right = left + p.width;
    let x = left + CARD_INSET;
    let w = p.width - 2 * CARD_INSET;
    let mut online = m.devices.iter().filter(|device| device.connected);
    let subtitle = match (online.next(), online.next()) {
        (None, _) => get("Flyout_Subtitle_Idle").to_owned(),
        (Some(d), None) => get("Flyout_Subtitle_One").replace("{0}", &d.name),
        _ => get("Flyout_Subtitle_Many").replace("{0}", &(online.count() + 2).to_string()),
    };
    p.item(
        Bounds::new(left, 17, 34, 34),
        Widget::Logo,
        "SoundBridge",
        false,
    );
    let heading_width = p.width - 94;
    let subtitle_y = p.paragraph(
        "SoundBridge",
        Font::Strong,
        left + 46,
        16,
        heading_width,
        false,
    );
    let mut y = p
        .paragraph(
            &subtitle,
            Font::Caption,
            left + 46,
            subtitle_y + 2,
            heading_width,
            false,
        )
        .max(53)
        + 10;
    p.item(
        Bounds::new(right - 38, 16, 38, 36),
        Widget::Button(Action::Settings),
        get("Menu_Settings"),
        false,
    );
    if m.bluetooth_off {
        y = flyout_notice(
            &mut p,
            y,
            Icon::Bluetooth,
            "BluetoothOffBar.Title",
            "BluetoothOffBar.Message",
            "BluetoothOnButton.Content",
            Widget::AccentButton(Action::TurnOnBluetooth),
        );
    }
    if m.devices.is_empty() {
        let pair = if m.bluetooth_off {
            Widget::Button(Action::OpenUri(PAIR))
        } else {
            Widget::AccentButton(Action::OpenUri(PAIR))
        };
        y = flyout_notice(
            &mut p,
            y,
            Icon::Phone,
            "EmptyTitle.Text",
            "EmptyBody.Text",
            "AddDeviceButton.Content",
            pair,
        );
    } else {
        y = p.paragraph(
            get("PairedHeader.Text"),
            Font::Strong,
            left,
            y + 6,
            right - left,
            false,
        ) + 7;
        let mut primary_available = !m.bluetooth_off;
        for d in &m.devices {
            let top = y;
            let row_x = x + ROW_ICON_SPACE;
            let action_width = 100;
            let text_width = w - ROW_ICON_SPACE - action_width - 12;
            p.icon(Icon::Phone, x, top + 13);
            y = p.paragraph(&d.name, Font::Strong, row_x, top + 10, text_width, true) + 3;
            y = p.paragraph(&d.status, Font::Caption, row_x, y, text_width, true);
            let action = Action::ToggleDevice(d.id.clone());
            let button = if primary_available && d.action == get("Action_Connect") {
                primary_available = false;
                Widget::AccentButton(action)
            } else {
                Widget::Button(action)
            };
            p.item(
                Bounds::new(x + w - action_width, top + 12, action_width, CONTROL_HEIGHT),
                button,
                &d.action,
                true,
            );
            y = y.max(top + 12 + CONTROL_HEIGHT);
            p.item(
                Bounds::new(row_x, y + 1, text_width, 26),
                Widget::Check(d.pinned, Action::Pin(d.id.clone())),
                get("AutoConnectHeader.Text"),
                true,
            );
            y = p.card(top, y + 34);
        }
    }
    if m.devices.iter().any(|d| d.connected) {
        let top = y + 7;
        y = p.paragraph(
            get("PhoneVolumeHeader.Text"),
            Font::Body,
            x,
            top + 11,
            w,
            true,
        ) + 5;
        p.item(
            Bounds::new(x, y, 38, CONTROL_HEIGHT),
            Widget::Mute,
            volume_glyph(m.volume),
            true,
        );
        p.item(
            Bounds::new(x + 46, y, w - 104, CONTROL_HEIGHT),
            Widget::Slider(m.volume),
            get("PhoneVolumeHeader.Text"),
            true,
        );
        p.item(
            Bounds::new(x + w - 46, y + 8, 46, 22),
            Widget::VolumeLabel,
            &format!("{}%", m.volume),
            true,
        );
        y = p.card(top, y + CONTROL_HEIGHT + 9);
    }
    y += 10;
    let bluetooth_width = (p.width - 180).min(116);
    p.item(
        Bounds::new(left, y, bluetooth_width, CONTROL_HEIGHT),
        Widget::Button(Action::OpenUri(BLUETOOTH)),
        get("FooterBluetooth.Text"),
        false,
    );
    p.item(
        Bounds::new(left + bluetooth_width + 8, y, 86, CONTROL_HEIGHT),
        Widget::Button(Action::OpenUri(SOUND)),
        get("FooterSound.Text"),
        false,
    );
    p.item(
        Bounds::new(right - 76, y, 76, CONTROL_HEIGHT),
        Widget::Button(Action::Exit),
        get("Menu_Exit"),
        false,
    );
    p.layout.height = y + CONTROL_HEIGHT + 16;
    p.layout
}

fn flyout_notice(
    p: &mut Page<'_>,
    top: i32,
    icon: Icon,
    title: &str,
    description: &str,
    action_text: &str,
    button: Widget,
) -> i32 {
    let inset = p.margin + CARD_INSET;
    let x = inset + ROW_ICON_SPACE;
    let w = p.width - 2 * CARD_INSET - ROW_ICON_SPACE;
    p.icon(icon, inset, top + 14);
    let y = p.paragraph(get(title), Font::Strong, x, top + 12, w, true) + 4;
    let y = p.paragraph(get(description), Font::Caption, x, y, w, true) + 8;
    p.item(
        Bounds::new(x, y, 124, CONTROL_HEIGHT),
        button,
        get(action_text),
        true,
    );
    p.card(top, y + CONTROL_HEIGHT + 12)
}

pub(super) fn settings(
    m: &Model,
    width: i32,
    measure: &dyn Fn(&str, Font, i32) -> i32,
    message_hidden: bool,
) -> Layout {
    let mut p = Page::new(width, ((width - 768) / 2).max(24), measure);
    let inset = p.margin + CARD_INSET;
    let x = inset + ROW_ICON_SPACE;
    let w = p.width - 2 * CARD_INSET - ROW_ICON_SPACE;
    let right = x + w;
    let mut y = p.paragraph(
        get("SettingsHeading.Text"),
        Font::Heading,
        p.margin,
        21,
        p.width,
        false,
    );
    y = p.section("GeneralHeader.Text", y);
    for (icon, title, desc, value, action) in [
        (
            Icon::Startup,
            "StartupHeader.Text",
            "StartupDescription.Text",
            m.startup,
            Action::Startup(!m.startup),
        ),
        (
            Icon::Restore,
            "RestoreHeader.Text",
            "RestoreDescription.Text",
            m.restore,
            Action::Restore(!m.restore),
        ),
        (
            Icon::Bell,
            "NotifyHeader.Text",
            "NotifyDescription.Text",
            m.notifications,
            Action::Notifications(!m.notifications),
        ),
    ] {
        y = p.setting(
            y,
            icon,
            get(title),
            get(desc),
            Some(Widget::Check(value, action)),
        );
    }
    let theme = match m.theme.as_str() {
        "Light" => 1,
        "Dark" => 2,
        _ => 0,
    };
    y = p.setting(
        y,
        Icon::Theme,
        get("ThemeHeader.Text"),
        get("ThemeDescription.Text"),
        Some(Widget::Theme(theme)),
    );
    y = p.section("VolumeHeader.Text", y);
    y = p.setting(
        y,
        Icon::Volume,
        get("LockVolumeHeader.Text"),
        get("LockVolumeDescription.Text"),
        Some(Widget::Check(
            m.lock_volume,
            Action::LockVolume(!m.lock_volume),
        )),
    );

    let top = y;
    let state_y = {
        p.icon(Icon::Bluetooth, inset, top + 16);
        y = p.paragraph(
            get("AbsoluteVolumeHeader.Text"),
            Font::Body,
            x,
            y + 12,
            w,
            true,
        ) + 2;
        p.paragraph(
            get("AbsoluteVolumeDescription.Text"),
            Font::Caption,
            x,
            y,
            w,
            true,
        ) + 8
    };
    let (state, button) = if m.absolute_disabled {
        ("AbsoluteVolume_StateOff", "AbsoluteVolume_Restore")
    } else {
        ("AbsoluteVolume_StateOn", "AbsoluteVolume_Disable")
    };
    y = p.paragraph(get(state), Font::Caption, x, state_y + 6, w - 118, true);
    p.item(
        Bounds::new(right - 104, state_y, 104, CONTROL_HEIGHT),
        Widget::Button(Action::ToggleAbsolute),
        get(button),
        true,
    );
    y = y.max(state_y + CONTROL_HEIGHT);
    if !message_hidden && !m.absolute_message.is_empty() {
        let message_y = y + 7;
        y = p
            .paragraph(
                &m.absolute_message,
                Font::Strong,
                x,
                message_y + 3,
                w - 40,
                true,
            )
            .max(message_y + 28);
        p.item(
            Bounds::new(right - 28, message_y, 28, 28),
            Widget::DismissMessage,
            "×",
            true,
        );
    }
    y = p.card(top, y + 12);
    y = p.section("DevicesHeader.Text", y);
    y = p.setting(
        y,
        Icon::Pin,
        get("AutoConnectHeader.Text"),
        get("AutoConnectDescription.Text"),
        None,
    );
    y = p.setting(
        y,
        Icon::Bluetooth,
        get("BluetoothHeader.Text"),
        get("BluetoothDescription.Text"),
        Some(Widget::Button(Action::OpenUri(BLUETOOTH))),
    );
    y = p.section("HelpHeader.Text", y);
    let top = y;
    p.icon(Icon::Info, inset, y + 15);
    y = p.paragraph(get("TipsHeader.Text"), Font::Body, x, y + 12, w, true);
    for key in [
        "Tip1.Text",
        "Tip2.Text",
        "Tip3.Text",
        "Tip4.Text",
        "Tip5.Text",
    ] {
        y = p.paragraph(get(key), Font::Caption, x, y + 5, w, true);
    }
    y = p.card(top, y + 14);
    let top = y;
    p.icon(Icon::Terminal, inset, y + 15);
    y = p.paragraph(
        get("CommandLineHeader.Text"),
        Font::Body,
        x,
        y + 12,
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
    ) + 8;
    let cli_height = (measure)(CLI, Font::Mono, w - 8) + 9;
    p.item(
        Bounds::new(x, y, w, cli_height),
        Widget::ReadOnly,
        CLI,
        true,
    );
    y = p.card(top, y + cli_height + 12);
    y = p.section("AboutHeader.Text", y);
    y = p.setting(
        y,
        Icon::Info,
        "SoundBridge",
        env!("CARGO_PKG_VERSION"),
        None,
    );
    y = p.setting(
        y,
        Icon::Link,
        get("CreditHeader.Text"),
        get("CreditDescription.Text"),
        Some(Widget::Button(Action::OpenUri(CREDIT))),
    );
    p.layout.height = y + 18;
    p.layout
}
