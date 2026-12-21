//! Wire messages shared by the agent and the window processes.
//!
//! Newline-delimited JSON, one [`Envelope`] per line. Everything here is plain
//! strings and numbers: the server turns them into domain value objects at its
//! edge (see `ipc_parse`), and clients never need domain types to talk to the
//! agent. This module does no I/O and has no async runtime dependency.

use std::fmt;

use serde::de::{self, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// Version carried in every envelope. A different value is refused.
pub const PROTOCOL_VERSION: u32 = 1;

/// Longest accepted line, newline excluded. Enforced when reading.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// Error codes used in [`Response::Error`].
pub mod code {
    /// The line was not valid JSON for this protocol.
    pub const MALFORMED: &str = "malformed";
    /// The request parsed but a value in it is not acceptable.
    pub const INVALID: &str = "invalid";
    /// The envelope version is not supported.
    pub const UNSUPPORTED_VERSION: &str = "unsupported_version";
    /// The line exceeded [`super::MAX_LINE_BYTES`]; the connection is closed.
    pub const TOO_LARGE: &str = "too_large";
    /// A limit (subscribers, connections) is reached.
    pub const BUSY: &str = "busy";
    /// The thing asked about does not exist (or no longer needs an answer).
    pub const NOT_FOUND: &str = "not_found";
    /// The daemon or another dependency is not available.
    pub const UNAVAILABLE: &str = "unavailable";
    /// The command failed.
    pub const FAILED: &str = "failed";
}

/// Accepted `mode` strings of [`Request::SetMode`].
pub mod mode {
    /// Ask the user.
    pub const ALERT: &str = "alert";
    /// Allow everything silently.
    pub const SILENT_ALLOW: &str = "silent-allow";
    /// Deny everything silently.
    pub const SILENT_DENY: &str = "silent-deny";
    /// Reject everything silently.
    pub const SILENT_REJECT: &str = "silent-reject";
    /// Deny every connection.
    pub const DENY_ALL: &str = "deny-all";
}

/// Accepted `scope` strings of [`Request::AnswerPrompt`].
pub mod scope {
    /// This process to this host.
    pub const PROCESS_AND_HOST: &str = "process-and-host";
    /// This process to any subdomain of the domain.
    pub const PROCESS_AND_DOMAIN: &str = "process-and-domain";
    /// This process to this port.
    pub const PROCESS_AND_PORT: &str = "process-and-port";
    /// This process, anywhere.
    pub const PROCESS_ANY: &str = "process-any";
    /// Any process to this host.
    pub const HOST_ANY_PROCESS: &str = "host-any-process";
}

/// One line on the wire. Unknown fields are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope<T> {
    /// Protocol version, [`PROTOCOL_VERSION`].
    pub v: u32,
    /// Request id chosen by the client; replies and pushed events echo it.
    pub id: u64,
    /// The payload.
    pub body: T,
}

impl<T> Envelope<T> {
    /// Wrap `body` at the current protocol version.
    pub const fn new(id: u64, body: T) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id,
            body,
        }
    }
}

/// Just the id of a line that failed full parsing, so the error reply can
/// still name the request.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct IdOnly {
    /// The request id.
    pub id: u64,
}

