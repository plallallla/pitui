//! The bodies of the merge and the rebase dialogs: the source named first,
//! the strategy, the switches, and what Git predicts for the answer as it
//! stands. The model is [`crate::merge_dialogs`]; the fields report through
//! the ref dialog's plumbing and the switches through the workspace, and the
//! prediction is read by the app for whatever the source says, so the Merge
//! and Rebase buttons only take a click once Git's answer is for the source
//! typed now.

use gpui::{Context, Div, Stateful, Window, div, prelude::*, px};
use pitui_git::desktop::merge_ops::MergeMode;

use crate::merge_dialogs::{MergeDraft, MergeOption, RebaseDraft, RebaseOption};
use crate::ref_actions::RefField;
use crate::ref_dialog::{check_row, field, folders_row, note, radio_row};
use crate::theme;
use crate::workspace::Workspace;

/// The strategies, each with the one line that says what it does.
const STRATEGIES: [(&str, MergeMode, &str, &str); 5] = [
    (
        "ref-merge-mode-commit",
        MergeMode::MergeCommit,
        "Merge",
        "A merge commit once the branches diverged; a fast-forward otherwise.",
    ),
    (
        "ref-merge-mode-no-ff",
        MergeMode::NoFastForward,
        "Always a merge commit",
        "Even where a fast-forward was possible.",
    ),
    (
        "ref-merge-mode-ff-only",
        MergeMode::FastForwardOnly,
        "Fast-forward only",
        "Nothing happens once the branches diverged.",
    ),
    (
        "ref-merge-mode-squash",
        MergeMode::Squash,
        "Squash",
        "The changes land staged, as one commit to write; no merge commit.",
    ),
    (
        "ref-merge-mode-no-commit",
        MergeMode::NoCommit,
        "No commit",
        "The merge stops before the commit, to review and commit yourself.",
    ),
];

/// The merge: what is merged, how, the message when there is one to write,
/// and the switches; then what Git says will happen.
pub(crate) fn merge_body(
    draft: &MergeDraft,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let makes_commit = matches!(
        draft.mode,
        MergeMode::MergeCommit | MergeMode::NoFastForward
    );
    let mut body = div()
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
            &draft.source,
            "Branch, tag or commit to merge, e.g. origin/main",
        ))
        .child(folders_row(&view.folder_suggestions(cx), cx));
    for (id, mode, label, detail) in STRATEGIES {
        body = body.child(radio_row(
            id,
            draft.mode == mode,
            label,
            cx.listener(move |view: &mut Workspace, _, _, cx| view.set_merge_mode(mode, cx)),
        ));
        if draft.mode == mode {
            body = body.child(note(detail));
        }
    }
    if makes_commit {
        body = body.child(field(
            view,
            window,
            cx,
            RefField::Message,
            &draft.message,
            "Message (optional; Git's when empty)",
        ));
    }
    body.child(check_row(
        "ref-merge-autostash",
        draft.autostash,
        "Autostash",
        &draft.changes_text(),
        cx.listener(|view: &mut Workspace, _, _, cx| {
            view.toggle_merge_option(MergeOption::Autostash, cx)
        }),
    ))
    .child(check_row(
        "ref-merge-unrelated",
        draft.allow_unrelated,
        "Allow unrelated histories",
        "The two branches share no commit; merge anyway.",
        cx.listener(|view: &mut Workspace, _, _, cx| {
            view.toggle_merge_option(MergeOption::AllowUnrelated, cx)
        }),
    ))
    .child(prediction(draft.preview.as_ref(), &draft.preview_lines()))
}

/// The rebase: where the branch moves to, the switches, and what Git says
/// would be replayed.
pub(crate) fn rebase_body(
    draft: &RebaseDraft,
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
        .child(field(
            view,
            window,
            cx,
            RefField::Name,
            &draft.onto,
            "Branch, tag or commit to rebase onto, e.g. main",
        ))
        .child(folders_row(&view.folder_suggestions(cx), cx));
    if draft.detached {
        body = body.child(note(
            "HEAD is detached: the commits land on HEAD and no branch moves.",
        ));
    }
    body.child(check_row(
        "ref-rebase-autostash",
        draft.autostash,
        "Autostash",
        &draft.changes_text(),
        cx.listener(|view: &mut Workspace, _, _, cx| {
            view.toggle_rebase_option(RebaseOption::Autostash, cx)
        }),
    ))
    .child(check_row(
        "ref-rebase-update-refs",
        draft.update_refs,
        "Update dependent branches",
        "Branches pointing at the commits being replayed move with them.",
        cx.listener(|view: &mut Workspace, _, _, cx| {
            view.toggle_rebase_option(RebaseOption::UpdateRefs, cx)
        }),
    ))
    .child(prediction(draft.preview.as_ref(), &draft.preview_lines()))
}

/// What Git predicts, in a box: being read, what it could not say, or the
/// lines of the prediction.
pub(crate) fn prediction<T>(
    preview: Option<&Result<T, String>>,
    lines: &[String],
) -> Stateful<Div> {
    let mut box_ = div()
        .id("ref-prediction")
        .flex_none()
        .p(px(8.0))
        .rounded(px(6.0))
        .bg(theme::chip())
        .flex()
        .flex_col()
        .gap(px(2.0));
    match preview {
        None => box_ = box_.child(line("Checking\u{2026}", false)),
        Some(Err(reason)) => {
            box_ = box_.child(line("Git could not say what this would do:", false));
            for part in reason.lines().take(4) {
                box_ = box_.child(line(part, true));
            }
        }
        Some(Ok(_)) => box_ = box_.children(lines.iter().map(|text| line(text, false))),
    }
    box_
}

/// One line of the prediction box.
fn line(text: &str, danger: bool) -> Div {
    div()
        .flex_none()
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(if danger {
            theme::danger()
        } else {
            theme::text_muted()
        })
        .child(text.to_string())
}

/// Whether the Check button has something to ask about: a source is named and
/// Git runs nothing for the dialog.
pub(crate) fn check_ready(dialog: &crate::ref_actions::RefDialog) -> bool {
    match dialog {
        crate::ref_actions::RefDialog::Merge(draft) => !draft.source_name().is_empty(),
        crate::ref_actions::RefDialog::Rebase(draft) => !draft.onto_name().is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_check_needs_a_source() {
        let mut merge = MergeDraft::new(Some("main".into()), None, 0);
        assert!(!check_ready(&crate::ref_actions::RefDialog::Merge(
            merge.clone()
        )));
        merge.source.set_text("topic");
        assert!(check_ready(&crate::ref_actions::RefDialog::Merge(merge)));
        let mut rebase = RebaseDraft::new(Some("main".into()), None, 0);
        assert!(!check_ready(&crate::ref_actions::RefDialog::Rebase(
            rebase.clone()
        )));
        rebase.onto.set_text("main");
        assert!(check_ready(&crate::ref_actions::RefDialog::Rebase(rebase)));
    }

    #[test]
    fn the_strategies_name_the_five_ways() {
        let modes: Vec<MergeMode> = STRATEGIES.iter().map(|(_, mode, _, _)| *mode).collect();
        assert_eq!(
            modes,
            [
                MergeMode::MergeCommit,
                MergeMode::NoFastForward,
                MergeMode::FastForwardOnly,
                MergeMode::Squash,
                MergeMode::NoCommit
            ]
        );
        for (id, _, label, detail) in STRATEGIES {
            assert!(id.starts_with("ref-merge-mode-"));
            assert!(!label.is_empty() && !detail.is_empty());
        }
    }
}
