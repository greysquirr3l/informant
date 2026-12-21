//! `ClientConfig` from `Subscribe` into a daemon snapshot, and our reply.

use super::pb;
use crate::application::sync_config::DaemonSnapshot;
use crate::domain::rule::Rule;

/// A daemon with more rules than this is almost certainly misbehaving; the
/// rest are skipped and counted rather than held in memory.
const MAX_RULES: usize = 10_000;

/// Parse the announced state. Invalid rules are skipped and counted.
pub(super) fn snapshot(config: pb::ClientConfig) -> DaemonSnapshot {
    let total = config.rules.len();
    let mut rules = Vec::with_capacity(total.min(MAX_RULES));
    for rule in config.rules.into_iter().take(MAX_RULES) {
        if let Ok(rule) = Rule::try_from(rule) {
            rules.push(rule);
        }
    }
    let skipped = total - rules.len();
    DaemonSnapshot {
        hostname: config.name,
        kernel_version: config.version,
        firewall_running: config.is_firewall_running,
        config_json: config.config,
        log_level: config.log_level,
        rules,
        skipped_rules: u32::try_from(skipped).unwrap_or(u32::MAX),
    }
}

/// The reply to `Subscribe`.
///
/// The daemon reads exactly one thing from it: `DefaultAction` inside
/// `config` (protocol.md 6.2). Echoing the daemon's own config text keeps its
/// installed default action unchanged; overriding it is a policy decision for
/// the mode/settings task, not for the transport.
pub(super) fn reply(request: &pb::ClientConfig) -> pb::ClientConfig {
    pb::ClientConfig {
        id: request.id,
        name: "informant".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        is_firewall_running: request.is_firewall_running,
        config: request.config.clone(),
        log_level: request.log_level,
        rules: Vec::new(),
        system_firewall: None,
    }
}
