//! Settings model: every key `config.toml` can hold and how a window edits it.
//!
//! The settings page's drift guard derives its key list from this struct as
//! serialised by the config adapter, so a field added here without a control
//! fails the test. New keys default to the constant the code used before the
//! key existed, so nothing changes until someone changes the setting.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use thiserror::Error;

use crate::application::ipc::SettingsDto;
use crate::application::set_mode::{ConfigError, ModeSetting};
use crate::application::sound::{DEFAULT_SOUND_EVENTS, SoundEvent, SoundTone};
use crate::domain::blocklist::Refresh;
use crate::domain::prompt::PromptLimits;

/// Default prompt answer timeout in seconds.
pub const DEFAULT_PROMPT_TIMEOUT_SECS: u32 = 30;
/// Longest prompt timeout allowed: the daemon's 120 s deadline minus the 10 s
/// safety margin the prompt queue already applies.
pub const MAX_PROMPT_TIMEOUT_SECS: u32 = 110;
/// Default history cap in rows; matches the SQLite store's constant.
pub const DEFAULT_HISTORY_MAX_ROWS: u64 = 500_000;
/// Default history retention in days; matches the SQLite store's constant.
pub const DEFAULT_HISTORY_MAX_AGE_DAYS: u32 = 30;
/// Largest history row cap representable in TOML's signed 64-bit integers.
pub const MAX_HISTORY_ROWS: u64 = i64::MAX as u64;
/// Default cadence for new blocklist subscriptions.
pub const DEFAULT_BLOCKLIST_REFRESH: Refresh = Refresh::Daily;
/// Default splash setting (T19 owns the animation and its consumption).
pub const DEFAULT_SPLASH: bool = true;
/// Default notification-sound toggle: off until the user turns it on.
pub const DEFAULT_SOUND_ALERTS: bool = false;

/// Seconds in a day.
const SECS_PER_DAY: i64 = 86_400;
/// Nanoseconds in a second.
const NANOS_PER_SEC: i64 = 1_000_000_000;

/// The persisted theme choice: explicit light/dark, or follow the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeSetting {
    /// Light palette.
    Light,
    /// Dark palette.
    Dark,
    /// Ask the environment (falling back to dark); the default.
    #[default]
    System,
}

impl ThemeSetting {
    /// Every choice, in the order the settings page shows them.
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// The spelling used in `config.toml` and on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }
}

impl fmt::Display for ThemeSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A theme string that names no known choice.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("unknown theme {0:?}")]
pub struct UnknownTheme(pub String);

impl FromStr for ThemeSetting {
    type Err = UnknownTheme;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "light" => Ok(Self::Light),
            "dark" => Ok(Self::Dark),
            "system" => Ok(Self::System),
            other => Err(UnknownTheme(other.to_owned())),
        }
    }
}

/// Every persisted setting.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// The prompting mode.
    pub mode: ModeSetting,
    /// Unix seconds at which paused filtering resumes; `None` when running.
    pub resume_filtering_at: Option<i64>,
    /// Local `MaxMind` country database path (`[geoip] database`).
    pub geoip_database: Option<String>,
    /// Manual map home latitude in degrees (`[map] home_lat`), set with longitude.
    pub map_home_lat: Option<f64>,
    /// Manual map home longitude in degrees (`[map] home_lon`), set with latitude.
    pub map_home_lon: Option<f64>,
    /// Whether the monitor plays its start-up splash (T19).
    pub splash: bool,
    /// Theme choice; `system` falls back to the environment.
    pub theme: ThemeSetting,
    /// Reduced motion; `None` leaves the environment in charge.
    pub reduce_motion: Option<bool>,
    /// Seconds the user gets to answer a prompt (1 to 110).
    pub prompt_timeout_secs: u32,
    /// Maximum rows kept in the SQLite history.
    pub history_max_rows: u64,
    /// Maximum age of history rows in days.
    pub history_max_age_days: u32,
    /// Default cadence for new blocklist subscriptions.
    pub blocklist_refresh: Refresh,
    /// Whether notification sounds play at all.
    pub sound_alerts: bool,
    /// Events that play a notification sound.
    pub sound_events: Vec<SoundEvent>,
    /// Synthesized tone used for notification sounds.
    pub sound_tone: SoundTone,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: ModeSetting::default(),
            resume_filtering_at: None,
            geoip_database: None,
            map_home_lat: None,
            map_home_lon: None,
            splash: DEFAULT_SPLASH,
            theme: ThemeSetting::default(),
            reduce_motion: None,
            prompt_timeout_secs: DEFAULT_PROMPT_TIMEOUT_SECS,
            history_max_rows: DEFAULT_HISTORY_MAX_ROWS,
            history_max_age_days: DEFAULT_HISTORY_MAX_AGE_DAYS,
            blocklist_refresh: DEFAULT_BLOCKLIST_REFRESH,
            sound_alerts: DEFAULT_SOUND_ALERTS,
            sound_events: DEFAULT_SOUND_EVENTS.to_vec(),
            sound_tone: SoundTone::default(),
        }
    }
}

