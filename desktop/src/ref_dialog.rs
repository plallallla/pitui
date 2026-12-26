//! The dialogs about refs, drawn over everything: switching with local
//! changes, naming a new branch or tag, renaming, deleting, choosing an
//! upstream, what a tag says about itself, the stashes — saving, renaming and
//! deleting — and merging and rebasing, whose bodies are in
//! [`crate::merge_dialog`], and the interactive rebase, whose body is in
//! [`crate::todo_dialog`]. Nothing here decides anything
//! — the model in [`crate::ref_actions`] holds the answers so far and the
//! job they describe, and the buttons report to the workspace. Esc cancels;
//! Enter submits what the focused field's dialog has.

use gpui::{Context, Div, MouseDownEvent, Stateful, Window, div, prelude::*, px, rgb};
use pitui_core::GitPath;

use pitui_git::desktop::ref_ops::{Changes, TagDetails, Which};

use crate::ref_actions::{RefDialog, RefField, STASH_OPTIONS_CLASH, StashOption};
use crate::text_input;
use crate::theme;
use crate::workspace::Workspace;

/// Width of the panel.
const PANEL_WIDTH: f32 = 440.0;
/// Height a list is cut at, scrolled beyond.
const LIST_HEIGHT: f32 = 200.0;

/// The dialog over the window while a ref question waits for its answer;
/// empty when none waits.
pub(crate) fn render_ref_dialog(
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Option<Div> {
    let session = view.session(cx)?;
    let dialog = session.ref_dialog().cloned()?;
    Some(render(&dialog, session.ref_busy(), view, window, cx))
}

/// The backdrop and the panel. A press outside the panel cancels, and the
/// backdrop keeps everything beneath it from taking the pointer.
fn render(
    dialog: &RefDialog,
    busy: bool,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    div()
        .key_context("RefDialog")
        .absolute()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(0x1d1d1f).alpha(0.35))
        .occlude()
        .child(panel(dialog, busy, view, window, cx))
}

