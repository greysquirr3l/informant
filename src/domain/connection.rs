//! Connection aggregate as reported by the daemon's `AskRule` request.

use std::fmt;
use std::net::IpAddr;

use super::value::{Host, Pid, Port, ProcessPath, Protocol, Uid, Verdict};

/// Heavy per-process data, boxed on [`Connection`] so list rows stay small.
///
/// The environment is optional and **redacted**: neither `Debug` nor
/// `Display` ever prints a variable value.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ProcessDetail {
    /// argv of the process.
    pub args: Vec<String>,
    /// Working directory, if known.
    pub cwd: Option<String>,
    /// `(algorithm, hex digest)` pairs, e.g. `("process.hash.md5", "...")`;
    /// only populated when the daemon has checksums enabled.
    pub checksums: Vec<(String, String)>,
    /// Full environment (`NAME`, value). `None` when not captured.
    pub env: Option<Vec<(String, String)>>,
    /// Parent chain as `(path, pid)`, nearest parent first.
    pub tree: Vec<(ProcessPath, Pid)>,
}

impl ProcessDetail {
    /// Value of environment variable `name`, if the environment was captured
    /// and contains it. Intended for rule matching, never for display.
    #[must_use]
    pub fn env_value(&self, name: &str) -> Option<&str> {
        self.env
            .as_ref()?
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// Checksum for the given algorithm key (suffix match, e.g. `md5`).
    #[must_use]
    pub fn checksum(&self, algo: &str) -> Option<&str> {
        self.checksums
            .iter()
            .find(|(k, _)| k == algo || k.ends_with(&format!(".{algo}")))
            .map(|(_, v)| v.as_str())
    }
}

impl fmt::Debug for ProcessDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env = self
            .env
            .as_ref()
            .map(|e| format!("<redacted: {} variables>", e.len()));
        f.debug_struct("ProcessDetail")
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("checksums", &self.checksums)
            .field("env", &env)
            .field("tree", &self.tree)
            .finish()
    }
}

impl fmt::Display for ProcessDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.args.join(" "))?;
        if let Some(cwd) = &self.cwd {
            write!(f, " (cwd {cwd})")?;
        }
        if let Some(env) = &self.env {
            write!(f, " [env redacted: {} variables]", env.len())?;
        }
        Ok(())
    }
}

/// One connection attempt, as asked about by the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    /// Transport protocol.
    pub protocol: Protocol,
    /// Source address.
    pub src_ip: IpAddr,
    /// Source port (0 for ICMP).
    pub src_port: Port,
    /// Destination address.
    pub dst_ip: IpAddr,
    /// Destination host from the daemon's DNS tracker, if any.
    pub dst_host: Option<Host>,
    /// Destination port (0 for ICMP).
    pub dst_port: Port,
    /// Owning user (may be unknown).
    pub uid: Uid,
    /// Owning process (may be unknown).
    pub pid: Pid,
    /// Executable path; `None` when the process is unknown.
    pub process_path: Option<ProcessPath>,
    /// Args, cwd, checksums, env and process tree.
    pub detail: Option<Box<ProcessDetail>>,
}

impl Connection {
    /// The command line (`argv` joined by spaces), if known and non-empty.
    #[must_use]
    pub fn command_line(&self) -> Option<String> {
        let d = self.detail.as_ref()?;
        if d.args.is_empty() {
            None
        } else {
            Some(d.args.join(" "))
        }
    }
}

/// Compact row for the event list: no heavy process detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRow {
    /// Executable path (shared allocation).
    pub process: Option<ProcessPath>,
    /// Destination host, if resolved.
    pub host: Option<Host>,
    /// Destination address.
    pub ip: IpAddr,
    /// Destination port.
    pub port: Port,
    /// Protocol.
    pub protocol: Protocol,
    /// What was decided.
    pub verdict: Verdict,
    /// Event time, unix nanoseconds (supplied by the caller, never read here).
    pub timestamp_nanos: i64,
}

impl EventRow {
    /// Build a row from a connection and the decision taken.
    #[must_use]
    pub fn new(conn: &Connection, verdict: Verdict, timestamp_nanos: i64) -> Self {
        Self {
            process: conn.process_path.clone(),
            host: conn.dst_host.clone(),
            ip: conn.dst_ip,
            port: conn.dst_port,
            protocol: conn.protocol,
            verdict,
            timestamp_nanos,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn event_row_is_compact() -> R {
        assert!(size_of::<EventRow>() <= 128, "{}", size_of::<EventRow>());
        let conn = Connection {
            protocol: Protocol::Udp,
            src_ip: "10.0.0.2".parse()?,
            src_port: Port(1),
            dst_ip: "1.1.1.1".parse()?,
            dst_host: Some("one.one.one.one".parse()?),
            dst_port: Port(53),
            uid: Uid(1),
            pid: Pid(2),
            process_path: None,
            detail: None,
        };
        let row = EventRow::new(&conn, Verdict::Allow, 5);
        assert_eq!(row.port, Port(53));
        assert_eq!(row.timestamp_nanos, 5);
        Ok(())
    }

    #[test]
    fn env_is_redacted_in_debug_and_display() {
        let d = ProcessDetail {
            args: vec!["curl".into()],
            env: Some(vec![("SECRET_TOKEN".into(), "hunter2-value".into())]),
            ..ProcessDetail::default()
        };
        let conn_dbg = format!("{d:?} {d}");
        assert!(!conn_dbg.contains("hunter2-value"));
        assert!(conn_dbg.contains("redacted"));
        assert_eq!(d.env_value("SECRET_TOKEN"), Some("hunter2-value"));
    }

    #[test]
    fn connection_debug_does_not_leak_env() -> R {
        let conn = Connection {
            protocol: Protocol::Tcp,
            src_ip: "10.0.0.2".parse()?,
            src_port: Port(1234),
            dst_ip: "1.1.1.1".parse()?,
            dst_host: None,
            dst_port: Port(443),
            uid: Uid(1000),
            pid: Pid(1),
            process_path: None,
            detail: Some(Box::new(ProcessDetail {
                env: Some(vec![("K".into(), "leaky-secret".into())]),
                ..ProcessDetail::default()
            })),
        };
        assert!(!format!("{conn:?}").contains("leaky-secret"));
        assert_eq!(conn.command_line(), None);
        Ok(())
    }
}
