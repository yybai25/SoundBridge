#![windows_subsystem = "windows"]

mod app;
mod audio;
mod command_line;
mod host;
mod log;
mod settings;
mod shell;
mod strings;
mod ui;

use std::{env, io, process::ExitCode};
use windows::{
    Win32::{
        System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize},
        UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
    },
    core::{HSTRING, w},
};

struct Apartment;

impl Apartment {
    fn enter() -> windows::core::Result<Self> {
        // SAFETY: The application owns this thread's apartment and runs a message loop.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: The matching initialize succeeded on this thread. COM users have been dropped.
        unsafe { RoUninitialize() };
    }
}

fn report_error(text: &str) {
    // SAFETY: Both strings are valid for the duration of the modal call.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("SoundBridge"),
            MB_OK | MB_ICONERROR,
        )
    };
}

fn run(args: &[String]) -> io::Result<()> {
    let Some(host) = host::Host::acquire_or_forward(args)? else {
        return Ok(());
    };
    let _apartment = Apartment::enter()?;
    if !audio::supported() {
        report_error(strings::get("Unsupported_Body"));
        return Ok(());
    }
    let mut app = app::App::new(host.hwnd())?;
    app.activate(args, false);
    app.run()
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    if args
        .first()
        .is_some_and(|s| s.eq_ignore_ascii_case("--toast-uri"))
    {
        if !matches!(&args[..], [_, uri] if shell::toast_activation(uri).is_some()) {
            return ExitCode::FAILURE;
        }
    } else if let Some(mode) = args
        .iter()
        .position(|s| s.eq_ignore_ascii_case("--absolute-volume"))
        .and_then(|index| args.get(index + 1))
    {
        return if audio::apply_absolute_volume(&mode.to_ascii_lowercase()) == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::write(&format!("Application error: {error}"));
            report_error(&error.to_string());
            ExitCode::FAILURE
        }
    }
}