/// What a window asks of the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Current state in one reply.
    Snapshot(NoArgs),
    /// Start receiving [`Response::Event`] pushes on this connection.
    SubscribeEvents(NoArgs),
    /// Read the rendered view of one prompt (open or retained).
    PromptView {
        /// Prompt to describe.
        prompt_id: u64,
    },
    /// Answer a pending prompt.
    AnswerPrompt {
        /// Prompt to answer.
        prompt_id: u64,
        /// One of the [`scope`] strings.
        scope: String,
        /// `allow`, `deny` or `reject`.
        verdict: String,
        /// `once`, `until restart`, `always` or a duration such as `5m`.
        duration: String,
    },
    /// Switch the prompting mode.
    SetMode {
        /// One of the [`mode`] strings.
        mode: String,
    },
    /// Enable or disable a rule.
    ToggleRule {
        /// Rule name.
        name: String,
        /// Target state.
        enabled: bool,
    },
    /// Add or replace a rule.
    SaveRule {
        /// The rule.
        rule: RuleDto,
    },
    /// Delete a rule.
    DeleteRule {
        /// Rule name.
        name: String,
    },
    /// Activate a profile.
    SwitchProfile {
        /// Profile name.
        name: String,
    },
    /// List profiles, bindings, auto-switch state and the current network.
    ListProfiles(NoArgs),
    /// Create a profile or replace its enabled rule set.
    SaveProfile {
        /// Profile name.
        name: String,
        /// Rule names enabled under this profile.
        rules: Vec<String>,
    },
    /// Delete a profile and its network bindings.
    DeleteProfile {
        /// Profile name.
        name: String,
    },
    /// Map a `NetworkManager` connection id to a profile for auto-switch.
    SetNetworkBinding {
        /// `NetworkManager` connection id (for example a Wi-Fi SSID).
        connection_id: String,
        /// Profile to activate on that connection.
        profile: String,
    },
    /// Remove the binding for a connection id.
    RemoveNetworkBinding {
        /// `NetworkManager` connection id.
        connection_id: String,
    },
    /// Turn network auto-switch on or off (opt-in).
    SetAutoSwitch {
        /// Whether auto-switch is enabled.
        enabled: bool,
    },
    /// Fetch a blocklist subscription again.
    RefreshBlocklist {
        /// Subscription name.
        name: String,
    },
    /// List blocklist subscriptions and the bundled suggestions.
    ListBlocklists(NoArgs),
    /// Enable or disable a blocklist subscription.
    SetBlocklistEnabled {
        /// Subscription name.
        name: String,
        /// Target state.
        enabled: bool,
    },
    /// Add a blocklist subscription (stored disabled until enabled).
    AddBlocklist {
        /// Display name; the agent canonicalises it to a slug.
        name: String,
        /// `https://` list URL.
        url: String,
        /// `hosts`, `domains`, `ips` or `nets`.
        kind: String,
        /// `hourly`, `daily` or `weekly`.
        refresh: String,
    },
    /// Stop filtering for a while.
    PauseFiltering {
        /// Minutes, at least one.
        minutes: u32,
    },
    /// List every rule the daemon has loaded.
    ListRules(NoArgs),
    /// List recently denied connections, newest first.
    RecentlyDenied(NoArgs),
    /// Allow a recently denied connection once or with a permanent rule.
    AllowDenied {
        /// Entry id from [`DeniedDto::id`].
        id: u64,
        /// `once` or `always`.
        duration: String,
    },
    /// Open a related window through the agent's owned launcher.
    OpenWindow {
        /// `monitor` or `rules`.
        target: String,
    },
}

/// The body of a request that takes no arguments.
///
/// A unit variant would let serde accept stray fields next to the tag; this
/// type refuses them, which keeps the protocol closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct NoArgs {}

impl<'de> Deserialize<'de> for NoArgs {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Empty;

        impl<'de> Visitor<'de> for Empty {
            type Value = NoArgs;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a request with no fields")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<NoArgs, A::Error> {
                if map.next_key::<IgnoredAny>()?.is_some() {
                    return Err(de::Error::custom("unexpected field"));
                }
                Ok(NoArgs {})
            }
        }

        deserializer.deserialize_map(Empty)
    }
}

impl Request {
    /// `Snapshot`.
    #[must_use]
    pub const fn snapshot() -> Self {
        Self::Snapshot(NoArgs {})
    }

    /// `SubscribeEvents`.
    #[must_use]
    pub const fn subscribe_events() -> Self {
        Self::SubscribeEvents(NoArgs {})
    }

    /// `ListRules`.
    #[must_use]
    pub const fn list_rules() -> Self {
        Self::ListRules(NoArgs {})
    }

    /// `ListProfiles`.
    #[must_use]
    pub const fn list_profiles() -> Self {
        Self::ListProfiles(NoArgs {})
    }

    /// `PromptView`.
    #[must_use]
    pub const fn prompt_view(prompt_id: u64) -> Self {
        Self::PromptView { prompt_id }
    }

    /// Whether repeating this request would change something. Only these are
    /// recorded for replay; reads always run fresh.
    #[must_use]
    pub const fn is_command(&self) -> bool {
        !matches!(
            self,
            Self::Snapshot(_)
                | Self::SubscribeEvents(_)
                | Self::ListRules(_)
                | Self::ListProfiles(_)
                | Self::ListBlocklists(_)
                | Self::RecentlyDenied(_)
                | Self::PromptView { .. }
        )
    }
}

