//! A2DP discovery, connection lifecycle and per-device retry policy on the application thread.

mod absolute;
#[cfg(test)]
mod tests;
mod volume;

pub use absolute::{absolute_volume_disabled, apply_absolute_volume, set_absolute_volume_disabled};

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationUpdate, DeviceWatcher};
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
use windows::Foundation::{IPropertyValue, Metadata::ApiInformation, TypedEventHandler};
use windows::Media::Audio::{
    AudioPlaybackConnection, AudioPlaybackConnectionOpenResultStatus, AudioPlaybackConnectionState,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::{HSTRING, Interface, Result};

use crate::{host::Wake, log, strings};
use volume::Volume;

const RETRY_INTERVAL: Duration = Duration::from_secs(5);
// Let the Bluetooth stack release a recently closed link before opening the same source.
const COOLDOWN: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceState {
    Disconnected,
    Connecting,
    Connected,
    Error,
}

#[derive(Clone, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub state: DeviceState,
    pub auto_connect: bool,
    pub error: Option<String>,
    failures: u32,
    retry_at: Option<Instant>,
    suppressed: bool,
    opening_at: Option<(Instant, Origin)>,
}

impl Device {
    fn new(id: String, name: String, auto_connect: bool) -> Self {
        Self {
            id,
            name,
            auto_connect,
            state: DeviceState::Disconnected,
            error: None,
            failures: 0,
            retry_at: None,
            suppressed: false,
            opening_at: None,
        }
    }

    fn should_connect(&self, restore: bool, now: Instant) -> bool {
        (self.auto_connect || restore)
            && !self.suppressed
            && matches!(self.state, DeviceState::Disconnected | DeviceState::Error)
            && self.retry_at.is_none_or(|retry| now >= retry)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Manual,
    Automatic,
}

pub enum Notice {
    Connected { id: String, name: String },
    Disconnected { id: String, name: String },
    Remove { id: String },
    OpenBluetoothSettings,
}

enum Event {
    Added(String, String),
    Renamed(String, String),
    Removed(String),
    Enumerated,
    Finished {
        id: String,
        generation: u64,
        origin: Origin,
        result: std::result::Result<(), String>,
    },
    Closed(String, u64),
    FoundRadio(Radio),
    RadioChanged,
    OpenBluetoothSettings,
}

struct Link {
    generation: u64,
    connection: AudioPlaybackConnection,
    token: i64,
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.connection.RemoveStateChanged(self.token);
        let _ = self.connection.Close();
    }
}

pub fn supported() -> bool {
    ApiInformation::IsTypePresent(&HSTRING::from(
        "Windows.Media.Audio.AudioPlaybackConnection",
    ))
    .unwrap_or(false)
}

fn find(devices: &[Device], query: &str) -> Option<usize> {
    let folded = query.to_lowercase();
    if let Some(index) = devices
        .iter()
        .position(|d| d.id.eq_ignore_ascii_case(query) || d.name.to_lowercase() == folded)
    {
        return Some(index);
    }
    let mut partial = devices
        .iter()
        .enumerate()
        .filter(|(_, d)| d.name.to_lowercase().contains(&folded));
    let (index, _) = partial.next()?;
    partial.next().is_none().then_some(index)
}

fn backoff(failures: u32) -> Duration {
    Duration::from_secs((10_u64 << failures.saturating_sub(1).min(4)).min(120))
}

fn format_error(error: windows::core::Error) -> String {
    format!(
        "{} (0x{:08X})",
        error.message().trim(),
        error.code().0 as u32
    )
}

// Each blocking WinRT wait runs in its own MTA, so the application can cancel it via Close.
fn in_mta<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    // SAFETY: called on newly spawned worker threads and paired with RoUninitialize on success.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: this guard stays on the thread that initialized the apartment.
            unsafe { RoUninitialize() }
        }
    }
    let _apartment = Apartment;
    work()
}

#[derive(Clone)]
struct Events {
    sender: Sender<Event>,
    wake: Wake,
}

