//! Settings file adapter: TOML under the user's config directory.
//!
//! Written atomically (temp file in the same directory, fsync, rename) with
//! mode 0600 in a 0700 directory. Never writes under `/etc`.
//!
//! One writer: the agent owns the file. Saves merge into the parsed table so
//! keys this build does not know (and keys owned by another writer) survive.
//! A malformed file or a known key with the wrong type is refused instead of
//! overwritten.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use toml::{Table, Value};

use crate::application::set_mode::{AppConfig, ConfigError, ModeSetting, ModeStore};
use crate::application::settings::{
    MAX_HISTORY_ROWS, MAX_PROMPT_TIMEOUT_SECS, Settings, SettingsStore, ThemeSetting,
};
use crate::application::sound::{SoundEvent, SoundTone};
use crate::domain::blocklist::Refresh;

/// Largest settings file that is read.
pub const MAX_CONFIG_BYTES: u64 = 64 * 1024;

/// Something odd in a file that was still usable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigWarning {
    /// `mode` named no known mode; Alert was used.
    UnknownMode(String),
    /// `theme` named no known theme; the environment decides.
    UnknownTheme(String),
    /// `[blocklist] refresh` named no known cadence; daily was used.
    UnknownBlocklistRefresh(String),
    /// `sound_tone` named no known tone; chime was used.
    UnknownSoundTone(String),
    /// `sound_events` named no known event; that entry was skipped.
    UnknownSoundEvent(String),
}

#[derive(Deserialize, Default)]
struct GeoipIn {
    database: Option<String>,
}

#[derive(Deserialize, Default)]
struct MapIn {
    home_lat: Option<f64>,
    home_lon: Option<f64>,
}

#[derive(Deserialize, Default)]
struct BlocklistIn {
    refresh: Option<String>,
}

#[derive(Deserialize, Default)]
struct FileIn {
    mode: Option<String>,
    resume_filtering_at: Option<i64>,
    geoip: Option<GeoipIn>,
    map: Option<MapIn>,
    splash: Option<bool>,
    theme: Option<String>,
    reduce_motion: Option<bool>,
    prompt_timeout_secs: Option<u32>,
    history_max_rows: Option<u64>,
    history_max_age_days: Option<u32>,
    blocklist: Option<BlocklistIn>,
    sound_alerts: Option<bool>,
    sound_events: Option<Vec<String>>,
    sound_tone: Option<String>,
}

