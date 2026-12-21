//! The settings window's document: body HTML built from the stored settings.
//!
//! Every control corresponds to one key in the `Control` enum; the drift-guard
//! test in `settings_view` fails if a key exists without a control. Adding a key
//! (for example T34's sound keys) means adding its row in one of the card
//! helpers below and binding its handler in `window.rs`.

use std::fmt::Write as _;

use crate::adapters::primary::gui::assets::settings_document;
use crate::adapters::primary::gui::theme::ThemeMode;
use crate::application::set_mode::ModeSetting;
use crate::application::settings::{Settings, ThemeSetting};
use crate::application::settings_view::SettingsFields;
use crate::application::sound::{SoundEvent, SoundTone};
use crate::domain::blocklist::Refresh;

/// Escapes text for an HTML text node or a double-quoted attribute.
fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

const fn checked(on: bool) -> &'static str {
    if on { " checked" } else { "" }
}

fn row(label: &str, description: &str, control: &str) -> String {
    format!(
        "<div class=\"s-row\"><div class=\"s-label\"><span class=\"t\">{}</span><span class=\"d\">{}</span></div><div class=\"s-control\">{control}</div></div>",
        escape_html(label),
        escape_html(description),
    )
}

/// A connected button group. `class` and `attr` name the handler selector and
/// data attribute (`data-<attr>`) bound in window.rs.
fn radio_group(
    name: &str,
    class: &str,
    attr: &str,
    aria: &str,
    options: &[(&str, &str, bool)],
) -> String {
    let mut out = format!(
        "<div class=\"btn-group s-group\" role=\"radiogroup\" aria-label=\"{}\">",
        escape_html(aria)
    );
    for (value, label, on) in options {
        let _ = write!(
            out,
            "<label class=\"{class}\" data-{attr}=\"{}\"><input type=\"radio\" name=\"{name}\" value=\"{}\"{}><span>{}</span></label>",
            escape_html(value),
            escape_html(value),
            checked(*on),
            escape_html(label),
        );
    }
    out.push_str("</div>");
    out
}

/// A floating-label input. `has-text` is required for non-empty values
/// because `:placeholder-shown` does not work in the document view.
fn field(name: &str, label: &str, value: &str, kind: &str, extra: &str) -> String {
    let has_text = if value.is_empty() { "" } else { " has-text" };
    format!(
        "<div class=\"field s-field{has_text}\"><input id=\"s-{name}\" type=\"{kind}\" name=\"{name}\" value=\"{}\"{extra}><label for=\"s-{name}\">{label}</label></div>",
        escape_html(value),
    )
}

/// A toggle switch whose `data-<attr>` carries the value the click applies
/// (the opposite of the current state), so the handler needs no local guess.
fn switch_toggle(class: &str, attr: &str, next: bool, on: bool, aria: &str) -> String {
    format!(
        "<label class=\"switch {class}\" data-{attr}=\"{}\" aria-label=\"{}\"><input type=\"checkbox\"{}><span class=\"thumb\"><svg viewBox=\"0 0 24 24\"><path d=\"M5 12l5 5 9-9\"/></svg></span></label>",
        if next { "true" } else { "false" },
        escape_html(aria),
        checked(on),
    )
}

fn notice_markup(notice: Option<&str>) -> String {
    notice.map_or_else(String::new, |text| {
        format!(
            "<div class=\"s-notice\" role=\"alert\">{}</div>",
            escape_html(text)
        )
    })
}

/// Whether the recorded pause is still running, and how long is left.
#[must_use]
pub(super) fn pause_status(settings: &Settings, now_secs: i64) -> String {
    settings.resume_filtering_at.map_or_else(
        || "Filtering is active.".to_owned(),
        |at| {
            let left = at.saturating_sub(now_secs);
            if left <= 0 {
                "Filtering is paused; the resume time has passed and the agent will re-enable it."
                    .to_owned()
            } else {
                format!("Filtering is paused; resumes in {} min.", (left + 59) / 60)
            }
        },
    )
}

