//! The settings file: the mounts to make, and how.
//!
//! It is a small subset of TOML: `key = value` lines, `#` comments, and one `[[mount]]`
//! table per drive. Keys above the first `[[mount]]` apply to every mount; a mount's own
//! keys win. Values are strings (`"..."` with escapes, or `'...'` taken literally, which
//! suits Windows paths), whole numbers, `true`/`false`, and lists of those in `[...]`.
//! The keys are the long command-line options without their dashes (`cache-size`), plus
//! `name`, `target`, `drive` and `pins`.

use std::path::{Path, PathBuf};

use crate::settings::MountSpec;

/// A value in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Text(String),
    Number(i64),
    Bool(bool),
    List(Vec<Value>),
}

/// One `key = value` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    pub key: String,
    pub value: Value,
    pub line: usize,
}

/// The file, read.
#[derive(Debug, Clone)]
pub struct Config {
    pub path: PathBuf,
    /// The settings above the first mount, applied to a default [`MountSpec`]: the base of
    /// every mount, including one named on the command line.
    pub base: MountSpec,
    pub mounts: Vec<MountSpec>,
}

/// What a new settings file holds: everything commented out, as a guide.
pub const TEMPLATE: &str = r#"# xs-mount settings.
#
# Each [[mount]] below is a drive. Settings above the first [[mount]] apply to every
# mount; a mount's own settings win. After editing, choose "Reload settings" from the
# tray icon's menu (or start xs-mount again).
#
# Text goes in quotes. Single quotes keep backslashes as typed, which suits Windows
# paths: 'D:\xs-cache'. Sizes take K, M, G or T: "50G".

# cache-size = "20G"           # disk cache for each mount; "0" for none
# memory-cache = "256M"        # recently read data kept in memory
# cache-dir = 'D:\xs-cache'    # where caches go (default: %LOCALAPPDATA%\xs-mount\cache)
# refresh-seconds = 300        # how often the file list is read again
# timeout = 30                 # seconds without a reply before the connection counts as lost
# rsh = 'ssh -i C:\Users\me\.ssh\id_ed25519'   # how to reach the hosts

# [[mount]]
# name = "roms"                      # shown in the tray menu; also: xs-mount roms
# target = "raid:/mnt/raid6/roms"    # HOST:ROOT, HOST as ssh knows it
# drive = "R:"                       # leave out for the next free letter
# pins = ["PS2", "GameCube"]         # folders kept on this PC, readable offline
"#;

impl Config {
    /// Read the file at `path`; `Ok(None)` if there is none.
    pub fn load(path: &Path) -> Result<Option<Config>, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text, path).map(Some).map_err(|error| format!("{}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }

    pub fn parse(text: &str, path: &Path) -> Result<Config, String> {
        let (top, tables) = parse_document(text)?;
        let mut base = MountSpec::default();
        for setting in &top {
            if matches!(setting.key.as_str(), "name" | "target" | "drive") {
                return Err(format!("line {}: {} belongs in a [[mount]]", setting.line, setting.key));
            }
            base.apply(&setting.key, &setting.value).map_err(|error| format!("line {}: {error}", setting.line))?;
        }
        let mut mounts: Vec<MountSpec> = Vec::new();
        for (line, table) in tables {
            let mut spec = base.clone();
            for setting in &table {
                spec.apply(&setting.key, &setting.value).map_err(|error| format!("line {}: {error}", setting.line))?;
            }
            if spec.target.is_empty() {
                return Err(format!("line {line}: this [[mount]] has no target (target = \"HOST:ROOT\")"));
            }
            if spec.name.is_empty() {
                spec.name = crate::settings::name_for(&spec.target);
            }
            if let Some(other) = mounts.iter().find(|other| other.name.eq_ignore_ascii_case(&spec.name)) {
                return Err(format!("line {line}: two mounts are named {} (give one a name = \"...\")", other.name));
            }
            if let Some(drive) = &spec.drive {
                if mounts.iter().any(|other| other.drive.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(drive))) {
                    return Err(format!("line {line}: two mounts use {drive}"));
                }
            }
            mounts.push(spec);
        }
        Ok(Config { path: path.to_path_buf(), base, mounts })
    }

    /// The mount with this name, or using this drive letter.
    pub fn find(&self, word: &str) -> Option<&MountSpec> {
        self.mounts.iter().find(|spec| {
            spec.name.eq_ignore_ascii_case(word) || spec.drive.as_deref().is_some_and(|drive| drive.eq_ignore_ascii_case(word))
        })
    }

    pub fn names(&self) -> String {
        self.mounts.iter().map(|spec| spec.name.as_str()).collect::<Vec<_>>().join(", ")
    }
}