/// A settings value outside what the agent accepts.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SettingsError {
    /// A field's value is not acceptable.
    #[error("{field}: {reason}")]
    Invalid {
        /// The offending key.
        field: &'static str,
        /// Why it was refused.
        reason: &'static str,
    },
}

impl Settings {
    /// Check every ranged field. Values outside a range are refused instead of
    /// silently clamped so a window never shows one value and stores another.
    ///
    /// # Errors
    /// Fails with `Invalid` naming the field and the allowed range.
    pub fn validate(&self) -> Result<(), SettingsError> {
        if !(1..=MAX_PROMPT_TIMEOUT_SECS).contains(&self.prompt_timeout_secs) {
            return Err(SettingsError::Invalid {
                field: "prompt_timeout_secs",
                reason: "must be between 1 and 110 seconds",
            });
        }
        if self.history_max_rows == 0 {
            return Err(SettingsError::Invalid {
                field: "history_max_rows",
                reason: "must be at least 1",
            });
        }
        if self.history_max_rows > MAX_HISTORY_ROWS {
            return Err(SettingsError::Invalid {
                field: "history_max_rows",
                reason: "must fit in a signed 64-bit integer",
            });
        }
        if self.history_max_age_days == 0 {
            return Err(SettingsError::Invalid {
                field: "history_max_age_days",
                reason: "must be at least 1 day",
            });
        }
        if self
            .geoip_database
            .as_deref()
            .is_some_and(|path| path.contains('\0'))
        {
            return Err(SettingsError::Invalid {
                field: "geoip.database",
                reason: "must not contain a NUL byte",
            });
        }
        if self.map_home_lat.is_some() != self.map_home_lon.is_some() {
            let field = if self.map_home_lat.is_some() {
                "map.home_lat"
            } else {
                "map.home_lon"
            };
            return Err(SettingsError::Invalid {
                field,
                reason: "must be set together with the other map home coordinate",
            });
        }
        if let Some(lat) = self.map_home_lat
            && !(lat.is_finite() && (-90.0..=90.0).contains(&lat))
        {
            return Err(SettingsError::Invalid {
                field: "map.home_lat",
                reason: "must be between -90 and 90 degrees",
            });
        }
        if let Some(lon) = self.map_home_lon
            && !(lon.is_finite() && (-180.0..=180.0).contains(&lon))
        {
            return Err(SettingsError::Invalid {
                field: "map.home_lon",
                reason: "must be between -180 and 180 degrees",
            });
        }
        let mut seen = [false; SoundEvent::ALL.len()];
        for event in &self.sound_events {
            let slot = SoundEvent::ALL
                .iter()
                .position(|candidate| candidate == event);
            if let Some(slot) = slot {
                if let Some(flag) = seen.get_mut(slot) {
                    if *flag {
                        return Err(SettingsError::Invalid {
                            field: "sound_events",
                            reason: "must not repeat an event",
                        });
                    }
                    *flag = true;
                }
            } else {
                return Err(SettingsError::Invalid {
                    field: "sound_events",
                    reason: "names an unknown event",
                });
            }
        }

        Ok(())
    }

