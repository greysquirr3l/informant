//! Settings file adapter: TOML under the user's config directory.
//!
//! Written atomically (temp file in the same directory, fsync, rename) with
//! mode 0600 in a 0700 directory. Never writes under `/etc`.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::application::set_mode::{AppConfig, ConfigError, ModeSetting, ModeStore};

/// Largest settings file that is read.
pub const MAX_CONFIG_BYTES: u64 = 64 * 1024;

/// Something odd in a file that was still usable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigWarning {
    /// `mode` named no known mode; Alert was used.
    UnknownMode(String),
}

#[derive(Deserialize, Serialize, Default)]
struct GeoipIn {
    #[serde(skip_serializing_if = "Option::is_none")]
    database: Option<String>,
}

#[derive(Deserialize, Default)]
struct FileIn {
    mode: Option<String>,
    resume_filtering_at: Option<i64>,
    geoip: Option<GeoipIn>,
}

#[derive(Serialize)]
struct FileOut {
    mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume_filtering_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    geoip: Option<GeoipIn>,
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

    /// Read the settings file, or `None` when it does not exist yet.
    fn read_in(&self) -> Result<Option<FileIn>, ConfigError> {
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
        let text = String::from_utf8(bytes).map_err(|e| ConfigError::Parse(e.to_string()))?;
        let parsed: FileIn =
            toml::from_str(&text).map_err(|e| ConfigError::Parse(e.to_string()))?;
        Ok(Some(parsed))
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
}

impl ModeStore for ConfigFile {
    fn load(&self) -> Result<AppConfig, ConfigError> {
        self.load_checked().map(|(config, _)| config)
    }

    fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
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
        // Preserve `[geoip]` across a mode save. Refuse to overwrite a
        // malformed file instead of silently dropping fields we could not
        // read; a missing file yields `None` and is fine.
        let geoip = self.read_in()?.and_then(|parsed| parsed.geoip);
        let text = toml::to_string(&FileOut {
            mode: config.mode.as_str(),
            resume_filtering_at: config.resume_filtering_at,
            geoip,
        })
        .map_err(|e| ConfigError::Parse(e.to_string()))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn file_in(dir: &Path) -> Result<ConfigFile, ConfigError> {
        ConfigFile::new(dir.join("informant").join("config.toml"))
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