/// Where the settings file is: `%APPDATA%\xs-mount\config.toml` on Windows, else
/// `$XDG_CONFIG_HOME/xs-mount/config.toml` or `~/.config/xs-mount/config.toml`.
pub fn default_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        PathBuf::from(std::env::var_os("APPDATA")?)
    } else {
        match std::env::var_os("XDG_CONFIG_HOME") {
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
        }
    };
    Some(base.join("xs-mount").join("config.toml"))
}

/// Write [`TEMPLATE`] to `path` unless a file is already there.
pub fn create_template(path: &Path) -> std::io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = if cfg!(windows) { TEMPLATE.replace('\n', "\r\n") } else { TEMPLATE.to_string() };
    std::fs::write(path, text)
}

type Tables = Vec<(usize, Vec<Setting>)>;

/// The settings before the first table, and each `[[mount]]` table with its line.
fn parse_document(text: &str) -> Result<(Vec<Setting>, Tables), String> {
    let mut top = Vec::new();
    let mut tables: Tables = Vec::new();
    let mut lines = text.lines().enumerate().map(|(n, line)| (n + 1, line)).peekable();
    while let Some((number, line)) = lines.next() {
        let trimmed = strip_comment(line).trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') {
            match trimmed {
                "[[mount]]" => tables.push((number, Vec::new())),
                _ => return Err(format!("line {number}: unknown section {trimmed} (only [[mount]] is used)")),
            }
            continue;
        }
        let (key, rest) = trimmed.split_once('=').ok_or(format!("line {number}: expected key = value"))?;
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("line {number}: {key:?} is not a key"));
        }
        // A list may go on over several lines, until its brackets balance.
        let mut source = rest.trim().to_string();
        while source.starts_with('[') && !brackets_closed(&source) {
            let Some((_, more)) = lines.next() else { return Err(format!("line {number}: the list is not closed")) };
            source.push(' ');
            source.push_str(strip_comment(more).trim());
        }
        let mut parser = Parser { text: source.as_bytes(), at: 0 };
        let value = parser.value().map_err(|error| format!("line {number}: {error}"))?;
        parser.spaces();
        if parser.at != parser.text.len() {
            return Err(format!("line {number}: unexpected text after the value"));
        }
        let settings = match tables.last_mut() {
            Some((_, table)) => table,
            None => &mut top,
        };
        if settings.iter().any(|setting: &Setting| setting.key == key) {
            return Err(format!("line {number}: {key} is set twice"));
        }
        settings.push(Setting { key: key.to_string(), value, line: number });
    }
    Ok((top, tables))
}

/// The line without a `#` comment (a `#` inside quotes is kept).
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    for (at, c) in line.char_indices() {
        match (quote, c) {
            (Some('"'), '\\') if !escaped => {
                escaped = true;
                continue;
            }
            (Some(q), _) if c == q && !escaped => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '#') => return &line[..at],
            _ => {}
        }
        escaped = false;
    }
    line
}

