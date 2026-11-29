use crate::{
    audio::{self, Backend, Device, DeviceState, Notice},
    command_line::CommandLine,
    host::{self, Event},
    log,
    settings::{self, Settings},
    shell::{self, Notifications, ToastAction, TrayIcons},
    strings::get,
    ui::{Action, DeviceRow, Model, Panel, PanelWindow, SettingsPage, WindowInput},
};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    io,
    path::PathBuf,
    rc::Rc,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
    core::{HSTRING, w},
};
use windows_reactor::{
    Application, ApplicationContext, ApplicationView, ApplicationViewContext, Key, LocalSender,
    Menu, MenuItem, NotifyIcon, ScreenPoint,
};

const SAVE_AFTER_DRAG: Duration = Duration::from_millis(600);
const PANEL: &str = "panel";
const SETTINGS: &str = "settings";

pub(crate) struct Launch {
    app: RefCell<Option<App>>,
    arguments: Vec<String>,
}

#[derive(Clone)]
pub(crate) enum Message {
    Host,
    Tray(ScreenPoint),
    Menu(Key),
    Action(Action),
}

pub(crate) struct App {
    backend: Backend,
    wake: host::Wake,
    icons: TrayIcons,
    panel: PanelWindow,
    anchor: Option<RECT>,
    sender: Option<Rc<LocalSender<Message>>>,
    notifications: Option<Notifications>,
    settings: Settings,
    folder: PathBuf,
    startup: bool,
    absolute_disabled: bool,
    absolute_message: String,
    elevation: Option<Receiver<Option<bool>>>,
    save_after: Option<Instant>,
    quitting: bool,
    volume_before_mute: u8,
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
        let icons = TrayIcons::load(&folder)?;
        let wake = host::Wake::new(hwnd);
        let backend = Backend::new(
            &settings.auto_connect_devices,
            restore,
            settings.phone_volume,
            settings.lock_master_volume,
            wake,
        )?;
        Ok(Self {
            backend,
            wake,
            icons,
            panel: PanelWindow::default(),
            anchor: None,
            sender: None,
            notifications,
            settings,
            folder,
            startup: shell::startup_enabled(),
            absolute_disabled: audio::absolute_volume_disabled(),
            absolute_message: String::new(),
            elevation: None,
            save_after: None,
            quitting: false,
            volume_before_mute: 100,
        })
    }

    pub(crate) fn run(self, arguments: Vec<String>) -> io::Result<()> {
        let result = windows_reactor::App::run_application::<Self>(Launch {
            app: RefCell::new(Some(self)),
            arguments,
        });
        host::set_notifier(None);
        result.map_err(io::Error::other)
    }

    fn activate(&mut self, args: &[String], redirected: bool, context: &ApplicationContext<Self>) {
        if args
            .first()
            .is_some_and(|s| s.eq_ignore_ascii_case("--toast-uri"))
        {
            if let [_, uri] = args
                && let Some(action) = shell::toast_activation(uri)
            {
                match action {
                    ToastAction::Open => context.show_window(PANEL),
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
            context.show_window(PANEL);
        }
        self.quitting |= cmd.exit;
    }

    fn first_run(&mut self) {
        if !self.settings.first_run_completed {
            self.settings.first_run_completed = true;
            self.save();
            self.toast(
                "first-run",
                get("Toast_FirstRun_Title"),
                get("Toast_FirstRun_Body"),
                None,
            );
        }
    }

    fn host_events(&mut self, context: &ApplicationContext<Self>) {
        for event in host::take_events() {
            match event {
                Event::Activate(args) => self.activate(&args, true, context),
                Event::Quit => self.quitting = true,
                Event::ThemeChanged => {}
            }
            if self.quitting {
                break;
            }
        }
    }

    fn drive(&mut self, context: &ApplicationContext<Self>) {
        if self.quitting {
            context.exit();
        } else {
            self.tick();
            let deadline = self.backend.next_deadline();
            let deadline = self.save_after.map_or(deadline, |save| save.min(deadline));
            if let Err(error) = self.wake.schedule(deadline) {
                log::write(&format!("Schedule audio and settings updates: {error}"));
            }
        }
    }

    fn tick(&mut self) {
        self.backend.tick();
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
            }
        }
        if self.save_after.is_some_and(|time| Instant::now() >= time) {
            self.save();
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
                    self.panel.dismiss();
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

    fn show_settings(&mut self, context: &ApplicationContext<Self>) {
        self.panel.dismiss();
        self.startup = shell::startup_enabled();
        self.absolute_disabled = audio::absolute_volume_disabled();
        context.show_window(SETTINGS);
    }

    fn action(&mut self, action: Action, context: &ApplicationContext<Self>) {
        match action {
            Action::ToggleDevice(id) => self.backend.toggle_device(&id),
            Action::Pin(id, pinned) => {
                if !self
                    .backend
                    .devices()
                    .iter()
                    .any(|device| device.id == id && device.auto_connect != pinned)
                {
                    return;
                }
                self.settings
                    .auto_connect_devices
                    .retain(|item| !item.eq_ignore_ascii_case(&id));
                if pinned {
                    self.settings.auto_connect_devices.push(id.clone());
                }
                self.backend.set_auto_connect(&id, pinned);
                self.save();
            }
            Action::Volume(value) => self.set_volume(value),
            Action::ToggleMute => {
                let volume = self.volume();
                if volume == 0 {
                    self.set_volume(self.volume_before_mute);
                } else {
                    self.volume_before_mute = volume;
                    self.set_volume(0);
                }
            }
            Action::TurnOnBluetooth => self.backend.turn_bluetooth_on(),
            Action::Settings => self.show_settings(context),
            Action::Exit => self.quitting = true,
            Action::OpenUri(uri) => {
                self.panel.dismiss();
                open_uri(uri);
            }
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
                    let wake = self.wake;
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
            Action::DismissPanel | Action::PanelConfigured => {}
        }
    }

    fn volume(&self) -> u8 {
        (self.settings.phone_volume * 100.)
            .round_ties_even()
            .clamp(0., 100.) as u8
    }

    fn set_volume(&mut self, value: u8) {
        self.settings.phone_volume = f64::from(value.min(100)) / 100.;
        self.backend.set_phone_volume(self.settings.phone_volume);
        self.save_after = Some(Instant::now() + SAVE_AFTER_DRAG);
    }

    fn save(&mut self) {
        self.save_after = None;
        if let Err(e) = self.settings.save(&self.folder) {
            log::write(&format!("Save settings: {e}"));
        }
    }

    fn model(&self) -> Model {
        Model {
            devices: self.backend.devices().iter().map(device_row).collect(),
            bluetooth_off: self.backend.bluetooth_off(),
            volume: self.volume(),
            startup: self.startup,
            restore: self.settings.restore_last_session,
            notifications: self.settings.show_notifications,
            lock_volume: self.settings.lock_master_volume,
            theme: self.settings.theme.clone(),
            absolute_disabled: self.absolute_disabled,
            absolute_message: self.absolute_message.clone(),
        }
    }
}

impl Application for App {
    type Input = Launch;
    type Message = Message;

    fn create(input: &Launch, context: &ApplicationContext<Self>) -> Self {
        let mut app = input
            .app
            .borrow_mut()
            .take()
            .expect("Reactor takes ownership once");
        let sender = Rc::new(context.sender());
        app.sender = Some(Rc::clone(&sender));
        host::set_notifier(Some(Box::new(move || sender.send(Message::Host))));
        app.first_run();
        app.activate(&input.arguments, false, context);
        app.host_events(context);
        app.drive(context);
        app
    }

    fn update(&mut self, message: Message, context: &ApplicationContext<Self>) {
        match message {
            Message::Host => self.host_events(context),
            Message::Tray(point) => {
                self.anchor = Some(RECT {
                    left: point.x,
                    top: point.y,
                    right: point.x,
                    bottom: point.y,
                });
                if !self.panel.dismiss() && !self.panel.just_closed() {
                    context.show_window(PANEL);
                }
            }
            Message::Menu(key) if key == Key::from("panel") => context.show_window(PANEL),
            Message::Menu(key) if key == Key::from("bluetooth") => {
                self.action(Action::OpenUri("ms-settings:bluetooth"), context);
            }
            Message::Menu(key) if key == Key::from("settings") => self.show_settings(context),
            Message::Menu(key) if key == Key::from("exit") => self.quitting = true,
            Message::Menu(_) => {}
            Message::Action(action) => self.action(action, context),
        }
        self.drive(context);
    }

    fn view(&self, _: &Launch, context: &ApplicationViewContext<Self>) -> ApplicationView {
        let names: Vec<_> = self
            .backend
            .devices()
            .iter()
            .filter(|device| device.state == DeviceState::Connected)
            .map(|device| device.name.as_str())
            .collect();
        let tooltip = if names.is_empty() {
            get("Tray_Idle").to_owned()
        } else {
            get("Tray_Connected").replace("{0}", &names.join(", "))
        };
        let menu = Menu::new(
            [
                MenuItem::item("panel", get("Menu_Open")),
                MenuItem::item("bluetooth", get("Menu_Bluetooth")),
                MenuItem::item("settings", get("Menu_Settings")),
                MenuItem::separator("divider"),
                MenuItem::item("exit", get("Menu_Exit")),
            ],
            context.callback(Message::Menu),
        );
        let input = WindowInput {
            model: self.model(),
            anchor: self.anchor,
            panel_window: self.panel.clone(),
            window_icon: self.icons.window.clone(),
            sender: Rc::clone(
                self.sender
                    .as_ref()
                    .expect("Reactor assigned the application sender"),
            ),
        };
        ApplicationView::new()
            .notify_icon(
                "tray",
                NotifyIcon::new(self.icons.tray(!names.is_empty()))
                    .tooltip(shell::tooltip(tooltip))
                    .on_activate(context.callback(Message::Tray))
                    .menu(menu),
            )
            .window::<Panel>(PANEL, input.clone())
            .window::<SettingsPage>(SETTINGS, input)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if self.sender.is_some() {
            self.settings.last_session_devices = self
                .backend
                .devices()
                .iter()
                .filter(|device| device.state == DeviceState::Connected)
                .map(|device| device.id.clone())
                .collect();
            self.save();
        }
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
