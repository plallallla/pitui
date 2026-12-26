//! The File History page: the commits that touched one file, one directory or
//! a range of lines of one file, listed in place of the commit list with the
//! details of the selected commit below.
//!
//! [`HistoryState`] owns the subject, the read in flight and the rows; this
//! module only draws them. The subject never names a revision — the state
//! layer turns it into the call `pitui_git` runs — and a ⌘/Ctrl-click picks
//! the ends of a comparison the way the history pane does, the rows then
//! carrying the `◀`/`▶` that mark the two ends.

use std::ops::Range;
use std::time::SystemTime;

use gpui::{
    AnyElement, ClickEvent, Context, Div, FontWeight, Hsla, Stateful, Window, canvas, div,
    prelude::*, px, uniform_list,
};
use pitui_core::CommitHash;

use crate::details;
use crate::history_state::{HISTORY_LIMIT, HistoryRow, HistoryState, HistorySubject};
use crate::state::{self, Session};
use crate::theme;
use crate::workspace::Workspace;

/// Width of the column that says what the commit did to the subject: the two
/// names of a rename, a directory's file count, the hunks of a line history.
const COLUMN_DETAIL: f32 = 150.0;
/// Width of the cell that carries the status letter, badge included.
const COLUMN_LETTER: f32 = 20.0;
const COLUMN_AUTHOR: f32 = 140.0;
const COLUMN_DATE: f32 = 104.0;
const COLUMN_OID: f32 = 80.0;
/// Trailing column that names the ends of a comparison, wide enough for
/// `▶ target` at the badge's 10px.
const COLUMN_END: f32 = 56.0;
/// Height of the strip that names the page and, while one is picked, its
/// comparison.
const HEADER_HEIGHT: f32 = 32.0;
/// The monospace family of the object id and the status letter: Menlo on
/// macOS, Consolas elsewhere.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};

pub(crate) fn render_history_page(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let history = session.file_history();
    let body: AnyElement = if history.rows().is_empty() {
        message_state(empty_message(history)).into_any_element()
    } else {
        split(view, session, window, cx)
    };
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::surface())
        .child(header(session, cx))
        .children(history.failure().map(failure_strip))
        .children(status_line(history).map(|line| strip(theme::hint(line))))
        .child(body)
}

// --- the labels -----------------------------------------------------------

/// The subject as the status line names it: `src/a.rs`, `docs/` or
/// `lines 12–30 of src/a.rs` — the title without its `History of ` lead.
fn subject_phrase(subject: &HistorySubject) -> String {
    let title = subject.title();
    title
        .strip_prefix("History of ")
        .unwrap_or(&title)
        .to_owned()
}

/// `from <short oid>` when the walk starts below `HEAD`.
fn from_label(from: &CommitHash) -> String {
    format!("from {}", from.short())
}

/// `Compare <one> … <other>` of the two rows picked; [`HistoryState::picked`]
/// hands them out oldest first.
fn compare_label(picked: &[&HistoryRow; 2]) -> String {
    format!("Compare {} \u{2026} {}", picked[0].short, picked[1].short)
}

/// The line under the header: what Git is reading, or what landed — how many
/// commits touched the subject, and a notice when Git had more than the limit.
/// A failure says nothing here; the strip above the list names it in Git's
/// words.
fn status_line(history: &HistoryState) -> Option<String> {
    let subject = history.subject()?;
    let phrase = subject_phrase(subject);
    if history.running().is_some() {
        return Some(format!("Reading the history of {phrase}\u{2026}"));
    }
    if history.failure().is_some() {
        return None;
    }
    let count = history.rows().len();
    let mut line = format!(
        "{count} commit{} touched {phrase}",
        if count == 1 { "" } else { "s" }
    );
    if history.has_more() {
        line.push_str(&format!(
            " \u{00b7} Git had more than {HISTORY_LIMIT}; narrow the range."
        ));
    }
    Some(line)
}