fn brackets_closed(text: &str) -> bool {
    let mut depth = 0i32;
    let mut quote = None;
    let mut escaped = false;
    for c in text.chars() {
        match (quote, c) {
            (Some('"'), '\\') if !escaped => {
                escaped = true;
                continue;
            }
            (Some(q), _) if c == q && !escaped => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '[') => depth += 1,
            (None, ']') => depth -= 1,
            _ => {}
        }
        escaped = false;
    }
    depth <= 0
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn spaces(&mut self) {
        while self.text.get(self.at).is_some_and(|b| b.is_ascii_whitespace()) {
            self.at += 1;
        }
    }

    fn value(&mut self) -> Result<Value, String> {
        self.spaces();
        match self.text.get(self.at) {
            None => Err("a value is missing".into()),
            Some(b'"') => self.basic_string().map(Value::Text),
            Some(b'\'') => self.literal_string().map(Value::Text),
            Some(b'[') => self.list(),
            Some(_) => {
                let start = self.at;
                while self.text.get(self.at).is_some_and(|b| !b.is_ascii_whitespace() && *b != b',' && *b != b']') {
                    self.at += 1;
                }
                let word = std::str::from_utf8(&self.text[start..self.at]).map_err(|_| "not UTF-8")?;
                match word {
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    _ => word
                        .replace('_', "")
                        .parse::<i64>()
                        .map(Value::Number)
                        .map_err(|_| format!("{word} is not a value; text goes in quotes")),
                }
            }
        }
    }

    fn list(&mut self) -> Result<Value, String> {
        self.at += 1;
        let mut items = Vec::new();
        loop {
            self.spaces();
            if self.text.get(self.at) == Some(&b']') {
                self.at += 1;
                return Ok(Value::List(items));
            }
            items.push(self.value()?);
            self.spaces();
            match self.text.get(self.at) {
                Some(b',') => self.at += 1,
                Some(b']') => {}
                _ => return Err("expected , or ] in the list".into()),
            }
        }
    }

    fn literal_string(&mut self) -> Result<String, String> {
        let start = self.at + 1;
        let len = self.text[start..].iter().position(|&b| b == b'\'').ok_or("the text has no closing '")?;
        self.at = start + len + 1;
        String::from_utf8(self.text[start..start + len].to_vec()).map_err(|_| "not UTF-8".into())
    }

    fn basic_string(&mut self) -> Result<String, String> {
        self.at += 1;
        let mut out = Vec::new();
        loop {
            let Some(&byte) = self.text.get(self.at) else { return Err("the text has no closing \"".into()) };
            self.at += 1;
            match byte {
                b'"' => return String::from_utf8(out).map_err(|_| "not UTF-8".into()),
                b'\\' => {
                    let Some(&escape) = self.text.get(self.at) else { return Err("a \\ ends the text".into()) };
                    self.at += 1;
                    match escape {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let hex = self.text.get(self.at..self.at + 4).ok_or("\\u needs four hex digits")?;
                            let code = std::str::from_utf8(hex)
                                .ok()
                                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                                .and_then(char::from_u32)
                                .ok_or("\\u needs four hex digits")?;
                            self.at += 4;
                            out.extend_from_slice(code.to_string().as_bytes());
                        }
                        other => {
                            return Err(format!(
                                "\\{} is not an escape; for Windows paths use single quotes, or \\\\",
                                other as char
                            ))
                        }
                    }
                }
                _ => out.push(byte),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, String> {
        Config::parse(text, Path::new("config.toml"))
    }

    #[test]
    fn the_template_parses_to_no_mounts() {
        let config = parse(TEMPLATE).unwrap();
        assert!(config.mounts.is_empty());
        // And with its examples switched on, it means what it says.
        let on: String = TEMPLATE
            .lines()
            .filter_map(|line| line.strip_prefix("# "))
            .filter(|line| line.contains(" = ") || line.starts_with("[["))
            .map(|line| format!("{line}\n"))
            .collect();
        let config = parse(&on).unwrap();
        let roms = &config.mounts[0];
        assert_eq!(
            (roms.name.as_str(), roms.target.as_str(), roms.drive.as_deref()),
            ("roms", "raid:/mnt/raid6/roms", Some("R:"))
        );
        assert_eq!(roms.options.pins, [b"PS2".to_vec(), b"GameCube".to_vec()]);
        assert_eq!(roms.cache_size, 20 << 30);
        assert_eq!(roms.cache_base.as_deref(), Some(Path::new("D:\\xs-cache")));
        assert_eq!(roms.rsh.as_deref(), Some("ssh -i C:\\Users\\me\\.ssh\\id_ed25519"));
    }

    #[test]
    fn mounts_take_the_settings_above_them_and_override_them() {
        let config = parse(
            "cache-size = \"50G\"  # for all\ntimeout = 10\n\n[[mount]]\ntarget = \"raid:/mnt/raid6/roms\"\npins = [\n  \"PS2\", # big\n  'Wii',\n]\n\
             [[mount]]\nname = \"music\"\ntarget = \"nas:/srv/music\"\ndrive = \"M:\"\ncache-size = 0\nhide-dot-files = true\n",
        )
        .unwrap();
        let [roms, music] = &config.mounts[..] else { panic!("two mounts") };
        assert_eq!(roms.name, "roms", "named from the root's last folder");
        assert_eq!((roms.cache_size, roms.timeout), (50 << 30, 10));
        assert_eq!(roms.options.pins, [b"PS2".to_vec(), b"Wii".to_vec()]);
        assert_eq!((music.cache_size, music.timeout, music.options.hide_dot_files), (0, 10, true));
        assert_eq!(config.find("m:").unwrap().name, "music");
        assert_eq!(config.find("ROMS").unwrap().target, "raid:/mnt/raid6/roms");
        assert!(config.find("x").is_none());
        assert_eq!(config.base.cache_size, 50 << 30);
    }

    #[test]
    fn strings_escape_as_toml_does() {
        let config = parse("[[mount]]\ntarget = \"h:/a \\\"b\\\" \\u00e9 # not a comment\"\nname = 'C:\\x'\n").unwrap();
        assert_eq!(config.mounts[0].target, "h:/a \"b\" é # not a comment");
        assert_eq!(config.mounts[0].name, "C:\\x");
    }

    #[test]
    fn mistakes_name_their_line() {
        let cases = [
            ("cache-size = lots\n", "line 1"),
            ("\n[[mount]]\ndrive = \"R:\"\n", "line 2: this [[mount]] has no target"),
            ("[mounts]\n", "unknown section"),
            ("colour = \"blue\"\n", "line 1: unknown setting colour"),
            ("target = \"a:/b\"\n", "belongs in a [[mount]]"),
            ("[[mount]]\ntarget = \"a:/b\"\ntarget = \"a:/c\"\n", "line 3: target is set twice"),
            ("[[mount]]\ntarget = \"a:/x\"\n[[mount]]\ntarget = \"b:/x\"\n", "two mounts are named x"),
            ("[[mount]]\ntarget = \"a:/x\"\ndrive = \"R:\"\n[[mount]]\ntarget = \"a:/y\"\ndrive = \"r:\"\n", "two mounts use R:"),
            ("cache-dir = \"C:\\cache\"\n", "for Windows paths use single quotes"),
            ("pins = [\"a\"\n", "not closed"),
            ("timeout = \"soon\"\n", "line 1: timeout"),
            ("[[mount]]\ntarget = \"a:/x\"\ndrive = \"RR\"\n", "line 3: drive"),
        ];
        for (text, expected) in cases {
            let error = parse(text).err().unwrap_or_else(|| panic!("{text:?} parsed"));
            assert!(error.contains(expected), "{text:?}: {error}");
        }
    }

    #[test]
    fn a_missing_file_is_no_config_and_the_template_is_written_once() {
        let dir = std::env::temp_dir().join(format!("xs-mount-config-{}", std::process::id()));
        let path = dir.join("sub").join("config.toml");
        assert!(Config::load(&path).unwrap().is_none());
        create_template(&path).unwrap();
        std::fs::write(&path, "[[mount]]\ntarget = \"h:/r\"\n").unwrap();
        create_template(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap().unwrap().mounts.len(), 1, "not overwritten");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
