use std::{
    fs, io,
    path::{Path, PathBuf},
};
use windows_registry::CURRENT_USER;

const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

fn light_theme(name: &str) -> Option<bool> {
    CURRENT_USER
        .open(PERSONALIZE_KEY)
        .ok()?
        .get_u32(name)
        .ok()
        .map(|value| value != 0)
}

pub(crate) struct TrayIcons {
    pub window: PathBuf,
    light_idle: PathBuf,
    light_active: PathBuf,
    dark_idle: PathBuf,
    dark_active: PathBuf,
}

impl TrayIcons {
    pub(crate) fn load(profile: &Path) -> io::Result<Self> {
        // Reactor's notification icon API loads ICO files by path.
        let folder = profile.join("icons");
        fs::create_dir_all(&folder)?;
        fn icon(folder: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
            let target = folder.join(name);
            if !fs::read(&target).is_ok_and(|current| current == bytes) {
                let temp = target.with_extension(format!("{}.tmp", std::process::id()));
                fs::write(&temp, bytes)?;
                fs::rename(temp, &target)?;
            }
            Ok(target)
        }
        Ok(Self {
            window: icon(
                &folder,
                "SoundBridge.ico",
                include_bytes!("../../Assets/SoundBridge.ico"),
            )?,
            light_idle: icon(
                &folder,
                "light-idle.ico",
                include_bytes!("../../Assets/Tray/tray-light-idle.ico"),
            )?,
            light_active: icon(
                &folder,
                "light-active.ico",
                include_bytes!("../../Assets/Tray/tray-light-active.ico"),
            )?,
            dark_idle: icon(
                &folder,
                "dark-idle.ico",
                include_bytes!("../../Assets/Tray/tray-dark-idle.ico"),
            )?,
            dark_active: icon(
                &folder,
                "dark-active.ico",
                include_bytes!("../../Assets/Tray/tray-dark-active.ico"),
            )?,
        })
    }

    pub(crate) fn tray(&self, active: bool) -> &Path {
        match (light_theme("SystemUsesLightTheme").unwrap_or(false), active) {
            (true, false) => &self.light_idle,
            (true, true) => &self.light_active,
            (false, false) => &self.dark_idle,
            (false, true) => &self.dark_active,
        }
    }
}

pub(crate) fn tooltip(mut text: String) -> String {
    let mut units = 0;
    let end = text.char_indices().find_map(|(index, ch)| {
        units += ch.len_utf16();
        (ch == '\0' || units >= 128).then_some(index)
    });
    if let Some(end) = end {
        text.truncate(end);
    }
    text
}
