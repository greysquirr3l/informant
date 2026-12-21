//! Tracing setup: stderr, `RUST_LOG` aware, plain output when not a terminal.

use std::io::{IsTerminal, stderr};

use tracing_subscriber::EnvFilter;

/// Install the global subscriber. Defaults to `info`. When stderr is not a
/// terminal (journald, pipes) colours and timestamps are off: the journal adds
/// its own times. A second call is a no-op.
pub fn init() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let tty = stderr().is_terminal();
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(stderr)
        .with_ansi(tty)
        .with_target(false);
    if tty {
        builder.try_init().ok();
    } else {
        builder.without_time().try_init().ok();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn init_twice_is_harmless() {
        super::init();
        super::init();
    }
}
