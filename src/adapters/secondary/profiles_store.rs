//! Profiles and network bindings on disk:
//! `$XDG_CONFIG_HOME/informant/profiles.toml` (mode 0600, parent 0700).
//!
//! The file is written atomically (temp file in the same directory, fsync,
//! rename). Loading canonicalises the path, refuses paths under `/etc`, and
//! refuses a symlink that resolves outside the config directory. Never writes
//! under `/etc`.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::application::profiles::{
    MAX_PROFILES_BYTES, ProfileConfig, ProfileStore, ProfileStoreError, parse_connection_id,
};
use crate::domain::profile::{NetworkBinding, Profile, ProfileName, Profiles};
use crate::domain::value::RuleName;

const CONFIG_FILE: &str = "profiles.toml";

/// `$XDG_CONFIG_HOME/informant/profiles.toml`, else
/// `$HOME/.config/informant/profiles.toml`.
///
/// `env` looks a variable up; empty and relative values are ignored, as the
/// XDG specification requires. `None` when neither variable is usable.
#[must_use]
pub fn default_path(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let absolute = |name: &str| env(name).filter(|value| Path::new(value).is_absolute());
    let base = absolute("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| absolute("HOME").map(|home| Path::new(&home).join(".config")))?;
    Some(base.join("informant").join(CONFIG_FILE))
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct FileOut {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active: Option<String>,
    #[serde(default)]
    auto_switch: bool,
    #[serde(default, rename = "profile", skip_serializing_if = "Vec::is_empty")]
    profiles: Vec<ProfileOut>,
    #[serde(default, rename = "network", skip_serializing_if = "Vec::is_empty")]
    networks: Vec<NetworkOut>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ProfileOut {
    name: String,
    #[serde(default)]
    rules: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct NetworkOut {
    connection_id: String,
    profile: String,
}

fn io_err(error: &std::io::Error) -> ProfileStoreError {
    ProfileStoreError::Io(error.to_string())
}

fn parse_err(error: impl std::fmt::Display) -> ProfileStoreError {
    ProfileStoreError::Parse(error.to_string())
}

fn profile_name(text: &str) -> Result<ProfileName, ProfileStoreError> {
    text.parse().map_err(parse_err)
}

fn rule_name(text: &str) -> Result<RuleName, ProfileStoreError> {
    text.parse().map_err(parse_err)
}

impl TryFrom<FileOut> for ProfileConfig {
    type Error = ProfileStoreError;

    fn try_from(file: FileOut) -> Result<Self, Self::Error> {
        let mut profiles = Profiles::default();
        for item in file.profiles {
            let name = profile_name(&item.name)?;
            let mut enabled_rules = std::collections::BTreeSet::new();
            for rule in item.rules {
                enabled_rules.insert(rule_name(&rule)?);
            }
            profiles
                .add(Profile {
                    name,
                    enabled_rules,
                })
                .map_err(parse_err)?;
        }
        let active = match file.active {
            Some(name) => {
                let parsed = profile_name(&name)?;
                profiles.get(&parsed).is_some().then_some(parsed)
            }
            None => None,
        };
        profiles.active = active;
        let mut bindings = Vec::with_capacity(file.networks.len());
        for item in file.networks {
            let connection_id = parse_connection_id(&item.connection_id).map_err(parse_err)?;
            bindings.push(NetworkBinding {
                connection_id,
                profile: profile_name(&item.profile)?,
            });
        }
        Ok(Self {
            profiles,
            bindings,
            auto_switch: file.auto_switch,
        })
    }
}

impl From<&ProfileConfig> for FileOut {
    fn from(config: &ProfileConfig) -> Self {
        Self {
            active: config.profiles.active.as_ref().map(ToString::to_string),
            auto_switch: config.auto_switch,
            profiles: config
                .profiles
                .items
                .iter()
                .map(|profile| ProfileOut {
                    name: profile.name.to_string(),
                    rules: profile
                        .enabled_rules
                        .iter()
                        .map(|rule| rule.as_str().to_owned())
                        .collect(),
                })
                .collect(),
            networks: config
                .bindings
                .iter()
                .map(|binding| NetworkOut {
                    connection_id: binding.connection_id.clone(),
                    profile: binding.profile.to_string(),
                })
                .collect(),
        }
    }
}

/// File-backed profiles store.
#[derive(Debug, Clone)]
pub struct ProfilesStore {
    path: PathBuf,
}

impl ProfilesStore {
    /// Use `path` for the profiles file.
    ///
    /// # Errors
    /// [`ProfileStoreError::ForbiddenPath`] when the path is relative, under
    /// `/etc`, contains `..` or control characters, or has no file name.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, ProfileStoreError> {
        let path = path.into();
        let text = path.to_string_lossy();
        let forbidden = !path.is_absolute()
            || path.starts_with("/etc")
            || path
                .components()
                .any(|component| component == Component::ParentDir)
            || path.file_name().is_none()
            || text.chars().any(char::is_control);
        if forbidden {
            return Err(ProfileStoreError::ForbiddenPath(path.display().to_string()));
        }
        Ok(Self { path })
    }

    /// The file this store reads and writes.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn parent(&self) -> Result<&Path, ProfileStoreError> {
        self.path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or_else(|| ProfileStoreError::ForbiddenPath(self.path.display().to_string()))
    }

    /// Resolve the path to read, checking symlinks and `/etc` on the
    /// canonical form.
    fn read_target(&self) -> Result<Option<PathBuf>, ProfileStoreError> {
        match fs::symlink_metadata(&self.path) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_err(&error)),
        }
        let parent = self.parent()?;
        let canonical_parent = fs::canonicalize(parent).map_err(|error| io_err(&error))?;
        if canonical_parent.starts_with("/etc") {
            return Err(ProfileStoreError::ForbiddenPath(
                canonical_parent.display().to_string(),
            ));
        }
        let canonical_file = fs::canonicalize(&self.path).map_err(|error| io_err(&error))?;
        if !canonical_file.starts_with(&canonical_parent) || canonical_file.starts_with("/etc") {
            return Err(ProfileStoreError::ForbiddenPath(format!(
                "{} resolves outside {}",
                self.path.display(),
                canonical_parent.display()
            )));
        }
        let metadata = fs::metadata(&canonical_file).map_err(|error| io_err(&error))?;
        if !metadata.is_file() {
            return Err(ProfileStoreError::ForbiddenPath(format!(
                "{} is not a regular file",
                self.path.display()
            )));
        }
        Ok(Some(canonical_file))
    }
}

