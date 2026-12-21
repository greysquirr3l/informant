//! Per-connection memory of recent commands, so a repeated request id is
//! answered from the record instead of running twice.

use std::collections::VecDeque;

use crate::application::ipc::{Request, Response};

/// Most commands remembered per connection.
pub(super) const REPLAY_CAPACITY: usize = 256;

/// What a lookup found.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Lookup<'a> {
    /// Never seen (or already evicted): run it.
    Fresh,
    /// Same id, same request: send this stored reply.
    Replay(&'a Response),
    /// Same id, different request: a client bug, refuse.
    Conflict,
}

/// Ring of the last [`REPLAY_CAPACITY`] commands of one connection. The
/// oldest entry is evicted on insert once full, and everything goes when the
/// connection closes, so a client that must retry across a reconnect gets one
/// extra execution (commands are written to tolerate that).
#[derive(Debug, Default)]
pub(super) struct ReplayCache {
    entries: VecDeque<(u64, Request, Response)>,
}

impl ReplayCache {
    pub(super) fn lookup(&self, id: u64, request: &Request) -> Lookup<'_> {
        match self.entries.iter().find(|(seen, _, _)| *seen == id) {
            None => Lookup::Fresh,
            Some((_, stored, reply)) if stored == request => Lookup::Replay(reply),
            Some(_) => Lookup::Conflict,
        }
    }

    pub(super) fn record(&mut self, id: u64, request: Request, response: Response) {
        if self.entries.len() >= REPLAY_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back((id, request, response));
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_replays_and_reuse_conflicts() {
        let mut cache = ReplayCache::default();
        let req = Request::PauseFiltering { minutes: 5 };
        assert_eq!(cache.lookup(1, &req), Lookup::Fresh);
        cache.record(1, req.clone(), Response::Ok);
        assert_eq!(cache.lookup(1, &req), Lookup::Replay(&Response::Ok));
        assert_eq!(
            cache.lookup(1, &Request::PauseFiltering { minutes: 6 }),
            Lookup::Conflict
        );
    }

    #[test]
    fn oldest_entry_is_evicted_at_capacity() {
        let mut cache = ReplayCache::default();
        let req = Request::PauseFiltering { minutes: 1 };
        for id in 0..(REPLAY_CAPACITY as u64 + 10) {
            cache.record(id, req.clone(), Response::Ok);
        }
        assert_eq!(cache.len(), REPLAY_CAPACITY);
        assert_eq!(cache.lookup(0, &req), Lookup::Fresh);
        assert_eq!(
            cache.lookup(REPLAY_CAPACITY as u64 + 9, &req),
            Lookup::Replay(&Response::Ok)
        );
    }
}
