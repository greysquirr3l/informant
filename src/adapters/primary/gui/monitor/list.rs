//! The native connection list: a `uniform_list` of fixed-height rows.
//!
//! Only the visible range is built each frame; each row paints label strings
//! that were formatted by the application view model (never recomputed here).
//! Rows are stateless `RenderOnce` components with `.id()` and
//! `.group()/.group_hover()` for the focus action. A right-click opens the
//! native context menu (copy fields, Allow/Deny rule creation via IPC).

use std::num::NonZeroU32;
use std::rc::Rc;

use gpui::{
    App, BoxShadow, ClipboardItem, Context, Entity, FocusHandle, Hsla, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Point, Render, RenderOnce, SharedString, Size, Styled,
    Subscription, UniformListScrollHandle, WeakEntity, Window, anchored, deferred, div, point,
    prelude::*, px, size, uniform_list,
};

#[cfg(test)]
use super::probe;
use super::shell::ShellState;
use crate::application::connections_model::ConnectionsModel;
use crate::application::connections_sort::{SortColumn, SortDirection, SortSpec};
use crate::application::connections_vm::{
    BadgeTone, FocusActionVm, ListRowVm, RowColumns, RowKind, row_columns,
};
use crate::domain::value::{RuleDuration, Verdict};

/// Fixed height of every row (group headings and events alike).
pub(super) const ROW_HEIGHT: f32 = 36.0;

/// Width of the app column on event rows and in the header.
const COL_APP: f32 = 190.0;
/// Width of the port column.
const COL_PORT: f32 = 88.0;
/// Width of the time column.
const COL_TIME: f32 = 104.0;
/// Width of the verdict column.
const COL_VERDICT: f32 = 124.0;
/// Width reserved at the row end for the hover Focus button.
const COL_FOCUS: f32 = 52.0;
/// Height of the column header strip.
const HEADER_HEIGHT: f32 = 28.0;

/// Context menu width in logical pixels.
const MENU_WIDTH: f32 = 224.0;
/// Vertical padding of the menu shell (`py_1`, both sides).
const MENU_PADDING: f32 = 8.0;
/// Height of one menu item (`h(px(30.0))`).
const MENU_ITEM_HEIGHT: f32 = 30.0;
/// Height of one separator including its `my_1` margins.
const MENU_SEPARATOR_HEIGHT: f32 = 9.0;
/// Minimum gap kept between the menu and the window edges.
const MENU_MARGIN: f32 = 8.0;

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
    /// Keyboard-highlighted entry, set once an arrow key is pressed.
    cursor: Option<usize>,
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

/// Height of a rendered context menu in logical pixels.
#[must_use]
fn menu_height(entries: &[MenuEntry]) -> f32 {
    let items: f32 = entries
        .iter()
        .map(|entry| match entry {
            MenuEntry::Separator => MENU_SEPARATOR_HEIGHT,
            MenuEntry::Copy(..) | MenuEntry::Rule(..) => MENU_ITEM_HEIGHT,
        })
        .sum();
    MENU_PADDING + items
}

/// Clamp the menu's top-left origin so the whole menu stays `margin` pixels
/// inside `viewport`; a viewport too small pins the menu to the margin.
#[must_use]
fn clamp_menu_origin(
    origin: Point<Pixels>,
    viewport: Size<Pixels>,
    menu: Size<Pixels>,
    margin: f32,
) -> Point<Pixels> {
    let margin = px(margin);
    let max_x = (viewport.width - menu.width - margin).max(margin);
    let max_y = (viewport.height - menu.height - margin).max(margin);
    point(
        origin.x.max(margin).min(max_x),
        origin.y.max(margin).min(max_y),
    )
}

