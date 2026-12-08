//! The tray app (`xs-mount-tray.exe`): makes every mount in the settings file, keeps
//! trying those that cannot start yet (the network may come up after login), and shows
//! them in the notification area. The icon's light is the worst state of any mount; its
//! menu lists each mount's state, cache and pins, opens the drives, the settings and the
//! log, and turns starting at login on and off. Balloons say when a server is lost and
//! when it is back.
//!
//! Plain Win32 through a hidden window: the window procedure runs on the one UI thread, and
//! the mounts run on their own threads, which the UI reads every two seconds.

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::app::{Health, Report, Running};
use crate::config::{self, Config};
use crate::win::{wide_z, MB_ICONERROR, MB_ICONINFORMATION, MB_OK};
use crate::{icon, log, login};

type Hwnd = *mut c_void;
type Handle = *mut c_void;
type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

#[repr(C)]
struct WndClassExW {
    size: u32,
    style: u32,
    window_proc: Option<WndProc>,
    class_extra: i32,
    window_extra: i32,
    instance: Handle,
    icon: Handle,
    cursor: Handle,
    background: Handle,
    menu_name: *const u16,
    class_name: *const u16,
    small_icon: Handle,
}

#[repr(C)]
#[derive(Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    window: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    point: Point,
    private: u32,
}

#[repr(C)]
struct NotifyIconDataW {
    size: u32,
    window: Hwnd,
    id: u32,
    flags: u32,
    callback_message: u32,
    icon: Handle,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    timeout_or_version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: [u32; 4],
    balloon_icon: Handle,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<NotifyIconDataW>() == 976 && std::mem::size_of::<Msg>() == 48);

const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_NULL: u32 = 0x0000;
const WM_TIMER: u32 = 0x0113;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_APP: u32 = 0x8000;
const WM_TRAY: u32 = WM_APP + 1;

const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIF_MESSAGE: u32 = 0x01;
const NIF_ICON: u32 = 0x02;
const NIF_TIP: u32 = 0x04;
const NIF_INFO: u32 = 0x10;
const NIIF_INFO: u32 = 0x01;
const NIIF_WARNING: u32 = 0x02;

const MF_STRING: u32 = 0x0000;
const MF_GRAYED: u32 = 0x0001;
const MF_CHECKED: u32 = 0x0008;
const MF_SEPARATOR: u32 = 0x0800;
const TPM_RIGHTBUTTON: u32 = 0x0002;
const TPM_NONOTIFY: u32 = 0x0080;
const TPM_RETURNCMD: u32 = 0x0100;

const SM_CXSMICON: i32 = 49;
const ERROR_ALREADY_EXISTS: u32 = 183;

const TIMER_UPDATE: usize = 1;
const TIMER_QUIT: usize = 2;

