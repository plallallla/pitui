//! Local Changes pane: the working tree entries in the file column, grouped
//! by porcelain state, beside the patch of the selected one and the commit
//! pane under it. The header says what is listed and carries the actions that
//! write to Git, each drawn only while it has a file to act on. Under the
//! header sits the strip for an operation Git has in progress, and its
//! assistant takes the body while it is open.

use gpui::{ClickEvent, Context, Div, Stateful, Window, canvas, div, prelude::*, px};

use crate::blame_state::BlameSubject;
use crate::commit_pane;
use crate::details;
use crate::history_state::HistorySubject;
use crate::ignore_menu;
use crate::merge_view;
use crate::operation_bar;
use crate::patch_menu;
use crate::state::{ChangeGroup, Session};
use crate::theme;
use crate::viewer;
use crate::workspace::Workspace;

/// The header is as high as the 22px buttons it holds.
const HEADER_HEIGHT: f32 = 22.0;
/// Width of the Ignore menu that drops over the top right of the viewer.
const MENU_WIDTH: f32 = 240.0;

pub(crate) fn render_changes(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let listed = session.files();
    let body = div().flex_1().min_h(px(0.0)).relative().flex().flex_col();
    // The merge editor takes the whole body while it is open: the file it
    // edits is the one to look at, and nothing is committed meanwhile.
    let body = if session.merge_editor_open() {
        body.child(merge_view::render_merge_editor(view, session, cx))
    } else {
        let body = if listed.is_empty() {
            body.child(clean_message())
        } else {
            // Ignored files can be the only thing listed: the viewer still shows,
            // with a line saying that the working tree itself is clean.
            body.when(session.working_tree_count() == 0, |this| {
                this.child(
                    theme::hint("Working tree clean")
                        .flex_none()
                        .px_2()
                        .py_1p5(),
                )
            })
            .child(viewer::render_viewer(view, session, window, cx))
        };
        // The assistant takes the place of the viewer and the commit pane while
        // it is open: nothing is committed until every path is resolved.
        match operation_bar::render_conflict_assistant(session, cx) {
            Some(assistant) => body.child(assistant),
            None => body.child(commit_pane::render_commit_pane(view, session, window, cx)),
        }
    };
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::surface())
        .child(header(view, session, cx))
        .children(operation_bar::render_operation_bar(session, cx))
        .child(
            // The menu goes last, so it drops over the viewer instead of
            // pushing it down.
            body.when(session.ignore_open(), |this| {
                this.child(
                    ignore_menu::render_ignore_menu(view, session, window, cx)
                        .absolute()
                        .top(px(0.0))
                        .right(px(0.0))
                        .w(px(MENU_WIDTH)),
                )
            }),
        )
}

fn clean_message() -> Div {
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
}

fn header(view: &Workspace, session: &Session, cx: &Context<Workspace>) -> Div {
    let total = session.working_tree_count();
    let count = count_label(total, ignored_count(session));
    let marked = session.marked_count();
    let untracked = session.show_untracked();
    let ignored = session.show_ignored();
    let menu_open = session.ignore_open();
    let selected = session.selected_entry().map(|(_, entry)| entry);
    div()
        .flex_none()
        .h(px(HEADER_HEIGHT))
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
        .child(theme::hint(count).flex_none())
        .child(div().flex_1().min_w(px(0.0)))
        .child(toggle(
            "changes-untracked",
            "Untracked",
            untracked,
            cx.listener(move |view, _, _, cx| view.set_show_untracked(!untracked, cx)),
        ))
        .child(toggle(
            "changes-ignored",
            "Ignored",
            ignored,
            cx.listener(move |view, _, _, cx| view.set_show_ignored(!ignored, cx)),
        ))
        .children(session.has_unstaged().then(|| {
            details::small_button(
                "stage-all",
                "Stage All",
                cx.listener(|view, _, _, cx| view.stage_all(cx)),
            )
        }))
        .children(session.has_staged().then(|| {
            details::small_button(
                "unstage-all",
                "Unstage All",
                cx.listener(|view, _, _, cx| view.unstage_all(cx)),
            )
        }))
        // The pages the selected file can be followed through: its history
        // from HEAD, and the blame of the version HEAD holds — which a path
        // added, renamed or deleted has none of, so it offers the history alone.
        .children(selected.map(|entry| {
            let path = entry.path.clone();
            details::small_button(
                "history-selected",
                "History",
                cx.listener(move |view, _, _, cx| {
                    view.open_file_history(
                        HistorySubject::File {
                            path: path.clone(),
                            from: None,
                        },
                        cx,
                    )
                }),
            )
        }))
        .children(selected.filter(|entry| entry.blamable()).map(|entry| {
            let path = entry.path.clone();
            details::small_button(
                "blame-selected",
                "Blame",
                cx.listener(move |view, _, _, cx| {
                    view.open_blame(
                        BlameSubject {
                            path: path.clone(),
                            at: None,
                        },
                        cx,
                    )
                }),
            )
        }))
        .children(session.can_stage_selected().then(|| {
            details::small_button(
                "stage-selected",
                "Stage",
                cx.listener(|view, _, _, cx| view.stage_selected(cx)),
            )
        }))
        .children(session.can_unstage_selected().then(|| {
            details::small_button(
                "unstage-selected",
                "Unstage",
                cx.listener(|view, _, _, cx| view.unstage_selected(cx)),
            )
        }))
        .children(session.can_untrack_selected().then(|| {
            details::small_button(
                "untrack-selected",
                "Untrack",
                cx.listener(|view, _, _, cx| view.untrack_selected(cx)),
            )
        }))
        .children(session.can_stash_selected().then(|| {
            details::small_button(
                "stash-selected",
                "Stash\u{2026}",
                cx.listener(|view, _, window, cx| view.stash_selected(window, cx)),
            )
        }))
        // Discard asks first; the word is a danger's color because what it
        // throws away is only in the working tree.
        .children(session.can_discard_selected().then(|| {
            details::small_button(
                "discard-selected",
                "Discard\u{2026}",
                cx.listener(|view, _, _, cx| view.discard_files(cx)),
            )
            .text_color(theme::danger())
        }))
        .children(ignore_button(
            view,
            session.can_ignore_selected(),
            menu_open,
            cx,
        ))
        .child(patch_menu::patch_button(
            view,
            session.patch_menu_open(),
            cx,
        ))
        .children(session.write_in_flight().then(|| {
            theme::hint("Writing\u{2026}")
                .flex_none()
                .text_color(theme::warning())
        }))
        .children((marked > 0).then(|| theme::hint(format!("{marked} marked")).flex_none()))
        .children((marked > 0).then(|| {
            theme::tab_button(
                ("clear-marks", 0usize),
                "\u{00d7}",
                cx.listener(|view, _, _, cx| view.clear_marks(cx)),
            )
        }))
}

