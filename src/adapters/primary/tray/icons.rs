//! Themed icon names for each tray state.
//!
//! The symbolic shields live in `packaging/icons` and are installed into the
//! user's hicolor theme, so the tray never depends on which stock icons the
//! active theme happens to ship. Symbolic names let hosts such as Noctalia
//! recolour them for a dark or light bar.

use crate::application::tray_menu::IconKind;

/// The freedesktop icon name for `kind`.
#[must_use]
pub(super) const fn icon_name(kind: IconKind) -> &'static str {
    match kind {
        IconKind::Alert => "informant-alert-symbolic",
        IconKind::Silent => "informant-silent-symbolic",
        IconKind::DenyAll => "informant-deny-symbolic",
        IconKind::Paused => "informant-paused-symbolic",
        IconKind::Offline => "informant-offline-symbolic",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_has_a_shipped_symbolic_svg() {
        let kinds = [
            IconKind::Alert,
            IconKind::Silent,
            IconKind::DenyAll,
            IconKind::Paused,
            IconKind::Offline,
        ];
        for kind in kinds {
            let path = format!(
                "{}/packaging/icons/{}.svg",
                env!("CARGO_MANIFEST_DIR"),
                icon_name(kind)
            );
            assert!(std::path::Path::new(&path).is_file(), "missing {path}");
        }
    }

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
