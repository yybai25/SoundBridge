//! Recover a stalled A2DP sink at the start of a connection. All COM objects
//! and timers live on the mixer thread, including the temporary mute.

use super::{CONTEXT, MUTE_THRESHOLD};
use crate::log;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::E_POINTER;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, Endpoints::IAudioMeterInformation,
    IAudioSessionControl2, IDeviceTopology, IMMDevice, IMMDeviceEnumerator, IMMEndpoint, IPart,
    ISimpleAudioVolume, eCapture,
};
use windows::Win32::Media::KernelStreaming::{IKsJackDescription, KSJACK_DESCRIPTION};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::core::{HSTRING, Interface, Result};

const SAMPLE_INTERVAL: Duration = Duration::from_millis(150);
const SILENCE_LIMIT: Duration = Duration::from_secs(2);
const MUTE_TIME: Duration = Duration::from_secs(1);

pub(super) struct Startup {
    name: String,
    probe: Option<Probe<PhoneSession>>,
    finished: bool,
}

impl Startup {
    pub(super) fn new(name: String) -> Self {
        Self {
            name,
            probe: None,
            finished: false,
        }
    }

    pub(super) fn matches(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    pub(super) fn attach(
        &mut self,
        devices: &IMMDeviceEnumerator,
        session: &IAudioSessionControl2,
        name: &str,
    ) {
        if self.finished || self.probe.is_some() {
            return;
        }
        // SAFETY: the caller owns the session in this MTA. Never touch an inactive old stream.
        if unsafe { session.GetState() } != Ok(AudioSessionStateActive) {
            return;
        }
        match PhoneSession::new(devices, session, name) {
            Ok(Some(path)) => {
                log::write("A2DP SNK: checking initial audio flow");
                self.probe = Some(Probe::new(path, Instant::now()));
            }
            Ok(None) => {} // The endpoint may not yet have appeared. Retry on the next scan.
            Err(e) => log::write(&format!("A2DP SNK: startup check unavailable: {e}")),
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.probe.as_ref().map(|probe| probe.next)
    }

    pub(super) fn poll(&mut self, now: Instant) {
        let Some(probe) = &mut self.probe else { return };
        if now < probe.next {
            return;
        }
        match probe.poll(now) {
            Ok(Step::Wait(delay)) => {
                probe.next = now + delay;
                return;
            }
            Ok(Step::Refresh) => {
                probe.next = Instant::now() + MUTE_TIME;
                log::write("A2DP SNK: active but silent, refreshing phone session");
                return;
            }
            Ok(Step::Done(reason)) => {
                log::write(&format!("A2DP SNK: {reason}"));
                self.finished = true;
            }
            Ok(Step::Rescan) => {}
            Err(e) => log::write(&format!("A2DP SNK: startup check stopped: {e}")),
        }
        // An old session may disappear just as its replacement starts. Allow
        // the next scan to bind that replacement unless we already refreshed.
        self.finished |= probe.owns_mute || probe.verify_until.is_some();
        self.probe = None;
    }

    pub(super) fn user_muted(&mut self) {
        if let Some(probe) = self.probe.take() {
            probe.user_muted();
            self.finished = true;
        }
    }
}

#[derive(Clone, Copy)]
enum Signal {
    Inactive,
    Muted,
    Audible,
    Idle,
    Silent,
}

trait AudioPath {
    fn signal(&self) -> Result<Signal>;
    fn set_mute(&self, muted: bool) -> Result<()>;
}

struct PhoneSession {
    session: IAudioSessionControl2,
    volume: ISimpleAudioVolume,
    meter: IAudioMeterInformation,
    jack: IKsJackDescription,
}

impl PhoneSession {
    fn new(
        devices: &IMMDeviceEnumerator,
        session: &IAudioSessionControl2,
        name: &str,
    ) -> Result<Option<Self>> {
        let Some(jack) = capture_jack(devices, name)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            session: session.clone(),
            volume: session.cast()?,
            meter: session.cast()?,
            jack,
        }))
    }
}