/// The one line the body carries while no row is on it: what Git is reading,
/// its words on why nothing landed, or the subject nothing touched.
fn empty_message(history: &HistoryState) -> String {
    let phrase = history
        .subject()
        .map(subject_phrase)
        .unwrap_or_else(|| "the path".to_owned());
    if history.running().is_some() {
        return format!("Reading the history of {phrase}\u{2026}");
    }
    if let Some(failure) = history.failure() {
        return failure.to_owned();
    }
    format!("No commit touched {phrase} in this range.")
}

// --- the header -----------------------------------------------------------

/// The strip over the list: what the page is about, where the walk starts,
/// the comparison's ends with the buttons that trade or drop them, and the ×
/// that closes the page.
fn header(session: &Session, cx: &Context<Workspace>) -> Div {
    let history = session.file_history();
    let subject = history.subject();
    div()
        .flex_none()
        .h(px(HEADER_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_2()
        .border_b_1()
        .border_color(theme::border())
        .children(subject.map(|subject| {
            div()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .line_height(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(subject.title())
        }))
        .children(
            subject
                .and_then(HistorySubject::from)
                .map(|from| theme::hint(from_label(from))),
        )
        .children(history.picked().map(|picked| compare_controls(&picked, cx)))
        .child(div().flex_1().min_w(px(0.0)))
        .child(theme::tab_button(
            "history-page-close",
            "\u{00d7}",
            cx.listener(|view: &mut Workspace, _, window, cx| view.close_page(window, cx)),
        ))
}

/// The label of the comparison picked, with the buttons that trade or drop its
/// ends.
fn compare_controls(picked: &[&HistoryRow; 2], cx: &Context<Workspace>) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(theme::hint(compare_label(picked)))
        .child(details::small_button(
            "history-swap-ends",
            "Swap",
            cx.listener(|view: &mut Workspace, _, _, cx| view.swap_history_ends(cx)),
        ))
        .child(details::small_button(
            "history-clear-compare",
            "Clear",
            cx.listener(|view: &mut Workspace, _, _, cx| view.clear_history_compare(cx)),
        ))
}

// --- the body -------------------------------------------------------------

/// The list of rows, and below it the details while they have their place.
/// The list tracks the focus the arrow keys need, the one the page opens with.
fn split(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> AnyElement {
    let open = session.details_open();
    let ratio = session.details_ratio() as f32;
    let split_bounds = view.split_bounds_cell();
    let list = div()
        .relative()
        .flex()
        .flex_col()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .map(|this| {
            if open {
                this.flex_grow(ratio).flex_shrink(0.0).flex_basis(px(0.0))
            } else {
                this.flex_1()
            }
        })
        .child(results(view, session, cx));
    div()
        .relative()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex()
        .flex_col()
        // Fills the container without taking space, so its bounds are the
        // container's: the splitter drag measures against them.
        .child(
            canvas(
                move |bounds, _window, _cx| split_bounds.set(Some(bounds)),
                |_, _, _window, _cx| {},
            )
            .absolute()
            .size_full(),
        )
        .child(list)
        .when(open, |this| {
            this.child(details::render_divider(view, true, cx)).child(
                div()
                    .flex()
                    .flex_col()
                    .min_h(px(0.0))
                    .min_w(px(0.0))
                    .flex_grow(1.0 - ratio)
                    .flex_shrink(0.0)
                    .flex_basis(px(0.0))
                    .child(details::render_details(view, window, cx)),
            )
        })
        .into_any_element()
}

fn results(view: &Workspace, session: &Session, cx: &Context<Workspace>) -> Div {
    let scroll = view.history_scroll_handle();
    let count = session.file_history().rows().len();
    div()
        .track_focus(&view.results_focus())
        .flex_1()
        .min_h(px(0.0))
        .relative()
        .child(
            uniform_list(
                "file-history",
                count,
                cx.processor(move |view, range: Range<usize>, _window, cx| {
                    let Some(session) = view.session(cx) else {
                        return Vec::new();
                    };
                    let history = session.file_history();
                    let selected = history.selected();
                    let head = session.head_oid();
                    let user = session.user_email();
                    let ends = history.compare_ends();
                    let facts = |position: usize, row: &HistoryRow| RowFacts {
                        selected: selected == Some(position),
                        is_head: head.is_some_and(|oid| oid == &row.oid),
                        own: user.is_some_and(|email| row.author_email.eq_ignore_ascii_case(email)),
                        end: end_role(history, position),
                    };
                    let mut rows: Vec<Stateful<Div>> =
                        Vec::with_capacity(range.end.saturating_sub(range.start));
                    for position in range {
                        let Some(row) = history.rows().get(position) else {
                            continue;
                        };
                        rows.push(row_div(
                            position,
                            row,
                            facts(position, row),
                            ends.is_some(),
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

/// Which end of the comparison a row is, if any.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    None,
    Base,
    Target,
}

/// Which end of the comparison row `position` is, if any; the pair is only
/// unfolded to tell the two apart.
fn end_role(history: &HistoryState, position: usize) -> End {
    if !history.is_compare_end(position) {
        return End::None;
    }
    match history.compare_ends() {
        Some((base, _)) if base == position => End::Base,
        _ => End::Target,
    }
}

/// What the frame knows of one row before it is drawn: whether it is selected,
/// whether `HEAD` names its commit, whether the user wrote it, and which end
/// of the comparison it is, if any.
#[derive(Clone, Copy)]
struct RowFacts {
    selected: bool,
    is_head: bool,
    own: bool,
    end: End,
}

/// One row: the subject, what the commit did to the subject, its status
/// letter, the author, the date and the id — the history list's columns
/// without the graph, at the height the search page's rows keep. An end of the
/// comparison keeps its tint while it is compared, so both ends stay findable
/// while the other one is picked.
fn row_div(
    position: usize,
    row: &HistoryRow,
    facts: RowFacts,
    comparing: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let RowFacts {
        selected,
        is_head,
        own,
        end,
    } = facts;
    div()
        .id(position)
        .h(px(theme::ROW_HEIGHT))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        .when(selected, |this| this.bg(theme::selection()))
        .when(!selected && end != End::None, |this| {
            this.bg(theme::accent_soft())
        })
        .when(!selected && end == End::None, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, event: &ClickEvent, _window, cx| {
            // ⌘/Ctrl-click picks the ends of a comparison; the modifier is
            // read off the press, since a release can already be unmodified.
            let platform = match event {
                ClickEvent::Mouse(click) => click.down.modifiers.platform,
                _ => false,
            };
            if platform {
                view.toggle_history_end(position, cx);
            } else {
                view.select_history_index(Some(position), cx);
            }
        }))
        .child(subject_cell(&row.subject))
        .child(detail_cell(&row.detail))
        .child(letter_cell(row.letter))
        .child(author_cell(&row.author, own))
        .child(date_cell(&row.date))
        .child(oid_cell(&row.short, is_head))
        .when(comparing, |this| this.child(end_cell(end)))
}

fn subject_cell(subject: &str) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .pr_2()
        .truncate()
        .text_size(px(12.0))
        .text_color(theme::text())
        .child(subject.to_string())
}

fn detail_cell(detail: &str) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_DETAIL))
        .pr_2()
        .truncate()
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .child(detail.to_string())
}

/// The status letter when Git named one, colored as the details pane colors
/// the same change.
fn letter_cell(letter: Option<char>) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_LETTER))
        .flex()
        .flex_row()
        .items_center()
        .children(letter.map(|letter| {
            theme::badge(letter.to_string(), letter_color(letter), theme::chip())
                .font_family(MONO.to_string())
        }))
}

/// The color of a status letter, by the letter of the change it names: green
/// added, red deleted or unmerged, amber modified or a type change, blue
/// renamed or copied, faint anything else.
fn letter_color(letter: char) -> Hsla {
    match letter {
        'A' => theme::success(),
        'D' | 'U' => theme::danger(),
        'M' | 'T' => theme::warning(),
        'R' | 'C' => theme::accent(),
        _ => theme::text_muted(),
    }
}

/// The author over an avatar placeholder; the user's own commits take the
/// accent, as they do in the history and the search.
fn author_cell(author: &str, own: bool) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_AUTHOR))
        .pr_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .text_size(px(11.0))
        .map(|this| {
            if own {
                this.font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::accent())
            } else {
                this.text_color(theme::text_muted())
            }
        })
        .child(avatar(author))
        .child(div().min_w(px(0.0)).truncate().child(author.to_string()))
}

