//! Use case: switch between Alert, Silent and Deny-all and keep the choice
//! across restarts.
//!
//! The chosen mode lives in one place at run time, the [`ModeCell`]; the
//! gateway decorator reads it on every `AskRule`, so a switch takes effect for
//! the very next connection.

use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use thiserror::Error;

use crate::domain::prompt::Mode;
use crate::domain::value::Verdict;

/// The persisted spelling of a [`Mode`].
///
/// `Mode::Silent(Verdict::Reject)` has no setting of its own: it maps to
/// [`ModeSetting::SilentDeny`], because the settings file offers allow and
/// deny only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModeSetting {
    /// Ask the user.
    #[default]
    Alert,
    /// Allow everything once, silently.
    SilentAllow,
    /// Deny everything once, silently.
    SilentDeny,
    /// Deny everything once, and say so.
    DenyAll,
}

/// A mode string that names no known mode.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("unknown mode {0:?}")]
pub struct UnknownMode(pub String);

impl ModeSetting {
    /// The string written to the settings file.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Alert => "alert",
            Self::SilentAllow => "silent-allow",
            Self::SilentDeny => "silent-deny",
            Self::DenyAll => "deny-all",
        }
    }

    const fn to_bits(self) -> u8 {
        match self {
            Self::Alert => 0,
            Self::SilentAllow => 1,
            Self::SilentDeny => 2,
            Self::DenyAll => 3,
        }
    }

    const fn from_bits(bits: u8) -> Self {
        match bits {
            1 => Self::SilentAllow,
            2 => Self::SilentDeny,
            3 => Self::DenyAll,
            _ => Self::Alert,
        }
    }
}

impl FromStr for ModeSetting {
    type Err = UnknownMode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "alert" => Ok(Self::Alert),
            "silent-allow" => Ok(Self::SilentAllow),
            "silent-deny" => Ok(Self::SilentDeny),
            "deny-all" => Ok(Self::DenyAll),
            other => Err(UnknownMode(other.to_owned())),
        }
    }
}

impl From<ModeSetting> for Mode {
    fn from(setting: ModeSetting) -> Self {
        match setting {
            ModeSetting::Alert => Self::Alert,
            ModeSetting::SilentAllow => Self::Silent(Verdict::Allow),
            ModeSetting::SilentDeny => Self::Silent(Verdict::Deny),
            ModeSetting::DenyAll => Self::DenyAll,
        }
    }
}

impl From<Mode> for ModeSetting {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Alert => Self::Alert,
            Mode::Silent(Verdict::Allow) => Self::SilentAllow,
            Mode::Silent(Verdict::Deny | Verdict::Reject) => Self::SilentDeny,
            Mode::DenyAll => Self::DenyAll,
        }
    }
}

/// The settings the agent persists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AppConfig {
    /// The prompting mode.
    pub mode: ModeSetting,
    /// Unix seconds at which paused filtering must resume; `None` when not paused.
    pub resume_filtering_at: Option<i64>,
}

/// Why settings could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConfigError {
    /// The file system refused.
    #[error("config i/o: {0}")]
    Io(String),
    /// The file is not valid settings TOML.
    #[error("config parse: {0}")]
    Parse(String),
    /// The file exceeds the size cap.
    #[error("config file larger than {0} bytes")]
    TooLarge(u64),
    /// The path is not one the agent may use.
    #[error("config path not allowed: {0}")]
    ForbiddenPath(String),
}

/// Persistent settings. Synchronous: the files are tiny and callers on an
/// async runtime may wrap calls in `spawn_blocking`.
pub trait ModeStore: Sync {
    /// Read the settings; a missing file yields the defaults.
    ///
    /// # Errors
    /// Fails when the file exists but cannot be read or parsed.
    fn load(&self) -> Result<AppConfig, ConfigError>;
    /// Replace the settings atomically.
    ///
    /// # Errors
    /// Fails when the file cannot be written.
    fn save(&self, config: &AppConfig) -> Result<(), ConfigError>;
}

impl<T: ModeStore + Send> ModeStore for Arc<T> {
    fn load(&self) -> Result<AppConfig, ConfigError> {
        (**self).load()
    }
    fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        (**self).save(config)
    }
}

/// The single shared mutable cell holding the current mode.
///
/// Clones are handles to the same value. One writer ([`SetMode`]) and any
/// number of readers (the gateway); a relaxed atomic is enough because the
/// value carries no other data.
#[derive(Debug, Clone, Default)]
pub struct ModeCell {
    bits: Arc<AtomicU8>,
}

impl ModeCell {
    /// A cell holding `setting`.
    #[must_use]
    pub fn new(setting: ModeSetting) -> Self {
        Self {
            bits: Arc::new(AtomicU8::new(setting.to_bits())),
        }
    }

    /// The current setting.
    #[must_use]
    pub fn get(&self) -> ModeSetting {
        ModeSetting::from_bits(self.bits.load(Ordering::Relaxed))
    }

