//! Notification sound policy, tone synthesis and the minimum-interval gate.
//!
//! Everything here is pure: waveforms are computed from sample indices, WAV
//! bytes are assembled in memory, and the rate limiter takes the current
//! instant as an argument. The agent writes the bytes under the runtime
//! directory and spawns the player; window processes never call this module.

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::application::settings::Settings;
use crate::domain::value::Verdict;

/// Samples per second in every synthesized tone.
pub const SAMPLE_RATE: u32 = 44_100;
/// Shortest time between two sounds; extra events are dropped.
pub const MIN_SOUND_INTERVAL: Duration = Duration::from_millis(250);
/// Peak amplitude of a synthesized tone as a fraction of full scale, leaving
/// headroom so no sample can clip.
pub const PEAK_AMPLITUDE: f64 = 0.35;
/// Events that play a sound by default.
pub const DEFAULT_SOUND_EVENTS: [SoundEvent; 2] = [SoundEvent::Prompt, SoundEvent::Denied];

/// A network event that can play a notification sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SoundEvent {
    /// A prompt was raised for the user.
    Prompt,
    /// A connection was denied or rejected.
    Denied,
    /// A connection was allowed; off by default because it is noisy.
    Allowed,
}

impl SoundEvent {
    /// Every event, in settings-page order.
    pub const ALL: [Self; 3] = [Self::Prompt, Self::Denied, Self::Allowed];

    /// The spelling used in `config.toml` and on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Denied => "denied",
            Self::Allowed => "allowed",
        }
    }

    /// The human label shown in Settings.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Prompt => "Prompt",
            Self::Denied => "Denied",
            Self::Allowed => "Allowed",
        }
    }
}

impl fmt::Display for SoundEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A sound-event string that names no known event.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("unknown sound event {0:?}")]
pub struct UnknownSoundEvent(pub String);

impl FromStr for SoundEvent {
    type Err = UnknownSoundEvent;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "prompt" => Ok(Self::Prompt),
            "denied" => Ok(Self::Denied),
            "allowed" => Ok(Self::Allowed),
            other => Err(UnknownSoundEvent(other.to_owned())),
        }
    }
}

/// Map a connection verdict to the sound event it produces.
#[must_use]
pub const fn event_for_verdict(verdict: Verdict) -> SoundEvent {
    match verdict {
        Verdict::Allow => SoundEvent::Allowed,
        Verdict::Deny | Verdict::Reject => SoundEvent::Denied,
    }
}

/// A synthesized notification tone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SoundTone {
    /// Two rising sine notes, 200 ms total; the default.
    #[default]
    Chime,
    /// A single short triangle blip, 90 ms.
    Blip,
}

impl SoundTone {
    /// Every tone, in settings-page order.
    pub const ALL: [Self; 2] = [Self::Chime, Self::Blip];

    /// The spelling used in `config.toml` and on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chime => "chime",
            Self::Blip => "blip",
        }
    }

    /// The human label shown in Settings.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Chime => "Chime",
            Self::Blip => "Blip",
        }
    }

    /// Exact length of the tone in milliseconds.
    #[must_use]
    pub const fn duration_millis(self) -> u32 {
        match self {
            Self::Chime => 200,
            Self::Blip => 90,
        }
    }
}

impl fmt::Display for SoundTone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A tone string that names no known tone.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("unknown sound tone {0:?}")]
pub struct UnknownSoundTone(pub String);

impl FromStr for SoundTone {
    type Err = UnknownSoundTone;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "chime" => Ok(Self::Chime),
            "blip" => Ok(Self::Blip),
            other => Err(UnknownSoundTone(other.to_owned())),
        }
    }
}

/// Which events make a sound and which tone they use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundConfig {
    /// Whether any sound plays at all.
    pub alerts: bool,
    /// Events that play a sound while alerts are on.
    pub events: Vec<SoundEvent>,
    /// Tone used for every event.
    pub tone: SoundTone,
}

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            alerts: false,
            events: DEFAULT_SOUND_EVENTS.to_vec(),
            tone: SoundTone::default(),
        }
    }
}

impl SoundConfig {
    /// Build the live configuration from the stored settings.
    #[must_use]
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            alerts: settings.sound_alerts,
            events: settings.sound_events.clone(),
            tone: settings.sound_tone,
        }
    }

    /// Whether `event` should play a sound under this configuration.
    #[must_use]
    pub fn should_play(&self, event: SoundEvent) -> bool {
        self.alerts && self.events.contains(&event)
    }
}