    /// Apply `patch` to a copy of these settings and validate the result.
    ///
    /// # Errors
    /// Fails when a patched value is outside its range; the original is kept.
    pub fn with_patch(&self, patch: &SettingsPatch) -> Result<Self, SettingsError> {
        let mut next = self.clone();
        if let Some(raw) = &patch.geoip_database {
            let trimmed = raw.trim();
            next.geoip_database = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if let Some(lat) = patch.map_home_lat {
            next.map_home_lat = lat;
        }
        if let Some(lon) = patch.map_home_lon {
            next.map_home_lon = lon;
        }
        if let Some(splash) = patch.splash {
            next.splash = splash;
        }
        if let Some(theme) = patch.theme {
            next.theme = theme;
        }
        if let Some(reduce_motion) = patch.reduce_motion {
            next.reduce_motion = reduce_motion;
        }
        if let Some(timeout) = patch.prompt_timeout_secs {
            next.prompt_timeout_secs = timeout;
        }
        if let Some(rows) = patch.history_max_rows {
            next.history_max_rows = rows;
        }
        if let Some(days) = patch.history_max_age_days {
            next.history_max_age_days = days;
        }
        if let Some(refresh) = patch.blocklist_refresh {
            next.blocklist_refresh = refresh;
        }
        if let Some(alerts) = patch.sound_alerts {
            next.sound_alerts = alerts;
        }
        if let Some(events) = &patch.sound_events {
            next.sound_events.clone_from(events);
        }
        if let Some(tone) = patch.sound_tone {
            next.sound_tone = tone;
        }
        next.validate()?;
        Ok(next)
    }

    /// Prompt queue limits with the configured user timeout and today's other
    /// limits.
    #[must_use]
    pub fn prompt_limits(&self) -> PromptLimits {
        PromptLimits {
            user_timeout_nanos: i64::from(self.prompt_timeout_secs) * NANOS_PER_SEC,
            ..PromptLimits::default()
        }
    }

    /// History retention in nanoseconds for the SQLite prune.
    #[must_use]
    pub fn history_max_age_nanos(&self) -> i64 {
        i64::from(self.history_max_age_days)
            .saturating_mul(SECS_PER_DAY)
            .saturating_mul(NANOS_PER_SEC)
    }

    /// The wire snapshot a settings window reads.
    #[must_use]
    pub fn to_dto(&self, mode: ModeSetting, geoip_enabled: bool) -> SettingsDto {
        SettingsDto {
            mode: mode.as_str().to_owned(),
            resume_filtering_at: self.resume_filtering_at,
            geoip_database: self.geoip_database.clone(),
            geoip_enabled,
            map_home_lat: self.map_home_lat,
            map_home_lon: self.map_home_lon,
            splash: self.splash,
            theme: self.theme.as_str().to_owned(),
            reduce_motion: self.reduce_motion,
            prompt_timeout_secs: self.prompt_timeout_secs,
            history_max_rows: self.history_max_rows,
            history_max_age_days: self.history_max_age_days,
            blocklist_refresh: self.blocklist_refresh.as_str().to_owned(),
            sound_alerts: self.sound_alerts,
            sound_events: self
                .sound_events
                .iter()
                .map(|event| event.as_str().to_owned())
                .collect(),
            sound_tone: self.sound_tone.as_str().to_owned(),
        }
    }
}

/// The fields a settings window can change in one request.
///
/// `mode` and `resume_filtering_at` are deliberately absent: they have their
/// own commands (`SetMode`, `PauseFiltering`, `ResumeFiltering`) so the running
/// mode and the persisted file change together. `None` means "leave alone".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsPatch {
    /// `[geoip] database`; an empty or blank string clears it.
    pub geoip_database: Option<String>,
    /// `[map] home_lat`; `Some(None)` clears the home pin.
    pub map_home_lat: Option<Option<f64>>,
    /// `[map] home_lon`; `Some(None)` clears the home pin.
    pub map_home_lon: Option<Option<f64>>,
    /// Whether to show the splash.
    pub splash: Option<bool>,
    /// Theme choice.
    pub theme: Option<ThemeSetting>,
    /// Reduced motion preference; `Some(None)` removes the key so the
    /// environment decides again.
    pub reduce_motion: Option<Option<bool>>,
    /// Prompt timeout in seconds.
    pub prompt_timeout_secs: Option<u32>,
    /// Maximum history rows.
    pub history_max_rows: Option<u64>,
    /// Maximum history age in days.
    pub history_max_age_days: Option<u32>,
    /// Default blocklist refresh cadence.
    pub blocklist_refresh: Option<Refresh>,
    /// Whether notification sounds play at all.
    pub sound_alerts: Option<bool>,
    /// Events that play a notification sound; replaces the whole list.
    pub sound_events: Option<Vec<SoundEvent>>,
    /// Synthesized tone used for notification sounds.
    pub sound_tone: Option<SoundTone>,
}

