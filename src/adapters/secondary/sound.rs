//! Notification-sound playback.
//!
//! The agent stays free of an audio stack: playback resolves the first
//! available of [`PLAYERS`] on `PATH`, writes the synthesized WAV under the
//! runtime directory once, then spawns the short-lived player on a helper
//! thread that reaps it. A missing player logs once and every failure is
//! swallowed so a broken audio setup can never disturb event handling.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use tracing::warn;

use crate::application::sound::{SoundTone, wav_bytes};

/// Players tried in order: `PipeWire`, `PulseAudio`, then `ALSA`.
pub const PLAYERS: [&str; 3] = ["pw-play", "paplay", "aplay"];

/// File mode for the runtime sound directory.
const DIR_MODE: u32 = 0o700;

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Resolve the first available player from a `PATH`-shaped value.
///
/// `PATH` entries are searched in order, and each entry is tried against
/// [`PLAYERS`] in preference order first: an installed `pw-play` wins over an
/// earlier `paplay` in a later directory only when both live on `PATH`.
#[must_use]
pub fn resolve_player(path_var: Option<&OsStr>) -> Option<PathBuf> {
    let path = path_var?;
    for player in PLAYERS {
        for dir in std::env::split_paths(path) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join(player);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolve the player from this process's `PATH`.
#[must_use]
pub fn resolve_player_from_env() -> Option<PathBuf> {
    resolve_player(std::env::var_os("PATH").as_deref())
}

fn first(counter: &AtomicU32) -> bool {
    counter
        .compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
}

/// Resets the in-flight flag when the helper thread finishes or unwinds.
struct InFlight(Arc<AtomicBool>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Spawns a short-lived WAV player without blocking the caller.
#[derive(Debug, Clone)]
pub struct SoundPlayer {
    dir: PathBuf,
    program: Option<PathBuf>,
    missing_warnings: Arc<AtomicU32>,
    failure_warnings: Arc<AtomicU32>,
    playing: Arc<AtomicBool>,
}

impl SoundPlayer {
    /// Build a player that writes tones under `dir` and invokes
    /// `program`; `None` models a system with no player installed.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, program: Option<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            program,
            missing_warnings: Arc::new(AtomicU32::new(0)),
            failure_warnings: Arc::new(AtomicU32::new(0)),
            playing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Resolve the player from `PATH` and write tones under `dir`.
    #[must_use]
    pub fn from_env(dir: impl Into<PathBuf>) -> Self {
        Self::new(dir, resolve_player_from_env())
    }

    /// Invoke an explicit command instead of resolving one from `PATH`.
    /// Tests inject a script here so no audio device is touched.
    #[must_use]
    pub fn with_command(dir: impl Into<PathBuf>, command: impl Into<PathBuf>) -> Self {
        Self::new(dir, Some(command.into()))
    }

    /// The WAV file written for `tone`.
    #[must_use]
    pub fn wav_path(&self, tone: SoundTone) -> PathBuf {
        self.dir.join(format!("sound-{}.wav", tone.as_str()))
    }

    /// Play `tone` without blocking the caller. Returns immediately; a
    /// missing player logs once and failing players are ignored.
    pub fn play(&self, tone: SoundTone) {
        let Some(program) = self.program.clone() else {
            if first(&self.missing_warnings) {
                warn!(
                    players = ?PLAYERS,
                    dir = %self.dir.display(),
                    "no notification sound player found on PATH; sounds stay silent"
                );
            }
            return;
        };
        if self.playing.swap(true, Ordering::AcqRel) {
            return;
        }
        let dir = self.dir.clone();
        let failures = Arc::clone(&self.failure_warnings);
        let guard = InFlight(Arc::clone(&self.playing));
        let spawned = std::thread::Builder::new()
            .name("informant-sound".into())
            .spawn(move || {
                let _guard = guard;
                play_blocking(&program, &dir, tone, &failures);
            });
        if spawned.is_err() {
            self.playing.store(false, Ordering::Release);
            if first(&self.failure_warnings) {
                warn!("could not start the notification sound thread; sounds stay silent");
            }
        }
    }

    /// Number of times the missing-player warning fired (always at most one).
    #[cfg(test)]
    pub(crate) fn missing_warnings(&self) -> u32 {
        self.missing_warnings.load(Ordering::Relaxed)
    }

    /// Number of write/spawn failures recorded.
    #[cfg(test)]
    pub(crate) fn failure_warnings(&self) -> u32 {
        self.failure_warnings.load(Ordering::Relaxed)
    }

    /// Whether a player helper thread is currently running.
    #[cfg(test)]
    pub(crate) fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }
}

fn play_blocking(program: &Path, dir: &Path, tone: SoundTone, failures: &AtomicU32) {
    let wav = dir.join(format!("sound-{}.wav", tone.as_str()));
    if !wav.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(DIR_MODE);
        let tmp = dir.join(format!(
            "sound-{}.wav.tmp-{}",
            tone.as_str(),
            std::process::id()
        ));
        let written = builder.create(dir).and_then(|()| {
            fs::write(&tmp, wav_bytes(tone))?;
            fs::rename(&tmp, &wav)
        });
        if let Err(error) = written {
            let _ = fs::remove_file(&tmp);
            if first(failures) {
                warn!(
                    %error,
                    dir = %dir.display(),
                    "cannot write the notification sound file; sounds stay silent"
                );
            }
            return;
        }
    }
    let child = Command::new(program)
        .arg(&wav)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        Ok(mut child) => {
            let _ = child.wait();
        }
        Err(error) => {
            if first(failures) {
                warn!(
                    %error,
                    program = %program.display(),
                    "cannot start the notification sound player; sounds stay silent"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    type R = Result<(), Box<dyn std::error::Error>>;

    fn write_executable(path: &Path) -> R {
        fs::write(path, "#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    fn path_of(dirs: &[&Path]) -> Result<std::ffi::OsString, Box<dyn std::error::Error>> {
        Ok(std::env::join_paths(dirs)?)
    }

    #[test]
    fn player_resolution_prefers_pipewire_then_pulse_then_alsa() -> R {
        assert_eq!(resolve_player(None), None);
        let tmp = tempfile::tempdir()?;
        let empty = tmp.path().join("empty");
        fs::create_dir(&empty)?;
        assert_eq!(resolve_player(Some(path_of(&[&empty])?.as_os_str())), None);

        // A non-executable file named pw-play is not a player.
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        fs::create_dir(&first)?;
        fs::create_dir(&second)?;
        fs::write(first.join("pw-play"), b"not executable")?;
        write_executable(&second.join("aplay"))?;
        let resolved = resolve_player(Some(path_of(&[&first, &second])?.as_os_str()));
        assert_eq!(resolved, Some(second.join("aplay")));

        // paplay is preferred over aplay regardless of directory order.
        write_executable(&first.join("paplay"))?;
        let resolved = resolve_player(Some(path_of(&[&first, &second])?.as_os_str()));
        assert_eq!(resolved, Some(first.join("paplay")));

        // pw-play wins once it is executable.
        write_executable(&second.join("pw-play"))?;
        let resolved = resolve_player(Some(path_of(&[&first, &second])?.as_os_str()));
        assert_eq!(resolved, Some(second.join("pw-play")));
        Ok(())
    }

    #[test]
    fn missing_player_logs_once_and_keeps_accepting_events() -> R {
        let tmp = tempfile::tempdir()?;
        let player = SoundPlayer::new(tmp.path().join("missing"), None);
        for _ in 0..4 {
            player.play(SoundTone::Chime);
        }
        assert_eq!(player.missing_warnings(), 1);
        assert_eq!(player.failure_warnings(), 0);
        assert!(!player.wav_path(SoundTone::Chime).exists());
        Ok(())
    }

    #[test]
    fn failing_player_is_swallowed_and_logged_once() -> R {
        let tmp = tempfile::tempdir()?;
        let command = tmp.path().join("no-such-player");
        let player = SoundPlayer::with_command(tmp.path().join("sounds"), command);
        player.play(SoundTone::Chime);
        let start = Instant::now();
        while player.failure_warnings() == 0 && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(player.failure_warnings(), 1);
        // The tone file was still written under the runtime directory.
        assert!(player.wav_path(SoundTone::Chime).exists());
        Ok(())
    }

    #[test]
    fn a_running_player_drops_new_sounds_until_it_finishes() -> R {
        let tmp = tempfile::tempdir()?;
        let log = tmp.path().join("player.log");
        let release = tmp.path().join("release");
        let script = tmp.path().join("blocking-player");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf 'start %s\\n' \"$1\" >> {:?}\nwhile [ ! -f {:?} ]; do sleep 0.01; done\nprintf 'end\\n' >> {:?}\n",
                log.display().to_string(),
                release.display().to_string(),
                log.display().to_string()
            ),
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        let sounds = tmp.path().join("runtime/informant");
        let player = SoundPlayer::with_command(&sounds, &script);
        player.play(SoundTone::Chime);
        let start = Instant::now();
        while !log.exists() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        player.play(SoundTone::Blip);
        std::thread::sleep(Duration::from_millis(100));
        let running = fs::read_to_string(&log)?;
        assert_eq!(
            running.lines().count(),
            1,
            "a new sound must be dropped while the player runs: {running:?}"
        );
        fs::write(&release, b"go")?;
        let start = Instant::now();
        while player.is_playing() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!player.is_playing(), "the blocked player did not finish");
        let finished = fs::read_to_string(&log)?;
        assert_eq!(finished.lines().count(), 2, "{finished:?}");
        player.play(SoundTone::Blip);
        let start = Instant::now();
        while (player.is_playing() || fs::read_to_string(&log)?.lines().count() < 4)
            && start.elapsed() < Duration::from_secs(2)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        let after = fs::read_to_string(&log)?;
        let lines: Vec<&str> = after.lines().collect();
        assert_eq!(lines.len(), 4, "{after:?}");
        assert!(
            lines
                .first()
                .is_some_and(|line| line.ends_with("sound-chime.wav"))
        );
        assert_eq!(lines.get(1), Some(&"end"));
        assert!(
            lines
                .get(2)
                .is_some_and(|line| line.ends_with("sound-blip.wav"))
        );
        assert_eq!(lines.get(3), Some(&"end"));
        Ok(())
    }

    #[test]
    fn injected_command_receives_the_wav_path() -> R {
        let tmp = tempfile::tempdir()?;
        let log = tmp.path().join("player.log");
        let script = tmp.path().join("fake-player");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$1\" >> {:?}\n",
                log.display().to_string()
            ),
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        let sounds = tmp.path().join("runtime/informant");
        let player = SoundPlayer::with_command(&sounds, &script);
        player.play(SoundTone::Blip);
        let start = Instant::now();
        while !log.exists() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let text = fs::read_to_string(&log)?;
        let expected = player.wav_path(SoundTone::Blip);
        assert_eq!(text.trim(), expected.display().to_string());
        assert!(expected.exists());
        assert_eq!(player.failure_warnings(), 0);
        assert_eq!(player.missing_warnings(), 0);
        Ok(())
    }
}
