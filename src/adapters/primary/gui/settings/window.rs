//! The settings window entity: GPUI shell around the settings document,
//! keyboard close handling and background IPC updates.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, Hsla, KeyDownEvent, Render,
    Subscription, Task, WeakEntity, Window, WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use sparklemotion::adapters::primary::document::{
    DocumentEvent, DomEvent, DomEventKind, HtmlDocument,
};
use sparklemotion::domain::ids::NodeId;

use super::client::{self, CommandOutcome, SnapshotOutcome, UpdateOutcome};
use super::view;
use super::{APP_ID, SettingsError, WINDOW_HEIGHT, WINDOW_WIDTH, window_title};
use crate::adapters::primary::gui::theme::{
    Theme, ThemeMode, detect_reduced_motion, detect_system,
};
use crate::application::ipc::{Request, SettingsUpdateDto};
use crate::application::set_mode::ModeSetting;
use crate::application::settings::{Settings, SettingsPatch, ThemeSetting};
use crate::application::settings_view::{SettingsFields, settings_from_dto};
use crate::application::sound::{SoundEvent, SoundTone};
use crate::domain::blocklist::Refresh;

/// Most outstanding request tasks retained at once.
const MAX_TASKS: usize = 8;

/// The state the settings window opens with.
pub(super) struct Initial {
    /// Stored settings.
    pub(super) settings: Settings,
    /// Whether this agent was built with `GeoIP` support.
    pub(super) geoip_enabled: bool,
    /// Resolved palette.
    pub(super) mode: ThemeMode,
    /// Resolved reduced-motion preference.
    pub(super) reduce_motion: bool,
}

/// The settings window.
pub(super) struct SettingsWindow {
    page: Entity<HtmlDocument>,
    settings: Settings,
    geoip_enabled: bool,
    socket: PathBuf,
    mode: ThemeMode,
    reduce_motion: bool,
    theme: Theme,
    focus: FocusHandle,
    subscriptions: Vec<Subscription>,
    tasks: Vec<Task<()>>,
    notice: Option<String>,
    busy: bool,
}

impl std::fmt::Debug for SettingsWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsWindow")
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Palette and motion preference from stored settings, falling back to the
/// environment exactly as the theme detection helpers do at window start.
fn appearance(settings: &Settings) -> (ThemeMode, bool) {
    let mode = match settings.theme {
        ThemeSetting::Light => ThemeMode::Light,
        ThemeSetting::Dark => ThemeMode::Dark,
        ThemeSetting::System => detect_system(|key| std::env::var(key).ok()),
    };
    let reduce = settings
        .reduce_motion
        .unwrap_or_else(|| detect_reduced_motion(|key| std::env::var(key).ok()));
    (mode, reduce)
}

/// The `UpdateSettings` wire shape of a patch.
fn patch_to_dto(patch: &SettingsPatch) -> SettingsUpdateDto {
    SettingsUpdateDto {
        geoip_database: patch.geoip_database.clone(),
        map_home_lat: patch.map_home_lat,
        map_home_lon: patch.map_home_lon,
        splash: patch.splash,
        theme: patch.theme.map(|theme| theme.as_str().to_owned()),
        reduce_motion: patch.reduce_motion,
        prompt_timeout_secs: patch.prompt_timeout_secs,
        history_max_rows: patch.history_max_rows,
        history_max_age_days: patch.history_max_age_days,
        blocklist_refresh: patch
            .blocklist_refresh
            .map(|refresh| refresh.as_str().to_owned()),
        sound_alerts: patch.sound_alerts,
        sound_events: patch.sound_events.as_ref().map(|events| {
            events
                .iter()
                .map(|event| event.as_str().to_owned())
                .collect()
        }),
        sound_tone: patch.sound_tone.map(|tone| tone.as_str().to_owned()),
    }
}

fn mode_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| {
            if let Some(wire) = state.node_attr(cx, node, "data-mode") {
                state.apply_mode(&wire, cx);
            }
        });
    }
}

fn theme_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| {
            if let Some(wire) = state.node_attr(cx, node, "data-theme") {
                state.apply_theme(&wire, cx);
            }
        });
    }
}

fn reduce_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| {
            if let Some(wire) = state.node_attr(cx, node, "data-reduce-motion") {
                state.apply_reduce(&wire, cx);
            }
        });
    }
}

fn splash_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| {
            if let Some(wire) = state.node_attr(cx, node, "data-splash") {
                state.apply_splash(&wire, cx);
            }
        });
    }
}

fn sound_alerts_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| {
            if let Some(wire) = state.node_attr(cx, node, "data-sound-alerts") {
                state.apply_sound_alerts(&wire, cx);
            }
        });
    }
}

fn sound_event_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| {
            if let Some(wire) = state.node_attr(cx, node, "data-sound-event") {
                state.apply_sound_event(&wire, cx);
            }
        });
    }
}

