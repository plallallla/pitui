//! The operation strip over the local changes and the conflict assistant under
//! it. The strip says what Git has in progress, in Git's own terms, and offers
//! only what Git offers for it; a state Pitui does not recognise is read-only
//! and says so. The assistant lists the unmerged paths with their kinds and
//! the three versions behind each, opens the merge editor or the external
//! tool over one, takes a side with Git for it or for every open path, and
//! stages the ones the user settled elsewhere. Nothing here decides anything: the session says what is in
//! progress and what may run, and Git's own continue, skip, abort or reset
//! does the rest.

use gpui::{Context, Div, Stateful, div, prelude::*, px, rgb};
use pitui_core::GitPath;
use pitui_git::desktop::bisect_ops::{BisectState, Mark};
use pitui_git::desktop::merge_ops::Side;
use pitui_git::desktop::{Action, Conflict, ConflictKind, Ongoing, Operation, Progress, Version};

use crate::details;
use crate::state::{Session, plural};
use crate::theme;
use crate::workspace::Workspace;

/// Width of the assistant's file list; the detail pane takes the rest.
const LIST_WIDTH: f32 = 280.0;
/// A row of the assistant's file list.
const ROW_HEIGHT: f32 = 22.0;

/// The strip, when Git has an operation in progress, a state Pitui does not
/// recognise, or unmerged paths without an operation (a conflicted `git stash
/// pop`).
pub(crate) fn render_operation_bar(session: &Session, cx: &Context<Workspace>) -> Option<Div> {
    match session.progress() {
        Progress::None if session.conflicts().is_empty() => None,
        Progress::None => {
            let count = session.conflicts().len();
            Some(strip(
                Tone::Warning,
                "UNMERGED PATHS".to_string(),
                unmerged_title(count),
                Some(unresolved_count(count, cx)),
                Vec::new(),
            ))
        }
        Progress::Unrecognized { detail } => Some(strip(
            Tone::Danger,
            "READ-ONLY".to_string(),
            unrecognised_title(detail),
            None,
            Vec::new(),
        )),
        Progress::Running(ongoing) => Some(running(session, ongoing, cx)),
    }
}

/// The assistant over the body of the local changes; empty while it is closed
/// or nothing is left to list.
pub(crate) fn render_conflict_assistant(session: &Session, cx: &Context<Workspace>) -> Option<Div> {
    if !session.assistant_open() || session.conflict_rows() == 0 {
        return None;
    }
    Some(
        div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_row()
            .border_t_1()
            .border_color(theme::border())
            .child(file_list(session, cx))
            .child(detail_pane(session, cx)),
    )
}

/// The tone of the strip: an operation to see to, or a state to leave alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Tone {
    Warning,
    Danger,
}

impl Tone {
    fn background(self) -> gpui::Hsla {
        match self {
            Self::Warning => theme::notice_soft(),
            Self::Danger => theme::danger_soft(),
        }
    }

    fn color(self) -> gpui::Hsla {
        match self {
            Self::Warning => theme::warning(),
            Self::Danger => theme::danger(),
        }
    }
}

