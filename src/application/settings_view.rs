//! Settings page view model: the control-to-key map and form parsing.
//!
//! Every persisted key has exactly one entry in [`Control`]. The drift-guard
//! test writes a fully populated [`Settings`] through the config adapter, reads
//! the TOML keys back and fails if the config keys and the controls disagree in
//! either direction. Adding a key therefore means touching, in order:
//! [`Settings`] and [`SettingsPatch`](crate::application::settings::SettingsPatch),
//! [`SettingsDto`](crate::application::ipc::SettingsDto) and
//! [`SettingsUpdateDto`](crate::application::ipc::SettingsUpdateDto), the
//! config adapter's `FileIn` and `save_settings`, a [`Control`] variant here,
//! and the markup and handler in `gui/settings`.

use crate::application::ipc::SettingsDto;
use crate::application::set_mode::ModeSetting;
use crate::application::settings::{Settings, SettingsPatch, ThemeSetting};
use crate::application::sound::{SoundEvent, SoundTone};
use crate::domain::blocklist::Refresh;

/// One control on the settings page, named by the config key it edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// Prompting mode.
    Mode,
    /// Pause filtering (writes `resume_filtering_at`).
    Pause,
    /// `GeoIP` database path.
    GeoipDatabase,
    /// Map home latitude (`[map] home_lat`).
    MapHomeLat,
    /// Map home longitude (`[map] home_lon`).
    MapHomeLon,
    /// Start-up splash toggle.
    Splash,
    /// Theme choice.
    Theme,
    /// Reduced motion preference.
    ReduceMotion,
    /// Prompt answer timeout.
    PromptTimeout,
    /// History row cap.
    HistoryMaxRows,
    /// History age cap.
    HistoryMaxAgeDays,
    /// Default blocklist refresh cadence.
    BlocklistRefresh,
    /// Notification-sound toggle.
    SoundAlerts,
    /// Events that play a notification sound.
    SoundEvents,
    /// Synthesized notification tone.
    SoundTone,
}

impl Control {
    /// Every control, in page order.
    pub const ALL: [Self; 15] = [
        Self::Mode,
        Self::Pause,
        Self::GeoipDatabase,
        Self::MapHomeLat,
        Self::MapHomeLon,
        Self::Splash,
        Self::Theme,
        Self::ReduceMotion,
        Self::PromptTimeout,
        Self::HistoryMaxRows,
        Self::HistoryMaxAgeDays,
        Self::BlocklistRefresh,
        Self::SoundAlerts,
        Self::SoundEvents,
        Self::SoundTone,
    ];

    /// The `config.toml` key the control writes (dots separate tables).
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Mode => "mode",
            Self::Pause => "resume_filtering_at",
            Self::GeoipDatabase => "geoip.database",
            Self::MapHomeLat => "map.home_lat",
            Self::MapHomeLon => "map.home_lon",
            Self::Splash => "splash",
            Self::Theme => "theme",
            Self::ReduceMotion => "reduce_motion",
            Self::PromptTimeout => "prompt_timeout_secs",
            Self::HistoryMaxRows => "history_max_rows",
            Self::HistoryMaxAgeDays => "history_max_age_days",
            Self::BlocklistRefresh => "blocklist.refresh",
            Self::SoundAlerts => "sound_alerts",
            Self::SoundEvents => "sound_events",
            Self::SoundTone => "sound_tone",
        }
    }
}

/// The text/number inputs of the settings form, as typed by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsFields {
    /// `GeoIP` database path; blank clears the key.
    pub geoip_database: String,
    /// Map home latitude in degrees; blank clears the home pin.
    pub map_home_lat: String,
    /// Map home longitude in degrees; blank clears the home pin.
    pub map_home_lon: String,
    /// Prompt timeout in seconds.
    pub prompt_timeout_secs: String,
    /// History row cap.
    pub history_max_rows: String,
    /// History retention in days.
    pub history_max_age_days: String,
}

impl SettingsFields {
    /// Prefill the form from the stored settings.
    #[must_use]
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            geoip_database: settings.geoip_database.clone().unwrap_or_default(),
            map_home_lat: settings
                .map_home_lat
                .map_or_else(String::new, |value| value.to_string()),
            map_home_lon: settings
                .map_home_lon
                .map_or_else(String::new, |value| value.to_string()),
            prompt_timeout_secs: settings.prompt_timeout_secs.to_string(),
            history_max_rows: settings.history_max_rows.to_string(),
            history_max_age_days: settings.history_max_age_days.to_string(),
        }
    }

    /// Turn the submitted fields into a patch. Every form field is sent on
    /// save, so clearing the `GeoIP` input sends the blank string that clears
    /// the key. Range checks stay with the agent so both sides cannot drift.
    ///
    /// # Errors
    /// Fails with a user-facing sentence when a number field is not a number.
    pub fn to_patch(&self) -> Result<SettingsPatch, String> {
        Ok(SettingsPatch {
            geoip_database: Some(self.geoip_database.clone()),
            map_home_lat: Some(parse_coordinate("Map home latitude", &self.map_home_lat)?),
            map_home_lon: Some(parse_coordinate("Map home longitude", &self.map_home_lon)?),
            prompt_timeout_secs: Some(parse_number("Prompt timeout", &self.prompt_timeout_secs)?),
            history_max_rows: Some(parse_number("History row limit", &self.history_max_rows)?),
            history_max_age_days: Some(parse_number(
                "History retention",
                &self.history_max_age_days,
            )?),
            ..SettingsPatch::default()
        })
    }
}