fn tone_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| {
            if let Some(wire) = state.node_attr(cx, node, "data-tone") {
                state.apply_tone(&wire, cx);
            }
        });
    }
}

fn refresh_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| {
            if let Some(wire) = state.node_attr(cx, node, "data-refresh") {
                state.apply_refresh(&wire, cx);
            }
        });
    }
}

fn pause_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let node = event.current_target;
        let _ = weak.update(cx, |state, cx| {
            if let Some(wire) = state.node_attr(cx, node, "data-minutes") {
                state.pause_for(&wire, cx);
            }
        });
    }
}

fn resume_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |_event, _window, cx| {
        let _ = weak.update(cx, SettingsWindow::resume);
    }
}

fn form_handler(
    weak: WeakEntity<SettingsWindow>,
) -> impl Fn(&DomEvent, &mut Window, &mut App) + 'static {
    move |event, _window, cx| {
        let DomEventKind::Submit { values } = &event.kind else {
            return;
        };
        let value = |name: &str| -> String {
            values
                .iter()
                .find(|(key, _)| key == name)
                .map_or_else(String::new, |(_, value)| value.clone())
        };
        let fields = SettingsFields {
            geoip_database: value("geoip_database"),
            map_home_lat: value("map_home_lat"),
            map_home_lon: value("map_home_lon"),
            prompt_timeout_secs: value("prompt_timeout_secs"),
            history_max_rows: value("history_max_rows"),
            history_max_age_days: value("history_max_age_days"),
        };
        let _ = weak.update(cx, |state, cx| state.save_fields(&fields, cx));
    }
}

impl SettingsWindow {
    pub(super) fn new(
        page: Entity<HtmlDocument>,
        socket: PathBuf,
        initial: Initial,
        theme: &Theme,
        cx: &Context<'_, Self>,
    ) -> Self {
        Self {
            page,
            settings: initial.settings,
            geoip_enabled: initial.geoip_enabled,
            socket,
            mode: initial.mode,
            reduce_motion: initial.reduce_motion,
            theme: *theme,
            focus: cx.focus_handle(),
            subscriptions: Vec::new(),
            tasks: Vec::new(),
            notice: None,
            busy: false,
        }
    }

    fn bind_handlers(&mut self, cx: &mut Context<'_, Self>) -> Result<(), String> {
        let weak = cx.weak_entity();
        self.page
            .update(cx, |page, cx| {
                page.on_click(".s-mode", mode_handler(weak.clone()), cx)?;
                page.on_click(".s-theme", theme_handler(weak.clone()), cx)?;
                page.on_click(".s-reduce", reduce_handler(weak.clone()), cx)?;
                page.on_click(".s-splash", splash_handler(weak.clone()), cx)?;
                page.on_click(".s-refresh", refresh_handler(weak.clone()), cx)?;
                page.on_click(".s-sound-alerts", sound_alerts_handler(weak.clone()), cx)?;
                page.on_click(".s-sound-event", sound_event_handler(weak.clone()), cx)?;
                page.on_click(".s-tone", tone_handler(weak.clone()), cx)?;
                page.on_click(".s-pause", pause_handler(weak.clone()), cx)?;
                page.on_click("#s-resume", resume_handler(weak.clone()), cx)?;
                page.on_submit("#settings-form", form_handler(weak), cx)?;
                Ok::<(), sparklemotion::adapters::secondary::engine::EngineError>(())
            })
            .map_err(|error| error.to_string())?;
        let subscription = cx.subscribe(
            &self.page,
            |state: &mut Self, _, event: &DocumentEvent, cx| match event {
                DocumentEvent::Failed(message) | DocumentEvent::Warning(message) => {
                    state.notice = Some(message.clone());
                    cx.notify();
                }
                DocumentEvent::ResourceFailed(error) => {
                    state.notice = Some(error.to_string());
                    cx.notify();
                }
                _ => {}
            },
        );
        self.subscriptions.push(subscription);
        Ok(())
    }

