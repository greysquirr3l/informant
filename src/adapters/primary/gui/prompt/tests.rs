use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyWindowHandle, AppContext as _, Context, Entity, HeadlessAppContext, IntoElement, Render,
    Window, div, prelude::*, px, size,
};
use sparklemotion::adapters::primary::document::HtmlDocument;
use sparklemotion::domain::item::DisplayItem;

use super::client::FetchOutcome;
use super::view::{self, KeyAction, PromptUiState};
use super::window::PromptWindow;
use super::*;
use crate::adapters::primary::gui::theme::{Theme, ThemeMode};
use crate::application::ipc::{DurationOptionDto, PendingDto, PromptViewDto, ScopeOptionDto};
use crate::application::prompt_wire::{
    answer_request, prompt_view_from_dto, prompt_view_to_dto, scope_from_wire, scope_to_wire,
};
use crate::domain::prompt::{DurationOption, PromptId, PromptView, ScopeOption};
use crate::domain::rule::RuleScope;
use crate::domain::value::{RuleDuration, Verdict};

type R = Result<(), Box<dyn std::error::Error>>;

fn fixture() -> PromptView {
    PromptView {
        id: PromptId(7),
        app_name: "Visual Studio Code".into(),
        process_path: "/usr/share/code/code --type=renderer".into(),
        headline: "Visual Studio Code wants to connect to main.vscode-cdn.net".into(),
        destination: "main.vscode-cdn.net:443 (tcp)".into(),
        pending_badge: Some("+2".into()),
        status_line: Some("auto-answered 3 minutes ago".into()),
        scope_options: vec![
            ScopeOption {
                scope: RuleScope::ProcessAny,
                label: "Any connection".into(),
                selected: false,
            },
            ScopeOption {
                scope: RuleScope::ProcessAndDomain,
                label: "Only domain vscode-cdn.net".into(),
                selected: true,
            },
            ScopeOption {
                scope: RuleScope::ProcessAndHost,
                label: "Only host main.vscode-cdn.net".into(),
                selected: false,
            },
            ScopeOption {
                scope: RuleScope::ProcessAndPort,
                label: "Only port 443".into(),
                selected: false,
            },
        ],
        duration_options: vec![
            DurationOption {
                duration: RuleDuration::Once,
                label: "Once".into(),
                selected: false,
            },
            DurationOption {
                duration: std::num::NonZeroU32::new(300)
                    .map_or(RuleDuration::Once, RuleDuration::For),
                label: "5 minutes".into(),
                selected: false,
            },
            DurationOption {
                duration: RuleDuration::Always,
                label: "Forever".into(),
                selected: true,
            },
        ],
    }
}

fn pending_fixture() -> Vec<PendingDto> {
    vec![
        PendingDto {
            prompt_id: 7,
            process: "/usr/share/code/code".into(),
            destination: "main.vscode-cdn.net:443 (tcp)".into(),
            age_secs: 3,
        },
        PendingDto {
            prompt_id: 8,
            process: "/usr/bin/curl".into(),
            destination: "example.com:443 (tcp)".into(),
            age_secs: 12,
        },
    ]
}

