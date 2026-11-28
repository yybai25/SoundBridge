use std::mem;
use windows::Win32::Foundation::{FreeLibrary, HMODULE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NOTIFYICON_VERSION_4, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, HICON, IMAGE_ICON, LR_DEFAULTCOLOR,
    LoadImageW, MF_SEPARATOR, MF_STRING, PostMessageW, RegisterWindowMessageW, SM_CXSMICON,
    SetForegroundWindow, SetMenuDefaultItem, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, WM_APP, WM_CONTEXTMENU, WM_DPICHANGED, WM_NULL, WM_SETTINGCHANGE, WM_USER,
};
use windows::core::{HSTRING, PCSTR, PCWSTR, w};
use windows_registry::CURRENT_USER;

pub(crate) const TRAY_CALLBACK: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;
const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

fn light_theme(name: &str) -> Option<bool> {
    CURRENT_USER
        .open(PERSONALIZE_KEY)
        .ok()?
        .get_u32(name)
        .ok()
        .map(|v| v != 0)
}

pub(crate) fn system_dark() -> bool {
    !light_theme("AppsUseLightTheme").unwrap_or(true)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TrayEvent {
    Invoked,
    Menu(i32, i32),
    ThemeChanged,
}

pub(super) fn callback_event(position: usize, code: u32) -> Option<TrayEvent> {
    match code & 0xffff {
        WM_USER => Some(TrayEvent::Invoked),
        key if key == WM_USER + 1 => Some(TrayEvent::Invoked),
        WM_CONTEXTMENU => Some(TrayEvent::Menu(
            i32::from(position as i16),
            i32::from((position >> 16) as i16),
        )),
        _ => None,
    }
}

pub(super) fn tooltip(text: &str) -> [u16; 128] {
    let mut buf = [0; 128];
    let mut len = 0;
    for ch in text.chars().take_while(|ch| *ch != '\0') {
        let end = len + ch.len_utf16();
        if end >= buf.len() {
            break;
        }
        ch.encode_utf16(&mut buf[len..end]);
        len = end;
    }
    buf
}

// Optional uxtheme exports used for native dark menus on Windows 10 1903 and later.
struct MenuTheme {
    module: HMODULE,
    flush: unsafe extern "system" fn(),
}

impl MenuTheme {
    fn load() -> Option<Self> {
        // SAFETY: load only the system DLL, then call the known 1903+ ordinal signatures.
        // The app requires a newer OS for AudioPlaybackConnection. Both exports are optional.
        unsafe {
            let module =
                LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let set_mode = GetProcAddress(module, PCSTR(135usize as *const u8));
            let flush = GetProcAddress(module, PCSTR(136usize as *const u8));
            if let (Some(set_mode), Some(flush)) = (set_mode, flush) {
                let set_mode: unsafe extern "system" fn(i32) -> i32 = mem::transmute(set_mode);
                set_mode(1); // PreferredAppMode::AllowDark
                let flush: unsafe extern "system" fn() = mem::transmute(flush);
                let theme = Self { module, flush };
                theme.refresh();
                Some(theme)
            } else {
                let _ = FreeLibrary(module);
                None
            }
        }
    }

    fn refresh(&self) {
        // SAFETY: the DLL that provided this export stays loaded for the life of this guard.
        unsafe { (self.flush)() };
    }
}

impl Drop for MenuTheme {
    fn drop(&mut self) {
        // SAFETY: this instance owns the reference acquired by LoadLibraryExW.
        unsafe {
            let _ = FreeLibrary(self.module);
        }
    }
}

pub(crate) struct Tray {
    hwnd: HWND,
    taskbar_created: u32,
    tooltip: [u16; 128],
    active: bool,
    added: bool,
    menu_theme: Option<MenuTheme>,
}

impl Tray {
    pub(crate) fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            // SAFETY: the message name is a static, NUL-terminated string.
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            tooltip: tooltip("SoundBridge"),
            active: false,
            added: false,
            menu_theme: MenuTheme::load(),
        }
    }

    pub(crate) fn update(&mut self, text: &str, active: bool) {
        let new_tooltip = tooltip(text);
        if self.added && self.tooltip == new_tooltip && self.active == active {
            return;
        }
        self.tooltip = new_tooltip;
        self.active = active;
        self.refresh();
    }

    pub(crate) fn on_message(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<TrayEvent> {
        if msg == TRAY_CALLBACK {
            return callback_event(wp.0, lp.0 as u32);
        }
        if msg != 0 && msg == self.taskbar_created {
            self.added = false;
            self.refresh();
        } else if msg == WM_SETTINGCHANGE {
            if let Some(theme) = &self.menu_theme {
                theme.refresh();
            }
            self.refresh();
            return Some(TrayEvent::ThemeChanged);
        } else if msg == WM_DPICHANGED {
            self.refresh();
        }
        None
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            ..Default::default()
        }
    }

    fn refresh(&mut self) {
        let light = light_theme("SystemUsesLightTheme").unwrap_or(false);
        let resource = match (light, self.active) {
            (true, false) => 2,
            (true, true) => 3,
            (false, false) => 4,
            (false, true) => 5,
        };
        // SAFETY: the icon resource id belongs to this executable. The shell copies
        // the icon during NIM_ADD/NIM_MODIFY, so the source handle can be freed after.
        unsafe {
            let dpi = GetDpiForWindow(self.hwnd);
            let size = GetSystemMetricsForDpi(SM_CXSMICON, if dpi == 0 { 96 } else { dpi });
            let Ok(module) = GetModuleHandleW(None) else {
                return;
            };
            let Ok(icon) = LoadImageW(
                Some(module.into()),
                PCWSTR(resource as *const u16),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            ) else {
                return;
            };
            let mut data = self.data();
            data.hIcon = HICON(icon.0);
            data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
            data.uCallbackMessage = TRAY_CALLBACK;
            data.szTip = self.tooltip;
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            if !self.added || !Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() {
                self.added = Shell_NotifyIconW(NIM_ADD, &data).as_bool();
                if self.added {
                    let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
                }
            }
            let _ = DestroyIcon(HICON(icon.0));
        }
    }

    pub(crate) fn icon_rect(&self) -> Option<RECT> {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            ..Default::default()
        };
        // SAFETY: id is fully initialized and belongs to this window's icon.
        unsafe { Shell_NotifyIconGetRect(&id).ok() }
    }

    /// Returns Open (1), Bluetooth settings (2), Settings (3), Exit (4) or cancellation (0).
    pub(crate) fn show_menu(&self, x: i32, y: i32, labels: [&str; 4]) -> u32 {
        // SAFETY: the window outlives this call. The menu is solely owned here and each
        // UTF-16 label is copied by AppendMenuW. No window state is borrowed by the wndproc.
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return 0;
            };
            for (index, label) in labels.into_iter().enumerate() {
                if index == 3 {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                }
                let _ = AppendMenuW(menu, MF_STRING, index + 1, &HSTRING::from(label));
            }
            let _ = SetMenuDefaultItem(menu, 1, 0);
            let _ = SetForegroundWindow(self.hwnd);
            let choice = TrackPopupMenuEx(
                menu,
                (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY).0,
                x,
                y,
                self.hwnd,
                None,
            );
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            choice.0 as u32
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: NIM_DELETE identifies this icon by its owning HWND and id.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
        }
    }
}