/// Move the keyboard highlight one selectable entry forward or backward,
/// wrapping around and skipping separators.
#[must_use]
fn step_menu_cursor(entries: &[MenuEntry], current: Option<usize>, forward: bool) -> Option<usize> {
    let len = entries.len();
    if len == 0 {
        return None;
    }
    let is_selectable = |index: usize| {
        entries
            .get(index)
            .is_some_and(|entry| !matches!(entry, MenuEntry::Separator))
    };
    let mut index = current.unwrap_or_else(|| if forward { len - 1 } else { 0 });
    for _ in 0..len {
        index = if forward {
            index.checked_add(1).filter(|&next| next < len).unwrap_or(0)
        } else {
            index.checked_sub(1).unwrap_or(len - 1)
        };
        if is_selectable(index) {
            return Some(index);
        }
    }
    None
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
                cursor: None,
            });
            cx.notify();
        }
    }

    pub(super) fn close_menu(&mut self, cx: &mut Context<'_, Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    /// Arrow keys move the highlight, Enter/Space activates it and Escape
    /// dismisses the context menu while it is open; with no menu open Escape
    /// closes the details pane.
    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<'_, Self>) {
        let key = event.keystroke.key.as_str();
        if self.menu.is_none() {
            if key == "escape" {
                let shell = self.shell.clone();
                let _ = shell.update(cx, ShellState::close_inspector);
            }
            return;
        }
        match key {
            "escape" => self.close_menu(cx),
            "down" | "arrowdown" | "up" | "arrowup" => {
                let forward = matches!(key, "down" | "arrowdown");
                if let Some(menu) = self.menu.as_mut() {
                    menu.cursor = step_menu_cursor(&menu.entries, menu.cursor, forward);
                }
                cx.notify();
            }
            "enter" | "space" => self.activate_entry(cx),
            _ => {}
        }
    }

    /// Run the highlighted menu entry and close the menu.
    fn activate_entry(&mut self, cx: &mut Context<'_, Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        let Some(entry) = menu.cursor.and_then(|index| menu.entries.get(index)) else {
            self.menu = Some(menu);
            return;
        };
        match entry {
            MenuEntry::Copy(_, text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                cx.notify();
            }
            MenuEntry::Rule(_, verdict, duration) => {
                let shell = self.shell.clone();
                let (verdict, duration) = (*verdict, *duration);
                let _ = shell.update(cx, |state, cx| {
                    state.create_rule(menu.seq, verdict, duration, cx);
                });
                cx.notify();
            }
            MenuEntry::Separator => self.menu = Some(menu),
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
    columns: RowColumns,
}

impl ConnectionRow {
    /// One muted, width-capped, truncating cell (detail, timestamp or group
    /// detail). It may shrink below its cap before truncating.
    fn muted_cell(
        theme: &super::super::theme::Theme,
        text: SharedString,
        max_width: f32,
    ) -> gpui::AnyElement {
        div()
            .flex_initial()
            .max_w(px(max_width))
            .min_w_0()
            .truncate()
            .text_xs()
            .text_color(Hsla::from(theme.muted))
            .child(text)
            .into_any_element()
    }

    /// One muted cell of a fixed width, so event columns line up with the header.
    fn fixed_cell(
        theme: &super::super::theme::Theme,
        text: SharedString,
        width: f32,
    ) -> gpui::AnyElement {
        div()
            .flex_none()
            .w(px(width))
            .min_w_0()
            .truncate()
            .text_xs()
            .text_color(Hsla::from(theme.muted))
            .child(text)
            .into_any_element()
    }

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
            .w(px(COL_FOCUS))
            .h(px(24.0))
            .flex()
            .items_center()
            .justify_center()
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
        columns: RowColumns,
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
                    .flex_initial()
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
            );
        if columns.detail {
            el = el.child(Self::muted_cell(&theme, detail, 220.0));
        }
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
        columns: RowColumns,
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
        let focus_left = self.focus.clone();
        let focus_right = self.focus;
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
                window.focus(&focus_left, cx);
                if let Some(seq) = seq {
                    let _ = shell.update(cx, |state, cx| state.select_event(seq, cx));
                }
            })
            .on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    window.focus(&focus_right, cx);
                    if let Some(seq) = seq {
                        let _ = list.update(cx, |state, cx| {
                            state.open_menu(seq, event.position, cx);
                        });
                    }
                },
            )
            .child(
                div()
                    .flex_none()
                    .w(px(COL_APP))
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
            );
        if columns.detail {
            el = el.child(Self::fixed_cell(&theme, detail, COL_PORT));
        }
        if columns.meta {
            el = el.child(Self::fixed_cell(&theme, meta, COL_TIME));
        }
        if columns.badge {
            el = el.child(
                div()
                    .flex_none()
                    .w(px(COL_VERDICT))
                    .overflow_hidden()
                    .child(Self::badge_chip(
                        badge,
                        Hsla::from(badge_plate),
                        Hsla::from(badge_ink),
                    )),
            );
        }
        el = if let Some(focus_action) = self.row.focus {
            el.child(Self::focus_button(
                self.index,
                focus_action,
                &theme,
                self.shell,
            ))
        } else {
            el.child(div().flex_none().w(px(COL_FOCUS)))
        };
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
        let columns = this.columns;
        let _ = window;
        match this.row.kind {
            RowKind::Group => this.group_row(primary, secondary, detail, columns),
            RowKind::Event => this.event_row(primary, secondary, detail, meta, badge, columns),
        }
    }
}

