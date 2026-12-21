//! The native connection list: a `uniform_list` of fixed-height rows.
//!
//! Only the visible range is built each frame; each row paints label strings
//! that were formatted by the application view model (never recomputed here).
//! Rows are stateless `RenderOnce` components with `.id()` and
//! `.group()/.group_hover()` for the focus action. A right-click opens the
//! native context menu (copy fields, Allow/Deny rule creation via IPC).

use std::num::NonZeroU32;
#[cfg(test)]
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, BoxShadow, ClipboardItem, Context, Entity, FocusHandle, Hsla, IntoElement, MouseButton,
    MouseDownEvent, Pixels, Point, Render, RenderOnce, SharedString, Styled, Subscription,
    UniformListScrollHandle, WeakEntity, Window, anchored, deferred, div, point, prelude::*, px,
    uniform_list,
};

#[cfg(test)]
use super::probe;
use super::shell::ShellState;
use crate::application::connections_model::ConnectionsModel;
use crate::application::connections_vm::{BadgeTone, FocusActionVm, ListRowVm, RowKind};
use crate::domain::value::{RuleDuration, Verdict};

/// Fixed height of every row (group headings and events alike).
pub(super) const ROW_HEIGHT: f32 = 36.0;

/// First and last visible row indices for a uniform-height list.
///
/// Pure arithmetic used by the HTML fallback and by tests of the native list's
/// range. Returns an empty range when there is nothing to show.
#[cfg(test)]
#[must_use]
pub(super) fn visible_range(
    item_count: usize,
    scroll_offset: f32,
    viewport_height: f32,
    row_height: f32,
) -> Range<usize> {
    if item_count == 0 || row_height <= 0.0 || viewport_height <= 0.0 {
        return 0..0;
    }
    let offset = scroll_offset.max(0.0);
    let first = clamp_index((offset / row_height).floor(), item_count);
    let last = clamp_index(((offset + viewport_height) / row_height).ceil(), item_count);
    first..last.max(first)
}

#[cfg(test)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel offsets are non-negative and the result is clamped to the item count"
)]
fn clamp_index(value: f32, max: usize) -> usize {
    if value <= 0.0 {
        0
    } else {
        (value as usize).min(max)
    }
}

/// One row of the context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MenuEntry {
    Copy(&'static str, String),
    Rule(&'static str, Verdict, RuleDuration),
    Separator,
}

#[derive(Debug, Clone)]
struct ContextMenu {
    seq: u64,
    position: Point<Pixels>,
    entries: Vec<MenuEntry>,
}

fn menu_entries(row: &ListRowVm) -> Vec<MenuEntry> {
    let mut entries = Vec::new();
    if let Some(path) = &row.copy_process {
        entries.push(MenuEntry::Copy("Copy process path", path.clone()));
    }
    if let Some(host) = &row.copy_host {
        entries.push(MenuEntry::Copy("Copy host", host.clone()));
    }
    if let Some(ip) = &row.copy_ip {
        entries.push(MenuEntry::Copy("Copy IP", ip.clone()));
    }
    if !entries.is_empty() {
        entries.push(MenuEntry::Separator);
    }
    let five_minutes = RuleDuration::For(NonZeroU32::new(300).unwrap_or(NonZeroU32::MIN));
    entries.push(MenuEntry::Rule(
        "Allow for 5 minutes",
        Verdict::Allow,
        five_minutes,
    ));
    entries.push(MenuEntry::Rule(
        "Allow until restart",
        Verdict::Allow,
        RuleDuration::UntilRestart,
    ));
    entries.push(MenuEntry::Rule(
        "Allow permanently",
        Verdict::Allow,
        RuleDuration::Always,
    ));
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::Rule(
        "Deny for 5 minutes",
        Verdict::Deny,
        five_minutes,
    ));
    entries.push(MenuEntry::Rule(
        "Deny until restart",
        Verdict::Deny,
        RuleDuration::UntilRestart,
    ));
    entries.push(MenuEntry::Rule(
        "Deny permanently",
        Verdict::Deny,
        RuleDuration::Always,
    ));
    entries
}

/// The native list entity mounted in the shell's `gpui-view` slot.
pub(super) struct ConnectionsList {
    model: Entity<ConnectionsModel>,
    shell: WeakEntity<ShellState>,
    scroll: UniformListScrollHandle,
    theme: super::super::theme::Theme,
    focus: FocusHandle,
    menu: Option<ContextMenu>,
    #[expect(
        dead_code,
        reason = "holds the model observation for the list's lifetime"
    )]
    model_sub: Subscription,
}