/// The strip for an operation in progress: its title, the unresolved count,
/// and the commands Git offers for it — a continue only once every path is
/// resolved, as Git itself insists, with the word on how to get there.
fn running(session: &Session, ongoing: &Ongoing, cx: &Context<Workspace>) -> Div {
    let unresolved = ongoing.conflicts.len();
    let mut actions = Vec::new();
    let mut hint = None;
    if session.write_in_flight() {
        hint = Some("Writing\u{2026}".to_string());
    } else {
        if ongoing.supports(Action::Continue) {
            if ongoing.can(Action::Continue) {
                actions.push(theme::button(
                    "operation-continue",
                    "Continue",
                    true,
                    cx.listener(|view, _, _, cx| view.request_ongoing(Action::Continue, cx)),
                ));
            } else {
                hint = Some(continue_hint(unresolved));
            }
        }
        if ongoing.supports(Action::Skip) {
            actions.push(
                details::small_button(
                    "operation-skip",
                    "Skip\u{2026}",
                    cx.listener(|view, _, _, cx| view.request_ongoing(Action::Skip, cx)),
                )
                .text_color(theme::danger()),
            );
        }
        if ongoing.supports(Action::Abort) {
            actions.push(
                details::small_button(
                    "operation-abort",
                    "Abort\u{2026}",
                    cx.listener(|view, _, _, cx| view.request_ongoing(Action::Abort, cx)),
                )
                .text_color(theme::danger()),
            );
        }
        // A bisect asks about the commit HEAD is at, so the strip marks it;
        // once the first bad commit is known there is nothing left to mark.
        if let (Operation::Bisect { .. }, Some(state)) = (&ongoing.operation, session.bisect())
            && state.first_bad.is_none()
            && let Some(oid) = session.head_oid().cloned()
        {
            for (id, mark, word) in [
                ("operation-bisect-good", Mark::Good, "Good"),
                ("operation-bisect-bad", Mark::Bad, "Bad"),
                ("operation-bisect-skip", Mark::Skip, "Skip"),
            ] {
                let oid = oid.clone();
                actions.push(details::small_button(
                    id,
                    word,
                    cx.listener(move |view, _, _, cx| view.mark_bisect(mark, oid.clone(), cx)),
                ));
            }
        }
        if ongoing.supports(Action::End) {
            actions.push(details::small_button(
                "operation-end",
                "End bisect\u{2026}",
                cx.listener(|view, _, _, cx| view.request_ongoing(Action::End, cx)),
            ));
        }
        // The bisect says what is left when nothing else claims the hint: the
        // first bad commit once Git named it, the doubts when it could not,
        // otherwise how many commits are still suspect.
        if hint.is_none()
            && let Some(state) = session.bisect()
        {
            hint = Some(bisect_hint(state));
        }
    }
    let count = (unresolved > 0).then(|| unresolved_count(unresolved, cx));
    strip(
        Tone::Warning,
        ongoing.operation.noun().to_uppercase(),
        title(ongoing),
        count,
        actions,
    )
    .children(hint.map(|hint| theme::hint(hint).flex_none().text_color(theme::warning())))
}

/// One strip: a chip naming the state, the title, the unresolved count where
/// there is one, the room the rest takes, and the actions on the right.
fn strip(
    tone: Tone,
    chip: String,
    title: String,
    unresolved: Option<Stateful<Div>>,
    actions: Vec<Stateful<Div>>,
) -> Div {
    div()
        .flex_none()
        .w_full()
        .min_h(px(26.0))
        .px_2()
        .py(px(3.0))
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .bg(tone.background())
        .border_b_1()
        .border_color(theme::border())
        .child(theme::badge(chip, tone.color(), rgb(0xffffff).into()).flex_none())
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .line_height(px(16.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme::text())
                .truncate()
                .child(title),
        )
        .children(unresolved)
        .children(actions)
}

/// The unresolved count as a badge; a press on it opens the assistant.
fn unresolved_count(count: usize, cx: &Context<Workspace>) -> Stateful<Div> {
    div()
        .id("operation-unresolved")
        .flex_none()
        .cursor_pointer()
        .on_click(cx.listener(|view, _, _, cx| view.open_conflict_assistant(cx)))
        .child(theme::badge(
            format!("{count} unresolved"),
            theme::danger(),
            theme::surface(),
        ))
}

