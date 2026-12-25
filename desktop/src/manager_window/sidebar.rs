//! The left column of the manager: the search field, the list — Recent, then
//! the groups with what is in them, then what is in no group — and the buttons
//! under it. The rows come flattened from [`Manager::rows`]; this module only
//! decides where the captions go, how far each row indents and what a click
//! means.

use gpui::{ClickEvent, Context, Div, ElementId, Stateful, Window, div, prelude::*, px};

use crate::manager::{Manager, Row};
use crate::state::display_path;
use crate::text_input;
use crate::theme;

use super::ManagerWindow;

/// Width of the column.
const WIDTH: f32 = 280.0;
/// One level of nesting: a header under a header, an entry under its group.
const INDENT: f32 = 14.0;
const ROW_HEIGHT: f32 = 24.0;
const CAPTION_HEIGHT: f32 = 22.0;

/// Whether the list shows only the matching entries, without Recent or the
/// group headers; the model treats a blank filter as no filter.
pub(super) fn filtered(manager: &Manager) -> bool {
    !manager.filter().trim().is_empty()
}

/// The caption a row sits under while the list is whole.
fn section(row: &Row) -> &'static str {
    match row {
        Row::Recent { .. } => "RECENT",
        Row::Group { .. } | Row::Entry { .. } => "REPOSITORIES",
    }
}

/// The caption to draw before row `index`, if any: a section's first row.
pub(super) fn caption_before(rows: &[Row], index: usize, filtered: bool) -> Option<&'static str> {
    if filtered {
        return None;
    }
    let current = section(&rows[index]);
    (index == 0 || section(&rows[index - 1]) != current).then_some(current)
}

/// Where row `index` sits among the children of the scrollable list, which
/// the captions share with the rows: what the scroll handle counts.
pub(super) fn child_index(rows: &[Row], index: usize, filtered: bool) -> usize {
    (0..=index)
        .filter(|at| caption_before(rows, *at, filtered).is_some())
        .count()
        + index
}

/// How deep a row sits: a header under the groups above it, an entry under
/// its group path, a Recent row at the top.
fn depth(manager: &Manager, row: &Row) -> usize {
    match row {
        Row::Recent { .. } => 0,
        Row::Group { path, .. } => path.len().saturating_sub(1),
        Row::Entry { path, .. } => manager
            .book()
            .get(path)
            .map_or(0, |entry| entry.group().len()),
    }
}

/// The name a Recent row goes by: the alias, or the folder's name.
fn recent_name(manager: &Manager, path: &std::path::Path) -> String {
    manager
        .book()
        .get(path)
        .and_then(crate::config::Entry::alias)
        .map(str::to_owned)
        .unwrap_or_else(|| crate::state::repository_name(path))
}

/// The column: the field, the list, the buttons.
pub(super) fn render(
    view: &ManagerWindow,
    manager: &Manager,
    window: &Window,
    cx: &Context<ManagerWindow>,
) -> Div {
    let search = field(
        "manager-search",
        &view.search,
        "Search",
        &view.search_focus,
        window,
        cx,
        |view, keystroke, window, cx| view.search_key(keystroke, window, cx),
    );
    div()
        .flex_none()
        .w(px(WIDTH))
        .flex()
        .flex_col()
        .border_r_1()
        .border_color(theme::border())
        .child(div().flex_none().p_2().child(search))
        .child(list(view, manager, cx))
        .child(footer(cx))
}

/// A text field under an id of its own, so several fields in one window keep
/// their state apart.
pub(super) fn field(
    id: &'static str,
    input: &crate::text_input::TextInput,
    placeholder: &str,
    focus: &gpui::FocusHandle,
    window: &Window,
    cx: &Context<ManagerWindow>,
    on_key: impl Fn(&mut ManagerWindow, &gpui::Keystroke, &mut Window, &mut Context<ManagerWindow>)
    + 'static,
) -> Stateful<Div> {
    div().id(id).w_full().child(text_input::render_input(
        input,
        placeholder,
        focus,
        window,
        cx,
        on_key,
    ))
}

