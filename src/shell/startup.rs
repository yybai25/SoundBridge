use std::{env, path::Path};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::core::Result;
use windows_registry::CURRENT_USER;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "SoundBridge";
const LEGACY_NAME: &str = "SoundBrige";

fn command(executable: &Path) -> String {
    format!("\"{}\" --background", executable.display())
}

pub(crate) fn startup_enabled() -> bool {
    let Ok(executable) = env::current_exe() else {
        return false;
    };
    CURRENT_USER
        .open(RUN_KEY)
        .and_then(|key| key.get_string(NAME))
        .is_ok_and(|entry| {
            entry
                .to_lowercase()
                .contains(&executable.to_string_lossy().to_lowercase())
        })
}

pub(crate) fn set_startup(enabled: bool) -> Result<()> {
    let key = CURRENT_USER.create(RUN_KEY)?;
    if enabled {
        key.set_string(NAME, command(&env::current_exe()?))
    } else {
        match key.remove_value(NAME) {
            Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(()),
            result => result,
        }
    }
}

pub(crate) fn migrate_startup() -> Result<()> {
    let key = match CURRENT_USER.options().read().write().open(RUN_KEY) {
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(()),
        result => result?,
    };
    match key.get_type(LEGACY_NAME) {
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(()),
        result => result?,
    };
    // Keep the old sign-in entry functional if installing the replacement fails.
    key.set_string(NAME, command(&env::current_exe()?))?;
    key.remove_value(LEGACY_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_command_quotes_the_program_path_and_runs_in_the_background() {
        assert_eq!(
            command(Path::new(r"C:\Program Files\SoundBridge.exe")),
            r#""C:\Program Files\SoundBridge.exe" --background"#
        );
    }
}
