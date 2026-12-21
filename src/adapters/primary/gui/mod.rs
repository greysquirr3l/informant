//! Sparklemotion/GPUI windows: the shared theme, the embedded stylesheet set and
//! the component gallery. The agent never loads this module (`gui` feature).

pub mod assets;
pub mod blocklists;
pub mod blocklists_html;
mod error_text;
pub mod gallery;
pub mod monitor;
pub mod profiles;
pub mod profiles_html;
pub mod prompt;
pub mod rules;
pub mod rules_html;
pub mod theme;

mod tokens;

#[cfg(test)]
mod css_tests;
#[cfg(test)]
mod headless;