    /// The current mode as the domain sees it.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.get().into()
    }

    /// Replace the current setting.
    pub fn set(&self, setting: ModeSetting) {
        self.bits.store(setting.to_bits(), Ordering::Relaxed);
    }
}

/// Handler that switches and persists the mode.
#[derive(Debug)]
pub struct SetMode<S: ModeStore> {
    store: S,
    cell: ModeCell,
}

impl<S: ModeStore> SetMode<S> {
    /// Build the handler around the shared `cell`.
    pub const fn new(store: S, cell: ModeCell) -> Self {
        Self { store, cell }
    }

    /// Load the persisted mode into the cell at startup.
    ///
    /// # Errors
    /// Fails with the store's error; the cell keeps its value then.
    pub fn restore(&self) -> Result<ModeSetting, ConfigError> {
        let config = self.store.load()?;
        self.cell.set(config.mode);
        Ok(config.mode)
    }

    /// Switch to `mode`. Returns whether anything changed: setting the mode
    /// that is already active neither writes the file nor touches the cell.
    ///
    /// The file is written first, so a failed write leaves the running mode
    /// unchanged.
    ///
    /// # Errors
    /// Fails when the settings cannot be read or written.
    pub fn handle(&self, mode: ModeSetting) -> Result<bool, ConfigError> {
        if self.cell.get() == mode {
            return Ok(false);
        }
        let mut config = self.store.load()?;
        config.mode = mode;
        self.store.save(&config)?;
        self.cell.set(mode);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[derive(Default)]
    struct CountingStore {
        config: Mutex<AppConfig>,
        saves: AtomicU8,
        fail_save: std::sync::atomic::AtomicBool,
    }

    impl ModeStore for CountingStore {
        fn load(&self) -> Result<AppConfig, ConfigError> {
            self.config
                .lock()
                .map(|c| *c)
                .map_err(|e| ConfigError::Io(e.to_string()))
        }
        fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
            if self.fail_save.load(Ordering::Relaxed) {
                return Err(ConfigError::Io("disk full".into()));
            }
            self.saves.fetch_add(1, Ordering::Relaxed);
            *self
                .config
                .lock()
                .map_err(|e| ConfigError::Io(e.to_string()))? = *config;
            Ok(())
        }
    }

    #[test]
    fn mode_setting_round_trips_through_domain_mode() {
        for s in [
            ModeSetting::Alert,
            ModeSetting::SilentAllow,
            ModeSetting::SilentDeny,
            ModeSetting::DenyAll,
        ] {
            assert_eq!(ModeSetting::from(Mode::from(s)), s);
            assert_eq!(s.as_str().parse::<ModeSetting>(), Ok(s));
            assert_eq!(ModeSetting::from_bits(s.to_bits()), s);
        }
        assert_eq!(
            ModeSetting::from(Mode::Silent(Verdict::Reject)),
            ModeSetting::SilentDeny
        );
    }

    #[test]
    fn unknown_mode_string_is_a_typed_error() {
        assert_eq!(
            "paranoid".parse::<ModeSetting>(),
            Err(UnknownMode("paranoid".into()))
        );
    }

    #[test]
    fn set_mode_is_idempotent_and_writes_once() -> R {
        let store = CountingStore::default();
        let cell = ModeCell::default();
        let handler = SetMode::new(store, cell.clone());
        assert!(handler.handle(ModeSetting::SilentAllow)?);
        assert!(!handler.handle(ModeSetting::SilentAllow)?);
        assert_eq!(handler.store.saves.load(Ordering::Relaxed), 1);
        assert_eq!(cell.get(), ModeSetting::SilentAllow);
        assert_eq!(handler.store.load()?.mode, ModeSetting::SilentAllow);
        Ok(())
    }

    #[test]
    fn failed_save_keeps_the_running_mode() {
        let store = CountingStore::default();
        store.fail_save.store(true, Ordering::Relaxed);
        let cell = ModeCell::default();
        let handler = SetMode::new(store, cell.clone());
        assert!(matches!(
            handler.handle(ModeSetting::DenyAll),
            Err(ConfigError::Io(_))
        ));
        assert_eq!(cell.get(), ModeSetting::Alert);
    }

    #[test]
    fn restore_loads_persisted_mode_into_the_cell() -> R {
        let store = CountingStore::default();
        store.config.lock().map_err(|e| e.to_string())?.mode = ModeSetting::DenyAll;
        let cell = ModeCell::default();
        let handler = SetMode::new(store, cell.clone());
        assert_eq!(handler.restore()?, ModeSetting::DenyAll);
        assert_eq!(cell.mode(), Mode::DenyAll);
        Ok(())
    }

    #[test]
    fn set_mode_keeps_the_pause_time() -> R {
        let store = CountingStore::default();
        store
            .config
            .lock()
            .map_err(|e| e.to_string())?
            .resume_filtering_at = Some(99);
        let handler = SetMode::new(store, ModeCell::default());
        handler.handle(ModeSetting::SilentDeny)?;
        assert_eq!(handler.store.load()?.resume_filtering_at, Some(99));
        Ok(())
    }
}