/// The rows, each under its caption when a section starts.
fn list(view: &ManagerWindow, manager: &Manager, cx: &Context<ManagerWindow>) -> Stateful<Div> {
    let rows = manager.rows();
    let filtered = filtered(manager);
    let mut list = div()
        .id("manager-list")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .track_scroll(&view.list_scroll)
        .track_focus(&view.list_focus)
        .flex()
        .flex_col();
    if rows.is_empty() {
        let hint = if manager.book().is_empty() {
            "No repositories yet. Add… or Scan… above, or drop a folder here."
        } else {
            "No repository matches."
        };
        return list.child(div().flex_none().p_2().child(theme::hint(hint)));
    }
    for index in 0..rows.len() {
        if let Some(caption) = caption_before(rows, index, filtered) {
            list = list.child(caption_row(caption, manager, cx));
        }
        list = list.child(row(manager, index, cx));
    }
    list
}

/// A section's caption; the one over the groups says how many repositories
/// the book holds and whether it can be saved, and carries the way to open or
/// close them all.
fn caption_row(caption: &'static str, manager: &Manager, cx: &Context<ManagerWindow>) -> Div {
    div()
        .flex_none()
        .h(px(CAPTION_HEIGHT))
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(theme::caption(caption))
        .when(caption == "REPOSITORIES", |this| {
            this.child(theme::badge(
                manager.entries_count().to_string(),
                theme::text_muted(),
                theme::chip(),
            ))
            .when(!manager.writable(), |this| {
                this.child(theme::badge("read-only", theme::warning(), theme::chip()))
            })
        })
        .child(div().flex_1().min_w(px(0.0)))
        .when(caption == "REPOSITORIES", |this| {
            this.child(super::dialogs::tiny_button(
                "manager-collapse-all",
                "Collapse all",
                cx.listener(|view, _, _, cx| {
                    view.manager.update(cx, |manager, _| manager.collapse_all());
                    cx.notify();
                }),
            ))
            .child(super::dialogs::tiny_button(
                "manager-expand-all",
                "Expand all",
                cx.listener(|view, _, _, cx| {
                    view.manager.update(cx, |manager, _| manager.expand_all());
                    cx.notify();
                }),
            ))
        })
}

/// One row: Recent, a group header or an entry.
fn row(manager: &Manager, index: usize, cx: &Context<ManagerWindow>) -> Stateful<Div> {
    let row = &manager.rows()[index];
    let selected = manager.selected() == Some(index);
    let mut this = div()
        .id(("manager-row", index))
        .group("manager-row")
        .flex_none()
        .h(px(ROW_HEIGHT))
        .pl(px(INDENT * depth(manager, row) as f32))
        .pr_1()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .when(selected, |this| this.bg(theme::selection()))
        .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
            view.row_clicked(index, event.click_count(), window, cx)
        }));
    match row {
        Row::Recent { path } => {
            this = this.child(name(&recent_name(manager, path), false));
            if let Some(parent) = path.parent() {
                this = this.child(sub(&display_path(parent)));
            }
        }
        Row::Group {
            path,
            name: label,
            expanded,
            count,
        } => {
            let path = path.clone();
            this = this
                .child(disclosure(*expanded))
                .child(name(label, false))
                .child(theme::badge(
                    count.to_string(),
                    theme::text_muted(),
                    theme::chip(),
                ))
                .child(div().flex_1().min_w(px(0.0)))
                .child(reveal(
                    selected,
                    super::dialogs::tiny_button(
                        ElementId::from(format!("manager-group-rename-{index}")),
                        "Rename",
                        cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            view.rename_group_row(path.clone(), index, window, cx)
                        }),
                    ),
                ))
                .child(reveal(
                    selected,
                    super::dialogs::tiny_button(
                        ElementId::from(format!("manager-group-delete-{index}")),
                        "Delete",
                        cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.delete_group_row(index, cx)
                        }),
                    ),
                ));
        }
        Row::Entry {
            name: label,
            sub: detail,
            missing,
            ..
        } => {
            this = this.child(name(label, *missing));
            if *missing {
                this = this.child(theme::caption("not found"));
            }
            this = this.child(sub(detail));
        }
    }
    this
}

/// The open/closed mark of a group header.
fn disclosure(expanded: bool) -> Div {
    div()
        .flex_none()
        .w(px(12.0))
        .text_size(px(10.0))
        .text_color(theme::text_faint())
        .child(if expanded { "\u{25be}" } else { "\u{25b8}" })
}