impl SettingsPatch {
    /// Whether the patch changes nothing, which is refused as malformed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.geoip_database.is_none()
            && self.map_home_lat.is_none()
            && self.map_home_lon.is_none()
            && self.splash.is_none()
            && self.theme.is_none()
            && self.reduce_motion.is_none()
            && self.prompt_timeout_secs.is_none()
            && self.history_max_rows.is_none()
            && self.history_max_age_days.is_none()
            && self.blocklist_refresh.is_none()
            && self.sound_alerts.is_none()
            && self.sound_events.is_none()
            && self.sound_tone.is_none()
    }
}

/// Persistent settings, written by the agent only.
pub trait SettingsStore: Sync {
    /// Read every setting; missing keys take their defaults.
    ///
    /// # Errors
    /// Fails when the file exists but cannot be read or parsed.
    fn load_settings(&self) -> Result<Settings, ConfigError>;
    /// Merge `settings` into the file, preserving keys this build does not know.
    ///
    /// # Errors
    /// Fails when the file is malformed or cannot be written.
    fn save_settings(&self, settings: &Settings) -> Result<(), ConfigError>;
}

impl<T: SettingsStore + Send> SettingsStore for Arc<T> {
    fn load_settings(&self) -> Result<Settings, ConfigError> {
        (**self).load_settings()
    }