fn filtering_card(settings: &Settings, now_secs: i64) -> String {
    let mode_control = radio_group(
        "mode",
        "s-mode",
        "mode",
        "Prompting mode",
        &[
            (
                ModeSetting::Alert.as_str(),
                "Alert",
                settings.mode == ModeSetting::Alert,
            ),
            (
                ModeSetting::SilentAllow.as_str(),
                "Silent allow",
                settings.mode == ModeSetting::SilentAllow,
            ),
            (
                ModeSetting::SilentDeny.as_str(),
                "Silent deny",
                settings.mode == ModeSetting::SilentDeny,
            ),
            (
                ModeSetting::DenyAll.as_str(),
                "Deny all",
                settings.mode == ModeSetting::DenyAll,
            ),
        ],
    );
    let resume_disabled = if settings.resume_filtering_at.is_some() {
        ""
    } else {
        " disabled"
    };
    let pause_control = format!(
        "<div class=\"s-btn-row\"><button type=\"button\" class=\"btn neutral s-pause\" data-minutes=\"15\">Pause 15 min</button><button type=\"button\" class=\"btn neutral s-pause\" data-minutes=\"60\">Pause 1 hour</button><button type=\"button\" class=\"btn neutral s-pause\" data-minutes=\"1440\">Pause 24 hours</button><button type=\"button\" id=\"s-resume\" class=\"btn tonal s-resume\"{resume_disabled}>Resume now</button></div><span class=\"s-status\">{}</span>",
        escape_html(&pause_status(settings, now_secs)),
    );
    format!(
        "<section class=\"s-card\"><h2>Filtering</h2>{}{}</section>",
        row(
            "Mode",
            "What happens to connections that match no rule.",
            &mode_control,
        ),
        row(
            "Pause filtering",
            "Stop filtering for a while; the agent re-enables it when the time is up.",
            &pause_control,
        ),
    )
}

fn prompts_card(settings: &Settings) -> String {
    let fields = SettingsFields::from_settings(settings);
    let control = field(
        "prompt_timeout_secs",
        "Prompt timeout (seconds)",
        &fields.prompt_timeout_secs,
        "number",
        " min=\"1\" max=\"110\" step=\"1\"",
    );
    format!(
        "<section class=\"s-card\"><h2>Prompts</h2>{}</section>",
        row(
            "Prompt timeout",
            "Seconds to answer a prompt before the default decision applies (1 to 110).",
            &control,
        ),
    )
}

fn history_card(settings: &Settings) -> String {
    let fields = SettingsFields::from_settings(settings);
    let rows = field(
        "history_max_rows",
        "Maximum rows",
        &fields.history_max_rows,
        "number",
        " min=\"1\" step=\"1\"",
    );
    let age = field(
        "history_max_age_days",
        "Maximum age (days)",
        &fields.history_max_age_days,
        "number",
        " min=\"1\" step=\"1\"",
    );
    format!(
        "<section class=\"s-card\"><h2>History</h2>{}{}</section>",
        row(
            "Maximum rows",
            "Oldest connection rows are pruned beyond this count.",
            &rows,
        ),
        row(
            "Maximum age",
            "Connection rows older than this many days are pruned.",
            &age,
        ),
    )
}

fn blocklists_card(settings: &Settings) -> String {
    let control = radio_group(
        "blocklist_refresh",
        "s-refresh",
        "refresh",
        "Default blocklist refresh cadence",
        &[
            (
                Refresh::Hourly.as_str(),
                "Hourly",
                settings.blocklist_refresh == Refresh::Hourly,
            ),
            (
                Refresh::Daily.as_str(),
                "Daily",
                settings.blocklist_refresh == Refresh::Daily,
            ),
            (
                Refresh::Weekly.as_str(),
                "Weekly",
                settings.blocklist_refresh == Refresh::Weekly,
            ),
        ],
    );
    format!(
        "<section class=\"s-card\"><h2>Blocklists</h2>{}</section>",
        row(
            "Default refresh cadence",
            "Used for new subscriptions; each existing subscription keeps its own cadence.",
            &control,
        ),
    )
}

fn event_switch(event: SoundEvent, on: bool) -> String {
    format!(
        "<span class=\"s-event\"><span class=\"s-event-label\">{}</span><label class=\"switch s-sound-event\" data-sound-event=\"{}\" aria-label=\"Play a sound on {}\"><input type=\"checkbox\"{}><span class=\"thumb\"><svg viewBox=\"0 0 24 24\"><path d=\"M5 12l5 5 9-9\"/></svg></span></label></span>",
        escape_html(event.label()),
        event.as_str(),
        escape_html(event.label()),
        checked(on),
    )
}

fn sounds_card(settings: &Settings) -> String {
    let alerts = switch_toggle(
        "s-sound-alerts",
        "sound-alerts",
        !settings.sound_alerts,
        settings.sound_alerts,
        "Play notification sounds",
    );
    let mut events = String::from("<div class=\"s-events\">");
    for event in SoundEvent::ALL {
        events.push_str(&event_switch(event, settings.sound_events.contains(&event)));
    }
    events.push_str("</div>");
    let tone = radio_group(
        "sound_tone",
        "s-tone",
        "tone",
        "Notification tone",
        &SoundTone::ALL.map(|tone| (tone.as_str(), tone.label(), settings.sound_tone == tone)),
    );
    format!(
        "<section class=\"s-card\"><h2>Sounds</h2>{}{}{}</section>",
        row(
            "Sound alerts",
            "Play a short synthesized tone from the agent when selected events occur.",
            &alerts,
        ),
        row(
            "Sound events",
            "Which network events play the tone; Allowed is off by default because it is noisy.",
            &events,
        ),
        row(
            "Tone",
            "The synthesized tone used for every selected event.",
            &tone,
        ),
    )
}