/// What the agent sends back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    /// The command was accepted.
    Ok,
    /// Reply to [`Request::Snapshot`].
    Snapshot(SnapshotDto),
    /// Reply to [`Request::ListRules`].
    Rules(RuleListDto),
    /// Reply to [`Request::PromptView`].
    PromptView(PromptViewDto),
    /// Reply to [`Request::ListBlocklists`].
    Blocklists(BlocklistsDto),
    /// Reply to [`Request::ListProfiles`].
    Profiles(ProfilesDto),
    /// Reply to [`Request::RecentlyDenied`].
    RecentlyDenied(DeniedListDto),
    /// A live event, pushed after [`Request::SubscribeEvents`].
    Event(EventDto),
    /// The subscriber fell behind and was dropped: reconnect and re-read state.
    Resync,
    /// The request failed. `code` is one of [`code`].
    Error {
        /// Machine-readable reason.
        code: String,
        /// Human-readable detail.
        message: String,
    },
}

impl Response {
    /// Build an error reply.
    pub fn error(code: &str, message: impl Into<String>) -> Self {
        Self::Error {
            code: code.to_owned(),
            message: message.into(),
        }
    }
}

/// A rule as sent by a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleDto {
    /// File-name-safe name.
    pub name: String,
    /// Free text.
    #[serde(default)]
    pub description: String,
    /// Evaluated only when true.
    pub enabled: bool,
    /// Wins immediately when it matches.
    #[serde(default)]
    pub precedence: bool,
    /// Suppress match logging.
    #[serde(default)]
    pub nolog: bool,
    /// `allow`, `deny` or `reject`.
    pub action: String,
    /// Lifetime, same syntax as [`Request::AnswerPrompt::duration`].
    pub duration: String,
    /// Condition.
    pub operator: OperatorDto,
    /// Creation time, unix seconds (the window owns the clock).
    pub created: i64,
}

/// An operator as sent by a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorDto {
    /// `simple`, `regexp`, `network`, `lists` or `list`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Operand in the daemon's spelling, such as `dest.host`.
    #[serde(default)]
    pub operand: String,
    /// Literal, pattern, CIDR or list directory.
    #[serde(default)]
    pub data: String,
    /// Case-sensitive comparison.
    #[serde(default)]
    pub sensitive: bool,
    /// Sub-operators of a `list`.
    #[serde(default)]
    pub list: Vec<Self>,
}

/// Every rule the agent knows, as answered to [`Request::ListRules`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RuleListDto {
    /// Loaded rules, in the daemon's order. An empty list means the daemon
    /// really has no rules; "cannot answer" is [`Response::Error`].
    pub rules: Vec<RuleDto>,
}

/// Connection counters from the daemon's last `Ping`.
///
/// The same three numbers the tray tooltip shows (`TrayState::counts`); a
/// later assembly task fills this from `ingest_stats::StatsSnapshot`
/// (`accepted` becomes `allowed`, `dropped` becomes `denied`). Until then it
/// is zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CountsDto {
    /// Connections seen since the daemon started.
    pub connections: u64,
    /// Connections accepted.
    pub allowed: u64,
    /// Connections dropped.
    pub denied: u64,
}

/// One open prompt in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDto {
    /// Prompt id.
    pub prompt_id: u64,
    /// Process path.
    pub process: String,
    /// Destination host or ip with port.
    pub destination: String,
    /// Seconds since the prompt opened, computed by the agent.
    pub age_secs: u64,
}

/// One scope choice of a prompt view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeOptionDto {
    /// One of the [`scope`] strings.
    pub scope: String,
    /// Display label produced by the domain.
    pub label: String,
    /// Whether the domain preselects it.
    pub selected: bool,
}

/// One duration choice of a prompt view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurationOptionDto {
    /// The duration in its wire spelling.
    pub duration: String,
    /// Display label produced by the domain.
    pub label: String,
    /// Whether the domain preselects it.
    pub selected: bool,
}

/// The domain-built view of one prompt, as sent to the prompt window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptViewDto {
    /// Prompt id.
    pub prompt_id: u64,
    /// File name of the process path.
    pub app_name: String,
    /// Full process path.
    pub process_path: String,
    /// `<app> wants to connect to <host or ip>`.
    pub headline: String,
    /// `host:port (protocol)`.
    pub destination: String,
    /// `+N` when N other prompts are open.
    pub pending_badge: Option<String>,
    /// Resolution status, e.g. `auto-answered 3 minutes ago`.
    pub status_line: Option<String>,
    /// Applicable scope radios.
    pub scope_options: Vec<ScopeOptionDto>,
    /// Duration dropdown entries.
    pub duration_options: Vec<DurationOptionDto>,
}