/// `$XDG_CONFIG_HOME/informant/config.toml`, else `$HOME/.config/informant/config.toml`.
///
/// `env` looks a variable up; empty and relative values are ignored, as the
/// XDG specification requires. `None` when neither variable is usable.
#[must_use]
pub fn default_path(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let absolute = |name: &str| env(name).filter(|v| Path::new(v).is_absolute());
    let base = absolute("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| absolute("HOME").map(|home| Path::new(&home).join(".config")))?;
    Some(base.join("informant").join("config.toml"))
}

/// The settings file.
#[derive(Debug, Clone)]
pub struct ConfigFile {
    path: PathBuf,
}

fn io_err(e: &std::io::Error) -> ConfigError {
    ConfigError::Io(e.to_string())
}

/// Take the table stored under `key`, creating an empty one when absent.
fn take_table(table: &mut Table, key: &str) -> Result<Table, ConfigError> {
    match table.remove(key) {
        None => Ok(Table::new()),
        Some(Value::Table(inner)) => Ok(inner),
        Some(_) => Err(ConfigError::Parse(format!("`{key}` must be a table"))),
    }
}

/// Only a complete in-range home coordinate pair is accepted from a
/// hand-edited file; a partial or out-of-range pair is ignored.
fn valid_home(lat: Option<f64>, lon: Option<f64>) -> (Option<f64>, Option<f64>) {
    match (lat, lon) {
        (Some(lat), Some(lon))
            if lat.is_finite()
                && (-90.0..=90.0).contains(&lat)
                && lon.is_finite()
                && (-180.0..=180.0).contains(&lon) =>
        {
            (Some(lat), Some(lon))
        }
        _ => (None, None),
    }
}

fn set_optional_integer(table: &mut Table, key: &str, value: Option<i64>) {
    match value {
        Some(value) => {
            table.insert(key.to_owned(), Value::Integer(value));
        }
        None => {
            table.remove(key);
        }
    }
}

impl ConfigFile {
    /// Use `path` for the settings.
    ///
    /// # Errors
    /// `ForbiddenPath` for paths under `/etc`, paths with `..`, and paths
    /// without a file name.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let path = path.into();
        let forbidden = path.starts_with("/etc")
            || path.components().any(|c| c == Component::ParentDir)
            || path.file_name().is_none();
        if forbidden {
            return Err(ConfigError::ForbiddenPath(path.display().to_string()));
        }
        Ok(Self { path })
    }

    /// The file this adapter reads and writes.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read the file as text, or `None` when it does not exist yet.
    fn read_text(&self) -> Result<Option<String>, ConfigError> {
        let file = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_err(&e)),
        };
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| io_err(&e))?;
        if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_CONFIG_BYTES) {
            return Err(ConfigError::TooLarge(MAX_CONFIG_BYTES));
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|e| ConfigError::Parse(e.to_string()))
    }

    /// Parse the file into both the typed known keys and the raw table.
    ///
    /// Deserialising twice is deliberate: `FileIn` rejects a known key with
    /// the wrong type, while the raw table keeps every unknown key for us to
    /// write back untouched.
    fn read_parsed(&self) -> Result<Option<(FileIn, Table)>, ConfigError> {
        let Some(text) = self.read_text()? else {
            return Ok(None);
        };
        let table: Table = toml::from_str(&text).map_err(|e| ConfigError::Parse(e.to_string()))?;
        let parsed: FileIn =
            toml::from_str(&text).map_err(|e| ConfigError::Parse(e.to_string()))?;
        Ok(Some((parsed, table)))
    }

    /// The typed known keys, or `None` when the file does not exist.
    fn read_in(&self) -> Result<Option<FileIn>, ConfigError> {
        Ok(self.read_parsed()?.map(|(parsed, _)| parsed))
    }

    /// The configured `GeoIP` database path (`[geoip] database`), if any.
    ///
    /// # Errors
    /// Fails on I/O errors, an oversize file, or invalid TOML. A missing file
    /// or a file without a `[geoip]` table yields `Ok(None)`.
    pub fn geoip_database(&self) -> Result<Option<PathBuf>, ConfigError> {
        let Some(parsed) = self.read_in()? else {
            return Ok(None);
        };
        Ok(parsed
            .geoip
            .and_then(|geoip| geoip.database)
            .map(|raw| raw.trim().to_owned())
            .filter(|raw| !raw.is_empty())
            .map(PathBuf::from))
    }

    /// Load the settings together with any warnings about the content.
    ///
    /// # Errors
    /// Fails on I/O errors, an oversize file, or invalid TOML. A missing file
    /// is not an error.
    pub fn load_checked(&self) -> Result<(AppConfig, Vec<ConfigWarning>), ConfigError> {
        let Some(parsed) = self.read_in()? else {
            return Ok((AppConfig::default(), Vec::new()));
        };
        let mut warnings = Vec::new();
        let mode = match parsed.mode.as_deref().map(str::parse::<ModeSetting>) {
            None => ModeSetting::Alert,
            Some(Ok(mode)) => mode,
            Some(Err(e)) => {
                warnings.push(ConfigWarning::UnknownMode(e.0));
                ModeSetting::Alert
            }
        };
        Ok((
            AppConfig {
                mode,
                resume_filtering_at: parsed.resume_filtering_at,
            },
            warnings,
        ))
    }

    /// Load every setting plus warnings for values that named nothing known.
    ///
    /// Numeric fields are clamped into their accepted range so a hand-edited
    /// file can never make the agent run with a zero timeout or row cap; the
    /// update path still refuses out-of-range values instead of clamping.
    ///
    /// # Errors
    /// Fails on I/O errors, an oversize file, invalid TOML, or a known key
    /// with the wrong type.
    pub fn load_settings_checked(&self) -> Result<(Settings, Vec<ConfigWarning>), ConfigError> {
        let defaults = Settings::default();
        let Some(parsed) = self.read_in()? else {
            return Ok((defaults, Vec::new()));
        };
        let mut warnings = Vec::new();
        let mode = match parsed.mode.as_deref().map(str::parse::<ModeSetting>) {
            None => defaults.mode,
            Some(Ok(mode)) => mode,
            Some(Err(e)) => {
                warnings.push(ConfigWarning::UnknownMode(e.0));
                defaults.mode
            }
        };
        let theme = match parsed.theme.as_deref().map(str::parse::<ThemeSetting>) {
            None => defaults.theme,
            Some(Ok(theme)) => theme,
            Some(Err(e)) => {
                warnings.push(ConfigWarning::UnknownTheme(e.0));
                defaults.theme
            }
        };
        let blocklist_refresh = match parsed.blocklist.as_ref().and_then(|b| b.refresh.as_deref()) {
            None => defaults.blocklist_refresh,
            Some(text) => {
                if let Ok(refresh) = text.parse::<Refresh>() {
                    refresh
                } else {
                    warnings.push(ConfigWarning::UnknownBlocklistRefresh(text.to_owned()));
                    defaults.blocklist_refresh
                }
            }
        };
        let sound_tone = match parsed.sound_tone.as_deref().map(str::parse::<SoundTone>) {
            None => defaults.sound_tone,
            Some(Ok(tone)) => tone,
            Some(Err(error)) => {
                warnings.push(ConfigWarning::UnknownSoundTone(error.0));
                defaults.sound_tone
            }
        };
        let sound_events = match parsed.sound_events {
            None => defaults.sound_events.clone(),
            Some(list) => {
                let mut events = Vec::new();
                for text in list {
                    match text.parse::<SoundEvent>() {
                        Ok(event) => {
                            if !events.contains(&event) {
                                events.push(event);
                            }
                        }
                        Err(error) => warnings.push(ConfigWarning::UnknownSoundEvent(error.0)),
                    }
                }
                events
            }
        };
        let geoip_database = parsed
            .geoip
            .and_then(|geoip| geoip.database)
            .map(|raw| raw.trim().to_owned())
            .filter(|raw| !raw.is_empty());
        let map = parsed.map.unwrap_or_default();
        let (map_home_lat, map_home_lon) = valid_home(map.home_lat, map.home_lon);
        let settings = Settings {
            mode,
            resume_filtering_at: parsed.resume_filtering_at,
            geoip_database,
            map_home_lat,
            map_home_lon,
            splash: parsed.splash.unwrap_or(defaults.splash),
            theme,
            reduce_motion: parsed.reduce_motion,
            prompt_timeout_secs: parsed
                .prompt_timeout_secs
                .unwrap_or(defaults.prompt_timeout_secs)
                .clamp(1, MAX_PROMPT_TIMEOUT_SECS),
            history_max_rows: parsed
                .history_max_rows
                .unwrap_or(defaults.history_max_rows)
                .clamp(1, MAX_HISTORY_ROWS),
            history_max_age_days: parsed
                .history_max_age_days
                .unwrap_or(defaults.history_max_age_days)
                .max(1),
            blocklist_refresh,
            sound_alerts: parsed.sound_alerts.unwrap_or(defaults.sound_alerts),
            sound_events,
            sound_tone,
        };
        Ok((settings, warnings))
    }

    fn write_temp(&self, dir: &Path, text: &str) -> Result<PathBuf, ConfigError> {
        let name = self
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let tmp = dir.join(format!(".{name}.tmp{}", std::process::id()));
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(&e)),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| io_err(&e))?;
        let written = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all());
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(io_err(&e));
        }
        Ok(tmp)
    }

    /// Write `table` atomically, creating the directory if needed.
    fn write_table(&self, table: &Table) -> Result<(), ConfigError> {
        let dir = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| io_err(&e))?;
        let text = toml::to_string(table).map_err(|e| ConfigError::Parse(e.to_string()))?;
        let tmp = self.write_temp(dir, &text)?;
        if let Err(e) = fs::rename(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            return Err(io_err(&e));
        }
        // Best effort: a lost directory entry only loses the newest change.
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    }
}

