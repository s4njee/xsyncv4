//! One mount's settings, from the settings file and the command line alike: both name
//! them by the same keys (`cache-size`, `pins`...) and set them through [`MountSpec::apply`].

use std::path::PathBuf;

use crate::config::Value;
use crate::volume::Options;

#[derive(Debug, Clone)]
pub struct MountSpec {
    /// Shown in the tray menu and the log; chosen from the target if not given.
    pub name: String,
    /// `HOST:ROOT`.
    pub target: String,
    /// `R:`, or an empty folder; `None` for the next free drive letter.
    pub drive: Option<String>,
    pub rsh: Option<String>,
    pub server_cmd: String,
    pub options: Options,
    /// The cache folder itself, or a folder holding one per target.
    pub cache_dir: Option<PathBuf>,
    pub cache_base: Option<PathBuf>,
    pub cache_size: u64,
    pub refresh_seconds: u64,
    pub timeout: u64,
    /// A local disk device rather than a network drive.
    pub disk: bool,
    pub cache_seconds: u32,
}

impl Default for MountSpec {
    fn default() -> Self {
        MountSpec {
            name: String::new(),
            target: String::new(),
            drive: None,
            rsh: None,
            server_cmd: xs_fs::target::DEFAULT_SERVER.to_string(),
            options: Options::default(),
            cache_dir: None,
            cache_base: None,
            cache_size: 20 << 30,
            refresh_seconds: 300,
            timeout: 30,
            disk: false,
            cache_seconds: 60,
        }
    }
}

/// A count with an optional K, M, G or T suffix (powers of 1024).
pub fn parse_size(text: &str) -> Option<u64> {
    let upper = text.trim().to_ascii_uppercase();
    let (digits, shift) = match upper.chars().last()? {
        'K' => (&upper[..upper.len() - 1], 10),
        'M' => (&upper[..upper.len() - 1], 20),
        'G' => (&upper[..upper.len() - 1], 30),
        'T' => (&upper[..upper.len() - 1], 40),
        _ => (&upper[..], 0),
    };
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}

/// A size for people: `772 KiB`, `3.2 GiB`, `14 TiB`.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    match unit {
        0 => format!("{bytes} bytes"),
        _ if value < 10.0 => format!("{value:.1} {}", UNITS[unit]),
        _ => format!("{value:.0} {}", UNITS[unit]),
    }
}

/// `1 file`, `903 files`.
pub fn count(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// `R:` (any letter) or a folder path; not a target.
pub fn is_drive_letter(text: &str) -> bool {
    matches!(text.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

/// A name for a target: its root's last folder, else its host.
pub fn name_for(target: &str) -> String {
    let (host, root) = xs_fs::target::split_target(target);
    let last = root.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let name = if last.is_empty() || last == "." { host.unwrap_or("xs") } else { last };
    name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect()
}

/// The folder, under `base`, for one target's cache.
fn cache_folder(target: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in target.bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    let readable: String = target.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(40).collect();
    format!("{readable}-{:08x}", hash as u32)
}

/// Where caches go by default: `%LOCALAPPDATA%\xs-mount\cache` on Windows, else
/// `$XDG_CACHE_HOME/xs-mount` or `~/.cache/xs-mount`.
pub fn default_cache_base() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("xs-mount").join("cache"))
    } else {
        match std::env::var_os("XDG_CACHE_HOME") {
            Some(dir) => Some(PathBuf::from(dir).join("xs-mount")),
            None => Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache").join("xs-mount")),
        }
    }
}

fn text(key: &str, value: &Value) -> Result<String, String> {
    match value {
        Value::Text(text) => Ok(text.clone()),
        Value::Number(number) => Ok(number.to_string()),
        _ => Err(format!("{key} takes text")),
    }
}

fn number(key: &str, value: &Value) -> Result<u64, String> {
    match value {
        Value::Number(number) => u64::try_from(*number).map_err(|_| format!("{key} cannot be negative")),
        Value::Text(text) => parse_size(text).ok_or(format!("{key}: not a number: {text}")),
        _ => Err(format!("{key} takes a number")),
    }
}

fn flag(key: &str, value: &Value) -> Result<bool, String> {
    match value {
        Value::Bool(on) => Ok(*on),
        _ => Err(format!("{key} takes true or false")),
    }
}

fn pin(text: &str) -> Vec<u8> {
    text.trim_matches(['/', '\\']).replace('\\', "/").into_bytes()
}

