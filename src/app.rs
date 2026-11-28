use crate::{
    audio::{self, Backend, Device, DeviceState, Notice},
    command_line::CommandLine,
    host::{self, Event},
    log,
    settings::{self, Settings},
    shell::{self, Notifications, ToastAction, Tray, TrayEvent},
    strings::get,
    ui::{Action, DeviceRow, Model, Ui},
};
use sha2::{Digest, Sha256};
use std::{
    io,
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{DispatchMessageW, SW_SHOWNORMAL, TranslateMessage, WM_QUIT},
        },
    },
    core::{HSTRING, w},
};

const SAVE_AFTER_DRAG: Duration = Duration::from_millis(600);

pub(crate) struct App {
    backend: Backend,
    tray: Tray,
    ui: Ui,
    notifications: Option<Notifications>,
    settings: Settings,
    folder: PathBuf,
    startup: bool,
    absolute_disabled: bool,
    absolute_message: String,
    elevation: Option<Receiver<Option<bool>>>,
    save_after: Option<Instant>,
    quitting: bool,
}

impl App {
    pub(crate) fn new(hwnd: HWND) -> io::Result<Self> {
        let folder = settings::data_folder()?;
        let settings = Settings::load(&folder);
        if let Err(e) = shell::migrate_startup() {
            log::write(&format!("Startup migration: {e}"));
        }
        let notifications = Notifications::new()
            .inspect_err(|e| log::write(&format!("Notifications unavailable: {e}")))
            .ok();
        Self::from_settings(hwnd, folder, settings, notifications)
    }

    pub(crate) fn from_settings(
        hwnd: HWND,
        folder: PathBuf,
        settings: Settings,
        notifications: Option<Notifications>,
    ) -> io::Result<Self> {
        let restore: &[String] = if settings.restore_last_session {
            &settings.last_session_devices
        } else {
            &[]
        };
        let backend = Backend::new(
            &settings.auto_connect_devices,
            restore,
            settings.phone_volume,
            settings.lock_master_volume,
            host::Wake::current(),
        )?;
        let mut app = Self {
            backend,
            tray: Tray::new(hwnd),
            ui: Ui::new()?,
            notifications,
            settings,
            folder,
            startup: shell::startup_enabled(),
            absolute_disabled: audio::absolute_volume_disabled(),
            absolute_message: String::new(),
            elevation: None,
            save_after: None,
            quitting: false,
        };
        app.refresh();
        if !app.settings.first_run_completed {
            app.settings.first_run_completed = true;
            app.save();
            app.toast(
                "first-run",
                get("Toast_FirstRun_Title"),
                get("Toast_FirstRun_Body"),
                None,
            );
        }
        Ok(app)
    }

    pub(crate) fn activate(&mut self, args: &[String], redirected: bool) {
        if args
            .first()
            .is_some_and(|s| s.eq_ignore_ascii_case("--toast-uri"))
        {
            if let [_, uri] = args
                && let Some(action) = shell::toast_activation(uri)
            {
                match action {
                    ToastAction::Open => self.ui.show_flyout(self.tray.icon_rect()),
                    ToastAction::Disconnect(tag) => {
                        let mut known = self
                            .backend
                            .devices()
                            .iter()
                            .map(|d| &d.id)
                            .chain(&self.settings.auto_connect_devices)
                            .chain(&self.settings.last_session_devices);
                        if let Some(id) = known.find(|id| device_tag(id) == tag).cloned() {
                            self.backend.disconnect_device(&id);
                        }
                    }
                }
            }
            return;
        }
        let cmd = CommandLine::parse(args);
        for query in &cmd.disconnect {
            self.backend.request_disconnect(query.as_deref());
        }
        for query in &cmd.connect {
            self.backend.request_connect(query);
        }
        if cmd.should_open(redirected) {
            self.ui.show_flyout(self.tray.icon_rect());
        }
        self.quitting |= cmd.exit;
    }

    pub(crate) fn run(&mut self) -> io::Result<()> {
        let result = self.message_loop();
        self.settings.last_session_devices = self
            .backend
            .devices()
            .iter()
            .filter(|d| d.state == DeviceState::Connected)
            .map(|d| d.id.clone())
            .collect();
        self.save();
        result
    }