const ID_EDIT: usize = 10;
const ID_RELOAD: usize = 11;
const ID_LOG: usize = 12;
const ID_LOGIN: usize = 13;
const ID_QUIT: usize = 14;
const ID_OPEN: usize = 100;

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(class: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Hwnd,
        menu: Handle,
        instance: Handle,
        param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
    fn GetMessageW(msg: *mut Msg, window: Hwnd, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostQuitMessage(code: i32);
    fn PostMessageW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> i32;
    fn DestroyWindow(window: Hwnd) -> i32;
    fn SetTimer(window: Hwnd, id: usize, millis: u32, function: *mut c_void) -> usize;
    fn CreatePopupMenu() -> Handle;
    fn AppendMenuW(menu: Handle, flags: u32, id: usize, text: *const u16) -> i32;
    fn TrackPopupMenu(menu: Handle, flags: u32, x: i32, y: i32, reserved: i32, window: Hwnd, rect: *const c_void) -> i32;
    fn DestroyMenu(menu: Handle) -> i32;
    fn SetForegroundWindow(window: Hwnd) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
    fn CreateIcon(instance: Handle, width: i32, height: i32, planes: u8, bits: u8, and: *const u8, xor: *const u8) -> Handle;
    fn DestroyIcon(icon: Handle) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(message: u32, data: *const NotifyIconDataW) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn CreateMutexW(attributes: *const c_void, owned: i32, name: *const u16) -> Handle;
    fn GetLastError() -> u32;
}

/// The "TaskbarCreated" message: Explorer (re)started, so the icon must be added again.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

/// Run `f` on the tray, unless it is already in use further up this thread's stack (a
/// message dispatched from inside a menu or dialog): then skip it.
fn with_tray<T>(f: impl FnOnce(&mut Tray) -> T) -> Option<T> {
    TRAY.with(|tray| tray.try_borrow_mut().ok().and_then(|mut tray| tray.as_mut().map(f)))
}

fn copy_into(target: &mut [u16], text: &str) {
    let units: Vec<u16> = text.encode_utf16().take(target.len() - 1).collect();
    target[..units.len()].copy_from_slice(&units);
    target[units.len()] = 0;
}

/// An icon from 0xAARRGGBB pixels, the transparent ones masked out.
fn make_icon(size: i32, pixels: &[u32]) -> Handle {
    let row = ((size + 15) / 16 * 2) as usize;
    let mut mask = vec![0u8; row * size as usize];
    for (at, pixel) in pixels.iter().enumerate() {
        if pixel >> 24 == 0 {
            let (y, x) = (at / size as usize, at % size as usize);
            mask[y * row + x / 8] |= 0x80 >> (x % 8);
        }
    }
    let colour: Vec<u8> = pixels.iter().flat_map(|pixel| pixel.to_le_bytes()).collect();
    // SAFETY: the masks are the sizes a `size` x `size` icon of these depths needs.
    unsafe { CreateIcon(GetModuleHandleW(ptr::null()), size, size, 1, 32, mask.as_ptr(), colour.as_ptr()) }
}

/// What a menu choice leads to, done once the tray is no longer borrowed (opening a
/// program or closing the window dispatches messages back to it).
enum Action {
    Nothing,
    Open(String, Option<&'static str>),
    Quit,
}

struct Tray {
    window: Hwnd,
    config_path: Option<PathBuf>,
    /// What is wrong with the settings file, if anything.
    settings_error: Option<String>,
    mounts: Vec<Running>,
    /// Each mount's health at the last update, for balloons on changes.
    last: Vec<Health>,
    shown: Option<Health>,
    icon: Handle,
    added: bool,
    ever_added: bool,
}

impl Tray {
    fn data(&self) -> NotifyIconDataW {
        NotifyIconDataW {
            size: std::mem::size_of::<NotifyIconDataW>() as u32,
            window: self.window,
            id: 1,
            flags: 0,
            callback_message: WM_TRAY,
            icon: self.icon,
            tip: [0; 128],
            state: 0,
            state_mask: 0,
            info: [0; 256],
            timeout_or_version: 0,
            info_title: [0; 64],
            info_flags: 0,
            guid: [0; 4],
            balloon_icon: ptr::null_mut(),
        }
    }

    /// Read the settings file and start its mounts.
    fn start_mounts(&mut self) {
        self.settings_error = None;
        let Some(path) = self.config_path.clone() else {
            self.settings_error = Some("no settings folder (%APPDATA% is not set)".into());
            return;
        };
        let config = match Config::load(&path) {
            Ok(Some(config)) => config,
            Ok(None) => {
                // The first run: write a commented example and open it.
                match config::create_template(&path) {
                    Ok(()) => {
                        let _ = crate::win::open(&path.display().to_string(), Some("notepad.exe"));
                        self.balloon("Add a mount to the settings", "Then choose Reload settings from this icon's menu.", false);
                    }
                    Err(error) => self.settings_error = Some(format!("cannot write {}: {error}", path.display())),
                }
                return;
            }
            Err(error) => {
                log::error(&error);
                self.balloon("The settings file has a mistake", &error, true);
                self.settings_error = Some(error);
                return;
            }
        };
        let mounter = crate::winfsp::mounter();
        self.mounts = config.mounts.into_iter().map(|spec| Running::start(spec, mounter.clone(), true)).collect();
        self.last = vec![Health::Starting; self.mounts.len()];
        log::info(format!("tray: started {} mounts from {}", self.mounts.len(), path.display()));
    }

    fn stop_mounts(&mut self) {
        for mount in self.mounts.drain(..) {
            mount.stop();
        }
        self.last.clear();
    }

    fn add_icon(&mut self) {
        if self.added {
            return;
        }
        let mut data = self.data();
        data.flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        copy_into(&mut data.tip, "xs-mount");
        // SAFETY: a fully initialised NOTIFYICONDATAW for our window.
        self.added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0;
        self.ever_added |= self.added;
        if self.added {
            self.shown = None;
        }
    }

    fn balloon(&self, title: &str, text: &str, warning: bool) {
        if !self.added {
            return;
        }
        let mut data = self.data();
        data.flags = NIF_INFO;
        copy_into(&mut data.info_title, title);
        copy_into(&mut data.info, text);
        data.info_flags = if warning { NIIF_WARNING } else { NIIF_INFO };
        // SAFETY: as in `add_icon`.
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    /// Bring the icon, its tooltip and balloons up to date with the mounts.
    fn update(&mut self) {
        self.add_icon();
        let reports: Vec<Report> = self.mounts.iter().map(Running::report).collect();
        for (at, report) in reports.iter().enumerate() {
            let before = std::mem::replace(&mut self.last[at], report.health);
            match (before, report.health) {
                (Health::Connected, Health::Reconnecting | Health::Offline) => self.balloon(
                    &format!("{}: lost the server", report.title()),
                    "Cached files stay readable. Reconnecting.",
                    true,
                ),
                (Health::Reconnecting | Health::Offline, Health::Connected) if report.mount_point.is_some() => {
                    self.balloon(&format!("{}: connected again", report.title()), "Every file is readable again.", false)
                }
                (Health::Starting, Health::Offline | Health::Failed) => {
                    self.balloon(&format!("{}: not mounted yet", report.name), &report.why, true)
                }
                _ => {}
            }
        }
        let worst = match (&self.settings_error, reports.iter().map(|report| report.health).max()) {
            (Some(_), _) => Health::Failed,
            (None, Some(worst)) => worst,
            (None, None) => Health::Offline,
        };
        let mut tip = String::from("xs-mount");
        for report in &reports {
            tip += &format!("\n{}: {}", report.title(), report.state());
        }
        if let Some(error) = &self.settings_error {
            tip += &format!("\n{error}");
        }
        if reports.is_empty() && self.settings_error.is_none() {
            tip += "\nno mounts in the settings";
        }
        let mut data = self.data();
        data.flags = NIF_TIP;
        copy_into(&mut data.tip, &tip);
        if self.shown != Some(worst) {
            // SAFETY: no arguments.
            let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64);
            let icon = make_icon(size, &icon::draw(size as u32, icon::status_color(worst)));
            if !icon.is_null() {
                let old = std::mem::replace(&mut self.icon, icon);
                data.icon = icon;
                data.flags |= NIF_ICON;
                self.shown = Some(worst);
                if !old.is_null() {
                    // SAFETY: an icon we made and no longer show once the modify below is done.
                    unsafe { DestroyIcon(old) };
                }
            }
        }
        // SAFETY: as in `add_icon`.
        if self.added && unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } == 0 {
            // Explorer went away; add the icon again on the next update.
            self.added = false;
        }
    }

    /// The menu, as (flags, id, text) items.
    fn menu_items(&self) -> Vec<(u32, usize, String)> {
        let mut items = Vec::new();
        for (at, mount) in self.mounts.iter().enumerate() {
            let report = mount.report();
            items.push((MF_STRING | MF_GRAYED, 0, format!("{} \u{2014} {}", report.title(), report.state())));
            if let Some(detail) = report.detail() {
                items.push((MF_STRING | MF_GRAYED, 0, format!("    {detail}")));
            }
            if let Some(point) = &report.mount_point {
                items.push((MF_STRING, ID_OPEN + at, format!("Open {point}")));
            }
            items.push((MF_SEPARATOR, 0, String::new()));
        }
        if let Some(error) = &self.settings_error {
            items.push((MF_STRING | MF_GRAYED, 0, error.lines().next().unwrap_or_default().to_string()));
            items.push((MF_SEPARATOR, 0, String::new()));
        } else if self.mounts.is_empty() {
            items.push((MF_STRING | MF_GRAYED, 0, "No mounts yet: add one in the settings".into()));
            items.push((MF_SEPARATOR, 0, String::new()));
        }
        items.push((MF_STRING, ID_EDIT, "Edit settings".into()));
        items.push((MF_STRING, ID_RELOAD, "Reload settings".into()));
        items.push((MF_STRING, ID_LOG, "Open log".into()));
        let at_login = if login::registered().is_some() { MF_CHECKED } else { 0 };
        items.push((MF_STRING | at_login, ID_LOGIN, "Start at login".into()));
        items.push((MF_SEPARATOR, 0, String::new()));
        items.push((MF_STRING, ID_QUIT, "Unmount and quit".into()));
        items
    }

    fn command(&mut self, id: usize) -> Action {
        match id {
            ID_EDIT => match &self.config_path {
                Some(path) => {
                    if let Err(error) = config::create_template(path) {
                        self.balloon("Cannot write the settings file", &error.to_string(), true);
                        return Action::Nothing;
                    }
                    Action::Open(path.display().to_string(), Some("notepad.exe"))
                }
                None => Action::Nothing,
            },
            ID_RELOAD => {
                self.stop_mounts();
                self.start_mounts();
                self.update();
                Action::Nothing
            }
            ID_LOG => match log::path() {
                Some(path) => Action::Open(path.display().to_string(), Some("notepad.exe")),
                None => Action::Nothing,
            },
            ID_LOGIN => {
                if let Err(error) = login::set(login::registered().is_none()) {
                    self.balloon("Cannot change starting at login", &error, true);
                }
                Action::Nothing
            }
            ID_QUIT => Action::Quit,
            id if id >= ID_OPEN => match self.mounts.get(id - ID_OPEN).and_then(Running::mount_point) {
                Some(point) => Action::Open(format!("{point}\\"), None),
                None => Action::Nothing,
            },
            _ => Action::Nothing,
        }
    }

    fn shutdown(&mut self) {
        self.stop_mounts();
        if self.added {
            let data = self.data();
            // SAFETY: as in `add_icon`.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            self.added = false;
        }
        if !self.icon.is_null() {
            // SAFETY: an icon we made, no longer shown.
            unsafe { DestroyIcon(self.icon) };
            self.icon = ptr::null_mut();
        }
        log::info("tray: quit");
    }
}

fn show_menu(window: Hwnd) {
    let Some(items) = with_tray(|tray| tray.menu_items()) else { return };
    // SAFETY: a menu we create, fill with NUL-terminated strings, show and destroy; the
    // window is ours. Setting it to the foreground first lets the menu close when the
    // user clicks elsewhere, and the posted null message is the documented companion.
    let chosen = unsafe {
        let menu = CreatePopupMenu();
        for (flags, id, text) in &items {
            AppendMenuW(menu, *flags, *id, wide_z(&text.replace('&', "&&")).as_ptr());
        }
        let mut point = Point::default();
        GetCursorPos(&mut point);
        SetForegroundWindow(window);
        let chosen =
            TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, point.x, point.y, 0, window, ptr::null());
        PostMessageW(window, WM_NULL, 0, 0);
        DestroyMenu(menu);
        chosen
    };
    if chosen <= 0 {
        return;
    }
    match with_tray(|tray| tray.command(chosen as usize)) {
        Some(Action::Open(target, program)) => {
            if let Err(error) = crate::win::open(&target, program) {
                log::warn(format!("tray: {error}"));
            }
        }
        Some(Action::Quit) => {
            // SAFETY: our window.
            unsafe { DestroyWindow(window) };
        }
        Some(Action::Nothing) | None => {}
    }
}

