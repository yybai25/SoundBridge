use std::sync::LazyLock;
use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
use windows::core::PWSTR;

include!(concat!(env!("OUT_DIR"), "/strings.rs"));

static CHINESE: LazyLock<bool> = LazyLock::new(|| {
    let (mut count, mut length) = (0, 0);
    // SAFETY: Query the required UTF-16 buffer size, then provide exactly that capacity.
    let names = unsafe {
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut length).is_err() {
            return false;
        }
        let mut buffer = vec![0u16; length as usize];
        if GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut length,
        )
        .is_err()
        {
            return false;
        }
        buffer
    };
    names
        .split(|&ch| ch == 0)
        .filter(|name| !name.is_empty())
        .find_map(|name| {
            let name = String::from_utf16_lossy(name);
            match name.split('-').next()?.to_ascii_lowercase().as_str() {
                "zh" => Some(true),
                "en" => Some(false),
                _ => None,
            }
        })
        .unwrap_or(false)
});

pub(crate) fn get(key: &str) -> &str {
    lookup(key, *CHINESE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resources_preserve_translations_xml_entities_and_fallback() {
        assert_eq!(lookup("Action_Disconnect", true), "断开");
        assert_eq!(lookup("BluetoothHeader.Text", false), "Bluetooth & devices");
        assert_eq!(lookup("missing_key", true), "missing_key");
    }
}