impl ConnectionsList {
    pub(super) fn new(
        model: Entity<ConnectionsModel>,
        shell: WeakEntity<ShellState>,
        theme: &super::super::theme::Theme,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let model_sub = cx.observe(&model, |_list: &mut Self, _model, cx| cx.notify());
        Self {
            model,
            shell,
            scroll: UniformListScrollHandle::new(),
            theme: *theme,
            focus: cx.focus_handle(),
            menu: None,
            model_sub,
        }
    }

    fn open_menu(&mut self, seq: u64, position: Point<Pixels>, cx: &mut Context<'_, Self>) {
        let row = self.model.read(cx).row_vm_for_seq(seq);
        if let Some(row) = row {
            self.menu = Some(ContextMenu {
                seq,
                position,
                entries: menu_entries(&row),
            });
            cx.notify();
        }
    }

    fn close_menu(&mut self, cx: &mut Context<'_, Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    /// Scroll the list so row `index` is at the top. Test/diagnostic helper.
    #[cfg(test)]
    pub(super) fn scroll_to_item(&self, index: usize) {
        self.scroll.scroll_to_item(index, gpui::ScrollStrategy::Top);
    }
}

impl std::fmt::Debug for ConnectionsList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionsList")
            .field("menu_open", &self.menu.is_some())
            .finish_non_exhaustive()
    }
}

/// One painted row: a group heading or an event.
#[derive(IntoElement)]
struct ConnectionRow {
    index: usize,
    row: ListRowVm,
    theme: super::super::theme::Theme,
    shell: WeakEntity<ShellState>,
    list: WeakEntity<ConnectionsList>,
    focus: FocusHandle,
}

impl ConnectionRow {
    fn focus_button(
        index: usize,
        focus: FocusActionVm,
        theme: &super::super::theme::Theme,
        shell: WeakEntity<ShellState>,
    ) -> gpui::AnyElement {
        let token = focus.token;
        let aria = focus.aria;
        div()
            .id(("conn-focus", index))
            .invisible()
            .group_hover("conn-row", Styled::visible)
            .flex_none()
            .px_2()
            .h(px(24.0))
            .flex()
            .items_center()
            .rounded_md()
            .bg(Hsla::from(theme.hover))
            .text_xs()
            .text_color(Hsla::from(theme.accent))
            .cursor_pointer()
            .aria_label(SharedString::from(aria))
            .child(SharedString::from("Focus"))
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = shell.update(cx, |state, cx| state.focus_token_now(&token, cx));
            })
            .into_any_element()
    }

    fn group_row(
        self,
        primary: SharedString,
        secondary: SharedString,
        detail: SharedString,
    ) -> gpui::AnyElement {
        let theme = self.theme;
        let mut el = div()
            .id(("conn-row", self.index))
            .group("conn-row")
            .flex()
            .items_center()
            .gap_2()
            .h(px(ROW_HEIGHT))
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .px_3()
            .bg(Hsla::from(theme.surface))
            .border_b_1()
            .border_color(Hsla::from(theme.border))
            .child(
                div()
                    .flex_auto()
                    .max_w(px(240.0))
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(Hsla::from(theme.text))
                    .child(primary),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(Hsla::from(theme.muted))
                    .child(secondary),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(Hsla::from(theme.muted))
                    .child(detail),
            );
        if let Some(focus) = self.row.focus {
            el = el.child(Self::focus_button(self.index, focus, &theme, self.shell));
        }
        el.into_any_element()
    }

    fn event_row(
        self,
        primary: SharedString,
        secondary: SharedString,
        detail: SharedString,
        meta: SharedString,
        badge: SharedString,
    ) -> gpui::AnyElement {
        let theme = self.theme;
        let bg = if self.row.selected {
            theme.accent_tint
        } else {
            theme.panel
        };
        let (badge_plate, badge_ink) = match self.row.tone {
            BadgeTone::Allow => (theme.allow_tint, theme.allow),
            BadgeTone::Deny => (theme.deny_tint, theme.deny),
            BadgeTone::Silent => (theme.silent_tint, theme.silent),
            BadgeTone::Neutral => (theme.hover, theme.muted),
        };
        let seq = self.row.seq;
        let shell = self.shell.clone();
        let list = self.list;
        let focus = self.focus;
        let mut el = div()
            .id(("conn-row", self.index))
            .group("conn-row")
            .flex()
            .items_center()
            .gap_2()
            .h(px(ROW_HEIGHT))
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .px_3()
            .bg(Hsla::from(bg))
            .border_b_1()
            .border_color(Hsla::from(theme.border))
            .cursor_pointer()
            .hover(|style| style.bg(Hsla::from(theme.hover)))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.focus(&focus, cx);
                if let Some(seq) = seq {
                    let _ = shell.update(cx, |state, cx| state.select_event(seq, cx));
                }
            })
            .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, _, cx| {
                if let Some(seq) = seq {
                    let _ = list.update(cx, |state, cx| {
                        state.open_menu(seq, event.position, cx);
                    });
                }
            })
            .child(
                div()
                    .flex_auto()
                    .max_w(px(190.0))
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(Hsla::from(theme.text))
                    .child(primary),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(Hsla::from(theme.muted))
                    .child(secondary),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(88.0))
                    .truncate()
                    .text_xs()
                    .text_color(Hsla::from(theme.muted))
                    .child(detail),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(104.0))
                    .truncate()
                    .text_xs()
                    .text_color(Hsla::from(theme.muted))
                    .child(meta),
            );
        if !badge.is_empty() {
            el = el.child(Self::badge_chip(
                badge,
                Hsla::from(badge_plate),
                Hsla::from(badge_ink),
            ));
        }
        if let Some(focus_action) = self.row.focus {
            el = el.child(Self::focus_button(
                self.index,
                focus_action,
                &theme,
                self.shell,
            ));
        }
        el.into_any_element()
    }

    fn badge_chip(badge: SharedString, plate: Hsla, ink: Hsla) -> gpui::AnyElement {
        div()
            .flex_none()
            .h(px(20.0))
            .px_2()
            .flex()
            .items_center()
            .rounded_md()
            .bg(plate)
            .text_xs()
            .text_color(ink)
            .child(badge)
            .into_any_element()
    }
}