impl ModeStore for ConfigFile {
    fn load(&self) -> Result<AppConfig, ConfigError> {
        self.load_checked().map(|(config, _)| config)
    }

    fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        // Refuse to overwrite a malformed file instead of silently dropping
        // fields we could not read; a missing file yields `None` and is fine.
        let mut table = match self.read_parsed()? {
            Some((_, table)) => table,
            None => Table::new(),
        };
        table.insert("mode".into(), Value::String(config.mode.as_str().into()));
        set_optional_integer(
            &mut table,
            "resume_filtering_at",
            config.resume_filtering_at,
        );
        self.write_table(&table)
    }
}

impl SettingsStore for ConfigFile {
    fn load_settings(&self) -> Result<Settings, ConfigError> {
        self.load_settings_checked().map(|(settings, _)| settings)
    }

    fn save_settings(&self, settings: &Settings) -> Result<(), ConfigError> {
        settings
            .validate()
            .map_err(|error| ConfigError::Parse(error.to_string()))?;
        let mut table = match self.read_parsed()? {
            Some((_, table)) => table,
            None => Table::new(),
        };
        table.insert("mode".into(), Value::String(settings.mode.as_str().into()));
        set_optional_integer(
            &mut table,
            "resume_filtering_at",
            settings.resume_filtering_at,
        );
        table.insert("splash".into(), Value::Boolean(settings.splash));
        table.insert(
            "theme".into(),
            Value::String(settings.theme.as_str().into()),
        );
        match settings.reduce_motion {
            Some(on) => {
                table.insert("reduce_motion".into(), Value::Boolean(on));
            }
            None => {
                table.remove("reduce_motion");
            }
        }
        table.insert(
            "prompt_timeout_secs".into(),
            Value::Integer(i64::from(settings.prompt_timeout_secs)),
        );
        table.insert(
            "history_max_rows".into(),
            Value::Integer(
                i64::try_from(settings.history_max_rows)
                    .map_err(|_| ConfigError::Parse("history_max_rows is too large".into()))?,
            ),
        );
        table.insert(
            "history_max_age_days".into(),
            Value::Integer(i64::from(settings.history_max_age_days)),
        );
        table.insert("sound_alerts".into(), Value::Boolean(settings.sound_alerts));
        table.insert(
            "sound_events".into(),
            Value::Array(
                settings
                    .sound_events
                    .iter()
                    .map(|event| Value::String(event.as_str().into()))
                    .collect(),
            ),
        );
        table.insert(
            "sound_tone".into(),
            Value::String(settings.sound_tone.as_str().into()),
        );
        let mut geoip = take_table(&mut table, "geoip")?;
        match &settings.geoip_database {
            Some(path) => {
                geoip.insert("database".into(), Value::String(path.clone()));
            }
            None => {
                geoip.remove("database");
            }
        }
        if !geoip.is_empty() {
            table.insert("geoip".into(), Value::Table(geoip));
        }
        let mut map = take_table(&mut table, "map")?;
        if let (Some(lat), Some(lon)) = (settings.map_home_lat, settings.map_home_lon) {
            map.insert("home_lat".into(), Value::Float(lat));
            map.insert("home_lon".into(), Value::Float(lon));
        } else {
            map.remove("home_lat");
            map.remove("home_lon");
        }
        if !map.is_empty() {
            table.insert("map".into(), Value::Table(map));
        }
        let mut blocklist = take_table(&mut table, "blocklist")?;
        blocklist.insert(
            "refresh".into(),
            Value::String(settings.blocklist_refresh.as_str().into()),
        );
        table.insert("blocklist".into(), Value::Table(blocklist));
        self.write_table(&table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn file_in(dir: &Path) -> Result<ConfigFile, ConfigError> {
        ConfigFile::new(dir.join("informant").join("config.toml"))
    }

    fn full_settings() -> Settings {
        Settings {
            mode: ModeSetting::SilentDeny,
            resume_filtering_at: Some(1_700_000_000),
            geoip_database: Some("/home/u/GeoLite2-Country.mmdb".into()),
            map_home_lat: Some(52.5),
            map_home_lon: Some(13.5),
            splash: false,
            theme: ThemeSetting::Light,
            reduce_motion: Some(true),
            prompt_timeout_secs: 45,
            history_max_rows: 1_000,
            history_max_age_days: 7,
            blocklist_refresh: Refresh::Weekly,
            sound_alerts: true,
            sound_events: vec![SoundEvent::Allowed, SoundEvent::Prompt],
            sound_tone: SoundTone::Blip,
        }
    }

    #[test]
    fn round_trip() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        let cfg = AppConfig {
            mode: ModeSetting::SilentDeny,
            resume_filtering_at: Some(1_700_000_000),
        };
        f.save(&cfg)?;
        assert_eq!(f.load()?, cfg);
        f.save(&AppConfig::default())?;
        assert_eq!(f.load()?, AppConfig::default());
        Ok(())
    }

    #[test]
    fn missing_file_gives_defaults() -> R {
        let tmp = tempfile::tempdir()?;
        assert_eq!(file_in(tmp.path())?.load()?, AppConfig::default());
        assert_eq!(file_in(tmp.path())?.load_settings()?, Settings::default());
        Ok(())
    }

    #[test]
    fn unknown_keys_are_tolerated() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        fs::write(
            f.path(),
            "mode = \"deny-all\"\nfuture = 3\n[extra]\nx = 1\n",
        )?;
        assert_eq!(f.load()?.mode, ModeSetting::DenyAll);
        Ok(())
    }

