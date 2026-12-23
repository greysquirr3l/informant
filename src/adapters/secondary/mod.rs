//! Secondary (driven) adapters: implementations of the port traits declared
//! in application handlers (storage, network, system integration).
pub mod agent_client;
pub mod blocklist_fetch;
pub mod blocklist_rules;
pub mod blocklist_store;
pub mod config_file;
pub mod daemon_link;
pub mod geoip;
pub mod network_manager;
pub mod notifier;
pub mod profiles_store;
pub mod session_probe;
pub mod sound;
pub mod sqlite;
pub mod window_launcher;
