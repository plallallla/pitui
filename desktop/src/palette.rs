//! The quick-launch palette and the branch picker: the items the root lists,
//! the overlay they draw in and the highlighted matches.
//!
//! [`QuickLaunch`] ranks the items and keeps the selection; this module names
//! what the items stand for — the `keys.rs` actions, the repositories of the
//! book, the branches of the open repository — and draws the panel. The
//! palette is an overlay, not a window: it covers the workspace, closes on a
//! press outside the panel, and leaves every global shortcut acting, since
//! only the keys its field takes are consumed inside it.

use std::path::Path;

use gpui::{AnyElement, App, Context, Div, Hsla, Stateful, Window, div, prelude::*, px, rgb};
use pitui_core::{Branch, BranchKind};

use crate::app_state::AppState;
use crate::config::Entry;
use crate::fuzzy;
use crate::quick_launch::{LaunchId, LaunchItem, QuickLaunch, Step};
use crate::search_state;
use crate::state::{self, Session};
use crate::tabs::WindowId;
use crate::text_input;
use crate::theme;
use crate::workspace::Workspace;

/// The actions the palette lists, in order: the name of the `keys.rs` action
/// the view dispatches, its label and the line under it. "Quick Launch" is
/// not among them, since choosing it would only open the palette again, and
/// "Quit" closes the list as it closes the app.
pub(crate) const ACTIONS: &[(&str, &str, &str)] = &[
    (
        "OpenRepository",
        "Open Repository…",
        "Browse for a repository folder",
    ),
    ("NewTab", "New Tab", "A second tab in this window"),
    ("NewWindow", "New Window", "An empty window"),
    ("CloseTab", "Close Tab", "Close the active tab"),
    ("ReopenTab", "Reopen Closed Tab", "The tab closed last"),
    ("Refresh", "Refresh", "Read the repository again"),
    ("Fetch", "Fetch", "Fetch the remote of the current branch"),
    (
        "FetchAll",
        "Fetch All Remotes",
        "Every remote, and prune stale tracking refs",
    ),
    (
        "Pull",
        "Pull…",
        "Fetch and integrate the upstream of the current branch",
    ),
    (
        "Push",
        "Push…",
        "Branches and tags to a remote, with what Git would do first",
    ),
    (
        "Merge",
        "Merge…",
        "Merge a branch, tag or commit into the current branch",
    ),
    (
        "Rebase",
        "Rebase…",
        "Rebase the current branch onto a branch, tag or commit",
    ),
    (
        "CherryPick",
        "Cherry-pick…",
        "Cherry-pick the selected commits onto the current branch",
    ),
    (
        "Revert",
        "Revert…",
        "Revert the selected commits with new commits",
    ),
    (
        "Reset",
        "Reset…",
        "Reset the current branch to the selected commit",
    ),
    (
        "InteractiveRebase",
        "Interactive Rebase from Here…",
        "Replay the commits after the selected one, edited first",
    ),
    (
        "BisectStart",
        "Start Bisect Here",
        "Mark the selected commit bad and let Git pick what to test",
    ),
    (
        "BisectGood",
        "Mark Good",
        "The selected commit works, so the bisect goes older",
    ),
    (
        "BisectBad",
        "Mark Bad",
        "The selected commit fails, so the bisect goes newer",
    ),
    (
        "BisectSkip",
        "Mark Skipped",
        "Leave the selected commit out of the bisect",
    ),
    (
        "ToggleReflog",
        "Reflog of HEAD",
        "Show where HEAD has been, with the commits no ref holds",
    ),
    (
        "Clone",
        "Clone Repository…",
        "Clone a URL into a new directory",
    ),
    (
        "ShowRemotes",
        "Remotes…",
        "Add, edit, rename or remove remotes",
    ),
    ("ShowActivity", "Activity", "Show or hide the activity list"),
    ("AllCommits", "All Commits", "Show the history"),
    ("LocalChanges", "Local Changes", "Show the working tree"),
    (
        "ShowConflicts",
        "Conflicts…",
        "The unmerged paths of the operation in progress",
    ),
    ("ShowSearch", "Search Commits", "Search the history"),
    (
        "ShowStats",
        "Show Statistics",
        "Commits by author, weekday, hour and directory",
    ),
    (
        "ToggleDetails",
        "Toggle Details",
        "Show or hide the details",
    ),
    ("Find", "Find", "Find in the patch"),
    (
        "OpenManager",
        "Repository Manager",
        "Open the repository manager",
    ),
    (
        "OpenReviewWindow",
        "Review Window",
        "The selected commit in a window",
    ),
    ("CycleLayout", "Cycle Layout", "Auto, vertical, horizontal"),
    ("PreviousTab", "Previous Tab", "The tab to the left"),
    ("NextTab", "Next Tab", "The tab to the right"),
    ("GoBack", "Go Back", "Where the selection was"),
    ("GoForward", "Go Forward", "Undo the last go back"),
    ("CopyOid", "Copy OID", "The selected commit's id"),
    (
        "CopySubject",
        "Copy Subject",
        "The selected commit's subject",
    ),
    (
        "CopyMessage",
        "Copy Message",
        "The selected commit's message",
    ),
    ("CopyAuthor", "Copy Author", "The selected commit's author"),
    (
        "ExportPatch",
        "Export Patch",
        "Copy or save a patch of what is on screen",
    ),
    ("ApplyPatch", "Apply Patch…", "Choose a patch file to apply"),
    ("QuickBranch", "Checkout Branch…", "Switch to a branch"),
    (
        "NewBranch",
        "New Branch…",
        "From the selected commit or HEAD",
    ),
    ("NewTag", "New Tag…", "At the selected commit or HEAD"),
    ("Quit", "Quit", "Close every window"),
];

