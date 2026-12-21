//! Test instrumentation: records which row indices were built and the exact
//! strings they painted, so a headless test can assert both the windowed row
//! count and that painted text equals the view model's strings.

use std::cell::{Cell, RefCell};

use gpui::SharedString;

thread_local! {
    static ROWS_BUILT: Cell<usize> = const { Cell::new(0) };
    static PAINTED: RefCell<Vec<(usize, Vec<String>)>> = const { RefCell::new(Vec::new()) };
}

/// Clear the counters before a measured frame.
pub(super) fn reset() {
    ROWS_BUILT.with(|count| count.set(0));
    PAINTED.with(|rows| {
        if let Ok(mut rows) = rows.try_borrow_mut() {
            rows.clear();
        }
    });
}

/// Record one row built by the list closure and the text it paints.
pub(super) fn record(index: usize, texts: &[SharedString]) {
    ROWS_BUILT.with(|count| count.set(count.get().saturating_add(1)));
    let strings: Vec<String> = texts
        .iter()
        .filter(|text| !text.is_empty())
        .map(ToString::to_string)
        .collect();
    PAINTED.with(|rows| {
        if let Ok(mut rows) = rows.try_borrow_mut() {
            rows.push((index, strings));
        }
    });
}

/// Number of row components built since reset.
pub(super) fn rows_built() -> usize {
    ROWS_BUILT.with(Cell::get)
}

/// Every row built with the non-empty strings it painted, in build order.
pub(super) fn painted() -> Vec<(usize, Vec<String>)> {
    PAINTED.with(|rows| {
        rows.try_borrow()
            .map_or_else(|_| Vec::new(), |rows| rows.clone())
    })
}
