//! WASAPI render-session volume control and AVRCP master-volume protection.

use std::cell::LazyCell;
use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{PROPERTYKEY, S_OK};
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
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::core::{GUID, Interface, PCWSTR, PWSTR, Ref, Result, implement};

use crate::log;

const CONTEXT: GUID = GUID::from_u128(0x9b0f4c2e_6d1a_4f53_a7f1_3c1e5e0b7d42);
const USER_INPUT_WINDOW_MS: u32 = 1500;
const NEW_SESSION_DELAY: Duration = Duration::from_secs(3);

pub(super) struct Volume {
    tx: Sender<Event>,
    connected: usize,
}

enum Event {
    Connected(usize),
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
        thread::Builder::new()
            .name("Core Audio".into())
            .spawn(move || {
                if let Err(e) = super::in_mta(|| Mixer::new(events, level, lock)?.run(rx)) {
                    log::write(&format!("Core Audio unavailable: {e}"));
                }
            })?;
        Ok(Self { tx, connected: 0 })
    }

    pub(super) fn update(&mut self, connected: usize) {
        if self.connected != connected {
            self.connected = connected;
            let _ = self.tx.send(Event::Connected(connected));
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
    connected: usize,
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
            connected: 0,
            phone_level: level.clamp(0.0, 1.0),
            lock,
        })
    }

    fn run(&mut self, rx: Receiver<Event>) -> Result<()> {
        self.rebind();
        let mut rescan: Option<Instant> = None;
        loop {
            let event = if let Some(deadline) = rescan {
                let wait = deadline.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    self.apply_sessions(true);
                    rescan = None;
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
                Event::Connected(count) => {
                    let first = self.connected == 0 && count > 0;
                    self.connected = count;
                    if first {
                        self.remember_master();
                        self.apply_sessions(false);
                        rescan = Some(Instant::now() + NEW_SESSION_DELAY);
                    }
                }
                Event::Level(level) => {
                    self.phone_level = level.clamp(0.0, 1.0);
                    self.apply_sessions(false);
                }
                Event::Lock(enabled) => self.lock = enabled,
                Event::Rebind => self.rebind(),
                Event::SessionsChanged => self.apply_sessions(false),
                Event::MasterChanged {
                    generation,
                    master,
                    idle_ms,
                } if generation == self.generation => {
                    if let (Some(previous), Some((endpoint, _))) = (self.master, &self.endpoint)
                        && self.lock
                        && self.connected > 0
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
        self.apply_sessions(false);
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

    fn apply_sessions(&self, diagnostic: bool) {
        if self.connected == 0 && !diagnostic {
            return;
        }
        if diagnostic {
            log::write(&format!(
                "Render sessions (connected, devices={})",
                self.connected
            ));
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
                    let Ok(identifier) = session.GetSessionInstanceIdentifier() else {
                        continue;
                    };
                    let id = task_string(identifier);
                    let pid = session.GetProcessId().unwrap_or_default();
                    let process = LazyCell::new(|| process_name(pid));
                    let phone = phone_session(session.IsSystemSoundsSession() == S_OK, &id, || {
                        process.eq_ignore_ascii_case("svchost")
                    });
                    if diagnostic {
                        let name = task_string(session.GetDisplayName().unwrap_or_default());
                        log::write(&format!(
                            "    phone={phone} pid={pid} proc={} name='{name}' id={id}",
                            *process
                        ));
                    }
                    if phone
                        && self.connected > 0
                        && let Err(e) = set_session_volume(&session, self.phone_level)
                    {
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

fn process_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    // SAFETY: OpenProcess returns a caller-owned handle; requesting query access does not mutate the process.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return String::new();
    };
    // SAFETY: this guard assumes unique ownership of the handle returned by OpenProcess.
    let _handle = unsafe { OwnedHandle::from_raw_handle(process.0) };
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    // SAFETY: buffer has length writable UTF-16 units and the process handle remains open.
    if unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    }
    .is_err()
    {
        return String::new();
    }
    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    Path::new(&path)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn phone_session(system_sound: bool, id: &str, is_service: impl FnOnce() -> bool) -> bool {
    let id = id.to_ascii_lowercase();
    !system_sound && (id.contains("bthenum") || id.contains("a2dp") || is_service())
}

fn set_session_volume(session: &IAudioSessionControl2, level: f32) -> Result<()> {
    // SAFETY: queried interfaces belong to this session and level is clamped to 0..=1.
    unsafe {
        if let Ok(simple) = session.cast::<ISimpleAudioVolume>() {
            simple.SetMasterVolume(level, &CONTEXT)?;
            // Some phones leak a faint signal at zero without a separate mute.
            simple.SetMute(level <= 0.001, &CONTEXT)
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
    fn system_sounds_are_excluded_even_on_service_sessions() {
        assert!(!phone_session(true, "A2DP", || panic!(
            "system sounds must short-circuit"
        )));
        assert!(phone_session(false, "BTHENUM\\123", || panic!(
            "tagged session must short-circuit"
        )));
        assert!(phone_session(false, "a2dp stream", || false));
        assert!(phone_session(false, "", || true));
        assert!(!phone_session(false, "app", || false));
    }
}