fn parse_number<T: std::str::FromStr>(label: &str, text: &str) -> Result<T, String> {
    text.trim()
        .parse::<T>()
        .map_err(|_| format!("{label} must be a whole number"))
}

fn parse_coordinate(label: &str, text: &str) -> Result<Option<f64>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<f64>()
        .map(Some)
        .map_err(|_| format!("{label} must be a number in degrees"))
}

/// Parse a snapshot's settings into the domain model. A newer agent may send
/// spellings this build does not know; they fall back to the defaults so the
/// window still opens.
#[must_use]
pub fn settings_from_dto(dto: &SettingsDto) -> Settings {
    let defaults = Settings::default();
    Settings {
        mode: dto.mode.parse::<ModeSetting>().unwrap_or(defaults.mode),
        resume_filtering_at: dto.resume_filtering_at,
        geoip_database: dto
            .geoip_database
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(str::to_owned),
        map_home_lat: dto
            .map_home_lat
            .filter(|value| value.is_finite() && (-90.0..=90.0).contains(value)),
        map_home_lon: dto
            .map_home_lon
            .filter(|value| value.is_finite() && (-180.0..=180.0).contains(value)),
        splash: dto.splash,
        theme: dto.theme.parse::<ThemeSetting>().unwrap_or(defaults.theme),
        reduce_motion: dto.reduce_motion,
        prompt_timeout_secs: dto.prompt_timeout_secs,
        history_max_rows: dto.history_max_rows,
        history_max_age_days: dto.history_max_age_days,
        blocklist_refresh: dto
            .blocklist_refresh
            .parse::<Refresh>()
            .unwrap_or(defaults.blocklist_refresh),
        sound_alerts: dto.sound_alerts,
        sound_events: parse_sound_events(&dto.sound_events, &defaults.sound_events),
        sound_tone: dto
            .sound_tone
            .parse::<SoundTone>()
            .unwrap_or(defaults.sound_tone),
    }
}