/// The title, the body and the answers.
fn panel(
    dialog: &RefDialog,
    busy: bool,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let (title, body, confirm, danger, has_job) = match dialog {
        RefDialog::Switch {
            label,
            changes,
            choice,
            ..
        } => (
            format!("Checkout {label}?"),
            switch_body(*changes, *choice, cx).into_any_element(),
            "Checkout".to_string(),
            false,
            true,
        ),
        RefDialog::NewBranch {
            start_label,
            name,
            can_track,
            track,
            ..
        } => (
            "New branch".to_string(),
            branch_body(start_label, name, *can_track, *track, view, window, cx).into_any_element(),
            "Create".to_string(),
            false,
            true,
        ),
        RefDialog::RenameBranch { old, name, .. } => (
            "Rename branch".to_string(),
            rename_body(old, name, view, window, cx).into_any_element(),
            "Rename".to_string(),
            false,
            true,
        ),
        RefDialog::DeleteBranches { names, which, .. } => (
            delete_title(names, "branch"),
            delete_body(names, Some(*which)).into_any_element(),
            "Delete".to_string(),
            true,
            true,
        ),
        RefDialog::DeleteTags { names, .. } => (
            delete_title(names, "tag"),
            delete_body(names, None).into_any_element(),
            "Delete".to_string(),
            true,
            true,
        ),
        RefDialog::NewTag {
            target_label,
            name,
            message,
            ..
        } => (
            format!("New tag at {target_label}"),
            tag_body(target_label, name, message, view, window, cx).into_any_element(),
            "Create".to_string(),
            false,
            true,
        ),
        RefDialog::SetUpstream { branch, name, .. } => (
            format!("Set upstream of {branch}"),
            upstream_body(name, view, window, cx).into_any_element(),
            "Set upstream".to_string(),
            false,
            true,
        ),
        RefDialog::TagDetails { name, details, .. } => (
            format!("Tag {name}"),
            details_body(details).into_any_element(),
            "Close".to_string(),
            false,
            false,
        ),
        RefDialog::StashSave { .. } => (
            "Stash changes".to_string(),
            stash_save_body(dialog, view, window, cx).into_any_element(),
            "Stash".to_string(),
            false,
            true,
        ),
        RefDialog::StashRename { label, message, .. } => (
            "Rename stash".to_string(),
            stash_rename_body(label, message, view, window, cx).into_any_element(),
            "Rename".to_string(),
            false,
            true,
        ),
        RefDialog::DeleteStashes { labels, .. } => (
            delete_stashes_title(labels),
            delete_stashes_body(labels).into_any_element(),
            "Delete".to_string(),
            true,
            true,
        ),
        RefDialog::Merge(draft) => (
            draft.title(),
            crate::merge_dialog::merge_body(draft, view, window, cx).into_any_element(),
            "Merge".to_string(),
            false,
            true,
        ),
        RefDialog::Rebase(draft) => (
            draft.title(),
            crate::merge_dialog::rebase_body(draft, view, window, cx).into_any_element(),
            "Rebase".to_string(),
            false,
            true,
        ),
        RefDialog::RebaseTodo(draft) => (
            draft.title(),
            crate::todo_dialog::todo_body(draft, view, window, cx).into_any_element(),
            "Rebase".to_string(),
            false,
            true,
        ),
        RefDialog::Pick(draft) => (
            draft.title(),
            crate::pick_dialog::pick_body(draft, cx).into_any_element(),
            draft.kind.verb().to_string(),
            false,
            true,
        ),
        RefDialog::Reset(draft) => (
            draft.title(),
            crate::pick_dialog::reset_body(draft, view, window, cx).into_any_element(),
            "Reset".to_string(),
            draft.hard(),
            true,
        ),
    };
    // The interactive rebase also waits for what its model blocks on: the
    // commits still being read, a reword without a subject, a todo Git would
    // refuse or a backup name that is not a ref's.
    let ready = !busy
        && (!has_job || matches!(dialog.job(), Some(Ok(_))))
        && !matches!(dialog, RefDialog::RebaseTodo(draft) if draft.blocked().is_some());
    div()
        .id("ref-dialog")
        .flex_none()
        .w(px(PANEL_WIDTH))
        .max_h(px(560.0))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(8.0))
        .shadow_lg()
        .on_mouse_down_out(
            cx.listener(|view: &mut Workspace, _: &MouseDownEvent, window, cx| {
                view.cancel_ref_dialog(window, cx)
            }),
        )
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
                .child(if busy {
                    format!("{title} \u{2026}")
                } else {
                    title
                }),
        )
        .child(divider())
        .child(body)
        .child(divider())
        .children(dialog.error().map(error_line))
        .child(answers(dialog, &confirm, danger, ready, busy, cx))
}

fn divider() -> Div {
    div().flex_none().w_full().h(px(1.0)).bg(theme::border())
}

fn error_line(error: &str) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(theme::danger())
        .child(error.to_string())
}

pub(crate) fn note(text: impl Into<String>) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(2.0))
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(theme::text_muted())
        .child(text.into())
}

/// The question about local changes: how many tracked paths have them, the
/// two ways to take them along, and what each does.
fn switch_body(changes: usize, choice: Changes, cx: &Context<Workspace>) -> Div {
    let count = if changes == 1 {
        "1 tracked path has changes.".to_string()
    } else {
        format!("{changes} tracked paths have changes.")
    };
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(note(count))
        .child(option_row(
            "ref-switch-carry",
            choice == Changes::Carry,
            "Carry my changes to the new branch",
            "Git refuses the switch if a change would be overwritten.",
            cx.listener(|view: &mut Workspace, _, window, cx| {
                view.choose_switch_changes(Changes::Carry, window, cx)
            }),
        ))
        .child(option_row(
            "ref-switch-stash",
            choice == Changes::Stash,
            "Stash my changes and re-apply them after the switch",
            "A stash entry is kept if it cannot be put back.",
            cx.listener(|view: &mut Workspace, _, window, cx| {
                view.choose_switch_changes(Changes::Stash, window, cx)
            }),
        ))
}