/// What the strip says of an operation, in Git's terms: the branches and
/// commits it names, how far along it is, and how many paths are unmerged.
pub(crate) fn title(ongoing: &Ongoing) -> String {
    let mut title = match &ongoing.operation {
        Operation::Merge { incoming } => match ongoing.ours.as_str() {
            "" => format!("Merge {}", incoming.label()),
            ours => format!("Merge {} into {ours}", incoming.label()),
        },
        Operation::Rebase(rebase) => {
            let who = rebase.branch.as_deref().unwrap_or("HEAD");
            let onto = rebase
                .onto
                .as_ref()
                .map(|commit| commit.label())
                .unwrap_or_else(|| "a new base".to_string());
            format!("Rebase {who} onto {onto}")
        }
        Operation::CherryPick { commit, remaining } => {
            let mut title = format!("Cherry-pick {}", commit.titled());
            if *remaining > 0 {
                title.push_str(&format!(" \u{b7} {remaining} more"));
            }
            title
        }
        Operation::Revert { commit, remaining } => {
            let mut title = format!("Revert {}", commit.titled());
            if *remaining > 0 {
                title.push_str(&format!(" \u{b7} {remaining} more"));
            }
            title
        }
        Operation::Apply { subject, step } => {
            let mut title = match subject {
                Some(subject) => format!("Apply patch \u{201c}{subject}\u{201d}"),
                None => "Apply a patch".to_string(),
            };
            if let Some((done, total)) = step {
                title.push_str(&format!(" \u{b7} patch {done} of {total}"));
            }
            title
        }
        Operation::Bisect {
            started_from,
            good,
            bad,
        } => {
            let mut title = format!("Bisect \u{b7} {good} good");
            if let Some(bad) = bad {
                title.push_str(&format!(" \u{b7} {} bad", bad.titled()));
            }
            if let Some(from) = started_from {
                title.push_str(&format!(" \u{b7} started from {from}"));
            }
            title
        }
    };
    if !ongoing.conflicts.is_empty() {
        title.push_str(&format!(" \u{b7} {} unresolved", ongoing.conflicts.len()));
    }
    if let Operation::Rebase(rebase) = &ongoing.operation
        && let Some((done, total)) = rebase.step
    {
        title.push_str(&format!(" \u{b7} {done}/{total}"));
    }
    title
}

/// What the bisect is waiting for, in one line: the first bad commit once
/// Git named it, the skipped commits it cannot choose between, or how many
/// commits are still suspect.
fn bisect_hint(state: &BisectState) -> String {
    if let Some(commit) = &state.first_bad {
        return crate::bisect_dialogs::first_bad_line(commit);
    }
    if state.ambiguous {
        return format!(
            "only skipped commits are left to test ({}); Git cannot name the first bad commit",
            state.candidates.len()
        );
    }
    if !state.candidates_known {
        return "mark a commit good and one bad to narrow the search".to_string();
    }
    match state.candidates_total {
        0 => "no commit left to test".to_string(),
        1 => "1 commit left to test".to_string(),
        count => format!("{count} commits left to test"),
    }
}

/// What stands between the operation and its continue.
fn continue_hint(unresolved: usize) -> String {
    format!(
        "mark {} resolved to continue",
        if unresolved == 1 { "it" } else { "them" }
    )
}

/// The title of the strip when paths are unmerged and no operation is.
fn unmerged_title(count: usize) -> String {
    format!(
        "No operation in progress \u{b7} mark {} resolved to commit or switch branches.",
        if count == 1 { "it" } else { "them" }
    )
}

/// The title of the read-only strip.
fn unrecognised_title(detail: &str) -> String {
    format!(
        "Git is in a state Pitui does not recognise ({detail}). Nothing is written from here; \
         finish the operation in a terminal, then refresh."
    )
}

/// The file list of the assistant: unresolved paths first, then the resolved
/// ones, with the selection and the position among them.
fn file_list(session: &Session, cx: &Context<Workspace>) -> Div {
    let unresolved = session.conflicts().len();
    let resolved = session.resolved_conflicts().len();
    let selected = session.selected_conflict_row().unwrap_or(0);
    let rows = session.conflict_rows();
    div()
        .flex_none()
        .w(px(LIST_WIDTH))
        .h_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .border_r_1()
        .border_color(theme::border())
        .child(
            div()
                .flex_none()
                .h(px(ROW_HEIGHT))
                .px_2()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .bg(theme::topbar())
                .child(theme::caption("CONFLICTS").flex_none())
                .child(theme::hint(format!("{unresolved} open \u{b7} {resolved} done")).flex_none())
                .child(div().flex_1().min_w(px(0.0)))
                .child(theme::tab_button(
                    "conflict-prev",
                    "\u{2039}",
                    cx.listener(|view, _, _, cx| view.move_conflict_selection(-1, cx)),
                ))
                .child(theme::hint(position_label(selected, rows)).flex_none())
                .child(theme::tab_button(
                    "conflict-next",
                    "\u{203a}",
                    cx.listener(|view, _, _, cx| view.move_conflict_selection(1, cx)),
                ))
                .child(theme::tab_button(
                    "conflict-close",
                    "\u{d7}",
                    cx.listener(|view, _, _, cx| view.close_conflict_assistant(cx)),
                )),
        )
        .child(
            div()
                .id("conflict-list")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .children(
                    session
                        .conflicts()
                        .iter()
                        .enumerate()
                        .map(|(index, conflict)| {
                            conflict_row(index, conflict, false, index == selected, cx)
                        }),
                )
                .children(session.resolved_conflicts().iter().enumerate().map(
                    |(index, conflict)| {
                        let row = unresolved + index;
                        conflict_row(row, conflict, true, row == selected, cx)
                    },
                )),
        )
}