/// A 16px circle with the initials of `name`, as the other lists draw it.
fn avatar(name: &str) -> Div {
    div()
        .flex_none()
        .size(px(16.0))
        .rounded(px(8.0))
        .bg(theme::chip())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(7.5))
        .line_height(px(8.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(state::initials(name))
}

fn date_cell(iso: &str) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_DATE))
        .pr_1()
        .truncate()
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .child(state::format_date(iso, SystemTime::now()))
}

/// The id in monospace; the commit `HEAD` names is the one worth spotting
/// while scanning, so its id takes the weight.
fn oid_cell(short: &str, is_head: bool) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_OID))
        .pr_2()
        .truncate()
        .font_family(MONO.to_string())
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .when(is_head, |this| {
            this.font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
        })
        .child(short.to_string())
}

/// The trailing column that names the two ends of a comparison. Every row of
/// the frame carries it while one is picked, so the other columns stay put.
fn end_cell(end: End) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_END))
        .pr_1()
        .flex()
        .flex_row()
        .items_center()
        .children(match end {
            End::None => None,
            End::Base => Some(theme::badge(
                "◀ base",
                theme::accent(),
                theme::accent_soft(),
            )),
            End::Target => Some(theme::badge(
                "▶ target",
                theme::accent(),
                theme::accent_soft(),
            )),
        })
}