unsafe extern "system" fn window_proc(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize {
    match message {
        WM_TRAY => {
            let event = (lparam as u32) & 0xffff;
            if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
                show_menu(window);
            }
            0
        }
        WM_TIMER if wparam == TIMER_UPDATE => {
            with_tray(Tray::update);
            0
        }
        WM_TIMER if wparam == TIMER_QUIT => {
            DestroyWindow(window);
            0
        }
        WM_CLOSE => {
            DestroyWindow(window);
            0
        }
        WM_DESTROY => {
            with_tray(Tray::shutdown);
            PostQuitMessage(0);
            0
        }
        _ if message != 0 && message == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            with_tray(|tray| {
                tray.added = false;
                tray.update();
            });
            0
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

const USAGE: &str = "usage: xs-mount-tray [--config FILE] [--quit-after SECONDS]";

/// The tray app's `main`; returns the exit code.
pub fn main() -> i32 {
    let mut config_path = config::default_path();
    let mut quit_after = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next()) {
            ("--config", Some(path)) => config_path = Some(path.into()),
            ("--quit-after", Some(seconds)) if seconds.parse::<u32>().is_ok() => quit_after = seconds.parse::<u32>().ok(),
            _ => {
                crate::win::message_box(USAGE, MB_OK | MB_ICONINFORMATION);
                return 1;
            }
        }
    }
    // SAFETY: a named mutex, held until the process ends.
    unsafe {
        CreateMutexW(ptr::null(), 0, wide_z("Local\\xs-mount-tray").as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS && quit_after.is_none() {
            crate::win::message_box(
                "xs-mount is already running: its icon is in the notification area.",
                MB_OK | MB_ICONINFORMATION,
            );
            return 0;
        }
    }
    let log_path = log::default_path();
    let _ = log::init(log_path, false);
    log::info(format!("tray: xs-mount {} starting", env!("CARGO_PKG_VERSION")));

    // SAFETY: registering a class and creating a hidden top-level window (top-level so it
    // receives the TaskbarCreated broadcast), with static NUL-terminated names.
    let window = unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let class_name = wide_z("xs-mount-tray");
        let class = WndClassExW {
            size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            window_proc: Some(window_proc),
            class_extra: 0,
            window_extra: 0,
            instance,
            icon: ptr::null_mut(),
            cursor: ptr::null_mut(),
            background: ptr::null_mut(),
            menu_name: ptr::null(),
            class_name: class_name.as_ptr(),
            small_icon: ptr::null_mut(),
        };
        RegisterClassExW(&class);
        TASKBAR_CREATED.store(RegisterWindowMessageW(wide_z("TaskbarCreated").as_ptr()), Ordering::Relaxed);
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide_z("xs-mount").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null_mut(),
        )
    };
    if window.is_null() {
        log::error("tray: cannot create its window");
        crate::win::message_box("xs-mount could not create its window.", MB_OK | MB_ICONERROR);
        return 1;
    }

    let mut tray = Tray {
        window,
        config_path,
        settings_error: None,
        mounts: Vec::new(),
        last: Vec::new(),
        shown: None,
        icon: ptr::null_mut(),
        added: false,
        ever_added: false,
    };
    tray.start_mounts();
    tray.update();
    TRAY.with(|cell| *cell.borrow_mut() = Some(tray));

    // SAFETY: timers on our window, and the standard message loop.
    unsafe {
        SetTimer(window, TIMER_UPDATE, 2000, ptr::null_mut());
        if let Some(seconds) = quit_after {
            SetTimer(window, TIMER_QUIT, seconds.saturating_mul(1000), ptr::null_mut());
        }
        let mut msg: Msg = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let ever_added = TRAY.with(|cell| cell.borrow_mut().take().map(|tray| tray.ever_added)).unwrap_or(false);
    if quit_after.is_some() && !ever_added {
        // For the CI check: the icon never appeared.
        return 2;
    }
    0
}
