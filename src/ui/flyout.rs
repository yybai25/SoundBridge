use std::cell::Cell;

use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{
        Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute},
        Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
    },
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        Threading::GetCurrentThreadId,
    },
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        Input::KeyboardAndMouse::{GetFocus, VK_ESCAPE},
        Shell::{
            DefSubclassProc, ITaskbarList, RemoveWindowSubclass, SetWindowSubclass, TaskbarList,
        },
        WindowsAndMessaging as wm,
    },
};
use windows_reactor::{
    ComponentContext, LocalSender, SystemBackdrop, WindowPlacement, WindowVisuals,
};

use super::{Action, Model, WindowInput, panel::Panel, window_theme};

const WIDTH: f64 = 410.0;
const MARGIN: f64 = 12.0;
const SUBCLASS_ID: usize = 1;
const DISMISS_MESSAGE: u32 = wm::WM_APP + 1;
const KEY_RELEASED: u32 = 1 << 31;

thread_local! {
    static ESCAPE_WINDOW: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

struct PanelSubclass {
    sender: LocalSender<Action>,
    _escape: Option<EscapeHook>,
}

struct EscapeHook {
    hwnd: HWND,
    handle: wm::HHOOK,
}

impl EscapeHook {
    fn install(hwnd: HWND) -> windows::core::Result<Self> {
        // SAFETY: Reactor runs this on the panel's UI thread. Only this thread's keyboard
        // messages can enter the hook and the callback lives for the entire executable.
        let handle = unsafe {
            wm::SetWindowsHookExW(
                wm::WH_KEYBOARD,
                Some(escape_hook),
                None,
                GetCurrentThreadId(),
            )?
        };
        ESCAPE_WINDOW.set(hwnd);
        Ok(Self { hwnd, handle })
    }
}

impl Drop for EscapeHook {
    fn drop(&mut self) {
        if ESCAPE_WINDOW.get() == self.hwnd {
            ESCAPE_WINDOW.set(HWND::default());
        }
        // SAFETY: The guard owns the hook and is dropped on the installing thread.
        let _ = unsafe { wm::UnhookWindowsHookEx(self.handle) };
    }
}

pub(super) fn visuals(input: &WindowInput) -> WindowVisuals {
    let height = height(&input.model);
    let visuals = WindowVisuals::new()
        .backdrop(SystemBackdrop::Acrylic)
        .theme(window_theme(&input.model.theme))
        .always_on_top(true)
        .minimizable(false)
        .maximizable(false);
    if let Some(placement) = placement(input.anchor, height) {
        visuals.initial_placement(placement)
    } else {
        visuals.client_size(WIDTH, height)
    }
}

fn height(model: &Model) -> f64 {
    let bluetooth = if model.bluetooth_off { 106.0 } else { 0.0 };
    let devices = if model.devices.is_empty() {
        136.0
    } else {
        30.0 + 100.0 * model.devices.len() as f64
    };
    let volume = if model.devices.iter().any(|device| device.connected) {
        90.0
    } else {
        0.0
    };
    (126.0 + bluetooth + devices + volume).min(560.0)
}

fn placement(anchor: Option<RECT>, height: f64) -> Option<WindowPlacement> {
    let center = |rect: RECT| POINT {
        x: rect.left + (rect.right - rect.left) / 2,
        y: rect.top + (rect.bottom - rect.top) / 2,
    };
    let mut point = anchor.map(center).unwrap_or_default();
    // SAFETY: These Win32 calls receive initialized outputs and return only monitor metadata.
    let (monitor, dpi) = unsafe {
        if anchor.is_none() {
            let _ = wm::GetCursorPos(&mut point);
        }
        let handle = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(handle, &mut monitor).ok().ok()?;
        let (mut dpi, mut dpi_y) = (96, 96);
        let _ = GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        (monitor, dpi.max(96))
    };
    let pixels = |dip: f64| (dip * f64::from(dpi) / 96.0).round() as i32;
    let work = monitor.rcWork;
    let margin = pixels(MARGIN);
    let width = pixels(WIDTH).min((work.right - work.left - 2 * margin).max(1));
    let height = pixels(height).min((work.bottom - work.top - 2 * margin).max(1));
    let (x, y) = if let Some(anchor) = anchor {
        if point.x < work.left {
            (work.left + margin, point.y - height / 2)
        } else if point.x >= work.right {
            (work.right - width - margin, point.y - height / 2)
        } else if point.y < work.top || monitor.rcWork.top > monitor.rcMonitor.top {
            (point.x - width / 2, anchor.bottom.max(work.top) + margin)
        } else {
            (
                point.x - width / 2,
                anchor.top.min(work.bottom) - height - margin,
            )
        }
    } else {
        let y = if work.top > monitor.rcMonitor.top {
            work.top + margin
        } else {
            work.bottom - height - margin
        };
        (work.right - width - margin, y)
    };
    Some(WindowPlacement {
        x: x.clamp(work.left, (work.right - width).max(work.left)),
        y: y.clamp(work.top, (work.bottom - height).max(work.top)),
        width,
        height,
        maximized: false,
    })
}

pub(super) fn configure(context: &ComponentContext<Panel>) {
    let sender = context.sender();
    let _ = context.run_window(move |handle| {
        let hwnd = HWND(handle.as_raw());
        configure_frame(hwnd);
        // WinUI routes focused input through a child HWND. Keep Escape scoped to the
        // panel's window tree even while one of its native controls owns keyboard focus.
        let escape = EscapeHook::install(hwnd)
            .inspect_err(|error| crate::log::write(&format!("Tray panel keyboard access: {error}")))
            .ok();
        let reference = Box::into_raw(Box::new(PanelSubclass {
            sender,
            _escape: escape,
        }));
        // SAFETY: The callback runs on the window's thread, which receives exclusive Box
        // ownership on success. Its WM_NCDESTROY branch releases the Box.
        if !unsafe { SetWindowSubclass(hwnd, Some(panel_proc), SUBCLASS_ID, reference as usize) }
            .as_bool()
        {
            // SAFETY: Installation failed, so the subclass never received ownership.
            drop(unsafe { Box::from_raw(reference) });
            crate::log::write("Could not install the tray panel activation handler");
        }
        // SAFETY: The shell may grant foreground access to its tray callback recipient.
        // Activating this input window lets it process keyboard and subsequent focus-loss events.
        let _ = unsafe { wm::SetForegroundWindow(hwnd) };
        Action::PanelConfigured
    });
}

/// # Safety
/// User32 invokes this hook with keyboard parameters on the installing thread.
unsafe extern "system" fn escape_hook(code: i32, key: WPARAM, flags: LPARAM) -> LRESULT {
    if code == wm::HC_ACTION as i32
        && key.0 == usize::from(VK_ESCAPE.0)
        && flags.0 as u32 & KEY_RELEASED == 0
    {
        let panel = ESCAPE_WINDOW.get();
        // SAFETY: This hook is on the panel's UI thread and checks its own window tree.
        if !panel.is_invalid()
            && unsafe {
                let focused = GetFocus();
                (focused == panel || wm::IsChild(panel, focused).as_bool())
                    && wm::PostMessageW(Some(panel), DISMISS_MESSAGE, WPARAM(0), LPARAM(0)).is_ok()
            }
        {
            return LRESULT(1);
        }
    }
    // SAFETY: Let other hooks see keyboard events we have not handled.
    unsafe { wm::CallNextHookEx(None, code, key, flags) }
}

fn configure_frame(hwnd: HWND) {
    // SAFETY: Reactor supplied a live native HWND owned by this UI thread. The corner
    // preference points to a correctly sized stack value for the duration of the call.
    unsafe {
        let style = wm::WINDOW_STYLE(wm::GetWindowLongPtrW(hwnd, wm::GWL_STYLE) as u32);
        let style = (style
            & !(wm::WS_CAPTION
                | wm::WS_THICKFRAME
                | wm::WS_SYSMENU
                | wm::WS_MINIMIZEBOX
                | wm::WS_MAXIMIZEBOX))
            | wm::WS_POPUP
            | wm::WS_BORDER;
        wm::SetWindowLongPtrW(hwnd, wm::GWL_STYLE, style.0 as isize);
        let style = wm::WINDOW_EX_STYLE(wm::GetWindowLongPtrW(hwnd, wm::GWL_EXSTYLE) as u32);
        let style = (style & !wm::WS_EX_APPWINDOW) | wm::WS_EX_TOOLWINDOW;
        wm::SetWindowLongPtrW(hwnd, wm::GWL_EXSTYLE, style.0 as isize);
        let _ = wm::SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            wm::SWP_FRAMECHANGED
                | wm::SWP_NOMOVE
                | wm::SWP_NOSIZE
                | wm::SWP_NOZORDER
                | wm::SWP_NOACTIVATE,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            size_of_val(&corner) as u32,
        );
        // Reactor activates the window before publishing its HWND. If the shell already
        // created a taskbar button, remove it immediately after setting the tool-window style.
        if let Ok(taskbar) =
            CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
            && taskbar.HrInit().is_ok()
        {
            let _ = taskbar.DeleteTab(hwnd);
        }
    }
}

