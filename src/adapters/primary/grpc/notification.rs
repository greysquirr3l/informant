//! Domain actions to `Notification` messages, and daemon replies back.

use super::pb;
use crate::application::daemon_link::{ConfigAction, LinkError, Reply};

/// Build the wire message for `action` with request id `id`.
///
/// Every rule on the wire carries an operator, except for `DELETE_RULE`: the
/// daemon reads only the name there (`handleActionDeleteRule` calls
/// `Delete(rul.Name)`), so a name-only rule is both sufficient and safe.
pub(in crate::adapters) fn notification_for(id: u64, action: &ConfigAction) -> pb::Notification {
    let (kind, data, rules) = match action {
        ConfigAction::ChangeRule(rule) => (
            pb::Action::ChangeRule,
            String::new(),
            vec![pb::Rule::from(rule)],
        ),
        ConfigAction::EnableRule(rule) => {
            let mut wire = pb::Rule::from(rule);
            wire.enabled = true;
            (pb::Action::EnableRule, String::new(), vec![wire])
        }
        ConfigAction::DisableRule(rule) => {
            let mut wire = pb::Rule::from(rule);
            wire.enabled = false;
            (pb::Action::DisableRule, String::new(), vec![wire])
        }
        ConfigAction::DeleteRule(name) => (
            pb::Action::DeleteRule,
            String::new(),
            vec![pb::Rule {
                name: name.as_str().to_owned(),
                ..pb::Rule::default()
            }],
        ),
        ConfigAction::ChangeConfig(json) => (pb::Action::ChangeConfig, json.clone(), Vec::new()),
        ConfigAction::EnableInterception => {
            (pb::Action::EnableInterception, String::new(), Vec::new())
        }
        ConfigAction::DisableInterception => {
            (pb::Action::DisableInterception, String::new(), Vec::new())
        }
    };
    pb::Notification {
        id,
        r#type: kind as i32,
        data,
        rules,
        ..pb::Notification::default()
    }
}

/// Map the daemon's reply code to the link result.
pub(in crate::adapters) fn reply_result(reply: &pb::NotificationReply) -> Result<Reply, LinkError> {
    match pb::NotificationReplyCode::try_from(reply.code) {
        Ok(pb::NotificationReplyCode::Ok) => Ok(Reply {
            data: reply.data.clone(),
        }),
        Ok(pb::NotificationReplyCode::Error) => Err(LinkError::Rejected(reply.data.clone())),
        Err(_) => Err(LinkError::Rejected(format!(
            "unknown reply code {}",
            reply.code
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interception_actions_map_to_wire_names() {
        let off = notification_for(1, &ConfigAction::DisableInterception);
        let on = notification_for(2, &ConfigAction::EnableInterception);
        assert_eq!(off.r#type, pb::Action::DisableInterception as i32);
        assert_eq!(on.r#type, pb::Action::EnableInterception as i32);
        assert!(off.rules.is_empty() && on.rules.is_empty());
    }
}
