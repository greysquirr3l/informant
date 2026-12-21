//! The native mirror of `assets/css/theme.css`.
//!
//! `Theme` is parsed from the same `--token` declarations the document layer
//! uses, so a colour cannot be changed in one layer and forgotten in the other.
//! Render code takes colours from here and never spells a hex value.

use gpui::Rgba;

use super::assets::THEME_CSS;
use super::tokens::{declarations, resolve, rule_block, strip_comments};
use crate::adapters::secondary::config_file::{ConfigFile, default_path};
use crate::application::settings::{Settings, SettingsStore, ThemeSetting};

/// Which palette is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    /// Light palette.
    Light,
    /// Dark palette (the default).
    Dark,
}

impl ThemeMode {
    /// The `<body>` class that selects this palette in `theme.css`.
    #[must_use]
    pub const fn body_class(self) -> &'static str {
        match self {
            Self::Light => "theme-light",
            Self::Dark => "theme-dark",
        }
    }

    /// The other palette.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }
}

/// Reads the stored settings when the environment points at a config file.
/// A missing, unreadable or malformed file leaves the environment in charge.
fn configured_settings(lookup: &impl Fn(&str) -> Option<String>) -> Option<Settings> {
    let path = default_path(|key| lookup(key))?;
    ConfigFile::new(path).ok()?.load_settings().ok()
}

/// Picks the palette without D-Bus, reading the stored theme first.
///
/// A stored `theme` (`light` or `dark`) wins; `system` or no config falls back
/// to `INFORMANT_THEME` (`light` or `dark`), then `GTK_THEME` (dark when it
/// names a `:dark` variant or ends in `-dark`, light otherwise), and dark
/// when neither is set. `lookup` is the environment accessor, so tests can
/// pass a table.
#[must_use]
pub fn detect_system(lookup: impl Fn(&str) -> Option<String>) -> ThemeMode {
    if let Some(settings) = configured_settings(&lookup) {
        match settings.theme {
            ThemeSetting::Light => return ThemeMode::Light,
            ThemeSetting::Dark => return ThemeMode::Dark,
            ThemeSetting::System => {}
        }
    }
    if let Some(choice) = lookup("INFORMANT_THEME") {
        match choice.trim().to_ascii_lowercase().as_str() {
            "light" => return ThemeMode::Light,
            "dark" => return ThemeMode::Dark,
            _ => {}
        }
    }
    lookup("GTK_THEME").map_or(ThemeMode::Dark, |gtk| {
        let gtk = gtk.to_ascii_lowercase();
        if gtk.contains(":dark") || gtk.ends_with("-dark") {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        }
    })
}

/// Picks the reduced-motion preference without a portal.
///
/// A stored `reduce_motion` wins; when the key is absent the environment
/// decides: `INFORMANT_REDUCE_MOTION` set to `1`, `true`, `on` or `yes`
/// (trimmed, case-insensitive) turns motion off; any other value or unset
/// leaves it on. `lookup` is the environment accessor, so tests can pass a
/// table.
#[must_use]
pub fn detect_reduced_motion(lookup: impl Fn(&str) -> Option<String>) -> bool {
    if let Some(on) = configured_settings(&lookup).and_then(|settings| settings.reduce_motion) {
        return on;
    }
    lookup("INFORMANT_REDUCE_MOTION").is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )
    })
}

/// Why a theme could not be read from the stylesheet.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ThemeError {
    /// A palette rule is absent from the stylesheet.
    #[error("theme.css has no `{0}` block")]
    MissingBlock(&'static str),
    /// A token the native theme needs is not declared.
    #[error("theme.css does not declare {0}")]
    MissingToken(String),
    /// A token value is outside what the reader understands.
    #[error("cannot read {token}: {value}")]
    BadValue {
        /// The token name.
        token: String,
        /// The offending value text.
        value: String,
    },
}