impl MountSpec {
    /// Set one setting by its key. `pin` adds a pinned folder; `pins` replaces them.
    pub fn apply(&mut self, key: &str, value: &Value) -> Result<(), String> {
        match key {
            "name" => self.name = text(key, value)?,
            "target" => self.target = text(key, value)?,
            "drive" => {
                let drive = text(key, value)?;
                if drive.len() < 2 || (drive.len() == 2 && !is_drive_letter(&drive)) {
                    return Err(format!("drive takes a letter and a colon, such as \"R:\", or a folder; not {drive:?}"));
                }
                self.drive = Some(if is_drive_letter(&drive) { drive.to_ascii_uppercase() } else { drive });
            }
            "rsh" => self.rsh = Some(text(key, value)?),
            "server-cmd" => self.server_cmd = text(key, value)?,
            "cache-dir" => self.cache_base = Some(text(key, value)?.into()),
            "cache-size" => self.cache_size = number(key, value)?,
            "memory-cache" => self.options.memory_cache = number(key, value)?,
            "read-ahead" => self.options.read_ahead = number(key, value)?,
            "refresh-seconds" => self.refresh_seconds = number(key, value)?,
            "timeout" => match number(key, value)? {
                0 => return Err("timeout must be at least 1".into()),
                seconds => self.timeout = seconds,
            },
            "cache-seconds" => {
                self.cache_seconds = u32::try_from(number(key, value)?).map_err(|_| "cache-seconds is too large")?
            }
            "hide-dot-files" => self.options.hide_dot_files = flag(key, value)?,
            "disk" => self.disk = flag(key, value)?,
            "pin" => self.options.pins.push(pin(&text(key, value)?)),
            "pins" => match value {
                Value::List(items) => {
                    self.options.pins = items.iter().map(|item| text(key, item).map(|t| pin(&t))).collect::<Result<_, _>>()?
                }
                _ => return Err("pins takes a list, such as [\"PS2\", \"Wii\"]".into()),
            },
            _ => return Err(format!("unknown setting {key}")),
        }
        Ok(())
    }

    /// The cache folder: as given, else a folder for this target under the cache base.
    /// `None` with no disk cache, or nowhere to put one.
    pub fn cache_dir(&self) -> Option<PathBuf> {
        if self.cache_size == 0 {
            return None;
        }
        if let Some(dir) = &self.cache_dir {
            return Some(dir.clone());
        }
        Some(self.cache_base.clone().or_else(default_cache_base)?.join(cache_folder(&self.target)))
    }

    /// The volume options with the disk cache filled in.
    pub fn volume_options(&self) -> Options {
        let mut options = self.options.clone();
        options.disk_cache = self.cache_dir().map(|dir| (dir, self.cache_size));
        options
    }

    /// `R:  roms` or `roms`, for menus and messages.
    pub fn title(&self) -> String {
        match &self.drive {
            Some(drive) => format!("{drive}  {}", self.name),
            None => self.name.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(format_size(512), "512 bytes");
        assert_eq!(format_size(790_528), "772 KiB");
        assert_eq!(format_size(3_435_973_837), "3.2 GiB");
        assert_eq!(format_size(5_600_000_000_000), "5.1 TiB");
        assert_eq!((count(1, "file"), count(0, "file")), ("1 file".into(), "0 files".into()));
        assert_eq!(parse_size("256m"), Some(256 << 20));
        assert_eq!(parse_size("2T"), Some(2 << 40));
        assert_eq!(parse_size("0"), Some(0));
        assert_eq!(parse_size("lots"), None);
        assert_eq!(parse_size("99999999999T"), None);
    }

    #[test]
    fn names_and_cache_folders() {
        assert_eq!(name_for("raid:/mnt/raid6/roms/"), "roms");
        assert_eq!(name_for("raid:"), "raid");
        assert_eq!(name_for("raid:my games"), "my_games");
        let mut spec = MountSpec { target: "raid:/mnt/raid6/roms".into(), ..MountSpec::default() };
        spec.cache_base = Some("/c".into());
        let a = spec.cache_dir().unwrap();
        assert!(a.starts_with("/c") && a.file_name().unwrap().to_string_lossy().starts_with("raid__mnt_raid6_roms-"), "{a:?}");
        spec.target = "raid:/mnt/raid6/other".into();
        assert_ne!(spec.cache_dir().unwrap(), a);
        spec.cache_dir = Some("/exact".into());
        assert_eq!(spec.cache_dir().unwrap(), PathBuf::from("/exact"));
        spec.cache_size = 0;
        assert_eq!(spec.cache_dir(), None);
        assert_eq!(spec.volume_options().disk_cache, None);
    }

    #[test]
    fn settings_check_their_values() {
        let mut spec = MountSpec::default();
        spec.apply("drive", &Value::Text("r:".into())).unwrap();
        assert_eq!(spec.drive.as_deref(), Some("R:"));
        spec.apply("drive", &Value::Text("C:\\mnt\\roms".into())).unwrap();
        assert!(spec.apply("drive", &Value::Text("1:".into())).is_err());
        assert!(spec.apply("timeout", &Value::Number(0)).is_err());
        assert!(spec.apply("cache-size", &Value::Number(-1)).is_err());
        assert!(spec.apply("disk", &Value::Text("yes".into())).is_err());
        spec.apply("pin", &Value::Text("\\PS2\\".into())).unwrap();
        spec.apply("pin", &Value::Text("wii/Games/".into())).unwrap();
        assert_eq!(spec.options.pins, [b"PS2".to_vec(), b"wii/Games".to_vec()]);
        spec.apply("pins", &Value::List(vec![Value::Text("GC".into())])).unwrap();
        assert_eq!(spec.options.pins, [b"GC".to_vec()]);
        assert!(spec.apply("pins", &Value::Text("GC".into())).is_err());
    }
}
