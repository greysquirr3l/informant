//! Application layer: one module per use case. Port traits are declared
//! inline in the handler that calls them; there is no separate ports module.

pub mod activity_chart;
pub mod ask_rule;
pub mod blocklist_commands;
pub mod blocklist_manage;
pub mod blocklist_records;
pub mod blocklist_refresh;
pub mod blocklist_view;
pub mod connections_model;
pub mod connections_vm;
pub mod country_lookup;
pub mod daemon_link;
pub mod ingest_stats;
pub mod ipc;
pub mod ipc_blocklist;
pub mod ipc_commands;
pub mod ipc_parse;
pub mod mode_gateway;
pub mod pause_filtering;
pub mod prompt_flow;
pub mod prompt_notify;
pub mod prompt_wire;
pub mod query_events;
pub mod record_alert;
pub mod record_event;
#[cfg(feature = "gui")]
pub mod rules_editor;
#[cfg(feature = "gui")]
pub mod rules_tidy;
#[cfg(feature = "gui")]
pub mod rules_view;
pub mod set_mode;
pub mod sync_config;
pub mod tray_menu;
