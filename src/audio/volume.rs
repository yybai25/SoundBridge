//! WASAPI render-session volume control and AVRCP master-volume protection.

mod recovery;

use recovery::Startup;
use std::collections::HashMap;
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{PROPERTYKEY, S_FALSE};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole,
    IAudioSessionControl, IAudioSessionControl2, IAudioSessionManager2, IAudioSessionNotification,
    IAudioSessionNotification_Impl, IChannelAudioVolume, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, ISimpleAudioVolume, MMDeviceEnumerator,
    eMultimedia, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::core::{GUID, Interface, PCWSTR, PWSTR, Ref, Result, implement};

use crate::log;

const CONTEXT: GUID = GUID::from_u128(0x9b0f4c2e_6d1a_4f53_a7f1_3c1e5e0b7d42);
const USER_INPUT_WINDOW_MS: u32 = 1500;
const NEW_SESSION_DELAY: Duration = Duration::from_secs(3);
const MUTE_THRESHOLD: f32 = 0.001;

pub(super) struct Volume {
    tx: Sender<Event>,
    worker: Option<thread::JoinHandle<()>>,
}

enum Event {
    Opened(u64, String),
    Closed(u64, Sender<()>),
    Level(f32),
    Lock(bool),
    Rebind,
    SessionsChanged,
    MasterChanged {
        generation: u64,
        master: Master,
        idle_ms: u32,
    },
    Shutdown,
}

#[derive(Clone, Copy)]
struct Master {
    level: f32,
    muted: bool,
}