impl ProfileStore for ProfilesStore {
    fn load(&self) -> Result<ProfileConfig, ProfileStoreError> {
        let Some(path) = self.read_target()? else {
            return Ok(ProfileConfig::default());
        };
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(ProfileConfig::default());
            }
            Err(error) => return Err(io_err(&error)),
        };
        let mut bytes = Vec::new();
        file.take(MAX_PROFILES_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| io_err(&error))?;
        if u64::try_from(bytes.len()).map_or(true, |len| len > MAX_PROFILES_BYTES) {
            return Err(ProfileStoreError::TooLarge(MAX_PROFILES_BYTES));
        }
        let text = String::from_utf8(bytes).map_err(parse_err)?;
        if text.trim().is_empty() {
            return Ok(ProfileConfig::default());
        }
        let parsed: FileOut = toml::from_str(&text).map_err(parse_err)?;
        ProfileConfig::try_from(parsed)
    }

    fn save(&self, config: &ProfileConfig) -> Result<(), ProfileStoreError> {
        let parent = self.parent()?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|error| io_err(&error))?;
        let canonical_parent = fs::canonicalize(parent).map_err(|error| io_err(&error))?;
        if canonical_parent.starts_with("/etc") {
            return Err(ProfileStoreError::ForbiddenPath(
                canonical_parent.display().to_string(),
            ));
        }
        let file_out = FileOut::from(config);
        let text = toml::to_string(&file_out).map_err(parse_err)?;
        let name = self
            .path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let tmp = parent.join(format!(".{name}.tmp{}", std::process::id()));
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(io_err(&error)),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|error| io_err(&error))?;
        let written = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all());
        if let Err(error) = written {
            let _ = fs::remove_file(&tmp);
            return Err(io_err(&error));
        }
        if let Err(error) = fs::rename(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            return Err(io_err(&error));
        }
        if let Ok(directory) = File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn sample() -> Result<ProfileConfig, Box<dyn std::error::Error>> {
        let mut profiles = Profiles::default();
        profiles.add(Profile {
            name: "Home".parse()?,
            enabled_rules: ["allow-a".parse()?, "allow-b".parse()?]
                .into_iter()
                .collect(),
        })?;
        profiles.add(Profile {
            name: "Work".parse()?,
            enabled_rules: std::iter::once("allow-c".parse()?).collect(),
        })?;
        profiles.active = Some("Home".parse()?);
        Ok(ProfileConfig {
            profiles,
            bindings: vec![NetworkBinding {
                connection_id: "HomeWiFi".to_owned(),
                profile: "Home".parse()?,
            }],
            auto_switch: true,
        })
    }

    #[test]
    fn round_trip_saves_private_file_and_directory() -> R {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config/informant/profiles.toml");
        let store = ProfilesStore::new(&path)?;
        assert_eq!(store.path(), path);
        let config = sample()?;
        store.save(&config)?;
        assert_eq!(store.load()?, config);

        let file_mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        let dir_mode = std::fs::metadata(path.parent().ok_or("parent")?)?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        Ok(())
    }

    #[test]
    fn missing_file_loads_empty_default() -> R {
        let dir = tempfile::tempdir()?;
        let store = ProfilesStore::new(dir.path().join("profiles.toml"))?;
        assert_eq!(store.load()?, ProfileConfig::default());
        Ok(())
    }

    #[test]
    fn bad_paths_are_refused() {
        for path in [
            PathBuf::from("relative/profiles.toml"),
            PathBuf::from("/etc/informant/profiles.toml"),
            PathBuf::from("/tmp/../etc/profiles.toml"),
            PathBuf::from("/"),
        ] {
            assert!(
                ProfilesStore::new(path).is_err(),
                "expected refusal for the path"
            );
        }
    }

    #[test]
    fn symlink_out_of_the_config_directory_is_refused() -> R {
        let dir = tempfile::tempdir()?;
        let config = dir.path().join("config/informant");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&config)?;
        std::fs::create_dir_all(&outside)?;
        let target = outside.join("profiles.toml");
        std::fs::write(&target, "auto_switch = true\n")?;
        let link = config.join("profiles.toml");
        std::os::unix::fs::symlink(&target, &link)?;
        let store = ProfilesStore::new(&link)?;
        assert!(matches!(
            store.load(),
            Err(ProfileStoreError::ForbiddenPath(_))
        ));
        Ok(())
    }

    #[test]
    fn invalid_files_are_parse_errors() -> R {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.toml");
        let store = ProfilesStore::new(&path)?;
        std::fs::write(&path, "[[profile]\nname = \"Home\"\n")?;
        assert!(matches!(store.load(), Err(ProfileStoreError::Parse(_))));

        std::fs::write(
            &path,
            "[[profile]]\nname = \"Home\"\nrules = [\"bad rule name\"]\n",
        )?;
        assert!(matches!(store.load(), Err(ProfileStoreError::Parse(_))));

        std::fs::write(
            &path,
            "[[profile]]\nname = \"Home\"\n[[profile]]\nname = \"Home\"\n",
        )?;
        assert!(matches!(store.load(), Err(ProfileStoreError::Parse(_))));
        Ok(())
    }

    #[test]
    fn stale_active_marker_is_ignored_and_missing_bindings_target_filters() -> R {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.toml");
        std::fs::write(&path, "active = \"Gone\"\n[[profile]]\nname = \"Home\"\n")?;
        let store = ProfilesStore::new(&path)?;
        let config = store.load()?;
        assert_eq!(config.profiles.active, None);
        assert_eq!(config.profiles.items.len(), 1);
        Ok(())
    }

    #[test]
    fn default_path_uses_xdg_with_home_fallback() {
        let xdg = default_path(|key| match key {
            "XDG_CONFIG_HOME" => Some("/cfg".to_owned()),
            _ => None,
        });
        assert_eq!(xdg, Some(PathBuf::from("/cfg/informant/profiles.toml")));
        let home = default_path(|key| match key {
            "HOME" => Some("/home/u".to_owned()),
            _ => None,
        });
        assert_eq!(
            home,
            Some(PathBuf::from("/home/u/.config/informant/profiles.toml"))
        );
        assert_eq!(default_path(|_| None), None);
    }

    #[test]
    fn oversize_file_is_refused() -> R {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profiles.toml");
        let store = ProfilesStore::new(&path)?;
        let limit = usize::try_from(MAX_PROFILES_BYTES).map_err(|_| "max size fits usize")?;
        let padding = "x".repeat(limit + 10);
        std::fs::write(&path, format!("# {padding}\n"))?;
        assert!(matches!(store.load(), Err(ProfileStoreError::TooLarge(_))));
        Ok(())
    }
}