    fn message_loop(&mut self) -> io::Result<()> {
        while !self.quitting {
            self.tick();
            let deadline = self.backend.next_deadline();
            let deadline = self.save_after.map_or(deadline, |save| save.min(deadline));
            if let Some(msg) = host::wait_until(deadline)? {
                if msg.message == WM_QUIT {
                    break;
                }
                if !self.ui.pre_translate(&msg) {
                    // SAFETY: USER32 supplied this message; all windows dispatch on this thread.
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
            for event in host::take_events() {
                match event {
                    Event::Activate(args) => self.activate(&args, true),
                    Event::Shell(msg, wp, lp) => self.shell_message(msg, wp, lp),
                    Event::Quit => self.quitting = true,
                }
                if self.quitting {
                    break;
                }
            }
            for action in self.ui.take_actions() {
                if self.quitting {
                    break;
                }
                self.action(action);
            }
        }
        Ok(())
    }

    fn shell_message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) {
        match self.tray.on_message(msg, wp, lp) {
            Some(TrayEvent::Invoked) => self.ui.toggle_flyout(self.tray.icon_rect()),
            Some(TrayEvent::Menu(x, y)) => {
                self.ui.dismiss();
                let labels = ["Menu_Open", "Menu_Bluetooth", "Menu_Settings", "Menu_Exit"].map(get);
                match self.tray.show_menu(x, y, labels) {
                    1 => self.ui.show_flyout(self.tray.icon_rect()),
                    2 => open_uri("ms-settings:bluetooth"),
                    3 => self.show_settings(),
                    4 => self.quitting = true,
                    _ => {}
                }
            }
            Some(TrayEvent::ThemeChanged) => self.refresh(),
            None => {}
        }
    }

    fn tick(&mut self) {
        let mut changed = self.backend.tick();
        if let Some(result) = self.elevation.as_ref().and_then(|r| match r.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Some(false)),
        }) {
            self.elevation = None;
            if let Some(success) = result {
                self.absolute_disabled = audio::absolute_volume_disabled();
                self.absolute_message = get(if success {
                    "AbsoluteVolume_Restart"
                } else {
                    "AbsoluteVolume_Failed"
                })
                .into();
                changed = true;
            }
        }
        if self.save_after.is_some_and(|time| Instant::now() >= time) {
            self.save();
        }
        if changed {
            self.refresh();
        }
        let notices: Vec<_> = self.backend.drain_notices().collect();
        for notice in notices {
            match notice {
                Notice::Connected { id, name } if self.settings.show_notifications => self.toast(
                    &device_tag(&id),
                    &get("Toast_Connected_Title").replace("{0}", &name),
                    get("Toast_Connected_Body"),
                    Some(get("Action_Disconnect")),
                ),
                Notice::Disconnected { id, name } if self.settings.show_notifications => self
                    .toast(
                        &device_tag(&id),
                        &get("Toast_Disconnected_Title").replace("{0}", &name),
                        get("Toast_Disconnected_Body"),
                        None,
                    ),
                Notice::Remove { id } => {
                    if let Some(toasts) = &self.notifications
                        && let Err(e) = toasts.remove(&device_tag(&id))
                    {
                        log::write(&format!("Remove notification: {e}"));
                    }
                }
                Notice::OpenBluetoothSettings => {
                    self.ui.dismiss();
                    open_uri("ms-settings:bluetooth");
                }
                _ => {}
            }
        }
    }

    fn toast(&self, tag: &str, title: &str, body: &str, disconnect: Option<&str>) {
        if let Some(toasts) = &self.notifications
            && let Err(e) = toasts.show(tag, title, body, disconnect)
        {
            log::write(&format!("Show notification: {e}"));
        }
    }

    fn show_settings(&mut self) {
        self.ui.dismiss();
        self.startup = shell::startup_enabled();
        self.absolute_disabled = audio::absolute_volume_disabled();
        self.refresh();
        self.ui.show_settings();
    }

    fn action(&mut self, action: Action) {
        match action {
            Action::ToggleDevice(id) => self.backend.toggle_device(&id),
            Action::Pin(id) => {
                let Some(device) = self.backend.devices().iter().find(|d| d.id == id) else {
                    return;
                };
                let pinned = !device.auto_connect;
                self.settings
                    .auto_connect_devices
                    .retain(|item| !item.eq_ignore_ascii_case(&id));
                if pinned {
                    self.settings.auto_connect_devices.push(id.clone());
                }
                self.backend.set_auto_connect(&id, pinned);
                self.save();
            }
            Action::Volume(value) => {
                self.settings.phone_volume = f64::from(value.min(100)) / 100.;
                self.backend.set_phone_volume(self.settings.phone_volume);
                self.save_after = Some(Instant::now() + SAVE_AFTER_DRAG);
            }
            Action::TurnOnBluetooth => self.backend.turn_bluetooth_on(),
            Action::Settings => return self.show_settings(),
            Action::Exit => {
                self.quitting = true;
                return;
            }
            Action::OpenUri(uri) => return open_uri(uri),
            Action::Startup(enable) => {
                if let Err(e) = shell::set_startup(enable) {
                    log::write(&format!("Change startup setting: {e}"));
                }
                self.startup = shell::startup_enabled();
            }
            Action::Restore(enable) => {
                self.settings.restore_last_session = enable;
                self.save();
            }
            Action::Notifications(enable) => {
                self.settings.show_notifications = enable;
                self.save();
            }
            Action::LockVolume(enable) => {
                self.settings.lock_master_volume = enable;
                self.backend.set_lock_master(enable);
                self.save();
            }
            Action::Theme(theme) => {
                self.settings.theme = theme.to_owned();
                self.save();
            }
            Action::ToggleAbsolute => {
                if self.elevation.is_none() {
                    self.absolute_message.clear();
                    let disabled = !self.absolute_disabled;
                    let (send, receive) = mpsc::channel();
                    self.elevation = Some(receive);
                    let wake = host::Wake::current();
                    std::thread::spawn(move || {
                        if send
                            .send(audio::set_absolute_volume_disabled(disabled))
                            .is_ok()
                        {
                            wake.post();
                        }
                    });
                }
            }
        }
        self.refresh();
    }

    fn save(&mut self) {
        self.save_after = None;
        if let Err(e) = self.settings.save(&self.folder) {
            log::write(&format!("Save settings: {e}"));
        }
    }

    fn refresh(&mut self) {
        let devices = self.backend.devices();
        let names: Vec<_> = devices
            .iter()
            .filter(|d| d.state == DeviceState::Connected)
            .map(|d| d.name.as_str())
            .collect();
        let tooltip = if names.is_empty() {
            get("Tray_Idle").to_owned()
        } else {
            get("Tray_Connected").replace("{0}", &names.join(", "))
        };
        self.tray.update(&tooltip, !names.is_empty());
        let dark = match self.settings.theme.as_str() {
            "Light" => false,
            "Dark" => true,
            _ => shell::system_dark(),
        };
        self.ui.update(Model {
            devices: devices.iter().map(device_row).collect(),
            bluetooth_off: self.backend.bluetooth_off(),
            volume: (self.settings.phone_volume * 100.)
                .round_ties_even()
                .clamp(0., 100.) as u8,
            startup: self.startup,
            restore: self.settings.restore_last_session,
            notifications: self.settings.show_notifications,
            lock_volume: self.settings.lock_master_volume,
            theme: self.settings.theme.clone(),
            dark,
            absolute_disabled: self.absolute_disabled,
            absolute_message: self.absolute_message.clone(),
        });
    }
}