impl Events {
    fn send(&self, event: Event) {
        if self.sender.send(event).is_ok() {
            self.wake.post();
        }
    }
}

fn watch(tx: &Events) -> Result<DeviceWatcher> {
    let watcher =
        DeviceInformation::CreateWatcherAqsFilter(&AudioPlaybackConnection::GetDeviceSelector()?)?;
    let added = tx.clone();
    watcher.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(
        move |_, info| {
            if let Some(info) = info.as_ref() {
                added.send(Event::Added(
                    info.Id()?.to_string(),
                    info.Name()?.to_string(),
                ));
            }
            Ok(())
        },
    ))?;
    let updated = tx.clone();
    watcher.Updated(
        &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, update| {
            if let Some(update) = update.as_ref()
                && let Ok(value) = update
                    .Properties()?
                    .Lookup(&HSTRING::from("System.ItemNameDisplay"))
                && let Ok(name) = value.cast::<IPropertyValue>()?.GetString()
            {
                updated.send(Event::Renamed(update.Id()?.to_string(), name.to_string()));
            }
            Ok(())
        }),
    )?;
    let removed = tx.clone();
    watcher.Removed(
        &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, update| {
            if let Some(update) = update.as_ref() {
                removed.send(Event::Removed(update.Id()?.to_string()));
            }
            Ok(())
        }),
    )?;
    let enumerated = tx.clone();
    watcher.EnumerationCompleted(&TypedEventHandler::new(move |_, _| {
        enumerated.send(Event::Enumerated);
        Ok(())
    }))?;
    watcher.Start()?;
    Ok(watcher)
}

pub struct Backend {
    devices: Vec<Device>,
    pins: HashSet<String>,
    restore: HashSet<String>,
    // Action Center can launch us before the device watcher has delivered its first row.
    suppress_on_arrival: HashSet<String>,
    requests: Vec<String>,
    watcher: DeviceWatcher,
    links: HashMap<String, Link>,
    closed_at: HashMap<String, Instant>,
    generation: u64,
    next_retry: Instant,
    sender: Events,
    receiver: Receiver<Event>,
    notices: Vec<Notice>,
    radio: Option<(Radio, i64)>,
    bluetooth_off: bool,
    volume: Option<Volume>,
    dirty: bool,
}

impl Backend {
    pub fn new(
        pins: &[String],
        restore: &[String],
        phone_volume: f64,
        lock_master: bool,
        wake: Wake,
    ) -> Result<Self> {
        let (tx, receiver) = mpsc::channel();
        let sender = Events { sender: tx, wake };
        let watcher = watch(&sender)?;
        // The radio access prompt must be initiated from the foreground/application thread.
        if let Ok(access) = Radio::RequestAccessAsync() {
            let tx = sender.clone();
            thread::spawn(move || {
                if let Err(error) = in_mta(|| {
                    access.join()?;
                    let radios = Radio::GetRadiosAsync()?.join()?;
                    for i in 0..radios.Size()? {
                        let radio = radios.GetAt(i)?;
                        if radio.Kind()? == RadioKind::Bluetooth {
                            tx.send(Event::FoundRadio(radio));
                            break;
                        }
                    }
                    Ok(())
                }) {
                    log::write(&format!("Radio access failed: {error}"));
                }
            });
        }
        let volume = Volume::new(phone_volume as f32, lock_master)
            .inspect_err(|e| log::write(&format!("Core Audio unavailable: {e}")))
            .ok();
        Ok(Self {
            pins: pins.iter().map(|s| s.to_lowercase()).collect(),
            restore: restore.iter().map(|s| s.to_lowercase()).collect(),
            suppress_on_arrival: HashSet::new(),
            devices: Vec::new(),
            requests: Vec::new(),
            watcher,
            links: HashMap::new(),
            closed_at: HashMap::new(),
            generation: 0,
            next_retry: Instant::now() + RETRY_INTERVAL,
            sender,
            receiver,
            notices: Vec::new(),
            radio: None,
            bluetooth_off: false,
            volume,
            dirty: true,
        })
    }

