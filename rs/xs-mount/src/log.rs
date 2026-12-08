//! The log: what happened to each mount, with times, in a file kept beside the cache
//! (`%LOCALAPPDATA%\xs-mount\xs-mount.log`), and on standard error when run from a console.
//! The file is started again at 10 MiB, keeping the previous one as `xs-mount.log.1`.

use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const ROTATE_AT: u64 = 10 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn word(self) -> &'static str {
        match self {
            Level::Info => "info ",
            Level::Warn => "warn ",
            Level::Error => "error",
        }
    }
}

struct Logger {
    path: Option<PathBuf>,
    file: Option<File>,
    written: u64,
    echo: bool,
}

static LOGGER: Mutex<Option<Logger>> = Mutex::new(None);

/// Where the log goes by default: `%LOCALAPPDATA%\xs-mount\xs-mount.log` on Windows, else
/// `$XDG_STATE_HOME/xs-mount/xs-mount.log` or `~/.local/state/xs-mount/xs-mount.log`.
pub fn default_path() -> Option<PathBuf> {
    let dir = if cfg!(windows) {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("xs-mount")
    } else {
        match std::env::var_os("XDG_STATE_HOME") {
            Some(dir) => PathBuf::from(dir).join("xs-mount"),
            None => PathBuf::from(std::env::var_os("HOME")?).join(".local").join("state").join("xs-mount"),
        }
    };
    Some(dir.join("xs-mount.log"))
}

/// Log to `path` (if any), and to standard error if `echo`. Until this is called, messages
/// go to standard error only.
pub fn init(path: Option<PathBuf>, echo: bool) -> std::io::Result<()> {
    let mut logger = Logger { path: None, file: None, written: 0, echo };
    if let Some(path) = path {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        logger.written = file.metadata().map(|m| m.len()).unwrap_or(0);
        logger.file = Some(file);
        logger.path = Some(path);
    }
    *LOGGER.lock().unwrap_or_else(|e| e.into_inner()) = Some(logger);
    Ok(())
}

/// The file being logged to.
pub fn path() -> Option<PathBuf> {
    LOGGER.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|logger| logger.path.clone())
}

pub fn info(message: impl Display) {
    write(Level::Info, &message.to_string());
}

pub fn warn(message: impl Display) {
    write(Level::Warn, &message.to_string());
}

pub fn error(message: impl Display) {
    write(Level::Error, &message.to_string());
}

pub fn write(level: Level, message: &str) {
    let mut guard = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(logger) = guard.as_mut() else {
        eprintln!("{message}");
        return;
    };
    if logger.echo {
        eprintln!("{message}");
    }
    let Some(file) = logger.file.as_mut() else { return };
    let line = format!("{} {} {message}\n", timestamp(), level.word());
    if file.write_all(line.as_bytes()).is_ok() {
        logger.written += line.len() as u64;
    }
    if logger.written >= ROTATE_AT {
        if let Some(path) = logger.path.clone() {
            let old = rotated(&path);
            logger.file = None;
            let _ = std::fs::rename(&path, &old);
            logger.file = OpenOptions::new().create(true).append(true).open(&path).ok();
            logger.written = 0;
        }
    }
}

fn rotated(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".1");
    path.with_file_name(name)
}

/// The last `count` warnings and errors in the log at `path`, oldest first.
pub fn recent_problems(path: &Path, count: usize) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let mut found: Vec<String> = text
        .lines()
        .rev()
        .filter(|line| line.contains(" warn  ") || line.contains(" error "))
        .take(count)
        .map(str::to_string)
        .collect();
    found.reverse();
    found
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// `2026-12-08 14:03:09.250` in local time on Windows; UTC, marked `Z`, elsewhere.
pub fn timestamp() -> String {
    #[cfg(windows)]
    {
        let t = crate::win::local_time();
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}", t.year, t.month, t.day, t.hour, t.minute, t.second, t.milliseconds)
    }
    #[cfg(not(windows))]
    {
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        utc(since.as_millis() as i64)
    }
}

/// Milliseconds since 1970 as a UTC time.
pub fn utc(millis: i64) -> String {
    let (seconds, millis) = (millis.div_euclid(1000), millis.rem_euclid(1000));
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let (year, month, day) = civil(days);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{millis:03}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_times() {
        assert_eq!(utc(0), "1970-01-01 00:00:00.000Z");
        assert_eq!(utc(951_782_400_000), "2000-02-29 00:00:00.000Z");
        assert_eq!(utc(1_796_738_589_250), "2026-12-08 14:03:09.250Z");
    }

    #[test]
    fn problems_are_found_newest_last() {
        let path = std::env::temp_dir().join(format!("xs-mount-log-{}.log", std::process::id()));
        std::fs::write(
            &path,
            "t info  roms: mounted\nt warn  roms: lost the server\nt info  roms: back\nt error roms: refresh failed\n",
        )
        .unwrap();
        assert_eq!(recent_problems(&path, 5), ["t warn  roms: lost the server", "t error roms: refresh failed"]);
        assert_eq!(recent_problems(&path, 1), ["t error roms: refresh failed"]);
        std::fs::remove_file(&path).unwrap();
        assert!(recent_problems(&path, 1).is_empty());
        assert_eq!(rotated(Path::new("/x/xs-mount.log")), PathBuf::from("/x/xs-mount.log.1"));
    }
}