impl RenderOnce for ConnectionRow {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut this = self;
        let primary: SharedString = std::mem::take(&mut this.row.primary).into();
        let secondary: SharedString = std::mem::take(&mut this.row.secondary).into();
        let detail: SharedString = std::mem::take(&mut this.row.detail).into();
        let meta: SharedString = std::mem::take(&mut this.row.meta).into();
        let badge: SharedString = std::mem::take(&mut this.row.badge).into();
        #[cfg(test)]
        probe::record(
            this.index,
            &[
                primary.clone(),
                secondary.clone(),
                detail.clone(),
                meta.clone(),
                badge.clone(),
            ],
        );
        let _ = window;
        match this.row.kind {
            RowKind::Group => this.group_row(primary, secondary, detail),
            RowKind::Event => this.event_row(primary, secondary, detail, meta, badge),
        }
    }
}

impl Render for ConnectionsList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme;
        let model = self.model.clone();
        let shell = self.shell.clone();
        let list = cx.weak_entity();
        let focus = self.focus.clone();
        let item_count = self.model.read(cx).vm().rows.len();
        let rows = uniform_list("conn-rows", item_count, move |range, _window, cx| {
            let model = model.read(cx);
            let mut built = Vec::with_capacity(range.len());
            for index in range {
                if let Some(row) = model.row_vm(index) {
                    built.push(ConnectionRow {
                        index,
                        row,
                        theme,
                        shell: shell.clone(),
                        list: list.clone(),
                        focus: focus.clone(),
                    });
                }
            }
            built
        })
        .size_full()
        .track_scroll(&self.scroll);

        let mut root = div()
            .id("conn-list-root")
            .track_focus(&self.focus)
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(rows);

        if let Some(menu) = &self.menu {
            let menu_children = self.menu_children(menu, cx);
            root = root.child(deferred(
                anchored().position(menu.position).child(
                    div()
                        .id("conn-context-menu")
                        .occlude()
                        .flex()
                        .flex_col()
                        .w(px(224.0))
                        .py_1()
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(Hsla::from(theme.border))
                        .bg(Hsla::from(theme.panel))
                        .shadow(vec![BoxShadow {
                            offset: point(px(0.0), px(8.0)),
                            blur_radius: px(24.0),
                            spread_radius: px(-6.0),
                            color: Hsla::from(theme.shadow),
                            inset: false,
                        }])
                        .children(menu_children),
                ),
            ));
        }
        root
    }
}

