//! Local Changes pane: working tree entries grouped by porcelain state.

use gpui::{AnyElement, Context, Div, div, prelude::*, px};

use crate::state::{self, ChangeGroup};
use crate::theme;
use crate::workspace::Workspace;

pub(crate) fn render_changes(view: &Workspace, _cx: &mut Context<Workspace>) -> Div {
    let groups = view
        .session
        .snapshot()
        .map(|snapshot| state::group_changes(&snapshot.changes))
        .unwrap_or_default();
    let total = view.session.working_tree_count();
    let mut items: Vec<AnyElement> = Vec::new();
    if groups.is_empty() {
        items.push(
            div()
                .flex()
                .flex_1()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme::text())
                        .child("Working tree clean"),
                )
                .child(theme::hint(
                    "Nothing staged, modified, untracked or conflicted.",
                ))
                .into_any_element(),
        );
    } else {
        for (group, entries) in &groups {
            items.push(section_header(*group, entries.len()).into_any_element());
            for entry in entries {
                items.push(entry_row(*group, entry).into_any_element());
            }
        }
    }
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::surface())
        .child(header(total))
        .child(
            div()
                .id("changes")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .py_1()
                .flex()
                .flex_col()
                .children(items),
        )
}

fn header(total: usize) -> Div {
    div()
        .flex_none()
        .h(px(22.0))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        .gap_1()
        .bg(theme::topbar())
        .border_b_1()
        .border_color(theme::border())
        .child(theme::caption("STATUS").flex_none().w(px(46.0)))
        .child(theme::caption("PATH").flex_1().min_w(px(0.0)))
        .child(theme::hint(format!(
            "{total} entr{}",
            if total == 1 { "y" } else { "ies" }
        )))
}

fn section_header(group: ChangeGroup, count: usize) -> Div {
    div()
        .flex_none()
        .h(px(22.0))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_2()
        .mt_1()
        .bg(theme::panel())
        .border_t_1()
        .border_b_1()
        .border_color(theme::border())
        .child(theme::caption(group.label().to_uppercase()).text_color(group_color(group)))
        .child(theme::caption(count.to_string()))
}

fn entry_row(group: ChangeGroup, entry: &state::ChangeEntry) -> Div {
    div()
        .flex_none()
        .h(px(22.0))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        .hover(|style| style.bg(theme::hover()))
        .child(theme::badge(
            entry.status.clone(),
            group_color(group),
            theme::chip(),
        ))
        .child(div().flex_none().w(px(8.0)))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .text_color(theme::text())
                .child(entry.path.clone()),
        )
        .children(entry.old_path.clone().map(|old_path| {
            div()
                .flex_none()
                .max_w(px(320.0))
                .truncate()
                .text_size(px(11.0))
                .text_color(theme::text_faint())
                .child(format!("from {old_path}"))
        }))
}

fn group_color(group: ChangeGroup) -> gpui::Hsla {
    match group {
        ChangeGroup::Conflicted => theme::danger(),
        ChangeGroup::Staged => theme::success(),
        ChangeGroup::Unstaged => theme::warning(),
        ChangeGroup::Untracked => theme::text_muted(),
    }
}
