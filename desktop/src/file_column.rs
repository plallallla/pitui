//! The file column of the diff viewer: a strip that switches the arrangement
//! and the order, then the rows of the [`FileTree`] — section headers,
//! directory nodes and files — with the selected file highlighted.
//!
//! Clicking a file shows its patch; clicking a directory folds or unfolds it.
//! The rows come from the state layer, so this module only draws them.
//!
//! In the Local Changes pane the column also carries the write actions: every
//! file row has a checkbox that stages or unstages it alone, ⌘/Ctrl-click marks
//! a file for the next action, Shift-click marks a range, and Space stages or
//! unstages what is marked or selected.

use std::ops::Range;

use gpui::{
    ClickEvent, Context, Div, Modifiers, Stateful, Window, div, prelude::*, px, uniform_list,
};

use crate::details;
use crate::file_tree::{FileEntry, FileGroup, FileRow, FileSort, FileTree, FileView};
use crate::state::{Pane, Session};
use crate::text_input;
use crate::theme;
use crate::workspace::Workspace;

/// The column's width; Fork keeps it narrow so the patch gets the room.
pub(crate) const COLUMN_WIDTH: f32 = 260.0;
const STRIP_HEIGHT: f32 = 24.0;
const ROW_HEIGHT: f32 = 22.0;
/// Indent per directory level.
const INDENT: f32 = 14.0;
const DISCLOSURE_WIDTH: f32 = 14.0;

pub(crate) fn render_file_column(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let files_focus = view.files_focus();
    div()
        .flex_none()
        .w(px(COLUMN_WIDTH))
        .h_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_r_1()
        .border_color(theme::border())
        .track_focus(&files_focus)
        // Space stages and unstages here, and only here: the context is what
        // the binding in `crate::keys` names, so the quick look keeps the key
        // everywhere else.
        .when(session.pane() == Pane::Changes, |this| {
            this.key_context("FileColumn")
        })
        .child(strip(session, cx))
        .when(session.file_filter_open(), |this| {
            this.child(filter_field(view, session, window, cx))
        })
        .child(rows(view, cx))
}

/// The strip above the rows: how many files are listed, then the buttons
/// that cycle the arrangement, flip the order and open the filter field.
fn strip(session: &Session, cx: &Context<Workspace>) -> Div {
    let files = session.files();
    let visible = files
        .rows()
        .iter()
        .filter(|row| matches!(row, FileRow::File { .. }))
        .count();
    let hidden = files.hidden();
    div()
        .flex_none()
        .h(px(STRIP_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .border_b_1()
        .border_color(theme::border())
        .child(theme::caption("FILES"))
        .child(theme::caption(visible.to_string()))
        .children(
            (hidden > 0).then(|| {
                theme::caption(format!("{hidden} hidden")).text_color(theme::text_faint())
            }),
        )
        .child(div().flex_1().min_w(px(0.0)))
        .child(details::small_button(
            "file-filter",
            "Filter",
            cx.listener(|view, _, window, cx| view.open_file_filter(window, cx)),
        ))
        .child(details::small_button(
            "file-view",
            view_label(files.view()),
            cx.listener(|view, _, _, cx| view.cycle_file_view(cx)),
        ))
        .child(details::small_button(
            "file-sort",
            sort_label(files.sort()),
            cx.listener(|view, _, _, cx| view.toggle_file_sort(cx)),
        ))
}

/// The filter field under the strip while it is open, with a close button.
/// The keys typed narrow the column to the paths holding the query; Escape
/// or the × close it and list everything again.
fn filter_field(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let focus = view.file_filter_focus();
    let field = text_input::render_input(
        session.file_filter_input(),
        "Filter files",
        &focus,
        window,
        cx,
        |view: &mut Workspace,
         keystroke: &gpui::Keystroke,
         window: &mut Window,
         cx: &mut Context<Workspace>| view.file_filter_key(keystroke, window, cx),
    );
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .py_1()
        .border_b_1()
        .border_color(theme::border())
        .child(field)
        .child(theme::tab_button(
            "file-filter-close",
            "\u{00d7}",
            cx.listener(|view, _, window, cx| view.close_file_filter(window, cx)),
        ))
}

fn view_label(view: FileView) -> &'static str {
    match view {
        FileView::Tree => "Tree",
        FileView::List => "List",
        FileView::Combined => "Flat",
    }
}

fn sort_label(sort: FileSort) -> &'static str {
    match sort {
        FileSort::Path => "Path",
        FileSort::Status => "Status",
    }
}

