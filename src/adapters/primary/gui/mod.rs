//! Sparklemotion/GPUI windows and their shared stylesheet set.
//!
//! Contains the theme, the embedded stylesheets, the component gallery, the
//! monitor and prompt windows, and the rules, profiles and blocklists views.
//! The agent never loads this module (`gui` feature).

pub mod assets;
pub mod blocklists;
pub mod blocklists_html;
pub mod control_center;
mod error_text;
pub mod gallery;
pub mod monitor;
pub mod profiles;
pub mod profiles_html;
pub mod prompt;
pub mod rules;
pub mod rules_html;
pub mod settings;
pub(super) mod splash;
pub mod theme;

mod tokens;

#[cfg(test)]
mod css_tests;
#[cfg(test)]
mod headless;
