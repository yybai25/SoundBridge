use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub(crate) struct Settings {
    pub(crate) show_notifications: bool,
    pub(crate) restore_last_session: bool,
    pub(crate) phone_volume: f64,
    pub(crate) lock_master_volume: bool,
    pub(crate) first_run_completed: bool,
    pub(crate) theme: String,
    pub(crate) auto_connect_devices: Vec<String>,
    pub(crate) last_session_devices: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            show_notifications: true,
            restore_last_session: true,
            phone_volume: 1.,
            lock_master_volume: false,
            first_run_completed: false,
            theme: "System".into(),
            auto_connect_devices: Vec::new(),
            last_session_devices: Vec::new(),
        }
    }
}

pub(crate) fn data_folder() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join("SoundBridge"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is unavailable"))
}

impl Settings {
    pub(crate) fn load(folder: &Path) -> Self {
        let legacy = folder.with_file_name("SoundBrige");
        if !folder.exists() && legacy.is_dir() {
            let _ = fs::rename(legacy, folder);
        }
        fs::read(folder.join("settings.json"))
            .ok()
            .and_then(|contents| {
                serde_json::from_slice(
                    contents
                        .strip_prefix(&[0xef, 0xbb, 0xbf])
                        .unwrap_or(&contents),
                )
                .ok()
            })
            .unwrap_or_default()
    }

    pub(crate) fn save(&self, folder: &Path) -> io::Result<()> {
        fs::create_dir_all(folder)?;
        // Separate logon sessions may share LOCALAPPDATA while each owns its own tray instance.
        let temp = folder.join(format!("settings.{}.tmp", std::process::id()));
        fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        // On Windows rename replaces the destination atomically. Both paths are on the same volume.
        fs::rename(temp, folder.join("settings.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_folder_and_round_trips_dotnet_settings() -> io::Result<()> {
        let root =
            std::env::temp_dir().join(format!("soundbridge-settings-{}", std::process::id()));
        let legacy = root.join("SoundBrige");
        fs::create_dir_all(&legacy)?;
        let previous = r#"{"PhoneVolume":0.37,"Theme":"Dark","AutoConnectDevices":["手机"],"FirstRunCompleted":true}"#;
        fs::write(legacy.join("settings.json"), previous)?;
        let folder = root.join("SoundBridge");
        let mut current = Settings::load(&folder);
        assert_eq!(current.auto_connect_devices, ["手机"]);
        assert_eq!(current.theme, "Dark");
        assert!(current.restore_last_session && current.show_notifications);
        assert!(!legacy.exists());
        current.last_session_devices.push("Phone".into());
        current.save(&folder)?;
        assert_eq!(Settings::load(&folder), current);
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(folder.join("settings.json"))?)?;
        assert_eq!(saved["PhoneVolume"], 0.37);
        assert_eq!(saved["LastSessionDevices"][0], "Phone");
        fs::write(folder.join("settings.json"), b"{")?;
        assert_eq!(Settings::load(&folder), Settings::default());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