fn rows(view: &Workspace, cx: &Context<Workspace>) -> Div {
    let scroll = view.file_scroll_handle();
    let count = view
        .session(cx)
        .map_or(0, |session| session.files().rows().len());
    div().flex_1().min_h(px(0.0)).relative().child(
        uniform_list(
            "file-column",
            count,
            cx.processor(move |view, range: Range<usize>, _window, cx| {
                let Some(session) = view.session(cx) else {
                    return Vec::new();
                };
                let files = session.files();
                let selected = session.file_row();
                let changes = session.pane() == Pane::Changes;
                let mut rows: Vec<Stateful<Div>> =
                    Vec::with_capacity(range.end.saturating_sub(range.start));
                for row in range {
                    let Some(item) = files.rows().get(row) else {
                        continue;
                    };
                    rows.push(column_row(
                        files,
                        row,
                        item,
                        selected == Some(row),
                        changes && session.is_row_marked(row),
                        changes,
                        cx,
                    ));
                }
                rows
            }),
        )
        .size_full()
        .track_scroll(&scroll),
    )
}

fn column_row(
    files: &FileTree,
    row: usize,
    item: &FileRow,
    selected: bool,
    marked: bool,
    changes: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let base = div()
        .id(row)
        .h(px(ROW_HEIGHT))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        // A marked row keeps its amber over the selection and the hover, so the
        // files the next write acts on stay tellable from the one on screen.
        .when(marked, |this| this.bg(theme::mark()))
        .when(!marked && selected, |this| this.bg(theme::selection()))
        .when(!marked && !selected, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
            click_row(view, event, row, changes, cx);
        }));
    match item {
        FileRow::Header { group } => header_row(base, files.groups().get(*group)),
        FileRow::Directory {
            path,
            depth,
            expanded,
            files: count,
        } => directory_row(base, path, *depth, *expanded, *count),
        FileRow::File {
            group,
            entry,
            depth,
        } => {
            // Only the working tree stages anything: the sections of a commit
            // or a comparison get no checkbox.
            let glyph = changes
                .then(|| files.groups().get(*group))
                .flatten()
                .and_then(|group| stage_glyph(&group.label));
            file_row(
                base,
                files
                    .groups()
                    .get(*group)
                    .and_then(|group| group.entries.get(*entry)),
                files.view(),
                *depth,
                glyph.map(|glyph| (glyph, row)),
                cx,
            )
        }
    }
}

/// What a click on `row` does. In the Local Changes pane the multi-select
/// modifier marks the file instead — the mark is what the next write acts on —
/// and Shift marks every file from the selected one to it; a plain click
/// selects the row everywhere, and is all the History pane knows.
fn click_row(
    view: &mut Workspace,
    event: &ClickEvent,
    row: usize,
    changes: bool,
    cx: &mut Context<Workspace>,
) {
    if changes {
        // The modifiers are read off the press, since a release can already be
        // unmodified.
        let modifiers = match event {
            ClickEvent::Mouse(click) => click.down.modifiers,
            _ => Modifiers::default(),
        };
        if mark_modifier(&modifiers) {
            view.toggle_file_mark(row, cx);
            return;
        }
        if modifiers.shift {
            view.extend_file_mark(row, cx);
            return;
        }
    }
    view.toggle_file_row(row, cx);
}

/// The modifier that marks a row: ⌘ on macOS, Ctrl elsewhere, like the paste
/// shortcut.
#[cfg(target_os = "macos")]
fn mark_modifier(modifiers: &Modifiers) -> bool {
    modifiers.platform
}

#[cfg(not(target_os = "macos"))]
fn mark_modifier(modifiers: &Modifiers) -> bool {
    modifiers.control
}