/// `1 / 3`, the position of the selection in the list.
fn position_label(selected: usize, rows: usize) -> String {
    format!("{} / {rows}", selected + 1)
}

/// One path of the list: its state glyph, the path, and its kind and binary
/// badges on the right.
fn conflict_row(
    index: usize,
    conflict: &Conflict,
    resolved: bool,
    selected: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let tone = if resolved {
        theme::success()
    } else {
        theme::danger()
    };
    div()
        .id(("conflict-row", index))
        .flex_none()
        .h(px(ROW_HEIGHT))
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .when(selected, |this| this.bg(theme::selection()))
        .cursor_pointer()
        .on_click(cx.listener(move |view, _, _, cx| view.select_conflict(Some(index), cx)))
        .child(
            div()
                .flex_none()
                .w(px(12.0))
                .text_size(px(11.0))
                .text_color(tone)
                .child(if resolved { "\u{2713}" } else { "!" }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(if resolved {
                    theme::text_muted()
                } else {
                    theme::text()
                })
                .truncate()
                .child(conflict.path.as_str().to_string()),
        )
        .children(
            conflict
                .binary
                .then(|| theme::badge("BIN", theme::warning(), theme::surface()).flex_none()),
        )
        .child(theme::badge(conflict.kind.letters(), tone, theme::surface()).flex_none())
}

/// What the selection is: the path, its kind, the three versions behind it,
/// and the button that marks it resolved.
fn detail_pane(session: &Session, cx: &Context<Workspace>) -> Div {
    let Some((conflict, resolved)) = session.selected_conflict() else {
        return div().flex_1().min_w(px(0.0));
    };
    let ours = session
        .ongoing()
        .map(|ongoing| side_label("ours", &ongoing.ours))
        .unwrap_or_else(|| "ours".to_string());
    let theirs = session
        .ongoing()
        .map(|ongoing| side_label("theirs", &ongoing.theirs))
        .unwrap_or_else(|| "theirs".to_string());
    let extra = (conflict.extra_stages > 0).then(|| {
        theme::hint(format!(
            "{} further stage{} beyond the third, as an octopus merge leaves.",
            conflict.extra_stages,
            plural(conflict.extra_stages)
        ))
        .flex_none()
    });
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .px_3()
        .py_2()
        .gap_1()
        .overflow_hidden()
        .child(
            div()
                .flex_none()
                .text_size(px(13.0))
                .line_height(px(18.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(conflict.path.as_str().to_string()),
        )
        .child(theme::hint(kind_sentence(conflict.kind, conflict.binary)).flex_none())
        .child(div().flex_none().h(px(2.0)))
        .child(version_row("base", conflict.base.as_ref()))
        .child(version_row(&ours, conflict.ours.as_ref()))
        .child(version_row(&theirs, conflict.theirs.as_ref()))
        .children(extra)
        .child(bottom(session, conflict, resolved, cx))
}

/// How a side is named in the detail pane: `ours \u{b7} main`, or `ours` when
/// Git names nothing for it.
fn side_label(side: &str, name: &str) -> String {
    match name {
        "" => side.to_string(),
        name => format!("{side} \u{b7} {name}"),
    }
}

/// A version under the selection; a side that has none there says so.
fn version_row(name: &str, version: Option<&Version>) -> Div {
    let text = match version {
        Some(version) => format!(
            "{} \u{b7} {}",
            version.oid.short(),
            mode_name(&version.mode)
        ),
        None => "absent".to_string(),
    };
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_none()
                .w(px(120.0))
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(theme::text_muted())
                .truncate()
                .child(name.to_string()),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(if version.is_some() {
                    theme::text()
                } else {
                    theme::text_faint()
                })
                .child(text),
        )
}

/// The mode of a version as a word.
fn mode_name(mode: &str) -> &'static str {
    match mode {
        "100755" => "executable",
        "120000" => "symlink",
        "160000" => "submodule",
        _ => "file",
    }
}

/// The end of the detail pane: what to do, and the buttons doing it — the
/// merge editor over the file, a side taken with Git for it or for every open
/// path at once, the external tool, and the staging of what is on disk.
fn bottom(session: &Session, conflict: &Conflict, resolved: bool, cx: &Context<Workspace>) -> Div {
    let path = conflict.path.clone();
    let unresolved: Vec<GitPath> = session
        .conflicts()
        .iter()
        .map(|open| open.path.clone())
        .collect();
    let ours = side_word(
        session.ongoing().map(|ongoing| ongoing.ours.as_str()),
        "ours",
    );
    let theirs = side_word(
        session.ongoing().map(|ongoing| ongoing.theirs.as_str()),
        "theirs",
    );
    let hint = if resolved {
        "Staged as the working tree holds it. Continue once every path is resolved; the path \
         is listed as open again if Git reports it unmerged once more."
    } else if conflict.binary {
        "A version Git calls binary cannot be settled with markers: take a side with Git, \
         or open the tool configured for it, then mark the path resolved to stage what is on \
         disk."
    } else {
        "Settle the file in the merge editor; Save & Resolve writes and stages it. A side \
         taken with Git stages that version; a deleted file is resolved by staging the \
         deletion."
    };
    let mut buttons = div().flex_none().flex().flex_row().flex_wrap().gap_2();
    if !resolved {
        if !conflict.binary {
            let open = path.clone();
            buttons = buttons.child(theme::button(
                "conflict-editor",
                "Open editor",
                true,
                cx.listener(move |view, _, window, cx| view.open_merge_editor(&open, window, cx)),
            ));
        }
        let (ours_path, theirs_path, tool_path) = (path.clone(), path.clone(), path);
        buttons = buttons
            .child(theme::button(
                "conflict-take-ours",
                format!("Take {ours}"),
                false,
                cx.listener(move |view, _, _, cx| {
                    view.take_side(vec![ours_path.clone()], Side::Ours, cx)
                }),
            ))
            .child(theme::button(
                "conflict-take-theirs",
                format!("Take {theirs}"),
                false,
                cx.listener(move |view, _, _, cx| {
                    view.take_side(vec![theirs_path.clone()], Side::Theirs, cx)
                }),
            ));
        // The whole side at once asks first when a file would be deleted.
        if unresolved.len() > 1 {
            let (ours_paths, theirs_paths) = (unresolved.clone(), unresolved.clone());
            buttons = buttons
                .child(theme::button(
                    "conflict-all-ours",
                    format!("All {ours}\u{2026}"),
                    false,
                    cx.listener(move |view, _, _, cx| {
                        view.take_side(ours_paths.clone(), Side::Ours, cx)
                    }),
                ))
                .child(theme::button(
                    "conflict-all-theirs",
                    format!("All {theirs}\u{2026}"),
                    false,
                    cx.listener(move |view, _, _, cx| {
                        view.take_side(theirs_paths.clone(), Side::Theirs, cx)
                    }),
                ));
        }
        if let Some(tool) = session.mergetool_name() {
            buttons = buttons.child(theme::button(
                "conflict-mergetool",
                format!("Open in {tool}"),
                false,
                cx.listener(move |view, _, _, cx| view.run_mergetool(&tool_path, cx)),
            ));
        }
        buttons = buttons.child(theme::button(
            "conflict-resolve",
            "Mark resolved",
            conflict.binary,
            cx.listener(|view, _, _, cx| view.mark_conflict_resolved(cx)),
        ));
    }
    div()
        .flex_none()
        .mt_2()
        .flex()
        .flex_col()
        .gap_2()
        .child(theme::hint(hint))
        .child(buttons)
}

/// How a button names a side: the operation's name for it, or the `fallback`
/// when Git names nothing, as a stash conflict does.
fn side_word(name: Option<&str>, fallback: &str) -> String {
    match name {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => fallback.to_string(),
    }
}

/// What the kind of a conflict means, in a sentence.
fn kind_sentence(kind: ConflictKind, binary: bool) -> String {
    let mut sentence = match kind {
        ConflictKind::BothModified => "Both sides changed the file.".to_string(),
        ConflictKind::AddedByBoth => "Both sides added the file.".to_string(),
        ConflictKind::DeletedByUs => {
            "Our side deleted the file; the other side changed it.".to_string()
        }
        ConflictKind::DeletedByThem => {
            "The other side deleted the file; our side changed it.".to_string()
        }
        ConflictKind::AddedByUs => "Only our side has the file.".to_string(),
        ConflictKind::AddedByThem => "Only the other side has the file.".to_string(),
        ConflictKind::BothDeleted => "Both sides deleted the file.".to_string(),
        ConflictKind::Other => {
            "Git lists a combination of stages it does not document.".to_string()
        }
    };
    if binary {
        sentence.push_str(" Git calls a version of it binary.");
    }
    sentence
}

#[cfg(test)]
mod tests {
    use super::{
        bisect_hint, continue_hint, kind_sentence, mode_name, position_label, side_label, title,
        unmerged_title, unrecognised_title,
    };
    use pitui_core::CommitHash;
    use pitui_git::desktop::bisect_ops::{BisectCommit, BisectState};
    use pitui_git::desktop::{Commit, Conflict, ConflictKind, Ongoing, Operation, Rebase};

    fn commit(short: &str, subject: &str, refs: &[&str]) -> Commit {
        Commit {
            oid: CommitHash(short.repeat(8)),
            short: short.to_string(),
            subject: subject.to_string(),
            refs: refs.iter().map(|name| name.to_string()).collect(),
        }
    }

    fn conflict(path: &str) -> Conflict {
        Conflict {
            path: pitui_core::GitPath::from(path),
            kind: ConflictKind::BothModified,
            binary: false,
            base: None,
            ours: None,
            theirs: None,
            extra_stages: 0,
        }
    }

    fn ongoing(operation: Operation, conflicts: &[&str]) -> Ongoing {
        Ongoing {
            operation,
            conflicts: conflicts.iter().map(|path| conflict(path)).collect(),
            ours: "main".to_string(),
            theirs: "feature".to_string(),
        }
    }

    fn rebase() -> Rebase {
        Rebase {
            branch: Some("feature".to_string()),
            onto: Some(commit("ab12c34", "Add lexer", &["main"])),
            original: Some(commit("7c03d1a", "Where it started", &[])),
            stopped: Some(commit("d90e123", "Add parser", &["feature"])),
            step: Some((2, 4)),
            remaining: 2,
        }
    }

    #[test]
    fn a_rebase_names_its_branch_its_onto_how_far_it_is_and_what_is_unmerged() {
        let operation = Operation::Rebase(Box::new(rebase()));
        assert_eq!(
            title(&ongoing(operation.clone(), &[])),
            "Rebase feature onto main \u{b7} 2/4"
        );
        assert_eq!(
            title(&ongoing(operation.clone(), &["src/clash.rs"])),
            "Rebase feature onto main \u{b7} 1 unresolved \u{b7} 2/4"
        );
        let mut detached = rebase();
        detached.branch = None;
        detached.onto = None;
        detached.step = None;
        let operation = Operation::Rebase(Box::new(detached));
        assert_eq!(
            title(&ongoing(operation, &[])),
            "Rebase HEAD onto a new base"
        );
    }

    #[test]
    fn a_merge_names_what_came_in_and_what_it_came_into() {
        let operation = Operation::Merge {
            incoming: commit("d90e123", "Add parser", &["feature"]),
        };
        assert_eq!(
            title(&ongoing(operation.clone(), &["src/clash.rs"])),
            "Merge feature into main \u{b7} 1 unresolved"
        );
        let mut bare = ongoing(operation, &[]);
        bare.ours = String::new();
        assert_eq!(title(&bare), "Merge feature");
    }

    #[test]
    fn sequences_and_patches_name_the_step_and_what_is_queued() {
        let pick = Operation::CherryPick {
            commit: commit("d90e123", "Add parser", &[]),
            remaining: 2,
        };
        assert_eq!(
            title(&ongoing(pick, &[])),
            "Cherry-pick d90e123 Add parser \u{b7} 2 more"
        );
        let revert = Operation::Revert {
            commit: commit("ab12c34", "Add lexer", &[]),
            remaining: 0,
        };
        assert_eq!(title(&ongoing(revert, &[])), "Revert ab12c34 Add lexer");
        let apply = Operation::Apply {
            subject: Some("Add parser".to_string()),
            step: Some((1, 3)),
        };
        assert_eq!(
            title(&ongoing(apply, &[])),
            "Apply patch \u{201c}Add parser\u{201d} \u{b7} patch 1 of 3"
        );
        let apply = Operation::Apply {
            subject: None,
            step: None,
        };
        assert_eq!(title(&ongoing(apply, &[])), "Apply a patch");
    }

    #[test]
    fn a_bisect_names_its_marks() {
        let bisect = Operation::Bisect {
            started_from: Some("main".to_string()),
            good: 3,
            bad: Some(commit("d90e123", "Add parser", &[])),
        };
        assert_eq!(
            title(&ongoing(bisect, &[])),
            "Bisect \u{b7} 3 good \u{b7} d90e123 Add parser bad \u{b7} started from main"
        );
        let bisect = Operation::Bisect {
            started_from: None,
            good: 0,
            bad: None,
        };
        assert_eq!(title(&ongoing(bisect, &[])), "Bisect \u{b7} 0 good");
    }

    fn suspect() -> BisectCommit {
        BisectCommit {
            oid: CommitHash("d90e123".repeat(5)),
            short: "d90e123".to_string(),
            subject: "Add parser".to_string(),
        }
    }

    fn bisect_state() -> BisectState {
        BisectState {
            running: true,
            started_from: Some("main".to_string()),
            good: vec![],
            bad: vec![],
            skipped: vec![],
            step: None,
            candidates: vec![],
            candidates_total: 0,
            candidates_known: true,
            first_bad: None,
            ambiguous: false,
        }
    }

    #[test]
    fn the_bisect_hint_names_what_is_left() {
        assert_eq!(bisect_hint(&bisect_state()), "no commit left to test");
        let mut state = bisect_state();
        state.candidates_total = 1;
        assert_eq!(bisect_hint(&state), "1 commit left to test");
        state.candidates_total = 7;
        assert_eq!(bisect_hint(&state), "7 commits left to test");
        let mut state = bisect_state();
        state.candidates_known = false;
        assert_eq!(
            bisect_hint(&state),
            "mark a commit good and one bad to narrow the search"
        );
        let mut state = bisect_state();
        state.ambiguous = true;
        state.candidates = vec![suspect()];
        assert_eq!(
            bisect_hint(&state),
            "only skipped commits are left to test (1); Git cannot name the first bad commit"
        );
        let mut state = bisect_state();
        state.first_bad = Some(suspect());
        assert_eq!(
            bisect_hint(&state),
            "d90e123 Add parser is the first bad commit"
        );
    }

    #[test]
    fn hints_name_the_count_and_the_state() {
        assert_eq!(continue_hint(1), "mark it resolved to continue");
        assert_eq!(continue_hint(2), "mark them resolved to continue");
        assert_eq!(
            unmerged_title(1),
            "No operation in progress \u{b7} mark it resolved to commit or switch branches."
        );
        assert!(unmerged_title(3).contains("mark them resolved"));
        assert_eq!(
            unrecognised_title("rebase-merge without a onto"),
            "Git is in a state Pitui does not recognise (rebase-merge without a onto). Nothing \
             is written from here; finish the operation in a terminal, then refresh."
        );
        assert_eq!(position_label(0, 3), "1 / 3");
        assert_eq!(side_label("ours", ""), "ours");
        assert_eq!(side_label("theirs", "feature"), "theirs \u{b7} feature");
    }

    #[test]
    fn kinds_and_modes_read_as_words() {
        assert_eq!(mode_name("100644"), "file");
        assert_eq!(mode_name("100755"), "executable");
        assert_eq!(mode_name("120000"), "symlink");
        assert_eq!(mode_name("160000"), "submodule");
        assert_eq!(
            kind_sentence(ConflictKind::BothModified, false),
            "Both sides changed the file."
        );
        assert_eq!(
            kind_sentence(ConflictKind::DeletedByThem, true),
            "The other side deleted the file; our side changed it. Git calls a version of it \
             binary."
        );
        assert_eq!(
            kind_sentence(ConflictKind::AddedByBoth, false),
            "Both sides added the file."
        );
        assert_eq!(
            kind_sentence(ConflictKind::BothDeleted, false),
            "Both sides deleted the file."
        );
    }
}