    pub fn devices(&self) -> &[Device] {
        &self.devices
    }
    pub fn bluetooth_off(&self) -> bool {
        self.bluetooth_off
    }
    pub fn drain_notices(&mut self) -> impl Iterator<Item = Notice> + '_ {
        self.notices.drain(..)
    }

    pub fn next_deadline(&self) -> Instant {
        self.devices
            .iter()
            .filter_map(|device| device.opening_at.map(|(deadline, _)| deadline))
            .fold(self.next_retry, Instant::min)
    }

    pub fn tick(&mut self) -> bool {
        while let Ok(event) = self.receiver.try_recv() {
            self.handle(event);
        }
        let now = Instant::now();
        if now >= self.next_retry {
            self.try_auto_connect();
            self.next_retry = now + RETRY_INTERVAL;
        }
        for index in 0..self.devices.len() {
            if let Some((deadline, origin)) = self.devices[index].opening_at
                && now >= deadline
            {
                self.devices[index].opening_at = None;
                self.open(index, origin);
            }
        }
        std::mem::take(&mut self.dirty)
    }

    pub fn request_connect(&mut self, query: &str) {
        if let Some(index) = find(&self.devices, query) {
            self.connect(index, Origin::Manual);
        } else {
            self.requests.push(query.to_owned());
        }
    }

    pub fn toggle_device(&mut self, id: &str) {
        if let Some(index) = self.devices.iter().position(|d| d.id == id) {
            if matches!(
                self.devices[index].state,
                DeviceState::Connected | DeviceState::Connecting
            ) {
                self.disconnect(index);
            } else {
                self.connect(index, Origin::Manual);
            }
        }
    }

    pub fn disconnect_device(&mut self, id: &str) {
        if let Some(index) = self.devices.iter().position(|d| d.id == id) {
            self.disconnect(index);
        } else {
            let key = id.to_lowercase();
            self.restore.remove(&key);
            if self.pins.contains(&key) {
                self.suppress_on_arrival.insert(key);
            }
            self.notices.push(Notice::Remove { id: id.into() });
        }
    }

    pub fn request_disconnect(&mut self, query: Option<&str>) {
        self.requests.clear();
        if let Some(query) = query {
            if let Some(index) = find(&self.devices, query) {
                self.disconnect(index);
            }
        } else {
            for index in 0..self.devices.len() {
                if matches!(
                    self.devices[index].state,
                    DeviceState::Connected | DeviceState::Connecting
                ) {
                    self.disconnect(index);
                }
            }
        }
    }

    pub fn set_auto_connect(&mut self, id: &str, enabled: bool) {
        if enabled {
            self.pins.insert(id.to_lowercase());
        } else {
            self.pins.remove(&id.to_lowercase());
        }
        if let Some(device) = self.devices.iter_mut().find(|d| d.id == id) {
            device.auto_connect = enabled;
            if enabled {
                device.suppressed = false;
                device.failures = 0;
                device.retry_at = None;
                self.try_auto_connect();
            }
            self.dirty = true;
        }
    }

    pub fn set_phone_volume(&mut self, level: f64) {
        if let Some(volume) = &mut self.volume {
            volume.set_level(level as f32);
        }
    }

    pub fn set_lock_master(&mut self, enabled: bool) {
        if let Some(volume) = &mut self.volume {
            volume.set_lock(enabled);
        }
    }

    pub fn turn_bluetooth_on(&mut self) {
        let Some((radio, _)) = &self.radio else {
            self.notices.push(Notice::OpenBluetoothSettings);
            return;
        };
        let radio = radio.clone();
        let tx = self.sender.clone();
        thread::spawn(move || {
            if !matches!(
                in_mta(|| radio.SetStateAsync(RadioState::On)?.join()),
                Ok(RadioAccessStatus::Allowed)
            ) {
                tx.send(Event::OpenBluetoothSettings);
            }
        });
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Added(id, name) => {
                if self.devices.iter().any(|d| d.id == id) {
                    return;
                }
                let key = id.to_lowercase();
                let pinned = self.pins.contains(&key);
                let name = if name.trim().is_empty() {
                    strings::get("UnknownDevice").to_owned()
                } else {
                    name
                };
                let index = self.devices.len();
                let mut device = Device::new(id, name, pinned);
                device.suppressed = self.suppress_on_arrival.remove(&key);
                self.devices.push(device);
                if let Some(request) = self
                    .requests
                    .iter()
                    .position(|q| find(&self.devices, q) == Some(index))
                {
                    self.requests.remove(request);
                    self.connect(index, Origin::Manual);
                }
                self.dirty = true;
            }
            Event::Renamed(id, name) => {
                if let Some(d) = self.devices.iter_mut().find(|d| d.id == id) {
                    d.name = name;
                    self.dirty = true;
                }
            }
            Event::Removed(id) => {
                self.close_link(&id);
                self.devices.retain(|d| d.id != id);
                self.dirty = true;
            }
            Event::Enumerated => self.try_auto_connect(),
            Event::Finished {
                id,
                generation,
                origin,
                result,
            } => {
                if self.current(&id, generation)
                    && let Some(index) = self.devices.iter().position(|d| d.id == id)
                {
                    self.finished(index, origin, result);
                }
            }
            Event::Closed(id, generation) => {
                if !self.current(&id, generation) {
                    return;
                }
                self.close_link(&id);
                if let Some(d) = self.devices.iter_mut().find(|d| d.id == id) {
                    if d.state == DeviceState::Connected {
                        self.notices.push(Notice::Disconnected {
                            id,
                            name: d.name.clone(),
                        });
                    }
                    log::write(&format!("Link to '{}' closed by the system", d.name));
                    d.state = DeviceState::Disconnected;
                    d.failures = 0;
                    d.retry_at = Some(Instant::now() + RETRY_INTERVAL);
                    self.dirty = true;
                }
            }
            Event::FoundRadio(radio) => {
                let tx = self.sender.clone();
                if let Ok(token) = radio.StateChanged(&TypedEventHandler::new(move |_, _| {
                    tx.send(Event::RadioChanged);
                    Ok(())
                })) {
                    self.radio = Some((radio, token));
                    self.handle(Event::RadioChanged);
                }
            }
            Event::RadioChanged => {
                self.bluetooth_off = self
                    .radio
                    .as_ref()
                    .is_some_and(|(r, _)| r.State().ok() == Some(RadioState::Off));
                self.dirty = true;
            }
            Event::OpenBluetoothSettings => self.notices.push(Notice::OpenBluetoothSettings),
        }
    }

    fn try_auto_connect(&mut self) {
        let now = Instant::now();
        for index in 0..self.devices.len() {
            let d = &self.devices[index];
            if d.should_connect(self.restore.contains(&d.id.to_lowercase()), now) {
                self.connect(index, Origin::Automatic);
            }
        }
    }

    fn current(&self, id: &str, generation: u64) -> bool {
        self.links
            .get(id)
            .is_some_and(|link| link.generation == generation)
    }

    fn close_link(&mut self, id: &str) {
        if let Some(link) = self.links.remove(id) {
            if let Some(volume) = &self.volume {
                volume.closed(link.generation);
            }
            drop(link);
            self.closed_at.insert(id.to_owned(), Instant::now());
        }
    }

    fn disconnect(&mut self, index: usize) {
        let device = &mut self.devices[index];
        log::write(&format!("Disconnect '{}'", device.name));
        device.opening_at = None;
        device.suppressed = true;
        device.state = DeviceState::Disconnected;
        device.error = None;
        let id = device.id.clone();
        self.restore.remove(&id.to_lowercase());
        self.close_link(&id);
        self.notices.push(Notice::Remove { id });
        self.dirty = true;
    }

    fn connect(&mut self, index: usize, origin: Origin) {
        let d = &mut self.devices[index];
        if matches!(d.state, DeviceState::Connected | DeviceState::Connecting) {
            return;
        }
        if origin == Origin::Manual {
            d.suppressed = false;
        }
        log::write(&format!("Connect '{}' ({origin:?})", d.name));
        d.state = DeviceState::Connecting;
        d.error = None;
        let id = d.id.clone();
        self.close_link(&id);
        self.dirty = true;
        if let Some(deadline) = self.closed_at.get(&id).map(|at| *at + COOLDOWN)
            && deadline > Instant::now()
        {
            log::write(&format!(
                "  cooldown {} ms (closed recently)",
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
            ));
            self.devices[index].opening_at = Some((deadline, origin));
            return;
        }
        self.open(index, origin);
    }

    fn open(&mut self, index: usize, origin: Origin) {
        let id = self.devices[index].id.clone();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let connection = match AudioPlaybackConnection::TryCreateFromId(&HSTRING::from(&id)) {
            Ok(connection) => connection,
            Err(error) => {
                let message = if error.code().is_ok()
                    || error.code() == windows::Win32::Foundation::E_POINTER
                {
                    strings::get("Error_Unknown").to_owned()
                } else {
                    format_error(error)
                };
                self.finished(index, origin, Err(message));
                return;
            }
        };
        let tx = self.sender.clone();
        let key = id.clone();
        let token = connection.StateChanged(&TypedEventHandler::<AudioPlaybackConnection, _>::new(
            move |source, _| {
                if let Some(source) = source.as_ref()
                    && source.State()? == AudioPlaybackConnectionState::Closed
                {
                    tx.send(Event::Closed(key.clone(), generation));
                }
                Ok(())
            },
        ));
        let token = match token {
            Ok(token) => token,
            Err(e) => {
                let _ = connection.Close();
                self.finished(index, origin, Err(format_error(e)));
                return;
            }
        };
        self.links.insert(
            id.clone(),
            Link {
                generation,
                connection: connection.clone(),
                token,
            },
        );
        let tx = self.sender.clone();
        thread::spawn(move || {
            let result = in_mta(move || {
                connection.StartAsync()?.join()?;
                let opened = connection.OpenAsync()?.join()?;
                Ok(match opened.Status()? {
                    AudioPlaybackConnectionOpenResultStatus::Success => Ok(()),
                    AudioPlaybackConnectionOpenResultStatus::RequestTimedOut => {
                        Err(strings::get("Error_Timeout").to_owned())
                    }
                    AudioPlaybackConnectionOpenResultStatus::DeniedBySystem => {
                        Err(strings::get("Error_Denied").to_owned())
                    }
                    _ => {
                        let code = opened.ExtendedError()?;
                        Err(if code.is_err() {
                            format_error(windows::core::Error::from_hresult(code))
                        } else {
                            strings::get("Error_Unknown").to_owned()
                        })
                    }
                })
            })
            .map_err(format_error)
            .and_then(|r| r);
            tx.send(Event::Finished {
                id,
                generation,
                origin,
                result,
            });
        });
    }

    fn finished(&mut self, index: usize, origin: Origin, result: std::result::Result<(), String>) {
        let d = &mut self.devices[index];
        match result {
            Ok(()) => {
                log::write(&format!("  '{}': connected", d.name));
                d.state = DeviceState::Connected;
                d.failures = 0;
                if let Some(volume) = &self.volume
                    && let Some(link) = self.links.get(&d.id)
                {
                    volume.opened(link.generation, &d.name);
                }
                self.restore.remove(&d.id.to_lowercase());
                self.notices.push(Notice::Connected {
                    id: d.id.clone(),
                    name: d.name.clone(),
                });
            }
            Err(message) => {
                log::write(&format!("  '{}': {message}", d.name));
                d.state = if origin == Origin::Manual {
                    DeviceState::Error
                } else {
                    DeviceState::Disconnected
                };
                d.error = Some(message);
                d.failures = d.failures.saturating_add(1);
                d.retry_at = Some(Instant::now() + backoff(d.failures));
                let id = d.id.clone();
                self.close_link(&id);
            }
        }
        self.dirty = true;
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.watcher.Stop();
        if let Some((radio, token)) = self.radio.take() {
            let _ = radio.RemoveStateChanged(token);
        }
        // Restore any temporary session mute before tearing down playback.
        drop(self.volume.take());
        self.links.clear();
    }
}
