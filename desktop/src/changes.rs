//! Local Changes pane: the working tree entries in the file column, grouped
//! by porcelain state, beside the patch of the selected one.

use gpui::{Context, Div, Window, div, prelude::*, px};

use crate::state::Session;
use crate::theme;
use crate::viewer;
use crate::workspace::Workspace;

pub(crate) fn render_changes(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let total = session.working_tree_count();
    let body = if session.files().is_empty() {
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
    } else {
        viewer::render_viewer(view, session, window, cx)
    };
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::surface())
        .child(header(total))
        .child(body)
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
        .child(theme::caption("LOCAL CHANGES").flex_none())
        .child(div().flex_1().min_w(px(0.0)))
        .child(theme::hint(format!(
            "{total} entr{}",
            if total == 1 { "y" } else { "ies" }
        )))
}
