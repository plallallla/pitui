//! Left rail: pane navigation plus the branch list.

use gpui::{AnyElement, Context, Div, FontWeight, Stateful, div, prelude::*, px};

use crate::state::{self, Pane, Session};
use crate::theme;
use crate::workspace::Workspace;

/// `session` is `None` while the window has no active tab.
pub(crate) fn render_sidebar(session: Option<&Session>, cx: &Context<Workspace>) -> Div {
    div()
        .flex_none()
        .w(px(theme::SIDEBAR_WIDTH))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::panel())
        .border_r_1()
        .border_color(theme::border())
        .pt_1()
        .px_1()
        .child(nav_row(
            session.map(|session| session.pane),
            Pane::History,
            "nav-history",
            "All Commits",
            None,
            cx,
        ))
        .child(nav_row(
            session.map(|session| session.pane),
            Pane::Changes,
            "nav-changes",
            "Local Changes",
            session.map(Session::working_tree_count),
            cx,
        ))
        .child(div().flex_none().h(px(8.0)))
        .child(div().px_2().child(theme::caption("BRANCHES")))
        .child(branch_list(session, cx))
}

fn nav_row(
    current: Option<Pane>,
    pane: Pane,
    id: &'static str,
    label: &'static str,
    count: Option<usize>,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let selected = current == Some(pane);
    let count = count.filter(|count| *count > 0);
    div()
        .id(id)
        .h(px(26.0))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .rounded(px(4.0))
        .cursor_pointer()
        .when(selected, |this| this.bg(theme::selection()))
        .when(!selected, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, _, _, cx| view.show_pane(pane, cx)))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if selected {
                    theme::text()
                } else {
                    theme::text_muted()
                })
                .child(label),
        )
        .children(
            count.map(|count| theme::badge(count.to_string(), theme::text_muted(), theme::chip())),
        )
}

fn branch_list(session: Option<&Session>, cx: &Context<Workspace>) -> Stateful<Div> {
    let mut items: Vec<AnyElement> = Vec::new();
    match session.and_then(Session::snapshot) {
        Some(snapshot) => {
            let local = state::branches_of_kind(snapshot, pitui_core::BranchKind::Local);
            let remote = state::branches_of_kind(snapshot, pitui_core::BranchKind::Remote);
            if local.is_empty() && remote.is_empty() {
                items.push(hint_row("No branches yet").into_any_element());
            }
            if !local.is_empty() {
                items.push(group_caption("LOCAL").into_any_element());
                for branch in &local {
                    items.push(branch_row(branch, cx).into_any_element());
                }
            }
            if !remote.is_empty() {
                items.push(group_caption("REMOTE").into_any_element());
                for branch in &remote {
                    items.push(branch_row(branch, cx).into_any_element());
                }
            }
        }
        None => items.push(hint_row("No repository").into_any_element()),
    }
    div()
        .id("branches")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .pb_2()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .children(items)
}

fn group_caption(label: &'static str) -> Div {
    div()
        .flex_none()
        .pt_2()
        .pb_1()
        .pl_2()
        .child(theme::caption(label))
}

fn hint_row(message: &'static str) -> Div {
    div()
        .flex_none()
        .pl_2()
        .pr_1()
        .py_1()
        .child(theme::hint(message))
}

fn branch_row(branch: &pitui_core::Branch, cx: &Context<Workspace>) -> Stateful<Div> {
    let name = branch.name.0.clone();
    let label = name.clone();
    let short_head = branch.short_head.clone();
    let tip = branch.head.clone();
    let is_current = branch.is_current;
    div()
        .id(branch.full_ref.clone())
        .h(px(22.0))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .pl_2()
        .pr_1()
        .rounded(px(4.0))
        .cursor_pointer()
        .when(is_current, |this| this.bg(theme::selection()))
        .when(!is_current, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, _, _, cx| view.locate_commit(&tip, &name, cx)))
        .child(
            div()
                .flex_none()
                .size(px(5.0))
                .rounded(px(2.5))
                .bg(if is_current {
                    theme::accent()
                } else {
                    theme::text_faint()
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .when(is_current, |this| {
                    this.font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                })
                .when(!is_current, |this| this.text_color(theme::text_muted()))
                .child(label),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(10.0))
                .text_color(theme::text_faint())
                .child(short_head),
        )
}
