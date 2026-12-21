//! Wall clock for the agent runtime: seconds for rules and modes, nanoseconds
//! for prompts and events. Both come from the same source so timestamps agree.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::application::ask_rule::Clock;
use crate::application::prompt_flow::NanoClock;

/// Wall clock backed by `SystemTime`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SystemClock;

fn unix_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
        })
}

impl Clock for SystemClock {
    fn now_secs(&self) -> i64 {
        unix_nanos() / 1_000_000_000
    }
}

impl NanoClock for SystemClock {
    fn now_nanos(&self) -> i64 {
        unix_nanos()
    }
}
