//! The bodies of the cherry-pick, the revert and the reset dialogs: the
//! commits in the order Git takes them, the parent a merge is read relative
//! to, the switches, and what Git predicts for the answer as it stands — and
//! for a reset, the three modes with what each touches, the paths a hard reset
//! discards, and the backup ref. The model is [`crate::pick_dialogs`]; the
//! switches report through the workspace, and the prediction is read by the
//! app for whatever the request says, so the Cherry-pick and Revert buttons
//! only take a click once Git's answer is for the commits chosen now.

use gpui::{Context, Div, Stateful, Window, div, prelude::*, px};
use pitui_git::desktop::reset_ops::ResetMode;

use crate::merge_dialog::prediction;
use crate::pick_dialogs::{ParentChoice, PickDraft, ResetDraft};
use crate::ref_actions::RefField;
use crate::ref_dialog::{check_row, field, note, radio_row};
use crate::theme;
use crate::workspace::Workspace;

/// Height the list of commits or of paths is cut at, scrolled beyond.
const LIST_HEIGHT: f32 = 140.0;

/// The modes, each with its line; what the chosen one does to the reference,
/// the index and the working tree is said under the list.
const MODES: [(&str, ResetMode, &str); 3] = [
    ("ref-reset-mode-soft", ResetMode::Soft, "Soft"),
    ("ref-reset-mode-mixed", ResetMode::Mixed, "Mixed"),
    ("ref-reset-mode-hard", ResetMode::Hard, "Hard"),
];

/// The cherry-pick or the revert: the commits, oldest first; the parent of a
/// merge among them; the origin switch; then what Git says would happen.
pub(crate) fn pick_body(draft: &PickDraft, cx: &Context<Workspace>) -> Div {
    let mut body = div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(note(commits_text(draft)))
        .child(list(
            "ref-pick-commits",
            draft
                .commits
                .iter()
                .map(|commit| format!("{} {}", commit.short, commit.subject)),
        ));
    if draft.branch.is_none() {
        body = body.child(note(
            "HEAD is detached: check out a branch first, since the commits would land on no \
             branch.",
        ));
    }
    if draft.needs_mainline() {
        body = body.child(note(
            "A merge commit is among these: its change is taken relative to one parent, as Git \
             needs --mainline to say.",
        ));
        for parent in &draft.parents {
            body = body.child(parent_row(
                parent,
                draft.mainline == Some(parent.number),
                cx.listener({
                    let number = parent.number;
                    move |view: &mut Workspace, _, _, cx| view.set_pick_mainline(Some(number), cx)
                }),
            ));
        }
    }
    if draft.offers_origin() {
        body = body.child(check_row(
            "ref-pick-origin",
            draft.record_origin,
            "Record origin",
            "Each new commit's message names the commit it was cherry-picked from (-x).",
            cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_pick_origin(cx)),
        ));
    }
    body.child(prediction(draft.preview.as_ref(), &draft.preview_lines()))
}

/// The reset: where the branch moves from and to, the three modes with what
/// the chosen one touches, the paths a hard reset discards, and the backup.
pub(crate) fn reset_body(
    draft: &ResetDraft,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let from = draft
        .from
        .as_ref()
        .map(|(short, subject)| format!("{short} {subject}"))
        .unwrap_or_else(|| "nothing yet".to_string());
    let mut body = div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(note(format!(
            "{} \u{2192} {} {}",
            from.trim(),
            draft.short,
            draft.subject
        )));
    for (id, mode, label) in MODES {
        body = body.child(radio_row(
            id,
            draft.mode == mode,
            label,
            cx.listener(move |view: &mut Workspace, _, _, cx| view.set_reset_mode(mode, cx)),
        ));
        if draft.mode == mode {
            body = body.child(note(draft.mode_text()));
        }
    }
    body = body.child(note(match &draft.scope {
        None => "Counting what this would touch\u{2026}".to_string(),
        Some(Err(reason)) => format!(
            "Git could not count what this would touch: {}",
            crate::ref_actions::first_sentence(reason)
        ),
        Some(Ok(_)) => draft
            .scope_text()
            .unwrap_or_else(|| "The working tree and the index are clean.".to_string()),
    }));
    if draft.hard() {
        let lost = draft.lost_lines();
        if lost.is_empty() {
            body = body.child(note(
                "No tracked path has changes, so nothing in the working tree is lost.",
            ));
        } else {
            body = body
                .child(note(
                    "The changes to these paths are discarded for good; the reflog records \
                     only where HEAD has been, not them:",
                ))
                .child(list("ref-reset-lost", lost.into_iter()));
        }
    }
    if draft.from.is_some() {
        body = body.child(check_row(
            "ref-reset-backup",
            draft.backup,
            "Back up the commits before",
            "A branch at the commit the branch moves from. It holds committed history only, \
             never the working tree or the index.",
            cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_reset_backup(cx)),
        ));
        if draft.backup {
            body = body.child(field(
                view,
                window,
                cx,
                RefField::Name,
                &draft.backup_name,
                "Backup branch name",
            ));
        }
    } else {
        body = body.child(note(
            "The branch has no commit yet, so there is no committed history to back up.",
        ));
    }
    body
}

/// What the list holds: how many commits, in which order.
fn commits_text(draft: &PickDraft) -> String {
    match draft.commits.len() {
        0 => "No commit chosen.".to_string(),
        1 => draft.commits[0].short.clone(),
        count => format!("{count} commits, oldest first"),
    }
}

/// One parent of a merge, as a row to choose from: the dot, the number, the
/// short id and the subject when the history has it.
fn parent_row(
    parent: &ParentChoice,
    chosen: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let label = match &parent.subject {
        Some(subject) => format!(
            "Parent {} \u{2014} {} {}",
            parent.number, parent.short, subject
        ),
        None => format!("Parent {} \u{2014} {}", parent.number, parent.short),
    };
    div()
        .id(("ref-pick-parent", parent.number))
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

/// The rows of a list in a box, cut at a height and scrolled beyond.
fn list(id: &'static str, rows: impl Iterator<Item = String>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .max_h(px(LIST_HEIGHT))
        .overflow_y_scroll()
        .p(px(8.0))
        .rounded(px(6.0))
        .bg(theme::chip())
        .flex()
        .flex_col()
        .gap(px(2.0))
        .children(rows.map(|row| {
            div()
                .flex_none()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(theme::text_muted())
                .child(row)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_commits_are_counted_in_their_order() {
        let mut draft = PickDraft::new(
            crate::pick_dialogs::PickKind::CherryPick,
            Some("main".to_string()),
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(commits_text(&draft), "No commit chosen.");
        draft.commits.push(crate::pick_dialogs::ChosenCommit {
            oid: pitui_core::CommitHash("a".repeat(40)),
            short: "abc12345".to_string(),
            subject: "Fix".to_string(),
        });
        assert_eq!(commits_text(&draft), "abc12345");
        draft.commits.push(crate::pick_dialogs::ChosenCommit {
            oid: pitui_core::CommitHash("b".repeat(40)),
            short: "def67890".to_string(),
            subject: "Add".to_string(),
        });
        assert_eq!(commits_text(&draft), "2 commits, oldest first");
    }

    #[test]
    fn the_modes_name_the_three_ways() {
        let modes: Vec<ResetMode> = MODES.iter().map(|(_, mode, _)| *mode).collect();
        assert_eq!(modes, [ResetMode::Soft, ResetMode::Mixed, ResetMode::Hard]);
        for (id, _, label) in MODES {
            assert!(id.starts_with("ref-reset-mode-"));
            assert!(!label.is_empty());
        }
    }
}