/// One of two ways; the chosen one is marked with a dot.
fn option_row(
    id: &'static str,
    chosen: bool,
    label: &'static str,
    detail: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    choice_row(id, chosen, "\u{25cf}", "\u{25cb}", label, detail, on_click)
}

/// A switch that stands on its own; a tick when on, an empty box when off.
pub(crate) fn check_row(
    id: &'static str,
    chosen: bool,
    label: &'static str,
    detail: &str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    choice_row(id, chosen, "\u{2611}", "\u{2610}", label, detail, on_click)
}

/// One of several ways, named in one line; the chosen one is marked with a
/// dot, and what it does is said beside the list.
pub(crate) fn radio_row(
    id: &'static str,
    chosen: bool,
    label: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py(px(3.0))
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_click(on_click)
        .child(
            div()
                .flex_none()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(if chosen {
                    theme::accent()
                } else {
                    theme::text_faint()
                })
                .child(if chosen { "\u{25cf}" } else { "\u{25cb}" }),
        )
        .child(
            div()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(theme::text())
                .child(label),
        )
}

/// The folders of the existing branches one step below what the name field
/// holds, as chips that complete the name; nothing when there are none.
pub(crate) fn folders_row(folders: &[String], cx: &Context<Workspace>) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap_1()
        .children(folders.iter().enumerate().map(|(index, folder)| {
            let label = folder.clone();
            div()
                .id(("ref-folder", index))
                .px_1()
                .py(px(2.0))
                .rounded(px(3.0))
                .bg(theme::chip())
                .text_size(px(10.5))
                .line_height(px(14.0))
                .text_color(theme::text_muted())
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener({
                    let label = label.clone();
                    move |view: &mut Workspace, _, window, cx| {
                        view.complete_ref_folder(&label, window, cx)
                    }
                }))
                .child(label)
        }))
}

fn choice_row(
    id: &'static str,
    chosen: bool,
    on: &'static str,
    off: &'static str,
    label: &'static str,
    detail: &str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    switch_row(
        id,
        if chosen { on } else { off },
        chosen,
        label,
        detail,
        false,
    )
    .cursor_pointer()
    .hover(|style| style.bg(theme::hover()))
    .on_click(on_click)
}

/// A switch that cannot be flipped: the empty box, the label and the reason
/// beside it, all faint, and no click — nothing would happen, so nothing is
/// offered.
pub(crate) fn greyed_check_row(
    id: &'static str,
    label: &'static str,
    reason: &str,
) -> Stateful<Div> {
    switch_row(id, "\u{2610}", false, label, reason, true)
}

/// The row of a switch without its click: the box, the label and what the
/// switch does; greyed, the label is faint like the detail.
fn switch_row(
    id: &'static str,
    glyph: &'static str,
    chosen: bool,
    label: &'static str,
    detail: &str,
    greyed: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .flex()
        .flex_row()
        .items_start()
        .gap_2()
        .rounded(px(4.0))
        .child(
            div()
                .flex_none()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(if chosen {
                    theme::accent()
                } else {
                    theme::text_faint()
                })
                .child(glyph),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .text_color(if greyed {
                            theme::text_faint()
                        } else {
                            theme::text()
                        })
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme::text_faint())
                        .child(detail.to_string()),
                ),
        )
}

/// The new branch: where it starts, the name with the folders of the existing
/// branches offered under it, and the upstream switch where one can be set.
fn branch_body(
    start_label: &str,
    name: &text_input::TextInput,
    can_track: bool,
    track: bool,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let mut body = div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(note(format!("From {start_label}")))
        .child(field(
            view,
            window,
            cx,
            RefField::Name,
            name,
            "Branch name, e.g. feature/login",
        ));
    let folders = view.folder_suggestions(cx);
    if !folders.is_empty() {
        body = body.child(folders_row(&folders, cx));
    }
    if can_track {
        body = body.child(option_row(
            "ref-branch-track",
            track,
            "Track the remote branch this starts from",
            "The new branch pushes to and pulls from it.",
            cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_ref_branch_track(cx)),
        ));
    }
    body
}

