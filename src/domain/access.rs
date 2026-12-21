//! Who may talk to the agent's local socket.

/// Whether a peer with `peer_uid` may use the agent run by `agent_uid`.
///
/// Default deny: only the agent's own user passes. Root is not special-cased;
/// a root process has no business on a per-user session socket, and the file
/// mode already keeps everyone else out.
///
/// # Examples
///
/// ```
/// use informant::domain::access::peer_allowed;
/// assert!(peer_allowed(1000, 1000));
/// assert!(!peer_allowed(0, 1000));
/// ```
#[must_use]
pub const fn peer_allowed(peer_uid: u32, agent_uid: u32) -> bool {
    peer_uid == agent_uid
}

#[cfg(test)]
mod tests {
    use super::peer_allowed;

    #[test]
    fn only_the_same_uid_passes() {
        let table = [
            (1000, 1000, true),
            (0, 0, true),
            (0, 1000, false),
            (1000, 0, false),
            (1001, 1000, false),
            (u32::MAX, 1000, false),
        ];
        for (peer, agent, want) in table {
            assert_eq!(peer_allowed(peer, agent), want, "peer {peer} agent {agent}");
        }
    }
}