/// Agent state for a window that just opened.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SnapshotDto {
    /// Current mode string.
    pub mode: String,
    /// Whether the daemon stream is attached.
    pub daemon_online: bool,
    /// Active profile, if any.
    pub profile: Option<String>,
    /// Open prompts, oldest first.
    pub pending: Vec<PendingDto>,
    /// Connection counters; zero until the agent holds a `StatsSnapshot`
    /// (a later assembly task). Defaulted so an older agent still parses.
    #[serde(default)]
    pub counts: CountsDto,
    /// Rules loaded by the daemon, from the same `StatsSnapshot`; zero until
    /// that holder exists.
    #[serde(default)]
    pub rules: u64,
}

/// One subscription in [`BlocklistsDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlocklistDto {
    /// Slug.
    pub name: String,
    /// `https://` list URL.
    pub url: String,
    /// `hosts`, `domains`, `ips` or `nets`.
    pub kind: String,
    /// `hourly`, `daily` or `weekly`.
    pub refresh: String,
    /// Unix seconds of the last successful fetch, if any.
    pub last_fetched: Option<i64>,
    /// Entries accepted at the last fetch.
    pub entry_count: u32,
    /// Whether the subscription is enabled.
    pub enabled: bool,
}

/// One curated suggestion in [`BlocklistsDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlocklistSuggestionDto {
    /// Display name.
    pub name: String,
    /// `https://` list URL.
    pub url: String,
    /// `hosts`, `domains`, `ips` or `nets`.
    pub kind: String,
    /// `hourly`, `daily` or `weekly`.
    pub refresh: String,
    /// One-line description.
    pub description: String,
    /// `malware`, `advertising` or `fraud`.
    pub topic: String,
    /// Always false: nothing is enabled without the user's action.
    pub enabled_by_default: bool,
}

/// Reply body of [`Request::ListBlocklists`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlocklistsDto {
    /// Stored subscriptions.
    pub subscriptions: Vec<BlocklistDto>,
    /// Curated suggestions, never enabled automatically.
    pub suggestions: Vec<BlocklistSuggestionDto>,
}

/// One profile in [`ProfilesDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileDto {
    /// Profile name.
    pub name: String,
    /// Rule names enabled under this profile.
    pub rules: Vec<String>,
    /// Whether this is the active profile.
    pub active: bool,
}

/// One network binding in [`ProfilesDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkBindingDto {
    /// `NetworkManager` connection id.
    pub connection_id: String,
    /// Profile activated on that connection.
    pub profile: String,
}

/// Reply body of [`Request::ListProfiles`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfilesDto {
    /// Profiles in stored order.
    pub profiles: Vec<ProfileDto>,
    /// Active profile, if any.
    pub active: Option<String>,
    /// Whether network auto-switch is opted in.
    pub auto_switch: bool,
    /// Network bindings in stored order.
    pub bindings: Vec<NetworkBindingDto>,
    /// `NetworkManager` connection id of the primary connection, if known.
    pub current_network: Option<String>,
}

/// One recently denied connection in [`DeniedListDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeniedDto {
    /// Entry id the allow commands refer to.
    pub id: u64,
    /// `<app> -> <host>:<port>` label produced by the agent.
    pub label: String,
}

/// Reply body of [`Request::RecentlyDenied`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeniedListDto {
    /// Denied entries, newest first, capped by the agent.
    pub items: Vec<DeniedDto>,
}

/// A live connection event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventDto {
    /// Event time, unix nanoseconds.
    pub time_nanos: i64,
    /// Process path.
    pub process: String,
    /// Destination host or ip.
    pub destination: String,
    /// Destination port.
    pub port: u16,
    /// Protocol name.
    pub protocol: String,
    /// `allow`, `deny` or `reject`.
    pub verdict: String,
    /// Rule that decided, if any.
    pub rule: Option<String>,
}

/// Failure to encode a message.
pub type EncodeError = serde_json::Error;

