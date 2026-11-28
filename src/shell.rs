//! Windows notification-area, toast and sign-in integration.
mod notifications;
mod startup;
#[cfg(test)]
mod tests;
mod tray;

pub(crate) use notifications::{Notifications, ToastAction, toast_activation};
pub(crate) use startup::{migrate_startup, set_startup, startup_enabled};
pub(crate) use tray::{TRAY_CALLBACK, Tray, TrayEvent, system_dark};