impl Render for ConnectionsList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme;
        let model = self.model.clone();
        let shell = self.shell.clone();
        let list = cx.weak_entity();
        let focus = self.focus.clone();
        let inspector = self.model.read(cx).inspector_vm().is_some();
        let columns = row_columns(window.viewport_size().width.as_f32(), inspector);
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
                        columns,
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
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_key(event, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, _window, cx| {
                    this.close_menu(cx);
                }),
            )
            .flex()
            .flex_col()
            .child(self.header(columns, cx))
            .child(div().flex_1().min_h_0().child(rows));

        if let Some(menu) = &self.menu {
            let menu_children = self.menu_children(menu, cx);
            let menu_size = size(px(MENU_WIDTH), px(menu_height(&menu.entries)));
            let origin = clamp_menu_origin(
                menu.position,
                window.viewport_size(),
                menu_size,
                MENU_MARGIN,
            );
            root = root.child(deferred(
                anchored().position(origin).child(
                    div()
                        .id("conn-context-menu")
                        .occlude()
                        .flex()
                        .flex_col()
                        .w(px(MENU_WIDTH))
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
    /// The column header strip; each label sorts the list when clicked.
    fn header(&self, columns: RowColumns, cx: &Context<'_, Self>) -> gpui::AnyElement {
        let theme = self.theme;
        let sort = self.model.read(cx).sort();
        let mut strip = div()
            .id("conn-header")
            .flex()
            .items_center()
            .gap_2()
            .h(px(HEADER_HEIGHT))
            .w_full()
            .min_w_0()
            .px_3()
            .border_b_1()
            .border_color(Hsla::from(theme.border))
            .bg(Hsla::from(theme.panel))
            .child(self.header_cell(0, "App", SortColumn::App, Some(COL_APP), sort))
            .child(self.header_cell(1, "Destination", SortColumn::Destination, None, sort));
        if columns.detail {
            strip =
                strip.child(self.header_cell(2, "Port", SortColumn::Port, Some(COL_PORT), sort));
        }
        if columns.meta {
            strip =
                strip.child(self.header_cell(3, "Time", SortColumn::Time, Some(COL_TIME), sort));
        }
        if columns.badge {
            strip = strip.child(self.header_cell(
                4,
                "Verdict",
                SortColumn::Verdict,
                Some(COL_VERDICT),
                sort,
            ));
        }
        strip
            .child(div().flex_none().w(px(COL_FOCUS)))
            .into_any_element()
    }

    fn header_cell(
        &self,
        index: usize,
        label: &str,
        column: SortColumn,
        width: Option<f32>,
        sort: SortSpec,
    ) -> gpui::AnyElement {
        let theme = self.theme;
        let active = sort.column == column;
        let arrow = match (active, sort.direction) {
            (false, _) => "",
            (true, SortDirection::Ascending) => " ↑",
            (true, SortDirection::Descending) => " ↓",
        };
        let text = SharedString::from(format!("{label}{arrow}"));
        let shell = self.shell.clone();
        let cell = div()
            .id(("conn-sort", index))
            .cursor_pointer()
            .truncate()
            .text_xs()
            .text_color(Hsla::from(if active { theme.text } else { theme.muted }))
            .hover(|style| style.text_color(Hsla::from(theme.text)))
            .aria_label(SharedString::from(format!("Sort by {label}")))
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = shell.update(cx, |state, cx| state.click_sort(column, cx));
            })
            .child(text);
        match width {
            Some(width) => cell.flex_none().w(px(width)).into_any_element(),
            None => cell.flex_1().min_w_0().into_any_element(),
        }
    }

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
                        menu_item(
                            &theme,
                            index,
                            label,
                            menu.cursor == Some(index),
                            move |cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                let _ = list.update(cx, Self::close_menu);
                            },
                        )
                        .into_any_element(),
                    );
                }
                MenuEntry::Rule(label, verdict, duration) => {
                    let verdict = *verdict;
                    let duration = *duration;
                    let list = list.clone();
                    let shell = shell.clone();
                    out.push(
                        menu_item(
                            &theme,
                            index,
                            label,
                            menu.cursor == Some(index),
                            move |cx| {
                                let _ = list.update(cx, Self::close_menu);
                                let _ = shell.update(cx, |state, cx| {
                                    state.create_rule(seq, verdict, duration, cx);
                                });
                            },
                        )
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
    selected: bool,
    action: A,
) -> impl IntoElement + use<A> {
    let action = Rc::new(action);
    let mut item = div()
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
        .on_mouse_down(MouseButton::Left, move |_, _, cx| action(cx));
    if selected {
        item = item.bg(Hsla::from(theme.accent_tint));
    }
    item
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn keyboard_cursor_skips_separators_and_wraps() {
        let entries = vec![
            MenuEntry::Copy("Copy host", "example.com".into()),
            MenuEntry::Separator,
            MenuEntry::Rule("Allow", Verdict::Allow, RuleDuration::Always),
        ];
        assert_eq!(step_menu_cursor(&entries, None, true), Some(0));
        assert_eq!(step_menu_cursor(&entries, Some(0), true), Some(2));
        assert_eq!(step_menu_cursor(&entries, Some(2), true), Some(0));
        assert_eq!(step_menu_cursor(&entries, None, false), Some(2));
        assert_eq!(step_menu_cursor(&entries, Some(2), false), Some(0));
        assert_eq!(step_menu_cursor(&[], None, true), None);
        assert_eq!(step_menu_cursor(&[MenuEntry::Separator], None, true), None);
    }

    #[test]
    fn context_menu_stays_inside_the_viewport() {
        let viewport = size(px(731.0), px(600.0));
        let menu = size(px(MENU_WIDTH), px(200.0));
        let inside = clamp_menu_origin(point(px(100.0), px(100.0)), viewport, menu, MENU_MARGIN);
        assert_eq!((inside.x, inside.y), (px(100.0), px(100.0)));
        let clamped = clamp_menu_origin(point(px(720.0), px(590.0)), viewport, menu, MENU_MARGIN);
        assert_eq!(clamped.x, px(731.0 - MENU_WIDTH - MENU_MARGIN));
        assert_eq!(clamped.y, px(600.0 - 200.0 - MENU_MARGIN));
        let far = clamp_menu_origin(point(px(0.0), px(0.0)), viewport, menu, MENU_MARGIN);
        assert_eq!((far.x, far.y), (px(MENU_MARGIN), px(MENU_MARGIN)));
        let tiny = clamp_menu_origin(
            point(px(50.0), px(50.0)),
            size(px(80.0), px(80.0)),
            menu,
            MENU_MARGIN,
        );
        assert_eq!((tiny.x, tiny.y), (px(MENU_MARGIN), px(MENU_MARGIN)));
    }

    #[test]
    fn menu_height_counts_items_and_separators() {
        let entries = vec![
            MenuEntry::Copy("Copy host", "example.com".into()),
            MenuEntry::Separator,
            MenuEntry::Rule("Allow", Verdict::Allow, RuleDuration::Always),
        ];
        let expected = MENU_PADDING + MENU_SEPARATOR_HEIGHT + MENU_ITEM_HEIGHT + MENU_ITEM_HEIGHT;
        assert!((menu_height(&entries) - expected).abs() < 0.001);
        assert!((menu_height(&[]) - MENU_PADDING).abs() < 0.001);
    }
}