/// Serialise `envelope` as one line (with the trailing newline) into `out`,
/// which is cleared first so callers can reuse one buffer.
///
/// # Errors
/// Fails only if serialisation itself fails.
pub fn encode_line<T: Serialize>(
    envelope: &Envelope<T>,
    out: &mut Vec<u8>,
) -> Result<(), EncodeError> {
    out.clear();
    serde_json::to_writer(&mut *out, envelope)?;
    out.push(b'\n');
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn request_round_trips_in_the_documented_shape() -> R {
        let env = Envelope::new(
            7,
            Request::AnswerPrompt {
                prompt_id: 3,
                scope: scope::PROCESS_ANY.into(),
                verdict: "allow".into(),
                duration: "5m".into(),
            },
        );
        let mut out = Vec::new();
        encode_line(&env, &mut out)?;
        assert!(out.ends_with(b"\n"));
        let back: Envelope<Request> = serde_json::from_slice(&out)?;
        assert_eq!(back, env);
        let text = String::from_utf8(out)?;
        assert!(text.contains(r#""type":"answer_prompt""#), "{text}");
        Ok(())
    }

    #[test]
    fn unknown_variant_and_field_are_rejected() {
        let variant = r#"{"v":1,"id":1,"body":{"type":"format_disk"}}"#;
        assert!(serde_json::from_str::<Envelope<Request>>(variant).is_err());
        let field = r#"{"v":1,"id":1,"body":{"type":"snapshot","extra":1}}"#;
        assert!(serde_json::from_str::<Envelope<Request>>(field).is_err());
        let outer = r#"{"v":1,"id":1,"body":{"type":"snapshot"},"x":1}"#;
        assert!(serde_json::from_str::<Envelope<Request>>(outer).is_err());
    }

    #[test]
    fn only_state_changing_requests_are_commands() {
        assert!(!Request::snapshot().is_command());
        assert!(!Request::subscribe_events().is_command());
        assert!(!Request::list_rules().is_command());
        assert!(!Request::prompt_view(1).is_command());
        assert!(!Request::ListBlocklists(NoArgs {}).is_command());
        assert!(!Request::RecentlyDenied(NoArgs {}).is_command());
        assert!(
            Request::AllowDenied {
                id: 1,
                duration: "once".into(),
            }
            .is_command()
        );
        assert!(
            Request::OpenWindow {
                target: "rules".into(),
            }
            .is_command()
        );
        assert!(Request::PauseFiltering { minutes: 1 }.is_command());
        assert!(
            Request::SetBlocklistEnabled {
                name: "x".into(),
                enabled: false,
            }
            .is_command()
        );
        assert!(
            Request::AddBlocklist {
                name: "x".into(),
                url: "https://example.com/l".into(),
                kind: "hosts".into(),
                refresh: "daily".into(),
            }
            .is_command()
        );
    }

    #[test]
    fn blocklist_requests_round_trip() -> R {
        let requests = [
            Request::ListBlocklists(NoArgs {}),
            Request::RefreshBlocklist {
                name: "My List".into(),
            },
            Request::SetBlocklistEnabled {
                name: "My List".into(),
                enabled: true,
            },
            Request::AddBlocklist {
                name: "My List".into(),
                url: "https://example.com/list.txt".into(),
                kind: "hosts".into(),
                refresh: "weekly".into(),
            },
        ];
        for request in requests {
            let env = Envelope::new(9, request);
            let mut out = Vec::new();
            encode_line(&env, &mut out)?;
            let back: Envelope<Request> = serde_json::from_slice(&out)?;
            assert_eq!(back, env);
        }
        let reply = Envelope::new(
            4,
            Response::Blocklists(BlocklistsDto {
                subscriptions: vec![BlocklistDto {
                    name: "My-List".into(),
                    url: "https://example.com/list.txt".into(),
                    kind: "hosts".into(),
                    refresh: "daily".into(),
                    last_fetched: Some(10),
                    entry_count: 3,
                    enabled: true,
                }],
                suggestions: vec![BlocklistSuggestionDto {
                    name: "Suggested".into(),
                    url: "https://example.com/s.txt".into(),
                    kind: "domains".into(),
                    refresh: "weekly".into(),
                    description: "Example".into(),
                    topic: "advertising".into(),
                    enabled_by_default: false,
                }],
            }),
        );
        let mut out = Vec::new();
        encode_line(&reply, &mut out)?;
        let back: Envelope<Response> = serde_json::from_slice(&out)?;
        assert_eq!(back, reply);
        Ok(())
    }

    #[test]
    fn rule_list_round_trips() -> R {
        let envelope = Envelope::new(3, Response::Rules(RuleListDto::default()));
        let mut out = Vec::new();
        encode_line(&envelope, &mut out)?;
        let text = String::from_utf8(out)?;
        assert!(text.contains(r#""type":"rules""#), "{text}");
        let back: Envelope<Response> = serde_json::from_str(&text)?;
        assert_eq!(back, envelope);
        Ok(())
    }
}