fn rename_body(
    old: &str,
    name: &text_input::TextInput,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(note(format!("{old} \u{2192}")))
        .child(field(view, window, cx, RefField::Name, name, "New name"))
}

fn delete_title(names: &[String], what: &str) -> String {
    if names.len() == 1 {
        format!("Delete {} {}?", names[0], what)
    } else {
        format!(
            "Delete {} {}{}?",
            names.len(),
            what,
            crate::state::plural(names.len())
        )
    }
}

/// What will be deleted, one per row, and what stays.
fn delete_body(names: &[String], which: Option<Which>) -> Stateful<Div> {
    let rows: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            div()
                .id(("ref-delete-name", index))
                .flex_none()
                .px(px(16.0))
                .py(px(1.0))
                .text_size(px(11.5))
                .line_height(px(16.0))
                .font_family(MONO.to_string())
                .text_color(theme::text())
                .child(name.clone())
        })
        .collect();
    let which_note = match which {
        Some(Which::RemoteTracking) => {
            Some("Only the local tracking refs go; nothing on the remote changes.")
        }
        _ => None,
    };
    div()
        .id("ref-delete-list")
        .flex_none()
        .max_h(px(LIST_HEIGHT))
        .overflow_y_scroll()
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .children(rows)
        .children(which_note.map(note))
        .children(which.map(|_| note("A branch that is not fully merged stays, and Git says so.")))
}

/// The new tag: where it points, its name, and the message that makes it
/// annotated.
fn tag_body(
    target_label: &str,
    name: &text_input::TextInput,
    message: &text_input::TextInput,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(note(format!("Points at {target_label}")))
        .child(field(
            view,
            window,
            cx,
            RefField::Name,
            name,
            "Tag name, e.g. v1.0.0",
        ))
        .child(field(
            view,
            window,
            cx,
            RefField::Message,
            message,
            "Message (optional)",
        ))
        .child(note(
            "A message makes the tag annotated; without one it is lightweight.",
        ))
}

fn upstream_body(
    name: &text_input::TextInput,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(field(
            view,
            window,
            cx,
            RefField::Name,
            name,
            "Remote branch, e.g. origin/main",
        ))
        .child(note(
            "Push and pull use the upstream; the counts beside the branch are against it.",
        ))
}

/// The most names a note lists before it says how many more there are.
const NAMED_PATHS: usize = 3;

/// What the stash takes: the marked files, counted and named, or the whole
/// working tree.
fn stash_scope(paths: &Option<Vec<GitPath>>) -> String {
    match paths {
        None => "All changes of the working tree go in, staged and unstaged.".to_string(),
        Some(paths) if paths.is_empty() => "No files chosen.".to_string(),
        Some(paths) => {
            let mut names: Vec<&str> = paths
                .iter()
                .take(NAMED_PATHS)
                .map(|path| path.as_str())
                .collect();
            if paths.len() > NAMED_PATHS {
                names.push("\u{2026}");
            }
            format!(
                "{} marked file{} go{} in: {}.",
                paths.len(),
                crate::state::plural(paths.len()),
                if paths.len() == 1 { "es" } else { "" },
                names.join(", ")
            )
        }
    }
}

/// The new stash: what goes in, the message, and the switches Git takes —
/// untracked files, keeping the index, staged changes only.
fn stash_save_body(
    dialog: &RefDialog,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let RefDialog::StashSave {
        message,
        paths,
        untracked,
        keep_index,
        staged_only,
        ..
    } = dialog
    else {
        unreachable!("the stash save dialog")
    };
    let (untracked, keep_index, staged_only) = (*untracked, *keep_index, *staged_only);
    let mut body = div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(note(stash_scope(paths)))
        .child(field(
            view,
            window,
            cx,
            RefField::Message,
            message,
            "Message (optional)",
        ))
        .child(check_row(
            "ref-stash-untracked",
            untracked,
            "Include untracked files",
            "Files Git has not seen yet go in with the rest.",
            cx.listener(|view: &mut Workspace, _, _, cx| {
                view.toggle_stash_option(StashOption::Untracked, cx)
            }),
        ))
        .child(check_row(
            "ref-stash-keep-index",
            keep_index,
            "Keep index",
            "The staged changes stay staged after the entry is saved.",
            cx.listener(|view: &mut Workspace, _, _, cx| {
                view.toggle_stash_option(StashOption::KeepIndex, cx)
            }),
        ))
        .child(check_row(
            "ref-stash-staged-only",
            staged_only,
            "Staged only",
            "Only the staged changes go in; the unstaged ones stay.",
            cx.listener(|view: &mut Workspace, _, _, cx| {
                view.toggle_stash_option(StashOption::StagedOnly, cx)
            }),
        ));
    if keep_index && staged_only {
        body = body.child(note(STASH_OPTIONS_CLASH));
    }
    body
}