const SNAPSHOT: &str = r##"<svg width="0" height="0" style="position:absolute" aria-hidden="true"><symbol id="p-app" viewBox="0 0 24 24"><rect x="4" y="5" width="16" height="14" rx="3" fill="none" stroke="currentColor" stroke-width="1.8"/><path d="M4 9h16" fill="none" stroke="currentColor" stroke-width="1.8"/></symbol><symbol id="p-chev" viewBox="0 0 24 24"><path d="M8 9l4-4 4 4M8 15l4 4 4-4" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/></symbol><symbol id="p-info" viewBox="0 0 24 24"><circle cx="12" cy="12" r="9" fill="none" stroke="currentColor" stroke-width="1.8"/><path d="M12 11v6M12 7.5v.5" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/></symbol></svg><div class="p-card"><div class="p-icon" aria-hidden="true"><svg viewBox="0 0 24 24"><use href="#p-app"/></svg></div><header class="p-head" style="anchor-name: --prompt-head"><div class="p-headline"><span class="p-headline-text">Visual Studio Code wants to connect to main.vscode-cdn.net</span><button id="pending-badge" class="p-badge" type="button" popovertarget="pending-menu" aria-label="Other pending prompts">+2</button></div><div class="p-status" role="status">auto-answered 3 minutes ago</div><div class="p-strip" role="toolbar" aria-label="Prompt actions"><button id="p-info" class="p-icon-btn" type="button" aria-label="Details" aria-pressed="false"><svg viewBox="0 0 24 24"><use href="#p-info"/></svg></button></div></header><div class="p-body"><div class="p-duration-row"><button id="duration-toggle" class="p-duration" type="button" popovertarget="duration-menu" style="anchor-name: --prompt-duration" aria-label="Choose duration"><span>Forever</span><svg viewBox="0 0 24 24"><use href="#p-chev"/></svg></button></div><div class="p-scope-list"><label class="p-scope" data-scope="process-any" data-scope-first="true"><input type="radio" name="p-scope" value="process-any"><span class="p-scope-text">Any connection</span></label><div class="p-scope-row"><label class="p-scope" data-scope="process-and-domain"><input type="radio" name="p-scope" value="process-and-domain" aria-label="Only domain vscode-cdn.net" checked></label><button type="button" class="p-scope-trigger" popovertarget="scope-menu" style="anchor-name: --prompt-scope" aria-label="Choose scope"><span>Only domain vscode-cdn.net</span><svg viewBox="0 0 24 24"><use href="#p-chev"/></svg></button></div></div><div class="p-actions"><button id="deny-btn" class="btn tonal p-deny" type="button">Deny</button><button id="allow-btn" class="btn primary p-allow" type="button">Allow</button></div></div></div><div id="pending-menu" popover class="menu p-menu p-pending-menu p-menu-end" style="position-anchor: --prompt-head"><button class="menu-item p-pending-item" type="button" data-prompt-id="8"><span class="p-pending-proc">/usr/bin/curl</span><span class="p-pending-dest">example.com:443 (tcp)</span></button></div><div id="scope-menu" popover class="menu p-menu" style="position-anchor: --prompt-scope"><button class="menu-item p-scope-item" type="button" data-scope="process-and-domain" aria-selected="true">Only domain vscode-cdn.net</button><button class="menu-item p-scope-item" type="button" data-scope="process-and-host" aria-selected="false">Only host main.vscode-cdn.net</button><button class="menu-item p-scope-item" type="button" data-scope="process-and-port" aria-selected="false">Only port 443</button></div><div id="duration-menu" popover class="menu p-menu" style="position-anchor: --prompt-duration"><button class="menu-item p-duration-item" type="button" data-duration="once" aria-selected="false">Once</button><button class="menu-item p-duration-item" type="button" data-duration="5m" aria-selected="false">5 minutes</button><button class="menu-item p-duration-item" type="button" data-duration="always" aria-selected="true">Forever</button></div>"##;

#[test]
fn snapshot_renders_the_prompt_card_for_a_fixture() {
    let view = fixture();
    let ui = PromptUiState::initial(&view);
    let body = view::render_body(&view, &ui, &pending_fixture());
    assert_eq!(body, SNAPSHOT);
}

#[test]
fn window_identity_and_prompt_document() {
    assert_eq!(APP_ID, "io.github.greysquirr3l.informant.prompt");
    assert_eq!(
        window_title(&fixture()),
        "Informant \u{2014} Visual Studio Code"
    );
    let view = fixture();
    let ui = PromptUiState::initial(&view);
    let doc = view::document(&view, &ui, &pending_fixture(), ThemeMode::Dark, true);
    assert!(doc.starts_with("<!doctype html>"));
    assert!(doc.contains("<body class=\"theme-dark reduce-motion\">"));
    assert!(doc.contains(".p-card"));
    assert!(doc.contains("+2"));
    assert!(doc.contains("auto-answered 3 minutes ago"));
}

#[test]
fn key_actions_and_scope_digits_follow_the_view() {
    assert_eq!(view::key_action("a"), Some(KeyAction::Allow));
    assert_eq!(view::key_action("A"), Some(KeyAction::Allow));
    assert_eq!(view::key_action("d"), Some(KeyAction::Deny));
    assert_eq!(view::key_action("escape"), Some(KeyAction::Close));
    assert_eq!(view::key_action("1"), Some(KeyAction::Scope(1)));
    assert_eq!(view::key_action("4"), Some(KeyAction::Scope(4)));
    assert_eq!(view::key_action("5"), None);
    assert_eq!(view::key_action("x"), None);
    let v = fixture();
    assert_eq!(view::scope_for_digit(&v, 1), Some(RuleScope::ProcessAny));
    assert_eq!(
        view::scope_for_digit(&v, 2),
        Some(RuleScope::ProcessAndDomain)
    );
    assert_eq!(
        view::scope_for_digit(&v, 4),
        Some(RuleScope::ProcessAndPort)
    );
    assert_eq!(view::scope_for_digit(&v, 0), None);
    assert_eq!(view::scope_for_digit(&v, 5), None);
}

