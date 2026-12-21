//! Turning blocklist application data into IPC DTOs.

use crate::application::blocklist_manage::Listing;
use crate::application::blocklist_records::BlocklistRecord;
use crate::application::ipc::{BlocklistDto, BlocklistSuggestionDto, BlocklistsDto};
use crate::domain::blocklist::SuggestedList;

impl From<&BlocklistRecord> for BlocklistDto {
    fn from(record: &BlocklistRecord) -> Self {
        let sub = &record.subscription;
        Self {
            name: sub.name.as_str().to_owned(),
            url: sub.url.as_str().to_owned(),
            kind: sub.kind.as_str().to_owned(),
            refresh: sub.refresh.as_str().to_owned(),
            last_fetched: sub.last_fetched,
            entry_count: sub.entry_count,
            enabled: sub.enabled,
        }
    }
}

impl From<&SuggestedList> for BlocklistSuggestionDto {
    fn from(suggestion: &SuggestedList) -> Self {
        Self {
            name: suggestion.name.to_owned(),
            url: suggestion.url.to_owned(),
            kind: suggestion.kind.as_str().to_owned(),
            refresh: suggestion.refresh.as_str().to_owned(),
            description: suggestion.description.to_owned(),
            topic: suggestion.topic.as_str().to_owned(),
            enabled_by_default: suggestion.enabled_by_default,
        }
    }
}

impl From<&Listing> for BlocklistsDto {
    fn from(listing: &Listing) -> Self {
        Self {
            subscriptions: listing
                .subscriptions
                .iter()
                .map(BlocklistDto::from)
                .collect(),
            suggestions: listing
                .suggestions
                .iter()
                .map(BlocklistSuggestionDto::from)
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::blocklist_records::Validators;
    use crate::domain::blocklist::{
        BlocklistKind, BlocklistSubscription, BlocklistUrl, Refresh, SubscriptionName,
        suggested_defaults,
    };

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn listing_becomes_wire_dtos() -> R {
        let url: BlocklistUrl = "https://example.com/list.txt".parse()?;
        let listing = Listing {
            subscriptions: vec![BlocklistRecord {
                subscription: BlocklistSubscription {
                    name: SubscriptionName::new("My List"),
                    url,
                    kind: BlocklistKind::Ips,
                    refresh: Refresh::Hourly,
                    last_fetched: Some(42),
                    entry_count: 9,
                    enabled: true,
                },
                validators: Validators::default(),
            }],
            suggestions: suggested_defaults(),
        };
        let dto = BlocklistsDto::from(&listing);
        let sub = dto.subscriptions.first().ok_or("missing subscription")?;
        assert_eq!(sub.name, "My-List");
        assert_eq!(sub.kind, "ips");
        assert_eq!(sub.refresh, "hourly");
        assert_eq!(sub.last_fetched, Some(42));
        assert_eq!(sub.entry_count, 9);
        assert!(sub.enabled);
        assert_eq!(dto.suggestions.len(), 3);
        assert!(dto.suggestions.iter().all(|s| !s.enabled_by_default));
        for (wire, domain) in dto.suggestions.iter().zip(listing.suggestions.iter()) {
            assert_eq!(wire.url, domain.url);
            assert_eq!(wire.topic, domain.topic.as_str());
            assert_eq!(wire.kind, domain.kind.as_str());
        }
        Ok(())
    }
}