    fn node_attr(&self, cx: &App, node: NodeId, name: &str) -> Option<String> {
        let handle = self.page.read(cx).handle();
        handle.read(cx, |doc| doc.attribute(node, name).ok().flatten())
    }

    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        let doc = view::document(
            &self.settings,
            self.geoip_enabled,
            self.notice.as_deref(),
            now_secs(),
            self.mode,
            self.reduce_motion,
        );
        let result = self.page.update(cx, |page, cx| page.set_html(&doc, cx));
        if let Err(error) = result {
            self.notice = Some(error.to_string());
        }
        cx.notify();
    }

    fn replace_settings(&mut self, settings: Settings, geoip_enabled: bool) {
        let (mode, reduce_motion) = appearance(&settings);
        self.settings = settings;
        self.geoip_enabled = geoip_enabled;
        if mode != self.mode {
            self.mode = mode;
            match Theme::load(mode) {
                Ok(theme) => self.theme = theme,
                Err(error) => self.notice = Some(format!("theme: {error}")),
            }
        }
        self.reduce_motion = reduce_motion;
    }

    fn apply_mode(&mut self, wire: &str, cx: &mut Context<'_, Self>) {
        if let Ok(mode) = wire.parse::<ModeSetting>() {
            self.send_command(
                Request::SetMode {
                    mode: mode.as_str().to_owned(),
                },
                cx,
            );
        } else {
            self.notice = Some(format!("unknown mode {wire:?}"));
            self.refresh(cx);
        }
    }

    fn apply_theme(&mut self, wire: &str, cx: &mut Context<'_, Self>) {
        if let Ok(theme) = wire.parse::<ThemeSetting>() {
            self.send_patch(
                &SettingsPatch {
                    theme: Some(theme),
                    ..SettingsPatch::default()
                },
                cx,
            );
        } else {
            self.notice = Some(format!("unknown theme {wire:?}"));
            self.refresh(cx);
        }
    }

    fn apply_reduce(&mut self, wire: &str, cx: &mut Context<'_, Self>) {
        let value = match wire {
            "system" => None,
            "on" => Some(true),
            "off" => Some(false),
            other => {
                self.notice = Some(format!("unknown reduced-motion choice {other:?}"));
                self.refresh(cx);
                return;
            }
        };
        self.send_patch(
            &SettingsPatch {
                reduce_motion: Some(value),
                ..SettingsPatch::default()
            },
            cx,
        );
    }

    fn apply_splash(&mut self, wire: &str, cx: &mut Context<'_, Self>) {
        let on = match wire {
            "true" => true,
            "false" => false,
            other => {
                self.notice = Some(format!("bad splash value {other:?}"));
                self.refresh(cx);
                return;
            }
        };
        self.send_patch(
            &SettingsPatch {
                splash: Some(on),
                ..SettingsPatch::default()
            },
            cx,
        );
    }

    fn apply_sound_alerts(&mut self, wire: &str, cx: &mut Context<'_, Self>) {
        let on = match wire {
            "true" => true,
            "false" => false,
            other => {
                self.notice = Some(format!("bad sound alert value {other:?}"));
                self.refresh(cx);
                return;
            }
        };
        self.send_patch(
            &SettingsPatch {
                sound_alerts: Some(on),
                ..SettingsPatch::default()
            },
            cx,
        );
    }

    fn apply_sound_event(&mut self, wire: &str, cx: &mut Context<'_, Self>) {
        let Ok(event) = wire.parse::<SoundEvent>() else {
            self.notice = Some(format!("unknown sound event {wire:?}"));
            self.refresh(cx);
            return;
        };
        let mut events = self.settings.sound_events.clone();
        if let Some(pos) = events.iter().position(|candidate| *candidate == event) {
            events.remove(pos);
        } else {
            events.push(event);
        }
        self.send_patch(
            &SettingsPatch {
                sound_events: Some(events),
                ..SettingsPatch::default()
            },
            cx,
        );
    }

    fn apply_tone(&mut self, wire: &str, cx: &mut Context<'_, Self>) {
        if let Ok(tone) = wire.parse::<SoundTone>() {
            self.send_patch(
                &SettingsPatch {
                    sound_tone: Some(tone),
                    ..SettingsPatch::default()
                },
                cx,
            );
        } else {
            self.notice = Some(format!("unknown sound tone {wire:?}"));
            self.refresh(cx);
        }
    }

    fn apply_refresh(&mut self, wire: &str, cx: &mut Context<'_, Self>) {
        if let Ok(refresh) = wire.parse::<Refresh>() {
            self.send_patch(
                &SettingsPatch {
                    blocklist_refresh: Some(refresh),
                    ..SettingsPatch::default()
                },
                cx,
            );
        } else {
            self.notice = Some(format!("unknown blocklist cadence {wire:?}"));
            self.refresh(cx);
        }
    }

    fn pause_for(&mut self, wire: &str, cx: &mut Context<'_, Self>) {
        let Ok(minutes) = wire.parse::<u32>() else {
            self.notice = Some(format!("bad pause length {wire:?}"));
            self.refresh(cx);
            return;
        };
        self.send_command(Request::PauseFiltering { minutes }, cx);
    }

    fn resume(&mut self, cx: &mut Context<'_, Self>) {
        self.send_command(Request::resume_filtering(), cx);
    }

    fn save_fields(&mut self, fields: &SettingsFields, cx: &mut Context<'_, Self>) {
        let patch = match fields.to_patch() {
            Ok(patch) => patch,
            Err(message) => {
                self.notice = Some(message);
                self.refresh(cx);
                return;
            }
        };
        // Check ranges locally against the stored settings so an obvious
        // mistake is reported without a round trip; the agent validates again.
        if let Err(error) = self.settings.with_patch(&patch) {
            self.notice = Some(error.to_string());
            self.refresh(cx);
            return;
        }
        self.send_patch(&patch, cx);
    }

    fn send_patch(&mut self, patch: &SettingsPatch, cx: &Context<'_, Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = None;
        let dto = patch_to_dto(patch);
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { client::send_update(&socket, dto) })
                .await;
            let _ = this.update(cx, |state, cx| state.on_update(outcome, cx));
        });
        self.push_task(task);
    }

    fn send_command(&mut self, request: Request, cx: &Context<'_, Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = None;
        let socket = self.socket.clone();
        let task = cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { client::send_command(&socket, &request) })
                .await;
            let _ = this.update(cx, |state, cx| state.on_command(outcome, cx));
        });
        self.push_task(task);
    }

    fn on_update(&mut self, outcome: UpdateOutcome, cx: &mut Context<'_, Self>) {
        self.busy = false;
        match outcome {
            UpdateOutcome::Updated(dto) => {
                let geoip_enabled = dto.geoip_enabled;
                let settings = settings_from_dto(&dto);
                self.notice = None;
                self.replace_settings(settings, geoip_enabled);
                self.refresh(cx);
            }
            UpdateOutcome::Failed(message) => {
                self.notice = Some(message);
                self.refresh(cx);
            }
        }
    }

    fn on_command(&mut self, outcome: CommandOutcome, cx: &mut Context<'_, Self>) {
        match outcome {
            CommandOutcome::Failed(message) => {
                self.busy = false;
                self.notice = Some(message);
                self.refresh(cx);
            }
            CommandOutcome::Done => {
                // Re-read the snapshot so the mode and pause status shown are
                // what the agent stored.
                let socket = self.socket.clone();
                let task = cx.spawn(async move |this, cx| {
                    let outcome = cx
                        .background_spawn(async move { client::fetch_snapshot(&socket) })
                        .await;
                    let _ = this.update(cx, |state, cx| state.on_snapshot(outcome, cx));
                });
                self.push_task(task);
            }
        }
    }

    fn on_snapshot(&mut self, outcome: SnapshotOutcome, cx: &mut Context<'_, Self>) {
        self.busy = false;
        match outcome {
            SnapshotOutcome::Loaded(snapshot) => {
                let geoip_enabled = snapshot.settings.geoip_enabled;
                let settings = settings_from_dto(&snapshot.settings);
                self.notice = None;
                self.replace_settings(settings, geoip_enabled);
                self.refresh(cx);
            }
            SnapshotOutcome::Failed(message) => {
                self.notice = Some(message);
                self.refresh(cx);
            }
        }
    }

    fn push_task(&mut self, task: Task<()>) {
        self.tasks.retain(|existing| !existing.is_ready());
        if self.tasks.len() >= MAX_TASKS {
            drop(self.tasks.remove(0));
        }
        self.tasks.push(task);
    }
}