/// # Safety
/// Comctl32 calls this on the panel's UI thread. `reference` is the Box transferred
/// by `configure` and is valid until the subclass relinquishes it during WM_NCDESTROY.
unsafe extern "system" fn panel_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    reference: usize,
) -> LRESULT {
    let subclass = reference as *mut PanelSubclass;
    match message {
        wm::WM_ACTIVATE if wparam.0 as u16 == wm::WA_INACTIVE as u16 => {
            // SAFETY: The installed subclass retains its sender on the current UI thread.
            let _ = unsafe { &*subclass }.sender.send(Action::DismissPanel);
        }
        DISMISS_MESSAGE => {
            // SAFETY: The installed subclass retains its sender on the current UI thread.
            let _ = unsafe { &*subclass }.sender.send(Action::DismissPanel);
            return LRESULT(0);
        }
        wm::WM_KEYDOWN if wparam.0 == usize::from(VK_ESCAPE.0) => {
            // SAFETY: The installed subclass retains its sender on the current UI thread.
            let _ = unsafe { &*subclass }.sender.send(Action::DismissPanel);
            return LRESULT(0);
        }
        wm::WM_NCDESTROY => {
            // SAFETY: Removing this installed callback relinquishes its only raw Box reference.
            if unsafe { RemoveWindowSubclass(hwnd, Some(panel_proc), id) }.as_bool() {
                // SAFETY: This callback owned the allocation and can no longer be invoked.
                drop(unsafe { Box::from_raw(subclass) });
            }
        }
        _ => {}
    }
    // SAFETY: Continue the documented subclass chain with the message supplied by Win32.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}