/// How tall the ranked list may grow before it scrolls.
const LIST_HEIGHT: f32 = 360.0;
/// The panel's width; the query field and the rows share it.
const PANEL_WIDTH: f32 = 560.0;
/// How far the panel hangs under the top of the window.
const PANEL_TOP: f32 = 72.0;

/// The palette while it is open: the model, and nothing else — where the
/// focus was before is the workspace's to remember.
pub(crate) struct Palette {
    launch: QuickLaunch,
}

impl Palette {
    pub(crate) fn open(items: Vec<LaunchItem>) -> Self {
        Self {
            launch: QuickLaunch::open(items),
        }
    }

    pub(crate) fn launch(&self) -> &QuickLaunch {
        &self.launch
    }

    pub(crate) fn launch_mut(&mut self) -> &mut QuickLaunch {
        &mut self.launch
    }
}

/// One item per action of [`ACTIONS`], with the keys it is bound to on this
/// platform. "Reopen Closed Tab" is offered only while a closed tab waits in
/// some window, "Conflicts…" only while unmerged paths wait, the merge and
/// rebase dialogs only with a repository open and no operation in progress,
/// and the cherry-pick, the revert, the reset, the interactive rebase and
/// the bisect start only then too, with a commit of the history selected —
/// the interactive rebase not on the commit HEAD is, which has nothing after
/// it; the bisect marks only while a bisect runs, on a selected commit: an
/// action that would do nothing is not listed.
pub(crate) fn action_items(app: &AppState, window: WindowId) -> Vec<LaunchItem> {
    let session = app.session(window);
    let conflicts = session.is_some_and(|session| session.conflict_rows() > 0);
    let idle = session
        .is_some_and(|session| session.ongoing().is_none() && session.conflicts().is_empty());
    let bisecting = session.is_some_and(|session| session.bisect().is_some());
    let on_commit =
        session.is_some_and(|session| session.selected_oid().is_some() && !session.reflog_open());
    let below_head = session.is_some_and(|session| {
        session
            .selected_oid()
            .zip(session.head_oid())
            .is_some_and(|(selected, head)| selected != head)
    });
    ACTIONS
        .iter()
        .filter(|(name, ..)| *name != "ReopenTab" || app.can_reopen())
        .filter(|(name, ..)| *name != "ShowConflicts" || conflicts)
        .filter(|(name, ..)| {
            !matches!(
                *name,
                "Merge"
                    | "Rebase"
                    | "CherryPick"
                    | "Revert"
                    | "Reset"
                    | "InteractiveRebase"
                    | "BisectStart"
            ) || idle
        })
        .filter(|(name, ..)| {
            !matches!(
                *name,
                "CherryPick" | "Revert" | "Reset" | "InteractiveRebase" | "BisectStart"
            ) || on_commit
        })
        .filter(|(name, ..)| *name != "InteractiveRebase" || below_head)
        .filter(|(name, ..)| {
            !matches!(*name, "BisectGood" | "BisectBad" | "BisectSkip") || (bisecting && on_commit)
        })
        .map(|(name, label, detail)| LaunchItem {
            id: LaunchId::Action(name),
            label: (*label).to_owned(),
            detail: (*detail).to_owned(),
            category: "Action",
            shortcut: crate::keys::shortcut(name),
        })
        .collect()
}

