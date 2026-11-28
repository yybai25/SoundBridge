//! Machine-wide AVRCP absolute volume preference and the elevated helper entry point.

use std::os::windows::io::{FromRawHandle, OwnedHandle};
use windows::Win32::Foundation::{ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, WAIT_OBJECT_0};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, w};
use windows_registry::LOCAL_MACHINE;

const KEY: &str = r"SYSTEM\CurrentControlSet\Control\Bluetooth\Audio\AVRCP\CT";
const VALUE: &str = "DisableAbsoluteVolume";

pub fn absolute_volume_disabled() -> bool {
    LOCAL_MACHINE
        .open(KEY)
        .and_then(|key| key.get_u32(VALUE))
        .is_ok_and(|value| value != 0)
}

pub fn apply_absolute_volume(mode: &str) -> i32 {
    let result = LOCAL_MACHINE.create(KEY).and_then(|key| {
        if mode.eq_ignore_ascii_case("disable") {
            key.set_u32(VALUE, 1)
        } else {
            match key.remove_value(VALUE) {
                Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(()),
                result => result,
            }
        }
    });
    i32::from(result.is_err())
}

/// Runs on a worker. A declined UAC prompt leaves the settings message unchanged.
pub fn set_absolute_volume_disabled(disabled: bool) -> Option<bool> {
    // SAFETY: this worker has no other apartment and shells out synchronously.
    if unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_err() {
        return Some(false);
    }
    let result = launch_elevated(disabled);
    // SAFETY: balances the successful initialization on this same worker.
    unsafe { CoUninitialize() };
    result
}

fn launch_elevated(disabled: bool) -> Option<bool> {
    let path = match std::env::current_exe() {
        Ok(path) => HSTRING::from(path.as_os_str()),
        Err(_) => return Some(false),
    };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(path.as_ptr()),
        lpParameters: if disabled {
            w!("--absolute-volume disable")
        } else {
            w!("--absolute-volume enable")
        },
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: info's size and pointers remain valid throughout ShellExecuteExW.
    if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
        return (e.code() != ERROR_CANCELLED.to_hresult()).then_some(false);
    }
    if info.hProcess.is_invalid() {
        return Some(false);
    }
    // SAFETY: SEE_MASK_NOCLOSEPROCESS transfers ownership of this child process handle to us.
    let _handle = unsafe { OwnedHandle::from_raw_handle(info.hProcess.0) };
    let mut code = 1;
    // SAFETY: the process handle stays open until this scope ends, and code is writable.
    Some(unsafe {
        WaitForSingleObject(info.hProcess, INFINITE) == WAIT_OBJECT_0
            && GetExitCodeProcess(info.hProcess, &mut code).is_ok()
            && code == 0
    })
}