// --- the strips -----------------------------------------------------------

fn strip(inline: Div) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        .py_1()
        .child(inline)
}

/// Why the last read was refused, in Git's words, until the next one replaces
/// it.
fn failure_strip(failure: &str) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .bg(theme::danger_soft())
        .border_b_1()
        .border_color(theme::danger_soft())
        .child(theme::caption("COULD NOT READ THE HISTORY").text_color(theme::danger()))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(theme::danger())
                .child(failure.to_string()),
        )
}

/// The empty list's one line, centred where the rows would be.
fn message_state(message: String) -> Div {
    div()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(theme::hint(message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history_state::{HistoryAnswer, HistoryCall};
    use crate::state::Generation;
    use pitui_core::GitPath;
    use pitui_git::desktop::{ChangeKind, history_ops::FileHistory, history_ops::FileHistoryEntry};

    fn file(path: &str) -> HistorySubject {
        HistorySubject::File {
            path: GitPath::from(path.to_owned()),
            from: None,
        }
    }

    fn entry(oid: &str) -> FileHistoryEntry {
        FileHistoryEntry {
            oid: CommitHash(oid.to_owned()),
            short: oid[..8].to_owned(),
            subject: "one".to_owned(),
            author: "Ada".to_owned(),
            author_email: "ada@example.invalid".to_owned(),
            date: "2026-12-26T13:18:26+08:00".to_owned(),
            kind: ChangeKind::Modified,
            path: "src/a.rs".to_owned(),
            previous_path: None,
            added: Some(3),
            removed: Some(1),
            binary: false,
            paths: vec!["src/a.rs".to_owned()],
            paths_total: 1,
        }
    }

    fn row(short: &str) -> HistoryRow {
        HistoryRow {
            oid: CommitHash(format!("{short}000000000000000000000000000000000000")),
            short: short.to_owned(),
            subject: "one".to_owned(),
            author: "Ada".to_owned(),
            author_email: "ada@example.invalid".to_owned(),
            date: "2026-12-26T13:18:26+08:00".to_owned(),
            detail: "+3\u{2009}\u{2212}1".to_owned(),
            letter: Some('M'),
        }
    }

    fn running() -> HistoryState {
        let mut state = HistoryState::default();
        state.open(file("src/a.rs"));
        assert!(matches!(
            state.begin(Generation::first()).map(|job| job.call),
            Some(HistoryCall::Path(_))
        ));
        state
    }

    fn answered(count: usize, has_more: bool) -> HistoryState {
        let mut state = HistoryState::default();
        state.open(file("src/a.rs"));
        let job = state.begin(Generation::first()).unwrap();
        let entries = (0..count)
            .map(|index| entry(&format!("{index:040}")))
            .collect();
        assert!(state.apply(
            &job.request,
            Ok(HistoryAnswer::Path(FileHistory {
                entries,
                has_more,
                path: "src/a.rs".to_owned(),
            }))
        ));
        state
    }

    fn failed() -> HistoryState {
        let mut state = HistoryState::default();
        state.open(file("src/a.rs"));
        let job = state.begin(Generation::first()).unwrap();
        assert!(state.apply(&job.request, Err("fatal: bad revision".to_owned())));
        state
    }

    // --- the labels ---

    #[test]
    fn the_subject_phrase_is_the_title_without_the_history_lead() {
        assert_eq!(subject_phrase(&file("src/a.rs")), "src/a.rs");
        let directory = HistorySubject::Directory {
            path: GitPath::from("docs".to_owned()),
            from: None,
        };
        assert_eq!(subject_phrase(&directory), "docs/");
        let lines = HistorySubject::Lines {
            path: GitPath::from("src/a.rs".to_owned()),
            from: None,
            start: 12,
            end: 30,
        };
        assert_eq!(subject_phrase(&lines), "lines 12\u{2013}30 of src/a.rs");
    }

    #[test]
    fn the_from_label_names_the_commit_the_walk_starts_at() {
        let from = CommitHash("1a2b3c4d5e6f7788990011223344".to_owned());
        assert_eq!(from_label(&from), "from 1a2b3c4d");
    }

    #[test]
    fn the_compare_label_names_the_two_ends_in_the_order_picked() {
        let older = row("11111111");
        let newer = row("22222222");
        assert_eq!(
            compare_label(&[&older, &newer]),
            "Compare 11111111 \u{2026} 22222222"
        );
    }

    // --- the status line ---

    #[test]
    fn the_status_names_the_reading_while_it_runs() {
        let state = running();
        assert_eq!(
            status_line(&state).as_deref(),
            Some("Reading the history of src/a.rs\u{2026}")
        );
    }

    #[test]
    fn the_status_counts_the_commits_and_warns_at_the_limit() {
        let state = answered(1, false);
        assert_eq!(
            status_line(&state).as_deref(),
            Some("1 commit touched src/a.rs")
        );
        let state = answered(3, false);
        assert_eq!(
            status_line(&state).as_deref(),
            Some("3 commits touched src/a.rs")
        );
        let state = answered(3, true);
        assert_eq!(
            status_line(&state),
            Some(format!(
                "3 commits touched src/a.rs \u{00b7} Git had more than {HISTORY_LIMIT}; narrow the range."
            ))
        );
    }

    #[test]
    fn a_failed_read_leaves_the_wording_to_the_strip() {
        let state = failed();
        assert_eq!(status_line(&state), None);
    }

    // --- the empty body ---

    #[test]
    fn the_empty_body_says_what_is_being_read() {
        let state = running();
        assert_eq!(
            empty_message(&state),
            "Reading the history of src/a.rs\u{2026}"
        );
    }

    #[test]
    fn the_empty_body_hands_the_failure_over_in_git_s_words() {
        let state = failed();
        assert_eq!(empty_message(&state), "fatal: bad revision");
    }

    #[test]
    fn the_empty_body_says_what_nothing_touched() {
        let state = answered(0, false);
        assert_eq!(
            empty_message(&state),
            "No commit touched src/a.rs in this range."
        );
        let mut closed = HistoryState::default();
        closed.open(file("src/a.rs"));
        closed.close();
        assert_eq!(
            empty_message(&closed),
            "No commit touched the path in this range."
        );
    }

    // --- the letter colors ---

    #[test]
    fn a_letter_takes_the_color_the_details_give_the_same_change() {
        assert_eq!(letter_color('A'), theme::success());
        assert_eq!(letter_color('D'), theme::danger());
        assert_eq!(letter_color('U'), theme::danger());
        assert_eq!(letter_color('M'), theme::warning());
        assert_eq!(letter_color('T'), theme::warning());
        assert_eq!(letter_color('R'), theme::accent());
        assert_eq!(letter_color('C'), theme::accent());
        assert_eq!(letter_color('!'), theme::text_muted());
        assert_eq!(letter_color('?'), theme::text_muted());
    }
}
