//! The `hints` dictionary of `Notify`, with explicit D-Bus value types.
//!
//! A server rejects a hint of the wrong type, so the types are fixed here and
//! tested: `urgency` is a byte, `category` and `desktop-entry` are strings,
//! `resident` and `transient` are booleans.

use std::collections::HashMap;

use zbus::zvariant::Value;

use crate::application::prompt_notify::NotificationSpec;

/// Build the hints for `spec`.
pub(super) fn build(spec: &NotificationSpec) -> HashMap<&'static str, Value<'static>> {
    HashMap::from([
        ("urgency", Value::U8(spec.urgency.as_byte())),
        ("category", Value::from(spec.category)),
        ("desktop-entry", Value::from(spec.desktop_entry)),
        ("resident", Value::Bool(spec.resident)),
        ("transient", Value::Bool(spec.transient)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::prompt_notify::{CATEGORY, DESKTOP_ENTRY, Urgency};

    fn spec() -> NotificationSpec {
        NotificationSpec {
            summary: "curl".into(),
            body: "body".into(),
            actions: Vec::new(),
            urgency: Urgency::Critical,
            category: CATEGORY,
            desktop_entry: DESKTOP_ENTRY,
            resident: true,
            transient: true,
            expire_ms: 0,
        }
    }

    #[test]
    fn hints_have_the_types_servers_expect() {
        let h = build(&spec());
        assert_eq!(h.len(), 5);
        let sig = |k: &str| h.get(k).map(|v| v.value_signature().to_string());
        assert_eq!(sig("urgency").as_deref(), Some("y"));
        assert_eq!(sig("category").as_deref(), Some("s"));
        assert_eq!(sig("desktop-entry").as_deref(), Some("s"));
        assert_eq!(sig("resident").as_deref(), Some("b"));
        assert_eq!(sig("transient").as_deref(), Some("b"));
        assert_eq!(h.get("transient"), Some(&Value::Bool(true)));
        assert_eq!(h.get("urgency"), Some(&Value::U8(2)));
        assert_eq!(h.get("category"), Some(&Value::from("network")));
        assert_eq!(h.get("resident"), Some(&Value::Bool(true)));
    }
}