/// Token names in `Theme::from_values` order; `theme.css` must declare exactly these.
pub(super) const TOKEN_NAMES: [&str; 18] = [
    "--surface",
    "--panel",
    "--border",
    "--text",
    "--muted",
    "--accent",
    "--on-accent",
    "--allow",
    "--on-allow",
    "--deny",
    "--silent",
    "--hover",
    "--accent-tint",
    "--allow-tint",
    "--deny-tint",
    "--silent-tint",
    "--shadow",
    "--highlight",
];

/// Colours for native elements (rows, menus, the gallery toolbar).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    /// Window background.
    pub surface: Rgba,
    /// Cards, rows and menus.
    pub panel: Rgba,
    /// 1px borders.
    pub border: Rgba,
    /// Primary text.
    pub text: Rgba,
    /// Secondary text.
    pub muted: Rgba,
    /// The single accent.
    pub accent: Rgba,
    /// Text on the accent.
    pub on_accent: Rgba,
    /// Allow verdicts.
    pub allow: Rgba,
    /// Text on the allow colour.
    pub on_allow: Rgba,
    /// Deny verdicts.
    pub deny: Rgba,
    /// Silent-mode verdicts.
    pub silent: Rgba,
    /// Row hover fill.
    pub hover: Rgba,
    /// Selected/accent fill.
    pub accent_tint: Rgba,
    /// Allow fill.
    pub allow_tint: Rgba,
    /// Deny fill.
    pub deny_tint: Rgba,
    /// Silent fill.
    pub silent_tint: Rgba,
    /// Shadow ink for floating surfaces.
    pub shadow: Rgba,
    /// Inner top highlight for the primary action.
    pub highlight: Rgba,
}

impl Theme {
    /// Reads the palette for `mode` from the embedded `theme.css`.
    ///
    /// # Errors
    ///
    /// Returns [`ThemeError`] when the stylesheet is missing the palette block
    /// or a token. The shipped file is covered by tests, so this only fires if
    /// the asset is edited into an unreadable state.
    pub fn load(mode: ThemeMode) -> Result<Self, ThemeError> {
        Self::from_css(THEME_CSS, mode)
    }

    /// Reads the palette for `mode` from `css` (the `body.theme-*` block).
    ///
    /// # Errors
    ///
    /// Returns [`ThemeError`] when the block or a token is missing or unreadable.
    pub fn from_css(css: &str, mode: ThemeMode) -> Result<Self, ThemeError> {
        let stripped = strip_comments(css);
        let selector = match mode {
            ThemeMode::Light => "body.theme-light",
            ThemeMode::Dark => "body.theme-dark",
        };
        let block = rule_block(&stripped, selector, None).ok_or(match mode {
            ThemeMode::Light => ThemeError::MissingBlock("body.theme-light"),
            ThemeMode::Dark => ThemeError::MissingBlock("body.theme-dark"),
        })?;
        let decls = declarations(block);
        let mut values = [Rgba::default(); TOKEN_NAMES.len()];
        for (slot, name) in values.iter_mut().zip(TOKEN_NAMES) {
            *slot = resolve(name, &decls)?;
        }
        Ok(Self::from_values(values))
    }