fn stash_rename_body(
    label: &str,
    message: &text_input::TextInput,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(note(format!("{label} \u{2192}")))
        .child(field(
            view,
            window,
            cx,
            RefField::Message,
            message,
            "What the stash holds",
        ))
        .child(note(
            "The entry becomes the newest, stash@{0}; what it holds stays the same.",
        ))
}

fn delete_stashes_title(labels: &[String]) -> String {
    match labels {
        [] => "Delete stashes?".to_string(),
        [one] => format!("Delete {one}?"),
        many => format!("Delete {} stashes?", many.len()),
    }
}

/// The entries that will be deleted, one per row, and what there is no way
/// back from.
fn delete_stashes_body(labels: &[String]) -> Stateful<Div> {
    let rows: Vec<_> = labels
        .iter()
        .enumerate()
        .map(|(index, label)| {
            div()
                .id(("ref-delete-stash", index))
                .flex_none()
                .px(px(16.0))
                .py(px(1.0))
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(theme::text())
                .child(label.clone())
        })
        .collect();
    div()
        .id("ref-delete-stash-list")
        .flex_none()
        .max_h(px(LIST_HEIGHT))
        .overflow_y_scroll()
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .children(rows)
        .child(note(
            "The commits linger until Git prunes them, but nothing here brings an entry back.",
        ))
}

/// What Git said about a tag, once it said anything.
fn details_body(details: &Option<Result<TagDetails, String>>) -> Div {
    let mut body = div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(2.0));
    match details {
        None => body = body.child(note("Asking Git\u{2026}")),
        Some(Err(_)) => {}
        Some(Ok(details)) => {
            body = body.child(note(format!("Points at {}", details.target.short())));
            if let Some(tagger) = &details.tagger {
                body = body.child(note(format!("Tagged by {tagger}")));
            }
            if let Some(date) = &details.date {
                body = body.child(note(date.clone()));
            }
            body = body.child(note(if details.annotated {
                "Annotated tag"
            } else {
                "Lightweight tag"
            }));
            if !details.message.is_empty() {
                for line in details.message.lines().take(12) {
                    body = body.child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .line_height(px(16.0))
                            .text_color(theme::text())
                            .child(line.to_string()),
                    );
                }
            }
        }
    }
    body
}

/// A text field of the dialog, with the focus of its own.
pub(crate) fn field(
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
    which: RefField,
    input: &text_input::TextInput,
    placeholder: &str,
) -> Div {
    let focus = view.ref_field_focus(which);
    // A column of one: the input is laid out the same as directly in the
    // body, and the owned `Div` lets the borrowed focus go after rendering.
    div().flex().flex_col().child(text_input::render_input(
        input,
        placeholder,
        &focus,
        window,
        cx,
        move |view: &mut Workspace, keystroke: &gpui::Keystroke, window, cx| {
            view.ref_field_key(which, keystroke, window, cx)
        },
    ))
}

