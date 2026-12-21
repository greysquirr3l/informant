//! Conversions between generated wire types and domain values.
//!
//! Inbound messages are parsed once here (`TryFrom`); outbound domain values
//! are rendered with `From`. Generated types never leave this module tree.

use std::collections::HashMap;
use std::net::IpAddr;

use super::error::ConvertError;
use super::pb;
use crate::domain::connection::{Connection, ProcessDetail};
use crate::domain::rule::{Operand, Operator, OperatorType, Rule};
use crate::domain::value::{
    Host, Pid, Port, ProcessPath, Protocol, RuleDuration, RuleName, Uid, Verdict,
};

fn port(field: &'static str, value: u32) -> Result<Port, ConvertError> {
    u16::try_from(value)
        .map(Port)
        .map_err(|_| ConvertError::Port { field, value })
}

/// Map entries sorted by key so the result does not depend on hash order.
fn sorted(map: HashMap<String, String>) -> Vec<(String, String)> {
    let mut v: Vec<_> = map.into_iter().collect();
    v.sort_unstable();
    v
}

impl TryFrom<pb::Connection> for Connection {
    type Error = ConvertError;

    fn try_from(c: pb::Connection) -> Result<Self, Self::Error> {
        let protocol = c
            .protocol
            .parse::<Protocol>()
            .map_err(ConvertError::Protocol)?;
        let src_ip = c
            .src_ip
            .parse::<IpAddr>()
            .map_err(|_| ConvertError::SrcIp)?;
        let dst_ip = c
            .dst_ip
            .parse::<IpAddr>()
            .map_err(|_| ConvertError::DstIp)?;
        let src_port = port("src_port", c.src_port)?;
        let dst_port = port("dst_port", c.dst_port)?;
        let dst_host = if c.dst_host.is_empty() {
            None
        } else {
            Some(c.dst_host.parse::<Host>().map_err(ConvertError::DstHost)?)
        };
        let process_path = if c.process_path.is_empty() {
            None
        } else {
            Some(
                c.process_path
                    .parse::<ProcessPath>()
                    .map_err(ConvertError::ProcessPath)?,
            )
        };

        // Entries with an empty path (processes the daemon could not resolve)
        // are skipped rather than failing the whole prompt.
        let mut tree = Vec::with_capacity(c.process_tree.len());
        for entry in c.process_tree {
            if entry.key.is_empty() {
                continue;
            }
            let path = entry
                .key
                .parse::<ProcessPath>()
                .map_err(ConvertError::ProcessTree)?;
            tree.push((path, Pid(entry.value)));
        }

        let cwd = (!c.process_cwd.is_empty()).then_some(c.process_cwd);
        let env = (!c.process_env.is_empty()).then(|| sorted(c.process_env));
        let checksums = sorted(c.process_checksums);
        let detail = if c.process_args.is_empty()
            && cwd.is_none()
            && env.is_none()
            && checksums.is_empty()
            && tree.is_empty()
        {
            None
        } else {
            Some(Box::new(ProcessDetail {
                args: c.process_args,
                cwd,
                checksums,
                env,
                tree,
            }))
        };

        Ok(Self {
            protocol,
            src_ip,
            src_port,
            dst_ip,
            dst_host,
            dst_port,
            uid: Uid(c.user_id),
            pid: Pid(c.process_id),
            process_path,
            detail,
        })
    }
}

impl TryFrom<pb::Operator> for Operator {
    type Error = ConvertError;

    fn try_from(o: pb::Operator) -> Result<Self, Self::Error> {
        let kind = o
            .r#type
            .parse::<OperatorType>()
            .map_err(ConvertError::OperatorType)?;
        let operand = o
            .operand
            .parse::<Operand>()
            .map_err(ConvertError::Operand)?;
        if kind != OperatorType::List && !o.list.is_empty() {
            return Err(ConvertError::UnexpectedChildren);
        }
        let built = match kind {
            OperatorType::Simple => Self::simple(operand, &o.data, o.sensitive),
            OperatorType::Regexp => Self::regexp(operand, &o.data, o.sensitive),
            OperatorType::Network => Self::network(&o.data),
            OperatorType::Lists => Self::lists(operand, &o.data, o.sensitive),
            OperatorType::List => {
                let children = o
                    .list
                    .into_iter()
                    .map(Self::try_from)
                    .collect::<Result<Vec<_>, _>>()?;
                Self::list(children)
            }
        };
        built.map_err(ConvertError::Operator)
    }
}

impl From<&Operator> for pb::Operator {
    fn from(op: &Operator) -> Self {
        Self {
            r#type: op.kind().as_str().to_owned(),
            operand: op.operand().as_wire().into_owned(),
            data: op.data().to_owned(),
            sensitive: op.sensitive(),
            list: op.children().iter().map(Self::from).collect(),
        }
    }
}

impl TryFrom<pb::Rule> for Rule {
    type Error = ConvertError;