    fn save_settings(&self, settings: &Settings) -> Result<(), ConfigError> {
        (**self).save_settings(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn defaults_match_the_constants_the_code_used_before() {
        let settings = Settings::default();
        assert_eq!(settings.mode, ModeSetting::Alert);
        assert_eq!(settings.resume_filtering_at, None);
        assert_eq!(settings.geoip_database, None);
        assert_eq!(settings.map_home_lat, None);
        assert_eq!(settings.map_home_lon, None);
        assert!(settings.splash);
        assert_eq!(settings.theme, ThemeSetting::System);
        assert_eq!(settings.reduce_motion, None);
        assert_eq!(settings.prompt_timeout_secs, 30);
        assert_eq!(
            settings.prompt_limits().user_timeout_nanos,
            PromptLimits::default().user_timeout_nanos
        );
        assert_eq!(settings.prompt_limits().max_open, 32);
        assert_eq!(settings.prompt_limits().max_retained_answered, 500);
        assert_eq!(settings.history_max_rows, 500_000);
        assert_eq!(
            settings.history_max_age_nanos(),
            30 * 86_400 * 1_000_000_000
        );
        assert_eq!(settings.blocklist_refresh, Refresh::Daily);
        assert!(!settings.sound_alerts);
        assert_eq!(
            settings.sound_events,
            vec![SoundEvent::Prompt, SoundEvent::Denied]
        );
        assert_eq!(settings.sound_tone, SoundTone::Chime);
    }

    #[test]
    fn theme_spellings_round_trip() -> R {
        for theme in ThemeSetting::ALL {
            assert_eq!(theme.as_str().parse::<ThemeSetting>()?, theme);
            assert_eq!(theme.to_string(), theme.as_str());
        }
        assert_eq!(
            "sepia".parse::<ThemeSetting>(),
            Err(UnknownTheme("sepia".into()))
        );
        Ok(())
    }

    #[test]
    fn patch_changes_every_field_and_clears_geoip_on_blank() -> R {
        let patch = SettingsPatch {
            geoip_database: Some("  /home/u/Geo.mmdb  ".into()),
            map_home_lat: Some(Some(52.5)),
            map_home_lon: Some(Some(13.5)),
            splash: Some(false),
            theme: Some(ThemeSetting::Light),
            reduce_motion: Some(Some(true)),
            prompt_timeout_secs: Some(45),
            history_max_rows: Some(1_000),
            history_max_age_days: Some(7),
            blocklist_refresh: Some(Refresh::Weekly),
            sound_alerts: Some(true),
            sound_events: Some(vec![SoundEvent::Allowed, SoundEvent::Prompt]),
            sound_tone: Some(SoundTone::Blip),
        };
        let next = Settings::default().with_patch(&patch)?;
        assert_eq!(next.geoip_database.as_deref(), Some("/home/u/Geo.mmdb"));
        assert_eq!(next.map_home_lat, Some(52.5));
        assert_eq!(next.map_home_lon, Some(13.5));
        assert!(!next.splash);
        assert_eq!(next.theme, ThemeSetting::Light);
        assert_eq!(next.reduce_motion, Some(true));
        assert_eq!(next.prompt_timeout_secs, 45);
        assert_eq!(next.history_max_rows, 1_000);
        assert_eq!(next.history_max_age_days, 7);
        assert_eq!(next.blocklist_refresh, Refresh::Weekly);
        assert!(next.sound_alerts);
        assert_eq!(
            next.sound_events,
            vec![SoundEvent::Allowed, SoundEvent::Prompt]
        );
        assert_eq!(next.sound_tone, SoundTone::Blip);
        let cleared = next.with_patch(&SettingsPatch {
            geoip_database: Some("   ".into()),
            map_home_lat: Some(None),
            map_home_lon: Some(None),
            reduce_motion: Some(None),
            ..SettingsPatch::default()
        })?;
        assert_eq!(cleared.geoip_database, None);
        assert_eq!(cleared.map_home_lat, None);
        assert_eq!(cleared.map_home_lon, None);
        assert_eq!(cleared.reduce_motion, None);
        Ok(())
    }

    #[test]
    fn out_of_range_values_are_refused() {
        assert_eq!(
            Settings {
                prompt_timeout_secs: 0,
                ..Settings::default()
            }
            .validate(),
            Err(SettingsError::Invalid {
                field: "prompt_timeout_secs",
                reason: "must be between 1 and 110 seconds"
            })
        );
        assert!(
            Settings {
                prompt_timeout_secs: MAX_PROMPT_TIMEOUT_SECS + 1,
                ..Settings::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            Settings {
                history_max_rows: 0,
                ..Settings::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            Settings {
                history_max_age_days: 0,
                ..Settings::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            Settings {
                geoip_database: Some("bad\0path".into()),
                ..Settings::default()
            }
            .validate()
            .is_err()
        );
        assert_eq!(
            Settings {
                sound_events: vec![SoundEvent::Prompt, SoundEvent::Prompt],
                ..Settings::default()
            }
            .validate(),
            Err(SettingsError::Invalid {
                field: "sound_events",
                reason: "must not repeat an event"
            })
        );
        for bad in [
            Settings {
                map_home_lat: Some(90.1),
                map_home_lon: Some(0.0),
                ..Settings::default()
            },
            Settings {
                map_home_lat: Some(0.0),
                map_home_lon: Some(-180.1),
                ..Settings::default()
            },
            Settings {
                map_home_lat: Some(f64::NAN),
                map_home_lon: Some(0.0),
                ..Settings::default()
            },
            Settings {
                map_home_lat: Some(10.0),
                map_home_lon: None,
                ..Settings::default()
            },
            Settings {
                map_home_lat: None,
                map_home_lon: Some(10.0),
                ..Settings::default()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        assert!(
            Settings {
                map_home_lat: Some(-90.0),
                map_home_lon: Some(180.0),
                ..Settings::default()
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn empty_patch_is_detected() {
        assert!(SettingsPatch::default().is_empty());
        assert!(
            !SettingsPatch {
                splash: Some(true),
                ..SettingsPatch::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn dto_carries_every_key_and_the_geoip_capability() {
        let settings = Settings {
            resume_filtering_at: Some(42),
            geoip_database: Some("/x/mmdb".into()),
            map_home_lat: Some(52.5),
            map_home_lon: Some(13.5),
            splash: false,
            theme: ThemeSetting::Dark,
            reduce_motion: Some(true),
            prompt_timeout_secs: 20,
            history_max_rows: 9,
            history_max_age_days: 3,
            blocklist_refresh: Refresh::Hourly,
            sound_alerts: true,
            sound_events: vec![SoundEvent::Denied, SoundEvent::Allowed],
            sound_tone: SoundTone::Blip,
            mode: ModeSetting::SilentDeny,
        };
        let dto = settings.to_dto(ModeSetting::DenyAll, false);
        assert_eq!(dto.mode, "deny-all");
        assert_eq!(dto.resume_filtering_at, Some(42));
        assert_eq!(dto.geoip_database.as_deref(), Some("/x/mmdb"));
        assert_eq!(dto.map_home_lat, Some(52.5));
        assert_eq!(dto.map_home_lon, Some(13.5));
        assert!(!dto.geoip_enabled);
        assert!(!dto.splash);
        assert_eq!(dto.theme, "dark");
        assert_eq!(dto.reduce_motion, Some(true));
        assert_eq!(dto.prompt_timeout_secs, 20);
        assert_eq!(dto.history_max_rows, 9);
        assert_eq!(dto.history_max_age_days, 3);
        assert_eq!(dto.blocklist_refresh, "hourly");
        assert!(dto.sound_alerts);
        assert_eq!(
            dto.sound_events,
            vec!["denied".to_owned(), "allowed".to_owned()]
        );
        assert_eq!(dto.sound_tone, "blip");
    }
}