impl ConnectionsList {
    fn menu_children(&self, menu: &ContextMenu, cx: &Context<'_, Self>) -> Vec<gpui::AnyElement> {
        let theme = self.theme;
        let list = cx.weak_entity();
        let shell = self.shell.clone();
        let seq = menu.seq;
        let mut out = Vec::with_capacity(menu.entries.len());
        for (index, entry) in menu.entries.iter().enumerate() {
            match entry {
                MenuEntry::Separator => {
                    out.push(
                        div()
                            .id(("menu-sep", index))
                            .h(px(1.0))
                            .w_full()
                            .my_1()
                            .bg(Hsla::from(theme.border))
                            .into_any_element(),
                    );
                }
                MenuEntry::Copy(label, text) => {
                    let text = text.clone();
                    let list = list.clone();
                    out.push(
                        menu_item(&theme, index, label, move |cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            let _ = list.update(cx, Self::close_menu);
                        })
                        .into_any_element(),
                    );
                }
                MenuEntry::Rule(label, verdict, duration) => {
                    let verdict = *verdict;
                    let duration = *duration;
                    let list = list.clone();
                    let shell = shell.clone();
                    out.push(
                        menu_item(&theme, index, label, move |cx| {
                            let _ = list.update(cx, Self::close_menu);
                            let _ = shell.update(cx, |state, cx| {
                                state.create_rule(seq, verdict, duration, cx);
                            });
                        })
                        .into_any_element(),
                    );
                }
            }
        }
        out
    }
}

fn menu_item<A: Fn(&mut App) + 'static>(
    theme: &super::super::theme::Theme,
    index: usize,
    label: &'static str,
    action: A,
) -> impl IntoElement + use<A> {
    let action = Rc::new(action);
    div()
        .id(("menu-item", index))
        .flex()
        .items_center()
        .h(px(30.0))
        .w_full()
        .px_3()
        .cursor_pointer()
        .text_sm()
        .text_color(Hsla::from(theme.text))
        .hover(|style| style.bg(Hsla::from(theme.hover)))
        .child(SharedString::from(label))
        .on_mouse_down(MouseButton::Left, move |_, _, cx| action(cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_range_handles_edges_and_scrolling() {
        assert_eq!(visible_range(0, 0.0, 360.0, 36.0), 0..0, "empty list");
        assert_eq!(visible_range(10, 0.0, 0.0, 36.0), 0..0, "zero viewport");
        assert_eq!(visible_range(10, 0.0, 360.0, 0.0), 0..0, "zero row");
        assert_eq!(visible_range(100, 0.0, 360.0, 36.0), 0..10, "one screenful");
        assert_eq!(visible_range(100, 36.0, 360.0, 36.0), 1..11, "one row down");
        assert_eq!(
            visible_range(100, 18.0, 360.0, 36.0),
            0..11,
            "partial top row"
        );
        assert_eq!(
            visible_range(100, 36.0, 90.0, 36.0),
            1..4,
            "partial bottom row"
        );
        assert_eq!(
            visible_range(100, 5000.0, 360.0, 36.0),
            100..100,
            "past the end"
        );
        assert_eq!(visible_range(15, 720.0, 360.0, 36.0), 15..15, "clamped");
        assert_eq!(
            visible_range(15, -50.0, 360.0, 36.0),
            0..10,
            "negative offset"
        );
    }

    #[test]
    fn menu_entries_carry_copy_fields_and_nine_rule_actions() {
        let row = ListRowVm {
            id: "event-1".into(),
            kind: RowKind::Event,
            primary: "curl".into(),
            secondary: "example.com".into(),
            detail: "tcp · 443".into(),
            meta: "Just now".into(),
            badge: "allowed".into(),
            tone: BadgeTone::Allow,
            selected: false,
            focus: None,
            copy_process: Some("/usr/bin/curl".into()),
            copy_host: Some("example.com".into()),
            copy_ip: Some("93.184.216.34".into()),
            seq: Some(1),
        };
        let entries = menu_entries(&row);
        let copies = entries
            .iter()
            .filter(|entry| matches!(entry, MenuEntry::Copy(..)))
            .count();
        let rules = entries
            .iter()
            .filter(|entry| matches!(entry, MenuEntry::Rule(..)))
            .count();
        assert_eq!(copies, 3);
        assert_eq!(rules, 6);
    }
}
