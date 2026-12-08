//! `xs-mount-tray`: the mounts in the settings file, kept from the notification area.
//! A Windows GUI program, so no console window opens at login.

#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    std::process::exit(xs_mount::tray::main());
    #[cfg(not(windows))]
    {
        eprintln!("xs-mount-tray is the Windows tray app; on this system use xs-mount --list, --fill or --diagnose");
        std::process::exit(1);
    }
}
