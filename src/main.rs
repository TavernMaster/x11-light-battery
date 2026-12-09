#![cfg_attr(windows, windows_subsystem = "windows")]

mod ajazz;
mod app;
#[cfg(windows)]
mod bluetooth;
#[cfg(target_os = "linux")]
#[path = "bluetooth_linux.rs"]
mod bluetooth;
mod calibration;
mod discovery;
mod protocol;
mod receiver;
mod state;
mod tray;

use std::{process::ExitCode, time::Duration};

use anyhow::Result;
use protocol::{Battery, Light};

trait Mouse: Send {
    fn next_battery(&mut self, timeout: Duration) -> Result<Option<Battery>>;
    fn supports_lighting(&self) -> bool {
        true
    }
    fn read_light(&self) -> Result<Light>;
    fn write_light(&self, light: Light) -> Result<()>;
}

fn main() -> ExitCode {
    match app::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            #[cfg(windows)]
            if std::env::args_os().len() == 1 {
                tray::show_error(&format!("{error:#}"));
            }
            ExitCode::FAILURE
        }
    }
}