/// A row's name; `missing` draws it in the danger color.
fn name(text: &str, missing: bool) -> Div {
    div()
        .flex_none()
        .max_w(px(150.0))
        .truncate()
        .text_size(px(12.0))
        .line_height(px(16.0))
        .map(|this| {
            if missing {
                this.text_color(theme::danger())
            } else {
                this.text_color(theme::text())
            }
        })
        .child(text.to_owned())
}

/// The faint path beside a name.
fn sub(text: &str) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .truncate()
        .text_size(px(10.5))
        .line_height(px(14.0))
        .text_color(theme::text_faint())
        .child(text.to_owned())
}

/// A button that shows when its row is hovered, or always on the selected
/// row, so the keyboard still finds it.
fn reveal(selected: bool, button: Stateful<Div>) -> Stateful<Div> {
    if selected {
        button
    } else {
        button
            .invisible()
            .group_hover("manager-row", |style| style.visible())
    }
}

/// The buttons under the list.
fn footer(cx: &Context<ManagerWindow>) -> Div {
    div()
        .flex_none()
        .h(px(36.0))
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .border_t_1()
        .border_color(theme::border())
        .child(theme::button(
            "manager-add",
            "Add…",
            false,
            cx.listener(|view, _, _, cx| view.add(cx)),
        ))
        .child(theme::button(
            "manager-init",
            "Init…",
            false,
            cx.listener(|view, _, window, cx| view.start_init(window, cx)),
        ))
        .child(theme::button(
            "manager-clone",
            "Clone…",
            false,
            cx.listener(|view, _, window, cx| view.start_clone(None, window, cx)),
        ))
        .child(theme::button(
            "manager-scan",
            "Scan…",
            false,
            cx.listener(|view, _, _, cx| view.open_scan(cx)),
        ))
        .child(theme::button(
            "manager-new-group",
            "New Group",
            false,
            cx.listener(|view, _, window, cx| view.ask_new_group(window, cx)),
        ))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{caption_before, child_index, filtered};
    use crate::config::{Book, LoadOutcome, LoadStatus};
    use crate::manager::{Manager, Row};

    fn manager() -> Manager {
        let mut book = Book::default();
        book.open("/src/kit", 3);
        book.open("/src/api", 2);
        book.open("/src/old", 1);
        book.create_group(&["Team".to_owned()]);
        book.move_to_group(Path::new("/src/kit"), Some(vec!["Team".to_owned()]));
        book.move_to_group(Path::new("/src/api"), Some(vec!["Team".to_owned()]));
        Manager::new(LoadOutcome {
            book,
            status: LoadStatus::Loaded,
            path: None,
        })
    }

    #[test]
    fn recent_and_the_rest_get_a_caption_each() {
        let manager = manager();
        let rows = manager.rows();
        let kinds: Vec<&str> = rows
            .iter()
            .map(|row| match row {
                Row::Recent { .. } => "recent",
                Row::Group { .. } => "group",
                Row::Entry { .. } => "entry",
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "recent", "recent", "recent", "group", "entry", "entry", "entry"
            ]
        );
        assert_eq!(caption_before(rows, 0, false), Some("RECENT"));
        assert_eq!(caption_before(rows, 1, false), None);
        assert_eq!(caption_before(rows, 3, false), Some("REPOSITORIES"));
        assert_eq!(caption_before(rows, 4, false), None);
    }

    #[test]
    fn a_filter_leaves_no_captions() {
        let mut manager = manager();
        manager.set_filter("api");
        let rows = manager.rows();
        assert!(filtered(&manager));
        assert!(matches!(rows[0], Row::Entry { .. }));
        assert_eq!(caption_before(rows, 0, true), None);
    }

    #[test]
    fn the_scrolled_child_counts_the_captions() {
        let manager = manager();
        let rows = manager.rows();
        assert_eq!(child_index(rows, 0, false), 1);
        assert_eq!(child_index(rows, 3, false), 5);
        assert_eq!(child_index(rows, 6, false), 8);
        assert_eq!(child_index(rows, 2, true), 2);
    }
}