/// The repositories of the book, most recently opened first, so the one the
/// user was in yesterday is a keystroke away. The alias is the label when
/// there is one; the path is matched through the detail.
pub(crate) fn repository_items(app: &AppState, cx: &App) -> Vec<LaunchItem> {
    let book = app.manager().read(cx).book();
    book.recent(book.len())
        .into_iter()
        .map(repository_item)
        .collect()
}

fn repository_item(entry: &Entry) -> LaunchItem {
    LaunchItem {
        id: LaunchId::Repository(entry.path().to_path_buf()),
        label: repository_label(entry.alias(), entry.path()),
        detail: repository_detail(entry.path()),
        category: "Repository",
        shortcut: None,
    }
}

/// The branches of the open repository as the picker lists them: local ones
/// first, the current one before the others, then the remote ones — each in
/// the order Git reported them.
pub(crate) fn branch_items(session: &Session) -> Vec<LaunchItem> {
    let mut branches: Vec<&Branch> = session.branches().iter().collect();
    branches.sort_by_key(|branch| (branch.kind != BranchKind::Local, !branch.is_current));
    branches
        .into_iter()
        .map(|branch| LaunchItem {
            id: LaunchId::Branch(branch.full_ref.clone()),
            label: branch.name.0.clone(),
            detail: if branch.is_current {
                "current branch".to_owned()
            } else {
                branch.subject.clone()
            },
            category: match branch.kind {
                BranchKind::Local => "Branch",
                BranchKind::Remote => "Remote",
            },
            shortcut: None,
        })
        .collect()
}

/// The name a repository goes by: its alias when it has one, else the name
/// of its folder.
fn repository_label(alias: Option<&str>, path: &Path) -> String {
    alias
        .filter(|alias| !alias.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| state::repository_name(path))
}

/// The line under a repository: the folder it sits in, or the whole path
/// when there is no parent to show.
fn repository_detail(path: &Path) -> String {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(state::display_path)
        .unwrap_or_else(|| state::display_path(path))
}

/// Which text of the item the match ranges belong to — the label when the
/// query reaches it, else the detail, else the category — the order
/// `quick_launch` ranks by, so the highlight lands on the text that matched.
fn matched_text<'a>(query: &str, item: &'a LaunchItem) -> &'a str {
    if fuzzy::matches(query, &item.label).is_some() {
        &item.label
    } else if fuzzy::matches(query, &item.detail).is_some() {
        &item.detail
    } else {
        item.category
    }
}

/// The line over the query: what the step asks for, or how many items the
/// query leaves.
fn caption(query: &str, shown: usize, step: &Step) -> String {
    match step {
        Step::Parameter { title, .. } => title.clone(),
        Step::Root if query.trim().is_empty() => "Actions and repositories".to_owned(),
        Step::Root => {
            let plural = if shown == 1 { "" } else { "es" };
            format!("{shown} match{plural}")
        }
    }
}