/// A header button that says whether it is on: the tick sits where the label
/// starts, and an off button is muted, so the two read as a pair of switches.
/// The status row of the commit pane uses the same switch for Amend and
/// Sign-off.
pub(crate) fn toggle(
    id: &'static str,
    label: &'static str,
    on: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    details::small_button(id, if on { "\u{2611}" } else { "\u{2610}" }, on_click)
        .gap_1()
        .when(!on, |this| this.text_color(theme::text_muted()))
        .child(label)
}

/// `Ignore ▾` while the menu is closed and `Ignore ▴` while it is open, over
/// the room the menu drops into. A canvas fills it, so the menu can tell a
/// press on its own button — which toggles it — from one anywhere else, which
/// closes it.
fn ignore_button(
    view: &Workspace,
    shown: bool,
    open: bool,
    cx: &Context<Workspace>,
) -> Option<Div> {
    if !shown {
        return None;
    }
    let bounds = view.ignore_button_bounds_cell();
    Some(
        div()
            .flex_none()
            .relative()
            .flex()
            .child(
                canvas(
                    move |painted, _window, _cx| bounds.set(Some(painted)),
                    |_, _, _window, _cx| {},
                )
                .absolute()
                .size_full(),
            )
            .child(details::small_button(
                "ignore-selected",
                if open {
                    "Ignore \u{25b4}"
                } else {
                    "Ignore \u{25be}"
                },
                cx.listener(|view, _, window, cx| view.toggle_ignore_menu(window, cx)),
            )),
    )
}

/// `N entries`, and how many ignored files are listed behind a dot when any
/// is: they are no part of the count, being nothing to do.
fn count_label(total: usize, ignored: usize) -> String {
    let entries = format!("{total} entr{}", if total == 1 { "y" } else { "ies" });
    if ignored == 0 {
        entries
    } else {
        format!("{entries} \u{b7} {ignored} ignored")
    }
}

/// How many of the listed entries are ignored files.
fn ignored_count(session: &Session) -> usize {
    session
        .files()
        .groups()
        .iter()
        .filter(|group| group.label == ChangeGroup::Ignored.label())
        .map(|group| group.entries.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::{count_label, ignored_count};
    use crate::file_tree::{FileEntry, FileGroup};
    use crate::state::{ChangeGroup, Session};
    use pitui_core::GitPath;
    use pitui_git::desktop::ChangeKind;

    #[test]
    fn one_entry_is_singular_and_ignored_files_follow_a_dot() {
        assert_eq!(count_label(1, 0), "1 entry");
        assert_eq!(count_label(2, 0), "2 entries");
        assert_eq!(count_label(0, 3), "0 entries \u{b7} 3 ignored");
    }

    #[test]
    fn only_the_ignored_section_is_counted() {
        let mut session = Session::initial(std::path::PathBuf::from("/repo"));
        session.files_mut().set_groups(vec![
            FileGroup {
                label: ChangeGroup::Unstaged.label().to_string(),
                entries: vec![entry("src/main.rs")],
            },
            FileGroup {
                label: ChangeGroup::Ignored.label().to_string(),
                entries: vec![entry("target/debug"), entry(".DS_Store")],
            },
        ]);
        assert_eq!(ignored_count(&session), 2);
    }

    fn entry(path: &str) -> FileEntry {
        FileEntry {
            path: GitPath::from(path),
            old_path: None,
            kind: ChangeKind::Modified,
        }
    }
}
