//! The hidden top-level window receives shell broadcasts and redirected activations.
#[cfg(test)]
mod tests;
use std::{
    cell::RefCell,
    io, mem, slice, thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT,
            WAIT_FAILED, WPARAM,
        },
        System::{
            DataExchange::COPYDATASTRUCT,
            LibraryLoader::GetModuleHandleW,
            Threading::{CreateMutexW, GetCurrentThreadId},
        },
        UI::WindowsAndMessaging::{
            AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowW,
            GetWindowThreadProcessId, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
            PM_REMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, QS_ALLINPUT, RegisterClassW,
            SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_CLOSE, WM_COPYDATA, WM_DPICHANGED,
            WM_ENDSESSION, WM_NULL, WM_SETTINGCHANGE, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
        },
    },
    core::{Error, HSTRING, PCWSTR, w},
};

const HOST_CLASS: &str = "SoundBridge.Rust.MainWindow";
const MUTEX_NAME: &str = r"Local\SoundBridge.Main";
const COPYDATA_ID: usize = 0x5342_0001;
// A Windows command line has at most 32,767 UTF-16 units; allow JSON escaping.
const MAX_PAYLOAD: u32 = 256 * 1024;

pub(crate) enum Event {
    Activate(Vec<String>),
    Shell(u32, WPARAM, LPARAM),
    Quit,
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn take_events() -> Vec<Event> {
    EVENTS.with_borrow_mut(mem::take)
}

/// A worker can wake the UI thread without owning its windows or sharing mutable state.
#[derive(Clone, Copy)]
pub(crate) struct Wake(u32);

impl Wake {
    pub(crate) fn current() -> Self {
        // SAFETY: Returns the calling thread's identifier. Its window already has a message queue.
        Self(unsafe { GetCurrentThreadId() })
    }

    pub(crate) fn post(self) {
        // SAFETY: No pointers or resources are transferred. A stopped thread needs no wakeup.
        let _ = unsafe { PostThreadMessageW(self.0, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

/// Sleep until the next retry/save deadline, worker completion, or native input.
pub(crate) fn wait_until(deadline: Instant) -> io::Result<Option<MSG>> {
    let delay = deadline.saturating_duration_since(Instant::now());
    let millis = delay
        .as_nanos()
        .div_ceil(1_000_000)
        .min(u128::from(u32::MAX - 1)) as u32;
    let mut message = MSG::default();
    // SAFETY: USER32 inspects this thread's queue. PeekMessage dispatches synchronous sends
    // and may consequently leave no posted MSG, even when the wait reported activity.
    unsafe {
        if MsgWaitForMultipleObjectsEx(None, millis, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            == WAIT_FAILED
        {
            return Err(io::Error::last_os_error());
        }
        Ok(PeekMessageW(&mut message, None, 0, 0, PM_REMOVE)
            .as_bool()
            .then_some(message))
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
            // SAFETY: Wake GetMessage even when it dispatched the synchronous send internally.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
            return LRESULT(1);
        }
        WM_CLOSE => Event::Quit,
        WM_ENDSESSION if wp.0 != 0 => Event::Quit,
        // No pointer from a broadcast may outlive this callback.
        WM_DPICHANGED | WM_SETTINGCHANGE => Event::Shell(msg, wp, LPARAM(0)),
        crate::shell::TRAY_CALLBACK => Event::Shell(msg, wp, lp),
        0xc000..=0xffff => Event::Shell(msg, wp, LPARAM(0)),
        // SAFETY: Pass unhandled messages to the default procedure unchanged.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    EVENTS.with_borrow_mut(|events| events.push(event));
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