fn geoip_card(settings: &Settings, geoip_enabled: bool) -> String {
    let fields = SettingsFields::from_settings(settings);
    let control = field(
        "geoip_database",
        "GeoIP database path",
        &fields.geoip_database,
        "text",
        "",
    );
    let note = if geoip_enabled {
        ""
    } else {
        "<p class=\"s-note\">This agent was built without GeoIP support; the path is stored for an agent built with the geoip feature.</p>"
    };
    format!(
        "<section class=\"s-card\"><h2>GeoIP</h2>{}{note}</section>",
        row(
            "Database path",
            "Local MaxMind country database; leave blank to disable lookups.",
            &control,
        ),
    )
}

fn map_card(settings: &Settings) -> String {
    let fields = SettingsFields::from_settings(settings);
    let lat = field(
        "map_home_lat",
        "Home latitude",
        &fields.map_home_lat,
        "number",
        " min=\"-90\" max=\"90\" step=\"any\"",
    );
    let lon = field(
        "map_home_lon",
        "Home longitude",
        &fields.map_home_lon,
        "number",
        " min=\"-180\" max=\"180\" step=\"any\"",
    );
    format!(
        "<section class=\"s-card\"><h2>Map</h2>{}{}<p class=\"s-note\">Manual home pin for the Map tab arcs; it is never looked up over the network. Leave both blank to show destination markers without arcs.</p></section>",
        row(
            "Home latitude",
            "Degrees north/south (-90 to 90); set together with longitude.",
            &lat,
        ),
        row(
            "Home longitude",
            "Degrees east/west (-180 to 180); set together with latitude.",
            &lon,
        ),
    )
}

fn appearance_card(settings: &Settings) -> String {
    let theme_control = radio_group(
        "theme",
        "s-theme",
        "theme",
        "Theme",
        &[
            ("system", "System", settings.theme == ThemeSetting::System),
            ("light", "Light", settings.theme == ThemeSetting::Light),
            ("dark", "Dark", settings.theme == ThemeSetting::Dark),
        ],
    );
    let reduce_control = radio_group(
        "reduce_motion",
        "s-reduce",
        "reduce-motion",
        "Reduced motion",
        &[
            ("system", "System", settings.reduce_motion.is_none()),
            ("on", "On", settings.reduce_motion == Some(true)),
            ("off", "Off", settings.reduce_motion == Some(false)),
        ],
    );
    let splash_control = switch_toggle(
        "s-splash",
        "splash",
        !settings.splash,
        settings.splash,
        "Show the start-up splash",
    );
    format!(
        "<section class=\"s-card\"><h2>Appearance</h2>{}{}{}</section>",
        row(
            "Theme",
            "System follows INFORMANT_THEME, then GTK_THEME, then dark.",
            &theme_control,
        ),
        row(
            "Reduce motion",
            "System follows INFORMANT_REDUCE_MOTION; On and Off are stored explicitly.",
            &reduce_control,
        ),
        row(
            "Start-up splash",
            "Show the splash when the monitor opens.",
            &splash_control,
        ),
    )
}

/// The body fragment of the settings page.
#[must_use]
pub(super) fn render_body(
    settings: &Settings,
    geoip_enabled: bool,
    notice: Option<&str>,
    now_secs: i64,
) -> String {
    let mut html = String::new();
    html.push_str("<div class=\"s-page\">");
    html.push_str("<header class=\"s-head\"><h1>Settings</h1><p>Stored in config.toml by the agent. Changes apply immediately; choices save as soon as you pick them, and the path and limits save with Save.</p></header>");
    html.push_str(&notice_markup(notice));
    html.push_str("<form id=\"settings-form\" class=\"s-form\" novalidate>");
    html.push_str(&filtering_card(settings, now_secs));
    html.push_str(&prompts_card(settings));
    html.push_str(&sounds_card(settings));
    html.push_str(&history_card(settings));
    html.push_str(&blocklists_card(settings));
    html.push_str(&geoip_card(settings, geoip_enabled));
    html.push_str(&map_card(settings));
    html.push_str(&appearance_card(settings));
    html.push_str("<div class=\"s-actions\"><span class=\"s-hint\">The path and numeric limits save with Save; buttons and switches apply immediately.</span><button id=\"settings-save\" class=\"btn primary\" type=\"submit\">Save</button></div>");
    html.push_str("</form></div>");
    html
}

/// The full document for the settings window.
#[must_use]
pub(super) fn document(
    settings: &Settings,
    geoip_enabled: bool,
    notice: Option<&str>,
    now_secs: i64,
    mode: ThemeMode,
    reduce_motion: bool,
) -> String {
    settings_document(
        &render_body(settings, geoip_enabled, notice, now_secs),
        mode,
        reduce_motion,
    )
}
