//! Themed icon names for each tray state.
//!
//! Names come from the freedesktop icon naming spec, so no pixmap assets ship
//! with the binary. Themes strip trailing `-parts` when a name is missing, so
//! `security-high` still resolves to `security` on thin themes.

use crate::application::tray_menu::IconKind;

/// The freedesktop icon name for `kind`.
#[must_use]
pub(super) const fn icon_name(kind: IconKind) -> &'static str {
    match kind {
        IconKind::Alert => "security-high",
        IconKind::Silent => "security-medium",
        IconKind::DenyAll => "security-low",
        IconKind::Paused => "media-playback-pause",
        IconKind::Offline => "network-offline",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_a_distinct_name() {
        let kinds = [
            IconKind::Alert,
            IconKind::Silent,
            IconKind::DenyAll,
            IconKind::Paused,
            IconKind::Offline,
        ];
        let mut names: Vec<_> = kinds.into_iter().map(icon_name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), kinds.len());
    }
}