    fn try_from(r: pb::Rule) -> Result<Self, Self::Error> {
        let operator = r.operator.ok_or(ConvertError::OperatorMissing)?;
        Ok(Self {
            name: r.name.parse::<RuleName>().map_err(ConvertError::Name)?,
            description: r.description,
            enabled: r.enabled,
            precedence: r.precedence,
            nolog: r.nolog,
            verdict: r.action.parse::<Verdict>().map_err(ConvertError::Action)?,
            duration: r
                .duration
                .parse::<RuleDuration>()
                .map_err(ConvertError::Duration)?,
            operator: Operator::try_from(operator)?,
            created: r.created,
        })
    }
}

impl From<&Rule> for pb::Rule {
    fn from(r: &Rule) -> Self {
        Self {
            created: r.created,
            name: r.name.as_str().to_owned(),
            description: r.description.clone(),
            enabled: r.enabled,
            precedence: r.precedence,
            nolog: r.nolog,
            action: r.verdict.as_str().to_owned(),
            duration: r.duration.to_string(),
            operator: Some(pb::Operator::from(&r.operator)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn wire_conn() -> pb::Connection {
        pb::Connection {
            protocol: "tcp".into(),
            src_ip: "192.168.1.5".into(),
            src_port: 40_000,
            dst_ip: "93.184.216.34".into(),
            dst_host: String::new(),
            dst_port: 443,
            user_id: 1000,
            process_id: 4242,
            process_path: "/usr/bin/curl".into(),
            ..pb::Connection::default()
        }
    }

    #[test]
    fn empty_host_with_valid_ip_parses() -> R {
        let c = Connection::try_from(wire_conn())?;
        assert_eq!(c.dst_host, None);
        assert_eq!(c.dst_port, Port(443));
        assert_eq!(c.detail, None);
        Ok(())
    }

    #[test]
    fn detail_is_mapped() -> R {
        let mut w = wire_conn();
        w.dst_host = "Example.COM".into();
        w.process_args = vec!["curl".into(), "x".into()];
        w.process_cwd = "/tmp".into();
        w.process_env.insert("HOME".into(), "/home/u".into());
        w.process_checksums
            .insert("process.hash.md5".into(), "abc".into());
        w.process_tree.push(pb::StringInt {
            key: "/usr/bin/bash".into(),
            value: 7,
        });
        w.process_tree.push(pb::StringInt {
            key: String::new(),
            value: 1,
        });
        let c = Connection::try_from(w)?;
        assert_eq!(c.dst_host, Some("example.com".parse()?));
        let d = c.detail.ok_or("no detail")?;
        assert_eq!(d.args, ["curl", "x"]);
        assert_eq!(d.cwd.as_deref(), Some("/tmp"));
        assert_eq!(d.env_value("HOME"), Some("/home/u"));
        assert_eq!(d.checksum("md5"), Some("abc"));
        assert_eq!(d.tree, vec![("/usr/bin/bash".parse()?, Pid(7))]);
        Ok(())
    }

    #[test]
    fn bad_connections_are_rejected() {
        let mut w = wire_conn();
        w.dst_port = 70_000;
        assert!(matches!(
            Connection::try_from(w),
            Err(ConvertError::Port {
                field: "dst_port",
                value: 70_000
            })
        ));
        let mut w = wire_conn();
        w.protocol = "gre".into();
        assert!(matches!(
            Connection::try_from(w),
            Err(ConvertError::Protocol(_))
        ));
        let mut w = wire_conn();
        w.dst_ip = "not-an-ip".into();
        assert!(matches!(Connection::try_from(w), Err(ConvertError::DstIp)));
    }

    fn wire_op(kind: &str, operand: &str, data: &str, list: Vec<pb::Operator>) -> pb::Operator {
        pb::Operator {
            r#type: kind.into(),
            operand: operand.into(),
            data: data.into(),
            sensitive: false,
            list,
        }
    }

    fn wire_rule(operator: Option<pb::Operator>) -> pb::Rule {
        pb::Rule {
            created: 1_700_000_000,
            name: "allow-12h-list-example-com-usr-bin-firefox".into(),
            description: String::new(),
            enabled: true,
            precedence: true,
            nolog: true,
            action: "allow".into(),
            duration: "12h".into(),
            operator,
        }
    }

    #[test]
    fn nested_list_rule_round_trips() -> R {
        let op = wire_op(
            "list",
            "list",
            "",
            vec![
                wire_op("regexp", "dest.host", "^(|.*\\.)example\\.com$", vec![]),
                wire_op("simple", "process.path", "/usr/bin/firefox", vec![]),
                wire_op("network", "dest.network", "10.0.0.0/8", vec![]),
            ],
        );
        let wire = wire_rule(Some(op));
        let rule = Rule::try_from(wire.clone())?;
        assert!(rule.precedence && rule.nolog && rule.enabled);
        assert_eq!(pb::Rule::from(&rule), wire);
        assert_eq!(Rule::try_from(pb::Rule::from(&rule))?, rule);
        Ok(())
    }

    #[test]
    fn fixtures_round_trip() -> R {
        for json in [
            include_str!("../../../../tests/fixtures/rules/host_any_process.json"),
            include_str!("../../../../tests/fixtures/rules/process_and_domain.json"),
            include_str!("../../../../tests/fixtures/rules/process_and_host.json"),
            include_str!("../../../../tests/fixtures/rules/process_and_port.json"),
            include_str!("../../../../tests/fixtures/rules/process_any.json"),
        ] {
            let v: serde_json::Value = serde_json::from_str(json)?;
            let wire = wire_from_json(&v)?;
            let rule = Rule::try_from(wire.clone())?;
            assert_eq!(pb::Rule::from(&rule), wire);
        }
        Ok(())
    }

    fn op_from_json(v: &serde_json::Value) -> Result<pb::Operator, Box<dyn std::error::Error>> {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).ok_or("missing string");
        let list = match v.get("list").and_then(|l| l.as_array()) {
            Some(a) => a.iter().map(op_from_json).collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        };
        Ok(pb::Operator {
            r#type: s("type")?.into(),
            operand: s("operand")?.into(),
            data: s("data")?.into(),
            sensitive: v
                .get("sensitive")
                .and_then(serde_json::Value::as_bool)
                .ok_or("sensitive")?,
            list,
        })
    }

    fn wire_from_json(v: &serde_json::Value) -> Result<pb::Rule, Box<dyn std::error::Error>> {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).ok_or("missing string");
        let b = |k: &str| {
            v.get(k)
                .and_then(serde_json::Value::as_bool)
                .ok_or("missing bool")
        };
        Ok(pb::Rule {
            created: v
                .get("created")
                .and_then(serde_json::Value::as_i64)
                .ok_or("created")?,
            name: s("name")?.into(),
            description: s("description")?.into(),
            enabled: b("enabled")?,
            precedence: b("precedence")?,
            nolog: b("nolog")?,
            action: s("action")?.into(),
            duration: s("duration")?.into(),
            operator: Some(op_from_json(v.get("operator").ok_or("operator")?)?),
        })
    }

    #[test]
    fn missing_or_empty_operators_are_rejected() {
        assert!(matches!(
            Rule::try_from(wire_rule(None)),
            Err(ConvertError::OperatorMissing)
        ));
        // A default (all-empty) operator is what a nil Go pointer looks like on the wire.
        assert!(matches!(
            Rule::try_from(wire_rule(Some(pb::Operator::default()))),
            Err(ConvertError::OperatorType(_))
        ));
        assert!(matches!(
            Rule::try_from(wire_rule(Some(wire_op("list", "list", "", vec![])))),
            Err(ConvertError::Operator(_))
        ));
        assert!(matches!(
            Rule::try_from(wire_rule(Some(wire_op(
                "simple",
                "dest.host",
                "a",
                vec![wire_op("simple", "dest.host", "b", vec![])]
            )))),
            Err(ConvertError::UnexpectedChildren)
        ));
    }

    #[test]
    fn bad_rule_fields_map_to_invalid_argument() {
        let mut w = wire_rule(Some(wire_op("simple", "dest.host", "a.com", vec![])));
        w.action = "maybe".into();
        let err = Rule::try_from(w).err();
        assert!(matches!(err, Some(ConvertError::Action(_))));
        if let Some(e) = err {
            assert_eq!(tonic::Status::from(e).code(), tonic::Code::InvalidArgument);
        }
    }

    /// Exercises the generated enum helpers. This also keeps them reachable
    /// in the test build, where `dead_code_pub_in_binary` cannot be expected
    /// from inside a module.
    #[test]
    fn generated_enum_names_resolve() {
        assert_eq!(pb::Action::DeleteRule.as_str_name(), "DELETE_RULE");
        assert_eq!(
            pb::Action::from_str_name("CHANGE_RULE"),
            Some(pb::Action::ChangeRule)
        );
        assert_eq!(pb::NotificationReplyCode::Error.as_str_name(), "ERROR");
        assert_eq!(
            pb::NotificationReplyCode::from_str_name("OK"),
            Some(pb::NotificationReplyCode::Ok)
        );
        assert_eq!(pb::alert::Priority::High.as_str_name(), "HIGH");
        assert_eq!(
            pb::alert::Priority::from_str_name("LOW"),
            Some(pb::alert::Priority::Low)
        );
        assert_eq!(pb::alert::Type::Warning.as_str_name(), "WARNING");
        assert_eq!(
            pb::alert::Type::from_str_name("INFO"),
            Some(pb::alert::Type::Info)
        );
        assert_eq!(pb::alert::Action::SaveToDb.as_str_name(), "SAVE_TO_DB");
        assert_eq!(
            pb::alert::Action::from_str_name("NONE"),
            Some(pb::alert::Action::None)
        );
        assert_eq!(pb::alert::What::Firewall.as_str_name(), "FIREWALL");
        assert_eq!(
            pb::alert::What::from_str_name("RULE"),
            Some(pb::alert::What::Rule)
        );
    }
}
