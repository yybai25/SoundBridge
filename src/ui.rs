//! Native WinUI windows share the application model and dispatch typed actions.
mod flyout;
mod panel;
mod settings;

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::RECT;
use windows_reactor::{LocalSender, WindowTheme};

use crate::app::Message;
pub(crate) use panel::Panel;
pub(crate) use settings::SettingsPage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceRow {
    pub id: String,
    pub name: String,
    pub status: String,
    pub action: String,
    pub connected: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Model {
    pub devices: Vec<DeviceRow>,
    pub bluetooth_off: bool,
    pub volume: u8,
    pub startup: bool,
    pub restore: bool,
    pub notifications: bool,
    pub lock_volume: bool,
    pub theme: String,
    pub absolute_disabled: bool,
    pub absolute_message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    ToggleDevice(String),
    Pin(String, bool),
    Volume(u8),
    ToggleMute,
    TurnOnBluetooth,
    Settings,
    Exit,
    OpenUri(&'static str),
    Startup(bool),
    Restore(bool),
    Notifications(bool),
    LockVolume(bool),
    Theme(&'static str),
    ToggleAbsolute,
    DismissPanel,
    PanelConfigured,
}

#[derive(Default)]
struct PanelState {
    sender: Option<LocalSender<Action>>,
    closed: Option<Instant>,
}

#[derive(Clone, Default)]
pub(crate) struct PanelWindow(Rc<RefCell<PanelState>>);

impl PartialEq for PanelWindow {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl PanelWindow {
    pub(super) fn set(&self, sender: LocalSender<Action>) {
        let mut state = self.0.borrow_mut();
        state.sender = Some(sender);
        state.closed = None;
    }

    pub(super) fn clear(&self) {
        let mut state = self.0.borrow_mut();
        state.sender = None;
        state.closed = Some(Instant::now());
    }

    pub(crate) fn dismiss(&self) -> bool {
        self.0
            .borrow()
            .sender
            .as_ref()
            .is_some_and(|sender| sender.send(Action::DismissPanel))
    }

    pub(crate) fn just_closed(&self) -> bool {
        // The Shell can take focus before delivering the notification icon's click callback.
        self.0
            .borrow()
            .closed
            .is_some_and(|at| at.elapsed() < Duration::from_millis(300))
    }
}

#[derive(Clone)]
pub(crate) struct WindowInput {
    pub model: Model,
    pub anchor: Option<RECT>,
    pub panel_window: PanelWindow,
    pub window_icon: PathBuf,
    pub sender: Rc<LocalSender<Message>>,
}

impl WindowInput {
    pub(super) fn dispatch(&self, action: Action) {
        let _ = self.sender.send(Message::Action(action));
    }
}

impl PartialEq for WindowInput {
    fn eq(&self, other: &Self) -> bool {
        self.model == other.model
            && self.anchor == other.anchor
            && self.panel_window == other.panel_window
            && self.window_icon == other.window_icon
            && Rc::ptr_eq(&self.sender, &other.sender)
    }
}

fn window_theme(theme: &str) -> WindowTheme {
    match theme {
        "Light" => WindowTheme::Light,
        "Dark" => WindowTheme::Dark,
        _ => WindowTheme::System,
    }
}
