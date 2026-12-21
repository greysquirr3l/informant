//! The embedded stylesheets and the one function that composes a full document.

use super::theme::ThemeMode;

/// Colour tokens, shared with the native `Theme`.
pub const THEME_CSS: &str = include_str!("../../../../assets/css/theme.css");

/// The Material-style component families.
pub const COMPONENTS_CSS: &str = include_str!("../../../../assets/css/components.css");

/// The component gallery body fragment.
pub const GALLERY_HTML: &str = include_str!("../../../../assets/html/gallery.html");

/// Stylesheet for the detailed connection alert window.
pub const PROMPT_CSS: &str = include_str!("../../../../assets/css/prompt.css");

/// Stylesheet for the allowed/denied activity chart, shared with the monitor.
pub const ACTIVITY_CSS: &str = include_str!("../../../../assets/css/activity.css");

/// Stylesheet for the Control Center popover window.
pub const CONTROL_CENTER_CSS: &str = include_str!("../../../../assets/css/control-center.css");

/// Stylesheet for the settings window.
pub const SETTINGS_CSS: &str = include_str!("../../../../assets/css/settings.css");

fn compose(extra_css: &[&str], body_html: &str, mode: ThemeMode, reduce_motion: bool) -> String {
    let motion = if reduce_motion { " reduce-motion" } else { "" };
    let mut extra = String::new();
    for sheet in extra_css {
        extra.push_str(sheet);
        extra.push('\n');
    }
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>Informant</title>\
         <style>\n{THEME_CSS}\n{COMPONENTS_CSS}\n{extra}</style></head>\
         <body class=\"{}{motion}\">\n{body_html}\n</body></html>",
        mode.body_class(),
    )
}

/// Composes a full HTML document around `body_html`.
///
/// The theme class decides light or dark (Rust is the source of truth because
/// the document view's `prefers-color-scheme` cannot be relied on), and
/// `reduce_motion` adds the `reduce-motion` class that mirrors the
/// reduced-motion media query. Both stylesheets are inlined so the document
/// needs no resource loading.
#[must_use]
pub fn document(body_html: &str, mode: ThemeMode, reduce_motion: bool) -> String {
    compose(&[], body_html, mode, reduce_motion)
}

/// A full document for the detailed prompt window around `body_html`.
#[must_use]
pub fn prompt_document(body_html: &str, mode: ThemeMode, reduce_motion: bool) -> String {
    compose(&[PROMPT_CSS], body_html, mode, reduce_motion)
}

/// A full document for the Control Center popover around `body_html`.
#[must_use]
pub fn control_center_document(body_html: &str, mode: ThemeMode, reduce_motion: bool) -> String {
    compose(
        &[ACTIVITY_CSS, CONTROL_CENTER_CSS],
        body_html,
        mode,
        reduce_motion,
    )
}

/// A full document for the settings window around `body_html`.
#[must_use]
pub fn settings_document(body_html: &str, mode: ThemeMode, reduce_motion: bool) -> String {
    compose(&[SETTINGS_CSS], body_html, mode, reduce_motion)
}

/// The gallery as a full document.
#[must_use]
pub fn gallery_document(mode: ThemeMode, reduce_motion: bool) -> String {
    document(GALLERY_HTML, mode, reduce_motion)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_document_without_reduced_motion() {
        let doc = document("<p id=\"x\">hi</p>", ThemeMode::Dark, false);
        assert!(doc.contains("<body class=\"theme-dark\">"));
        assert!(doc.contains("<p id=\"x\">hi</p>"));
        assert!(doc.contains("--surface:"));
        assert!(doc.contains(".btn-group"));
    }

    #[test]
    fn light_document_with_reduced_motion() {
        let doc = document("", ThemeMode::Light, true);
        assert!(doc.contains("<body class=\"theme-light reduce-motion\">"));
        assert!(!doc.contains("theme-dark\">"));
    }

    #[test]
    fn gallery_is_a_complete_document() {
        let doc = gallery_document(ThemeMode::Dark, false);
        assert!(doc.starts_with("<!doctype html>"));
        assert!(doc.ends_with("</html>"));
        assert!(doc.contains("Informant component gallery"));
    }
}