#[test]
fn escaping_keeps_markup_out_of_the_card() {
    assert_eq!(
        view::escape_html("<script>alert(\"x\")</script> & 'y'"),
        "&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; &#39;y&#39;"
    );
    let mut v = fixture();
    v.headline = "evil <img src=x> & co".into();
    let ui = PromptUiState::initial(&v);
    let body = view::render_body(&v, &ui, &[]);
    assert!(body.contains("evil &lt;img src=x&gt; &amp; co"));
    assert!(!body.contains("<img src=x>"));
}

#[test]
fn answer_request_is_the_pure_decision_mapping() {
    assert_eq!(
        answer_request(
            PromptId(7),
            RuleScope::ProcessAndDomain,
            Verdict::Deny,
            RuleDuration::Always,
        ),
        crate::application::ipc::Request::AnswerPrompt {
            prompt_id: 7,
            scope: "process-and-domain".into(),
            verdict: "deny".into(),
            duration: "always".into(),
        }
    );
    assert_eq!(
        answer_request(
            PromptId(7),
            RuleScope::ProcessAndPort,
            Verdict::Allow,
            RuleDuration::Once,
        ),
        crate::application::ipc::Request::AnswerPrompt {
            prompt_id: 7,
            scope: "process-and-port".into(),
            verdict: "allow".into(),
            duration: "once".into(),
        }
    );
}

#[test]
fn wire_view_round_trips_for_the_fixture() -> R {
    let view = fixture();
    let dto = prompt_view_to_dto(&view);
    assert_eq!(dto.scope_options.len(), 4);
    assert!(matches!(dto.scope_options.get(1), Some(d) if d.scope == "process-and-domain"));
    let back = prompt_view_from_dto(dto)?;
    assert_eq!(back, view);
    assert_eq!(
        scope_from_wire(scope_to_wire(RuleScope::HostAnyProcess)),
        Some(RuleScope::HostAnyProcess)
    );
    let mut dto = PromptViewDto {
        prompt_id: 1,
        app_name: String::new(),
        process_path: String::new(),
        headline: String::new(),
        destination: String::new(),
        pending_badge: None,
        status_line: None,
        scope_options: vec![ScopeOptionDto {
            scope: "bogus".into(),
            label: String::new(),
            selected: false,
        }],
        duration_options: Vec::new(),
    };
    dto.duration_options.push(DurationOptionDto {
        duration: "5m".into(),
        label: String::new(),
        selected: false,
    });
    assert!(prompt_view_from_dto(dto).is_err());
    Ok(())
}

struct Shell {
    page: Entity<HtmlDocument>,
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(self.page.clone())
    }
}

fn painted_texts(
    cx: &mut HeadlessAppContext,
    handle: AnyWindowHandle,
    page: &Entity<HtmlDocument>,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    for _ in 0..3 {
        cx.update_window(handle, |_, window, _| window.refresh())
            .map_err(|error| error.to_string())?;
        cx.run_until_parked();
    }
    let texts = cx
        .update(|cx| {
            let doc = page.read(cx).handle();
            let frame = doc.frame(cx)?;
            let mut texts: Vec<String> = Vec::new();
            for item in frame.flat.items() {
                if let DisplayItem::GlyphRun(run) = item
                    && let Ok(text) = doc.read(cx, |doc| doc.text_content(run.node))
                {
                    let text = text.trim().to_owned();
                    if !text.is_empty() && !texts.contains(&text) {
                        texts.push(text);
                    }
                }
            }
            Some(texts)
        })
        .ok_or("no painted frame")?;
    Ok(texts)
}