fn close_on_escape(event: &KeyDownEvent, window: &mut Window) {
    if event.keystroke.key.eq_ignore_ascii_case("escape") {
        window.remove_window();
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme;
        div()
            .id("settings-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_this, event: &KeyDownEvent, window, _cx| {
                close_on_escape(event, window);
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(Hsla::from(theme.surface))
            .child(div().flex_1().min_h_0().min_w_0().child(self.page.clone()))
    }
}

/// Open the window for the fetched settings.
///
/// # Errors
///
/// Returns `SettingsError` when the HTML document is refused or the window
/// cannot be opened.
pub(super) fn open(
    initial: Initial,
    socket: &Path,
    theme: &Theme,
    cx: &mut App,
) -> Result<(), SettingsError> {
    let html = view::document(
        &initial.settings,
        initial.geoip_enabled,
        None,
        now_secs(),
        initial.mode,
        initial.reduce_motion,
    );
    let page =
        HtmlDocument::new(&html, "", cx).map_err(|error| SettingsError::Page(error.to_string()))?;
    let page = cx.new(|_| page);
    let root = cx.new(|cx| SettingsWindow::new(page, socket.to_path_buf(), initial, theme, cx));
    root.update(cx, SettingsWindow::bind_handlers)
        .map_err(SettingsError::Page)?;
    let title = window_title();
    let bounds = Bounds::centered(None, size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), cx);
    let root_for_window = root.clone();
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some(APP_ID.to_owned()),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title(&title);
            root_for_window.update(cx, |state, cx| {
                state.focus.focus(window, cx);
            });
            root_for_window
        },
    )
    .map(drop)
    .map_err(|error| SettingsError::Window(error.to_string()))
}