impl AudioPath for PhoneSession {
    fn signal(&self) -> Result<Signal> {
        // SAFETY: the probe holds these interfaces on the MTA that obtained them.
        unsafe {
            if self.session.GetState()? != AudioSessionStateActive {
                return Ok(Signal::Inactive);
            }
            if self.volume.GetMute()?.as_bool() || self.volume.GetMasterVolume()? <= MUTE_THRESHOLD
            {
                return Ok(Signal::Muted);
            }
            if self.meter.GetPeakValue()? > 0.0 {
                return Ok(Signal::Audible);
            }
            let mut jack = KSJACK_DESCRIPTION::default();
            self.jack.GetJackDescription(0, &mut jack)?;
            // Some adapters report connected even while paused. This is a
            // necessary condition for a refresh, not proof of playback.
            Ok(if jack.IsConnected.as_bool() {
                Signal::Silent
            } else {
                Signal::Idle
            })
        }
    }

    fn set_mute(&self, muted: bool) -> Result<()> {
        // SAFETY: this is the session matched to the phone, never the master endpoint.
        unsafe { self.volume.SetMute(muted, &CONTEXT) }
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Wait(Duration),
    Refresh,
    Rescan,
    Done(&'static str),
}

struct Probe<P: AudioPath> {
    path: P,
    next: Instant,
    silent_since: Option<Instant>,
    owns_mute: bool,
    verify_until: Option<Instant>,
}

impl<P: AudioPath> Probe<P> {
    fn new(path: P, now: Instant) -> Self {
        Self {
            path,
            next: now,
            silent_since: None,
            owns_mute: false,
            verify_until: None,
        }
    }

    fn poll(&mut self, now: Instant) -> Result<Step> {
        if self.owns_mute {
            self.restore()?;
            self.verify_until = Some(now + SILENCE_LIMIT);
            return Ok(Step::Wait(SAMPLE_INTERVAL));
        }
        match self.path.signal()? {
            Signal::Inactive => return Ok(Step::Rescan),
            Signal::Muted => return Ok(Step::Done("session muted or at zero volume")),
            Signal::Audible => {
                return Ok(Step::Done(if self.verify_until.is_some() {
                    "audio signal restored"
                } else {
                    "audio signal present"
                }));
            }
            _ if self.verify_until.is_some_and(|until| now >= until) => {
                return Ok(Step::Done("no signal observed after session refresh"));
            }
            _ if self.verify_until.is_some() => {}
            Signal::Idle => {
                self.silent_since = None;
                return Ok(Step::Wait(Duration::from_secs(1)));
            }
            Signal::Silent
                if now.duration_since(*self.silent_since.get_or_insert(now)) >= SILENCE_LIMIT =>
            {
                // A real mute transition can restart Windows' stalled A2DP capture
                // path. Setting false on an already unmuted session has no effect.
                self.path.set_mute(true)?;
                self.owns_mute = true;
                return Ok(Step::Refresh);
            }
            Signal::Silent => {}
        }
        Ok(Step::Wait(SAMPLE_INTERVAL))
    }

    fn user_muted(mut self) {
        // The user now owns the mute. Neither the timer nor Drop should undo it.
        self.owns_mute = false;
    }

    fn restore(&mut self) -> Result<()> {
        if self.owns_mute {
            self.path.set_mute(false)?;
            self.owns_mute = false;
        }
        Ok(())
    }
}

impl<P: AudioPath> Drop for Probe<P> {
    fn drop(&mut self) {
        if let Err(e) = self.restore() {
            log::write(&format!("A2DP SNK: failed to restore temporary mute: {e}"));
        }
    }
}

fn capture_jack(devices: &IMMDeviceEnumerator, name: &str) -> Result<Option<IKsJackDescription>> {
    // Windows hides the A2DP sink from EnumAudioEndpoints(eCapture), including
    // DEVICE_STATEMASK_ALL. The PnP endpoint keys still expose the opaque MMDevice IDs.
    let endpoints =
        windows_registry::LOCAL_MACHINE.open(r"SYSTEM\CurrentControlSet\Enum\SWD\MMDEVAPI")?;
    let mut found: Option<IMMDevice> = None;
    for id in endpoints.keys()? {
        let title = endpoints
            .open(&id)
            .and_then(|k| k.get_string("FriendlyName"));
        if !title.is_ok_and(|s| s.eq_ignore_ascii_case(name)) {
            continue;
        }
        // SAFETY: GetDevice borrows the NUL-terminated ID for the call only.
        unsafe {
            let Ok(device) = devices.GetDevice(&HSTRING::from(&id)) else {
                continue;
            };
            if device.GetState()? == DEVICE_STATE_ACTIVE
                && device.cast::<IMMEndpoint>()?.GetDataFlow()? == eCapture
            {
                if found.is_some() {
                    return Ok(None); // Ambiguous device names are unsafe for automatic recovery.
                }
                found = Some(device);
            }
        }
    }
    let Some(device) = found else { return Ok(None) };
    // SAFETY: the adapter connector supplies an owned IKsJackDescription on
    // successful activation. Transfer the returned reference exactly once.
    unsafe {
        let topology = device.Activate::<IDeviceTopology>(CLSCTX_ALL, None)?;
        let part = topology
            .GetConnector(0)?
            .GetConnectedTo()?
            .cast::<IPart>()?;
        let mut raw = std::ptr::null_mut();
        part.Activate(CLSCTX_ALL.0, &IKsJackDescription::IID, Some(&mut raw))?;
        if raw.is_null() {
            return Err(E_POINTER.into());
        }
        Ok(Some(IKsJackDescription::from_raw(raw)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeSession<'a> {
        signal: Signal,
        mutes: &'a RefCell<Vec<bool>>,
    }

    impl AudioPath for FakeSession<'_> {
        fn signal(&self) -> Result<Signal> {
            Ok(self.signal)
        }
        fn set_mute(&self, muted: bool) -> Result<()> {
            self.mutes.borrow_mut().push(muted);
            Ok(())
        }
    }

    fn silent(mutes: &RefCell<Vec<bool>>, now: Instant) -> Probe<FakeSession<'_>> {
        let mut probe = Probe::new(
            FakeSession {
                signal: Signal::Silent,
                mutes,
            },
            now,
        );
        assert_eq!(probe.poll(now).unwrap(), Step::Wait(SAMPLE_INTERVAL));
        probe
    }

    #[test]
    fn stalled_connection_gets_one_mute_cycle_even_if_still_silent() {
        let mutes = RefCell::default();
        let now = Instant::now();
        let mut probe = silent(&mutes, now);
        let due = now + SILENCE_LIMIT;
        assert_eq!(
            probe.poll(due - SAMPLE_INTERVAL).unwrap(),
            Step::Wait(SAMPLE_INTERVAL)
        );
        assert_eq!(probe.poll(due).unwrap(), Step::Refresh);
        assert_eq!(*mutes.borrow(), [true]);
        assert_eq!(
            probe.poll(due + MUTE_TIME).unwrap(),
            Step::Wait(SAMPLE_INTERVAL)
        );
        assert!(matches!(
            probe.poll(due + MUTE_TIME + SILENCE_LIMIT).unwrap(),
            Step::Done(_)
        ));
        drop(probe);
        assert_eq!(*mutes.borrow(), [true, false]);
    }

    #[test]
    fn an_idle_source_resets_the_timer_and_audio_or_user_mute_ends_the_check() {
        let mutes = RefCell::default();
        let now = Instant::now();
        for signal in [Signal::Muted, Signal::Audible] {
            let mut probe = silent(&mutes, now);
            probe.path.signal = Signal::Idle;
            assert!(matches!(
                probe.poll(now + SILENCE_LIMIT).unwrap(),
                Step::Wait(_)
            ));
            probe.path.signal = Signal::Silent;
            assert_eq!(
                probe.poll(now + SILENCE_LIMIT * 2).unwrap(),
                Step::Wait(SAMPLE_INTERVAL)
            );
            probe.path.signal = signal;
            assert!(matches!(
                probe.poll(now + SILENCE_LIMIT * 3).unwrap(),
                Step::Done(_)
            ));
        }
        assert!(mutes.borrow().is_empty());
    }

    #[test]
    fn expired_session_can_be_replaced_and_link_teardown_restores_only_our_mute() {
        let mutes = RefCell::default();
        let now = Instant::now();
        let mut expired = silent(&mutes, now);
        expired.path.signal = Signal::Inactive;
        assert_eq!(expired.poll(now + SILENCE_LIMIT).unwrap(), Step::Rescan);
        drop(expired);
        let mut first = silent(&mutes, now);
        assert_eq!(first.poll(now + SILENCE_LIMIT).unwrap(), Step::Refresh);
        drop(first);
        assert_eq!(*mutes.borrow(), [true, false]);
        let mut second = silent(&mutes, now);
        assert_eq!(second.poll(now + SILENCE_LIMIT).unwrap(), Step::Refresh);
        second.user_muted();
        assert_eq!(*mutes.borrow(), [true, false, true]);
    }
}
