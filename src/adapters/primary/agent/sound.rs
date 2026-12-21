//! Agent-side sound gate: live configuration, minimum interval and playback.
//!
//! Event paths call [`SoundAlerts::trigger`], which decides from the cached
//! [`SoundConfig`], drops extra sounds inside the rate-limit window and hands
//! the chosen tone to the playback adapter. Nothing here blocks on I/O.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::adapters::secondary::sound::SoundPlayer;
use crate::application::sound::{RateLimiter, SoundConfig, SoundEvent, event_for_verdict};
use crate::domain::value::Verdict;

use super::state::lock;

/// Shared sound gate used by every agent event path.
#[derive(Debug)]
pub(crate) struct SoundAlerts {
    config: Mutex<SoundConfig>,
    limiter: Mutex<RateLimiter>,
    player: SoundPlayer,
}

impl SoundAlerts {
    /// Build the gate from the startup settings and a player adapter.
    pub(crate) fn new(config: SoundConfig, player: SoundPlayer) -> Arc<Self> {
        Arc::new(Self {
            config: Mutex::new(config),
            limiter: Mutex::new(RateLimiter::default()),
            player,
        })
    }

    /// Replace the live configuration after the settings were updated.
    pub(crate) fn set_config(&self, config: SoundConfig) {
        *lock(&self.config) = config;
    }

    /// Play `event` if the settings select it and the rate limit allows it.
    pub(crate) fn trigger(&self, event: SoundEvent) {
        let tone = {
            let config = lock(&self.config);
            if !config.should_play(event) {
                return;
            }
            config.tone
        };
        {
            let mut limiter = lock(&self.limiter);
            if !limiter.allow(Instant::now()) {
                return;
            }
        }
        self.player.play(tone);
    }

    /// Play the sound for a connection verdict.
    pub(crate) fn play_verdict(&self, verdict: Verdict) {
        self.trigger(event_for_verdict(verdict));
    }
}
