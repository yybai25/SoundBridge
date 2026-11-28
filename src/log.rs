use std::{
    fs,
    io::{self, Write},
    sync::Mutex,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

static LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn write(message: &str) {
    let _ = append(message);
}

fn append(message: &str) -> io::Result<()> {
    let _guard = LOCK
        .lock()
        .map_err(|_| io::Error::other("log lock poisoned"))?;
    let folder = crate::settings::data_folder()?;
    fs::create_dir_all(&folder)?;
    let path = folder.join("soundbridge.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024) {
        fs::rename(&path, folder.join("soundbridge.log.old"))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    // SAFETY: GetLocalTime returns a value and takes no pointers.
    let t = unsafe { GetLocalTime() };
    write!(
        file,
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} {message}\r\n",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}