/// The panel over a dimmed workspace. A press anywhere outside it closes it;
/// the rows are picked with the mouse, everything else is the field's.
pub(crate) fn render_palette(
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> AnyElement {
    let Some(launch) = view.palette().map(Palette::launch) else {
        return div().into_any_element();
    };
    let focus = view.palette_focus();
    let field = text_input::render_input(
        launch.input(),
        "Type a command or a repository…",
        &focus,
        window,
        cx,
        |view: &mut Workspace,
         keystroke: &gpui::Keystroke,
         window: &mut Window,
         cx: &mut Context<Workspace>| view.palette_key(keystroke, window, cx),
    );
    let query = launch.query().to_owned();
    let selected = launch.selected();
    let rows: Vec<AnyElement> = launch
        .ranked()
        .iter()
        .enumerate()
        .filter_map(|(position, index)| {
            let item = launch.items().get(*index)?;
            let matched = launch.matched(position);
            Some(
                row(
                    position,
                    item,
                    matched_text(&query, item),
                    matched.as_ref().map(|matched| matched.ranges.as_slice()),
                    position == selected,
                    cx,
                )
                .into_any_element(),
            )
        })
        .collect();
    let count = launch.ranked().len();
    let step = launch.step().clone();
    div()
        .key_context("Palette")
        .absolute()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .pt(px(PANEL_TOP))
        // The dimming is part of the overlay, so a press on it is a press
        // outside the panel and closes the palette.
        .bg(rgb(0x1d1d1f).alpha(0.35))
        .child(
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
                .on_mouse_down_out(cx.listener(|view, _: &gpui::MouseDownEvent, window, cx| {
                    view.close_palette(window, cx)
                }))
                .child(
                    div()
                        .flex_none()
                        .px_3()
                        .pt_2()
                        .pb_1()
                        .child(theme::caption(caption(&query, count, &step))),
                )
                .child(div().flex_none().px_3().pb_2().child(field))
                .child(divider())
                .child(
                    div()
                        .id("palette-list")
                        .flex_none()
                        .max_h(px(LIST_HEIGHT))
                        .overflow_y_scroll()
                        .p_1()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .children(rows),
                )
                .child(divider())
                .child(
                    div()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .child(theme::hint("↑↓ choose · ⏎ run · esc back")),
                ),
        )
        .into_any_element()
}

fn divider() -> Div {
    div().flex_none().w_full().h(px(1.0)).bg(theme::border())
}

/// One ranked item: the category badge, the label with the match coloured,
/// the detail muted and the shortcut as a badge on the right. A click runs
/// the item under the pointer, selected or not.
fn row(
    position: usize,
    item: &LaunchItem,
    matched_on: &str,
    ranges: Option<&[(usize, usize)]>,
    selected: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let on_label = matched_on == item.label;
    let on_detail = matched_on == item.detail;
    div()
        .id(("palette-row", position))
        .h(px(30.0))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_2()
        .rounded(px(4.0))
        .when(selected, |this| this.bg(theme::selection()))
        .cursor_pointer()
        .on_click(cx.listener(move |view, _, window, cx| view.choose_launch(position, window, cx)))
        .child(badge(
            item.category,
            ranges.filter(|_| !on_label && !on_detail),
        ))
        .child(label(&item.label, ranges.filter(|_| on_label)))
        .children(
            (!item.detail.is_empty())
                .then(|| detail_line(&item.detail, ranges.filter(|_| on_detail))),
        )
        .children(
            item.shortcut
                .as_ref()
                .map(|shortcut| theme::badge(shortcut.clone(), theme::text_muted(), theme::chip())),
        )
}

/// The category badge, with its match coloured when the category is what the
/// query reached.
fn badge(text: &str, ranges: Option<&[(usize, usize)]>) -> Div {
    theme::badge("", theme::text_muted(), theme::chip())
        .flex()
        .flex_row()
        .children(matched_pieces(text, ranges, theme::text_muted()))
}

fn label(text: &str, ranges: Option<&[(usize, usize)]>) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex()
        .flex_row()
        .text_size(px(12.5))
        .line_height(px(16.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .children(matched_pieces(text, ranges, theme::text()))
}

fn detail_line(text: &str, ranges: Option<&[(usize, usize)]>) -> Div {
    div()
        .flex_none()
        .max_w(px(220.0))
        .overflow_hidden()
        .flex()
        .flex_row()
        .text_size(px(10.5))
        .line_height(px(14.0))
        .children(matched_pieces(text, ranges, theme::text_faint()))
}

/// `text` as spans: the matched pieces in the accent, the rest in `plain`.
fn matched_pieces(text: &str, ranges: Option<&[(usize, usize)]>, plain: Hsla) -> Vec<AnyElement> {
    search_state::pieces(text, ranges.unwrap_or(&[]))
        .into_iter()
        .map(|(piece, hit)| {
            div()
                .text_color(if hit { theme::accent() } else { plain })
                .child(piece)
                .into_any_element()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, detail: &str, category: &'static str) -> LaunchItem {
        LaunchItem {
            id: LaunchId::Action("NewTab"),
            label: label.to_owned(),
            detail: detail.to_owned(),
            category,
            shortcut: None,
        }
    }

    #[test]
    fn the_actions_are_listed_once_each_and_quit_closes_the_list() {
        let names: Vec<&str> = ACTIONS.iter().map(|(name, ..)| *name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "an action is listed twice");
        assert_eq!(names.last(), Some(&"Quit"));
        assert!(
            !names.contains(&"QuickLaunch"),
            "the palette is not an item of its own"
        );
        // The dialogs arrived with the merge package; both are filtered out
        // while an operation is in progress.
        assert!(names.contains(&"Merge"), "the merge dialog is listed");
        assert!(names.contains(&"Rebase"), "the rebase dialog is listed");
        // The bisect marks are listed only while a bisect runs, but they are
        // among the actions, so the keys name them.
        for name in ["BisectStart", "BisectGood", "BisectBad", "BisectSkip"] {
            assert!(names.contains(&name), "{name} is listed");
        }
    }

    #[test]
    fn a_repository_goes_by_its_alias_else_by_its_folder() {
        assert_eq!(
            repository_label(Some("kit"), Path::new("/Users/peng/repo/src/team/kit")),
            "kit"
        );
        assert_eq!(
            repository_label(Some("  "), Path::new("/Users/peng/repo/pitui")),
            "pitui"
        );
        assert_eq!(repository_label(None, Path::new("/repo/仓库")), "仓库");
        assert_eq!(repository_label(None, Path::new("/")), "/");
    }

    #[test]
    fn a_repository_detail_is_its_folder_else_its_whole_path() {
        assert_eq!(
            repository_detail(Path::new("/Users/peng/repo/pitui")),
            "/Users/peng/repo"
        );
        assert_eq!(repository_detail(Path::new("/repo")), "/");
        assert_eq!(repository_detail(Path::new("pitui")), "pitui");
    }

    #[test]
    fn the_match_lands_on_the_text_the_query_reached() {
        let entry = item("kit", "/repo/desktop/src/kit", "Repository");
        assert_eq!(matched_text("kit", &entry), "kit");
        assert_eq!(matched_text("desk", &entry), "/repo/desktop/src/kit");
        // The path holds no `y`, so only the category can have matched.
        assert_eq!(matched_text("repository", &entry), "Repository");
    }

    #[test]
    fn the_caption_names_the_step_or_counts_the_matches() {
        assert_eq!(caption("", 24, &Step::Root), "Actions and repositories");
        assert_eq!(caption("kit", 1, &Step::Root), "1 match");
        assert_eq!(caption("e", 12, &Step::Root), "12 matches");
        assert_eq!(
            caption(
                "",
                3,
                &Step::Parameter {
                    action: "QuickBranch",
                    title: "Branch".to_owned()
                }
            ),
            "Branch"
        );
    }
}
