//! Starting the tray app at login: a value under the current user's
//! `Software\Microsoft\Windows\CurrentVersion\Run` key, as Settings > Apps > Startup lists.

use std::path::PathBuf;

pub const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
pub const VALUE: &str = "xs-mount";
pub const TRAY_EXE: &str = "xs-mount-tray.exe";

/// The tray app: beside the running program.
pub fn tray_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?;
    let tray = exe.with_file_name(TRAY_EXE);
    if tray.is_file() {
        Ok(tray)
    } else {
        Err(format!("{} is missing", tray.display()))
    }
}

/// What runs at login, if anything.
pub fn registered() -> Option<String> {
    #[cfg(windows)]
    {
        crate::win::registry_text(RUN_KEY, VALUE)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Start the tray app at login, or stop doing so.
pub fn set(on: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        if on {
            let tray = tray_exe()?;
            crate::win::set_registry_text(RUN_KEY, VALUE, &format!("\"{}\"", tray.display()))
        } else {
            crate::win::delete_registry_value(RUN_KEY, VALUE)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = on;
        Err("starting at login is for Windows".into())
    }
}