/// The answers, right-aligned: cancel, then what the dialog does — enabled
/// once its job is one Git can take, and muted while Git runs it.
fn answers(
    dialog: &RefDialog,
    confirm: &str,
    danger: bool,
    ready: bool,
    busy: bool,
    cx: &Context<Workspace>,
) -> Div {
    let mut row = div()
        .flex_none()
        .px(px(16.0))
        .py(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(theme::hint("esc cancels"))
        .child(div().flex_1())
        .children(
            matches!(dialog, RefDialog::Merge(_) | RefDialog::Rebase(_)).then(|| {
                action_button(
                    "ref-check",
                    "Check".to_string(),
                    !busy && crate::merge_dialog::check_ready(dialog),
                    false,
                    cx.listener(|view: &mut Workspace, _, _, cx| view.check_ref_dialog(cx)),
                )
            }),
        )
        .child(theme::button(
            "ref-cancel",
            "Cancel",
            false,
            cx.listener(|view: &mut Workspace, _, window, cx| view.cancel_ref_dialog(window, cx)),
        ));
    if let RefDialog::TagDetails { name, details, .. } = dialog {
        let delete_name = name.clone();
        let checkout_name = name.clone();
        let loaded = matches!(details, Some(Ok(_)));
        row = row
            .child(theme::button(
                "ref-tag-delete",
                "Delete",
                false,
                cx.listener(move |view: &mut Workspace, _, window, cx| {
                    view.delete_tag_from_details(&delete_name, window, cx)
                }),
            ))
            .child(action_button(
                "ref-tag-checkout",
                "Checkout (detached)".to_string(),
                loaded && !busy,
                false,
                cx.listener(move |view: &mut Workspace, _, window, cx| {
                    view.checkout_tag_from_details(&checkout_name, window, cx)
                }),
            ));
    } else {
        row = row.child(action_button(
            "ref-confirm",
            if busy {
                "Working\u{2026}".to_string()
            } else {
                confirm.to_string()
            },
            ready,
            danger,
            cx.listener(|view: &mut Workspace, _, window, cx| view.answer_ref_dialog(window, cx)),
        ));
    }
    row
}

/// A filled button, or a muted one that does nothing while `enabled` is
/// `false` — the answer Git has not agreed to is not given.
pub(crate) fn action_button(
    id: &'static str,
    label: String,
    enabled: bool,
    danger: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let (fill, hover) = if danger {
        (theme::danger(), rgb(0xb3261e))
    } else {
        (theme::accent(), rgb(0x2a5fc2))
    };
    div()
        .id(id)
        .h(px(26.0))
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .text_size(px(11.5))
        .line_height(px(15.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .map(|button| {
            if enabled {
                button
                    .bg(fill)
                    .text_color(rgb(0xffffff))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
            } else {
                button.bg(theme::chip()).text_color(theme::text_faint())
            }
        })
        .on_click(on_click)
        .child(label)
}

/// The font of a name.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> GitPath {
        GitPath::from_bytes(name.as_bytes())
    }

    #[test]
    fn a_stash_names_what_goes_in() {
        assert_eq!(
            stash_scope(&None),
            "All changes of the working tree go in, staged and unstaged."
        );
        assert_eq!(
            stash_scope(&Some(vec![path("a.txt")])),
            "1 marked file goes in: a.txt."
        );
        assert_eq!(
            stash_scope(&Some(vec![path("a.txt"), path("src/b.rs")])),
            "2 marked files go in: a.txt, src/b.rs."
        );
        assert_eq!(
            stash_scope(&Some(vec![path("a"), path("b"), path("c"), path("d")])),
            "4 marked files go in: a, b, c, \u{2026}."
        );
        assert_eq!(stash_scope(&Some(Vec::new())), "No files chosen.");
    }

    #[test]
    fn a_stash_deletion_is_titled_by_count() {
        let one = vec!["stash@{0}: WIP on main".to_string()];
        assert_eq!(delete_stashes_title(&one), "Delete stash@{0}: WIP on main?");
        let many = vec!["stash@{0}".to_string(), "stash@{1}".to_string()];
        assert_eq!(delete_stashes_title(&many), "Delete 2 stashes?");
        assert_eq!(delete_stashes_title(&[]), "Delete stashes?");
    }

    #[test]
    fn a_deletion_is_titled_by_what_and_how_much() {
        assert_eq!(
            delete_title(&["x".to_string()], "branch"),
            "Delete x branch?"
        );
        assert_eq!(
            delete_title(&["x".to_string(), "y".to_string()], "tag"),
            "Delete 2 tags?"
        );
    }
}
