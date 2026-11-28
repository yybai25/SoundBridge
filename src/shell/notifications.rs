use std::{
    env,
    ffi::OsString,
    fs,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager, ToastNotifier};
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_AppUserModel_ID, PKEY_AppUserModel_ToastActivatorCLSID,
};
use windows::Win32::System::Com::StructuredStorage::{InitPropVariantFromCLSID, PROPVARIANT};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PSCoerceToCanonicalValue};
use windows::Win32::UI::Shell::{
    FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    SetCurrentProcessExplicitAppUserModelID, ShellLink,
};
use windows::core::{GUID, HSTRING, Interface, Result, w};
use windows_registry::CURRENT_USER;

const APP_ID: &str = "SoundBridge.SoundBridge";
const GROUP: &str = "device";
// A stub CLSID lets Action Center retain protocol-activated desktop notifications.
const TOAST_CLSID: GUID = GUID::from_u128(0x69b6477b_8d89_49e3_9b28_4c9726217602);
const PROTOCOL_KEY: &str = r"Software\Classes\soundbridge-toast";
const OPEN_URI: &str = "soundbridge-toast:open";
const DISCONNECT_PREFIX: &str = "soundbridge-toast:disconnect/";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ToastAction {
    Open,
    Disconnect(String),
}

pub(crate) fn toast_activation(uri: &str) -> Option<ToastAction> {
    if uri == OPEN_URI {
        return Some(ToastAction::Open);
    }
    let tag = uri.strip_prefix(DISCONNECT_PREFIX)?;
    (tag.len() == 16 && tag.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| ToastAction::Disconnect(tag.to_ascii_uppercase()))
}

fn escape_xml(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\r' | '\n' => out.push(ch),
            ch if ch >= ' ' && ch != '\u{fffe}' && ch != '\u{ffff}' => out.push(ch),
            _ => out.push('\u{fffd}'),
        }
    }
    out
}

pub(super) fn toast_xml(tag: &str, title: &str, body: &str, disconnect: Option<&str>) -> String {
    let action = disconnect.map_or_else(String::new, |label| {
        format!(r#"<actions><action content="{}" activationType="protocol" arguments="{DISCONNECT_PREFIX}{}"/></actions>"#,
            escape_xml(label), escape_xml(tag))
    });
    format!(
        r#"<toast activationType="protocol" launch="{OPEN_URI}"><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual>{action}</toast>"#,
        escape_xml(title),
        escape_xml(body)
    )
}

pub(crate) struct Notifications(ToastNotifier);

impl Notifications {
    pub(crate) fn new() -> Result<Self> {
        let exe = env::current_exe()?;
        let command = format!("\"{}\" --toast-uri \"%1\"", exe.display());
        let identity = CURRENT_USER.create(PROTOCOL_KEY)?;
        let command_key = identity.create(r"shell\open\command")?;
        let link = shortcut_path()?;
        let registered = command_key.get_string("").is_ok_and(|old| old == command);
        if !registered || !link.is_file() {
            install_shortcut(&exe, &link)?;
            identity.set_string("", "URL:SoundBridge notification")?;
            identity.set_string("URL Protocol", "")?;
            command_key.set_string("", command)?;
        }
        // SAFETY: the string is constant. This id matches the shortcut and toast notifier.
        unsafe {
            SetCurrentProcessExplicitAppUserModelID(w!("SoundBridge.SoundBridge"))?;
        }
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID)).map(Self)
    }

    pub(crate) fn show(
        &self,
        tag: &str,
        title: &str,
        body: &str,
        disconnect: Option<&str>,
    ) -> Result<()> {
        let xml = XmlDocument::new()?;
        xml.LoadXml(&HSTRING::from(toast_xml(tag, title, body, disconnect)))?;
        let toast = ToastNotification::CreateToastNotification(&xml)?;
        toast.SetTag(&HSTRING::from(tag))?;
        toast.SetGroup(&HSTRING::from(GROUP))?;
        self.0.Show(&toast)
    }

    pub(crate) fn remove(&self, tag: &str) -> Result<()> {
        ToastNotificationManager::History()?.RemoveGroupedTagWithId(
            &HSTRING::from(tag),
            &HSTRING::from(GROUP),
            &HSTRING::from(APP_ID),
        )
    }
}

fn shortcut_path() -> Result<PathBuf> {
    // SAFETY: SHGetKnownFolderPath returns a NUL-terminated string owned by the caller.
    // Copy into an OsString before freeing it with the matching allocator.
    let programs = unsafe {
        let folder = SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None)?;
        let path = OsString::from_wide(folder.as_wide());
        CoTaskMemFree(Some(folder.0.cast()));
        PathBuf::from(path)
    };
    Ok(programs.join("SoundBridge").join("SoundBridge.lnk"))
}

fn install_shortcut(exe: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    // SAFETY: called on the COM-initialized UI thread. COM copies all paths and property
    // values within each call. The returned property variants own their allocations.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetDescription(w!("SoundBridge"))?;
        let properties: IPropertyStore = link.cast()?;
        let mut id = PROPVARIANT::from(APP_ID);
        PSCoerceToCanonicalValue(&PKEY_AppUserModel_ID, &mut id)?;
        properties.SetValue(&PKEY_AppUserModel_ID, &id)?;
        properties.SetValue(
            &PKEY_AppUserModel_ToastActivatorCLSID,
            &InitPropVariantFromCLSID(&TOAST_CLSID)?,
        )?;
        properties.Commit()?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(destination), true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, STGM_READ,
    };
    use windows::core::BSTR;

    #[test]
    fn installed_shortcut_persists_the_notification_identity() -> Result<()> {
        let destination = env::temp_dir().join(format!("SoundBridge-test-{:?}.lnk", GUID::new()?));
        // SAFETY: this test initializes and releases COM on its own thread. The saved
        // test shortcut is reopened through IPersistFile before the test removes it.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let check = (|| -> Result<()> {
                let executable = env::current_exe()?;
                install_shortcut(&executable, &destination)?;
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.cast::<IPersistFile>()?
                    .Load(&HSTRING::from(destination.as_path()), STGM_READ)?;
                let mut target = vec![0; 32768];
                link.GetPath(&mut target, std::ptr::null_mut(), 0)?;
                let len = target
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(target.len());
                assert_eq!(Path::new(&OsString::from_wide(&target[..len])), executable);
                let properties: IPropertyStore = link.cast()?;
                let id = properties.GetValue(&PKEY_AppUserModel_ID)?;
                assert_eq!(BSTR::try_from(&id)?.to_string(), APP_ID);
                assert_eq!(
                    properties.GetValue(&PKEY_AppUserModel_ToastActivatorCLSID)?,
                    InitPropVariantFromCLSID(&TOAST_CLSID)?
                );
                Ok(())
            })();
            CoUninitialize();
            if destination.exists() {
                fs::remove_file(&destination)?;
            }
            check
        }
    }
}