fn device_row(device: &Device) -> DeviceRow {
    let (status, action) = match device.state {
        DeviceState::Connected => (get("Status_Connected"), "Action_Disconnect"),
        DeviceState::Connecting => (get("Status_Connecting"), "Action_Cancel"),
        DeviceState::Error => (
            device
                .error
                .as_deref()
                .unwrap_or_else(|| get("Error_Unknown")),
            "Action_Connect",
        ),
        DeviceState::Disconnected if device.auto_connect => {
            (get("Status_Waiting"), "Action_Connect")
        }
        DeviceState::Disconnected => (get("Status_NotConnected"), "Action_Connect"),
    };
    DeviceRow {
        id: device.id.clone(),
        name: device.name.clone(),
        status: status.into(),
        action: get(action).into(),
        connected: device.state == DeviceState::Connected,
        pinned: device.auto_connect,
    }
}

fn device_tag(id: &str) -> String {
    let hash = Sha256::digest(id.as_bytes());
    format!(
        "{:016X}",
        u64::from_be_bytes(hash[..8].try_into().expect("SHA-256 is 32 bytes"))
    )
}

fn open_uri(uri: &'static str) {
    // SAFETY: All callers supply one of the application's fixed Settings or project URIs.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(uri),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if result.0 as usize <= 32 {
        log::write(&format!("Could not open {uri}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tags_match_the_previous_sha256_prefix() {
        assert_eq!(device_tag("abc"), "BA7816BF8F01CFEA");
    }
}