/// Parse the wire event list, dropping unknown spellings and duplicates. A
/// non-empty list with no known entry falls back to the defaults.
fn parse_sound_events(list: &[String], defaults: &[SoundEvent]) -> Vec<SoundEvent> {
    if list.is_empty() {
        return Vec::new();
    }
    let mut events = Vec::new();
    for text in list {
        if let Ok(event) = text.parse::<SoundEvent>()
            && !events.contains(&event)
        {
            events.push(event);
        }
    }
    if events.is_empty() {
        defaults.to_vec()
    } else {
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::secondary::config_file::ConfigFile;
    use crate::application::ipc::SettingsDto;
    use crate::application::settings::SettingsStore;
    use std::collections::BTreeSet;

    type R = Result<(), Box<dyn std::error::Error>>;

    /// Every field populated. This literal names every field on purpose:
    /// adding a field to `Settings` breaks compilation here until the drift
    /// guard below is updated, and forgetting a `Control` then fails the test.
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

    fn leaf_keys(table: &toml::Table, prefix: &str, out: &mut BTreeSet<String>) {
        for (key, value) in table {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            match value {
                toml::Value::Table(inner) => leaf_keys(inner, &path, out),
                _ => {
                    out.insert(path);
                }
            }
        }
    }

    #[test]
    fn every_config_key_has_a_control_and_every_control_names_a_config_key() -> R {
        let tmp = tempfile::tempdir()?;
        let file = ConfigFile::new(tmp.path().join("informant").join("config.toml"))?;
        file.save_settings(&full_settings())?;
        let table: toml::Table = toml::from_str(&std::fs::read_to_string(file.path())?)?;
        let mut keys = BTreeSet::new();
        leaf_keys(&table, "", &mut keys);

        let mut controls = BTreeSet::new();
        for control in Control::ALL {
            assert!(
                controls.insert(control.key().to_owned()),
                "two controls map to `{}`",
                control.key()
            );
        }

        let missing: Vec<&String> = keys.difference(&controls).collect();
        assert!(
            missing.is_empty(),
            "config keys exist with no settings control: {missing:?}"
        );
        let extra: Vec<&String> = controls.difference(&keys).collect();
        assert!(
            extra.is_empty(),
            "settings controls name no config key: {extra:?}"
        );
        assert_eq!(keys.len(), Control::ALL.len());
        Ok(())
    }

    #[test]
    fn form_fields_prefill_and_parse_into_a_patch() -> R {
        let settings = Settings {
            geoip_database: Some("/x/mmdb".into()),
            map_home_lat: Some(52.5),
            map_home_lon: Some(13.5),
            prompt_timeout_secs: 45,
            history_max_rows: 1_000,
            history_max_age_days: 7,
            ..Settings::default()
        };
        let fields = SettingsFields::from_settings(&settings);
        assert_eq!(fields.geoip_database, "/x/mmdb");
        assert_eq!(fields.map_home_lat, "52.5");
        assert_eq!(fields.map_home_lon, "13.5");
        assert_eq!(fields.prompt_timeout_secs, "45");
        assert_eq!(fields.history_max_rows, "1000");
        assert_eq!(fields.history_max_age_days, "7");
        let patch = fields.to_patch()?;
        let next = settings.with_patch(&patch)?;
        assert_eq!(next.prompt_timeout_secs, 45);
        assert_eq!(next.history_max_rows, 1_000);
        assert_eq!(next.history_max_age_days, 7);
        assert_eq!(next.geoip_database.as_deref(), Some("/x/mmdb"));
        assert_eq!(next.map_home_lat, Some(52.5));
        assert_eq!(next.map_home_lon, Some(13.5));

        let mut bad = fields.clone();
        bad.prompt_timeout_secs = "soon".into();
        let err = bad.to_patch().err().ok_or("accepted a bad number")?;
        assert!(err.contains("Prompt timeout"), "{err}");
        let mut blank = fields.clone();
        blank.geoip_database = "  ".into();
        let cleared = settings.with_patch(&blank.to_patch()?)?;
        assert_eq!(cleared.geoip_database, None);
        let mut clear_map = fields;
        clear_map.map_home_lat.clear();
        clear_map.map_home_lon.clear();
        let cleared_map = settings.with_patch(&clear_map.to_patch()?)?;
        assert_eq!(cleared_map.map_home_lat, None);
        assert_eq!(cleared_map.map_home_lon, None);
        let mut bad_coord = clear_map;
        bad_coord.map_home_lat = "north".into();
        let err = bad_coord
            .to_patch()
            .err()
            .ok_or("accepted a bad coordinate")?;
        assert!(err.contains("Map home latitude"), "{err}");
        Ok(())
    }

    #[test]
    fn snapshot_dto_parses_with_fallbacks_for_unknown_spellings() {
        let dto = SettingsDto {
            mode: "silent-deny".into(),
            resume_filtering_at: Some(42),
            geoip_database: Some(" /x/mmdb ".into()),
            geoip_enabled: true,
            map_home_lat: Some(52.5),
            map_home_lon: Some(250.0),
            splash: false,
            theme: "sepia".into(),
            reduce_motion: Some(true),
            prompt_timeout_secs: 45,
            history_max_rows: 1_000,
            history_max_age_days: 7,
            blocklist_refresh: "often".into(),
            sound_alerts: true,
            sound_events: vec!["allowed".into(), "bogus".into(), "allowed".into()],
            sound_tone: "gong".into(),
        };
        let settings = settings_from_dto(&dto);
        assert_eq!(settings.mode, ModeSetting::SilentDeny);
        assert_eq!(settings.resume_filtering_at, Some(42));
        assert_eq!(settings.geoip_database.as_deref(), Some("/x/mmdb"));
        assert_eq!(settings.map_home_lat, Some(52.5));
        assert_eq!(
            settings.map_home_lon, None,
            "out-of-range longitude is dropped"
        );
        assert!(!settings.splash);
        assert_eq!(settings.theme, ThemeSetting::System);
        assert_eq!(settings.reduce_motion, Some(true));
        assert_eq!(settings.prompt_timeout_secs, 45);
        assert_eq!(settings.history_max_rows, 1_000);
        assert_eq!(settings.history_max_age_days, 7);
        assert_eq!(settings.blocklist_refresh, Refresh::Daily);
        assert!(settings.sound_alerts);
        assert_eq!(settings.sound_events, vec![SoundEvent::Allowed]);
        assert_eq!(settings.sound_tone, SoundTone::Chime);
        // A list with no known event falls back to the defaults.
        let mut unknown = dto;
        unknown.sound_events = vec!["nope".into()];
        assert_eq!(
            settings_from_dto(&unknown).sound_events,
            Vec::<SoundEvent>::from([SoundEvent::Prompt, SoundEvent::Denied])
        );
        unknown.sound_events = Vec::new();
        assert_eq!(settings_from_dto(&unknown).sound_events, Vec::new());
    }
}