impl Volume {
    pub(super) fn new(level: f32, lock: bool) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let events = tx.clone();
        // Core Audio session notifications require the listener to use a multithreaded apartment.
        let worker = thread::Builder::new()
            .name("Core Audio".into())
            .spawn(move || {
                if let Err(e) = super::in_mta(|| Mixer::new(events, level, lock)?.run(rx)) {
                    log::write(&format!("Core Audio unavailable: {e}"));
                }
            })?;
        Ok(Self {
            tx,
            worker: Some(worker),
        })
    }

    pub(super) fn opened(&self, generation: u64, name: &str) {
        let _ = self.tx.send(Event::Opened(generation, name.to_owned()));
    }

    pub(super) fn closed(&self, generation: u64) {
        // Drop a temporary mute before the caller closes the WinRT connection.
        // Bound the wait in case the audio service is unresponsive.
        let (ready, released) = mpsc::channel();
        if self.tx.send(Event::Closed(generation, ready)).is_ok() {
            let _ = released.recv_timeout(Duration::from_millis(250));
        }
    }

    pub(super) fn set_level(&self, level: f32) {
        let _ = self.tx.send(Event::Level(level));
    }
    pub(super) fn set_lock(&self, enabled: bool) {
        let _ = self.tx.send(Event::Lock(enabled));
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        let _ = self.tx.send(Event::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Mixer {
    tx: Sender<Event>,
    enumerator: IMMDeviceEnumerator,
    device_events: IMMNotificationClient,
    sessions: Vec<(IAudioSessionManager2, IAudioSessionNotification)>,
    endpoint: Option<(IAudioEndpointVolume, IAudioEndpointVolumeCallback)>,
    generation: u64,
    master: Option<Master>,
    // Two consecutive connections may have the same device count, name and WASAPI session.
    links: HashMap<u64, Startup>,
    phone_level: f32,
    lock: bool,
}

impl Mixer {
    fn new(tx: Sender<Event>, level: f32, lock: bool) -> Result<Self> {
        // SAFETY: the MTA is initialized and the coclass is requested with its enumerator interface.
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let device_events: IMMNotificationClient = DeviceEvents(tx.clone()).into();
        // SAFETY: the registered callback is retained until unregistration in Drop.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&device_events)? };
        Ok(Self {
            tx,
            enumerator,
            device_events,
            sessions: Vec::new(),
            endpoint: None,
            generation: 0,
            master: None,
            links: HashMap::new(),
            phone_level: level.clamp(0.0, 1.0),
            lock,
        })
    }

    fn run(&mut self, rx: Receiver<Event>) -> Result<()> {
        self.rebind();
        let mut rescan: Option<Instant> = None;
        loop {
            let deadline = self
                .links
                .values()
                .filter_map(Startup::deadline)
                .chain(rescan)
                .min();
            let event = if let Some(deadline) = deadline {
                let wait = deadline.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    let now = Instant::now();
                    for startup in self.links.values_mut() {
                        startup.poll(now);
                    }
                    if rescan.is_some_and(|at| at <= now) {
                        self.apply_sessions(false);
                        rescan = None;
                    }
                    continue;
                }
                match rx.recv_timeout(wait) {
                    Ok(event) => event,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else if let Ok(event) = rx.recv() {
                event
            } else {
                break;
            };
            match event {
                Event::Shutdown => break,
                Event::Opened(generation, name) => {
                    if self.links.is_empty() {
                        self.remember_master();
                    }
                    self.links.insert(generation, Startup::new(name));
                    self.apply_sessions(false);
                    rescan = Some(Instant::now() + NEW_SESSION_DELAY);
                }
                Event::Closed(generation, ready) => {
                    self.links.remove(&generation);
                    let _ = ready.send(());
                    if self.links.is_empty() {
                        rescan = None;
                    }
                }
                Event::Level(level) => {
                    self.phone_level = level.clamp(0.0, 1.0);
                    if self.phone_level <= MUTE_THRESHOLD {
                        for startup in self.links.values_mut() {
                            startup.user_muted();
                        }
                    }
                    self.apply_sessions(true);
                }
                Event::Lock(enabled) => self.lock = enabled,
                Event::Rebind | Event::SessionsChanged => {
                    if matches!(event, Event::Rebind) {
                        self.rebind();
                    }
                    if !self.links.is_empty() {
                        self.apply_sessions(false);
                        // A newly reported session can still have an empty display name.
                        rescan = Some(Instant::now() + NEW_SESSION_DELAY);
                    }
                }
                Event::MasterChanged {
                    generation,
                    master,
                    idle_ms,
                } if generation == self.generation => {
                    if let (Some(previous), Some((endpoint, _))) = (self.master, &self.endpoint)
                        && self.lock
                        && !self.links.is_empty()
                        && idle_ms > USER_INPUT_WINDOW_MS
                    {
                        // SAFETY: the endpoint is held in the MTA and the stable context identifies our own changes.
                        unsafe {
                            let _ = endpoint.SetMasterVolumeLevelScalar(previous.level, &CONTEXT);
                            let _ = endpoint.SetMute(previous.muted, &CONTEXT);
                        }
                    } else {
                        self.master = Some(master);
                    }
                }
                Event::MasterChanged { .. } => {}
            }
        }
        Ok(())
    }

    fn remember_master(&mut self) {
        self.master = self.endpoint.as_ref().and_then(|(endpoint, _)| {
            // SAFETY: this initialized endpoint interface is owned by the current MTA.
            unsafe {
                Some(Master {
                    level: endpoint.GetMasterVolumeLevelScalar().ok()?,
                    muted: endpoint.GetMute().ok()?.as_bool(),
                })
            }
        });
    }

    fn rebind(&mut self) {
        self.unbind();
        self.generation = self.generation.wrapping_add(1);
        // SAFETY: all COM objects remain in the worker apartment; successful registrations retain callbacks.
        unsafe {
            if let Ok(devices) = self
                .enumerator
                .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            {
                for i in 0..devices.GetCount().unwrap_or_default() {
                    let Ok(manager) = devices
                        .Item(i)
                        .and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
                    else {
                        continue;
                    };
                    let notifier: IAudioSessionNotification = SessionEvents(self.tx.clone()).into();
                    if manager.RegisterSessionNotification(&notifier).is_ok() {
                        // Session events start flowing after GetCount on the enumerator.
                        let _ = manager
                            .GetSessionEnumerator()
                            .and_then(|sessions| sessions.GetCount());
                        self.sessions.push((manager, notifier));
                    }
                }
            }
            if let Ok(endpoint) = self
                .enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .and_then(|d| d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None))
            {
                let callback: IAudioEndpointVolumeCallback = EndpointEvents {
                    events: self.tx.clone(),
                    generation: self.generation,
                }
                .into();
                if endpoint.RegisterControlChangeNotify(&callback).is_ok() {
                    self.endpoint = Some((endpoint, callback));
                    self.remember_master();
                }
            }
        }
    }

    fn unbind(&mut self) {
        // SAFETY: each pair is consumed once, on the MTA that registered the callback.
        unsafe {
            for (manager, callback) in self.sessions.drain(..) {
                let _ = manager.UnregisterSessionNotification(&callback);
            }
            if let Some((endpoint, callback)) = self.endpoint.take() {
                let _ = endpoint.UnregisterControlChangeNotify(&callback);
            }
        }
        self.master = None;
    }

    fn apply_sessions(&mut self, user_change: bool) {
        if self.links.is_empty() {
            return;
        }
        // SAFETY: enumerators, managers, and returned sessions all live in the same initialized MTA.
        unsafe {
            for (manager, _) in &self.sessions {
                let Ok(sessions) = manager.GetSessionEnumerator() else {
                    continue;
                };
                for i in 0..sessions.GetCount().unwrap_or_default() {
                    let Ok(session) = sessions
                        .GetSession(i)
                        .and_then(|s| s.cast::<IAudioSessionControl2>())
                    else {
                        continue;
                    };
                    if session.IsSystemSoundsSession() != S_FALSE {
                        continue;
                    }
                    // On Windows 11 the session ID can identify only a protected service host.
                    let name = task_string(session.GetDisplayName().unwrap_or_default());
                    let phone = sink_device(&name);
                    if let Some(device) = phone {
                        let mut matches =
                            self.links.values_mut().filter(|link| link.matches(device));
                        let Some(link) = matches.next() else { continue };
                        if matches.next().is_none() && self.phone_level > MUTE_THRESHOLD {
                            link.attach(&self.enumerator, &session, &name);
                        }
                    } else {
                        let id =
                            task_string(session.GetSessionInstanceIdentifier().unwrap_or_default());
                        if !bluetooth_session_id(&id) {
                            continue;
                        }
                    }
                    if let Err(e) = set_session_volume(&session, self.phone_level, user_change) {
                        log::write(&format!("Failed to set phone volume: {e}"));
                    }
                }
            }
        }
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        self.unbind();
        // SAFETY: the enumerator and notifier stay alive until this returns.
        unsafe {
            let _ = self
                .enumerator
                .UnregisterEndpointNotificationCallback(&self.device_events);
        }
    }
}

/// Consumes a nullable, NUL-terminated string allocated by a Core Audio CoTaskMem out-parameter.
///
/// # Safety
/// A non-null pointer must be exclusively owned and allocated by the COM task allocator.
unsafe fn task_string(value: PWSTR) -> String {
    if value.is_null() {
        return String::new();
    }
    // SAFETY: the caller supplies a valid, owned CoTaskMem string.
    let text = unsafe { String::from_utf16_lossy(value.as_wide()) };
    // SAFETY: the incoming allocation was transferred and is freed exactly once.
    unsafe { CoTaskMemFree(Some(value.0.cast())) };
    text
}

// The microphone prefix is localized, e.g. "麦克风 (Phone A2DP SNK)".
fn sink_device(display: &str) -> Option<&str> {
    let text = display.trim();
    let label = text
        .strip_suffix(')')
        .and_then(|s| s.split_once('('))
        .map_or(text, |(_, inner)| inner);
    let (name, role) = label.rsplit_once(' ')?;
    let (name, profile) = name.rsplit_once(' ')?;
    (!name.is_empty()
        && profile.eq_ignore_ascii_case("A2DP")
        && (role.eq_ignore_ascii_case("SNK") || role.eq_ignore_ascii_case("Sink")))
    .then_some(name)
}

fn bluetooth_session_id(id: &str) -> bool {
    id.split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|field| field.eq_ignore_ascii_case("bthenum") || field.eq_ignore_ascii_case("a2dp"))
}

fn set_session_volume(
    session: &IAudioSessionControl2,
    level: f32,
    user_change: bool,
) -> Result<()> {
    // SAFETY: queried interfaces belong to this session and level is clamped to 0..=1.
    unsafe {
        if let Ok(simple) = session.cast::<ISimpleAudioVolume>() {
            // A passive rescan should not turn a deliberately silent session back up.
            let current = simple.GetMasterVolume()?;
            if !user_change
                && level > MUTE_THRESHOLD
                && (current <= MUTE_THRESHOLD || simple.GetMute()?.as_bool())
            {
                return Ok(());
            }
            if current != level {
                simple.SetMasterVolume(level, &CONTEXT)?;
            }
            // A rescan must not undo a user's Windows mute or an in-progress recovery.
            if user_change || level <= MUTE_THRESHOLD {
                simple.SetMute(level <= MUTE_THRESHOLD, &CONTEXT)?;
            }
            Ok(())
        } else if let Ok(channels) = session.cast::<IChannelAudioVolume>() {
            channels.SetAllVolumes(&vec![level; channels.GetChannelCount()? as usize], &CONTEXT)
        } else {
            log::write("Phone session exposes no volume interface");
            Ok(())
        }
    }
}

#[implement(IAudioSessionNotification)]
struct SessionEvents(Sender<Event>);
impl IAudioSessionNotification_Impl for SessionEvents_Impl {
    fn OnSessionCreated(&self, _: Ref<'_, IAudioSessionControl>) -> Result<()> {
        let _ = self.0.send(Event::SessionsChanged);
        Ok(())
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct EndpointEvents {
    events: Sender<Event>,
    generation: u64,
}
impl IAudioEndpointVolumeCallback_Impl for EndpointEvents_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        // SAFETY: Core Audio lends the notification header for the duration of this callback.
        if let Some(data) = unsafe { data.as_ref() }
            && data.guidEventContext != CONTEXT
        {
            let mut input = LASTINPUTINFO {
                cbSize: size_of::<LASTINPUTINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: the sized writable struct remains valid for the call.
            let idle_ms = unsafe {
                if GetLastInputInfo(&mut input).as_bool() {
                    GetTickCount().wrapping_sub(input.dwTime)
                } else {
                    0
                }
            };
            let _ = self.events.send(Event::MasterChanged {
                generation: self.generation,
                idle_ms,
                master: Master {
                    level: data.fMasterVolume,
                    muted: data.bMuted.as_bool(),
                },
            });
        }
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DeviceEvents(Sender<Event>);
impl IMMNotificationClient_Impl for DeviceEvents_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        self.changed()
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        self.changed()
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        self.changed()
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eMultimedia {
            self.changed()?;
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

impl DeviceEvents {
    fn changed(&self) -> Result<()> {
        let _ = self.0.send(Event::Rebind);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identifies_phone_from_localized_sink_label_without_a_process_or_id() {
        assert_eq!(
            sink_device("麦克风 (我的手机 X200 Pro A2DP SNK)"),
            Some("我的手机 X200 Pro")
        );
        assert_eq!(
            sink_device("Microphone (Phone (2) a2dp Sink)"),
            Some("Phone (2)")
        );
        assert_eq!(sink_device("Phone A2DP SNK"), Some("Phone"));
        assert_eq!(sink_device("Microphone (USB)"), None);
        assert_eq!(sink_device("Headset (Phone A2DP Source)"), None);
        assert_eq!(sink_device(""), None);
    }

    #[test]
    fn service_host_alone_does_not_identify_a_phone() {
        assert!(bluetooth_session_id("BTHENUM\\123"));
        assert!(bluetooth_session_id("a2dp stream"));
        assert!(!bluetooth_session_id(r"\Windows\System32\svchost.exe"));
        assert!(!bluetooth_session_id(r"\Apps\A2DPPlayer.exe"));
        assert!(!bluetooth_session_id(""));
    }
}