    #[test]
    fn unknown_mode_falls_back_to_alert_with_a_warning() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        fs::write(f.path(), "mode = \"paranoid\"\n")?;
        let (cfg, warnings) = f.load_checked()?;
        assert_eq!(cfg.mode, ModeSetting::Alert);
        assert_eq!(
            warnings,
            vec![ConfigWarning::UnknownMode("paranoid".into())]
        );
        Ok(())
    }

    #[test]
    fn oversize_file_is_rejected() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        fs::write(f.path(), format!("# {}\n", "x".repeat(70_000)))?;
        assert!(matches!(f.load(), Err(ConfigError::TooLarge(_))));
        Ok(())
    }

    #[test]
    fn invalid_toml_is_a_parse_error() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        fs::write(f.path(), "mode = = =")?;
        assert!(matches!(f.load(), Err(ConfigError::Parse(_))));
        assert!(matches!(f.load_settings(), Err(ConfigError::Parse(_))));
        Ok(())
    }

    #[test]
    fn geoip_database_is_read_and_preserved_on_save() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        fs::write(
            f.path(),
            "mode = \"alert\"\n[geoip]\ndatabase = \"/home/u/GeoLite2-Country.mmdb\"\n",
        )?;
        assert_eq!(
            f.geoip_database()?,
            Some(PathBuf::from("/home/u/GeoLite2-Country.mmdb"))
        );
        f.save(&AppConfig {
            mode: ModeSetting::SilentDeny,
            resume_filtering_at: None,
        })?;
        assert_eq!(
            f.geoip_database()?,
            Some(PathBuf::from("/home/u/GeoLite2-Country.mmdb"))
        );
        assert_eq!(f.load()?.mode, ModeSetting::SilentDeny);
        fs::write(f.path(), "mode = \"alert\"\n[geoip]\ndatabase = \"  \"\n")?;
        assert_eq!(f.geoip_database()?, None);
        Ok(())
    }

    #[test]
    fn save_refuses_to_overwrite_a_malformed_settings_file() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        let malformed = "mode = = =\n[geoip]\ndatabase = \"/home/u/geo.mmdb\"\n";
        fs::write(f.path(), malformed)?;
        assert!(matches!(
            f.save(&AppConfig::default()),
            Err(ConfigError::Parse(_))
        ));
        assert_eq!(fs::read_to_string(f.path())?, malformed);
        let dir = tmp.path().join("informant");
        let names: Vec<_> = fs::read_dir(&dir)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<Result<_, _>>()?;
        assert_eq!(names, vec![std::ffi::OsString::from("config.toml")]);
        Ok(())
    }

    #[test]
    fn atomic_write_leaves_no_temp_file_and_sets_permissions() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        f.save(&AppConfig::default())?;
        f.save(&AppConfig {
            mode: ModeSetting::DenyAll,
            resume_filtering_at: None,
        })?;
        let dir = tmp.path().join("informant");
        let names: Vec<_> = fs::read_dir(&dir)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<Result<_, _>>()?;
        assert_eq!(names, vec![std::ffi::OsString::from("config.toml")]);
        assert_eq!(fs::metadata(f.path())?.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);
        Ok(())
    }

    #[test]
    fn settings_round_trip_persists_every_key() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        let settings = full_settings();
        f.save_settings(&settings)?;
        assert_eq!(f.load_settings()?, settings);
        let defaults = Settings::default();
        f.save_settings(&defaults)?;
        assert_eq!(f.load_settings()?, defaults);
        assert_eq!(f.geoip_database()?, None);
        Ok(())
    }

    #[test]
    fn saving_settings_preserves_unknown_keys_and_sibling_tables() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        fs::write(
            f.path(),
            "future = 3\nmode = \"alert\"\n[extra]\nx = 1\n[geoip]\ndatabase = \"/old\"\nother = 2\n[blocklist]\nrefresh = \"daily\"\nuntouched = true\n",
        )?;
        f.save_settings(&full_settings())?;
        f.save(&AppConfig {
            mode: ModeSetting::DenyAll,
            resume_filtering_at: Some(5),
        })?;
        let saved: Table = toml::from_str(&fs::read_to_string(f.path())?)?;
        assert_eq!(saved.get("future"), Some(&Value::Integer(3)));
        assert_eq!(
            saved.get("extra").and_then(|v| v.get("x")),
            Some(&Value::Integer(1))
        );
        assert_eq!(
            saved.get("geoip").and_then(|v| v.get("other")),
            Some(&Value::Integer(2))
        );
        assert_eq!(
            saved.get("geoip").and_then(|v| v.get("database")),
            Some(&Value::String("/home/u/GeoLite2-Country.mmdb".into()))
        );
        assert_eq!(
            saved.get("blocklist").and_then(|v| v.get("untouched")),
            Some(&Value::Boolean(true))
        );
        assert_eq!(saved.get("mode"), Some(&Value::String("deny-all".into())));
        assert_eq!(saved.get("splash"), Some(&Value::Boolean(false)));
        assert_eq!(saved.get("theme"), Some(&Value::String("light".into())));
        Ok(())
    }

    #[test]
    fn saving_settings_refuses_a_known_key_with_the_wrong_type() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        let wrong = "prompt_timeout_secs = \"soon\"\n";
        fs::write(f.path(), wrong)?;
        assert!(matches!(
            f.save_settings(&full_settings()),
            Err(ConfigError::Parse(_))
        ));
        assert_eq!(fs::read_to_string(f.path())?, wrong);
        Ok(())
    }

    #[test]
    fn unknown_theme_and_refresh_warn_and_fall_back() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        fs::write(
            f.path(),
            "theme = \"sepia\"\n[blocklist]\nrefresh = \"often\"\n",
        )?;
        let (settings, warnings) = f.load_settings_checked()?;
        assert_eq!(settings.theme, ThemeSetting::System);
        assert_eq!(settings.blocklist_refresh, Refresh::Daily);
        assert_eq!(
            warnings,
            vec![
                ConfigWarning::UnknownTheme("sepia".into()),
                ConfigWarning::UnknownBlocklistRefresh("often".into()),
            ]
        );
        Ok(())
    }

    #[test]
    fn unknown_sound_values_warn_and_fall_back() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        fs::write(
            f.path(),
            "sound_alerts = true\nsound_tone = \"gong\"\nsound_events = [\"prompt\", \"bells\", \"prompt\"]\n",
        )?;
        let (settings, warnings) = f.load_settings_checked()?;
        assert!(settings.sound_alerts);
        assert_eq!(settings.sound_tone, SoundTone::Chime);
        assert_eq!(settings.sound_events, vec![SoundEvent::Prompt]);
        assert_eq!(
            warnings,
            vec![
                ConfigWarning::UnknownSoundTone("gong".into()),
                ConfigWarning::UnknownSoundEvent("bells".into()),
            ]
        );
        Ok(())
    }

    #[test]
    fn hand_edited_out_of_range_numbers_are_clamped_on_load() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        fs::write(
            f.path(),
            "prompt_timeout_secs = 0\nhistory_max_rows = 0\nhistory_max_age_days = 0\n",
        )?;
        let settings = f.load_settings()?;
        assert_eq!(settings.prompt_timeout_secs, 1);
        assert_eq!(settings.history_max_rows, 1);
        assert_eq!(settings.history_max_age_days, 1);
        Ok(())
    }

    #[test]
    fn map_home_coordinates_round_trip_and_invalid_values_are_ignored() -> R {
        let tmp = tempfile::tempdir()?;
        let f = file_in(tmp.path())?;
        fs::create_dir_all(tmp.path().join("informant"))?;
        fs::write(
            f.path(),
            "[map]\nhome_lat = 52.5\nhome_lon = 13.5\nfuture = true\n",
        )?;
        let settings = f.load_settings()?;
        assert_eq!(settings.map_home_lat, Some(52.5));
        assert_eq!(settings.map_home_lon, Some(13.5));
        f.save_settings(&Settings::default())?;
        let saved: Table = toml::from_str(&fs::read_to_string(f.path())?)?;
        assert_eq!(saved.get("map").and_then(|v| v.get("home_lat")), None);
        assert_eq!(saved.get("map").and_then(|v| v.get("home_lon")), None);
        assert_eq!(
            saved.get("map").and_then(|v| v.get("future")),
            Some(&Value::Boolean(true)),
            "unrelated keys in the table are preserved"
        );
        fs::write(f.path(), "[map]\nhome_lat = 91.0\nhome_lon = 10.0\n")?;
        let invalid = f.load_settings()?;
        assert_eq!(invalid.map_home_lat, None);
        assert_eq!(invalid.map_home_lon, None);
        fs::write(f.path(), "[map]\nhome_lat = 52.5\n")?;
        let partial = f.load_settings()?;
        assert_eq!(partial.map_home_lat, None);
        assert_eq!(partial.map_home_lon, None);
        Ok(())
    }

    #[test]
    fn etc_and_parent_paths_are_rejected() {
        for p in [
            "/etc/informant/config.toml",
            "/etc",
            "/home/u/../etc/x.toml",
            "/",
        ] {
            assert!(
                matches!(ConfigFile::new(p), Err(ConfigError::ForbiddenPath(_))),
                "{p}"
            );
        }
    }

    #[test]
    fn default_path_prefers_xdg_then_home() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        let expect = |base: &str| Some(Path::new(base).join("informant/config.toml"));
        assert_eq!(
            default_path(env(&[("XDG_CONFIG_HOME", "/x/cfg"), ("HOME", "/h")])),
            expect("/x/cfg")
        );
        assert_eq!(default_path(env(&[("HOME", "/h")])), expect("/h/.config"));
        assert_eq!(
            default_path(env(&[("XDG_CONFIG_HOME", ""), ("HOME", "/h")])),
            expect("/h/.config")
        );
        assert_eq!(
            default_path(env(&[("XDG_CONFIG_HOME", "rel"), ("HOME", "/h")])),
            expect("/h/.config")
        );
        assert_eq!(default_path(env(&[])), None);
    }
}
