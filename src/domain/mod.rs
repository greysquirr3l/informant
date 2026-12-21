//! Domain layer: pure types and functions. No traits, no IO, no async.

pub mod access;
pub mod blocklist;
pub mod connection;
pub mod profile;
pub mod prompt;
pub mod rule;
pub mod search;
pub mod tidy;
pub mod value;

/// Name of the application, used in user-facing output.
pub const APP_NAME: &str = "informant";

#[cfg(test)]
mod tests {
    use super::APP_NAME;

    #[test]
    fn app_name_is_informant() {
        assert_eq!(APP_NAME, "informant");
    }
}
