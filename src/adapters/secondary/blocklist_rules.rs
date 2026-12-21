//! Adapter from the blocklist rule-port to the daemon `Notifications` link.

use crate::application::blocklist_manage::RuleApplier;
use crate::application::daemon_link::{ConfigAction, DaemonLink, LinkError};
use crate::domain::rule::Rule;

/// Sends one `CHANGE_RULE` per blocklist subscription through an existing
/// daemon link and waits for the daemon's answer.
#[derive(Debug, Clone)]
pub struct BlocklistRuleLink<L: DaemonLink> {
    link: L,
}

impl<L: DaemonLink> BlocklistRuleLink<L> {
    /// Wrap the link.
    pub const fn new(link: L) -> Self {
        Self { link }
    }
}

impl<L: DaemonLink> RuleApplier for BlocklistRuleLink<L> {
    async fn apply(&self, rule: Rule) -> Result<(), LinkError> {
        self.link
            .send(ConfigAction::ChangeRule(rule))
            .await
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::daemon_link::Reply;
    use crate::domain::blocklist::{
        BlocklistKind, BlocklistSubscription, BlocklistUrl, Refresh, SubscriptionName,
        blocklist_rule,
    };
    use std::future::Future;
    use std::sync::{Arc, Mutex};

    type R = Result<(), Box<dyn std::error::Error>>;

    #[derive(Default)]
    struct Link {
        sent: Mutex<Vec<ConfigAction>>,
        fail: Option<LinkError>,
    }

    impl DaemonLink for Arc<Link> {
        fn send(
            &self,
            action: ConfigAction,
        ) -> impl Future<Output = Result<Reply, LinkError>> + Send {
            if let Ok(mut sent) = self.sent.lock() {
                sent.push(action);
            }
            let result = self.fail.clone().map_or_else(|| Ok(Reply::default()), Err);
            std::future::ready(result)
        }
    }

    fn rule() -> Result<Rule, Box<dyn std::error::Error>> {
        let url: BlocklistUrl = "https://example.com/list.txt".parse()?;
        let sub = BlocklistSubscription {
            name: SubscriptionName::new("My List"),
            url,
            kind: BlocklistKind::Hosts,
            refresh: Refresh::Daily,
            last_fetched: None,
            entry_count: 0,
            enabled: true,
        };
        Ok(blocklist_rule(&sub, "/data/blocklists/My-List", 5)?)
    }

    #[tokio::test]
    async fn apply_sends_change_rule() -> R {
        let link = Arc::new(Link::default());
        let rule = rule()?;
        BlocklistRuleLink::new(Arc::clone(&link))
            .apply(rule.clone())
            .await?;
        let sent = link.sent.lock().map_err(|e| e.to_string())?.clone();
        assert_eq!(sent, vec![ConfigAction::ChangeRule(rule)]);
        Ok(())
    }

    #[tokio::test]
    async fn offline_is_reported() -> R {
        let link = Arc::new(Link {
            sent: Mutex::new(Vec::new()),
            fail: Some(LinkError::Offline),
        });
        assert_eq!(
            BlocklistRuleLink::new(link).apply(rule()?).await,
            Err(LinkError::Offline)
        );
        Ok(())
    }
}
