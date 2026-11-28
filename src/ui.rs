//! Native flyout and settings windows. Their controls exchange owned actions with the message loop.
mod controls;
mod graphics;
mod layout;
mod paint;
mod palette;

use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    mem::size_of,
    rc::Rc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            FillRect, GetMonitorInfoW, HDC, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
            RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{
                COMBOBOXINFO, DRAWITEMSTRUCT, GetComboBoxInfo, ICC_BAR_CLASSES,
                ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
                MEASUREITEMSTRUCT, NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR, ODS_COMBOBOXEDIT, ODS_FOCUS,
                ODS_SELECTED, ODT_COMBOBOX, ODT_STATIC, SetScrollInfo, SetWindowTheme, TBM_SETPOS,
                TBM_SETRANGE, TBS_NOTICKS, TRACKBAR_CLASSW,
            },
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{GetFocus, VK_ESCAPE},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging as wm,
        },
    },
    core::{HSTRING, PCWSTR, Result, w},
};

use crate::strings::get;
use layout::{Bounds, Font, Item, Layout, Widget};
use paint::{Look, MeasureDc, scale, unscale};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceRow {
    pub id: String,
    pub name: String,
    pub status: String,
    pub action: String,
    pub connected: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Model {
    pub devices: Vec<DeviceRow>,
    pub bluetooth_off: bool,
    pub volume: u8,
    pub startup: bool,
    pub restore: bool,
    pub notifications: bool,
    pub lock_volume: bool,
    pub theme: String,
    pub dark: bool,
    pub absolute_disabled: bool,
    pub absolute_message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    ToggleDevice(String),
    Pin(String),
    Volume(u8),
    TurnOnBluetooth,
    Settings,
    Exit,
    OpenUri(&'static str),
    Startup(bool),
    Restore(bool),
    Notifications(bool),
    LockVolume(bool),
    Theme(&'static str),
    ToggleAbsolute,
}

const SURFACE_CLASS: PCWSTR = w!("SoundBridge.Rust.Surface");
// MAKEINTRESOURCEW(1), the application icon compiled by winresource.
const APP_ICON: PCWSTR = PCWSTR(std::ptr::without_provenance(1));
const REFLOW: u32 = wm::WM_APP + 41;
const THEME_NAMES: [&str; 3] = ["System", "Light", "Dark"];
const THEME_STRINGS: [&str; 3] = [
    "ThemeSystem.Content",
    "ThemeLight.Content",
    "ThemeDark.Content",
];
const MUTE_LABEL: &str = "MuteButton.[using:Microsoft.UI.Xaml.Automation]AutomationProperties.Name";
const THEME_COMBO_SUBCLASS: usize = 1;
const THEME_LIST_SUBCLASS: usize = 2;
// The SDK defines TBM_GETPOS as WM_USER with no offset.
const TBM_GETPOS: u32 = wm::WM_USER;

pub(crate) struct Ui {
    flyout: Box<Surface>,
    settings: Box<Surface>,
    model: Rc<RefCell<Model>>,
    actions: Rc<RefCell<Vec<Action>>>,
}

impl Ui {
    pub fn new() -> Result<Self> {
        // SAFETY: the class procedure lives for the process lifetime. Windows copies
        // WNDCLASSW and the icon/cursor handles are shared system-managed resources.
        let instance = unsafe {
            InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_BAR_CLASSES | ICC_STANDARD_CLASSES,
            })
            .ok()?;
            let instance: HINSTANCE = GetModuleHandleW(None)?.into();
            let class = wm::WNDCLASSW {
                hInstance: instance,
                lpszClassName: SURFACE_CLASS,
                lpfnWndProc: Some(window_proc),
                hCursor: wm::LoadCursorW(None, wm::IDC_ARROW)?,
                hIcon: wm::LoadIconW(Some(instance), APP_ICON).unwrap_or_default(),
                ..Default::default()
            };
            if wm::RegisterClassW(&class) == 0 {
                let mut existing = wm::WNDCLASSW::default();
                wm::GetClassInfoW(Some(instance), SURFACE_CLASS, &mut existing)?;
            }
            instance
        };
        let actions = Rc::new(RefCell::new(Vec::new()));
        let model = Rc::new(RefCell::new(Model::default()));
        let flyout = Surface::create(instance, Kind::Flyout, model.clone(), actions.clone())?;
        let settings = Surface::create(instance, Kind::Settings, model.clone(), actions.clone())?;
        Ok(Self {
            flyout,
            settings,
            model,
            actions,
        })
    }

    pub fn update(&mut self, model: Model) {
        let mut previous = self.model.replace(model);
        let current = self.model.borrow();
        if previous == *current {
            return;
        }
        if previous.absolute_message != current.absolute_message {
            self.settings.message_hidden.set(false);
        }
        let volume = current.volume;
        previous.volume = volume;
        let only_volume_changed = previous == *current;
        drop(current);
        if only_volume_changed {
            if self.flyout.visible() {
                self.flyout.update_volume(volume);
            }
            return;
        }
        if self.flyout.visible() {
            self.flyout.place();
            self.flyout.render();
        }
        if self.settings.visible() {
            self.settings.render();
        }
    }

    pub fn show_flyout(&self, anchor: Option<RECT>) {
        self.flyout.monitor.set(Some(monitor_at(anchor)));
        self.flyout.place();
        self.flyout.render();
        let hwnd = self.flyout.hwnd.get();
        // SAFETY: this top-level window is owned by the UI thread.
        unsafe {
            let _ = wm::ShowWindow(hwnd, wm::SW_SHOW);
            // Paint our surface and its controls together on the first visible frame.
            let _ = RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW,
            );
            let _ = wm::SetForegroundWindow(hwnd);
        }
    }

    pub fn toggle_flyout(&self, anchor: Option<RECT>) {
        if self.flyout.visible()
            || self
                .flyout
                .dismissed
                .get()
                .is_some_and(|at| at.elapsed() < Duration::from_millis(300))
        {
            self.dismiss();
        } else {
            self.show_flyout(anchor);
        }
    }

    pub fn dismiss(&self) {
        self.flyout.hide();
    }

    pub fn show_settings(&self) {
        self.dismiss();
        let s = &self.settings;
        let hwnd = s.hwnd.get();
        if !s.visible() {
            s.scroll.set(0);
            s.message_hidden.set(true);
            let m = monitor_at(None);
            let w = scale(760, m.dpi).min(m.work.right - m.work.left);
            let h = scale(740, m.dpi).min(m.work.bottom - m.work.top);
            // SAFETY: bounds are on the selected monitor, and this thread owns hwnd.
            unsafe {
                let _ = wm::SetWindowPos(
                    hwnd,
                    None,
                    (m.work.left + m.work.right - w) / 2,
                    (m.work.top + m.work.bottom - h) / 2,
                    w,
                    h,
                    wm::SWP_NOACTIVATE | wm::SWP_NOZORDER,
                );
            }
        }
        s.render();
        // SAFETY: restoring a minimized instance also reuses the same visible settings window.
        unsafe {
            let mode = if wm::IsIconic(hwnd).as_bool() {
                wm::SW_RESTORE
            } else {
                wm::SW_SHOW
            };
            let _ = wm::ShowWindow(hwnd, mode);
            let _ = wm::SetForegroundWindow(hwnd);
        }
    }

    pub fn take_actions(&self) -> Vec<Action> {
        self.actions.take()
    }

    pub fn pre_translate(&self, msg: &wm::MSG) -> bool {
        if !(wm::WM_KEYFIRST..=wm::WM_KEYLAST).contains(&msg.message) {
            return false;
        }
        // SAFETY: each dialog and target HWND is owned by this message loop.
        unsafe {
            for s in [&self.flyout, &self.settings] {
                let hwnd = s.hwnd.get();
                if msg.hwnd != hwnd && !wm::IsChild(hwnd, msg.hwnd).as_bool() {
                    continue;
                }
                if s.kind == Kind::Flyout
                    && msg.message == wm::WM_KEYDOWN
                    && msg.wParam.0 == usize::from(VK_ESCAPE.0)
                {
                    s.hide();
                    return true;
                }
                if wm::IsDialogMessageW(hwnd, msg).as_bool() {
                    s.reveal(GetFocus());
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Flyout,
    Settings,
}

#[derive(Clone, Copy)]
struct Monitor {
    work: RECT,
    top: bool,
    dpi: u32,
}

fn monitor_at(anchor: Option<RECT>) -> Monitor {
    // SAFETY: all monitor/cursor output structures and DPI values are initialized.
    unsafe {
        let rect = anchor.unwrap_or_else(|| {
            let mut p = POINT::default();
            let _ = wm::GetCursorPos(&mut p);
            RECT {
                left: p.x,
                top: p.y,
                right: p.x + 1,
                bottom: p.y + 1,
            }
        });
        let hmonitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(hmonitor, &mut info);
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        Monitor {
            work: info.rcWork,
            top: info.rcWork.top > info.rcMonitor.top,
            dpi: dx.max(96),
        }
    }
}

struct Child {
    hwnd: HWND,
    item: Item,
}

struct Surface {
    hwnd: Cell<HWND>,
    instance: HINSTANCE,
    kind: Kind,
    model: Rc<RefCell<Model>>,
    actions: Rc<RefCell<Vec<Action>>>,
    children: RefCell<Vec<Child>>,
    cards: RefCell<Vec<Bounds>>,
    look: RefCell<Rc<Look>>,
    tooltip: RefCell<Option<controls::Tooltip>>,
    monitor: Cell<Option<Monitor>>,
    scroll: Cell<i32>,
    viewport: Cell<i32>,
    height: Cell<i32>,
    volume_before_mute: Cell<u8>,
    message_hidden: Cell<bool>,
    dismissed: Cell<Option<Instant>>,
    pending_reflow: Cell<bool>,
    appearance_dirty: Cell<bool>,
}

impl Surface {
    fn create(
        instance: HINSTANCE,
        kind: Kind,
        model: Rc<RefCell<Model>>,
        actions: Rc<RefCell<Vec<Action>>>,
    ) -> Result<Box<Self>> {
        let s = Box::new(Self {
            hwnd: Cell::default(),
            instance,
            kind,
            model,
            actions,
            children: RefCell::default(),
            cards: RefCell::default(),
            look: RefCell::new(Rc::new(Look::new(false, 96))),
            tooltip: RefCell::default(),
            monitor: Cell::default(),
            scroll: Cell::default(),
            viewport: Cell::default(),
            height: Cell::default(),
            volume_before_mute: Cell::new(100),
            message_hidden: Cell::default(),
            dismissed: Cell::default(),
            pending_reflow: Cell::default(),
            appearance_dirty: Cell::default(),
        });
        let (ex, style, title) = match kind {
            Kind::Flyout => (
                wm::WS_EX_TOOLWINDOW | wm::WS_EX_TOPMOST,
                wm::WS_POPUP,
                "SoundBridge",
            ),
            Kind::Settings => (
                wm::WS_EX_APPWINDOW | wm::WS_EX_COMPOSITED,
                wm::WS_OVERLAPPEDWINDOW,
                get("SettingsWindowTitle.Text"),
            ),
        };
        // SAFETY: s has a stable heap address until Drop destroys the window, including
        // during synchronous WM_NCCREATE. The window procedure never obtains &mut Surface.
        let hwnd = unsafe {
            wm::CreateWindowExW(
                ex | wm::WS_EX_CONTROLPARENT,
                SURFACE_CLASS,
                &HSTRING::from(title),
                style | wm::WS_CLIPCHILDREN | wm::WS_VSCROLL,
                wm::CW_USEDEFAULT,
                wm::CW_USEDEFAULT,
                400,
                400,
                None,
                None,
                Some(instance),
                Some(std::ptr::from_ref(s.as_ref()).cast()),
            )
        }?;
        s.hwnd.set(hwnd);
        s.tooltip.replace(controls::Tooltip::new(hwnd));
        s.look.borrow().style_window(hwnd, kind == Kind::Flyout);
        Ok(s)
    }

    fn visible(&self) -> bool {
        // SAFETY: hwnd lives as long as this Surface.
        unsafe { wm::IsWindowVisible(self.hwnd.get()).as_bool() }
    }

    fn hide(&self) {
        if self.visible() {
            self.dismissed.set(Some(Instant::now()));
            // SAFETY: hiding leaves ownership and attached controls intact.
            unsafe {
                let _ = wm::ShowWindow(self.hwnd.get(), wm::SW_HIDE);
            }
        }
    }

    fn layout(&self, width: i32, look: &Look) -> Layout {
        let dc = MeasureDc::new(self.hwnd.get());
        let measure = |s: &str, font: Font, w: i32| look.measure(dc.1, s, font, w);
        let m = self.model.borrow();
        if self.kind == Kind::Flyout {
            layout::flyout(&m, width, &measure)
        } else {
            layout::settings(&m, width, &measure, self.message_hidden.get())
        }
    }

    fn place(&self) {
        let Some(m) = self.monitor.get() else { return };
        let width = scale(410, m.dpi).min(m.work.right - m.work.left);
        let margin = scale(12, m.dpi);
        let look = self.look.borrow().clone();
        let natural = if look.dpi == m.dpi {
            self.layout(unscale(width, m.dpi), &look).height
        } else {
            self.layout(unscale(width, m.dpi), &Look::new(look.dark, m.dpi))
                .height
        };
        let height =
            scale(natural.min(640), m.dpi).min((m.work.bottom - m.work.top - margin * 2).max(1));
        let x = (m.work.right - width - margin).max(m.work.left);
        let y = if m.top {
            m.work.top + margin
        } else {
            m.work.bottom - height - margin
        };
        // SAFETY: uses shell monitor coordinates; this topmost tool window stays on its UI thread.
        unsafe {
            let _ = wm::SetWindowPos(
                self.hwnd.get(),
                Some(wm::HWND_TOPMOST),
                x,
                y,
                width,
                height,
                wm::SWP_NOACTIVATE,
            );
        }
    }

    fn render(&self) {
        let hwnd = self.hwnd.get();
        let mut client = RECT::default();
        // SAFETY: Win32 reads this live window and writes the caller-provided client rect.
        let dpi = unsafe {
            if wm::GetClientRect(hwnd, &mut client).is_err() || client.right <= 0 {
                return;
            }
            GetDpiForWindow(hwnd).max(96)
        };
        let previous = self.look.borrow().clone();
        let dark = self.model.borrow().dark;
        let restyle =
            self.appearance_dirty.replace(false) || previous.dark != dark || previous.dpi != dpi;
        let look = if restyle {
            let new = Rc::new(Look::new(dark, dpi));
            new.style_window(hwnd, self.kind == Kind::Flyout);
            if let Some(tooltip) = self.tooltip.borrow().as_ref() {
                tooltip.style(dark && !new.palette.high_contrast);
            }
            self.look.replace(new.clone());
            new
        } else {
            previous.clone()
        };
        let mut layout = self.layout(unscale(client.right, dpi), &look);
        self.sync_scrollbar(layout.height, unscale(client.bottom, dpi));
        let mut resized = RECT::default();
        // SAFETY: The scrollbar can change the client width synchronously.
        if unsafe { wm::GetClientRect(hwnd, &mut resized) }.is_ok()
            && resized.right > 0
            && resized != client
        {
            // Lay out once at the final width before showing the first frame.
            layout = self.layout(unscale(resized.right, dpi), &look);
            self.sync_scrollbar(layout.height, unscale(resized.bottom, dpi));
        }
        let Layout { items, cards, .. } = layout;
        let mut old = self.children.take().into_iter();
        let mut children = Vec::with_capacity(items.len());
        for (index, item) in items.into_iter().enumerate() {
            let prior = old.next();
            let (handle, old_item) = match prior {
                Some(c) if c.item.widget.can_reuse(&item.widget) => (c.hwnd, Some(c.item)),
                stale => {
                    if let Some(c) = stale {
                        self.destroy_child(c.hwnd);
                    }
                    match self.create_child(index, &item) {
                        Ok(handle) => {
                            if let Some(label) = controls::tooltip_label(&item)
                                && let Some(tooltip) = self.tooltip.borrow().as_ref()
                            {
                                tooltip.add(handle, label);
                            }
                            (handle, None)
                        }
                        Err(error) => {
                            crate::log::write(&format!("Create window control: {error}"));
                            continue;
                        }
                    }
                }
            };
            self.sync_child(handle, &item, old_item.as_ref(), &look, restyle);
            children.push(Child { hwnd: handle, item });
        }
        for c in old {
            self.destroy_child(c.hwnd);
        }
        self.cards.replace(cards);
        self.children.replace(children);
        self.position_children(wm::SWP_SHOWWINDOW);
        // SAFETY: All live controls and the background now have their final geometry.
        unsafe {
            let _ = RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    fn position_children(&self, flags: wm::SET_WINDOW_POS_FLAGS) {
        let dpi = self.look.borrow().dpi;
        let offset = scale(self.scroll.get(), dpi);
        // Window positioning can synchronously call back into the parent, which reads children.
        let positions: Vec<_> = self
            .children
            .borrow()
            .iter()
            .map(|child| {
                let b = child.item.bounds;
                let height = if matches!(child.item.widget, Widget::Theme(_)) {
                    b.h + 96
                } else {
                    b.h
                };
                (
                    child.hwnd,
                    scale(b.x, dpi),
                    scale(b.y, dpi) - offset,
                    scale(b.w, dpi),
                    scale(height, dpi),
                )
            })
            .collect();
        if positions.is_empty() {
            return;
        }
        let flags =
            flags | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE | wm::SWP_NOREDRAW | wm::SWP_NOCOPYBITS;
        // SAFETY: Every HWND is an owned child of this window on the current thread.
        // No pixels are copied from the previous frame while moving the controls.
        unsafe {
            let batch = wm::BeginDeferWindowPos(positions.len() as i32).and_then(|batch| {
                positions
                    .iter()
                    .try_fold(batch, |batch, &(child, x, y, width, height)| {
                        wm::DeferWindowPos(batch, child, None, x, y, width, height, flags)
                    })
            });
            if batch
                .and_then(|batch| wm::EndDeferWindowPos(batch))
                .is_err()
            {
                // DeferWindowPos discards a failed batch. Apply the moves individually.
                for (child, x, y, width, height) in positions {
                    let _ = wm::SetWindowPos(child, None, x, y, width, height, flags);
                }
            }
        }
    }

    fn sync_scrollbar(&self, height: i32, viewport: i32) {
        self.viewport.set(viewport);
        self.height.set(height);
        let scroll = self.scroll.get().clamp(0, (height - viewport).max(0));
        self.scroll.set(scroll);
        let info = wm::SCROLLINFO {
            cbSize: size_of::<wm::SCROLLINFO>() as u32,
            fMask: wm::SIF_RANGE | wm::SIF_PAGE | wm::SIF_POS,
            nMax: height - 1,
            nPage: viewport as u32,
            nPos: scroll,
            ..Default::default()
        };
        // SAFETY: SetScrollInfo copies this record for the window owned by this UI thread.
        unsafe {
            SetScrollInfo(self.hwnd.get(), wm::SB_VERT, &info, true);
        }
    }

    fn update_volume(&self, level: u8) {
        // Snapshot these handles before any synchronous messages can call the parent.
        let controls: Vec<_> = self
            .children
            .borrow_mut()
            .iter_mut()
            .filter_map(|c| {
                let (text, repaint_mute) = match &mut c.item.widget {
                    Widget::Slider(old) => {
                        *old = level;
                        (None, false)
                    }
                    Widget::Mute => {
                        c.item.text = layout::volume_glyph(level).to_owned();
                        (None, true)
                    }
                    Widget::VolumeLabel => (Some(format!("{level}%")), false),
                    _ => return None,
                };
                if let Some(s) = &text {
                    c.item.text.clone_from(s);
                }
                Some((c.hwnd, text, repaint_mute))
            })
            .collect();
        for (hwnd, text, repaint_mute) in controls {
            match text {
                // SAFETY: these are live text controls owned by the flyout thread.
                Some(s) => unsafe {
                    let _ = wm::SetWindowTextW(hwnd, &HSTRING::from(s));
                },
                None if repaint_mute => {
                    // SAFETY: This is the flyout's live mute button.
                    unsafe {
                        let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE);
                    }
                }
                None => {
                    if send(hwnd, TBM_GETPOS, 0, 0) != isize::from(level) {
                        send(hwnd, TBM_SETPOS, 1, isize::from(level));
                    }
                }
            }
        }
    }

    fn destroy_child(&self, hwnd: HWND) {
        if let Some(tooltip) = self.tooltip.borrow().as_ref() {
            tooltip.remove(hwnd);
        }
        destroy(hwnd);
    }
}

fn destroy(hwnd: HWND) {
    // SAFETY: only called on private UI-thread windows whose owner is retiring them.
    unsafe {
        let _ = wm::DestroyWindow(hwnd);
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.tooltip.take();
        if !self.hwnd.get().is_invalid() {
            destroy(self.hwnd.get());
        }
    }
}

impl Surface {
    fn create_child(&self, index: usize, item: &Item) -> Result<HWND> {
        const SS_ICON: u32 = 3;
        const SS_OWNERDRAW: u32 = 0x0d;
        let tab = wm::WS_TABSTOP.0;
        let (class, style) = match item.widget {
            Widget::Logo => (w!("Static"), SS_ICON),
            Widget::Text(_) | Widget::Icon(_) | Widget::VolumeLabel => (w!("Static"), SS_OWNERDRAW),
            Widget::Button(_) | Widget::AccentButton(_) | Widget::Mute | Widget::DismissMessage => {
                (w!("Button"), tab)
            }
            Widget::Check(..) => (w!("Button"), wm::BS_AUTOCHECKBOX as u32 | tab),
            Widget::Slider(_) => (TRACKBAR_CLASSW, TBS_NOTICKS | tab),
            Widget::Theme(_) => (
                w!("ComboBox"),
                (wm::CBS_DROPDOWNLIST | wm::CBS_OWNERDRAWFIXED | wm::CBS_HASSTRINGS) as u32
                    | tab
                    | wm::WS_VSCROLL.0,
            ),
            Widget::ReadOnly => (
                w!("Edit"),
                (wm::ES_MULTILINE | wm::ES_READONLY) as u32 | tab,
            ),
        };
        // SAFETY: child creation is synchronous. For WS_CHILD hMenu is an integer
        // control ID; dispatch below matches the actual HWND, including after a rebuild.
        let name = if matches!(item.widget, Widget::Mute) {
            get(MUTE_LABEL)
        } else {
            &item.text
        };
        let hwnd = unsafe {
            wm::CreateWindowExW(
                wm::WINDOW_EX_STYLE::default(),
                class,
                &HSTRING::from(name),
                wm::WS_CHILD | wm::WINDOW_STYLE(style),
                0,
                0,
                1,
                1,
                Some(self.hwnd.get()),
                Some(wm::HMENU((index + 100) as *mut c_void)),
                Some(self.instance),
                None,
            )
        }?;
        if matches!(item.widget, Widget::Theme(_)) {
            if let Err(error) = install_theme_wheel_subclass(hwnd) {
                destroy(hwnd);
                return Err(error);
            }
            // SAFETY: This Surface is fixed on the heap and owns the child for its lifetime.
            if let Err(error) = unsafe { controls::install_theme_chrome(hwnd, self) } {
                crate::log::write(&format!("Use native theme selector styling: {error}"));
            }
        }
        Ok(hwnd)
    }

    fn sync_child(
        &self,
        hwnd: HWND,
        item: &Item,
        prior: Option<&Item>,
        look: &Look,
        restyle: bool,
    ) {
        let font = match item.widget {
            Widget::Text(f) => f,
            Widget::ReadOnly => Font::Mono,
            _ => Font::Body,
        };
        // SAFETY: all messages match the native control class and any string pointers
        // are valid throughout the synchronous SendMessage call.
        unsafe {
            let font_changed = prior.is_some_and(
                |p| matches!((&p.widget,&item.widget),(Widget::Text(a),Widget::Text(b)) if a!=b),
            );
            if prior.is_none() || restyle || font_changed {
                let theme = if look.palette.high_contrast {
                    PCWSTR::null()
                } else if look.dark {
                    w!("DarkMode_Explorer")
                } else {
                    w!("Explorer")
                };
                let _ = SetWindowTheme(hwnd, theme, PCWSTR::null());
                send(hwnd, wm::WM_SETFONT, look.font(font).0 as usize, 1);
            }
            if prior.is_some_and(|p| p.text != item.text)
                && !matches!(item.widget, Widget::Theme(_) | Widget::Mute)
            {
                let _ = wm::SetWindowTextW(hwnd, &HSTRING::from(&item.text));
            }
            match &item.widget {
                Widget::Logo if prior.is_none() || restyle => {
                    let size = scale(item.bounds.h, look.dpi);
                    if let Ok(icon) = wm::LoadImageW(
                        Some(self.instance),
                        APP_ICON,
                        wm::IMAGE_ICON,
                        size,
                        size,
                        wm::LR_SHARED,
                    ) {
                        send(hwnd, wm::STM_SETICON, icon.0 as usize, 0);
                    }
                }
                // Always reset even if the previous snapshot is identical. Native checkboxes
                // auto-toggle before dispatch, and a registry write may have been declined.
                Widget::Check(value, _) => {
                    send(hwnd, wm::BM_SETCHECK, usize::from(*value), 0);
                }
                Widget::Slider(value) => {
                    if prior.is_none() {
                        send(hwnd, TBM_SETRANGE, 0, 100 << 16);
                    }
                    if send(hwnd, TBM_GETPOS, 0, 0) != isize::from(*value) {
                        send(hwnd, TBM_SETPOS, 1, isize::from(*value));
                    }
                }
                Widget::Theme(index) => {
                    if prior.is_none() || restyle {
                        send(
                            hwnd,
                            wm::CB_SETITEMHEIGHT,
                            usize::MAX,
                            scale(24, look.dpi) as isize,
                        );
                        send(hwnd, wm::CB_SETITEMHEIGHT, 0, scale(32, look.dpi) as isize);
                    }
                    if prior.is_none() {
                        for key in THEME_STRINGS {
                            let text = HSTRING::from(get(key));
                            send(hwnd, wm::CB_ADDSTRING, 0, text.as_ptr() as isize);
                        }
                    }
                    if send(hwnd, wm::CB_GETCURSEL, 0, 0) != *index as isize {
                        send(hwnd, wm::CB_SETCURSEL, *index, 0);
                    }
                }
                _ => {}
            }
        }
    }

    fn command(&self, handle: HWND, code: u32) {
        let widget = self
            .children
            .borrow()
            .iter()
            .find(|c| c.hwnd == handle)
            .map(|c| c.item.widget.clone());
        let action = match (widget, code) {
            (
                Some(Widget::Button(a) | Widget::AccentButton(a) | Widget::Check(_, a)),
                wm::BN_CLICKED,
            ) => a,
            (Some(Widget::Mute), wm::BN_CLICKED) => {
                let current = self.model.borrow().volume;
                let value = if current > 0 {
                    self.volume_before_mute.set(current);
                    0
                } else {
                    self.volume_before_mute.get()
                };
                Action::Volume(value)
            }
            (Some(Widget::Theme(_)), wm::CBN_SELCHANGE) => {
                let Some(name) = THEME_NAMES.get(send(handle, wm::CB_GETCURSEL, 0, 0) as usize)
                else {
                    return;
                };
                Action::Theme(name)
            }
            (Some(Widget::DismissMessage), wm::BN_CLICKED) => {
                self.message_hidden.set(true);
                self.reflow_later();
                return;
            }
            _ => return,
        };
        if matches!(action, Action::OpenUri(_)) && self.kind == Kind::Flyout {
            self.hide();
        }
        // Reconcile a checkbox even when the requested setting change fails.
        self.reflow_later();
        self.actions.borrow_mut().push(action);
    }

    fn reflow_later(&self) {
        if !self.pending_reflow.replace(true) {
            // SAFETY: no references are posted; duplicate pending reflows are coalesced.
            unsafe {
                let _ = wm::PostMessageW(Some(self.hwnd.get()), REFLOW, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn scroll_to(&self, position: i32) {
        let pos = position.clamp(0, (self.height.get() - self.viewport.get()).max(0));
        if self.scroll.replace(pos) == pos {
            return;
        }
        self.position_children(wm::SWP_NOSIZE);
        let hwnd = self.hwnd.get();
        let info = wm::SCROLLINFO {
            cbSize: size_of::<wm::SCROLLINFO>() as u32,
            fMask: wm::SIF_POS,
            nPos: pos,
            ..Default::default()
        };
        // SAFETY: The positions and scrollbar belong to this thread. Paint the complete frame
        // now so the native scrollbar's tracking loop can display each new position.
        unsafe {
            SetScrollInfo(hwnd, wm::SB_VERT, &info, true);
            let _ = RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
            );
        }
    }

    fn scroll_command(&self, code: i32) {
        let p = self.scroll.get();
        let page = self.viewport.get();
        let next = match wm::SCROLLBAR_COMMAND(code) {
            wm::SB_LINEUP => p - 32,
            wm::SB_LINEDOWN => p + 32,
            wm::SB_PAGEUP => p - page,
            wm::SB_PAGEDOWN => p + page,
            wm::SB_TOP => 0,
            wm::SB_BOTTOM => self.height.get(),
            wm::SB_THUMBPOSITION | wm::SB_THUMBTRACK => {
                let mut info = wm::SCROLLINFO {
                    cbSize: size_of::<wm::SCROLLINFO>() as u32,
                    fMask: wm::SIF_TRACKPOS,
                    ..Default::default()
                };
                // SAFETY: this window owns the scrollbar and info is initialized.
                if unsafe { wm::GetScrollInfo(self.hwnd.get(), wm::SB_VERT, &mut info) }.is_err() {
                    return;
                }
                info.nTrackPos
            }
            _ => return,
        };
        self.scroll_to(next);
    }

    fn reveal(&self, focus: HWND) {
        let bounds = self
            .children
            .borrow()
            .iter()
            .find(|c| c.hwnd == focus)
            .map(|c| c.item.bounds);
        if let Some(b) = bounds {
            let top = self.scroll.get();
            if b.y < top {
                self.scroll_to(b.y - 4);
            } else if b.y + b.h > top + self.viewport.get() {
                self.scroll_to(b.y + b.h - self.viewport.get() + 4);
            }
        }
    }

    /// # Safety
    /// The draw item and paint DC belong to the current WM_DRAWITEM message.
    unsafe fn draw_item(&self, draw: &DRAWITEMSTRUCT) -> bool {
        let children = self.children.borrow();
        let Some(child) = children.iter().find(|c| c.hwnd == draw.hwndItem) else {
            return false;
        };
        let look = self.look.borrow();
        let item = &child.item;
        let rect = &draw.rcItem;
        // SAFETY: The driver supplied the DC and control bounds for this message.
        unsafe {
            if draw.CtlType == ODT_COMBOBOX && matches!(item.widget, Widget::Theme(_)) {
                let text = THEME_STRINGS
                    .get(draw.itemID as usize)
                    .map_or("", |key| get(key));
                let in_field = draw.itemState.0 & ODS_COMBOBOXEDIT.0 != 0;
                let selected = draw.itemState.0 & ODS_SELECTED.0 != 0;
                let focused = draw.itemState.0 & ODS_FOCUS.0 != 0;
                look.combo_label(draw.hDC, rect, text, in_field, selected, focused);
                return true;
            }
            if draw.CtlType != ODT_STATIC {
                return false;
            }
            match item.widget {
                Widget::Icon(icon) => {
                    FillRect(
                        draw.hDC,
                        rect,
                        look.color_control(draw.hDC, item.card, false),
                    );
                    let ink = if item.card {
                        look.palette.accent
                    } else {
                        look.palette.caption
                    };
                    look.draw_icon(draw.hDC, icon, rect, ink);
                }
                Widget::Text(font) => look.label(draw.hDC, rect, &item.text, font, item.card),
                Widget::VolumeLabel => {
                    look.label(draw.hDC, rect, &item.text, Font::Body, item.card)
                }
                _ => return false,
            }
        }
        true
    }
}

fn send(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
    // SAFETY: private call sites pair messages with the correct class and keep any
    // pointer parameters alive for the duration of this synchronous call.
    unsafe { wm::SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
}

fn theme_popup(combo: HWND) -> Result<HWND> {
    let mut info = COMBOBOXINFO {
        cbSize: size_of::<COMBOBOXINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: GetComboBoxInfo fills the initialized structure for the live combo.
    unsafe { GetComboBoxInfo(combo, &mut info)? };
    Ok(info.hwndList)
}

fn install_theme_wheel_subclass(combo: HWND) -> Result<()> {
    let popup = theme_popup(combo)?;
    // SAFETY: Both the combo and its native popup belong to the current UI thread.
    // Each subclass detaches during its own destruction and borrows no state from the other.
    unsafe {
        for (hwnd, id) in [(combo, THEME_COMBO_SUBCLASS), (popup, THEME_LIST_SUBCLASS)] {
            SetWindowSubclass(hwnd, Some(theme_wheel_proc), id, 0).ok()?;
        }
    }
    Ok(())
}

/// # Safety
/// Comctl32 calls this only for the combo and its popup installed above and supplies
/// the live window and the ID for that subclass.
unsafe extern "system" fn theme_wheel_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        wm::WM_MOUSEWHEEL => {
            // SAFETY: The combo and parent belong to this thread, and wheel messages carry
            // no pointers. The popup only consumes the message and never touches the combo.
            unsafe {
                if id == THEME_COMBO_SUBCLASS
                    && send(hwnd, wm::CB_GETDROPPEDSTATE, 0, 0) == 0
                    && let Ok(parent) = wm::GetParent(hwnd)
                {
                    wm::SendMessageW(parent, msg, Some(w), Some(l));
                }
            }
            return LRESULT(0);
        }
        wm::WM_NCDESTROY => {
            // SAFETY: Remove this callback from its own subclass chain before final teardown.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(theme_wheel_proc), id) };
        }
        _ => {}
    }
    // SAFETY: This is the current callback in Comctl32's subclass chain for hwnd.
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}

/// # Safety
/// Called by user32 for this registered class. Surface::create supplies a stable
/// Surface pointer, valid through WM_NCDESTROY, in CREATESTRUCTW::lpCreateParams.
unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: WM_NCCREATE carries a valid CREATESTRUCTW. GWLP_USERDATA belongs
    // exclusively to this class; we clear it before the Box can be released.
    let surface = unsafe {
        if msg == wm::WM_NCCREATE {
            let create = &*(l.0 as *const wm::CREATESTRUCTW);
            wm::SetWindowLongPtrW(hwnd, wm::GWLP_USERDATA, create.lpCreateParams as isize);
            (*(create.lpCreateParams as *const Surface)).hwnd.set(hwnd);
        }
        (wm::GetWindowLongPtrW(hwnd, wm::GWLP_USERDATA) as *const Surface).as_ref()
    };
    if let Some(s) = surface {
        match msg {
            wm::WM_CLOSE => {
                s.hide();
                return LRESULT(0);
            }
            wm::WM_ACTIVATE if s.kind == Kind::Flyout && w.0 as u16 == wm::WA_INACTIVE as u16 => {
                s.hide();
            }
            wm::WM_SIZE => {
                s.reflow_later();
            }
            wm::WM_SETTINGCHANGE | wm::WM_SYSCOLORCHANGE | wm::WM_DWMCOLORIZATIONCOLORCHANGED => {
                s.appearance_dirty.set(true);
                s.reflow_later();
            }
            REFLOW => {
                s.pending_reflow.set(false);
                if s.visible() {
                    s.render();
                }
                return LRESULT(0);
            }
            wm::WM_DPICHANGED => {
                // SAFETY: WM_DPICHANGED supplies the recommended window rectangle.
                let r = unsafe { &*(l.0 as *const RECT) };
                // SAFETY: copying suggested bounds while processing this message.
                unsafe {
                    let _ = wm::SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        wm::SWP_NOZORDER | wm::SWP_NOACTIVATE,
                    );
                }
                s.reflow_later();
                return LRESULT(0);
            }
            wm::WM_GETMINMAXINFO if s.kind == Kind::Settings => {
                // SAFETY: WM_GETMINMAXINFO grants write access to MINMAXINFO for this call.
                unsafe {
                    let dpi = GetDpiForWindow(hwnd).max(96);
                    (*(l.0 as *mut wm::MINMAXINFO)).ptMinTrackSize = POINT {
                        x: scale(360, dpi),
                        y: scale(260, dpi),
                    };
                }
                return LRESULT(0);
            }
            wm::WM_ERASEBKGND => return LRESULT(1),
            wm::WM_PAINT => {
                s.look
                    .borrow()
                    .paint(hwnd, &s.cards.borrow(), s.scroll.get());
                return LRESULT(0);
            }
            wm::WM_PRINTCLIENT => {
                // SAFETY: WM_PRINTCLIENT supplies a live DC configured for this client area.
                unsafe {
                    s.look.borrow().print_client(
                        hwnd,
                        HDC(w.0 as *mut c_void),
                        &s.cards.borrow(),
                        s.scroll.get(),
                    );
                }
                return LRESULT(0);
            }
            wm::WM_CTLCOLORSTATIC
            | wm::WM_CTLCOLORBTN
            | wm::WM_CTLCOLOREDIT
            | wm::WM_CTLCOLORLISTBOX => {
                let children = s.children.borrow();
                let item = children.iter().find(|c| c.hwnd.0 as isize == l.0);
                let brush = s.look.borrow().color_control(
                    HDC(w.0 as *mut c_void),
                    msg == wm::WM_CTLCOLORLISTBOX || item.is_some_and(|c| c.item.card),
                    item.is_some_and(|c| matches!(c.item.widget, Widget::Text(Font::Caption))),
                );
                return LRESULT(brush.0 as isize);
            }
            wm::WM_DRAWITEM => {
                // SAFETY: USER32 supplies one DRAWITEMSTRUCT with a live paint DC for this call.
                if let Some(draw) = unsafe { (l.0 as *const DRAWITEMSTRUCT).as_ref() }
                    && unsafe { s.draw_item(draw) }
                {
                    return LRESULT(1);
                }
            }
            wm::WM_MEASUREITEM => {
                // SAFETY: USER32 gives the owner a writable MEASUREITEMSTRUCT.
                if let Some(info) = unsafe { (l.0 as *mut MEASUREITEMSTRUCT).as_mut() }
                    && info.CtlType == ODT_COMBOBOX
                {
                    info.itemHeight = scale(32, s.look.borrow().dpi) as u32;
                    return LRESULT(1);
                }
            }
            wm::WM_NOTIFY => {
                // SAFETY: USER32's same-thread notification contains at least NMHDR.
                if let Some(header) = unsafe { (l.0 as *const NMHDR).as_ref() }
                    && header.code == NM_CUSTOMDRAW
                    && let Some(child) = s
                        .children
                        .borrow()
                        .iter()
                        .find(|c| c.hwnd == header.hwndFrom)
                {
                    // SAFETY: This is a recognized native child's custom-draw message.
                    let notice = unsafe { &*(l.0 as *const NMCUSTOMDRAW) };
                    if let Some(result) = unsafe {
                        controls::custom_draw(child.hwnd, notice, &child.item, &s.look.borrow())
                    } {
                        return result;
                    }
                }
            }
            wm::WM_COMMAND => {
                s.command(HWND(l.0 as *mut c_void), (w.0 >> 16) as u32);
                return LRESULT(0);
            }
            wm::WM_HSCROLL if l.0 != 0 => {
                let child = HWND(l.0 as *mut c_void);
                if s.children
                    .borrow()
                    .iter()
                    .any(|c| c.hwnd == child && matches!(c.item.widget, Widget::Slider(_)))
                {
                    let value = send(child, TBM_GETPOS, 0, 0).clamp(0, 100) as u8;
                    if value != s.model.borrow().volume {
                        s.actions.borrow_mut().push(Action::Volume(value));
                    }
                }
                return LRESULT(0);
            }
            wm::WM_MOUSEWHEEL => {
                let delta = (w.0 >> 16) as i16;
                s.scroll_to(s.scroll.get() - i32::from(delta) * 54 / 120);
                return LRESULT(0);
            }
            wm::WM_VSCROLL if l.0 == 0 => {
                s.scroll_command(i32::from(w.0 as u16));
                return LRESULT(0);
            }
            wm::WM_NCDESTROY => {
                // SAFETY: this is the last message for hwnd, relinquish its borrowed pointer.
                unsafe {
                    wm::SetWindowLongPtrW(hwnd, wm::GWLP_USERDATA, 0);
                }
                s.hwnd.set(HWND::default());
            }
            _ => {}
        }
    }
    // SAFETY: messages not handled above follow the documented default class procedure.
    unsafe { wm::DefWindowProcW(hwnd, msg, w, l) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN;

    fn child(s: &Surface, predicate: impl Fn(&Item) -> bool) -> HWND {
        s.children
            .borrow()
            .iter()
            .find(|c| predicate(&c.item))
            .expect("expected native control in layout")
            .hwnd
    }

    #[test]
    fn settings_scroll_translates_controls_without_reapplying_the_model() -> Result<()> {
        let ui = Ui::new()?;
        let settings = &ui.settings;
        settings.render();
        let startup = child(settings, |i| {
            matches!(i.widget, Widget::Check(_, Action::Startup(_)))
        });
        let theme = child(settings, |i| matches!(i.widget, Widget::Theme(_)));
        let bounds = |hwnd| {
            let mut rect = RECT::default();
            // SAFETY: The test owns the live controls and provides writable bounds.
            unsafe { wm::GetWindowRect(hwnd, &mut rect) }?;
            Ok::<_, windows::core::Error>(rect)
        };
        let original_startup = bounds(startup)?;
        let original_theme = bounds(theme)?;
        let dpi = settings.look.borrow().dpi;

        // The native checkbox toggles before the app commits its queued action.
        send(startup, wm::BM_CLICK, 0, 0);
        let page_down = wm::SB_PAGEDOWN.0 as usize;
        send(settings.hwnd.get(), wm::WM_VSCROLL, page_down, 0);
        send(settings.hwnd.get(), wm::WM_VSCROLL, page_down, 0);
        let offset = scale(settings.scroll.get(), dpi);
        assert!(offset > 0);
        for (hwnd, original) in [(startup, original_startup), (theme, original_theme)] {
            let current = bounds(hwnd)?;
            assert_eq!(current.top, original.top - offset);
            assert_eq!(current.bottom, original.bottom - offset);
            assert_eq!(
                (current.left, current.right),
                (original.left, original.right)
            );
        }
        assert_eq!(send(startup, wm::BM_GETCHECK, 0, 0), 1);
        assert_eq!(ui.take_actions(), [Action::Startup(true)]);

        send(
            settings.hwnd.get(),
            wm::WM_VSCROLL,
            wm::SB_TOP.0 as usize,
            0,
        );
        assert_eq!(bounds(startup)?, original_startup);
        assert_eq!(bounds(theme)?, original_theme);
        Ok(())
    }

    #[test]
    fn theme_wheel_leaves_selection_unchanged_in_both_dropdown_states() -> Result<()> {
        let mut ui = Ui::new()?;
        ui.update(Model {
            theme: "Light".into(),
            ..Model::default()
        });
        let settings = &ui.settings;
        settings.render();
        let theme = child(settings, |i| matches!(i.widget, Widget::Theme(_)));
        let selected = send(theme, wm::CB_GETCURSEL, 0, 0);
        assert_eq!(selected, 1);

        let wheel_down = usize::from((-120_i16) as u16) << 16;
        send(theme, wm::WM_MOUSEWHEEL, wheel_down, 0);
        assert_eq!(send(theme, wm::CB_GETCURSEL, 0, 0), selected);
        let scrolled = settings.scroll.get();
        assert!(scrolled > 0);

        send(theme, wm::CB_SHOWDROPDOWN, 1, 0);
        assert_ne!(send(theme, wm::CB_GETDROPPEDSTATE, 0, 0), 0);
        let popup = theme_popup(theme)?;
        let wheel_up = 120 << 16;
        for hwnd in [theme, popup] {
            send(hwnd, wm::WM_MOUSEWHEEL, wheel_up, 0);
            assert_eq!(send(theme, wm::CB_GETCURSEL, 0, 0), selected);
            assert_ne!(send(theme, wm::CB_GETDROPPEDSTATE, 0, 0), 0);
            assert_eq!(settings.scroll.get(), scrolled);
        }
        send(theme, wm::CB_SHOWDROPDOWN, 0, 0);
        assert!(ui.take_actions().is_empty());

        send(theme, wm::WM_KEYDOWN, usize::from(VK_DOWN.0), 0);
        assert_eq!(send(theme, wm::CB_GETCURSEL, 0, 0), 2);
        assert_eq!(ui.take_actions(), [Action::Theme("Dark")]);
        Ok(())
    }

    #[test]
    fn hidden_native_windows_route_controls_without_touching_system_settings() -> Result<()> {
        let mut ui = Ui::new()?;
        let model = Model {
            volume: 45,
            devices: vec![DeviceRow {
                id: "test-device".into(),
                name: "A & B".into(),
                status: get("Status_Connected").into(),
                action: get("Action_Disconnect").into(),
                connected: true,
                pinned: false,
            }],
            ..Model::default()
        };
        ui.update(model.clone());
        ui.flyout.render();
        ui.settings.render();
        assert!(!ui.flyout.visible() && !ui.settings.visible());

        let settings = &ui.settings;
        let startup = child(settings, |i| {
            matches!(i.widget, Widget::Check(_, Action::Startup(_)))
        });
        send(startup, wm::BM_CLICK, 0, 0);
        let theme = child(settings, |i| matches!(i.widget, Widget::Theme(_)));
        send(theme, wm::CB_SETCURSEL, 2, 0);
        send(
            settings.hwnd.get(),
            wm::WM_COMMAND,
            (wm::CBN_SELCHANGE as usize) << 16,
            theme.0 as isize,
        );
        assert_eq!(
            ui.take_actions(),
            [Action::Startup(true), Action::Theme("Dark")]
        );

        let fly = &ui.flyout;
        let slider = child(fly, |i| matches!(i.widget, Widget::Slider(_)));
        assert_eq!(send(slider, TBM_GETPOS, 0, 0), 45);
        send(slider, TBM_SETPOS, 1, 23);
        send(fly.hwnd.get(), wm::WM_HSCROLL, 0, slider.0 as isize);
        let mute = child(fly, |i| matches!(i.widget, Widget::Mute));
        send(mute, wm::BM_CLICK, 0, 0);
        assert_eq!(ui.take_actions(), [Action::Volume(23), Action::Volume(0)]);
        ui.update(Model { volume: 0, ..model });
        ui.flyout.render();
        assert_eq!(
            child(&ui.flyout, |i| matches!(i.widget, Widget::Slider(_))),
            slider
        );
        send(mute, wm::BM_CLICK, 0, 0);
        let toggle = child(&ui.flyout, |i| {
            matches!(i.widget, Widget::Button(Action::ToggleDevice(_)))
        });
        send(toggle, wm::BM_CLICK, 0, 0);
        assert_eq!(
            ui.take_actions(),
            [
                Action::Volume(45),
                Action::ToggleDevice("test-device".into())
            ]
        );

        ui.update(Model {
            bluetooth_off: true,
            ..Model::default()
        });
        ui.flyout.render();
        let on = child(&ui.flyout, |i| {
            matches!(i.widget, Widget::AccentButton(Action::TurnOnBluetooth))
        });
        send(on, wm::BM_CLICK, 0, 0);
        let add = child(&ui.flyout, |i| i.text == get("AddDeviceButton.Content"));
        send(add, wm::BM_CLICK, 0, 0);
        assert_eq!(
            ui.take_actions(),
            [
                Action::TurnOnBluetooth,
                Action::OpenUri("ms-settings-connectabledevices:devicediscovery")
            ]
        );
        send(ui.flyout.hwnd.get(), wm::WM_CLOSE, 0, 0);
        assert!(!ui.flyout.visible());
        Ok(())
    }
}