/// The checkbox a file row of the working tree shows: ticked while its section
/// is the staged one, empty in every other working-tree section, and nothing
/// for the sections of a commit or a comparison, which no write acts on.
fn stage_glyph(section: &str) -> Option<&'static str> {
    match section {
        "Staged" => Some("\u{2611}"),
        "Conflicted" | "Unstaged" | "Untracked" | "Ignored" => Some("\u{2610}"),
        _ => None,
    }
}

/// The checkbox itself: it takes the click alone, so staging a file never also
/// selects its row.
fn stage_box(glyph: &'static str, row: usize, cx: &Context<Workspace>) -> Stateful<Div> {
    div()
        .id(("stage-box", row))
        .flex_none()
        .w(px(DISCLOSURE_WIDTH))
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .cursor_pointer()
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            view.toggle_stage_row(row, cx);
        }))
        .child(glyph)
}

fn header_row(base: Stateful<Div>, group: Option<&FileGroup>) -> Stateful<Div> {
    let Some(group) = group else {
        return base;
    };
    base.bg(theme::panel())
        .border_t_1()
        .border_b_1()
        .border_color(theme::border())
        .gap_2()
        .child(theme::caption(group.label.to_uppercase()))
        .child(theme::caption(group.entries.len().to_string()))
}

fn directory_row(
    base: Stateful<Div>,
    path: &str,
    depth: usize,
    expanded: bool,
    files: usize,
) -> Stateful<Div> {
    let name = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path);
    base.cursor_pointer()
        .pl(px(INDENT * depth as f32))
        .child(
            div()
                .flex_none()
                .w(px(DISCLOSURE_WIDTH))
                .text_size(px(9.0))
                .text_color(theme::text_muted())
                .child(if expanded { "▾" } else { "▸" }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .text_color(theme::text())
                .child(name.to_string()),
        )
        // A folded directory shows how many files it hides.
        .children(
            (!expanded && files > 0)
                .then(|| theme::badge(files.to_string(), theme::text_muted(), theme::chip())),
        )
}

fn file_row(
    base: Stateful<Div>,
    entry: Option<&FileEntry>,
    view: FileView,
    depth: usize,
    stage: Option<(&'static str, usize)>,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let Some(entry) = entry else {
        return base;
    };
    let path = entry.path.as_str();
    // The tree names the file, since the directories above it are the path;
    // the flat arrangements spell the path out.
    let name = if view == FileView::Tree {
        path.rsplit('/').next().unwrap_or(path)
    } else {
        path
    };
    let label = match (&entry.old_path, view) {
        (Some(old), FileView::Tree) => format!(
            "{} → {}",
            old.as_str().rsplit('/').next().unwrap_or(old.as_str()),
            name
        ),
        (Some(old), _) => format!("{} → {}", old.as_str(), name),
        (None, _) => name.to_string(),
    };
    // The checkbox sits in the room the disclosure arrow of a directory row
    // takes, so the badges of every arrangement still line up.
    let room = if stage.is_some() {
        0.0
    } else {
        DISCLOSURE_WIDTH
    };
    base.cursor_pointer()
        .pl(px(INDENT * depth as f32 + room))
        .children(stage.map(|(glyph, row)| stage_box(glyph, row, cx)))
        .child(theme::badge(
            entry.kind.letter().to_string(),
            details::status_color(entry.kind),
            theme::chip(),
        ))
        .child(div().flex_none().w(px(6.0)))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .text_color(theme::text())
                .child(label),
        )
}

#[cfg(test)]
mod tests {
    use super::stage_glyph;
    use crate::state::ChangeGroup;

    #[test]
    fn staged_is_the_only_ticked_section() {
        assert_eq!(stage_glyph(ChangeGroup::Staged.label()), Some("\u{2611}"));
    }

    #[test]
    fn every_other_working_tree_section_is_empty_but_shown() {
        for group in [
            ChangeGroup::Conflicted,
            ChangeGroup::Unstaged,
            ChangeGroup::Untracked,
            ChangeGroup::Ignored,
        ] {
            assert_eq!(stage_glyph(group.label()), Some("\u{2610}"));
        }
    }

    #[test]
    fn the_sections_of_a_commit_have_no_checkbox() {
        assert_eq!(stage_glyph("vs abc1234"), None);
        assert_eq!(stage_glyph(""), None);
    }
}
