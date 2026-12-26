//! The question a destructive operation asks, drawn over everything: what
//! would happen and to which paths, where a copy is saved, what a restore
//! writes, and the two answers. Nothing here decides anything — the model in
//! [`crate::confirm`] says what to show, and the two buttons report to the
//! workspace. Esc answers no; ⌘⏎ answers yes.

use gpui::{Context, Div, MouseDownEvent, Stateful, div, prelude::*, px, rgb};

use pitui_core::GitPath;
use pitui_git::desktop::discard::RestoreTarget;

use crate::confirm::{Confirmation, Line};
use crate::keys;
use crate::theme;
use crate::workspace::Workspace;

/// Width of the panel.
const PANEL_WIDTH: f32 = 440.0;
/// Height the list of paths is cut at, scrolled beyond.
const LIST_HEIGHT: f32 = 240.0;

/// The dialog over the window while a destructive operation waits for its
/// answer; empty when nothing waits.
pub(crate) fn render_confirm(view: &Workspace, cx: &Context<Workspace>) -> Option<Div> {
    let confirm = view.session(cx)?.confirm().cloned()?;
    Some(render(&confirm, cx))
}

/// The backdrop and the panel. A press outside the panel answers no, and the
/// backdrop keeps everything beneath it from taking the pointer.
fn render(confirm: &Confirmation, cx: &Context<Workspace>) -> Div {
    div()
        .key_context("ConfirmDialog")
        .absolute()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(0x1d1d1f).alpha(0.35))
        .occlude()
        .child(panel(confirm, cx))
}

/// What the operation would do, and the answers.
fn panel(confirm: &Confirmation, cx: &Context<Workspace>) -> Div {
    let lines: Vec<_> = confirm
        .lines()
        .into_iter()
        .enumerate()
        .map(|(index, line)| line_row(("confirm-line", index), &line))
        .collect();
    div()
        .flex_none()
        .w(px(PANEL_WIDTH))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(8.0))
        .shadow_lg()
        .on_mouse_down_out(cx.listener(|view, _: &MouseDownEvent, _, cx| view.confirm_cancel(cx)))
        .child(
            div()
                .flex_none()
                .px(px(16.0))
                .pt(px(14.0))
                .pb(px(10.0))
                .text_size(px(13.0))
                .line_height(px(18.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(confirm.title()),
        )
        .child(divider())
        .child(
            div()
                .id("confirm-lines")
                .flex_none()
                .max_h(px(LIST_HEIGHT))
                .overflow_y_scroll()
                .px(px(16.0))
                .py(px(8.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(lines),
        )
        .children(
            confirm
                .restore_target()
                .map(|target| target_row(target, cx)),
        )
        .child(divider())
        .child(answers(confirm, cx))
}

/// One line of the list: a path in the monospace font with what happens to it
/// muted on its right, or a note in the muted color.
fn line_row(id: (&'static str, usize), line: &Line) -> Stateful<Div> {
    match line {
        Line::Note(note) => div()
            .id(id)
            .text_size(px(11.5))
            .line_height(px(16.0))
            .text_color(theme::text_muted())
            .child(note.clone()),
        Line::Tracked(path) | Line::Untracked(path) | Line::Path(path) => path_row(
            id,
            path,
            match line {
                Line::Tracked(_) => "changes go back to the index",
                Line::Untracked(_) => "leaves the working tree",
                _ => "takes the content of the commit",
            },
            match line {
                Line::Untracked(_) => theme::warning(),
                _ => theme::text_muted(),
            },
        ),
    }
}

/// A path and its fate, on one row.
fn path_row(
    id: (&'static str, usize),
    path: &GitPath,
    fate: &'static str,
    tone: gpui::Hsla,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_baseline()
        .gap(px(8.0))
        .child(
            div()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .font_family(MONO.to_string())
                .text_color(theme::text())
                .child(path.as_str().to_string()),
        )
        .child(div().flex_1())
        .child(
            div()
                .flex_none()
                .text_size(px(11.0))
                .line_height(px(16.0))
                .text_color(tone)
                .child(fate),
        )
}

/// The font of a path.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};

/// What a restore writes, chosen before the answer.
fn target_row(target: RestoreTarget, cx: &Context<Workspace>) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(theme::hint("Restore into"))
        .child(target_button(
            "restore-worktree",
            "Working tree",
            RestoreTarget::Worktree,
            target,
            cx,
        ))
        .child(target_button(
            "restore-index",
            "Index",
            RestoreTarget::Index,
            target,
            cx,
        ))
        .child(target_button(
            "restore-both",
            "Both",
            RestoreTarget::Both,
            target,
            cx,
        ))
}

/// One segment of the target choice: filled with the accent while chosen.
fn target_button(
    id: &'static str,
    label: &'static str,
    target: RestoreTarget,
    current: RestoreTarget,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(20.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .rounded(px(4.0))
        .text_size(px(11.0))
        .cursor_pointer()
        .map(|button| {
            if target == current {
                button.bg(theme::accent()).text_color(rgb(0xffffff))
            } else {
                button
                    .bg(theme::chip())
                    .text_color(theme::text())
                    .hover(|style| style.bg(theme::hover()))
            }
        })
        .on_click(cx.listener(move |view, _, _, cx| view.set_restore_target(target, cx)))
        .child(label)
}

/// The two answers, right-aligned: no first, so a tab order that starts at the
/// left starts on it; the word that goes ahead is coloured as the danger it is
/// for a discard, and as the main action for a restore.
fn answers(confirm: &Confirmation, cx: &Context<Workspace>) -> Div {
    let danger = confirm.is_discard();
    let hint = keys::shortcut("ConfirmGo")
        .map(|keys| format!("esc cancels · {keys} goes ahead"))
        .unwrap_or_else(|| "esc cancels".to_string());
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(theme::hint(hint))
        .child(div().flex_1())
        .child(theme::button(
            "confirm-cancel",
            "Cancel",
            false,
            cx.listener(|view, _, _, cx| view.confirm_cancel(cx)),
        ))
        .child(
            div()
                .id("confirm-go")
                .h(px(26.0))
                .px(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .rounded(px(5.0))
                .text_size(px(11.5))
                .line_height(px(15.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .cursor_pointer()
                .map(|button| {
                    if danger {
                        button
                            .bg(theme::danger())
                            .text_color(rgb(0xffffff))
                            .hover(|style| style.bg(rgb(0x8f2d21)))
                    } else {
                        button
                            .bg(theme::accent())
                            .text_color(rgb(0xffffff))
                            .hover(|style| style.bg(rgb(0x2a5fc2)))
                    }
                })
                .on_click(cx.listener(|view, _, window, cx| view.confirm_go(window, cx)))
                .child(confirm.confirm_label().to_string()),
        )
}

fn divider() -> Div {
    div().flex_none().w_full().h(px(1.0)).bg(theme::border())
}