    const fn from_values(
        [
            surface,
            panel,
            border,
            text,
            muted,
            accent,
            on_accent,
            allow,
            on_allow,
            deny,
            silent,
            hover,
            accent_tint,
            allow_tint,
            deny_tint,
            silent_tint,
            shadow,
            highlight,
        ]: [Rgba; TOKEN_NAMES.len()],
    ) -> Self {
        Self {
            surface,
            panel,
            border,
            text,
            muted,
            accent,
            on_accent,
            allow,
            on_allow,
            deny,
            silent,
            hover,
            accent_tint,
            allow_tint,
            deny_tint,
            silent_tint,
            shadow,
            highlight,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn table(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn detection_table() {
        let cases: [(&'static [(&'static str, &'static str)], ThemeMode); 9] = [
            (&[], ThemeMode::Dark),
            (&[("INFORMANT_THEME", "light")], ThemeMode::Light),
            (&[("INFORMANT_THEME", " DARK ")], ThemeMode::Dark),
            (
                &[("INFORMANT_THEME", "light"), ("GTK_THEME", "Adwaita:dark")],
                ThemeMode::Light,
            ),
            (&[("GTK_THEME", "Adwaita:dark")], ThemeMode::Dark),
            (&[("GTK_THEME", "Adwaita")], ThemeMode::Light),
            (&[("GTK_THEME", "Catppuccin-Mocha-dark")], ThemeMode::Dark),
            (&[("INFORMANT_THEME", "sepia")], ThemeMode::Dark),
            (
                &[("INFORMANT_THEME", "sepia"), ("GTK_THEME", "Adwaita")],
                ThemeMode::Light,
            ),
        ];
        for (env, want) in cases {
            assert_eq!(detect_system(table(env)), want, "env {env:?}");
        }
    }

    #[test]
    fn reduced_motion_detection_table() {
        let cases: [(&'static [(&'static str, &'static str)], bool); 9] = [
            (&[], false),
            (&[("INFORMANT_REDUCE_MOTION", "1")], true),
            (&[("INFORMANT_REDUCE_MOTION", " TRUE ")], true),
            (&[("INFORMANT_REDUCE_MOTION", "on")], true),
            (&[("INFORMANT_REDUCE_MOTION", "yes")], true),
            (&[("INFORMANT_REDUCE_MOTION", "0")], false),
            (&[("INFORMANT_REDUCE_MOTION", "false")], false),
            (&[("INFORMANT_REDUCE_MOTION", "off")], false),
            (&[("INFORMANT_REDUCE_MOTION", "maybe")], false),
        ];
        for (env, want) in cases {
            assert_eq!(detect_reduced_motion(table(env)), want, "env {env:?}");
        }
    }

    #[test]
    fn config_wins_over_the_environment_and_system_falls_back() -> R {
        use crate::application::settings::SettingsStore;
        let tmp = tempfile::tempdir()?;
        let file = ConfigFile::new(tmp.path().join("informant").join("config.toml"))?;
        file.save_settings(&Settings {
            theme: ThemeSetting::Light,
            reduce_motion: Some(false),
            ..Settings::default()
        })?;
        let base = tmp.path().to_string_lossy().into_owned();
        let lookup = |key: &str| -> Option<String> {
            match key {
                "XDG_CONFIG_HOME" => Some(base.clone()),
                "INFORMANT_THEME" => Some("dark".into()),
                "INFORMANT_REDUCE_MOTION" => Some("1".into()),
                _ => None,
            }
        };
        assert_eq!(detect_system(lookup), ThemeMode::Light);
        assert!(!detect_reduced_motion(lookup));

        file.save_settings(&Settings {
            theme: ThemeSetting::Dark,
            reduce_motion: Some(true),
            ..Settings::default()
        })?;
        let dark_lookup = |key: &str| -> Option<String> {
            match key {
                "XDG_CONFIG_HOME" => Some(base.clone()),
                "INFORMANT_THEME" => Some("light".into()),
                "INFORMANT_REDUCE_MOTION" => Some("0".into()),
                _ => None,
            }
        };
        assert_eq!(detect_system(dark_lookup), ThemeMode::Dark);
        assert!(detect_reduced_motion(dark_lookup));

        file.save_settings(&Settings::default())?;
        assert_eq!(detect_system(lookup), ThemeMode::Dark);
        assert!(detect_reduced_motion(lookup));
        Ok(())
    }

    #[test]
    fn mode_helpers() {
        assert_eq!(ThemeMode::Dark.body_class(), "theme-dark");
        assert_eq!(ThemeMode::Light.toggled(), ThemeMode::Dark);
    }

    fn block_decls<'a>(
        css: &'a str,
        selector: &str,
        after: Option<&str>,
    ) -> Result<Vec<(&'a str, &'a str)>, Box<dyn std::error::Error>> {
        let block =
            rule_block(css, selector, after).ok_or_else(|| format!("no block {selector}"))?;
        Ok(declarations(block))
    }

    #[test]
    fn css_declares_exactly_the_native_tokens_in_every_palette_block() -> R {
        let css = strip_comments(THEME_CSS);
        let mut want: Vec<&str> = TOKEN_NAMES.to_vec();
        want.sort_unstable();
        let blocks = [
            block_decls(&css, "body", None)?,
            block_decls(&css, "body", Some("@media (prefers-color-scheme: light) {"))?,
            block_decls(&css, "body.theme-dark", None)?,
            block_decls(&css, "body.theme-light", None)?,
        ];
        for decls in &blocks {
            let mut got: Vec<&str> = decls.iter().map(|(n, _)| *n).collect();
            got.sort_unstable();
            assert_eq!(got, want);
        }
        Ok(())
    }

    #[test]
    fn default_and_media_blocks_equal_the_class_blocks() -> R {
        let css = strip_comments(THEME_CSS);
        let dark_default = block_decls(&css, "body", None)?;
        let dark_class = block_decls(&css, "body.theme-dark", None)?;
        let light_media =
            block_decls(&css, "body", Some("@media (prefers-color-scheme: light) {"))?;
        let light_class = block_decls(&css, "body.theme-light", None)?;
        assert_eq!(
            dark_default, dark_class,
            "dark default drifted from body.theme-dark"
        );
        assert_eq!(
            light_media, light_class,
            "light media block drifted from body.theme-light"
        );
        assert_ne!(dark_class, light_class);
        Ok(())
    }

    fn hex(token: &str, decls: &[(&str, &str)]) -> Result<Rgba, Box<dyn std::error::Error>> {
        let value = decls
            .iter()
            .find(|(n, _)| *n == token)
            .map(|(_, v)| *v)
            .ok_or("token not declared")?;
        let digits = value.strip_prefix('#').ok_or("not a hex literal")?;
        let n = u32::from_str_radix(digits, 16)?;
        Ok(if digits.len() == 8 {
            gpui::rgba(n)
        } else {
            gpui::rgb(n)
        })
    }

    #[test]
    fn theme_equals_the_declared_hex_values_for_both_modes() -> R {
        let css = strip_comments(THEME_CSS);
        for (mode, selector) in [
            (ThemeMode::Dark, "body.theme-dark"),
            (ThemeMode::Light, "body.theme-light"),
        ] {
            let decls = block_decls(&css, selector, None)?;
            let theme = Theme::load(mode)?;
            let literals = [
                ("--surface", theme.surface),
                ("--panel", theme.panel),
                ("--border", theme.border),
                ("--text", theme.text),
                ("--muted", theme.muted),
                ("--accent", theme.accent),
                ("--on-accent", theme.on_accent),
                ("--allow", theme.allow),
                ("--on-allow", theme.on_allow),
                ("--deny", theme.deny),
                ("--silent", theme.silent),
                ("--shadow", theme.shadow),
                ("--highlight", theme.highlight),
            ];
            for (token, native) in literals {
                assert_eq!(hex(token, &decls)?, native, "{selector} {token}");
            }
        }
        Ok(())
    }

    #[test]
    fn tints_are_the_declared_mix_of_the_base_colour_and_the_panel() -> R {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let t = Theme::load(mode)?;
            for (tint, base, pct) in [
                (t.allow_tint, t.allow, 0.18_f32),
                (t.deny_tint, t.deny, 0.18),
                (t.silent_tint, t.silent, 0.18),
                (t.accent_tint, t.accent, 0.22),
                (t.hover, t.text, 0.08),
            ] {
                let want = |a: f32, b: f32| a.mul_add(pct, b * (1.0 - pct));
                assert!((tint.r - want(base.r, t.panel.r)).abs() < 1e-5);
                assert!((tint.g - want(base.g, t.panel.g)).abs() < 1e-5);
                assert!((tint.b - want(base.b, t.panel.b)).abs() < 1e-5);
            }
        }
        Ok(())
    }

    #[test]
    fn dark_and_light_differ() -> R {
        assert_ne!(
            Theme::load(ThemeMode::Dark)?,
            Theme::load(ThemeMode::Light)?
        );
        Ok(())
    }

    #[test]
    fn missing_block_is_an_error() {
        assert_eq!(
            Theme::from_css("body { --a: #000000; }", ThemeMode::Dark),
            Err(ThemeError::MissingBlock("body.theme-dark"))
        );
    }
}