fn painted_text(html: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let text_system: Arc<dyn gpui::PlatformTextSystem> =
        Arc::new(gpui_wgpu::CosmicTextSystem::new("IBM Plex Sans"));
    let mut cx = HeadlessAppContext::with_platform(
        text_system,
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    let page = cx
        .update(|cx| HtmlDocument::new(html, "", cx))
        .map_err(|error| error.to_string())?;
    let page = cx.update(|cx| cx.new(|_| page));
    let shell_page = page.clone();
    let window = cx
        .open_window(size(px(440.0), px(300.0)), move |_, cx| {
            cx.new(|_| Shell { page: shell_page })
        })
        .map_err(|error| error.to_string())?;
    let handle: AnyWindowHandle = window.into();
    cx.simulate_window_scale_factor_change(handle, 1.0);
    painted_texts(&mut cx, handle, &page)
}

fn body_class(
    cx: &mut HeadlessAppContext,
    page: &Entity<HtmlDocument>,
) -> Result<String, Box<dyn std::error::Error>> {
    cx.update(|cx| {
        let doc = page.read(cx).handle();
        let body = doc
            .query_selector(cx, "body")
            .map_err(|error| error.to_string())?
            .ok_or("no body element")?;
        let class = doc
            .read(cx, |doc| doc.attribute(body, "class"))
            .map_err(|error| error.to_string())?;
        Ok::<String, Box<dyn std::error::Error>>(class.unwrap_or_default())
    })
}

/// A headless prompt window wired like `open` without a real compositor or
/// agent socket, so the switch path can be driven with a constructed outcome.
struct PromptHarness {
    cx: HeadlessAppContext,
    root: Entity<PromptWindow>,
    handle: AnyWindowHandle,
    page: Entity<HtmlDocument>,
}

impl PromptHarness {
    fn open(view: &PromptView, reduce_motion: bool) -> Result<Self, Box<dyn std::error::Error>> {
        let text_system: Arc<dyn gpui::PlatformTextSystem> =
            Arc::new(gpui_wgpu::CosmicTextSystem::new("IBM Plex Sans"));
        let mut cx = HeadlessAppContext::with_platform(
            text_system,
            Arc::new(()),
            gpui_platform::current_headless_renderer,
        );
        let ui = PromptUiState::initial(view);
        let html = view::document(
            view,
            &ui,
            &pending_fixture(),
            ThemeMode::Dark,
            reduce_motion,
        );
        let page = cx
            .update(|cx| HtmlDocument::new(&html, "", cx))
            .map_err(|error| error.to_string())?;
        let page = cx.update(|cx| cx.new(|_| page));
        let theme = Theme::load(ThemeMode::Dark)?;
        let root_page = page.clone();
        let root_view = view.clone();
        let root = cx.update(|cx| {
            cx.new(|cx| {
                PromptWindow::new(
                    root_page,
                    Box::new(root_view),
                    PathBuf::from("/nonexistent/informant-test.sock"),
                    ThemeMode::Dark,
                    reduce_motion,
                    &theme,
                    cx,
                )
            })
        });
        let window_root = root.clone();
        let window = cx
            .open_window(size(px(440.0), px(300.0)), move |_, _| window_root)
            .map_err(|error| error.to_string())?;
        let handle: AnyWindowHandle = window.into();
        cx.simulate_window_scale_factor_change(handle, 1.0);
        Ok(Self {
            cx,
            root,
            handle,
            page,
        })
    }

    fn update<R>(
        &mut self,
        f: impl FnOnce(&mut PromptWindow, &mut Window, &mut Context<'_, PromptWindow>) -> R,
    ) -> Result<R, Box<dyn std::error::Error>> {
        let root = self.root.clone();
        self.cx
            .update_window(self.handle, |_, window, cx| {
                root.update(cx, |state, cx| f(state, window, cx))
            })
            .map_err(|error| error.to_string().into())
    }
}

fn details_panel_present(h: &mut PromptHarness) -> Result<bool, Box<dyn std::error::Error>> {
    let page = h.page.clone();
    h.cx.run_until_parked();
    h.cx.update(|cx| {
        let doc = page.read(cx).handle();
        let found = doc
            .query_selector(cx, ".p-details")
            .map_err(|error| error.to_string())?;
        Ok::<bool, Box<dyn std::error::Error>>(found.is_some())
    })
}

#[test]
fn details_toggle_opens_and_closes_the_details_panel() -> R {
    let mut h = PromptHarness::open(&fixture(), false)?;
    assert!(
        !details_panel_present(&mut h)?,
        "the details panel starts closed"
    );
    h.update(|state, _window, cx| state.toggle_details(cx))?;
    assert!(
        details_panel_present(&mut h)?,
        "the details panel opens after one toggle"
    );
    h.update(|state, _window, cx| state.toggle_details(cx))?;
    assert!(
        !details_panel_present(&mut h)?,
        "the details panel closes again"
    );
    Ok(())
}

fn view_b() -> PromptView {
    let mut b = fixture();
    b.id = PromptId(8);
    b.app_name = "curl".into();
    b.headline = "curl wants to connect to example.com".into();
    b.destination = "example.com:443 (tcp)".into();
    b.pending_badge = Some("+1".into());
    b.status_line = Some("auto-answered 12 minutes ago".into());
    b
}

#[test]
fn pending_switch_replaces_the_view_and_the_painted_prompt() -> R {
    let a = fixture();
    let b = view_b();
    let mut h = PromptHarness::open(&a, true)?;
    let switched = h.update(|state, window, cx| {
        let began = state.begin_switch(b.id);
        state.on_switched(
            b.id,
            FetchOutcome::Found {
                view: b.clone(),
                pending: Some(pending_fixture()),
            },
            window,
            cx,
        );
        began
    })?;
    assert!(switched, "a new target must start a switch");
    let (id, headline) = h.cx.update(|cx| {
        let state = h.root.read(cx);
        (state.view().id, state.view().headline.clone())
    });
    assert_eq!(id, b.id);
    assert_eq!(headline, b.headline);
    let painted = painted_texts(&mut h.cx, h.handle, &h.page)?.join("\n");
    assert!(
        painted.contains(&b.headline),
        "new headline not painted: {painted}"
    );
    assert!(
        painted.contains("auto-answered 12 minutes ago"),
        "new status not painted: {painted}"
    );
    assert!(painted.contains("+1"), "new badge not painted: {painted}");
    assert!(
        !painted.contains(&a.headline),
        "old headline still painted: {painted}"
    );
    assert!(
        !painted.contains("auto-answered 3 minutes ago"),
        "old status still painted: {painted}"
    );
    let class = body_class(&mut h.cx, &h.page)?;
    assert!(
        class.contains("reduce-motion"),
        "refresh dropped reduce-motion from the body class: {class}"
    );
    Ok(())
}

#[test]
fn stale_or_mismatched_switch_responses_are_ignored() -> R {
    let a = fixture();
    let b = view_b();
    let mut h = PromptHarness::open(&a, false)?;
    let observed = h.update(|state, window, cx| {
        let current = state.begin_switch(a.id);
        let first = state.begin_switch(b.id);
        let second = state.begin_switch(PromptId(9));
        let duplicate = state.begin_switch(PromptId(9));
        state.on_switched(
            b.id,
            FetchOutcome::Found {
                view: b.clone(),
                pending: None,
            },
            window,
            cx,
        );
        let after_stale = (state.view().id, state.begin_switch(PromptId(9)));
        state.on_switched(
            PromptId(9),
            FetchOutcome::Found {
                view: a.clone(),
                pending: None,
            },
            window,
            cx,
        );
        (
            current,
            first,
            second,
            duplicate,
            after_stale,
            state.view().id,
        )
    })?;
    assert_eq!(
        observed,
        (false, true, true, false, (a.id, false), a.id),
        "guards and stale outcomes should follow the in-flight target"
    );
    Ok(())
}

#[test]
fn headless_window_paints_the_domain_strings() -> R {
    let view = fixture();
    let ui = PromptUiState::initial(&view);
    let html = view::document(&view, &ui, &pending_fixture(), ThemeMode::Dark, false);
    let texts = painted_text(&html)?;
    let joined = texts.join("\n");
    assert!(
        joined.contains("+2"),
        "missing badge in painted text: {joined}"
    );
    assert!(
        joined.contains("auto-answered 3 minutes ago"),
        "missing status line in painted text: {joined}"
    );
    assert!(
        joined.contains(&view.headline),
        "missing headline in painted text: {joined}"
    );
    assert!(
        joined.contains("Only domain vscode-cdn.net"),
        "missing scope label in painted text: {joined}"
    );
    assert!(
        joined.contains("Forever"),
        "missing default duration in painted text: {joined}"
    );
    Ok(())
}