/// Minimum-interval gate: at most one sound per interval, extras dropped.
#[derive(Debug, Clone, Copy)]
pub struct RateLimiter {
    last: Option<Instant>,
    min_interval: Duration,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(MIN_SOUND_INTERVAL)
    }
}

impl RateLimiter {
    /// Build a limiter that allows one sound per `min_interval`.
    #[must_use]
    pub const fn new(min_interval: Duration) -> Self {
        Self {
            last: None,
            min_interval,
        }
    }

    /// Record a sound at `now` if the interval has elapsed since the last
    /// one. `now` is supplied by the caller so tests control time.
    pub fn allow(&mut self, now: Instant) -> bool {
        let allowed = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= self.min_interval);
        if allowed {
            self.last = Some(now);
        }
        allowed
    }
}

/// Number of PCM samples in `tone`.
#[must_use]
pub fn sample_count(tone: SoundTone) -> usize {
    let total = u64::from(SAMPLE_RATE).saturating_mul(u64::from(tone.duration_millis()));
    usize::try_from(total / 1000).unwrap_or(0)
}

/// Linear attack then linear decay; `position` and `total` are
/// seconds.
fn envelope(position: f64, total: f64) -> f64 {
    if total <= 0.0 {
        return 0.0;
    }
    let attack = (0.008 / total).min(0.25);
    let rise = (position / attack).clamp(0.0, 1.0);
    let fall = (1.0 - position / total).clamp(0.0, 1.0);
    rise * fall
}

fn sine_sample(position: f64, total: f64, freq: f64) -> f64 {
    let wave = (position * freq * std::f64::consts::TAU).sin();
    wave * envelope(position, total) * PEAK_AMPLITUDE
}

fn triangle_sample(position: f64, total: f64, freq: f64) -> f64 {
    let cycles = position * freq;
    let phase = cycles - cycles.floor();
    let wave = 4.0_f64.mul_add(-(phase - 0.5).abs(), 1.0);
    wave * envelope(position, total) * PEAK_AMPLITUDE
}

/// Synthesize `tone` as 16-bit mono PCM at [`SAMPLE_RATE`].
///
/// The result has exactly [`sample_count`] samples, starts at zero and
/// never exceeds [`PEAK_AMPLITUDE`] of full scale, so it cannot clip.
#[must_use]
pub fn synthesize(tone: SoundTone) -> Vec<i16> {
    let len = sample_count(tone);
    let rate = f64::from(SAMPLE_RATE);
    let total = f64::from(tone.duration_millis()) / 1000.0;
    let mut out = Vec::with_capacity(len);
    for index in 0..len {
        let time = f64::from(u32::try_from(index).unwrap_or(u32::MAX)) / rate;
        let value = match tone {
            SoundTone::Chime => {
                let half = total / 2.0;
                if time < half {
                    sine_sample(time, half, 880.0)
                } else {
                    sine_sample(time - half, half, 1318.5)
                }
            }
            SoundTone::Blip => triangle_sample(time, total, 660.0),
        };
        let scaled = (value * f64::from(i16::MAX)).round();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the amplitude is bounded to +/- 0.35 of full scale, well inside i16"
        )]
        let sample = scaled as i16;
        out.push(sample);
    }
    out
}

