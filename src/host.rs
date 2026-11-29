//! The hidden top-level window receives shell broadcasts and redirected activations.
#[cfg(test)]
mod tests;
use std::{
    cell::{Cell, RefCell},
    io, mem, slice, thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
        },
        System::{
            DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW, Threading::CreateMutexW,
        },
        UI::WindowsAndMessaging::{
            AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowW,
            GetWindowThreadProcessId, KillTimer, PostMessageW, RegisterClassW, SMTO_ABORTIFHUNG,
            SendMessageTimeoutW, SetTimer, WM_CLOSE, WM_COPYDATA, WM_ENDSESSION, WM_NULL,
            WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
        },
    },
    core::{Error, HSTRING, PCWSTR, w},
};

const HOST_CLASS: &str = "SoundBridge.Rust.MainWindow";
const MUTEX_NAME: &str = r"Local\SoundBridge.Main";
const COPYDATA_ID: usize = 0x5342_0001;
// A Windows command line has at most 32,767 UTF-16 units; allow JSON escaping.
const MAX_PAYLOAD: u32 = 256 * 1024;
const DEADLINE_TIMER: usize = 1;

pub(crate) enum Event {
    Activate(Vec<String>),
    ThemeChanged,
    Quit,
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static NOTIFIER: RefCell<Option<Box<dyn Fn() -> bool>>> = const { RefCell::new(None) };
    static NOTIFIED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn take_events() -> Vec<Event> {
    NOTIFIED.set(false);
    EVENTS.with_borrow_mut(mem::take)
}

pub(crate) fn set_notifier(notifier: Option<Box<dyn Fn() -> bool>>) {
    NOTIFIED.set(false);
    NOTIFIER.with_borrow_mut(|current| *current = notifier);
}

fn notify() {
    if !NOTIFIED.get() {
        NOTIFIED.set(NOTIFIER.with_borrow(|notifier| notifier.as_ref().is_some_and(|wake| wake())));
    }
}

/// Sends a payload-free message from a worker to the Reactor UI thread.
#[derive(Clone, Copy)]
pub(crate) struct Wake(usize);

impl Wake {
    pub(crate) fn new(hwnd: HWND) -> Self {
        Self(hwnd.0.addr())
    }

    fn hwnd(self) -> HWND {
        HWND(std::ptr::without_provenance_mut(self.0))
    }

    pub(crate) fn post(self) {
        // SAFETY: The message carries no pointers. Posts to a stopped host can be discarded.
        let _ = unsafe { PostMessageW(Some(self.hwnd()), WM_NULL, WPARAM(0), LPARAM(0)) };
    }

    pub(crate) fn schedule(self, deadline: Instant) -> io::Result<()> {
        let delay = deadline.saturating_duration_since(Instant::now());
        let millis = delay
            .as_nanos()
            .div_ceil(1_000_000)
            .clamp(1, i32::MAX as u128) as u32;
        // SAFETY: The caller runs on the host window's UI thread. SetTimer replaces its old timer.
        if unsafe { SetTimer(Some(self.hwnd()), DEADLINE_TIMER, millis, None) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let event = match msg {
        WM_COPYDATA => {
            // SAFETY: USER32 marshals WM_COPYDATA synchronously. Copy the data before returning.
            let Some(packet) = (unsafe { (lp.0 as *const COPYDATASTRUCT).as_ref() }) else {
                return LRESULT(0);
            };
            if packet.dwData != COPYDATA_ID
                || !(2..=MAX_PAYLOAD).contains(&packet.cbData)
                || packet.lpData.is_null()
            {
                return LRESULT(0);
            }
            // SAFETY: The system-provided buffer is valid for cbData bytes during this callback.
            let bytes = unsafe {
                slice::from_raw_parts(packet.lpData.cast::<u8>(), packet.cbData as usize)
            };
            let Ok(args) = serde_json::from_slice(bytes) else {
                return LRESULT(0);
            };
            EVENTS.with_borrow_mut(|events| events.push(Event::Activate(args)));
            Wake::new(hwnd).post();
            return LRESULT(1);
        }
        WM_NULL => {
            notify();
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == DEADLINE_TIMER => {
            // SAFETY: This callback owns the window timer and the app will schedule the next one.
            let _ = unsafe { KillTimer(Some(hwnd), DEADLINE_TIMER) };
            notify();
            return LRESULT(0);
        }
        WM_CLOSE => Event::Quit,
        WM_ENDSESSION if wp.0 != 0 => Event::Quit,
        WM_SETTINGCHANGE => Event::ThemeChanged,
        // SAFETY: Pass unhandled messages to the default procedure unchanged.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    EVENTS.with_borrow_mut(|events| events.push(event));
    notify();
    LRESULT(0)
}

struct MutexHandle(HANDLE);

impl Drop for MutexHandle {
    fn drop(&mut self) {
        // SAFETY: This is the handle returned to this process by CreateMutexW.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(crate) struct Host {
    hwnd: HWND,
    _instance: MutexHandle,
}

impl Host {
    /// A second invocation delivers its argument vector to the primary and returns None.
    pub(crate) fn acquire_or_forward(args: &[String]) -> io::Result<Option<Self>> {
        Self::acquire_or_forward_named(args, HOST_CLASS, MUTEX_NAME)
    }

    fn acquire_or_forward_named(
        args: &[String],
        class_name: &str,
        mutex_name: &str,
    ) -> io::Result<Option<Self>> {
        let class_name = HSTRING::from(class_name);
        let mutex_name = HSTRING::from(mutex_name);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // SAFETY: The name lives throughout the call and default security attributes are used.
            let mutex = MutexHandle(unsafe { CreateMutexW(None, false, &mutex_name) }?);
            // SAFETY: Read the same thread's last error immediately after CreateMutexW.
            if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
                return Self::new(mutex, &class_name).map(Some);
            }
            drop(mutex);
            // SAFETY: Search this window station using the live, terminated class name.
            if let Ok(hwnd) = unsafe { FindWindowW(&class_name, None) } {
                forward(hwnd, args)?;
                return Ok(None);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "waiting for the SoundBridge window",
                ));
            }
            thread::sleep(Duration::from_millis(40));
        }
    }

    fn new(instance: MutexHandle, class_name: &HSTRING) -> io::Result<Self> {
        // SAFETY: RegisterClassW copies the class name. The procedure lives throughout
        // the process and this thread owns the window.
        unsafe {
            let module = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                hInstance: module.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                lpfnWndProc: Some(window_proc),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(Error::from_thread().into());
            }
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_name,
                w!("SoundBridge"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module.into()),
                None,
            )?;
            Ok(Self {
                hwnd,
                _instance: instance,
            })
        }
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: Owner thread drops the window before releasing the instance handle.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

fn forward(hwnd: HWND, args: &[String]) -> io::Result<()> {
    let payload = serde_json::to_vec(args)?;
    let cb_data = u32::try_from(payload.len())
        .ok()
        .filter(|n| *n <= MAX_PAYLOAD)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "command line too long"))?;
    let packet = COPYDATASTRUCT {
        dwData: COPYDATA_ID,
        cbData: cb_data,
        lpData: payload.as_ptr().cast_mut().cast(),
    };
    let mut accepted = 0;
    // SAFETY: SendMessageTimeoutW is synchronous for WM_COPYDATA. The payload and header
    // remain live for the call; USER32 copies the data across process boundaries.
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        if SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&raw const packet as isize),
            SMTO_ABORTIFHUNG,
            10_000,
            Some(&mut accepted),
        )
        .0 == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    if accepted == 0 {
        return Err(io::Error::other("running instance rejected activation"));
    }
    Ok(())
}
