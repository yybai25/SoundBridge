use super::*;
use std::{
    env,
    os::windows::process::CommandExt,
    process::{self, Command, Stdio},
};
use windows::Win32::{
    System::Threading::CREATE_NO_WINDOW,
    UI::WindowsAndMessaging::{
        MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    },
};

const PARENT_ID: &str = "SOUNDBRIDGE_TEST_REDIRECTION_PARENT";
const TEST: &str = "host::tests::two_processes_forward_arguments_and_wake_the_primary";

#[test]
fn two_processes_forward_arguments_and_wake_the_primary() -> io::Result<()> {
    let parent_id = env::var(PARENT_ID).ok();
    let id = parent_id
        .clone()
        .unwrap_or_else(|| process::id().to_string());
    let class_name = format!("SoundBridge.Tests.Window.{id}");
    let mutex_name = format!(r"Local\SoundBridge.Tests.Mutex.{id}");
    let expected: Vec<String> = ["--connect", "小米 \"Phone\" 🎧", "--disconnect", ""]
        .into_iter()
        .map(str::to_owned)
        .collect();

    if parent_id.is_some() {
        // SAFETY: the parent owns the hidden test window and keeps it alive until we exit.
        let hwnd = unsafe { FindWindowW(&HSTRING::from(class_name.as_str()), None)? };
        verify_malformed_packet_rejected(hwnd)?;
        assert!(
            Host::acquire_or_forward_named(&expected, &class_name, &mutex_name)?.is_none(),
            "the second process must forward to the existing window"
        );
        return Ok(());
    }

    let host = Host::acquire_or_forward_named(&[], &class_name, &mutex_name)?
        .expect("the first process should own the test window");
    let mut child = Command::new(env::current_exe()?)
        .args(["--exact", TEST, "--nocapture"])
        .env(PARENT_ID, id)
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut woken = false;
    loop {
        // SAFETY: the test window belongs to this thread. PeekMessage dispatches incoming
        // synchronous sends; WM_NULL must arrive separately as a posted message.
        unsafe {
            MsgWaitForMultipleObjectsEx(None, 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            let mut msg = MSG::default();
            if PeekMessageW(&mut msg, Some(host.hwnd()), 0, 0, PM_REMOVE).as_bool() {
                woken |= msg.message == WM_NULL;
            }
        }
        if child.try_wait()?.is_some() && woken {
            break;
        }
        if Instant::now() >= deadline {
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            break;
        }
    }
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "secondary invocation failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(woken, "accepted activation must post a wakeup");
    let activations: Vec<_> = take_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Activate(args) => Some(args),
            _ => None,
        })
        .collect();
    assert_eq!(
        activations,
        [expected],
        "only the valid argument vector should be delivered"
    );
    Ok(())
}

fn verify_malformed_packet_rejected(hwnd: HWND) -> io::Result<()> {
    let invalid = b"bad";
    let packet = COPYDATASTRUCT {
        dwData: COPYDATA_ID,
        cbData: invalid.len() as u32,
        lpData: invalid.as_ptr().cast_mut().cast(),
    };
    let mut accepted = 1;
    // SAFETY: USER32 marshals the header and buffer, both live until the synchronous send returns.
    let delivered = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&raw const packet as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut accepted),
        )
    };
    if delivered.0 == 0 {
        return Err(io::Error::last_os_error());
    }
    assert_eq!(accepted, 0, "malformed JSON must be rejected");
    Ok(())
}

#[test]
#[ignore = "requires a Windows desktop session with the Bluetooth audio playback API"]
fn background_app_persists_session_on_redirected_exit() -> io::Result<()> {
    use crate::{
        Apartment,
        app::App,
        settings::{self, Settings},
    };
    use std::{fs, path::PathBuf};

    const MARKER: &str = "SOUNDBRIDGE_DESKTOP_SMOKE_ID";
    const NAME: &str = "host::tests::background_app_persists_session_on_redirected_exit";
    let child_id = env::var(MARKER).ok();
    let id = match &child_id {
        Some(id) => id.clone(),
        None => format!("{:?}", windows::core::GUID::new()?),
    };
    let root = env::temp_dir().join(format!("SoundBridge-Smoke-{id}"));
    let folder = root.join("SoundBridge");
    let class = format!("SoundBridge.Tests.Desktop.{id}");
    let mutex = format!(r"Local\SoundBridge.Tests.Desktop.{id}");

    if child_id.is_some() {
        assert_eq!(
            settings::data_folder()?,
            folder,
            "smoke test must use the temporary profile"
        );
        let host =
            Host::acquire_or_forward_named(&[], &class, &mutex)?.expect("test owns the window");
        let _apartment = Apartment::enter()?;
        let defaults = Settings {
            // A stale entry distinguishes the first-run save from the final session snapshot.
            restore_last_session: false,
            last_session_devices: vec!["smoke-test-offline".into()],
            ..Settings::default()
        };
        return App::from_settings(host.hwnd(), folder, defaults, None)?
            .run(vec!["--background".into()]);
    }

    struct DesktopTestExecutable(PathBuf);
    impl Drop for DesktopTestExecutable {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    // The test runner places its binaries in a build subdirectory. A self-contained
    // WinUI process has to start beside the SDK DLLs staged at the profile root.
    let executable = env::current_exe()?;
    let runtime = executable
        .ancestors()
        .skip(1)
        .find(|folder| folder.join("Microsoft.ui.xaml.dll").is_file())
        .ok_or_else(|| io::Error::other("could not find the staged Windows App Runtime"))?;
    let test_executable = DesktopTestExecutable(runtime.join(format!("SoundBridge-test-{id}.exe")));
    fs::copy(executable, &test_executable.0)?;
    fs::create_dir(&root)?;
    let mut child = Command::new(&test_executable.0)
        .args(["--ignored", "--exact", NAME, "--nocapture"])
        .env(MARKER, id)
        .env("LOCALAPPDATA", &root)
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut sent = false;
    let mut delivered = Ok(());
    while child.try_wait()?.is_none() && Instant::now() < deadline {
        if !sent && folder.join("settings.json").is_file() {
            let first = Settings::load(&folder);
            if first.first_run_completed && first.last_session_devices == ["smoke-test-offline"] {
                sent = true;
                delivered = Host::acquire_or_forward_named(&["--exit".into()], &class, &mutex)
                    .and_then(|host| {
                        if host.is_none() {
                            Ok(())
                        } else {
                            Err(io::Error::other("test lost its primary instance"))
                        }
                    });
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    if child.try_wait()?.is_none() {
        child.kill()?;
    }
    let output = child.wait_with_output()?;
    let saved = Settings::load(&folder);
    fs::remove_dir_all(&root)?;
    assert!(
        output.status.success(),
        "background app failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    delivered?;
    assert!(
        sent,
        "the primary should accept a redirected exit after its first save"
    );
    assert!(
        saved.first_run_completed && saved.last_session_devices.is_empty(),
        "shutdown must persist the live session and first-run completion"
    );
    Ok(())
}