/// Encode `tone` as a complete mono 16-bit PCM WAV file in memory.
#[must_use]
pub fn wav_bytes(tone: SoundTone) -> Vec<u8> {
    let samples = synthesize(tone);
    let data_len = u32::try_from(samples.len().saturating_mul(2)).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + samples.len().saturating_mul(2));
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&data_len.saturating_add(36).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.saturating_mul(2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn event_and_tone_spellings_round_trip() -> R {
        for event in SoundEvent::ALL {
            assert_eq!(event.as_str().parse::<SoundEvent>()?, event);
            assert_eq!(event.to_string(), event.as_str());
        }
        for tone in SoundTone::ALL {
            assert_eq!(tone.as_str().parse::<SoundTone>()?, tone);
            assert_eq!(tone.to_string(), tone.as_str());
        }
        assert_eq!(
            "info".parse::<SoundEvent>(),
            Err(UnknownSoundEvent("info".into()))
        );
        assert_eq!(
            "gong".parse::<SoundTone>(),
            Err(UnknownSoundTone("gong".into()))
        );
        Ok(())
    }

    #[test]
    fn sound_decision_covers_every_config_combination() {
        for alerts in [false, true] {
            for mask in 0_u8..8 {
                let events: Vec<SoundEvent> = SoundEvent::ALL
                    .into_iter()
                    .enumerate()
                    .filter(|(bit, _)| mask & (1 << bit) != 0)
                    .map(|(_, event)| event)
                    .collect();
                let config = SoundConfig {
                    alerts,
                    events: events.clone(),
                    tone: SoundTone::Chime,
                };
                for event in SoundEvent::ALL {
                    let expected = alerts && events.contains(&event);
                    assert_eq!(
                        config.should_play(event),
                        expected,
                        "alerts={alerts} mask={mask} event={event:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn default_sound_config_is_off_with_prompt_and_denied() {
        let config = SoundConfig::from_settings(&Settings::default());
        assert!(!config.alerts);
        assert_eq!(config.events, vec![SoundEvent::Prompt, SoundEvent::Denied]);
        assert_eq!(config.tone, SoundTone::Chime);
        for event in SoundEvent::ALL {
            assert!(!config.should_play(event));
        }
    }

    #[test]
    fn rate_limiter_allows_one_sound_per_window() {
        let start = Instant::now();
        let mut limiter = RateLimiter::default();
        assert!(limiter.allow(start));
        assert!(!limiter.allow(start + Duration::from_millis(100)));
        assert!(!limiter.allow(start + Duration::from_millis(249)));
        assert!(limiter.allow(start + Duration::from_millis(250)));
        assert!(!limiter.allow(start + Duration::from_millis(300)));
        assert!(limiter.allow(start + Duration::from_millis(500)));
        // A clock that appears to move backwards does not panic or unlock.
        assert!(!limiter.allow(start + Duration::from_millis(400)));
    }

    #[test]
    fn synthesis_is_deterministic_bounded_and_exact_length() -> R {
        for tone in SoundTone::ALL {
            let first = synthesize(tone);
            let second = synthesize(tone);
            assert_eq!(first, second, "synthesis must be deterministic");
            assert_eq!(first.len(), sample_count(tone));
            assert_eq!(
                first.len(),
                usize::try_from(u64::from(SAMPLE_RATE) * u64::from(tone.duration_millis()) / 1000)?
            );
            assert_eq!(first.first(), Some(&0));
            assert!(
                first.iter().any(|sample| *sample != 0),
                "tone {tone} must not be silent"
            );
            let peak = first
                .iter()
                .map(|sample| f64::from(i32::from(*sample).abs()))
                .fold(0.0, f64::max);
            let cap = (f64::from(i16::MAX) * PEAK_AMPLITUDE).ceil();
            assert!(peak <= cap, "tone {tone} peaked at {peak}, cap {cap}");
            assert!(
                first
                    .iter()
                    .all(|sample| *sample != i16::MIN && *sample != i16::MAX),
                "tone {tone} must leave clipping headroom"
            );
        }
        Ok(())
    }

    #[test]
    fn wav_bytes_carry_a_valid_header_and_every_sample() -> R {
        for tone in SoundTone::ALL {
            let pcm = synthesize(tone);
            let bytes = wav_bytes(tone);
            assert_eq!(bytes.len(), 44 + pcm.len() * 2);
            assert_eq!(bytes.get(0..4), Some(&b"RIFF"[..]));
            assert_eq!(bytes.get(8..12), Some(&b"WAVE"[..]));
            assert_eq!(bytes.get(36..40), Some(&b"data"[..]));
            let data_len = u32::try_from(pcm.len() * 2)?;
            assert_eq!(bytes.get(40..44), Some(&data_len.to_le_bytes()[..]));
            let riff_len = u32::try_from(bytes.len() - 8)?;
            assert_eq!(bytes.get(4..8), Some(&riff_len.to_le_bytes()[..]));
            assert_eq!(bytes.get(24..28), Some(&SAMPLE_RATE.to_le_bytes()[..]));
            let data = bytes.get(44..).ok_or("pcm data")?;
            let (pairs, _) = data.as_chunks::<2>();
            let decoded: Vec<i16> = pairs.iter().map(|pair| i16::from_le_bytes(*pair)).collect();
            assert_eq!(decoded, pcm);
            assert_eq!(decoded.first(), Some(&0));
        }
        Ok(())
    }

    #[test]
    fn verdicts_map_to_denied_and_allowed() {
        assert_eq!(event_for_verdict(Verdict::Allow), SoundEvent::Allowed);
        assert_eq!(event_for_verdict(Verdict::Deny), SoundEvent::Denied);
        assert_eq!(event_for_verdict(Verdict::Reject), SoundEvent::Denied);
    }
}
